//! The receiver engine: advertising, MICE listener (TCP 7250) and the WFD session
//! it starts, per [MS-MICE] 3.1, with status reports for a UI.
//!
//! Per connection:
//! * Socket Connected: wait for SOURCE_READY, under the 30 s Session Establishment Timer.
//! * SOURCE_READY: connect back to the source's RTSP port (failure = tear down).
//! * Streaming: run RTSP while watching port 7250. STOP_PROJECTION or a lost 7250
//!   connection ends the stream, and the end of RTSP closes port 7250.
//! * Local disconnect: send STOP_PROJECTION, then close (3.1.4).
//! * Anything unexpected tears the 7250 connection down.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{debug, info, warn};
use wfd_core::{rtsp, AudioCodec, Event, State as SinkState, VideoMode, WfdSink};

use crate::config::Config;
use crate::discovery;
use crate::media::{MediaBackend, MediaSession};

const SESSION_ESTABLISHMENT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Ready {
        name: String,
        address: Option<String>,
        last_error: Option<String>,
    },
    /// `step`: 0 = source found, 1 = agreeing on formats, 2 = starting the stream.
    Connecting { source: String, step: u8 },
    /// The sender asked for a PIN: show it large, so it can be typed on the sender.
    ShowPin { source: String, pin: String },
    Casting(CastInfo),
    /// The engine could not run at all (e.g. port 7250 is in use).
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastInfo {
    pub source: String,
    pub video: Option<VideoMode>,
    pub audio: Option<AudioCodec>,
    pub uibc: bool,
}

pub type StatusFn = Arc<dyn Fn(Status) + Send + Sync>;

pub struct Engine {
    task: JoinHandle<()>,
    disconnect: Arc<Notify>,
    stop: Option<oneshot::Sender<()>>,
    direct: mpsc::UnboundedSender<DirectSource>,
    settings: watch::Sender<Arc<Config>>,
}

/// A source reached over Wi-Fi Direct (a phone): no MICE, connect straight to its RTSP port.
#[derive(Debug, Clone)]
pub struct DirectSource {
    pub name: String,
    pub rtsp: SocketAddr,
}

impl Engine {
    /// Starts the engine on the current tokio runtime.
    pub fn start(cfg: Arc<Config>, media: Arc<dyn MediaBackend>, status: StatusFn) -> Self {
        let disconnect = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = oneshot::channel();
        let (direct, direct_rx) = mpsc::unbounded_channel();
        let (settings, settings_rx) = watch::channel(cfg);
        // Linux: the Wi-Fi Direct code hands phones to this engine.
        discovery::set_direct_sink(direct.clone());
        let receiver = Receiver { settings: settings_rx, media, status, disconnect: disconnect.clone(), direct: direct_rx };
        // Windows: LumaCast receives phones itself (windows_own.rs hands them to `direct`),
        // independent of Windows' optional Wireless Display app.
        #[cfg(windows)]
        let task = tokio::spawn(receiver.run(stop_rx, OwnReceiver { direct: direct.clone(), running: None }));
        #[cfg(not(windows))]
        let task = tokio::spawn(receiver.run(stop_rx));
        Self { task, disconnect, stop: Some(stop_tx), direct, settings }
    }

    /// Starts over with new settings (also after something on the PC changed). The latest win.
    pub fn apply(&self, cfg: Arc<Config>) {
        self.settings.send_replace(cfg);
    }

    /// Casts from a source that set up a Wi-Fi Direct group with us (Android: the helper
    /// reports the phone's address once the group is up).
    pub fn cast_from(&self, source: DirectSource) {
        let _ = self.direct.send(source);
    }

    /// Ends the current projection from the receiver side.
    pub fn disconnect(&self) {
        self.disconnect.notify_waiters();
    }

    /// Stops advertising and listening; waits until everything is shut down.
    pub async fn stop(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

pub(crate) fn ready(cfg: &Config, last_error: Option<String>) -> Status {
    Status::Ready {
        name: cfg.receiver.name.clone(),
        address: discovery::default_route_ipv4().map(|ip| ip.to_string()),
        last_error,
    }
}

/// Windows: LumaCast's own Wi-Fi Direct receiver. It starts in the background (Windows can take
/// seconds) and stays up while other settings change.
#[cfg(windows)]
struct OwnReceiver {
    direct: mpsc::UnboundedSender<DirectSource>,
    running: Option<JoinHandle<Option<crate::windows_own::OwnSink>>>,
}

#[cfg(windows)]
impl OwnReceiver {
    async fn follow(&mut self, on: bool) {
        use discovery::P2pState;
        if !on {
            self.stop().await;
            discovery::report_p2p(P2pState::Off);
            return;
        }
        // Up, or still starting. One that failed starts again.
        if self.running.as_ref().is_some_and(|r| !r.is_finished()) {
            return;
        }
        if let Some(done) = self.running.take() {
            if let Ok(Some(own)) = done.await {
                self.running = Some(tokio::spawn(async move { Some(own) }));
                return;
            }
        }
        let direct = self.direct.clone();
        discovery::report_p2p(P2pState::Starting);
        self.running = Some(tokio::task::spawn_blocking(move || match crate::windows_own::OwnSink::start(direct) {
            Ok(own) => {
                discovery::report_p2p(P2pState::Advertising);
                Some(own)
            }
            Err(e) => {
                warn!(error = format!("{e:#}"), "LumaCast's Windows receiver didn't start");
                discovery::report_p2p(P2pState::Failed(format!("{e:#}")));
                None
            }
        }));
    }

    async fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            let own = running.await;
            // Dropping it waits for its thread.
            let _ = tokio::task::spawn_blocking(move || drop(own)).await;
        }
    }
}

struct Receiver {
    settings: watch::Receiver<Arc<Config>>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    disconnect: Arc<Notify>,
    direct: mpsc::UnboundedReceiver<DirectSource>,
}

impl Receiver {
    /// Receives until stopped, starting over whenever the settings change.
    async fn run(mut self, mut stop: oneshot::Receiver<()>, #[cfg(windows)] mut own: OwnReceiver) {
        loop {
            let cfg = self.settings.borrow_and_update().clone();
            #[cfg(windows)]
            own.follow(cfg.wifi.p2p_advertise).await;
            let mut advertiser = None;
            let mut settings = self.settings.clone();
            let stopping = tokio::select! {
                _ = &mut stop => true,
                _ = settings.changed() => false,
                () = self.serve(cfg, &mut advertiser) => unreachable!("serving never ends by itself"),
            };
            if let Some(a) = advertiser {
                a.shutdown().await;
            }
            if stopping {
                break;
            }
        }
        #[cfg(windows)]
        own.stop().await;
        discovery::report_p2p(discovery::P2pState::Off);
    }

    async fn serve(&mut self, cfg: Arc<Config>, advertiser: &mut Option<discovery::Advertiser>) {
        (self.status)(Status::Starting);
        let listener = self.listen().await;
        match discovery::start(&cfg) {
            Ok(a) => *advertiser = Some(a),
            Err(e) => warn!(error = format!("{e:#}"), "advertising failed; Windows may not list this receiver"),
        }
        info!(name = %cfg.receiver.name, port = mice::MICE_PORT, "waiting for Miracast sources");
        (self.status)(ready(&cfg, None));

        let mut active = Active::default();
        // Connected, but not casting yet. A stray connection must not end the cast in progress.
        let mut waiting: JoinSet<(SocketAddr, Result<MiceSource>)> = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) if waiting.len() < 8 => {
                        info!(%peer, "MICE connection");
                        waiting.spawn(async move { (peer, MiceSource::establish(stream, peer).await) });
                    }
                    Ok((_, peer)) => warn!(%peer, "too many waiting connections"),
                    // For example too many open files, or the source gave up at once.
                    Err(e) => {
                        warn!(%e, "accepting a connection");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                },
                Some(Ok((peer, source))) = waiting.join_next() => match source {
                    // 3.1.5.2: one connection at a time; the newest source wins (allowed by the spec).
                    Ok(source) => {
                        active.end().await;
                        let (cfg2, media, status, disconnect) = (cfg.clone(), self.media.clone(), self.status.clone(), self.disconnect.clone());
                        active.start(&cfg, &self.status, async move {
                            handle_connection(source, &cfg2, media, &status, &disconnect).await
                        });
                    }
                    Err(e) => {
                        warn!(%peer, error = format!("{e:#}"), "MICE connection torn down");
                        if !active.running() {
                            (self.status)(ready(&cfg, Some(format!("{e:#}"))));
                        }
                    }
                },
                Some(src) = self.direct.recv() => {
                    info!(source = %src.name, rtsp = %src.rtsp, "Wi-Fi Direct source");
                    active.end().await;
                    let (cfg2, media, status, disconnect) = (cfg.clone(), self.media.clone(), self.status.clone(), self.disconnect.clone());
                    active.start(&cfg, &self.status, async move {
                        let result = handle_direct(src, &cfg2, media, &status, &disconnect).await;
                        discovery::DIRECT_ENDED.notify_waiters();
                        result
                    });
                }
            }
        }
    }

    /// Opens port 7250. When another program has it, says so and keeps trying.
    async fn listen(&self) -> TcpListener {
        let mut reported = false;
        loop {
            match TcpListener::bind(("0.0.0.0", mice::MICE_PORT)).await {
                Ok(listener) => return listener,
                Err(e) => {
                    if !reported {
                        let error = format!("port {} is not available: {e}", mice::MICE_PORT);
                        warn!(%error, "can't receive yet");
                        (self.status)(Status::Failed(error));
                        reported = true;
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }
}

/// The cast in progress. A newer cast ends it, and so does stopping the receiver: a task that
/// is only let go would keep the cast, its picture and its ports alive on its own.
#[derive(Default)]
struct Active(Option<JoinHandle<()>>);

impl Active {
    fn running(&self) -> bool {
        self.0.as_ref().is_some_and(|cast| !cast.is_finished())
    }

    /// Ends the cast in progress and waits until its picture, sound and ports are free.
    async fn end(&mut self) {
        if let Some(old) = self.0.take() {
            old.abort();
            let _ = old.await;
        }
    }

    fn start(&mut self, cfg: &Arc<Config>, status: &StatusFn, cast: impl Future<Output = Result<()>> + Send + 'static) {
        let (cfg, status) = (cfg.clone(), status.clone());
        self.0 = Some(tokio::spawn(async move {
            let last_error = cast.await.err().map(|e| format!("{e:#}"));
            match &last_error {
                Some(error) => warn!(%error, "cast ended"),
                None => info!("cast ended"),
            }
            status(ready(&cfg, last_error));
        }));
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(cast) = self.0.take() {
            cast.abort();
        }
    }
}

struct MiceReader {
    rd: OwnedReadHalf,
    decoder: mice::Decoder,
    buf: [u8; 4096],
}

impl MiceReader {
    /// Next message, or `None` when the source closed the connection. Cancel-safe.
    async fn next(&mut self) -> Result<Option<mice::Message>> {
        loop {
            if let Some(msg) = self.decoder.next_message()? {
                return Ok(Some(msg));
            }
            let n = self.rd.read(&mut self.buf).await?;
            if n == 0 {
                return Ok(None);
            }
            self.decoder.push(&self.buf[..n]);
        }
    }
}

/// A PC that connected to port 7250 and is ready to cast.
struct MiceSource {
    rx: MiceReader,
    wr: OwnedWriteHalf,
    name: String,
    id: Option<Vec<u8>>,
    rtsp: SocketAddr,
}

impl MiceSource {
    async fn establish(stream: TcpStream, peer: SocketAddr) -> Result<Self> {
        keep_alive(&stream);
        let (rd, wr) = stream.into_split();
        let mut rx = MiceReader { rd, decoder: mice::Decoder::default(), buf: [0; 4096] };
        let ready = async {
            let Some(msg) = rx.next().await? else { bail!("the PC closed the connection before casting") };
            match msg.command {
                mice::Command::SourceReady => Ok(msg),
                mice::Command::StopProjection => bail!("the PC cancelled"),
                mice::Command::SessionRequest | mice::Command::SecurityHandshake | mice::Command::PinChallenge => {
                    bail!("the PC asked for an encrypted or PIN-protected connection, which isn't supported yet")
                }
                other => bail!("unexpected MICE message {other:?}"),
            }
        };
        let msg = tokio::time::timeout(SESSION_ESTABLISHMENT_TIMEOUT, ready)
            .await
            .context("the PC didn't start casting within 30 seconds")??;
        let port = msg.rtsp_port().unwrap_or(mice::DEFAULT_SOURCE_RTSP_PORT);
        Ok(Self {
            name: msg.friendly_name().unwrap_or_else(|| peer.ip().to_string()),
            id: msg.source_id().map(<[u8]>::to_vec),
            rtsp: SocketAddr::new(peer.ip(), port),
            rx,
            wr,
        })
    }
}

/// Notices within about 20 seconds when the other side vanished (out of Wi-Fi range, switched
/// off), instead of showing its last picture for hours.
fn keep_alive(stream: &TcpStream) {
    let probe = socket2::TcpKeepalive::new().with_time(Duration::from_secs(8)).with_interval(Duration::from_secs(2));
    #[cfg(not(windows))]
    let probe = probe.with_retries(5);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&probe) {
        debug!(%e, "TCP keepalive");
    }
}

async fn handle_connection(
    source: MiceSource,
    cfg: &Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: &StatusFn,
    disconnect: &Notify,
) -> Result<()> {
    let MiceSource { mut rx, mut wr, name, id, rtsp: target } = source;
    info!(source = %name, %target, "source ready, connecting RTSP");
    status(Status::Connecting { source: name.clone(), step: 0 });

    // Listening from the start, so a click on Disconnect counts at any moment.
    let cancelled = disconnect.notified();
    tokio::pin!(cancelled);
    cancelled.as_mut().enable();

    let session = async {
        let rtsp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(target))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r.map_err(Into::into))
            .with_context(|| format!("couldn't reach {name} at {target}"))?;
        rtsp.set_nodelay(true)?;
        keep_alive(&rtsp);
        status(Status::Connecting { source: name.clone(), step: 1 });
        run_session(rtsp, target, cfg.clone(), media, status.clone(), name.clone(), std::future::pending()).await
    };
    tokio::pin!(session);
    loop {
        tokio::select! {
            result = &mut session => {
                // 3.1.7: RTSP teardown or loss closes the session, including port 7250.
                let _ = wr.shutdown().await;
                return result;
            }
            msg = rx.next() => match msg? {
                None => {
                    info!(source = %name, "port 7250 connection lost, stopping");
                    return Ok(());
                }
                Some(m) if m.command == mice::Command::StopProjection => {
                    info!(source = %name, "source stopped projection");
                    return Ok(());
                }
                Some(m) => bail!("unexpected MICE message {:?} during projection", m.command),
            },
            () = &mut cancelled => {
                info!(source = %name, "disconnecting at the receiver's request");
                let stop = mice::Message::stop_projection(&cfg.receiver.name, id.as_deref()).encode()?;
                let _ = tokio::time::timeout(Duration::from_secs(1), async {
                    let _ = wr.write_all(&stop).await;
                    let _ = wr.shutdown().await;
                })
                .await;
                return Ok(());
            }
        }
    }
}

/// A phone over Wi-Fi Direct: the group is already up, so connect to its RTSP port.
/// Phones start their RTSP server a moment after the group forms, so retry briefly.
async fn handle_direct(
    src: DirectSource,
    cfg: &Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: &StatusFn,
    disconnect: &Notify,
) -> Result<()> {
    status(Status::Connecting { source: src.name.clone(), step: 0 });
    let cancelled = disconnect.notified();
    tokio::pin!(cancelled);
    cancelled.as_mut().enable();
    let connect = async {
        let mut attempt = 0;
        loop {
            match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(src.rtsp)).await {
                Ok(Ok(s)) => return Ok(s),
                Ok(Err(e)) if attempt < 10 => debug!(%e, "RTSP not up yet"),
                Err(_) if attempt < 10 => debug!("RTSP connect timed out"),
                Ok(Err(e)) => return Err(e).with_context(|| format!("couldn't reach {} at {}", src.name, src.rtsp)),
                Err(_) => bail!("couldn't reach {} at {}", src.name, src.rtsp),
            }
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let rtsp = tokio::select! {
        connected = connect => connected?,
        () = &mut cancelled => return Ok(()),
    };
    rtsp.set_nodelay(true)?;
    keep_alive(&rtsp);
    status(Status::Connecting { source: src.name.clone(), step: 1 });
    run_session(rtsp, src.rtsp, cfg.clone(), media, status.clone(), src.name.clone(), cancelled).await
}

/// One WFD session: we are the RTSP client, the source drives the exchange.
async fn run_session(
    mut stream: TcpStream,
    target: SocketAddr,
    cfg: Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    source: String,
    cancelled: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(cancelled);
    // Set once we asked the source to stop: how long it may take to answer.
    let mut leave_at: Option<tokio::time::Instant> = None;
    let mut sink_cfg = cfg.sink_config();
    sink_cfg.aac = media.plays_aac();
    let mut sink = WfdSink::new(sink_cfg, target.ip().to_string());
    let mut decoder = rtsp::Decoder::new();
    let mut playback: Option<Box<dyn MediaSession>> = None;
    let mut uibc_cap: Option<wfd_core::UibcCapability> = None;
    // Sends the user's keyboard and mouse to the source while the source accepts them.
    let mut uibc_link: Option<UibcLink> = None;
    let mut buf = vec![0u8; 16 * 1024];
    let mut announced_setup = false;
    // The first key frame is often sent before playback listens, and phones repeat it only
    // every 15 s or so. Ask for fresh ones shortly after the start.
    let mut key_frames: Vec<tokio::time::Instant> = Vec::new();
    let mut picture_check = tokio::time::interval(Duration::from_millis(500));
    picture_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let next_key_frame = key_frames.first().copied();
        let n = tokio::select! {
            n = stream.read(&mut buf) => n?,
            () = &mut cancelled, if leave_at.is_none() => {
                info!(%source, "disconnecting at the receiver's request");
                playback = None;
                for event in sink.teardown() {
                    if let Event::Send(out) = event {
                        let _ = tokio::time::timeout(Duration::from_millis(500), stream.write_all(&out.to_bytes())).await;
                    }
                }
                leave_at = Some(tokio::time::Instant::now() + Duration::from_millis(500));
                continue;
            }
            () = tokio::time::sleep_until(leave_at.unwrap_or_else(tokio::time::Instant::now)), if leave_at.is_some() => return Ok(()),
            _ = tokio::time::sleep_until(next_key_frame.unwrap_or_else(tokio::time::Instant::now)), if next_key_frame.is_some() => {
                key_frames.remove(0);
                if let Some(request) = sink.request_idr() {
                    debug!("asking for a key frame");
                    stream.write_all(&request.to_bytes()).await?;
                }
                continue;
            }
            _ = picture_check.tick(), if playback.is_some() => {
                if let Some(why) = playback.as_ref().and_then(|p| p.failed()) {
                    bail!("playback stopped: {why}");
                }
                if key_frames.is_empty() && playback.as_ref().is_some_and(|p| p.needs_key_frame()) {
                    key_frames.push(tokio::time::Instant::now());
                }
                continue;
            }
        };
        if n == 0 {
            info!("source closed the RTSP connection");
            break;
        }
        decoder.push(&buf[..n]);
        while let Some(msg) = decoder.next_message()? {
            debug!(start = ?msg.start, "RTSP <-");
            for event in sink.handle(msg) {
                match event {
                    Event::Send(out) => {
                        debug!(start = ?out.start, "RTSP ->");
                        stream.write_all(&out.to_bytes()).await?;
                    }
                    Event::StartMedia(_) if leave_at.is_some() => {}
                    Event::StartMedia(params) => {
                        // The old one first: it holds the port and the sound.
                        drop(playback.take());
                        playback = Some(media.start(&cfg, &params)?);
                        let now = tokio::time::Instant::now();
                        key_frames = [500, 2000].map(|ms| now + Duration::from_millis(ms)).to_vec();
                        status(Status::Casting(CastInfo {
                            source: source.clone(),
                            video: params.video,
                            audio: params.audio,
                            uibc: uibc_link.is_some(),
                        }));
                    }
                    Event::StopMedia => playback = None,
                    Event::UibcAvailable(cap) => {
                        info!(?cap, "source offers keyboard/mouse back-channel");
                        uibc_cap = Some(cap);
                    }
                    Event::UibcEnabled(true) if cfg.input.uibc && uibc_link.is_none() => {
                        if let Some(cap) = uibc_cap.clone() {
                            let stream_size = sink.negotiated_video().map_or((1920, 1080), |v| (v.width, v.height));
                            match UibcLink::open(target.ip(), &cap, stream_size) {
                                Ok(link) => uibc_link = Some(link),
                                Err(e) => warn!(port = ?cap.port, error = %e, "UIBC connect failed"),
                            }
                        }
                    }
                    Event::UibcEnabled(_) => uibc_link = None,
                    Event::Closed => return Ok(()),
                }
            }
            if !announced_setup && sink.state() == SinkState::SettingUp {
                announced_setup = true;
                status(Status::Connecting { source: source.clone(), step: 2 });
            }
        }
    }
    drop((playback, uibc_link));
    Ok(())
}

/// The open UIBC connection: input from [`crate::input::send`] goes out as UIBC packets
/// until this is dropped.
struct UibcLink {
    task: JoinHandle<()>,
}

impl UibcLink {
    /// Connects in the background: the source goes on talking RTSP meanwhile.
    fn open(ip: std::net::IpAddr, cap: &wfd_core::UibcCapability, stream: (u16, u16)) -> Result<Self> {
        let port = cap.port.ok_or_else(|| anyhow::anyhow!("source gave no UIBC port"))?;
        let mut encoder = crate::input::Encoder::new(cap.generic || !cap.hidc, cap.hidc, stream);
        let (generic, hidc) = (cap.generic, cap.hidc);
        let (tx, mut rx) = mpsc::channel(crate::input::QUEUE);
        crate::input::set_sink(Some(tx));
        let task = tokio::spawn(async move {
            let mut tcp = match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((ip, port))).await {
                Ok(Ok(tcp)) => tcp,
                Ok(Err(e)) => return warn!(port, error = %e, "UIBC connect failed"),
                Err(_) => return warn!(port, "UIBC connect timed out"),
            };
            tcp.set_nodelay(true).ok();
            info!(port, generic, hidc, ?stream, "UIBC connected: keyboard and mouse go to the source");
            for packet in encoder.start() {
                if tcp.write_all(&packet).await.is_err() {
                    return;
                }
            }
            while let Some(event) = rx.recv().await {
                for packet in encoder.encode(event) {
                    if let Err(e) = tcp.write_all(&packet).await {
                        return warn!(error = %e, "UIBC connection lost");
                    }
                }
            }
        });
        Ok(Self { task })
    }
}

impl Drop for UibcLink {
    fn drop(&mut self) {
        crate::input::set_sink(None);
        self.task.abort();
    }
}
