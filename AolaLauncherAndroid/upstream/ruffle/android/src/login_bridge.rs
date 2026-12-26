//! Android ExternalInterface login bridge ported from Windows `desktop/login_bridge.rs`.
//!
//! `start~*.swf` reads its login session via `ExternalInterface.call(...)` (`getHref`, `getCookie`,
//! `getQS`, `getU`, `getCode`, `isReg`, `isChrome80CookieIssueUser`, `showWebLogin`, etc.).

use crate::backends::AndroidUserEvent;
use ruffle_core::context::UpdateContext;
use ruffle_core::external::{ExternalInterfaceProvider, Value as ExternalValue};
use std::sync::{Arc, RwLock};
use url::Url;
use winit::event_loop::EventLoopProxy;

pub const DEFAULT_GAME_PAGE: &str = "https://aola.100bt.com/play/play.html";
pub const DESKTOP_CHROME_124_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

#[derive(Clone, Debug)]
pub struct AndroidLoginSession {
    pub callback_href: Url,
    pub aola_cookies: Vec<(String, String)>,
}

impl AndroidLoginSession {
    pub fn from_scoped(callback_url: &str, scoped_cookies: Option<&str>) -> Self {
        let callback_href = Url::parse(callback_url)
            .ok()
            .filter(|u| {
                u.scheme() == "https"
                    && u.host_str()
                        .is_some_and(|h| h.eq_ignore_ascii_case("aola.100bt.com"))
                    && u.path().starts_with("/play/")
            })
            .unwrap_or_else(|| Url::parse(DEFAULT_GAME_PAGE).expect("valid default URL"));

        let mut aola_cookies = Vec::new();
        if let Some(raw) = scoped_cookies {
            let trimmed = raw.trim();
            if let Some(rest) = trimmed.strip_prefix("@SCOPED_COOKIES_V1") {
                for line in rest.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Some((origin_str, cookie_header)) = line.split_once('\t') else {
                        continue;
                    };
                    let Ok(origin_url) = Url::parse(origin_str.trim()) else {
                        continue;
                    };
                    let host_ok = origin_url.host_str().is_some_and(|h| {
                        h.eq_ignore_ascii_case("aola.100bt.com")
                            || h.eq_ignore_ascii_case("100bt.com")
                    });
                    if !host_ok {
                        continue;
                    }
                    parse_cookie_pairs(cookie_header, &mut aola_cookies);
                }
            } else {
                parse_cookie_pairs(trimmed, &mut aola_cookies);
            }
        }

        Self {
            callback_href,
            aola_cookies,
        }
    }

    pub fn query_value(&self, key: &str) -> ExternalValue {
        let Some(raw) = self.callback_href.query().filter(|q| !q.is_empty()) else {
            return ExternalValue::Null;
        };
        for item in raw.split('&') {
            let mut parts = item.splitn(2, '=');
            if parts.next() == Some(key) {
                return ExternalValue::from(parts.next().unwrap_or("").to_owned());
            }
        }
        ExternalValue::Undefined
    }

    pub fn cookie_value(&self, key: &str) -> ExternalValue {
        let Some((_, v)) = self.aola_cookies.iter().find(|(k, _)| k == key) else {
            return ExternalValue::Null;
        };
        let encoded = format!("v={}", v.replace('+', "%2B").replace('&', "%26"));
        let decoded = url::form_urlencoded::parse(encoded.as_bytes())
            .next()
            .map(|(_, val)| val.into_owned())
            .unwrap_or_else(|| v.clone());
        ExternalValue::from(decoded)
    }
}

fn parse_cookie_pairs(header: &str, out: &mut Vec<(String, String)>) {
    for part in header.split(';') {
        let pair = part.trim();
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if k.is_empty() {
            continue;
        }
        if out.iter().any(|(ek, _)| ek == k) {
            continue;
        }
        out.push((k.to_string(), v.to_string()));
    }
}

pub fn normalize_login_url(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if let Some(idx) = lower.find("action=startgame") {
        let mut out = String::with_capacity(raw.len());
        out.push_str(&raw[..idx]);
        out.push_str("action=login");
        out.push_str(&raw[idx + "action=startgame".len()..]);
        return out;
    }
    raw.to_string()
}

pub struct AndroidExternalInterfaceProvider {
    pub session: Arc<RwLock<Option<AndroidLoginSession>>>,
    pub proxy: EventLoopProxy<AndroidUserEvent>,
    pub session_id: i64,
    pub lookup_flags: std::cell::Cell<i32>,
    pub spoof_url: Option<Url>,
}

fn is_location_href(code: &str) -> bool {
    matches!(
        code,
        "document.location.href" | "window.location.href" | "top.location.href"
    )
}

impl ExternalInterfaceProvider for AndroidExternalInterfaceProvider {
    fn call_method(
        &self,
        context: &mut UpdateContext<'_>,
        name: &str,
        args: &[ExternalValue],
    ) -> ExternalValue {
        let root_url = context.root_swf.url();
        let is_official_start = root_url.starts_with("https://aola.100bt.com/play/start")
            && root_url.ends_with(".swf");

        let first = args.first();
        let argument = match first {
            Some(ExternalValue::List(items)) if items.len() == 1 => items.first(),
            other => other,
        };

        if is_official_start {
            match name {
                "getHref" | "getWindowLocationHref" => {
                    let href = self
                        .session
                        .read()
                        .ok()
                        .and_then(|s| s.as_ref().map(|x| x.callback_href.to_string()))
                        .unwrap_or_else(|| DEFAULT_GAME_PAGE.to_string());
                    return ExternalValue::from(href);
                }
                "getHost" => return ExternalValue::from("aola.100bt.com"),
                "getDomain" => return ExternalValue::from("100bt.com"),
                "getDevice" => return ExternalValue::from("PC"),
                "getSN" | "getRef" | "getFrom" => return ExternalValue::from(""),
                "getUserAgent" => return ExternalValue::from(DESKTOP_CHROME_124_UA.to_ascii_lowercase()),
                "isChrome80CookieIssueUser" => return ExternalValue::Bool(false),
                "addCookieFromAs" | "addCookie" => {
                    let items: Vec<&ExternalValue> = match first {
                        Some(ExternalValue::List(list)) => list.iter().collect(),
                        _ => args.iter().collect(),
                    };
                    if let (Some(ExternalValue::String(k)), Some(ExternalValue::String(v))) =
                        (items.first(), items.get(1))
                        && let Ok(mut guard) = self.session.write()
                        && let Some(sess) = guard.as_mut()
                    {
                        if let Some(existing) = sess.aola_cookies.iter_mut().find(|(ek, _)| ek == k) {
                            existing.1 = v.clone();
                        } else {
                            sess.aola_cookies.push((k.clone(), v.clone()));
                        }
                    }
                    return ExternalValue::Undefined;
                }
                "delCookie" => {
                    if let Some(ExternalValue::String(k)) = argument
                        && let Ok(mut guard) = self.session.write()
                        && let Some(sess) = guard.as_mut()
                    {
                        sess.aola_cookies.retain(|(ek, _)| ek != k);
                    }
                    return ExternalValue::Undefined;
                }
                "getQS" | "getU" | "getCode" | "isReg" => {
                    let key = match name {
                        "getU" => "u",
                        "getCode" => "code",
                        "isReg" => "reg",
                        _ => match argument {
                            Some(ExternalValue::String(k)) => k.as_str(),
                            _ => return ExternalValue::Null,
                        },
                    };
                    let val = self
                        .session
                        .read()
                        .ok()
                        .and_then(|s| s.as_ref().map(|x| x.query_value(key)))
                        .unwrap_or(ExternalValue::Null);
                    let present = !matches!(val, ExternalValue::Null | ExternalValue::Undefined);
                    return if name == "isReg" {
                        ExternalValue::Bool(present)
                    } else {
                        val
                    };
                }
                "getCookie" => {
                    let Some(ExternalValue::String(key)) = argument else {
                        return ExternalValue::Null;
                    };
                    let value = self
                        .session
                        .read()
                        .ok()
                        .and_then(|s| s.as_ref().map(|x| x.cookie_value(key)))
                        .unwrap_or(ExternalValue::Null);
                    let hit = !matches!(value, ExternalValue::Null | ExternalValue::Undefined);
                    self.lookup_flags.set(
                        self.lookup_flags.get() | if hit { 1 } else { 2 },
                    );
                    if self.lookup_flags.get() <= 3 {
                        crate::append_engine_trace(&format!("ext_cookie key={key} hit={hit}"));
                    }
                    return value;
                }
                "showWebLogin" => {
                    tracing::info!("Aola SWF invoked ExternalInterface.showWebLogin");
                    crate::append_engine_trace(&format!("ext_show_web_login flags={}", self.lookup_flags.get()));
                    let target = match argument {
                        Some(ExternalValue::String(s)) if s.len() <= 8192 => normalize_login_url(s),
                        _ => String::new(),
                    };
                    let _ = self.proxy.send_event(AndroidUserEvent::GameLogin(
                        self.session_id,
                        target,
                        self.lookup_flags.get(),
                    ));
                    return ExternalValue::Undefined;
                }
                "addHttpReqFailLog"
                | "addIOErrorLog"
                | "addSocketConnectFailLog"
                | "sendResourceData"
                | "setCurWindow" => return ExternalValue::Undefined,
                "getCurWindow" => return ExternalValue::from("game"),
                _ => {}
            }
        }

        if let Some(ref url) = self.spoof_url
            && let Some(stripped) = name.strip_suffix(".toString")
            && is_location_href(stripped)
        {
            return url.to_string().into();
        }

        if name == "eval" {
            if let [ExternalValue::String(code)] = args
                && is_location_href(code)
            {
                let href = self
                    .session
                    .read()
                    .ok()
                    .and_then(|s| s.as_ref().map(|x| x.callback_href.to_string()))
                    .or_else(|| self.spoof_url.as_ref().map(|u| u.to_string()))
                    .unwrap_or_else(|| DEFAULT_GAME_PAGE.to_string());
                return ExternalValue::String(href);
            }
            return ExternalValue::Undefined;
        }

        ExternalValue::Undefined
    }

    fn on_callback_available(&self, _name: &str) {}

    fn get_id(&self) -> Option<String> {
        Some("aolaFlash".to_string())
    }
}
