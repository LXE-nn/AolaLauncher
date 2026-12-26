//! Official Aola online entry resolution, SWF header validation, scoped cookie jar,
//! and independent non-blocking network diagnostics (`probe_network`).

use crate::login_bridge::DESKTOP_CHROME_124_UA;
#[cfg(test)]
use reqwest::cookie::CookieStore;
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

pub const OFFICIAL_PLAY_PAGE: &str = "https://aola.100bt.com/play/play.html";
pub const OFFICIAL_LOGIN_HOST: &str = "account.100bt.com";
pub const OFFICIAL_GAME_HOST: &str = "aola.100bt.com";
pub const FALLBACK_OFFICIAL_SWF: &str = "https://aola.100bt.com/play/start~2107300001.swf";

#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub swf_url: String,
    pub callback_href: String,
    pub referer: String,
    pub flashvars: Vec<(String, String)>,
    #[allow(dead_code)]
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct EntryError {
    pub stage_index: u8,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct NetworkProbeItem {
    pub name: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct NetworkProbeReport {
    pub items: Vec<NetworkProbeItem>,
    #[allow(dead_code)]
    pub all_ok: bool,
    pub summary: String,
}

pub fn is_trusted_official_entry_url(raw: &str) -> bool {
    let Ok(u) = Url::parse(raw) else {
        return false;
    };
    if u.scheme() != "https" {
        return false;
    }
    if u.host_str()
        .is_none_or(|h| !h.eq_ignore_ascii_case(OFFICIAL_GAME_HOST))
    {
        return false;
    }
    if u.port().is_some() || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    let path = u.path();
    path == "/play/play.html"
        || path == "/play/"
        || (path.starts_with("/play/start") && path.ends_with(".swf"))
}

pub fn extract_official_swf_from_html(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel_obj) = lower[search_from..].find("<object") {
        let obj_start = search_from + rel_obj;
        let Some(rel_end) = lower[obj_start..].find('>') else {
            break;
        };
        let tag_raw = &html[obj_start..=obj_start + rel_end];
        let tag_lower = &lower[obj_start..=obj_start + rel_end];
        search_from = obj_start + rel_end + 1;

        if let Some(val) = extract_attr_value(tag_raw, tag_lower, "data")
            && is_safe_start_swf_filename(&val)
        {
            return Some(format!("https://aola.100bt.com/play/{val}"));
        }
    }

    let mut p_from = 0usize;
    while let Some(rel_p) = lower[p_from..].find("<param") {
        let p_start = p_from + rel_p;
        let Some(rel_end) = lower[p_start..].find('>') else {
            break;
        };
        let tag_raw = &html[p_start..=p_start + rel_end];
        let tag_lower = &lower[p_start..=p_start + rel_end];
        p_from = p_start + rel_end + 1;
        if extract_attr_value(tag_raw, tag_lower, "name")
            .is_some_and(|n| n.eq_ignore_ascii_case("movie"))
            && let Some(val) = extract_attr_value(tag_raw, tag_lower, "value")
            && is_safe_start_swf_filename(&val)
        {
            return Some(format!("https://aola.100bt.com/play/{val}"));
        }
    }
    None
}

pub fn extract_flashvars_from_html(html: &str) -> Vec<(String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel_p) = lower[from..].find("<param") {
        let p_start = from + rel_p;
        let Some(rel_end) = lower[p_start..].find('>') else {
            break;
        };
        let tag_raw = &html[p_start..=p_start + rel_end];
        let tag_lower = &lower[p_start..=p_start + rel_end];
        from = p_start + rel_end + 1;
        if extract_attr_value(tag_raw, tag_lower, "name")
            .is_some_and(|n| n.eq_ignore_ascii_case("flashvars"))
            && let Some(val) = extract_attr_value(tag_raw, tag_lower, "value")
        {
            return val
                .split('&')
                .filter_map(|item| {
                    let (k, v) = item.split_once('=')?;
                    if k.trim().is_empty() {
                        None
                    } else {
                        Some((k.trim().to_string(), v.trim().to_string()))
                    }
                })
                .collect();
        }
    }
    Vec::new()
}

fn is_safe_start_swf_filename(val: &str) -> bool {
    let v = val.trim();
    if !v.starts_with("start") || !v.ends_with(".swf") {
        return false;
    }
    if v.contains('/') || v.contains('\\') || v.contains("..") || v.contains(':') {
        return false;
    }
    v.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'~' | b'-'))
}

fn extract_attr_value(tag_raw: &str, tag_lower: &str, attr_name: &str) -> Option<String> {
    let mut pos = 0usize;
    while let Some(rel) = tag_lower[pos..].find(attr_name) {
        let idx = pos + rel;
        pos = idx + attr_name.len();
        if idx > 0 {
            let prev = tag_lower.as_bytes()[idx - 1];
            if !prev.is_ascii_whitespace() {
                continue;
            }
        }
        let after = &tag_raw[pos..];
        let after_trim = after.trim_start();
        if !after_trim.starts_with('=') {
            continue;
        }
        let val_part = after_trim[1..].trim_start();
        let quote = val_part.as_bytes().first().copied()?;
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        let rest = &val_part[1..];
        let end = rest.find(quote as char)?;
        return Some(rest[..end].trim().to_string());
    }
    None
}

pub fn is_valid_swf_header(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && matches!(&bytes[0..3], b"FWS" | b"CWS" | b"ZWS")
}

pub fn build_scoped_cookie_jar(
    raw_scoped: Option<&str>,
    fallback_url: &Url,
) -> Arc<reqwest::cookie::Jar> {
    let jar = Arc::new(reqwest::cookie::Jar::default());
    let Some(raw) = raw_scoped else {
        return jar;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return jar;
    }
    if let Some(rest) = trimmed.strip_prefix("@SCOPED_COOKIES_V1") {
        for line in rest.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some((origin_str, cookie_header)) = line.split_once('\t')
                && let Ok(origin_url) = Url::parse(origin_str.trim())
            {
                let is_apex_100bt = origin_url
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case("100bt.com"));
                for pair in cookie_header.split(';') {
                    let pair = pair.trim();
                    if !pair.is_empty() && pair.contains('=') {
                        let with_path = if pair.to_ascii_lowercase().contains("path=") {
                            pair.to_string()
                        } else if is_apex_100bt {
                            format!("{pair}; Domain=100bt.com; Path=/")
                        } else {
                            format!("{pair}; Path=/")
                        };
                        jar.add_cookie_str(&with_path, &origin_url);
                    }
                }
            }
        }
    } else {
        for pair in trimmed.split(';') {
            let pair = pair.trim();
            if !pair.is_empty() && pair.contains('=') {
                let with_path = if pair.to_ascii_lowercase().contains("path=") {
                    pair.to_string()
                } else {
                    format!("{pair}; Path=/")
                };
                jar.add_cookie_str(&with_path, fallback_url);
            }
        }
    }
    jar
}

pub fn resolve_and_verify_official_entry(
    callback_url: &str,
    scoped_cookies: Option<&str>,
) -> Result<ResolvedEntry, EntryError> {
    let target_raw = if callback_url.trim().is_empty() {
        OFFICIAL_PLAY_PAGE
    } else {
        callback_url.trim()
    };

    if !is_trusted_official_entry_url(target_raw) {
        return Err(EntryError {
            stage_index: 6,
            code: "E_ENTRY_UNTRUSTED",
            message: "入口地址不是官方 HTTPS 域名，已拒绝加载。请返回重新登录百田账号。".to_string(),
        });
    }

    let entry_url = Url::parse(target_raw).map_err(|e| EntryError {
        stage_index: 6,
        code: "E_ENTRY_URL",
        message: format!("入口地址解析失败：{e}"),
    })?;
    let jar = build_scoped_cookie_jar(scoped_cookies, &entry_url);
    let client = reqwest::blocking::Client::builder()
        .cookie_provider(jar)
        .user_agent(DESKTOP_CHROME_124_UA)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| EntryError {
            stage_index: 6,
            code: "E_HTTP_CLIENT",
            message: format!("网络客户端初始化失败：{e}"),
        })?;

    let (swf_url, flashvars, note) = if entry_url.path().ends_with(".swf") {
        (entry_url.to_string(), Vec::new(), "官方入口 SWF 已验证".to_string())
    } else {
        match client
            .get(entry_url.as_str())
            .header(reqwest::header::REFERER, "https://account.100bt.com/")
            .send()
        {
            Ok(resp) if resp.status().is_success() => {
                let html = resp.text().map_err(|e| EntryError {
                    stage_index: 6,
                    code: "E_ENTRY_READ",
                    message: format!("读取官方入口页失败：{e}"),
                })?;
                let flashvars = extract_flashvars_from_html(&html);
                if let Some(resolved) = extract_official_swf_from_html(&html) {
                    (resolved, flashvars, "已从官方入口页动态解析主 SWF".to_string())
                } else {
                    return Err(EntryError {
                        stage_index: 6,
                        code: "E_ENTRY_PARSE",
                        message: "官方入口页格式已变化，未找到有效的 start*.swf 入口".to_string(),
                    });
                }
            }
            Ok(resp) => (
                FALLBACK_OFFICIAL_SWF.to_string(),
                Vec::new(),
                format!("入口页暂不可用(HTTP {})，已回退至核实官方 SWF", resp.status()),
            ),
            Err(err) => {
                return Err(EntryError {
                    stage_index: 6,
                    code: "E_ENTRY_NET",
                    message: format!("无法连接官方入口页，请检查网络连接：{err}"),
                });
            }
        }
    };

    let probe = client
        .get(&swf_url)
        .header(reqwest::header::REFERER, entry_url.as_str())
        .header(reqwest::header::RANGE, "bytes=0-15")
        .send()
        .map_err(|e| EntryError {
            stage_index: 7,
            code: "E_SWF_NET",
            message: format!("无法下载官方主程序 SWF：{e}"),
        })?;

    if !probe.status().is_success() && probe.status().as_u16() != 206 {
        return Err(EntryError {
            stage_index: 7,
            code: "E_SWF_HTTP",
            message: format!("官方主程序 SWF 响应异常（HTTP {}）", probe.status()),
        });
    }
    if let Some(ct) = probe.headers().get(reqwest::header::CONTENT_TYPE)
        && let Ok(ct_str) = ct.to_str()
        && ct_str.to_ascii_lowercase().contains("text/html")
    {
        return Err(EntryError {
            stage_index: 7,
            code: "E_SWF_HTML",
            message: "入口返回了 HTML 网页而非 SWF（可能需要重新登录百田账号）".to_string(),
        });
    }
    let head_bytes = probe.bytes().map_err(|e| EntryError {
        stage_index: 7,
        code: "E_SWF_READ",
        message: format!("读取 SWF 文件头失败：{e}"),
    })?;
    if !is_valid_swf_header(&head_bytes) {
        return Err(EntryError {
            stage_index: 7,
            code: "E_SWF_MAGIC",
            message: "主程序文件头校验失败：不是有效的 SWF 文件（FWS/CWS/ZWS）".to_string(),
        });
    }

    Ok(ResolvedEntry {
        swf_url,
        callback_href: entry_url.to_string(),
        referer: entry_url.to_string(),
        flashvars,
        note,
    })
}

pub fn probe_network() -> NetworkProbeReport {
    let mut items = Vec::new();

    let t0 = Instant::now();
    let dns_res = (OFFICIAL_GAME_HOST, 443).to_socket_addrs();
    let dns_ms = t0.elapsed().as_millis() as u64;
    match dns_res {
        Ok(mut addrs) => {
            let first = addrs.next().map(|a| a.ip().to_string()).unwrap_or_default();
            items.push(NetworkProbeItem {
                name: "DNS 解析 (aola.100bt.com)".to_string(),
                ok: !first.is_empty(),
                latency_ms: dns_ms,
                detail: if first.is_empty() { "解析结果为空".to_string() } else { format!("成功 ({first})") },
            });
        }
        Err(e) => items.push(NetworkProbeItem {
            name: "DNS 解析 (aola.100bt.com)".to_string(),
            ok: false,
            latency_ms: dns_ms,
            detail: format!("失败: {e}"),
        }),
    }

    let client = match reqwest::blocking::Client::builder()
        .user_agent(DESKTOP_CHROME_124_UA)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            items.push(NetworkProbeItem {
                name: "TLS/HTTP 客户端".to_string(),
                ok: false,
                latency_ms: 0,
                detail: format!("初始化失败: {e}"),
            });
            return NetworkProbeReport {
                summary: "网络诊断失败：无法创建 TLS 客户端".to_string(),
                all_ok: false,
                items,
            };
        }
    };

    let t1 = Instant::now();
    let login_probe_url = format!("https://{OFFICIAL_LOGIN_HOST}/game/auth/login.html?gameName=aola&action=login&platform=100bt&showReturn=false");
    match client.get(&login_probe_url).send() {
        Ok(r) => items.push(NetworkProbeItem {
            name: "官方登录服 (account.100bt.com)".to_string(),
            ok: r.status().is_success(),
            latency_ms: t1.elapsed().as_millis() as u64,
            detail: format!("HTTP {} (TLS 校验通过)", r.status().as_u16()),
        }),
        Err(e) => items.push(NetworkProbeItem {
            name: "官方登录服 (account.100bt.com)".to_string(),
            ok: false,
            latency_ms: t1.elapsed().as_millis() as u64,
            detail: format!("连接失败: {e}"),
        }),
    }

    let t2 = Instant::now();
    let mut resolved_swf = FALLBACK_OFFICIAL_SWF.to_string();
    match client.get(OFFICIAL_PLAY_PAGE).send() {
        Ok(r) if r.status().is_success() => {
            let html = r.text().unwrap_or_default();
            let parsed = extract_official_swf_from_html(&html);
            if let Some(ref swf) = parsed {
                resolved_swf = swf.clone();
            }
            items.push(NetworkProbeItem {
                name: "游戏入口页 (play.html)".to_string(),
                ok: parsed.is_some(),
                latency_ms: t2.elapsed().as_millis() as u64,
                detail: match parsed {
                    Some(u) => format!("HTTP 200 · 解析到 {}", u.rsplit('/').next().unwrap_or("start.swf")),
                    None => "HTTP 200 · 未解析到 start*.swf".to_string(),
                },
            });
        }
        Ok(r) => items.push(NetworkProbeItem {
            name: "游戏入口页 (play.html)".to_string(),
            ok: false,
            latency_ms: t2.elapsed().as_millis() as u64,
            detail: format!("HTTP {}", r.status().as_u16()),
        }),
        Err(e) => items.push(NetworkProbeItem {
            name: "游戏入口页 (play.html)".to_string(),
            ok: false,
            latency_ms: t2.elapsed().as_millis() as u64,
            detail: format!("连接失败: {e}"),
        }),
    }

    let t3 = Instant::now();
    match client
        .get(&resolved_swf)
        .header(reqwest::header::REFERER, OFFICIAL_PLAY_PAGE)
        .header(reqwest::header::RANGE, "bytes=0-15")
        .send()
    {
        Ok(r) if r.status().is_success() || r.status().as_u16() == 206 => {
            let bytes = r.bytes().unwrap_or_default();
            let magic_ok = is_valid_swf_header(&bytes);
            items.push(NetworkProbeItem {
                name: "主程序资源服 (start*.swf)".to_string(),
                ok: magic_ok,
                latency_ms: t3.elapsed().as_millis() as u64,
                detail: if magic_ok {
                    format!("校验通过 ({})", String::from_utf8_lossy(&bytes[0..3]))
                } else {
                    "文件头不是有效 SWF".to_string()
                },
            });
        }
        Ok(r) => items.push(NetworkProbeItem {
            name: "主程序资源服 (start*.swf)".to_string(),
            ok: false,
            latency_ms: t3.elapsed().as_millis() as u64,
            detail: format!("HTTP {}", r.status().as_u16()),
        }),
        Err(e) => items.push(NetworkProbeItem {
            name: "主程序资源服 (start*.swf)".to_string(),
            ok: false,
            latency_ms: t3.elapsed().as_millis() as u64,
            detail: format!("连接失败: {e}"),
        }),
    }

    let ok_count = items.iter().filter(|i| i.ok).count();
    let all_ok = ok_count == items.len();
    NetworkProbeReport {
        summary: format!("网络诊断完成：{ok_count}/{} 项正常", items.len()),
        all_ok,
        items,
    }
}
