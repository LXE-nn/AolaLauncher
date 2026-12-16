mod asset_trace;
mod fetch;
mod resource_dump;

use crate::backends::navigator::fetch::{Response, ResponseBody};
use crate::content::PlayingContent;
use async_channel::{Receiver, Sender, TryRecvError};
use async_io::Timer;
use futures_lite::FutureExt;
use reqwest::{Proxy, cookie, header};
use ruffle_core::backend::navigator::{
    ErrorResponse, NavigationMethod, NavigatorBackend, OwnedFuture, Request, SocketMode,
    SuccessResponse, async_return, create_fetch_error, get_encoding,
};
use ruffle_core::indexmap::IndexMap;
use ruffle_core::loader::Error;
use ruffle_core::socket::{ConnectionState, SocketAction, SocketHandle};
use std::collections::HashSet;
use std::fs::File;
use std::future::Future;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::warn;
use url::{ParseError, Url};

mod socket_preamble;
mod flash_policy;

async fn read_socket_preamble(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    while bytes.len() < 8192 {
        match tokio::time::timeout(Duration::from_millis(400), stream.read(&mut chunk)).await {
            Ok(Ok(length)) if length > 0 => {
                bytes.extend_from_slice(&chunk[..length]);
                if socket_preamble::payload_offset(&bytes).is_some() {
                    break;
                }
            }
            _ => break,
        }
    }
    let offset = socket_preamble::payload_offset(&bytes).unwrap_or(0);
    let pending = bytes.split_off(offset);
    tracing::info!(target: "aola_transport", "connected policy_bytes={} pending_bytes={}", offset, pending.len());
    (pending, offset > 0)
}

pub trait NavigatorInterface: Clone + Send + 'static {
    fn navigate_to_website(&self, url: Url);

    fn open_file(&self, path: &Path) -> impl std::future::Future<Output = io::Result<File>> + Send;

    fn confirm_socket(
        &self,
        host: &str,
        port: u16,
    ) -> impl std::future::Future<Output = bool> + Send;
}

pub trait FutureSpawner<Err> {
    fn spawn(&self, future: OwnedFuture<(), Err>);
}

/// Implementation of `NavigatorBackend` for non-web environments that can call
/// out to a web browser.
pub struct ExternalNavigatorBackend<F: FutureSpawner<Error>, I: NavigatorInterface> {
    /// Sink for tasks sent to us through `spawn_future`.
    future_spawner: F,

    /// The url to use for all relative fetches.
    base_url: Url,

    // Client to use for network requests
    client: Option<Rc<reqwest::Client>>,

    socket_allowed: HashSet<String>,

    socket_mode: SocketMode,

    upgrade_to_https: bool,

    content: Rc<PlayingContent>,

    interface: I,
}

impl<F: FutureSpawner<Error>, I: NavigatorInterface> ExternalNavigatorBackend<F, I> {
    /// Construct a navigator backend with fetch and async capability.
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        mut base_url: Url,
        referer: Option<Url>,
        cookie: Option<String>,
        future_spawner: F,
        proxy: Option<Url>,
        upgrade_to_https: bool,
        socket_allowed: HashSet<String>,
        socket_mode: SocketMode,
        content: Rc<PlayingContent>,
        interface: I,
    ) -> Self {
        let mut builder = reqwest::ClientBuilder::new()
            .cookie_store(true)
            .user_agent(concat!(
                "Ruffle/",
                env!("CARGO_PKG_VERSION"),
                " (https://ruffle.rs)"
            ));

        if let Some(referer) = referer {
            let mut headers = header::HeaderMap::new();
            headers.insert(header::REFERER, referer.to_string().parse().unwrap());
            builder = builder.default_headers(headers);
        }

        if let Some(cookie) = cookie {
            let cookie_jar = cookie::Jar::default();
            cookie_jar.add_cookie_str(&cookie, &base_url);
            let cookie_store = std::sync::Arc::new(cookie_jar);
            builder = builder.cookie_provider(cookie_store)
        }

        if let Some(proxy) = proxy {
            match Proxy::all(proxy.clone()) {
                Ok(proxy) => {
                    builder = builder.proxy(proxy);
                }
                Err(e) => {
                    tracing::error!("Couldn't configure proxy {proxy}: {e}")
                }
            }
        }

        let client = builder.build().ok().map(Rc::new);

        // Force replace the last segment with empty. //

        if let Ok(mut base_url) = base_url.path_segments_mut() {
            base_url.pop().pop_if_empty().push("");
        }

        Self {
            future_spawner,
            client,
            base_url,
            upgrade_to_https,
            socket_allowed,
            socket_mode,
            content,
            interface,
        }
    }
}

impl<F: FutureSpawner<Error> + 'static, I: NavigatorInterface> NavigatorBackend
    for ExternalNavigatorBackend<F, I>
{
    fn navigate_to_url(
        &self,
        url: &str,
        _target: &str,
        vars_method: Option<(NavigationMethod, IndexMap<String, String>)>,
    ) {
        //TODO: Should we return a result for failed opens? Does Flash care?

        //NOTE: Flash desktop players / projectors ignore the window parameter,
        //      unless it's a `_layer`, and we shouldn't handle that anyway.
        let mut parsed_url = match self.resolve_url(url) {
            Ok(parsed_url) => parsed_url,
            Err(e) => {
                tracing::error!(
                    "Could not parse URL because of {}, the corrupt URL was: {}",
                    e,
                    url
                );
                return;
            }
        };

        let modified_url = match vars_method {
            Some((_, query_pairs)) if !query_pairs.is_empty() => {
                {
                    //lifetime limiter because we don't have NLL yet
                    let mut modifier = parsed_url.query_pairs_mut();

                    for (k, v) in query_pairs.iter() {
                        modifier.append_pair(k, v);
                    }
                }

                parsed_url
            }
            _ => parsed_url,
        };

        if modified_url.scheme() == "javascript" {
            tracing::warn!(
                "SWF tried to run a script on desktop, but javascript calls are not allowed"
            );
            return;
        }

        self.interface.navigate_to_website(modified_url);
    }

    fn fetch(&self, request: Request) -> OwnedFuture<Box<dyn SuccessResponse>, ErrorResponse> {
        // TODO: honor sandbox type (local-with-filesystem, local-with-network, remote, ...)
        let mut processed_url = match self.resolve_url(request.url()) {
            Ok(url) => url,
            Err(e) => {
                return async_return(Err(create_fetch_error(request.url(), e)));
            }
        };

        if matches!(request.method(), NavigationMethod::Get) {
            ruffle_core::aola_local_appearance::record_url(processed_url.as_str());
        }
        if processed_url.scheme() == "https" && processed_url.host_str() == Some("aola.100bt.com")
            && std::env::var("AOLA_START_URL").ok().as_deref() == Some(processed_url.as_str())
            && let Some(file) = std::env::var_os("AOLA_START_FILE") {
            let response: Box<dyn SuccessResponse> = Box::new(Response {
                url: processed_url.to_string(), response_body: ResponseBody::File(std::fs::read(file)),
                trace_id: None,
                trace_asset: None,
                resource_dump: None,
                text_encoding: None, status: 200, redirected: false,
            });
            return async_return(Ok(response));
        }

        // === MyPro 式 SWF 替换（2026-12-05 移植）===
        // MyPro 启动日志：`OVERRIDES installed 8 embedded SWF modules`，
        // 它把 8 个游戏 SWF 换成自己改过的版本（解锁判定、socket 通讯、战斗等）。
        // 我们此前完全没有这套机制——跑的是官方原版 SWF，所以出现
        // 「章节进度 30/30 却显示未解锁」这类差异。
        //
        // 规则来自 MyPro 二进制的字符串表，顺序与 embed SWF 一一对应：
        //   /play/start.swf                       → start.swf
        //   /play/material/materialservice.swf    → materialservice.swf
        //   /play/library/socketclient.swf        → socket.swf
        //   /play/pet/petfightnew/fight.swf       → fight.swf
        //   /play/common/battleeffmv.swf          → battleeffmv.swf
        //   /play/common/common.swf               → common.swf
        //   /play/pet/petfightnew_startmv.swf     → fightload.swf
        //   /play/gpet/shenbing/shenbingmovie.swf → shenbingmovie.swf
        //
        // 文件放在 ruffle_desktop.exe 同目录的 `overrides/` 下。
        // `AOLA_NO_OVERRIDES=1` 可整体关闭，做 A/B。
        {
            // 2026-12-05 修正：真实 URL 带版本号波浪号，如
            // `/play/library/socketclient~2026102936286521.swf`。
            // MyPro 的匹配串是**不含 .swf 的路径前缀**（`socketclient`），
            // 我们第一版写成 `socketclient.swf` 所以一条都没命中。
            // 这里用实际 URL 中出现的前缀来匹配。
            static OVERRIDES: &[(&str, &str)] = &[
                ("/play/library/socketclient~", "socket.swf"),
                ("/play/material/materialservice~", "materialservice.swf"),
                ("/play/pet/petfightnew~", "fight.swf"),
                ("/play/common/battleeffmv~", "battleeffmv.swf"),
                // 2026-12-05 实测：common.swf 替换后游戏卡在加载界面，
                // 日志在 served local override SWF 后直接停止。这条不可用，已移除。
                // ("/play/library/common~", "common.swf"),
                ("/play/pet/petfightnew_startmv~", "fightload.swf"),
                ("/play/gpet/shenbing/shenbingmovie~", "shenbingmovie.swf"),
                // `start` 不在此列：入口 SWF 已由上面的 AOLA_START_FILE 处理，
                // 且 `/play/start~` 会误匹配 `yunyingstart~`。
            ];
            // 2026-12-05：整套 override 默认关闭。已实测 common.swf 会让游戏
            // 卡在加载界面；其余几条也未验证。显式 `AOLA_OVERRIDES=1` 才启用，
            // 逐条 A/B 用；`AOLA_NO_OVERRIDES=1` 是全局硬关闭。
            let overrides_on = std::env::var_os("AOLA_OVERRIDES").is_some_and(|v| v == "1");
            let no_overrides = std::env::var_os("AOLA_NO_OVERRIDES").is_some_and(|v| v == "1");
            if overrides_on && !no_overrides && processed_url.scheme() == "https" {
                let url = processed_url.as_str();
                // 诊断：把所有 HTTPS 请求打出来，确认 override 规则要匹配的真实 URL。
                // 只打含 .swf 的，量很小。
                if url.contains(".swf") && std::env::var_os("AOLA_FETCH_URL_LOG").is_some_and(|v| v == "1") {
                    tracing::info!(target: "aola_transport", kind = "fetch_url", url = %url, "SWF fetch URL");
                }
                let dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|p| p.to_path_buf()));
                if let Some(dir) = dir {
                    for (part, file) in OVERRIDES {
                        if url.contains(part) {
                            let path = dir.join("overrides").join(file);
                            if let Ok(bytes) = std::fs::read(&path) {
                                tracing::info!(
                                    target: "aola_transport", kind = "override",
                                    url = %url, file = %file, bytes = bytes.len(),
                                    "served local override SWF"
                                );
                                let response: Box<dyn SuccessResponse> = Box::new(Response {
                                    url: processed_url.to_string(),
                                    response_body: ResponseBody::File(Ok(bytes)),
                                    trace_id: None, trace_asset: None, resource_dump: None,
                                    text_encoding: None, status: 200, redirected: false,
                                });
                                return async_return(Ok(response));
                            }
                        }
                    }
                }
            }
        }

        let client = self.client.clone();

        match processed_url.scheme() {
            "file" => {
                let content = self.content.clone();
                let interface = self.interface.clone();
                Box::pin(async move {
                    // We send the original url (including query parameters)
                    // back to ruffle_core in the `Response`
                    let response_url = processed_url.clone();
                    // Flash supports query parameters with local urls.
                    // SwfMovie takes care of exposing those to ActionScript -
                    // when we actually load a filesystem url, strip them out.
                    processed_url.set_query(None);

                    let contents = content.get_local_file(&processed_url, interface).await;

                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url: response_url.to_string(),
                        response_body: ResponseBody::File(contents),
                        trace_id: None,
                        trace_asset: None,
                        resource_dump: None,
                        text_encoding: None,
                        status: 0,
                        redirected: false,
                    });

                    Ok(response)
                })
            }
            _ => Box::pin(async move {
                let client = client.ok_or_else(|| ErrorResponse {
                    url: processed_url.to_string(),
                    error: Error::FetchError("Network unavailable".to_string()),
                })?;

                // Local disk cache fast-path for immutable versioned static assets (0ms network).
                if matches!(request.method(), NavigationMethod::Get) {
                    let url_str = processed_url.as_str();
                    let h5_on = ruffle_core::aola_h5_pet::is_enabled();
                    if let Some(source) = ruffle_core::aola_h5_pet::parse_plain_peticon_id(url_str)
                        .or_else(|| ruffle_core::aola_h5_pet::parse_petfighticon_id(url_str))
                    {
                        preload_pet_mod(source);
                    }
                    // 1) Already-upgraded H5 `petfighticon` / `plain_peticon` / `petskinbackground` / `/baricons/` SWF in h5-cache.
                    let h5_pre_cache_key = if h5_on
                        && let Some(source) = ruffle_core::aola_h5_pet::parse_petfighticon_id(url_str)
                        && ruffle_core::aola_h5_pet::resolve_pet_mod(source) == source
                        && ruffle_core::aola_local_appearance::icon(source, true).is_none()
                    {
                        Some(ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_pfi", url_str))
                    } else if h5_on
                        && let Some(source) = ruffle_core::aola_h5_pet::parse_plain_peticon_id(url_str)
                        && ruffle_core::aola_h5_pet::resolve_pet_mod(source) == source
                        && ruffle_core::aola_local_appearance::icon(source, false).is_none()
                    {
                        Some(ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_pi", url_str))
                    } else if h5_on
                        && let Some(bg_id) = ruffle_core::aola_h5_pet::parse_petskinbackground_id(url_str)
                        && ruffle_core::aola_h5_pet::resolve_poster_mod(bg_id).is_none()
                        && ruffle_core::aola_local_appearance::poster(bg_id).is_none()
                    {
                        Some(ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_bg", url_str))
                    } else if ruffle_core::aola_h5_pet::is_act_icon_enabled()
                        && url_str.contains("/baricons/")
                        && ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(url_str)
                    {
                        Some(ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_bar", url_str))
                    } else {
                        None
                    };
                    if let Some(swf_cache_key) = h5_pre_cache_key
                        && let Some(cached_swf) =
                            ruffle_core::aola_h5_pet::disk_cache_get(&swf_cache_key)
                    {
                        let response: Box<dyn SuccessResponse> = Box::new(Response {
                            url: url_str.to_string(),
                            response_body: ResponseBody::File(Ok(cached_swf)),
                            trace_id: None,
                            trace_asset: None,
                            resource_dump: None,
                            text_encoding: None,
                            status: 200,
                            redirected: false,
                        });
                        return Ok(response);
                    }
                    // 2) General versioned static game asset in swf-cache (excludes H5-upgraded
                    //    SWF families when H5 is enabled so their upgraders always run).
                    let has_local_visual = ruffle_core::aola_h5_pet::parse_petfighticon_id(url_str)
                        .is_some_and(|id| ruffle_core::aola_local_appearance::icon(id, true).is_some())
                        || ruffle_core::aola_h5_pet::parse_plain_peticon_id(url_str)
                            .is_some_and(|id| ruffle_core::aola_local_appearance::icon(id, false).is_some())
                        || ruffle_core::aola_h5_pet::parse_petskinbackground_id(url_str)
                            .is_some_and(|id| ruffle_core::aola_local_appearance::poster(id).is_some());
                    let is_h5_upgraded = h5_on
                        && (ruffle_core::aola_h5_pet::parse_petfighticon_id(url_str).is_some()
                            || ruffle_core::aola_h5_pet::parse_plain_peticon_id(url_str).is_some()
                            || ruffle_core::aola_h5_pet::parse_petskinbackground_id(url_str)
                                .is_some()
                            || (ruffle_core::aola_h5_pet::is_act_icon_enabled()
                                && url_str.contains("/baricons/")));
                    if !is_h5_upgraded && !has_local_visual
                        && ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(url_str)
                        && let Some(cached_bytes) =
                            ruffle_core::aola_h5_pet::static_cache_get(url_str)
                    {
                        if url_str.starts_with("https://aola.100bt.com/play/config")
                            && url_str.contains(".xml")
                        {
                            let xml_bytes = cached_bytes.clone();
                            std::thread::Builder::new()
                                .name("aola-config-xml-parse".to_string())
                                .spawn(move || {
                                    ruffle_core::aola_packet_tap::ingest_official_config_xml(
                                        &xml_bytes,
                                    );
                                })
                                .ok();
                        } else if url_str.starts_with("https://aola.100bt.com/play/sceneitem")
                            && url_str.contains(".xml")
                        {
                            let xml_bytes = cached_bytes.clone();
                            std::thread::Builder::new()
                                .name("aola-sceneitem-xml-parse".to_string())
                                .spawn(move || {
                                    ruffle_core::aola_packet_tap::ingest_official_sceneitem_xml(
                                        &xml_bytes,
                                    );
                                })
                                .ok();
                        }
                        maybe_spawn_spine_fetch(url_str, &client);
                        let response: Box<dyn SuccessResponse> = Box::new(Response {
                            url: url_str.to_string(),
                            response_body: ResponseBody::File(Ok(cached_bytes)),
                            trace_id: None,
                            trace_asset: None,
                            resource_dump: None,
                            text_encoding: None,
                            status: 200,
                            redirected: false,
                        });
                        return Ok(response);
                    }
                }

                let mut request_builder = match request.method() {
                    NavigationMethod::Get => client.get(processed_url.clone()),
                    NavigationMethod::Post => client.post(processed_url.clone()),
                };
                let (body_data, mime) = request.body().clone().unwrap_or_default();
                for (name, val) in request.headers().iter() {
                    request_builder = request_builder.header(name, val);
                }
                request_builder = request_builder.header("Content-Type", &mime);

                request_builder = request_builder.body(body_data);

                let trace = std::env::var_os("AOLA_DIAGNOSTIC_ENTRY_LOAD").is_some_and(|value| value == "1").then(|| {
                    use std::sync::atomic::{AtomicUsize, Ordering};
                    static NEXT: AtomicUsize = AtomicUsize::new(1);
                    let id = NEXT.fetch_add(1, Ordering::Relaxed);
                    let kind = match processed_url.path().rsplit_once('.').map(|(_, extension)| extension) {
                        Some("swf") => "movie",
                        Some("xml" | "json" | "txt") => "config",
                        Some("png" | "jpg" | "webp") => "image",
                        _ => "other",
                    };
                    tracing::info!(target: "aola_transport", "resource start id={} kind={}", id, kind);
                    id
                });
                let fetch_started = std::time::Instant::now();
                let response = spawn_tokio(request_builder.send()).await.map_err(|e| {
                    if let Some(id) = trace {
                        tracing::info!(target: "aola_transport", "resource error id={} timeout={} connect={}", id, e.is_timeout(), e.is_connect());
                    }
                    if let Some(path) = std::env::var_os("AOLA_LOGIN_STAGE_LOG")
                        && let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
                        use std::io::Write;
                        use std::error::Error as _;
                        let mut source = e.source();
                        let mut causes = Vec::new();
                        while let Some(err) = source {
                            let msg = err.to_string().to_ascii_lowercase();
                            causes.push(if msg.contains("dns") || msg.contains("resolve") { "resolution".to_owned() }
                                else if msg.contains("certificate") || msg.contains("tls") { "TLS".to_owned() }
                                else if let Some(io) = err.downcast_ref::<std::io::Error>() { format!("io {:?} {:?}",io.kind(),io.raw_os_error()) }
                                else if msg.contains("connect") { "connect".to_owned() } else { "transport".to_owned() });
                            source = err.source();
                        }
                        let _ = writeln!(file,"resource host={} timeout={} connect={} causes={:?}",processed_url.host_str().unwrap_or("unknown"),e.is_timeout(),e.is_connect(),causes);
                    }
                    let inner = if e.is_connect() {
                        Error::InvalidDomain(processed_url.to_string())
                    } else {
                        Error::FetchError(e.to_string())
                    };
                    ErrorResponse {
                        url: processed_url.to_string(),
                        error: inner,
                    }
                })?;

                let url = response.url().to_string();
                {
                    static LAUNCH_TIME: std::sync::OnceLock<std::time::Instant> =
                        std::sync::OnceLock::new();
                    let launch = *LAUNCH_TIME.get_or_init(std::time::Instant::now);
                    if launch.elapsed() <= std::time::Duration::from_secs(20) {
                        let ms = fetch_started.elapsed().as_millis();
                        if ms >= 300 {
                            tracing::info!(
                                target: "aola_transport",
                                ms = ms as u64,
                                cached = false,
                                url = %url,
                                "slow startup resource"
                            );
                        }
                    }
                }
                let text_encoding = response
                    .headers()
                    .get("Content-Type")
                    .and_then(|content_type| content_type.to_str().ok())
                    .and_then(get_encoding);
                let status = response.status().as_u16();
                if let Some(id) = trace {
                    tracing::info!(target: "aola_transport", "resource headers id={} status={}", id, status);
                }
                let redirected = *response.url() != processed_url;
                if !response.status().is_success() {
                    if let Some(path) = std::env::var_os("AOLA_LOGIN_STAGE_LOG")
                        && let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
                        use std::io::Write;
                        let _ = writeln!(file,"resource http status={} host={}",status,
                            processed_url.host_str().unwrap_or("unknown"));
                    }
                    let error = Error::HttpNotOk(
                        format!("Got {}", response.status()),
                        status,
                        redirected,
                        response.content_length().unwrap_or_default(),
                    );
                    return Err(ErrorResponse { url, error });
                }

                let trace_asset = if trace.is_some() && matches!(request.method(), NavigationMethod::Get) {
                    asset_trace::AssetTrace::for_url(response.url())
                } else {
                    None
                };
                let resource_dump = resource_dump::ResourceDump::for_url(response.url());

                if std::env::var_os("AOLA_ATTR_DIAG").is_some_and(|v| v == "1")
                    && url.ends_with(".swf")
                    && !url.contains("/peticon/")
                    && !url.contains("/baricons/")
                {
                    tracing::info!(target: "aola_attr_diag", kind = "swf_url", url = %url, "AOLA_ATTR_DIAG asset URL");
                }

                // Optional H5 HD pet portrait upgrade (isolated strictly to static `petfighticon` SWFs;
                // never touches login, cookies, or non-peticon requests).
                if matches!(request.method(), NavigationMethod::Get)
                    && let Some(pet_id) = ruffle_core::aola_h5_pet::parse_petfighticon_id(&url)
                    && (ruffle_core::aola_h5_pet::is_enabled()
                        || ruffle_core::aola_local_appearance::icon(pet_id, true).is_some())
                {
                    let local_icon = ruffle_core::aola_local_appearance::icon(pet_id, true);
                    let original_id = pet_id.to_owned();
                    let target_id = ruffle_core::aola_h5_pet::resolve_pet_mod(&original_id);
                    let is_mod = original_id != target_id;
                    let cache_identity = if is_mod { format!("{url}|target={target_id}") } else { url.clone() };
                    let swf_cache_key =
                        ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_pfi", &cache_identity);
                    if local_icon.is_none()
                        && let Some(cached_swf) = ruffle_core::aola_h5_pet::disk_cache_get(&swf_cache_key)
                    {
                        let response: Box<dyn SuccessResponse> = Box::new(Response {
                            url,
                            response_body: ResponseBody::File(Ok(cached_swf)),
                            trace_id: trace,
                            trace_asset,
                            resource_dump,
                            text_encoding,
                            status,
                            redirected,
                        });
                        return Ok(response);
                    }
                    let pet_id = target_id;
                    let need_half_fetch = is_mod || ruffle_core::aola_h5_pet::uses_legacy_pet_assets(&pet_id);
                    let (half_url, face_url) = ruffle_core::aola_h5_pet::h5_urls_for_pet(&pet_id);
                    let half_key = format!("pet_half_{pet_id}.png");
                    let face_key = format!("pet_face_{pet_id}.png");
                    let h5_client_half: reqwest::Client = (*client).clone();
                    let h5_client_face: reqwest::Client = (*client).clone();
                    let has_local_icon = local_icon.is_some();
                    let upgraded_result = spawn_tokio(async move {
                        let half_fut = async move {
                            if !need_half_fetch || has_local_icon {
                                return None;
                            }
                            if let Some(cached) = ruffle_core::aola_h5_pet::disk_cache_get(&half_key) {
                                return Some(cached);
                            }
                            let resp = h5_client_half
                                .get(&half_url)
                                .timeout(std::time::Duration::from_secs(3))
                                .send()
                                .await
                                .ok()?;
                            if !resp.status().is_success() {
                                return None;
                            }
                            let bytes = resp.bytes().await.ok()?.to_vec();
                            ruffle_core::aola_h5_pet::disk_cache_put(&half_key, &bytes);
                            Some(bytes)
                        };
                        let face_fut = async move {
                            match local_icon {
                                Some(bytes) => Some(bytes.to_vec()),
                                None => load_mod_face(h5_client_face, pet_id, face_url, face_key, is_mod).await,
                            }
                        };
                        let (orig_res, half_png, face_png) =
                            tokio::join!(response.bytes(), half_fut, face_fut);
                        let orig = orig_res?;
                        let effective_half = half_png.as_deref().or(face_png.as_deref());
                        let final_bytes = match ruffle_core::aola_h5_pet::upgrade_petfighticon_swf(
                            &orig,
                            effective_half,
                            face_png.as_deref(),
                        ) {
                            Some(upgraded) => {
                                if !has_local_icon {
                                    ruffle_core::aola_h5_pet::disk_cache_put(&swf_cache_key, &upgraded);
                                }
                                upgraded
                            }
                            None => orig.to_vec(),
                        };
                        Ok::<Vec<u8>, reqwest::Error>(final_bytes)
                    })
                    .await;
                    let final_bytes = upgraded_result.map_err(|e| ErrorResponse {
                        url: url.clone(),
                        error: Error::FetchError(e.to_string()),
                    })?;
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(final_bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                // Official H5 HD warehouse & pokedex plain peticon upgrade (`/play/peticon/peticon{id}.swf`).
                if matches!(request.method(), NavigationMethod::Get)
                    && let Some(pet_id) = ruffle_core::aola_h5_pet::parse_plain_peticon_id(&url)
                    && (ruffle_core::aola_h5_pet::is_enabled()
                        || ruffle_core::aola_local_appearance::icon(pet_id, false).is_some())
                {
                    let local_icon = ruffle_core::aola_local_appearance::icon(pet_id, false);
                    let pet_id = pet_id.to_owned();
                    ruffle_core::aola_h5_pet::record_known_pet(&pet_id, "");
                    let eff_id = ruffle_core::aola_h5_pet::resolve_pet_mod(&pet_id);
                    let can_cache_swf = local_icon.is_none()
                        && eff_id == pet_id
                        && ruffle_core::aola_h5_pet::is_enabled()
                        && ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(&url);
                    let (_, face_url) = ruffle_core::aola_h5_pet::h5_urls_for_pet(&eff_id);
                    let face_key = format!("pet_face_{eff_id}.png");
                    let h5_client: reqwest::Client = (*client).clone();
                    let upgraded_result = spawn_tokio(async move {
                        let is_mod = eff_id != pet_id;
                        let face_fut = async move {
                            match local_icon {
                                Some(bytes) => Some(bytes.to_vec()),
                                None => load_mod_face(h5_client, eff_id, face_url, face_key, is_mod).await,
                            }
                        };
                        let (orig_res, face_png) = tokio::join!(response.bytes(), face_fut);
                        let orig = orig_res?;
                        let final_bytes = face_png
                            .as_deref()
                            .and_then(|png| {
                                ruffle_core::aola_h5_pet::upgrade_plain_peticon_swf(&orig, png)
                            })
                            .unwrap_or_else(|| orig.to_vec());
                        Ok::<Vec<u8>, reqwest::Error>(final_bytes)
                    })
                    .await;
                    let final_bytes = upgraded_result.map_err(|e| ErrorResponse {
                        url: url.clone(),
                        error: Error::FetchError(e.to_string()),
                    })?;
                    if can_cache_swf {
                        let k = ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_pi", &url);
                        ruffle_core::aola_h5_pet::disk_cache_put(&k, &final_bytes);
                    }
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(final_bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                // Official H5 1600x934 HD skin poster/background upgrade + custom poster mod
                if matches!(request.method(), NavigationMethod::Get)
                    && let Some(bg_id) = ruffle_core::aola_h5_pet::parse_petskinbackground_id(&url)
                    && (ruffle_core::aola_h5_pet::is_enabled()
                        || ruffle_core::aola_local_appearance::poster(bg_id).is_some())
                {
                    let custom_poster = ruffle_core::aola_local_appearance::poster(bg_id);
                    let poster_mod = ruffle_core::aola_h5_pet::resolve_poster_mod(bg_id);
                    let can_cache_bg = custom_poster.is_none()
                        && poster_mod.is_none()
                        && ruffle_core::aola_h5_pet::is_enabled()
                        && ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(&url);
                    let eff_bg_id = match &poster_mod {
                        Some(ruffle_core::aola_h5_pet::PosterMod::Official(id)) => id.clone(),
                        _ => bg_id.to_string(),
                    };
                    let local_file = match poster_mod {
                        Some(ruffle_core::aola_h5_pet::PosterMod::LocalFile(p)) => Some(p),
                        _ => None,
                    };
                    let bg_urls = ruffle_core::aola_h5_pet::h5_skin_bg_candidates(&eff_bg_id);
                    let bg_key = format!("skin_bg_{eff_bg_id}.png");
                    let h5_client: reqwest::Client = (*client).clone();
                    let upgraded_result = spawn_tokio(async move {
                        let bg_fut = async move {
                            if let Some(image) = custom_poster {
                                return Some(image.to_vec());
                            }
                            if let Some(path) = local_file {
                                return std::fs::read(path).ok();
                            }
                            if let Some(cached) = ruffle_core::aola_h5_pet::disk_cache_get(&bg_key) {
                                return Some(cached);
                            }
                            for url in bg_urls {
                                let Ok(response) = h5_client.get(url).timeout(std::time::Duration::from_secs(5)).send().await else {
                                    continue;
                                };
                                if response.status().is_success()
                                    && let Ok(bytes) = response.bytes().await
                                    && ruffle_core::aola_h5_pet::parse_png_dimensions(&bytes).is_some()
                                {
                                    ruffle_core::aola_h5_pet::disk_cache_put(&bg_key, &bytes);
                                    return Some(bytes.to_vec());
                                }
                            }
                            None
                        };
                        let (orig_res, bg_png) = tokio::join!(response.bytes(), bg_fut);
                        let orig = orig_res?;
                        let final_bytes = bg_png
                            .as_deref()
                            .and_then(|png| {
                                ruffle_core::aola_h5_pet::upgrade_petskinbackground_swf(&orig, png)
                            })
                            .unwrap_or_else(|| orig.to_vec());
                        Ok::<Vec<u8>, reqwest::Error>(final_bytes)
                    })
                    .await;
                    let final_bytes = upgraded_result.map_err(|e| ErrorResponse {
                        url: url.clone(),
                        error: Error::FetchError(e.to_string()),
                    })?;
                    if can_cache_bg {
                        let k = ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_bg", &url);
                        ruffle_core::aola_h5_pet::disk_cache_put(&k, &final_bytes);
                    }
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(final_bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                // Official H5 HD activity icon upgrade (isolated strictly to `/play/baricons/`
                // GET requests with its own independent toggle + per-session result cache;
                // seamless fallback to original SWF if no matching H5 icon exists).
                if matches!(request.method(), NavigationMethod::Get)
                    && ruffle_core::aola_h5_pet::is_act_icon_enabled()
                    && let Some((cache_key, candidate_urls)) =
                        ruffle_core::aola_h5_pet::resolve_baricon_h5_candidates(&url)
                {
                    static BARICON_CACHE: std::sync::OnceLock<
                        std::sync::Mutex<std::collections::HashMap<String, Option<Vec<u8>>>>,
                    > = std::sync::OnceLock::new();
                    let cache = BARICON_CACHE.get_or_init(|| {
                        std::sync::Mutex::new(std::collections::HashMap::new())
                    });
                    let cached_entry = cache
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&cache_key).cloned());
                    let h5_client: reqwest::Client = (*client).clone();
                    let upgraded_result = spawn_tokio(async move {
                        let icon_fut = async move {
                            if let Some(cached) = cached_entry {
                                return cached;
                            }
                            let disk_key = format!("baricon_{cache_key}.png");
                            if let Some(disk_bytes) =
                                ruffle_core::aola_h5_pet::disk_cache_get(&disk_key)
                            {
                                if let Ok(mut m) = cache.lock() {
                                    m.insert(cache_key, Some(disk_bytes.clone()));
                                }
                                return Some(disk_bytes);
                            }
                            let mut found = None;
                            for cand in candidate_urls {
                                let Ok(resp) = h5_client
                                    .get(&cand)
                                    .timeout(std::time::Duration::from_secs(2))
                                    .send()
                                    .await
                                else {
                                    continue;
                                };
                                if resp.status().is_success()
                                    && let Ok(bytes) = resp.bytes().await
                                {
                                    let v = bytes.to_vec();
                                    ruffle_core::aola_h5_pet::disk_cache_put(&disk_key, &v);
                                    found = Some(v);
                                    break;
                                }
                            }
                            if let Ok(mut m) = cache.lock() {
                                if m.len() > 256 {
                                    m.clear();
                                }
                                m.insert(cache_key, found.clone());
                            }
                            found
                        };
                        let (orig_res, icon_png) = tokio::join!(response.bytes(), icon_fut);
                        let orig = orig_res?;
                        let final_bytes = icon_png
                            .as_deref()
                            .and_then(|png| {
                                ruffle_core::aola_h5_pet::upgrade_baricon_swf(&orig, png)
                            })
                            .unwrap_or_else(|| orig.to_vec());
                        Ok::<Vec<u8>, reqwest::Error>(final_bytes)
                    })
                    .await;
                    let final_bytes = upgraded_result.map_err(|e| ErrorResponse {
                        url: url.clone(),
                        error: Error::FetchError(e.to_string()),
                    })?;
                    if ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(&url) {
                        let k = ruffle_core::aola_h5_pet::disk_cache_key_for_url("swf_bar", &url);
                        ruffle_core::aola_h5_pet::disk_cache_put(&k, &final_bytes);
                    }
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(final_bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                // Non-blocking background H5 Spine fetch for breathing posters (`petmovie`)
                // and battle models (`fightassets/bitmap/pet`).
                if matches!(request.method(), NavigationMethod::Get) {
                    maybe_spawn_spine_fetch(&url, &client);
                }

                // Ingest official Aola Star `config~*.xml` (2,000+ maps) and `sceneitem~*.xml` (1,000+ activities).
                if matches!(request.method(), NavigationMethod::Get)
                    && url.contains(".xml")
                    && (url.starts_with("https://aola.100bt.com/play/config")
                        || url.starts_with("https://aola.100bt.com/play/sceneitem"))
                {
                    let bytes_res = spawn_tokio(response.bytes()).await;
                    let bytes = bytes_res
                        .map_err(|e| ErrorResponse {
                            url: url.clone(),
                            error: Error::FetchError(e.to_string()),
                        })?
                        .to_vec();
                    let parse_bytes = bytes.clone();
                    let cache_url = url.clone();
                    let is_sceneitem = url.starts_with("https://aola.100bt.com/play/sceneitem");
                    std::thread::Builder::new()
                        .name("aola-official-xml-parse".to_string())
                        .spawn(move || {
                            if is_sceneitem {
                                ruffle_core::aola_packet_tap::ingest_official_sceneitem_xml(
                                    &parse_bytes,
                                );
                            } else {
                                ruffle_core::aola_packet_tap::ingest_official_config_xml(
                                    &parse_bytes,
                                );
                            }
                            if ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(&cache_url) {
                                ruffle_core::aola_h5_pet::static_cache_put(&cache_url, &parse_bytes);
                            }
                        })
                        .ok();
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                // Populate local disk cache (`swf-cache`) for immutable versioned static assets.
                if matches!(request.method(), NavigationMethod::Get)
                    && ruffle_core::aola_h5_pet::is_cacheable_static_asset_url(&url)
                {
                    let bytes_res = spawn_tokio(response.bytes()).await;
                    let bytes = bytes_res
                        .map_err(|e| ErrorResponse {
                            url: url.clone(),
                            error: Error::FetchError(e.to_string()),
                        })?
                        .to_vec();
                    let cache_url = url.clone();
                    let cache_bytes = bytes.clone();
                    std::thread::Builder::new()
                        .name("aola-swf-cache-write".to_string())
                        .spawn(move || {
                            ruffle_core::aola_h5_pet::static_cache_put(&cache_url, &cache_bytes);
                        })
                        .ok();
                    let response: Box<dyn SuccessResponse> = Box::new(Response {
                        url,
                        response_body: ResponseBody::File(Ok(bytes)),
                        trace_id: trace,
                        trace_asset,
                        resource_dump,
                        text_encoding,
                        status,
                        redirected,
                    });
                    return Ok(response);
                }

                let response: Box<dyn SuccessResponse> = Box::new(Response {
                    url,
                    response_body: ResponseBody::Network(Arc::new(Mutex::new(Some(response)))),
                    trace_id: trace,
                    trace_asset,
                    resource_dump,
                    text_encoding,
                    status,
                    redirected,
                });
                Ok(response)
            }),
        }
    }

    fn resolve_url(&self, url: &str) -> Result<Url, ParseError> {
        match self.base_url.join(url) {
            Ok(url) => Ok(self.pre_process_url(url)),
            Err(error) => Err(error),
        }
    }

    fn spawn_future(&mut self, future: OwnedFuture<(), Error>) {
        self.future_spawner.spawn(future);
    }

    fn pre_process_url(&self, mut url: Url) -> Url {
        if self.upgrade_to_https && url.scheme() == "http" && url.set_scheme("https").is_err() {
            tracing::error!("Url::set_scheme failed on: {}", url);
        }
        url
    }

    fn connect_socket(
        &mut self,
        host: String,
        port: u16,
        timeout: Duration,
        handle: SocketHandle,
        receiver: Receiver<Vec<u8>>,
        sender: Sender<SocketAction>,
    ) {
        /// Tries to send the given action properly handling failures.
        ///
        /// Returns `true` when the action has been sent properly,
        /// `false` when the channel is closed.
        async fn send_action(sender: &Sender<SocketAction>, action: SocketAction) -> bool {
            sender
                .send(action)
                .await
                .inspect_err(|err| tracing::warn!("Failed to send SocketAction: {}", err))
                .is_ok()
        }

        let addr = format!("{host}:{port}");
        let is_allowed = self.socket_allowed.contains(&addr);
        let socket_mode = self.socket_mode;
        tracing::info!("SWF socket request {} (mode {:?}, pre-allowed {})", addr, socket_mode, is_allowed);
        let interface = self.interface.clone();

        let is_aola = self.base_url.scheme() == "https"
            && self.base_url.host_str() == Some("aola.100bt.com");
        let policy_origin = if is_aola
            && std::env::var_os("AOLA_DIAGNOSTIC_FLASH_POLICY").is_some_and(|value| value == "1") {
            self.base_url.host_str().map(str::to_owned)
        } else {
            None
        };
        let connect_before_preamble = policy_origin.is_some()
            && std::env::var_os("AOLA_DIAGNOSTIC_CONNECT_FIRST").is_some_and(|value| value == "1");
        let future = Box::pin(async move {
            match (is_allowed, socket_mode) {
                (false, SocketMode::Allow) | (true, _) => {} // the process is allowed to continue. just dont do anything.
                (false, SocketMode::Deny) => {
                    // Just fail the connection.
                    let action = SocketAction::Connect(handle, ConnectionState::Failed);
                    let _ = send_action(&sender, action).await;

                    tracing::warn!(
                        "SWF tried to open a socket, but opening a socket is not allowed"
                    );

                    return;
                }
                (false, SocketMode::Ask) => {
                    let attempt_sandbox_connect = interface.confirm_socket(&host, port).await;

                    if !attempt_sandbox_connect {
                        // fail the connection.
                        let action = SocketAction::Connect(handle, ConnectionState::Failed);
                        let _ = send_action(&sender, action).await;
                        return;
                    }
                }
            }

            if let Some(origin) = policy_origin
                && !flash_policy::permits(&host, port, &origin).await
            {
                let _ = send_action(&sender, SocketAction::Connect(handle, ConnectionState::Failed)).await;
                return;
            }

            let host2 = host.clone();

            let timeout = async {
                Timer::after(timeout).await;
                Result::<TcpStream, io::Error>::Err(io::Error::new(ErrorKind::TimedOut, ""))
            };

            let (mut stream, prefetched) = match TcpStream::connect((host, port)).or(timeout).await {
                Err(e) if e.kind() == ErrorKind::TimedOut => {
                    warn!("Connection to {}:{} timed out", host2, port);
                    let action = SocketAction::Connect(handle, ConnectionState::TimedOut);
                    let _ = send_action(&sender, action).await;
                    return;
                }
                Ok(mut socket) => {
                    let prefetched = if connect_before_preamble {
                        None
                    } else {
                        Some(read_socket_preamble(&mut socket).await)
                    };
                    let action = SocketAction::Connect(handle, ConnectionState::Connected);
                    if !send_action(&sender, action).await {
                        return;
                    }
                    (socket, prefetched)
                }
                Err(err) => {
                    warn!("Failed to connect to {}:{}, error: {}", host2, port, err);
                    let action = SocketAction::Connect(handle, ConnectionState::Failed);
                    let _ = send_action(&sender, action).await;
                    return;
                }
            };

            let sender = sender;
            //NOTE: We clone the sender here as we cant share it between async tasks.
            let sender2 = sender.clone();
            let (mut read, mut write) = stream.split();

            let read = async move {
                let (pending, has_policy) = match prefetched {
                    Some(preamble) => preamble,
                    None => read_socket_preamble(&mut read).await,
                };
                let use_game_frames = is_aola && has_policy
                    && std::env::var_os("AOLA_GAME_FRAMES").is_none_or(|value| value != "0");
                let mut frames = use_game_frames.then(socket_preamble::GameFrames::default);
                let mut pending = (!pending.is_empty()).then_some(pending);
                let mut received = 0;
                let mut chunks = 0;
                let mut buffer = [0; 4096];
                loop {
                    let initial = pending.take();
                    let bytes = if let Some(ref data) = initial {
                        data.as_slice()
                    } else {
                        match read.read(&mut buffer).await {
                            Err(err) if err.kind() == ErrorKind::TimedOut => continue,
                            Err(err) => {
                                tracing::warn!(target: "aola_transport", "read failed bytes={} kind={:?} os={:?}", received, err.kind(), err.raw_os_error());
                                break;
                            }
                            Ok(0) => {
                                tracing::info!(target: "aola_transport", "peer EOF bytes={}", received);
                                break;
                            }
                            Ok(length) => &buffer[..length],
                        }
                    };
                    received += bytes.len();
                    chunks += 1;
                    if chunks <= 12 {
                        tracing::info!(target: "aola_transport", "rx seq={} bytes={}", chunks, bytes.len());
                    }
                    let messages = if let Some(ref mut decoder) = frames {
                        match decoder.push(bytes) {
                            Ok(messages) => messages,
                            Err(err) => {
                                tracing::warn!(target: "aola_transport", "incoming frame rejected kind={:?}", err.kind());
                                break;
                            }
                        }
                    } else {
                        vec![bytes.to_vec()]
                    };
                    for message in messages {
                        if !send_action(&sender, SocketAction::Data(handle, message)).await {
                            return;
                        }
                    }
                }
                let _ = send_action(&sender, SocketAction::Close(handle)).await;
            };
            let write = async move {
                let mut pending_write = vec![];
                let mut writes = 0usize;

                loop {
                    let close_connection = loop {
                        match receiver.try_recv() {
                            Ok(val) => {
                                tracing::debug!(target: "aola_transport", "dequeue handle={:?} bytes={}", handle, val.len());
                                pending_write.extend(val);
                            }
                            Err(TryRecvError::Empty) => break false,
                            Err(TryRecvError::Closed) => {
                                //NOTE: Channel sender has been dropped.
                                //      This means we have to close the connection,
                                //      but not here, as we might have a pending write.
                                break true;
                            }
                        }
                    };

                    if !pending_write.is_empty() {
                        match write.write(&pending_write).await {
                            Err(e) if e.kind() == ErrorKind::TimedOut => {} // try again later.
                            Err(e) => {
                                tracing::warn!(target: "aola_transport", "write failed kind={:?} os={:?}",e.kind(), e.raw_os_error());
                                let _ = send_action(&sender2, SocketAction::Close(handle)).await;
                                return;
                            }
                            Ok(written) => {
                                writes += 1;
                                if writes <= 12 { tracing::info!(target: "aola_transport", "write complete seq={} bytes={} handle={:?}", writes, written, handle); }
                                let _ = pending_write.drain(..written);
                            }
                        }
                    } else if close_connection {
                        tracing::info!(target: "aola_transport", "movie closed after {} writes", writes);
                        return;
                    } else {
                        // Receiver is empty and there's no pending data,
                        // we may block here and wait for new data.
                        match receiver.recv().await {
                            Ok(val) => {
                                tracing::debug!(target: "aola_transport", "dequeue handle={:?} bytes={}", handle, val.len());
                                pending_write.extend(val);
                            }
                            Err(_) => {
                                // Ignore the error here, it will be
                                // reported again in try_recv.
                            }
                        }
                    }
                }
            };

            //NOTE: If one future exits, this will take the other one down too.
            tokio::select! {
               _ = read => {},
               _ = write => {},
            }

            if let Err(e) = stream.shutdown().await {
                tracing::warn!("Failed to shutdown write half of TcpStream: {e}");
            }
        });

        tokio::spawn(future);
    }
}

/// Spawns a new asynchronous task in a tokio runtime, without the current executor needing to belong to tokio
pub async fn spawn_tokio<F>(future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move { sender.send(future.await) });
    tokio::task::unconstrained(receiver)
        .await
        .expect("Oneshot should succeed")
}

async fn load_mod_face(
    client: reqwest::Client,
    id: String,
    url: String,
    cache_key: String,
    is_mod: bool,
) -> Option<Vec<u8>> {
    use ruffle_core::aola_h5_pet::{disk_cache_get, disk_cache_put, parse_png_dimensions};
    if let Some(bytes) = disk_cache_get(&cache_key)
        && parse_png_dimensions(&bytes).is_some()
    {
        return Some(bytes);
    }
    let mut urls = vec![url];
    if is_mod {
        let face = format!("https://aola.100bt.com/h5/peticon/fight/peticon{id}.png");
        if ruffle_core::aola_h5_pet::uses_legacy_pet_assets(&id) {
            urls.insert(0, face);
        } else {
            urls.push(face);
        }
        urls.push(format!("https://aola.100bt.com/h5/peticon/large/peticon{id}.png"));
    }
    for url in urls {
        let Ok(response) = client.get(url).timeout(std::time::Duration::from_secs(4)).send().await else {
            continue;
        };
        if response.status().is_success()
            && let Ok(bytes) = response.bytes().await
            && parse_png_dimensions(&bytes).is_some()
        {
            disk_cache_put(&cache_key, &bytes);
            return Some(bytes.to_vec());
        }
    }
    None
}

fn visual_runtime() -> &'static tokio::runtime::Runtime {
    static SPINE_RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    SPINE_RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("aola-h5-spine")
            .enable_all()
            .build()
            .expect("aola-h5-spine tokio runtime")
    })
}

pub fn preload_pet_mod(source: &str) {
    let target = ruffle_core::aola_h5_pet::resolve_pet_mod(source);
    if source == target || source.is_empty() || target.is_empty()
        || !source.bytes().all(|b| b.is_ascii_digit()) || !target.bytes().all(|b| b.is_ascii_digit())
    {
        return;
    }
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(reqwest::Client::new);
    maybe_spawn_spine_fetch(
        &format!("https://aola.100bt.com/play/peticon/movie/type0/petmovie{source}/petmovie{source}_0.swf"),
        client,
    );
    if ruffle_core::aola_h5_pet::uses_legacy_pet_assets(&target) {
        if let Ok(id) = target.parse::<u32>() {
            preload_legacy_battle(id, client);
        }
    } else {
        maybe_spawn_spine_fetch(
            &format!("https://aola.100bt.com/play/fightassets/bitmap/pet{source}.swf"),
            client,
        );
    }
    preload_vector_icon(source, &target, client);
}

fn preload_legacy_battle(id: u32, client: &reqwest::Client) {
    use ruffle_core::aola_h5_pet::{has_legacy_movie, register_legacy_movie};
    if has_legacy_movie(id) {
        return;
    }
    static ATTEMPTED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
        std::sync::OnceLock::new();
    if !ATTEMPTED.get_or_init(Default::default).lock().is_ok_and(|mut ids| ids.insert(id)) {
        return;
    }
    let client = client.clone();
    visual_runtime().spawn(async move {
        const MAX_LEGACY_SWF_BYTES: usize = 8 * 1024 * 1024;
        let url = format!("https://aola.100bt.com/play/fightassets/pet{id}.swf");
        let Ok(mut response) = client.get(url).timeout(std::time::Duration::from_secs(6)).send().await else {
            return;
        };
        if !response.status().is_success() {
            return;
        }
        let mut swf = Vec::new();
        while let Ok(Some(chunk)) = response.chunk().await {
            if swf.len().saturating_add(chunk.len()) > MAX_LEGACY_SWF_BYTES {
                return;
            }
            swf.extend_from_slice(&chunk);
        }
        tokio::task::spawn_blocking(move || register_legacy_movie(id, &swf)).await.ok();
    });
}

fn preload_vector_icon(source: &str, target: &str, client: &reqwest::Client) {
    use ruffle_core::{aola_h5_pet, aola_spine};
    let icon = format!("icon:{source}:{target}");
    let round = format!("roundicon:{source}:{target}");
    if aola_spine::has_spine(&icon) && aola_spine::has_spine(&round) {
        return;
    }
    static IN_FLIGHT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    if let Ok(mut flight) = IN_FLIGHT.lock() {
        if flight.is_some() {
            return;
        }
        *flight = Some(icon.clone());
    }
    let target = target.to_owned();
    let client = client.clone();
    visual_runtime().spawn(async move {
        let (_, url) = aola_h5_pet::h5_urls_for_pet(&target);
        let key = format!("pet_face_{target}.png");
        if let Some(png) = load_mod_face(client, target, url, key, true).await {
            if let Some(asset) = aola_spine::SpineAsset::from_static_portrait(png.clone()) {
                aola_spine::register_spine(icon, asset);
            }
            if let Some(asset) = aola_spine::SpineAsset::from_round_portrait(&png) {
                aola_spine::register_spine(round, asset);
            }
        }
        if let Ok(mut flight) = IN_FLIGHT.lock() {
            *flight = None;
        }
    });
}

fn maybe_spawn_spine_fetch(url: &str, client: &reqwest::Client) {
    if !ruffle_core::aola_h5_pet::is_enabled() {
        return;
    }
    let Some((spine_key, base_url, stem)) = ruffle_core::aola_spine::parse_spine_request(url)
    else {
        return;
    };
    if let Some(target) = spine_key.strip_prefix("fight:").and_then(|key| key.split_once(':')).map(|(_, id)| id)
        && ruffle_core::aola_h5_pet::uses_legacy_pet_assets(target)
    {
        return;
    }
    if ruffle_core::aola_spine::has_spine(&spine_key) {
        return;
    }
    #[derive(Clone, Copy)]
    enum SpineFetchState {
        InFlight,
        Loaded,
        Failed(std::time::Instant),
    }
    static ATTEMPTED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String), SpineFetchState>>,
    > = std::sync::OnceLock::new();
    let attempted_map = ATTEMPTED.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    // Sync any keys evicted by `aola_spine::evict_idle_caches` so re-entering a scene
    // can cleanly reload evicted assets instead of getting permanently stuck.
    let evicted_batch = ruffle_core::aola_spine::take_evicted_keys();
    let mut was_evicted_reload = false;
    let should_fetch = if let Ok(mut map) = attempted_map.lock() {
        for ek in evicted_batch {
            map.retain(|(k, _), _| k != &ek);
        }
        let map_key = (spine_key.clone(), stem.clone());
        match map.get(&map_key).copied() {
            Some(SpineFetchState::InFlight) => false,
            Some(SpineFetchState::Loaded) => {
                // `has_spine(&spine_key)` was already false above, meaning it was evicted!
                was_evicted_reload = true;
                map.insert(map_key, SpineFetchState::InFlight);
                true
            }
            Some(SpineFetchState::Failed(at))
                if at.elapsed() < std::time::Duration::from_secs(30) =>
            {
                false
            }
            _ => {
                map.insert(map_key, SpineFetchState::InFlight);
                true
            }
        }
    } else {
        false
    };
    if !should_fetch {
        return;
    }
    if was_evicted_reload {
        ruffle_core::aola_telemetry::record_reload_after_evict();
    }
    let rt = visual_runtime();
    let spine_client: reqwest::Client = client.clone();
    let spine_key_bg = spine_key;
    let stem_bg = stem.clone();
    let orig_target_check: Option<(String, String)> = spine_key_bg
        .split_once(':')
        .map(|(_, rest)| match rest.split_once(':') {
            Some((src, tgt)) => (src.to_string(), tgt.to_string()),
            None => (rest.to_string(), rest.to_string()),
        });
    rt.spawn(async move {
        struct BgDownloadGuard {
            key: (String, String),
            loaded: bool,
        }
        impl Drop for BgDownloadGuard {
            fn drop(&mut self) {
                ruffle_core::aola_telemetry::dec_bg_downloads();
                if let Some(m) = ATTEMPTED.get()
                    && let Ok(mut map) = m.lock()
                {
                    if self.loaded {
                        map.insert(self.key.clone(), SpineFetchState::Loaded);
                    } else {
                        map.insert(
                            self.key.clone(),
                            SpineFetchState::Failed(std::time::Instant::now()),
                        );
                    }
                }
            }
        }
        ruffle_core::aola_telemetry::inc_bg_downloads();
        let mut dl_guard = BgDownloadGuard {
            key: (spine_key_bg.clone(), stem_bg.clone()),
            loaded: false,
        };
        let fetch_cached = |u: String, ck: String| {
            let c = spine_client.clone();
            async move {
                if let Some(cached) = ruffle_core::aola_h5_pet::disk_cache_get(&ck) {
                    return Some(cached);
                }
                let r = c
                    .get(&u)
                    .timeout(std::time::Duration::from_secs(6))
                    .send()
                    .await
                    .ok()?;
                if !r.status().is_success() {
                    return None;
                }
                let bytes = r.bytes().await.ok()?.to_vec();
                ruffle_core::aola_h5_pet::disk_cache_put(&ck, &bytes);
                Some(bytes)
            }
        };
        let json_url = format!("{base_url}/{stem}.json");
        let atlas_url = format!("{base_url}/{stem}.atlas");
        ruffle_core::aola_local_appearance::record_url(&json_url);
        ruffle_core::aola_local_appearance::record_url(&atlas_url);
        let (mut json_bytes, mut atlas_bytes) = tokio::join!(
            fetch_cached(json_url, format!("spine_{spine_key_bg}_{stem}.json")),
            fetch_cached(atlas_url, format!("spine_{spine_key_bg}_{stem}.atlas"))
        );
        if (json_bytes.is_none() || atlas_bytes.is_none())
            && let Some(id_num) = stem.strip_prefix("petmovie")
        {
            let alt_stem = format!("pet{id_num}");
            let (aj, aa) = tokio::join!(
                fetch_cached(
                    format!("{base_url}/{alt_stem}.json"),
                    format!("spine_{spine_key_bg}_{alt_stem}.json")
                ),
                fetch_cached(
                    format!("{base_url}/{alt_stem}.atlas"),
                    format!("spine_{spine_key_bg}_{alt_stem}.atlas")
                )
            );
            if json_bytes.is_none() {
                json_bytes = aj;
            }
            if atlas_bytes.is_none() {
                atlas_bytes = aa;
            }
        }
        let (Some(json_bytes), Some(atlas_bytes)) = (json_bytes, atlas_bytes) else {
            if let Some(target) = spine_key_bg.strip_prefix("petmovie:").and_then(|key| key.split_once(':')).map(|(_, id)| id) {
                let legacy_url = format!("https://aola.100bt.com/h5/peticon/large/peticon{target}.png");
                if let Some(png) = fetch_cached(legacy_url, format!("pet_mod_legacy_{target}.png")).await
                    && let Some(asset) = ruffle_core::aola_spine::SpineAsset::from_static_portrait(png)
                {
                    ruffle_core::aola_spine::register_spine(spine_key_bg, asset);
                }
            }
            return;
        };
        let Ok(atlas_text) = String::from_utf8(atlas_bytes) else {
            return;
        };
        let page_files = ruffle_core::aola_spine::parse_atlas_page_filenames(&atlas_text);
        if page_files.is_empty() {
            return;
        }
        let mut join_set = tokio::task::JoinSet::new();
        for (idx, page_png) in page_files.into_iter().enumerate() {
            let png_url = format!("{base_url}/{page_png}");
            ruffle_core::aola_local_appearance::record_url(&png_url);
            let ck = format!("spine_{spine_key_bg}_{page_png}");
            let fut = fetch_cached(png_url, ck);
            join_set.spawn(async move { (idx, fut.await) });
        }
        let mut ordered: Vec<(usize, Vec<u8>)> = Vec::new();
        while let Some(res) = join_set.join_next().await {
            let Ok((idx, Some(bytes))) = res else {
                return;
            };
            ordered.push((idx, bytes));
        }
        ordered.sort_by_key(|(idx, _)| *idx);
        let page_pngs: Vec<Vec<u8>> = ordered.into_iter().map(|(_, b)| b).collect();

        let parsed = tokio::task::spawn_blocking(move || {
            ruffle_core::aola_spine::SpineAsset::parse_pages(&json_bytes, &atlas_text, page_pngs)
        })
        .await
        .ok()
        .flatten();
        if let Some(asset) = parsed {
            // Guard against stale async fetch overwriting a newly updated mod rule.
            let still_current = orig_target_check.as_ref().is_none_or(|(src, tgt)| {
                ruffle_core::aola_h5_pet::resolve_pet_mod(src) == *tgt
            });
            if !still_current {
                return;
            }
            dl_guard.loaded = true;
            if let Some(evicted_key) = ruffle_core::aola_spine::register_spine(spine_key_bg, asset)
                && let Some(m) = ATTEMPTED.get()
                && let Ok(mut map) = m.lock()
            {
                map.retain(|(k, _), _| k != &evicted_key);
            }
        }
    });
}

#[cfg(test)]
#[expect(clippy::unwrap_used)]
mod tests {
    use ruffle_core::socket::SocketAction::{Close, Connect, Data};
    use std::net::SocketAddr;
    use std::str::FromStr;
    use tokio::net::TcpListener;
    use tokio::task;

    use crate::content::ContentDescriptor;

    use super::*;

    impl NavigatorInterface for () {
        fn navigate_to_website(&self, _url: Url) {}

        async fn open_file(&self, path: &Path) -> io::Result<File> {
            File::open(path)
        }

        async fn confirm_socket(&self, _host: &str, _port: u16) -> bool {
            true
        }
    }

    const TIMEOUT_ZERO: Duration = Duration::ZERO;
    // The timeout has to be large enough to allow "instantaneous" actions
    // and local IO to execute, but small enough to fail tests quickly.
    const TIMEOUT: Duration = Duration::from_secs(1);

    struct TestFutureSpawner;

    impl<E: 'static> FutureSpawner<E> for TestFutureSpawner {
        fn spawn(&self, future: OwnedFuture<(), E>) {
            task::spawn_local(future);
        }
    }

    macro_rules! async_timeout {
        () => {
            async {
                Timer::after(TIMEOUT).await;
                panic!("An action which should complete timed out")
            }
        };
    }

    macro_rules! async_test {
        (
            async fn $test_name:ident() $content:block
        ) => {
            #[tokio::test(flavor = "current_thread")]
            async fn $test_name() {
                task::LocalSet::new().run_until(async move $content).await;
            }
        }
    }

    macro_rules! dummy_handle {
        () => {
            SocketHandle::default()
        };
    }

    macro_rules! assert_next_socket_actions {
        ($receiver:expr;) => {
            // no more actions
        };
        ($receiver:expr; $action:expr, $($more:expr,)*) => {
            assert_eq!($receiver.recv().or(async_timeout!()).await.expect("receive action"), $action);
            assert_next_socket_actions!($receiver; $($more,)*);
        };
    }

    fn new_test_backend(socket_allow: bool) -> ExternalNavigatorBackend<TestFutureSpawner, ()> {
        let url = Url::parse("https://example.com/path/").unwrap();
        ExternalNavigatorBackend::new(
            url.clone(),
            None,
            None,
            TestFutureSpawner,
            None,
            false,
            Default::default(),
            if socket_allow {
                SocketMode::Allow
            } else {
                SocketMode::Deny
            },
            Rc::new(PlayingContent::DirectFile(ContentDescriptor {
                url,
                root_content_path: None,
            })),
            (),
        )
    }

    async fn start_test_server() -> (task::JoinHandle<TcpStream>, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let accept_task = task::spawn_local(async move {
            let (socket, _) = listener.accept().or(async_timeout!()).await.unwrap();
            socket
        });
        (accept_task, addr)
    }

    fn connect_test_socket(
        addr: SocketAddr,
        timeout: Duration,
        socket_allow: bool,
    ) -> (Sender<Vec<u8>>, Receiver<SocketAction>) {
        let mut backend = new_test_backend(socket_allow);

        let (write, receiver) = async_channel::unbounded();
        let (sender, read) = async_channel::unbounded();

        backend.connect_socket(
            addr.ip().to_string(),
            addr.port(),
            timeout,
            dummy_handle!(),
            receiver,
            sender,
        );

        (write, read)
    }

    async fn write_server(server_socket: &mut TcpStream, data: &str) {
        server_socket
            .write(data.as_bytes())
            .or(async_timeout!())
            .await
            .expect("server write");
    }

    async fn read_server(server_socket: &mut TcpStream) -> String {
        let mut buffer = [0; 4096];

        let read = match server_socket.read(&mut buffer).await {
            Err(e) => panic!("server read error: {e}"),
            Ok(read) => read,
        };

        let buffer = buffer.into_iter().take(read).collect::<Vec<_>>();
        String::from_utf8(buffer).unwrap()
    }

    async fn write_client(client_write: &Sender<Vec<u8>>, data: &str) {
        client_write
            .send(data.as_bytes().to_vec())
            .or(async_timeout!())
            .await
            .expect("client write");
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_timeout() {
        let (_accept_task, addr) = start_test_server().await;
        let (_client_write, client_read) = connect_test_socket(addr, TIMEOUT_ZERO, true);
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::TimedOut),
        );
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_connect() {
        let (accept_task, addr) = start_test_server().await;
        let (_client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);
        let _server_socket = accept_task.await.unwrap();
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Connected),
        );
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_deny() {
        let (_accept_task, addr) = start_test_server().await;
        let (_client_write, client_read) = connect_test_socket(addr, TIMEOUT, false);

        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Failed),
        );
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_fail() {
        // We want to use here an address that will cause the connection to fail instantly.
        // On Windows and macOS we use an IPv6 black hole address,
        // as connections to 127.0.0.42:226 do not fail instantly.
        // On Linux we try to use a loopback address with an unused port,
        // because some hosts try connecting to the black hole address.
        let addr = if cfg!(target_os = "linux") {
            SocketAddr::from_str("127.0.0.42:226")
        } else {
            SocketAddr::from_str("[100::]:42")
        }
        .expect("test address");
        let (_client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);

        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Failed),
        );
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_server_close() {
        let (accept_task, addr) = start_test_server().await;
        let (_client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);

        let server_socket = accept_task.await.unwrap();
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Connected),
        );

        drop(server_socket);

        assert_next_socket_actions!(
            client_read;
            Close(dummy_handle!()),
        );
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_client_close() {
        let (accept_task, addr) = start_test_server().await;
        let (client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);

        let mut server_socket = accept_task.await.unwrap();
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Connected),
        );

        drop(client_write);

        assert_eq!(read_server(&mut server_socket).await, "");
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_basic_communication() {
        let (accept_task, addr) = start_test_server().await;
        let (client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);

        let mut server_socket = accept_task.await.unwrap();
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Connected),
        );

        write_server(&mut server_socket, "Hello World!").await;

        assert_next_socket_actions!(
            client_read;
            Data(dummy_handle!(), "Hello World!".as_bytes().to_vec()),
        );

        write_client(&client_write, "Hello from client").await;

        assert_eq!(read_server(&mut server_socket).await, "Hello from client");

        write_server(&mut server_socket, "from server 2").await;
        write_client(&client_write, "from client 2").await;

        assert_next_socket_actions!(
            client_read;
            Data(dummy_handle!(), "from server 2".as_bytes().to_vec()),
        );
        assert_eq!(read_server(&mut server_socket).await, "from client 2");
    }

    #[macro_rules_attribute::apply(async_test)]
    async fn test_socket_flush_before_close() {
        let (accept_task, addr) = start_test_server().await;
        let (client_write, client_read) = connect_test_socket(addr, TIMEOUT, true);

        let mut server_socket = accept_task.await.unwrap();
        assert_next_socket_actions!(
            client_read;
            Connect(dummy_handle!(), ConnectionState::Connected),
        );

        write_client(&client_write, "Sending some data").await;
        client_write.close();

        assert_eq!(read_server(&mut server_socket).await, "Sending some data");
    }
}
