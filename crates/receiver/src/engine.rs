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

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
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
        // Linux: the Wi-Fi Direct code hands phones to this engine.
        discovery::set_direct_sink(direct.clone());
        // Windows: LumaCast receives phones itself (windows_own.rs hands them to `direct`),
        // independent of Windows' optional Wireless Display app.
        #[cfg(windows)]
        let task = {
            let own = crate::windows_own::OwnSink::start(direct.clone());
            let disconnect = disconnect.clone();
            tokio::spawn(async move {
                // The window shows this as "Phones & Win + K"; without it, it stays at "Starting…".
                let _own = match own {
                    Ok(own) => {
                        crate::discovery::report_p2p(crate::discovery::P2pState::Advertising);
                        Some(own)
                    }
                    Err(e) => {
                        warn!(error = format!("{e:#}"), "LumaCast's Windows receiver didn't start");
                        crate::discovery::report_p2p(crate::discovery::P2pState::Failed(format!("{e:#}")));
                        None
                    }
                };
                run(cfg, media, status, disconnect, stop_rx, direct_rx).await;
            })
        };
        #[cfg(not(windows))]
        let task = tokio::spawn(run(cfg, media, status, disconnect.clone(), stop_rx, direct_rx));
        Self { task, disconnect, stop: Some(stop_tx), direct }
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

async fn run(
    cfg: Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    disconnect: Arc<Notify>,
    stop: oneshot::Receiver<()>,
    direct: mpsc::UnboundedReceiver<DirectSource>,
) {
    status(Status::Starting);
    let advertiser = match discovery::start(&cfg).await {
        Ok(a) => Some(a),
        Err(e) => {
            warn!(error = format!("{e:#}"), "advertising failed; Windows may not list this receiver");
            None
        }
    };
    let result = tokio::select! {
        r = serve(cfg.clone(), media, status.clone(), disconnect, direct) => r,
        _ = stop => Ok(()),
    };
    if let Err(e) = result {
        warn!(error = format!("{e:#}"), "receiver stopped");
        status(Status::Failed(format!("{e:#}")));
    }
    if let Some(a) = advertiser {
        a.shutdown().await;
    }
}

async fn serve(
    cfg: Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    disconnect: Arc<Notify>,
    mut direct: mpsc::UnboundedReceiver<DirectSource>,
) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", mice::MICE_PORT))
        .await
        .with_context(|| format!("port {} is not available", mice::MICE_PORT))?;
    info!(name = %cfg.receiver.name, port = mice::MICE_PORT, "waiting for Miracast sources");
    status(ready(&cfg, None));

    let mut active = Active::default();
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => accepted?,
            Some(src) = direct.recv() => {
                info!(source = %src.name, rtsp = %src.rtsp, "Wi-Fi Direct source");
                let (cfg, media, status, disconnect) = (cfg.clone(), media.clone(), status.clone(), disconnect.clone());
                let handle = tokio::spawn(async move {
                    let last_error = handle_direct(src, &cfg, media, &status, &disconnect)
                        .await
                        .err()
                        .map(|e| {
                            warn!(error = format!("{e:#}"), "Wi-Fi Direct cast ended");
                            format!("{e:#}")
                        });
                    status(ready(&cfg, last_error));
                });
                active.replace(handle);
                continue;
            }
        };
        info!(%peer, "MICE connection");
        let (cfg, media, status, disconnect) = (cfg.clone(), media.clone(), status.clone(), disconnect.clone());
        let handle = tokio::spawn(async move {
            let result = handle_connection(stream, peer, &cfg, media, &status, &disconnect).await;
            let last_error = match result {
                Ok(()) => {
                    info!(%peer, "MICE connection closed");
                    None
                }
                Err(e) => {
                    warn!(%peer, error = format!("{e:#}"), "MICE connection torn down");
                    Some(format!("{e:#}"))
                }
            };
            status(ready(&cfg, last_error));
        });
        // 3.1.5.2: one connection at a time; the newest source wins (allowed by the spec).
        active.replace(handle);
    }
}

/// The cast in progress. A newer cast ends it, and so does stopping the receiver: a task that
/// is only let go would keep the cast, its picture and its ports alive on its own.
#[derive(Default)]
struct Active(Option<JoinHandle<()>>);

impl Active {
    fn replace(&mut self, cast: JoinHandle<()>) {
        if let Some(old) = self.0.replace(cast) {
            old.abort();
        }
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

async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    cfg: &Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: &StatusFn,
    disconnect: &Notify,
) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut mice_rx = MiceReader { rd, decoder: mice::Decoder::default(), buf: [0; 4096] };

    let establish = async {
        loop {
            let Some(msg) = mice_rx.next().await? else { bail!("the PC closed the connection before casting") };
            match msg.command {
                mice::Command::SourceReady => return Ok(msg),
                mice::Command::StopProjection => bail!("the PC cancelled"),
                mice::Command::SessionRequest | mice::Command::SecurityHandshake | mice::Command::PinChallenge => {
                    bail!("the PC asked for an encrypted or PIN-protected connection, which isn't supported yet")
                }
                other => bail!("unexpected MICE message {other:?}"),
            }
        }
    };
    let ready_msg = tokio::time::timeout(SESSION_ESTABLISHMENT_TIMEOUT, establish)
        .await
        .context("the PC didn't start casting within 30 seconds")??;

    let port = ready_msg.rtsp_port().unwrap_or(mice::DEFAULT_SOURCE_RTSP_PORT);
    let source = ready_msg.friendly_name().unwrap_or_else(|| peer.ip().to_string());
    let source_id = ready_msg.source_id().map(<[u8]>::to_vec);
    let target = SocketAddr::new(peer.ip(), port);
    info!(%source, %target, "source ready, connecting RTSP");
    status(Status::Connecting { source: source.clone(), step: 0 });

    let rtsp = TcpStream::connect(target)
        .await
        .with_context(|| format!("couldn't reach {source} at {target}"))?;
    rtsp.set_nodelay(true)?;
    status(Status::Connecting { source: source.clone(), step: 1 });

    let session = run_session(rtsp, target, cfg.clone(), media, status.clone(), source.clone());
    tokio::pin!(session);
    loop {
        tokio::select! {
            result = &mut session => {
                // 3.1.7: RTSP teardown or loss closes the session, including port 7250.
                let _ = wr.shutdown().await;
                return result;
            }
            msg = mice_rx.next() => match msg? {
                None => {
                    info!(%source, "port 7250 connection lost, stopping");
                    return Ok(());
                }
                Some(m) if m.command == mice::Command::StopProjection => {
                    info!(%source, "source stopped projection");
                    return Ok(());
                }
                Some(m) => bail!("unexpected MICE message {:?} during projection", m.command),
            },
            _ = disconnect.notified() => {
                info!(%source, "disconnecting at the receiver's request");
                let stop = mice::Message::stop_projection(&cfg.receiver.name, source_id.as_deref()).encode()?;
                let _ = wr.write_all(&stop).await;
                let _ = wr.shutdown().await;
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
    let mut attempt = 0;
    let rtsp = loop {
        match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(src.rtsp)).await {
            Ok(Ok(s)) => break s,
            Ok(Err(e)) if attempt < 10 => debug!(%e, "RTSP not up yet"),
            Err(_) if attempt < 10 => debug!("RTSP connect timed out"),
            Ok(Err(e)) => return Err(e).with_context(|| format!("couldn't reach {} at {}", src.name, src.rtsp)),
            Err(_) => bail!("couldn't reach {} at {}", src.name, src.rtsp),
        }
        attempt += 1;
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    rtsp.set_nodelay(true)?;
    status(Status::Connecting { source: src.name.clone(), step: 1 });
    tokio::select! {
        r = run_session(rtsp, src.rtsp, cfg.clone(), media, status.clone(), src.name.clone()) => r,
        _ = disconnect.notified() => {
            info!(source = %src.name, "disconnecting at the receiver's request");
            Ok(())
        }
    }
}

/// One WFD session: we are the RTSP client, the source drives the exchange.
async fn run_session(
    mut stream: TcpStream,
    target: SocketAddr,
    cfg: Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    source: String,
) -> Result<()> {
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
            _ = tokio::time::sleep_until(next_key_frame.unwrap_or_else(tokio::time::Instant::now)), if next_key_frame.is_some() => {
                key_frames.remove(0);
                if let Some(request) = sink.request_idr() {
                    debug!("asking for a key frame");
                    stream.write_all(&request.to_bytes()).await?;
                }
                continue;
            }
            _ = picture_check.tick(), if playback.is_some() => {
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
                    Event::StartMedia(params) => {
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
                            match UibcLink::open(target.ip(), &cap, stream_size).await {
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
    async fn open(ip: std::net::IpAddr, cap: &wfd_core::UibcCapability, stream: (u16, u16)) -> Result<Self> {
        let port = cap.port.ok_or_else(|| anyhow::anyhow!("source gave no UIBC port"))?;
        let mut tcp = TcpStream::connect((ip, port)).await?;
        tcp.set_nodelay(true).ok();
        info!(port, generic = cap.generic, hidc = cap.hidc, ?stream, "UIBC connected: keyboard and mouse go to the source");
        let mut encoder = crate::input::Encoder::new(cap.generic || !cap.hidc, cap.hidc, stream);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        crate::input::set_sink(Some(tx));
        let task = tokio::spawn(async move {
            for packet in encoder.start() {
                if tcp.write_all(&packet).await.is_err() {
                    return;
                }
            }
            while let Some(event) = rx.recv().await {
                for packet in encoder.encode(event) {
                    if let Err(e) = tcp.write_all(&packet).await {
                        warn!(error = %e, "UIBC connection lost");
                        return;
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
