//! 把 fetch 到的网络资源落盘，格式与 MyPro 的 http-cache 完全一致：
//!   `[u32 url_len little-endian][url utf8][原始响应体]`
//!
//! 这样可以直接用 `tools/dump_swf.py httpcache` 解包，看到每一个 SWF / XML 的真实内容。
//!
//! 默认关闭：`AOLA_DUMP_RESOURCES=1` 才生效。
//! 目录：`AOLA_DUMP_DIR` 指定，缺省为 exe 同目录的 `resource-cache`。

use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use url::Url;

#[derive(Clone)]
pub struct ResourceDump {
    url: String,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    digest: Sha256,
    body: Vec<u8>,
    finished: bool,
}

impl ResourceDump {
    /// 两个开关任一打开即记录：
    ///   AOLA_RESOURCE_LOG_ONLY=1 —— 只打日志，不写盘（关联分析用，零磁盘开销）
    ///   AOLA_DUMP_RESOURCES=1   —— 打日志 + 落盘（看资源内容用）
    pub fn for_url(url: &Url) -> Option<Self> {
        let log_only = std::env::var_os("AOLA_RESOURCE_LOG_ONLY").is_some_and(|v| v == "1");
        let dump = std::env::var_os("AOLA_DUMP_RESOURCES").is_some_and(|v| v == "1");
        if log_only || dump {
            Some(Self {
                url: url.to_string(),
                state: Arc::new(Mutex::new(State::default())),
            })
        } else {
            None
        }
    }

    pub fn push(&self, bytes: &[u8]) {
        let mut state = self.state.lock().expect("resource dump lock");
        if state.finished {
            return;
        }
        state.digest.update(bytes);
        state.body.extend_from_slice(bytes);
    }

    pub fn finish(&self) {
        let mut state = self.state.lock().expect("resource dump lock");
        if state.finished {
            return;
        }
        state.finished = true;

        let digest = std::mem::take(&mut state.digest).finalize();
        let body = std::mem::take(&mut state.body);
        let bytes = body.len();
        if bytes == 0 {
            return;
        }

        let dump = std::env::var_os("AOLA_DUMP_RESOURCES").is_some_and(|v| v == "1");
        let prefix: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();

        if dump {
            let dir = std::env::var_os("AOLA_DUMP_DIR")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(|p| p.join("resource-cache")))
                })
                .unwrap_or_else(|| PathBuf::from("resource-cache"));
            let _ = std::fs::create_dir_all(&dir);

            // 文件名与 MyPro 一致：前 16 位 sha256 + 路径最后一段。
            let name = self
                .url
                .rsplit('/')
                .next()
                .unwrap_or("resource")
                .split('?')
                .next()
                .unwrap_or("resource");
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '~') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let path = dir.join(format!("{prefix}-{safe}"));

            // [u32 url_len][url][body] —— dump_swf.py httpcache 的约定。
            let url = self.url.as_bytes();
            if url.len() <= u32::MAX as usize {
                let mut out = Vec::with_capacity(4 + url.len() + bytes);
                out.extend_from_slice(&(url.len() as u32).to_le_bytes());
                out.extend_from_slice(url);
                out.extend_from_slice(&body);
                let _ = std::fs::write(&path, out);
            }
        }

        // 两种模式都打日志：资源下载完成的时间点 + URL + 字节数 + sha256。
        // 外部工具用这个和时间轴上的内存采样做关联。
        tracing::info!(
            target: "aola_transport", kind = "resource_dump",
            url = %self.url, bytes, sha256 = %prefix,
            "resource finished"
        );
    }
}
