use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Duration;

pub const MAX_FRAME: usize = 65_536;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Hex,
    Bytes,
    Json,
}

pub fn decode(input: &str, format: Format) -> Result<Vec<u8>, String> {
    if input.len() > MAX_FRAME * 8 {
        return Err("样本过长".into());
    }
    let bytes = match format {
        Format::Hex => {
            let digits: Vec<u8> = input.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
            if digits.len() % 2 != 0 {
                return Err("十六进制必须由完整的两位字节组成".into());
            }
            digits.chunks_exact(2).map(|pair| {
                pair.iter().all(u8::is_ascii_hexdigit).then(|| std::str::from_utf8(pair).ok()).flatten()
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                    .ok_or_else(|| "存在无效的十六进制字节".to_owned())
            }).collect::<Result<Vec<_>, _>>()?
        }
        Format::Bytes => serde_json::from_str(input).map_err(|_| "请输入 0–255 的 JSON 字节数组")?,
        Format::Json => {
            let value: serde_json::Value = serde_json::from_str(input).map_err(|err| err.to_string())?;
            serde_json::to_vec(&value).map_err(|err| err.to_string())?
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_FRAME {
        return Err(format!("每条样本须为 1–{MAX_FRAME} 字节"));
    }
    Ok(bytes)
}

pub fn encode(bytes: &[u8], format: Format) -> Result<String, String> {
    match format {
        Format::Hex => Ok(bytes.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(" ")),
        Format::Bytes => serde_json::to_string(bytes).map_err(|err| err.to_string()),
        Format::Json => {
            let value: serde_json::Value = serde_json::from_slice(bytes)
                .map_err(|_| "这些字节无法解读为 UTF-8 JSON".to_owned())?;
            serde_json::to_string_pretty(&value).map_err(|err| err.to_string())
        }
    }
}

fn send(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(bytes)
}

fn receive(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "无效的测试帧长度"));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn set_timeouts(stream: &TcpStream) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)
}

pub fn run_local(samples: Vec<Vec<u8>>) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    let (mut server, peer) = listener.accept()?;
    if peer != client.local_addr()? {
        return Err(io::Error::other("本机测试端收到非预期连接"));
    }
    set_timeouts(&client)?;
    set_timeouts(&server)?;
    std::thread::scope(|scope| {
        let count = samples.len();
        let echo = scope.spawn(move || -> io::Result<()> {
            for _ in 0..count {
                let frame = receive(&mut server)?;
                send(&mut server, &frame)?;
            }
            Ok(())
        });
        let result = samples.into_iter().map(|sent| {
            send(&mut client, &sent)?;
            let received = receive(&mut client)?;
            Ok((sent, received))
        }).collect::<io::Result<Vec<_>>>();
        drop(client);
        echo.join().map_err(|_| io::Error::other("本机测试端异常退出"))??;
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_loopback_preserve_payload_order() {
        let first = decode("00 7F FF", Format::Hex).unwrap();
        let second = decode("[1,2,255]", Format::Bytes).unwrap();
        assert_eq!(encode(&first, Format::Hex).unwrap(), "00 7F FF");
        assert!(decode("xyz", Format::Hex).is_err());
        assert!(decode("+1", Format::Hex).is_err());
        assert!(decode("[256]", Format::Bytes).is_err());
        let message = decode(r#"{"label":"测试","n":0}"#, Format::Json).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&encode(&message, Format::Json).unwrap()).unwrap(),
            serde_json::json!({"label":"测试","n":0}),
        );
        let actual = run_local(vec![first.clone(), second.clone()]).unwrap();
        assert_eq!(actual, [(first.clone(), first), (second.clone(), second)]);
    }
}
