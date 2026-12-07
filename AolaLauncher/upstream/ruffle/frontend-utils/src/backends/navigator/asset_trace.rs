use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use url::Url;

#[derive(Clone)]
pub struct AssetTrace {
    filename: String,
    state: Arc<Mutex<State>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_identity_uses_only_public_asset_filename() {
        let url = Url::parse("https://res.a0bi.com/game/loader~20261203.swf?test-private=redacted").unwrap();
        assert_eq!(AssetTrace::for_url(&url).unwrap().filename, "loader~20261203.swf");
        for address in [
            "https://res.a0bi.com.invalid/game/loader~20261203.swf",
            "https://res.a0bi.com/game/loader~nondigits.swf",
            "https://aola.100bt.com/game/login.html",
            "https://aola.100bt.com/game/unknown.swf",
        ] {
            assert!(AssetTrace::for_url(&Url::parse(address).unwrap()).is_none());
        }
    }

    #[test]
    fn fingerprint_is_independent_of_read_boundaries() {
        let url = Url::parse("https://aola.100bt.com/play/start~1.swf").unwrap();
        let whole = AssetTrace::for_url(&url).unwrap();
        let pieces = AssetTrace::for_url(&url).unwrap();
        whole.push(b"CWS\0sample");
        for piece in b"CWS\0sample".chunks(2) {
            pieces.push(piece);
        }
        let whole = whole.state.lock().unwrap();
        let pieces = pieces.state.lock().unwrap();
        assert_eq!(whole.bytes, pieces.bytes);
        assert_eq!(whole.prefix, pieces.prefix);
        assert_eq!(whole.digest.clone().finalize(), pieces.digest.clone().finalize());
    }
}

#[derive(Default)]
struct State {
    digest: Sha256,
    prefix: Vec<u8>,
    bytes: usize,
    finished: bool,
}

impl AssetTrace {
    pub fn for_url(url: &Url) -> Option<Self> {
        let host = url.host_str()?;
        if !matches!(url.scheme(), "http" | "https")
            || !(host.ends_with(".100bt.com") || host.ends_with(".a0bi.com"))
        {
            return None;
        }
        let filename = url.path_segments()?.next_back()?;
        let stem = filename.strip_suffix(".swf")?;
        let name = match stem.split_once('~') {
            Some((name, version)) if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) => name,
            Some(_) => return None,
            None => stem,
        };
        if !matches!(name, "start" | "loader" | "loader_res" | "versiondata" | "config" | "login" | "serverslist" | "map") {
            return None;
        }
        Some(Self { filename: filename.to_owned(), state: Default::default() })
    }

    pub fn push(&self, bytes: &[u8]) {
        let mut state = self.state.lock().expect("asset fingerprint lock");
        if state.finished { return; }
        let prefix_bytes = (3 - state.prefix.len()).min(bytes.len());
        state.prefix.extend_from_slice(&bytes[..prefix_bytes]);
        state.digest.update(bytes);
        state.bytes += bytes.len();
    }

    pub fn finish(&self) {
        let mut state = self.state.lock().expect("asset fingerprint lock");
        if state.finished { return; }
        state.finished = true;
        if !matches!(state.prefix.as_slice(), b"FWS" | b"CWS" | b"ZWS") {
            tracing::info!(target: "aola_transport", "asset response name={} bytes={} standard_swf=false", self.filename, state.bytes);
            return;
        }
        let digest = std::mem::take(&mut state.digest).finalize();
        tracing::info!(target: "aola_transport", "asset fingerprint name={} bytes={} sha256={:x}", self.filename, state.bytes, digest);
    }
}
