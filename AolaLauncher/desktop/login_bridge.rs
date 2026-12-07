use ruffle_core::external::Value;
use ruffle_frontend_utils::content::ContentDescriptor;
use crate::{custom_event::RuffleEvent, player::LaunchOptions};
use std::{cell::RefCell, io::Read, process::{Command, Stdio}, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}, time::Duration};
use url::Url;
use winit::event_loop::EventLoopProxy;

const GAME_PAGE: &str = "https://aola.100bt.com/play/play.html";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

// The official page splits location.search without form-url-decoding.
fn query(href: &Url, key: &str) -> Value {
    let Some(raw) = href.query().filter(|q| !q.is_empty()) else { return Value::Null };
    for item in raw.split('&') {
        let mut parts = item.split('=');
        if parts.next() == Some(key) {
            return Value::from(parts.next().unwrap_or("").to_owned());
        }
    }
    Value::Undefined
}

fn note(message: &str) {
    use std::io::Write;
    if let Some(path) = std::env::var_os("AOLA_LOGIN_STAGE_LOG")
        && let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(out, "{message}");
    }
}

fn stage(message: &'static str) {
    note(message);
}

// Never log cookie values: describe the payload only by its own error report.
fn describe(payload: &[u8]) -> String {
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return format!("登录窗口没有输出可读凭据（{} 字节）", payload.len());
    };
    match data["error"].as_str() {
        Some(error) => format!(
            "登录窗口报告失败（{}）：{error}",
            data["stage"].as_str().unwrap_or("unknown")
        ),
        None => "登录回跳未通过校验：地址必须是 https://aola.100bt.com/play/play.html".to_owned(),
    }
}

pub struct Session {
    href: Url,
    cookies: Vec<(String, String)>,
}

impl Session {
    fn read(bytes: &[u8]) -> Option<Self> {
        let data: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let href = Url::parse(data["href"].as_str()?).ok()?;
        if href.scheme() != "https" || href.host_str() != Some("aola.100bt.com")
            || href.port().is_some() || href.path() != "/play/play.html"
            || !href.username().is_empty() || href.password().is_some() {
            return None;
        }
        let cookies = data["cookies"].as_array()?.iter().filter_map(|c| {
            Some((c["name"].as_str()?.to_owned(), c["value"].as_str()?.to_owned()))
        }).collect();
        Some(Self { href, cookies })
    }
}

thread_local! { static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) }; }
thread_local! { static SKIPPED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
thread_local! { static RESTORED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

// The launcher runs the login window before starting the player and hands the resulting session
// over in a file, so the movie is already authenticated on its first frame.
fn restore() {
    let first = RESTORED.with(|done| { let seen = done.get(); done.set(true); !seen });
    if !first || SESSION.with_borrow(|session| session.is_some()) {
        return;
    }
    let bytes = if std::env::var_os("AOLA_SESSION_STDIN").is_some_and(|value| value == "1") {
        let mut bytes = Vec::new();
        if std::io::stdin().lock().take(262145).read_to_end(&mut bytes).is_err() || bytes.len() > 262144 {
            stage("launcher session pipe failed");
            return;
        }
        bytes
    } else {
        let Some(path) = std::env::var_os("AOLA_SESSION_FILE") else { return; };
        let Ok(bytes) = std::fs::read(path) else { return; };
        bytes
    };
    if let Some(session) = Session::read(&bytes) {
        stage("session restored from launcher");
        SESSION.with_borrow_mut(|current| *current = Some(session));
    } else {
        stage("launcher session failed validation");
    }
}

pub fn accept(session: Session) {
    stage("callback accepted; reloading movie");
    SESSION.with_borrow_mut(|current| *current = Some(session));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_official_flash_callback() {
        let data = serde_json::json!({
            "href": "https://aola.100bt.com/play/play.html?webLogin_src=test",
            "cookies": [{"name":"testCookie","value":"testValue"}]
        });
        let session = Session::read(&serde_json::to_vec(&data).unwrap()).unwrap();
        assert_eq!(session.href.query(), Some("webLogin_src=test"));
        assert_eq!(session.cookies, vec![("testCookie".into(), "testValue".into())]);
        for href in ["https://aola.100bt.com/h5/", "https://aola.100bt.com.example.org/play/play.html"] {
            let mut rejected = data.clone();
            rejected["href"] = href.into();
            assert!(Session::read(&serde_json::to_vec(&rejected).unwrap()).is_none());
        }
    }
}

pub struct LoginBridge {
    pub event_loop: EventLoopProxy<RuffleEvent>,
    pub movie: ContentDescriptor,
    pub options: LaunchOptions,
    pub busy: Arc<AtomicBool>,
}

pub fn call(bridge: &LoginBridge, movie: &str, name: &str, args: &[Value]) -> Option<Value> {
    restore();
    if !movie.starts_with("https://aola.100bt.com/play/start") || !movie.ends_with(".swf") {
        // A silently ignored call is indistinguishable from a missing one in the log, and a
        // child SWF that fails this check would never reach the handlers below.
        SKIPPED.with(|count| {
            if count.get() < 5 {
                count.set(count.get() + 1);
                stage("external call ignored");
            }
        });
        return None;
    }
    let method = match name {
        "getHref"|"getCookie"|"getQS"|"getU"|"getCode"|"isReg"|"getSN"|"getRef"|"getFrom"|
        "showWebLogin"|"isChrome80CookieIssueUser"|"eval"|
        "getUserAgent"|"getWindowLocationHref"|"getCurWindow"|"setCurWindow"|
        "addHttpReqFailLog"|"addIOErrorLog"|"addSocketConnectFailLog"|"sendResourceData" => name,
        _ => "other",
    };
    let first = args.first();
    let argument_type = match first {
        Some(Value::List(_)) => "array", Some(Value::String(_)) => "string",
        Some(Value::Null) => "null", Some(Value::Undefined) | None => "undefined",
        Some(Value::Object(_)) => "object", Some(Value::Number(_)) => "number",
        Some(Value::Bool(_)) => "boolean",
    };
    // The page compares keys and concatenates the login URL using JS string coercion.
    // A single-element Array containing a string has that string as its JS value.
    let argument = match first {
        Some(Value::List(items)) if items.len() == 1 => items.first(),
        value => value,
    };
    note(&format!("external method={} argc={} first={argument_type}",
        method, args.len()));
    if std::env::var_os("AOLA_DIAGNOSTIC_ENTRY_LOAD").is_some_and(|value| value == "1") {
        tracing::info!(target: "aola_transport", "external during load method={} argument_type={}", method, argument_type);
    }
    match name {
        "getHref" => Some(SESSION.with_borrow(|s| Value::from(s.as_ref().map_or(GAME_PAGE, |s| s.href.as_str()).to_owned()))),
        "getSN" | "getRef" | "getFrom" => Some(Value::from("")),
        "getQS" | "getU" | "getCode" | "isReg" => Some(SESSION.with_borrow(|s| {
            let key = match name {
                "getU" => "u", "getCode" => "code", "isReg" => "reg",
                _ => match argument { Some(Value::String(key)) => key.as_str(), _ => return Value::Null },
            };
            let value = s.as_ref().map_or(Value::Null, |session| query(&session.href, key));
            let present = !matches!(value, Value::Null | Value::Undefined);
            stage(if present { "query lookup: present" } else { "query lookup: missing" });
            if name == "isReg" { Value::Bool(present) } else { value }
        })),
        "getCookie" => Some(SESSION.with_borrow(|session| {
            let (Some(session), Some(Value::String(key))) = (session.as_ref(), argument) else { return Value::Null; };
            let value = session.cookies.iter().find(|(k, _)| k == key).map(|(_, v)| {
                    // Match decodeURIComponent without treating literal '+' as a space.
                    let encoded = format!("v={}", v.replace('+', "%2B").replace('&', "%26"));
                    url::form_urlencoded::parse(encoded.as_bytes()).next().unwrap().1.into_owned()
                });
            stage(if value.is_some() { "cookie lookup: present" } else { "cookie lookup: missing" });
            
            value.map_or(Value::Null, Value::from)
        })),
        "isChrome80CookieIssueUser" => Some(Value::Bool(false)),
        "showWebLogin" => {
            stage(if SESSION.with_borrow(|s| s.is_some()) { "login requested after callback" } else { "initial login requested" });
            let target = match argument {
                Some(Value::String(s)) if !s.trim().is_empty() => s.as_str(),
                _ => "https://account.100bt.com/game/auth/login.html?gameName=aola&redirect=https%3A%2F%2Faola.100bt.com%2Fplay%2Fplay.html%3FwebLogin_src%3D%26webLogin_site%3D&action=login&platform=100bt&showReturn=false",
            };
            if bridge.busy.swap(true, Ordering::AcqRel) { return Some(Value::Undefined); }
            let event_loop = bridge.event_loop.clone();
            let movie = bridge.movie.clone();
            let options = bridge.options.clone();
            let busy = Arc::downgrade(&bridge.busy);
            let target = target.to_owned();
            std::thread::spawn(move || {
                let result = std::env::current_exe().and_then(|p| Command::new(p.with_file_name("aola-login.exe"))
                    .env("AOLA_LOGIN_TARGET", target).stdout(Stdio::piped()).spawn());
                match result {
                    Ok(mut window) => {
                        // Read on a worker so a window that never finishes logging in cannot
                        // hold `busy` forever and silently swallow every later attempt.
                        let mut stdout = window.stdout.take();
                        let (sender, receiver) = mpsc::channel();
                        std::thread::spawn(move || {
                            let mut payload = Vec::new();
                            if let Some(out) = stdout.as_mut() {
                                let _ = out.take(262145).read_to_end(&mut payload);
                            }
                            let _ = sender.send(payload);
                        });
                        let payload = receiver.recv_timeout(LOGIN_TIMEOUT).ok();
                        let _ = window.kill();
                        let _ = window.wait();
                        if let Some(busy) = busy.upgrade() {
                            busy.store(false, Ordering::Release);
                            match payload {
                                None => note("login window timed out; killed"),
                                Some(ref bytes) if bytes.len() > 262144 => note("login window output too large"),
                                Some(bytes) => match Session::read(&bytes) {
                                    Some(session) => {
                                        let _ = event_loop.send_event(RuffleEvent::AolaLogin(movie, Box::new(options), session));
                                    }
                                    None => {
                                        let reason = describe(&bytes);
                                        note(&format!("no valid callback received: {reason}"));
                                        tracing::warn!("{reason}");
                                    }
                                },
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(busy) = busy.upgrade() { busy.store(false, Ordering::Release); }
                        note(&format!("failed to start login window: {error}"));
                        tracing::error!("无法打开官方登录窗口: {error}");
                    }
                }
            });
            Some(Value::Undefined)
        }
        _ => None,
    }
}
