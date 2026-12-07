use std::{io, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const REQUEST: &[u8] = b"<policy-file-request />\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Allowed,
    Denied,
    CheckTarget,
}

fn contains_port(list: &str, port: u16) -> bool {
    list.split(',').any(|item| {
        let item = item.trim();
        if item == "*" || item.parse::<u16>() == Ok(port) {
            return true;
        }
        item.split_once('-').is_some_and(|(first, last)| {
            match (first.trim().parse::<u16>(), last.trim().parse::<u16>()) {
                (Ok(first), Ok(last)) => (first..=last).contains(&port),
                _ => false,
            }
        })
    })
}

fn decide(xml: &str, origin: &str, port: u16, master: bool) -> Decision {
    let Ok(doc) = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')) else {
        return Decision::Denied;
    };
    let root = doc.root_element();
    if !root.has_tag_name("cross-domain-policy") {
        return Decision::Denied;
    }
    let mode = root.children().find(|el| el.has_tag_name("site-control"))
        .and_then(|el| el.attribute("permitted-cross-domain-policies")).unwrap_or("all");
    if master && !matches!(mode, "all" | "master-only") {
        return Decision::Denied;
    }
    let allowed = root.children().filter(|el| el.has_tag_name("allow-access-from")).any(|el| {
        let domain = el.attribute("domain").unwrap_or("").to_ascii_lowercase();
        let matches_origin = domain == "*" || domain == origin
            || domain.strip_prefix("*.").is_some_and(|suffix| origin.ends_with(&format!(".{suffix}")));
        matches_origin && el.attribute("to-ports").is_some_and(|list| contains_port(list, port))
    });
    if allowed {
        Decision::Allowed
    } else if master && mode == "all" {
        Decision::CheckTarget
    } else {
        Decision::Denied
    }
}

async fn fetch(host: &str, port: u16) -> io::Result<String> {
    let mut stream = TcpStream::connect((host, port)).await?;
    stream.write_all(REQUEST).await?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    while bytes.len() < 8192 {
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            break;
        }
        if let Some(end) = chunk[..count].iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&chunk[..end]);
            return String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let kind = if bytes.is_empty() { io::ErrorKind::UnexpectedEof } else { io::ErrorKind::InvalidData };
    Err(io::Error::new(kind, "incomplete socket policy"))
}

async fn check(host: &str, policy_port: u16, origin: &str, port: u16, master: bool) -> Decision {
    let result = tokio::time::timeout(Duration::from_secs(3), fetch(host, policy_port)).await;
    let decision = match result {
        Ok(Ok(xml)) => decide(&xml, origin, port, master),
        Ok(Err(err)) if master && err.kind() != io::ErrorKind::InvalidData => Decision::CheckTarget,
        Err(_) if master => Decision::CheckTarget,
        _ => Decision::Denied,
    };
    tracing::info!(target: "aola_transport", "socket policy port={} decision={:?}", policy_port, decision);
    decision
}

pub async fn permits(host: &str, port: u16, origin: &str) -> bool {
    match check(host, 843, origin, port, true).await {
        Decision::Allowed => true,
        Decision::Denied => false,
        Decision::CheckTarget => port != 843 && check(host, port, origin, port, false).await == Decision::Allowed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_requires_matching_origin_and_port() {
        let xml = r#"<cross-domain-policy><allow-access-from domain="*.example.org" to-ports="7999-8001"/></cross-domain-policy>"#;
        assert_eq!(decide(xml, "a.example.org", 8000, true), Decision::Allowed);
        assert_eq!(decide(xml, "wrongexample.org", 8000, true), Decision::CheckTarget);
        assert_eq!(decide(xml, "a.example.org", 1234, false), Decision::Denied);
    }

    #[test]
    fn explicit_master_restrictions_prevent_fallback() {
        let xml = r#"<cross-domain-policy><site-control permitted-cross-domain-policies="master-only"/></cross-domain-policy>"#;
        assert_eq!(decide(xml, "a.example.org", 8000, true), Decision::Denied);
        let xml = r#"<cross-domain-policy><site-control permitted-cross-domain-policies="none"/><allow-access-from domain="*" to-ports="*"/></cross-domain-policy>"#;
        assert_eq!(decide(xml, "a.example.org", 8000, true), Decision::Denied);
        assert_eq!(decide("<unrelated/>", "a.example.org", 8000, true), Decision::Denied);
    }

    #[tokio::test]
    async fn policy_connection_carries_only_the_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = async {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut request = [0; REQUEST.len()];
            client.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, REQUEST);
            client.write_all(b"<cross-domain-policy><allow-access-from domain=\"*\" ").await.unwrap();
            client.write_all(b"to-ports=\"*\"/></cross-domain-policy>\0").await.unwrap();
            assert_eq!(client.read_u8().await.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        };
        let (decision, ()) = tokio::join!(check("127.0.0.1", port, "a.example.org", 8000, false), server);
        assert_eq!(decision, Decision::Allowed);
    }
}
