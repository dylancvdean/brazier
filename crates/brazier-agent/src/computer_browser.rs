//! Isolated Chromium/CDP target for Computer Use.
//!
//! Browser actions are deliberately backed by a real Chromium process.  We do
//! not provide a synthetic fallback: reporting an unavailable browser is safer
//! than telling a model that a click or a screenshot happened when it did not.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use brazier_protocol::computer_types::{
    ComputerAction, ComputerActionResult, ComputerActionStatus, ComputerViewport,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{Mutex, broadcast, mpsc, oneshot},
    task::JoinHandle,
    time::{Duration, sleep, timeout},
};
use uuid::Uuid;

const DRIVER_UNAVAILABLE: &str =
    "Browser computer use requires a working Chromium installation; no action was performed.";

struct PublicEgressProxy {
    address: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl PublicEgressProxy {
    async fn launch() -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .context("bind browser egress proxy")?;
        let address = listener.local_addr()?;
        let (shutdown, mut stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break; };
                        tokio::spawn(async move {
                            let _ = proxy_connection(stream).await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            address,
            shutdown: Some(shutdown),
            task,
        })
    }
}

impl Drop for PublicEgressProxy {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.task.abort();
    }
}

async fn public_target(host: &str, port: u16) -> Result<SocketAddr> {
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("resolve browser target {host}"))?
        .collect();
    anyhow::ensure!(
        !addresses.is_empty(),
        "browser target DNS returned no addresses"
    );
    for address in &addresses {
        #[cfg(test)]
        if address.ip().is_loopback() {
            continue;
        }
        anyhow::ensure!(
            navigation_ip_is_public(address.ip()),
            "browser target resolved to non-public address {}",
            address.ip()
        );
    }
    Ok(addresses[0])
}

fn parse_proxy_authority(authority: &str, default_port: u16) -> Result<(String, u16)> {
    let parsed = reqwest::Url::parse(&format!("http://{authority}"))
        .context("invalid proxy target authority")?;
    anyhow::ensure!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "URL credentials are not allowed"
    );
    let host = parsed
        .host_str()
        .context("proxy target has no host")?
        .to_owned();
    Ok((host, parsed.port().unwrap_or(default_port)))
}

async fn proxy_connection(mut inbound: TcpStream) -> Result<()> {
    let mut request = Vec::with_capacity(4096);
    loop {
        anyhow::ensure!(
            request.len() < 64 * 1024,
            "proxy request headers are too large"
        );
        let mut chunk = [0_u8; 2048];
        let count = timeout(Duration::from_secs(10), inbound.read(&mut chunk))
            .await
            .context("timed out reading proxy request")??;
        anyhow::ensure!(count > 0, "proxy client closed before sending headers");
        request.extend_from_slice(&chunk[..count]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let header_end = request
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap()
        + 4;
    let header =
        std::str::from_utf8(&request[..header_end]).context("proxy headers are not UTF-8")?;
    let first_line = header
        .lines()
        .next()
        .context("proxy request has no request line")?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().context("proxy request has no method")?;
    let target = parts.next().context("proxy request has no target")?;
    let version = parts.next().context("proxy request has no version")?;
    anyhow::ensure!(parts.next().is_none(), "invalid proxy request line");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_proxy_authority(target, 443)?;
        let target = public_target(&host, port).await?;
        let mut outbound = TcpStream::connect(target)
            .await
            .context("connect browser target")?;
        inbound
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        if header_end < request.len() {
            outbound.write_all(&request[header_end..]).await?;
        }
        tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await?;
        return Ok(());
    }

    let url =
        reqwest::Url::parse(target).context("HTTP proxy request target is not an absolute URL")?;
    anyhow::ensure!(
        url.scheme() == "http",
        "non-CONNECT proxy requests must use http"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "URL credentials are not allowed"
    );
    let host = url.host_str().context("proxy URL has no host")?;
    let port = url
        .port_or_known_default()
        .context("proxy URL has no port")?;
    let address = public_target(host, port).await?;
    let mut outbound = TcpStream::connect(address)
        .await
        .context("connect browser target")?;
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let mut rewritten = format!("{method} {path} {version}\r\nHost: {authority}\r\n");
    // One request per connection: the browser's next request on it may name
    // another host, and only this one's address was checked.
    let mut body_length = Some(0_u64);
    for line in header.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("host:")
            || lower.starts_with("proxy-authorization:")
            || lower.starts_with("proxy-connection:")
            || lower.starts_with("connection:")
            || lower.starts_with("keep-alive:")
        {
            continue;
        }
        if let Some(value) = lower.strip_prefix("content-length:") {
            body_length = Some(
                value
                    .trim()
                    .parse()
                    .context("invalid proxy request Content-Length")?,
            );
        } else if lower.starts_with("transfer-encoding:") {
            // A chunked body has no length up front. `Connection: close`
            // keeps the origin from reading a request after it.
            body_length = None;
        }
        rewritten.push_str(line);
        rewritten.push_str("\r\n");
    }
    rewritten.push_str("Connection: close\r\n\r\n");
    outbound.write_all(rewritten.as_bytes()).await?;
    let early_body = &request[header_end..];
    let early_body = match body_length {
        Some(length) => &early_body[..early_body.len().min(length as usize)],
        None => early_body,
    };
    outbound.write_all(early_body).await?;
    let remaining = body_length.map(|length| length - early_body.len() as u64);

    let (mut client_read, mut client_write) = inbound.split();
    let (mut origin_read, mut origin_write) = outbound.split();
    let upload = async {
        match remaining {
            Some(0) => {}
            Some(length) => {
                tokio::io::copy(&mut (&mut client_read).take(length), &mut origin_write).await?;
            }
            None => {
                tokio::io::copy(&mut client_read, &mut origin_write).await?;
            }
        }
        std::io::Result::Ok(())
    };
    let download = async {
        tokio::io::copy(&mut origin_read, &mut client_write).await?;
        client_write.shutdown().await
    };
    tokio::pin!(upload, download);
    let mut uploading = true;
    loop {
        tokio::select! {
            uploaded = &mut upload, if uploading => {
                uploaded?;
                uploading = false;
            }
            downloaded = &mut download => {
                downloaded?;
                return Ok(());
            }
        }
    }
}

/// Cooperative cancel signal for an in-flight computer action (Esc / stop).
pub struct ActionCancel {
    cancelled: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl ActionCancel {
    pub fn new() -> Self {
        Self {
            cancelled: std::sync::atomic::AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        }
    }

    pub fn reset(&self) {
        self.cancelled
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn trip(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

impl Default for ActionCancel {
    fn default() -> Self {
        Self::new()
    }
}

/// A single CDP event (no `id`) arriving over the DevTools pipe, forwarded to
/// subscribers such as the live screencast relay.
#[derive(Clone)]
struct CdpEvent {
    method: String,
    params: Value,
}

/// Shared write handle the screencast relay uses to acknowledge frames without
/// serializing against the pipe's normal command/response flow.
#[derive(Clone)]
struct CdpWriter {
    writer: Arc<Mutex<tokio::fs::File>>,
    page_session_id: String,
}

impl CdpWriter {
    async fn send_ack(&self, frame_id: &Value) -> Result<()> {
        let mut message = json!({
            "method": "Page.screencastFrameAck",
            "params": { "sessionId": frame_id },
        });
        message["sessionId"] = Value::String(self.page_session_id.clone());
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        self.writer
            .lock()
            .await
            .write_all(&bytes)
            .await
            .context("acknowledge Chromium screencast frame")
    }
}

/// Private CDP transport over Chromium's `--remote-debugging-pipe`.
///
/// Unlike `--remote-debugging-port`, this never opens a TCP listener that any
/// local process could attach to for the session lifetime. A background task
/// owns the read end, routing command responses to their pending calls while
/// broadcasting events (screencast frames, etc.) to subscribers.
struct CdpPipe {
    writer: Arc<Mutex<tokio::fs::File>>,
    next_id: u64,
    page_session_id: String,
    /// Pending command responses keyed by request id.
    pending: Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<anyhow::Result<Value>>>>>,
    events: broadcast::Sender<CdpEvent>,
    /// How long one command may take to answer.
    reply_timeout: Duration,
}

impl CdpPipe {
    fn new(reader: tokio::fs::File, writer: tokio::fs::File) -> Self {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(64);
        spawn_reader(reader, Arc::clone(&pending), events.clone());
        Self {
            writer: Arc::new(Mutex::new(writer)),
            next_id: 1,
            page_session_id: String::new(),
            pending,
            events,
            // The first answer comes only once the browser is running.
            reply_timeout: LAUNCH_TIMEOUT,
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    fn writer_handle(&self) -> CdpWriter {
        CdpWriter {
            writer: Arc::clone(&self.writer),
            page_session_id: self.page_session_id.clone(),
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_raw(method, params, Some(self.page_session_id.clone()))
            .await
    }

    async fn call_browser(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_raw(method, params, None).await
    }

    async fn call_raw(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<String>,
    ) -> Result<Value> {
        let request_id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"id": request_id, "method": method, "params": params});
        if let Some(session_id) = session_id {
            message["sessionId"] = Value::String(session_id);
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.pending.lock().await.insert(request_id, tx);
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        timeout(
            self.reply_timeout,
            self.writer.lock().await.write_all(&bytes),
        )
        .await
        .context("timed out sending Chromium command")?
        .context("send Chromium command")?;
        match timeout(self.reply_timeout, rx.recv()).await {
            Ok(Some(result)) => result,
            Ok(None) => {
                self.pending.lock().await.remove(&request_id);
                bail!("Chromium DevTools channel closed while executing {method}");
            }
            Err(_) => {
                self.pending.lock().await.remove(&request_id);
                bail!("timed out waiting for Chromium response to {method}");
            }
        }
    }
}

/// Own the read end of the DevTools pipe and dispatch its messages. Frames are
/// null-delimited JSON: responses carry an `id`, events do not.
fn spawn_reader(
    mut reader: tokio::fs::File,
    pending: Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<anyhow::Result<Value>>>>>,
    events: broadcast::Sender<CdpEvent>,
) {
    tokio::spawn(async move {
        let mut buffer = Vec::new();
        loop {
            let mut chunk = [0_u8; 8192];
            let read = match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            buffer.extend_from_slice(&chunk[..read]);
            while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
                let frame = String::from_utf8_lossy(&buffer[..end]).into_owned();
                buffer.drain(..=end);
                let message: Value = match serde_json::from_str(&frame) {
                    Ok(message) => message,
                    Err(_) => continue,
                };
                if let Some(id) = message.get("id").and_then(Value::as_u64) {
                    let reply = if let Some(error) = message.get("error") {
                        Err(anyhow::anyhow!("Chromium command failed: {error}"))
                    } else {
                        Ok(message.get("result").cloned().unwrap_or(Value::Null))
                    };
                    if let Some(tx) = pending.lock().await.remove(&id) {
                        let _ = tx.send(reply);
                    }
                } else if let (Some(method), Some(params)) = (
                    message.get("method").and_then(Value::as_str),
                    message.get("params"),
                ) {
                    let _ = events.send(CdpEvent {
                        method: method.to_owned(),
                        params: params.clone(),
                    });
                }
            }
        }
        // Fail any in-flight RPC callers immediately when the DevTools pipe closes
        // rather than letting them wait for the full 10s RPC timeout.
        pending.lock().await.clear();
    });
}

struct CdpBrowserSession {
    id: String,
    viewport: ComputerViewport,
    process: Child,
    profile_dir: PathBuf,
    pipe: CdpPipe,
    _egress_proxy: PublicEgressProxy,
}

impl CdpBrowserSession {
    async fn launch(viewport: ComputerViewport, executable: Option<&str>) -> Result<Self> {
        let executable =
            find_chromium(executable).ok_or_else(|| anyhow::anyhow!(DRIVER_UNAVAILABLE))?;
        let egress_proxy = PublicEgressProxy::launch().await?;
        let profile_dir = std::env::temp_dir().join(format!("brazier-computer-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&profile_dir).context("create isolated Chromium profile")?;

        // Chromium reads CDP from FD 3 and writes responses to FD 4.
        let (to_chrome_read, to_chrome_write) =
            std::io::pipe().context("create Chromium CDP input pipe")?;
        let (from_chrome_read, from_chrome_write) =
            std::io::pipe().context("create Chromium CDP output pipe")?;
        let to_chrome_read_fd = to_chrome_read.as_raw_fd();
        let from_chrome_write_fd = from_chrome_write.as_raw_fd();

        let mut command = Command::new(&executable);
        command
            .arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            // Chrome otherwise starts Google's updater 19 seconds in. macOS
            // holds the app that opened Chrome responsible, and tells the user
            // Brazier "was prevented from modifying apps".
            .arg("--disable-updater-scheduler")
            .arg("--remote-debugging-pipe")
            .arg(format!("--proxy-server=http://{}", egress_proxy.address))
            .arg("--proxy-bypass-list=<-loopback>")
            .arg("--disable-quic")
            .arg("--force-webrtc-ip-handling-policy=disable_non_proxied_udp")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!(
                "--window-size={},{}",
                viewport.width, viewport.height
            ))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command.kill_on_drop(true);
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(to_chrome_read_fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(from_chrome_write_fd, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut process = command
            .spawn()
            .inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&profile_dir);
            })
            .with_context(|| format!("launch Chromium at {executable}"))?;
        let printed = recent_output(process.stderr.take());
        // Parent keeps the write end of the input pipe and the read end of the
        // output pipe; close the ends Chromium already inherited.
        drop(to_chrome_read);
        drop(from_chrome_write);

        let reader = tokio::fs::File::from_std(std::fs::File::from(unsafe {
            OwnedFd::from_raw_fd(from_chrome_read.into_raw_fd())
        }));
        let writer = tokio::fs::File::from_std(std::fs::File::from(unsafe {
            OwnedFd::from_raw_fd(to_chrome_write.into_raw_fd())
        }));
        let mut pipe = CdpPipe::new(reader, writer);
        let attached = tokio::select! {
            attached = timeout(LAUNCH_TIMEOUT, attach_page_session(&mut pipe)) => attached
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!(
                        "it did not expose a page over the DevTools pipe within {} seconds",
                        LAUNCH_TIMEOUT.as_secs()
                    ))
                }),
            status = process.wait() => Err(match status {
                Ok(status) => anyhow::anyhow!("it closed right away ({status})"),
                Err(error) => error.into(),
            }),
        };
        let page_session_id = match attached {
            Ok(session_id) => session_id,
            Err(error) => {
                let _ = process.kill().await;
                let _ = std::fs::remove_dir_all(&profile_dir);
                // The last lines arrive just after the process ends.
                sleep(Duration::from_millis(100)).await;
                let printed = printed.lock().expect("browser output").trim().to_owned();
                let printed = if printed.is_empty() {
                    String::new()
                } else {
                    format!(". It printed: {printed}")
                };
                bail!("Could not start the browser at {executable}: {error:#}{printed}");
            }
        };
        pipe.page_session_id = page_session_id;
        pipe.reply_timeout = REPLY_TIMEOUT;
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            viewport,
            process,
            profile_dir,
            pipe,
            _egress_proxy: egress_proxy,
        })
    }

    async fn close(&mut self) {
        // Chromium only deletes its own temporary folders when it quits by itself.
        let _ = timeout(Duration::from_secs(2), async {
            if self
                .pipe
                .call_browser("Browser.close", json!({}))
                .await
                .is_ok()
            {
                let _ = self.process.wait().await;
            }
        })
        .await;
        let _ = self.process.kill().await;
        let _ = self.process.wait().await;
        remove_profile(&self.profile_dir);
    }

    /// Begin streaming the page as JPEG screencast frames into `frames`
    /// (base64 payloads). The relay acks each frame so Chromium keeps
    /// producing them and ends when the browser closes; a slow subscriber
    /// simply misses frames instead of backing up the pipe.
    async fn start_screencast(&mut self, frames: broadcast::Sender<String>) -> Result<()> {
        // Listen first: a page that never changes sends only one frame, and it
        // can arrive right behind the reply.
        let mut events = self.pipe.subscribe_events();
        self.pipe
            .call(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 60,
                    "maxWidth": self.viewport.width,
                    "maxHeight": self.viewport.height,
                    "everyNthFrame": 1,
                }),
            )
            .await?;
        let writer = self.pipe.writer_handle();
        tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                if event.method != "Page.screencastFrame" {
                    continue;
                }
                let data = event
                    .params
                    .get("data")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let frame_id = event.params.get("sessionId").cloned();
                if let Some(frame_id) = frame_id {
                    let _ = writer.send_ack(&frame_id).await;
                }
                if let Some(data) = data {
                    let _ = frames.send(data);
                }
            }
        });
        Ok(())
    }

    async fn execute(
        &mut self,
        action: &ComputerAction,
        settle_delay_ms: u64,
        cancel: Option<&ActionCancel>,
    ) -> Result<ComputerActionResult> {
        self.pipe
            .call(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": self.viewport.width,
                    "height": self.viewport.height,
                    "deviceScaleFactor": self.viewport.device_pixel_ratio.unwrap_or(1.0),
                    "mobile": false,
                }),
            )
            .await?;
        let message = match action {
            ComputerAction::Screenshot => "Captured browser viewport.".to_owned(),
            ComputerAction::VisitUrl { url } => {
                ensure_public_navigation_url(url).await?;
                self.pipe.call("Page.navigate", json!({"url": url})).await?;
                wait_for_page_ready(&mut self.pipe).await?;
                format!("Navigated to {url}")
            }
            ComputerAction::WebSearch { query } => {
                let url = format!("https://duckduckgo.com/?q={}", urlencoding_lite(query));
                self.pipe.call("Page.navigate", json!({"url": url})).await?;
                wait_for_page_ready(&mut self.pipe).await?;
                format!("Opened search for {query}")
            }
            ComputerAction::LaunchApp { .. } => {
                bail!("a browser session cannot start apps")
            }
            ComputerAction::HistoryBack => {
                let history = self
                    .pipe
                    .call("Page.getNavigationHistory", json!({}))
                    .await?;
                match previous_history_entry(&history) {
                    Some(entry) => {
                        self.pipe
                            .call("Page.navigateToHistoryEntry", json!({"entryId": entry}))
                            .await?;
                        wait_for_page_ready(&mut self.pipe).await?;
                        "Went back to the previous page".to_owned()
                    }
                    None => "There is no earlier page to go back to.".to_owned(),
                }
            }
            ComputerAction::LeftClick { x, y } => {
                mouse_click(&mut self.pipe, *x, *y, 1, "left").await?;
                format!("Clicked at ({x:.0}, {y:.0})")
            }
            ComputerAction::RightClick { x, y } => {
                mouse_click(&mut self.pipe, *x, *y, 1, "right").await?;
                format!("Right-clicked at ({x:.0}, {y:.0})")
            }
            ComputerAction::DoubleClick { x, y } => {
                mouse_click(&mut self.pipe, *x, *y, 2, "left").await?;
                format!("Double-clicked at ({x:.0}, {y:.0})")
            }
            ComputerAction::TripleClick { x, y } => {
                mouse_click(&mut self.pipe, *x, *y, 3, "left").await?;
                format!("Triple-clicked at ({x:.0}, {y:.0})")
            }
            ComputerAction::MouseMove { x, y } => {
                self.pipe
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseMoved","x":x,"y":y}),
                    )
                    .await?;
                format!("Moved pointer to ({x:.0}, {y:.0})")
            }
            ComputerAction::LeftClickDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            } => {
                self.pipe.call("Input.dispatchMouseEvent", json!({"type":"mousePressed","x":start_x,"y":start_y,"button":"left","clickCount":1})).await?;
                self.pipe
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseMoved","x":end_x,"y":end_y,"button":"left","buttons":1}),
                    )
                    .await?;
                self.pipe.call("Input.dispatchMouseEvent", json!({"type":"mouseReleased","x":end_x,"y":end_y,"button":"left","clickCount":1})).await?;
                format!("Dragged ({start_x:.0},{start_y:.0}) to ({end_x:.0},{end_y:.0})")
            }
            ComputerAction::Type { text } => {
                self.pipe
                    .call("Input.insertText", json!({"text": text}))
                    .await?;
                format!("Typed {} chars", text.chars().count())
            }
            ComputerAction::Keypress { keys } => {
                dispatch_keys(&mut self.pipe, keys).await?;
                format!("Pressed {}", keys.join("+"))
            }
            ComputerAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.pipe
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseWheel","x":x,"y":y,"deltaX":delta_x,"deltaY":delta_y}),
                    )
                    .await?;
                format!("Scrolled at ({x:.0}, {y:.0})")
            }
            ComputerAction::Wait { milliseconds } => {
                cancellable_sleep(Duration::from_millis((*milliseconds).min(10_000)), cancel)
                    .await?;
                format!("Waited {milliseconds}ms")
            }
            ComputerAction::Memorize { fact } => format!("Memorized: {fact}"),
            ComputerAction::AskUser { question } => {
                return self
                    .result(
                        ComputerActionStatus::WaitingForUser,
                        Some(question.clone()),
                        true,
                    )
                    .await;
            }
            ComputerAction::Terminate { response } => {
                return self
                    .result(
                        ComputerActionStatus::Finished,
                        response.clone().or_else(|| Some("Task finished.".into())),
                        false,
                    )
                    .await;
            }
        };
        if !matches!(
            action,
            ComputerAction::Screenshot | ComputerAction::Wait { .. }
        ) && settle_delay_ms > 0
        {
            cancellable_sleep(Duration::from_millis(settle_delay_ms), cancel).await?;
        }
        if !matches!(action, ComputerAction::Screenshot) {
            self.follow_new_tab().await?;
        }
        self.result(ComputerActionStatus::Ok, Some(message), false)
            .await
    }

    /// A link that opens a new tab would look like a click that did nothing:
    /// only this page is shown. Open its address here instead, which also lets
    /// going back return to where the link was.
    async fn follow_new_tab(&mut self) -> Result<()> {
        let mut address = None;
        for attempt in 0..10 {
            if attempt > 0 {
                sleep(Duration::from_millis(100)).await;
            }
            let targets = self
                .pipe
                .call_browser("Target.getTargets", json!({}))
                .await?;
            let opened: Vec<_> = targets["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|target| target["type"] == "page" && target["openerId"].is_string())
                .cloned()
                .collect();
            if opened.is_empty() {
                return Ok(());
            }
            address = opened
                .iter()
                .filter_map(|target| target["url"].as_str())
                .rfind(|url| url.starts_with("http://") || url.starts_with("https://"))
                .map(str::to_owned);
            // A page can open an empty tab first and fill in the address after.
            if address.is_some() || attempt == 9 {
                for target in &opened {
                    self.pipe
                        .call_browser(
                            "Target.closeTarget",
                            json!({"targetId": target["targetId"]}),
                        )
                        .await?;
                }
                break;
            }
        }
        if let Some(url) = address
            && ensure_public_navigation_url(&url).await.is_ok()
        {
            self.pipe.call("Page.navigate", json!({"url": url})).await?;
            wait_for_page_ready(&mut self.pipe).await?;
        }
        Ok(())
    }

    async fn result(
        &mut self,
        status: ComputerActionStatus,
        message: Option<String>,
        needs_approval: bool,
    ) -> Result<ComputerActionResult> {
        let capture = self
            .pipe
            .call("Page.captureScreenshot", json!({"format":"png"}))
            .await?;
        let screenshot_base64 = capture
            .get("data")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .context("Chromium screenshot missing image data")?;
        let info = self
            .pipe
            .call(
                "Runtime.evaluate",
                json!({"expression":"JSON.stringify({url: location.href, title: document.title})","returnByValue":true}),
            )
            .await?;
        let metadata = info
            .pointer("/result/value")
            .and_then(Value::as_str)
            .and_then(|value| serde_json::from_str::<Value>(value).ok())
            .unwrap_or(Value::Null);
        Ok(ComputerActionResult {
            status,
            message,
            screenshot_base64: Some(screenshot_base64),
            mime_type: Some("image/png".into()),
            viewport: Some(self.viewport.clone()),
            url: metadata
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_owned),
            title: metadata
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned),
            needs_approval,
            approval_id: None,
            execution_location: None,
            decided_by_client_id: None,
        })
    }

    async fn metadata(&mut self) -> Result<(Option<String>, Option<String>)> {
        let response = self
            .pipe
            .call(
                "Runtime.evaluate",
                json!({"expression":"JSON.stringify({url: location.href, title: document.title})","returnByValue":true}),
            )
            .await?;
        let metadata = response
            .pointer("/result/value")
            .and_then(Value::as_str)
            .and_then(|value| serde_json::from_str::<Value>(value).ok())
            .unwrap_or(Value::Null);
        Ok((
            metadata
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_owned),
            metadata
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ))
    }
}

impl Drop for CdpBrowserSession {
    fn drop(&mut self) {
        // `kill_on_drop` handles the child asynchronously; remove the profile
        // synchronously as a best-effort cleanup for broker/process shutdown.
        let _ = self.process.start_kill();
        remove_profile(&self.profile_dir);
    }
}

/// Delete a stopped browser's profile. Its network process outlives the browser
/// by a moment and writes its state back, so look again once that has ended.
fn remove_profile(profile_dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(profile_dir);
    let profile_dir = profile_dir.to_owned();
    std::thread::spawn(move || {
        for delay in [250, 1000] {
            std::thread::sleep(Duration::from_millis(delay));
            let _ = std::fs::remove_dir_all(&profile_dir);
        }
    });
}

/// A cold start on a busy machine takes far longer than a warm one: the first
/// ever launch may also build the font cache. A browser that quits is noticed
/// at once, so only one that hangs takes this long.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a running browser may take to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Keep the end of what the browser prints, and keep its pipe from filling.
fn recent_output(stderr: Option<tokio::process::ChildStderr>) -> Arc<std::sync::Mutex<String>> {
    const KEEP: usize = 1500;
    let recent = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut stderr) = stderr {
        let recent = Arc::clone(&recent);
        tokio::spawn(async move {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut buffer).await {
                let mut recent = recent.lock().expect("browser output");
                recent.push_str(&String::from_utf8_lossy(&buffer[..count]));
                let excess = recent.len().saturating_sub(KEEP);
                let start = recent.ceil_char_boundary(excess);
                recent.drain(..start);
            }
        });
    }
    recent
}

/// Runs until the browser has a page. The caller limits the time.
async fn attach_page_session(pipe: &mut CdpPipe) -> Result<String> {
    // Poll Target.getTargets until the initial about:blank page appears.
    loop {
        let targets = pipe.call_browser("Target.getTargets", json!({})).await?;
        let page = targets
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|target| target.get("type").and_then(Value::as_str) == Some("page"));
        if let Some(page) = page {
            let target_id = page
                .get("targetId")
                .and_then(Value::as_str)
                .context("page target missing id")?;
            let attached = pipe
                .call_browser(
                    "Target.attachToTarget",
                    json!({"targetId": target_id, "flatten": true}),
                )
                .await?;
            return attached
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .context("attachToTarget missing sessionId");
        }
        sleep(Duration::from_millis(100)).await;
    }
}

async fn cancellable_sleep(duration: Duration, cancel: Option<&ActionCancel>) -> Result<()> {
    let Some(cancel) = cancel else {
        sleep(duration).await;
        return Ok(());
    };
    tokio::select! {
        _ = sleep(duration) => Ok(()),
        _ = cancel.cancelled() => bail!("computer action cancelled"),
    }
}

async fn mouse_click(pipe: &mut CdpPipe, x: f64, y: f64, count: u8, button: &str) -> Result<()> {
    pipe.call(
        "Input.dispatchMouseEvent",
        json!({"type":"mousePressed","x":x,"y":y,"button":button,"clickCount":count}),
    )
    .await?;
    pipe.call(
        "Input.dispatchMouseEvent",
        json!({"type":"mouseReleased","x":x,"y":y,"button":button,"clickCount":count}),
    )
    .await?;
    Ok(())
}

async fn dispatch_keys(pipe: &mut CdpPipe, keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        bail!("Keypress requires at least one key.");
    }
    let keys: Vec<_> = keys.iter().map(|key| normalize_key(key)).collect();
    let modifiers = keys.iter().fold(0_u8, |bits, key| bits | key.modifier);
    let ordinary: Vec<_> = keys.iter().filter(|key| key.modifier == 0).collect();
    // Press modifiers first, keep their bitfield on ordinary keys, then release
    // in reverse. This makes Ctrl+A/Command+A real shortcuts rather than text.
    for key in keys.iter().filter(|key| key.modifier != 0) {
        pipe.call(
            "Input.dispatchKeyEvent",
            json!({"type":"rawKeyDown","key":key.key,"code":key.code,"modifiers":key.modifier,"windowsVirtualKeyCode":key.virtual_key,"nativeVirtualKeyCode":key.virtual_key}),
        )
        .await?;
    }
    for key in &ordinary {
        let text = key_text(key, modifiers);
        let mut event = json!({"type":if text.is_some() { "keyDown" } else { "rawKeyDown" },"key":text.as_deref().filter(|_| key.key.len() == 1).unwrap_or(&key.key),"code":key.code,"modifiers":modifiers,"windowsVirtualKeyCode":key.virtual_key,"nativeVirtualKeyCode":key.virtual_key});
        if let Some(text) = text {
            event["text"] = json!(text);
        }
        if cfg!(target_os = "macos")
            && let Some(command) = editing_command(key, modifiers)
        {
            event["commands"] = json!([command]);
        }
        pipe.call("Input.dispatchKeyEvent", event).await?;
        pipe.call(
            "Input.dispatchKeyEvent",
            json!({"type":"keyUp","key":key.key,"code":key.code,"modifiers":modifiers,"windowsVirtualKeyCode":key.virtual_key,"nativeVirtualKeyCode":key.virtual_key}),
        )
        .await?;
    }
    for key in keys.iter().rev().filter(|key| key.modifier != 0) {
        pipe.call(
            "Input.dispatchKeyEvent",
            json!({"type":"keyUp","key":key.key,"code":key.code,"modifiers":0,"windowsVirtualKeyCode":key.virtual_key,"nativeVirtualKeyCode":key.virtual_key}),
        )
        .await?;
    }
    Ok(())
}

/// What a key types. Without it Enter does not submit a form and a letter
/// writes nothing. Shortcuts type nothing.
fn key_text(key: &NormalizedKey, modifiers: u8) -> Option<String> {
    if modifiers & !SHIFT != 0 {
        return None;
    }
    if key.key == "Enter" {
        return Some("\r".into());
    }
    (key.key.chars().count() == 1).then(|| {
        if modifiers & SHIFT == 0 {
            key.key.clone()
        } else {
            key.key.to_uppercase()
        }
    })
}

/// The edit a shortcut stands for. macOS routes these through the menu bar,
/// which a headless browser does not have. Models ask for Ctrl on every system,
/// so Ctrl counts as Command. Clipboard shortcuts are left out: they would
/// reach the clipboard of the person using this Mac.
fn editing_command(key: &NormalizedKey, modifiers: u8) -> Option<&'static str> {
    if modifiers & (CTRL | META) == 0 {
        return None;
    }
    match (key.key.as_str(), modifiers & SHIFT != 0) {
        ("a", false) => Some("selectAll"),
        ("z", false) => Some("undo"),
        ("z", true) => Some("redo"),
        _ => None,
    }
}

const CTRL: u8 = 2;
const META: u8 = 4;
const SHIFT: u8 = 8;

#[derive(Debug, PartialEq, Eq)]
struct NormalizedKey {
    key: String,
    code: String,
    modifier: u8,
    virtual_key: u16,
}

fn normalize_key(raw: &str) -> NormalizedKey {
    let upper = raw.trim().to_ascii_uppercase();
    let (key, code, modifier, virtual_key) = match upper.as_str() {
        "CTRL" | "CONTROL" => ("Control".into(), "ControlLeft".into(), 2, 17),
        "CMD" | "COMMAND" | "META" => ("Meta".into(), "MetaLeft".into(), 4, 91),
        "ALT" | "OPTION" => ("Alt".into(), "AltLeft".into(), 1, 18),
        "SHIFT" => ("Shift".into(), "ShiftLeft".into(), 8, 16),
        "ENTER" | "RETURN" => ("Enter".into(), "Enter".into(), 0, 13),
        "TAB" => ("Tab".into(), "Tab".into(), 0, 9),
        "ESC" | "ESCAPE" => ("Escape".into(), "Escape".into(), 0, 27),
        "SPACE" | "SPACEBAR" => (" ".into(), "Space".into(), 0, 32),
        "BACKSPACE" => ("Backspace".into(), "Backspace".into(), 0, 8),
        "DELETE" | "DEL" => ("Delete".into(), "Delete".into(), 0, 46),
        "HOME" => ("Home".into(), "Home".into(), 0, 36),
        "END" => ("End".into(), "End".into(), 0, 35),
        "PAGEUP" | "PAGE_UP" | "PGUP" => ("PageUp".into(), "PageUp".into(), 0, 33),
        "PAGEDOWN" | "PAGE_DOWN" | "PGDN" => ("PageDown".into(), "PageDown".into(), 0, 34),
        "ARROWUP" | "UP" => ("ArrowUp".into(), "ArrowUp".into(), 0, 38),
        "ARROWDOWN" | "DOWN" => ("ArrowDown".into(), "ArrowDown".into(), 0, 40),
        "ARROWLEFT" | "LEFT" => ("ArrowLeft".into(), "ArrowLeft".into(), 0, 37),
        "ARROWRIGHT" | "RIGHT" => ("ArrowRight".into(), "ArrowRight".into(), 0, 39),
        value if value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic() => (
            value.to_ascii_lowercase(),
            format!("Key{value}"),
            0,
            value.as_bytes()[0] as u16,
        ),
        value if value.len() == 1 && value.as_bytes()[0].is_ascii_digit() => (
            value.into(),
            format!("Digit{value}"),
            0,
            value.as_bytes()[0] as u16,
        ),
        _ => (raw.to_owned(), raw.to_owned(), 0, 0),
    };
    NormalizedKey {
        key,
        code,
        modifier,
        virtual_key,
    }
}

/// The entry before the current one in a `Page.getNavigationHistory` reply.
/// The blank page a session starts on is not a page to go back to.
fn previous_history_entry(history: &Value) -> Option<i64> {
    let current = history["currentIndex"].as_u64()? as usize;
    let previous = history["entries"].get(current.checked_sub(1)?)?;
    (previous["url"] != "about:blank").then(|| previous["id"].as_i64())?
}

async fn wait_for_page_ready(pipe: &mut CdpPipe) -> Result<()> {
    for _ in 0..50 {
        let ready = pipe
            .call(
                "Runtime.evaluate",
                json!({"expression":"document.readyState","returnByValue":true}),
            )
            .await?;
        if matches!(
            ready.pointer("/result/value").and_then(Value::as_str),
            Some("interactive" | "complete")
        ) {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }
    bail!("navigation did not become ready within 5 seconds")
}

/// Whether a runnable Chromium binary is discoverable for browser computer use.
/// This intentionally validates `--version`, rather than merely checking that
/// a file exists, so callers never advertise an unusable driver.
pub fn chromium_available() -> bool {
    find_chromium(None).is_some()
}

/// Executable name or path discovered for Chromium-family browser sessions.
pub fn chromium_executable() -> Option<String> {
    find_chromium(None)
}

fn find_chromium(configured: Option<&str>) -> Option<String> {
    configured
        .map(str::to_owned)
        .or_else(|| std::env::var("BRAZIER_CHROMIUM_PATH").ok())
        .or_else(|| {
            [
                "chromium",
                "chromium-browser",
                "google-chrome",
                "google-chrome-stable",
            ]
            .iter()
            .find_map(|name| {
                std::process::Command::new(name)
                    .arg("--version")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .ok()
                    .filter(|status| status.success())
                    .map(|_| (*name).to_owned())
            })
        })
        .or_else(|| {
            let mut roots = vec![PathBuf::from("/Applications")];
            roots
                .extend(std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications")));
            cfg!(target_os = "macos")
                .then(|| chromium_app(&roots))
                .flatten()
        })
}

/// A Chromium-family app in one of these folders. Mac apps are not on the
/// command path, so looking for a command never finds them.
fn chromium_app(roots: &[PathBuf]) -> Option<String> {
    ["Google Chrome", "Chromium"].iter().find_map(|name| {
        roots
            .iter()
            .map(|root| root.join(format!("{name}.app/Contents/MacOS/{name}")))
            .find(|path| path.is_file())
            .map(|path| path.to_string_lossy().into_owned())
    })
}

/// Block browser computer-use from navigating to private/link-local targets.
/// `about:blank` remains allowed as the isolated profile's initial page.
async fn ensure_public_navigation_url(url: &str) -> Result<()> {
    if url == "about:blank" {
        return Ok(());
    }
    let parsed = reqwest::Url::parse(url).context("invalid navigation URL")?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https"),
        "Only http(s) URLs are allowed; no navigation was performed."
    );
    let host = parsed.host_str().context("navigation URL has no host")?;
    // Some Url serializers keep brackets around IPv6 literals; strip so parse works.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        #[cfg(test)]
        if ip.is_loopback() {
            // Integration tests drive an ephemeral loopback fixture page.
            return Ok(());
        }
        anyhow::ensure!(
            navigation_ip_is_public(ip),
            "Refusing to navigate to non-public address {ip}."
        );
        return Ok(());
    }
    #[cfg(not(test))]
    anyhow::ensure!(
        !host.eq_ignore_ascii_case("localhost") && !host.ends_with(".local"),
        "Refusing to navigate to local hostname {host}."
    );
    #[cfg(test)]
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    anyhow::ensure!(
        !host.ends_with(".local"),
        "Refusing to navigate to local hostname {host}."
    );
    let port = parsed.port_or_known_default().unwrap_or(443);
    let mut saw_address = false;
    for address in tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("resolve navigation host {host}"))?
    {
        saw_address = true;
        anyhow::ensure!(
            navigation_ip_is_public(address.ip()),
            "Refusing to navigate to {host}; it resolves to non-public address {}.",
            address.ip()
        );
    }
    anyhow::ensure!(
        saw_address,
        "Refusing to navigate to {host}; DNS returned no addresses."
    );
    Ok(())
}

fn navigation_ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            !(octets[0] == 0
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
                || (octets[0] == 198 && (18..=19).contains(&octets[1]))
                || octets[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return navigation_ip_is_public(IpAddr::V4(v4));
            }
            let segments = v6.segments();
            // Only global-unicast 2000::/3 is useful browser egress. This also
            // refuses local NAT64, discard-only, benchmarking, and transition
            // prefixes that can otherwise provide surprising internal paths.
            (segments[0] & 0xe000) == 0x2000
                && !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (segments[0] & 0xfe00) == 0xfc00
                    || (segments[0] & 0xffc0) == 0xfe80
                    || (segments[0] == 0x2001 && segments[1] == 0xdb8))
        }
    }
}

fn urlencoding_lite(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, byte| {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        };
        out
    })
}

/// Registry keeps only short map lookups under its global mutex. Each browser
/// has its own mutex, so a long `wait` in one session never blocks another.
pub struct BrowserSessionRegistry {
    sessions: Mutex<HashMap<String, Arc<Mutex<CdpBrowserSession>>>>,
    executable: Option<String>,
}

impl Default for BrowserSessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}
impl BrowserSessionRegistry {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            executable: None,
        }
    }
    #[cfg(test)]
    pub fn with_executable(executable: impl Into<String>) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            executable: Some(executable.into()),
        }
    }
    pub async fn open(&self, viewport: ComputerViewport) -> Result<String> {
        let session = CdpBrowserSession::launch(viewport, self.executable.as_deref()).await?;
        let id = session.id.clone();
        self.sessions
            .lock()
            .await
            .insert(id.clone(), Arc::new(Mutex::new(session)));
        Ok(id)
    }
    pub async fn close(&self, id: &str) {
        if let Some(session) = self.sessions.lock().await.remove(id) {
            session.lock().await.close().await;
        }
    }
    pub async fn is_alive(&self, id: &str) -> bool {
        let Some(session) = self.sessions.lock().await.get(id).cloned() else {
            return false;
        };
        let mut session = session.lock().await;
        matches!(session.process.try_wait(), Ok(None))
    }
    async fn session(&self, id: &str) -> Result<Arc<Mutex<CdpBrowserSession>>> {
        self.sessions
            .lock()
            .await
            .get(id)
            .cloned()
            .with_context(|| format!("unknown browser session {id}"))
    }
    pub async fn snapshot(
        &self,
        id: &str,
    ) -> Result<(ComputerViewport, Option<String>, Option<String>)> {
        let session = self.session(id).await?;
        let mut session = session.lock().await;
        let (url, title) = session.metadata().await?;
        Ok((session.viewport.clone(), url, title))
    }
    pub async fn execute(
        &self,
        id: &str,
        action: &ComputerAction,
        settle_delay_ms: u64,
        cancel: Option<&ActionCancel>,
    ) -> Result<ComputerActionResult> {
        self.session(id)
            .await?
            .lock()
            .await
            .execute(action, settle_delay_ms, cancel)
            .await
    }
    /// Start streaming live frames for a browser session. Re-entrant: calling
    /// again for a browser already screencasting simply subscribes more senders.
    pub async fn start_screencast(
        &self,
        id: &str,
        frames: broadcast::Sender<String>,
    ) -> Result<()> {
        self.session(id)
            .await?
            .lock()
            .await
            .start_screencast(frames)
            .await
    }
}
pub type SharedBrowserRegistry = Arc<BrowserSessionRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn a_browser_that_will_not_start_says_why() {
        let path = std::env::temp_dir().join(format!("brazier-browser-{}", Uuid::new_v4()));
        std::fs::write(&path, "#!/bin/sh\necho 'No usable sandbox!' >&2\nexit 7\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let viewport = ComputerViewport {
            width: 640,
            height: 480,
            device_pixel_ratio: None,
        };
        let error = CdpBrowserSession::launch(viewport, path.to_str())
            .await
            .err()
            .expect("the browser cannot start")
            .to_string();
        std::fs::remove_file(&path).unwrap();
        assert!(error.contains("No usable sandbox!"), "{error}");
        assert!(!error.contains("DevTools pipe within"), "{error}");
    }

    #[tokio::test]
    async fn unavailable_driver_never_fakes_a_screenshot() {
        let registry = BrowserSessionRegistry::with_executable("/definitely/missing/chromium");
        assert!(registry.open(ComputerViewport::default()).await.is_err());
    }
    #[test]
    fn finds_a_browser_app_in_an_applications_folder() {
        let folder = std::env::temp_dir().join(format!("brazier-apps-{}", Uuid::new_v4()));
        let roots = [folder.join("missing"), folder.clone()];
        assert_eq!(chromium_app(&roots), None);
        let binary = folder.join("Google Chrome.app/Contents/MacOS/Google Chrome");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "").unwrap();
        assert_eq!(chromium_app(&roots).as_deref(), binary.to_str());
        std::fs::remove_dir_all(folder).unwrap();
    }
    #[test]
    fn normalizes_model_key_names_for_cdp() {
        assert_eq!(
            normalize_key("CTRL"),
            NormalizedKey {
                key: "Control".into(),
                code: "ControlLeft".into(),
                modifier: 2,
                virtual_key: 17
            }
        );
        assert_eq!(
            normalize_key("cmd"),
            NormalizedKey {
                key: "Meta".into(),
                code: "MetaLeft".into(),
                modifier: 4,
                virtual_key: 91
            }
        );
        assert_eq!(
            normalize_key("ENTER"),
            NormalizedKey {
                key: "Enter".into(),
                code: "Enter".into(),
                modifier: 0,
                virtual_key: 13
            }
        );
        assert_eq!(
            normalize_key("a"),
            NormalizedKey {
                key: "a".into(),
                code: "KeyA".into(),
                modifier: 0,
                virtual_key: 65
            }
        );
        assert_eq!(
            normalize_key("ArrowUp"),
            NormalizedKey {
                key: "ArrowUp".into(),
                code: "ArrowUp".into(),
                modifier: 0,
                virtual_key: 38
            }
        );
    }
    #[tokio::test]
    async fn visit_url_refuses_private_and_link_local_targets() {
        for url in [
            "http://10.0.0.1/",
            "http://169.254.169.254/latest",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://something.local/",
        ] {
            let error = ensure_public_navigation_url(url)
                .await
                .expect_err(url)
                .to_string();
            assert!(
                error.contains("Refusing")
                    || error.contains("non-public")
                    || error.contains("local"),
                "{url} => {error}"
            );
        }
        // Literal public address avoids a DNS dependency in unit tests.
        ensure_public_navigation_url("https://93.184.216.34/")
            .await
            .expect("public host");
        ensure_public_navigation_url("about:blank")
            .await
            .expect("blank");
    }

    #[test]
    fn egress_classifier_rejects_every_non_public_address_family() {
        for address in [
            "0.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "192.0.0.1",
            "192.168.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
        ] {
            let ip = address.parse().unwrap();
            assert!(!navigation_ip_is_public(ip), "{address} must be blocked");
        }
        assert!(navigation_ip_is_public("93.184.216.34".parse().unwrap()));
        assert!(navigation_ip_is_public(
            "2606:4700:4700::1111".parse().unwrap()
        ));
    }

    /// A keep-alive origin: it answers every request on a connection with its
    /// own name until the client asks to close.
    async fn keep_alive_origin(name: &'static str) -> SocketAddr {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut pending = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    loop {
                        while let Some(end) =
                            pending.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&pending[..end]).to_lowercase();
                            pending.drain(..end + 4);
                            let close = head.contains("connection: close");
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{}\r\n{name}",
                                name.len(),
                                if close { "Connection: close\r\n" } else { "" }
                            );
                            if stream.write_all(response.as_bytes()).await.is_err() || close {
                                return;
                            }
                        }
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(count) => pending.extend_from_slice(&chunk[..count]),
                        }
                    }
                });
            }
        });
        address
    }

    /// A browser reuses a proxy connection for its next plain-HTTP request,
    /// which may be for another host. That request must never reach the first
    /// host's connection, where no address check happens.
    #[tokio::test]
    async fn egress_proxy_never_sends_a_second_request_to_the_first_host() {
        let first = keep_alive_origin("first").await;
        let second = keep_alive_origin("second").await;
        let proxy = PublicEgressProxy::launch().await.unwrap();
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = |target: SocketAddr| {
            format!(
                "GET http://{target}/ HTTP/1.1\r\nHost: {target}\r\nProxy-Connection: keep-alive\r\n\
                 Connection: keep-alive\r\n\r\n"
            )
        };
        client.write_all(request(first).as_bytes()).await.unwrap();
        let mut received = Vec::new();
        let mut chunk = [0_u8; 1024];
        while !received.ends_with(b"first") {
            let count = timeout(Duration::from_secs(5), client.read(&mut chunk))
                .await
                .expect("first response")
                .unwrap();
            assert!(count > 0, "closed before the first response");
            received.extend_from_slice(&chunk[..count]);
        }
        // The proxy may close the connection at once; a write can then fail.
        let _ = client.write_all(request(second).as_bytes()).await;
        let mut rest = Vec::new();
        while !rest.ends_with(b"first") && !rest.ends_with(b"second") {
            let read = timeout(Duration::from_secs(5), client.read(&mut chunk))
                .await
                .expect("the proxy neither answered nor closed");
            match read {
                Ok(0) | Err(_) => break,
                Ok(count) => rest.extend_from_slice(&chunk[..count]),
            }
        }
        let rest = String::from_utf8_lossy(&rest);
        assert!(
            !rest.contains("first"),
            "the second host's request was served by the first host: {rest}"
        );
    }

    #[tokio::test]
    async fn egress_proxy_rejects_private_literal_targets() {
        let error = public_target("10.0.0.1", 80).await.unwrap_err().to_string();
        assert!(error.contains("non-public"), "{error}");
    }

    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn a_wait_in_one_session_does_not_block_another() {
        assert!(
            chromium_available(),
            "Install Chromium or set BRAZIER_CHROMIUM_PATH to run this test"
        );
        let registry = BrowserSessionRegistry::new();
        let first = registry.open(ComputerViewport::default()).await.unwrap();
        let second = registry.open(ComputerViewport::default()).await.unwrap();
        let registry = Arc::new(registry);
        let wait_registry = Arc::clone(&registry);
        let wait = tokio::spawn(async move {
            wait_registry
                .execute(
                    &first,
                    &ComputerAction::Wait {
                        milliseconds: 10_000,
                    },
                    0,
                    None,
                )
                .await
                .unwrap();
        });
        sleep(Duration::from_millis(30)).await;
        registry
            .execute(&second, &ComputerAction::Screenshot, 0, None)
            .await
            .unwrap();
        // How long a screenshot takes depends on the machine. What matters is
        // that it did not have to wait for the other session.
        assert!(!wait.is_finished());
        wait.abort();
    }
    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn chromium_executes_real_dom_input_and_returns_a_viewport_screenshot() {
        assert!(
            chromium_available(),
            "Install Chromium or set BRAZIER_CHROMIUM_PATH to run this test"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // One document response is sufficient; Chromium may abandon its
            // favicon request when this small test server closes.
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0_u8; 4096];
                let _ = stream.read(&mut request).await;
                let body = r#"<!doctype html><title>ready</title><input id=i style='position:absolute;left:10px;top:10px' oninput='document.title="typed:"+this.value'><button style='position:absolute;left:10px;top:60px' onclick='document.title="clicked"'>go</button>"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        let registry = BrowserSessionRegistry::new();
        let viewport = ComputerViewport {
            width: 640,
            height: 480,
            device_pixel_ratio: Some(1.0),
        };
        let id = registry.open(viewport.clone()).await.unwrap();
        let navigated = registry
            .execute(
                &id,
                &ComputerAction::VisitUrl {
                    url: format!("http://{address}"),
                },
                0,
                None,
            )
            .await
            .unwrap();
        assert_eq!(navigated.title.as_deref(), Some("ready"));
        registry
            .execute(
                &id,
                &ComputerAction::LeftClick { x: 20.0, y: 20.0 },
                0,
                None,
            )
            .await
            .unwrap();
        let typed = registry
            .execute(
                &id,
                &ComputerAction::Type {
                    text: "hello".into(),
                },
                0,
                None,
            )
            .await
            .unwrap();
        assert_eq!(typed.title.as_deref(), Some("typed:hello"));
        registry
            .execute(
                &id,
                &ComputerAction::Keypress {
                    keys: vec!["CTRL".into(), "a".into()],
                },
                0,
                None,
            )
            .await
            .unwrap();
        let replaced = registry
            .execute(
                &id,
                &ComputerAction::Type {
                    text: "replaced".into(),
                },
                0,
                None,
            )
            .await
            .unwrap();
        assert_eq!(replaced.title.as_deref(), Some("typed:replaced"));
        let clicked = registry
            .execute(
                &id,
                &ComputerAction::LeftClick { x: 25.0, y: 75.0 },
                0,
                None,
            )
            .await
            .unwrap();
        assert_eq!(clicked.title.as_deref(), Some("clicked"));
        let png = base64::engine::general_purpose::STANDARD
            .decode(clicked.screenshot_base64.unwrap())
            .unwrap();
        assert_eq!(&png[16..20], &640_u32.to_be_bytes());
        assert_eq!(&png[20..24], &480_u32.to_be_bytes());
        registry.close(&id).await;
    }
    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn chromium_edits_submits_and_goes_back() {
        assert!(
            chromium_available(),
            "Install Chromium or set BRAZIER_CHROMIUM_PATH to run this test"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0_u8; 4096];
                    let read = stream.read(&mut request).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..read]).into_owned();
                    let path = request.split_whitespace().nth(1).unwrap_or("/");
                    let path = path.rsplit_once("://").map_or(path, |(_, rest)| {
                        rest.find('/').map_or("/", |at| &rest[at..])
                    });
                    let body = if path.starts_with("/found") {
                        format!("<!doctype html><title>{path}</title>")
                    } else {
                        // Going back may show the page as it was left or load it
                        // again, which restores the field without an input event.
                        r#"<!doctype html><title>start</title><style>*{position:absolute;margin:0}</style><body onpageshow='let q=document.forms[0].q;if(q.value)q.oninput()'><form action=/found><input name=q style='left:10px;top:10px;width:300px' oninput='document.title="typed:"+this.value'></form><a href=/found?tab target=_blank style='left:10px;top:60px'>open in a new tab</a>"#.to_owned()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let registry = BrowserSessionRegistry::new();
        let id = registry
            .open(ComputerViewport {
                width: 640,
                height: 480,
                device_pixel_ratio: Some(1.0),
            })
            .await
            .unwrap();
        let keys = |keys: &[&str]| ComputerAction::Keypress {
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
        };
        for (action, title) in [
            (
                ComputerAction::VisitUrl {
                    url: format!("http://{address}/"),
                },
                "start",
            ),
            (ComputerAction::LeftClick { x: 40.0, y: 20.0 }, "start"),
            (
                ComputerAction::Type {
                    text: "word".into(),
                },
                "typed:word",
            ),
            (keys(&["Backspace"]), "typed:wor"),
            (
                ComputerAction::DoubleClick { x: 20.0, y: 20.0 },
                "typed:wor",
            ),
            (keys(&["Delete"]), "typed:"),
            (ComputerAction::Type { text: "old".into() }, "typed:old"),
            (keys(&["Control", "a"]), "typed:old"),
            (keys(&["x"]), "typed:x"),
            (keys(&["Enter"]), "/found?q=x"),
            (ComputerAction::HistoryBack, "typed:x"),
            (ComputerAction::LeftClick { x: 40.0, y: 68.0 }, "/found?tab"),
            (ComputerAction::HistoryBack, "typed:x"),
        ] {
            let result = registry.execute(&id, &action, 600, None).await.unwrap();
            assert_eq!(result.title.as_deref(), Some(title), "after {action:?}");
        }
        registry.close(&id).await;
    }
    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn screencast_streams_live_jpeg_frames() {
        assert!(
            chromium_available(),
            "Install Chromium or set BRAZIER_CHROMIUM_PATH to run this test"
        );
        let registry = BrowserSessionRegistry::new();
        let viewport = ComputerViewport {
            width: 640,
            height: 480,
            device_pixel_ratio: Some(1.0),
        };
        let id = registry.open(viewport).await.unwrap();
        let (frames, mut rx) = tokio::sync::broadcast::channel::<String>(8);
        registry.start_screencast(&id, frames).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("screencast produced no frame within 5s")
            .expect("screencast stream closed before the first frame");
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(frame)
            .unwrap();
        assert_eq!(
            &jpeg[..3],
            &[0xFF, 0xD8, 0xFF],
            "expected a JPEG screencast frame"
        );
        registry.close(&id).await;
    }
}
