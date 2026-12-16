//! Windows: receiving through Windows' own Miracast receiver (`MiracastReceiver`).
//!
//! Windows doesn't let apps put the Wi-Fi Display IE into Wi-Fi Direct advertisements
//! (see `p2p_windows.rs`), so neither phones nor Win + K could find a receiver Lumacast
//! runs itself. `MiracastReceiver` makes Windows advertise under Lumacast's name and
//! handle the connection: classic Wi-Fi Direct from phones, and Miracast over
//! Infrastructure (MS-MICE) from Windows PCs. Windows decodes the stream; Lumacast plays
//! it in a `MediaPlayer` in frame-server mode, copies each frame through Direct3D 11
//! and hands RGBA pixels to the UI. Audio plays through `MediaPlayer` itself.
//!
//! Tested from a desktop (non-UWP) process: `CreateSessionAsync(null)` works, although
//! the documentation describes a UWP view.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use anyhow::{bail, Context, Result};
use tokio::sync::{oneshot, Notify};
use tracing::{info, warn};
use windows::core::{IInspectable, Interface, Ref, HSTRING};
use windows::ApplicationModel::Core::CoreApplicationView;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
use windows::Media::Miracast::*;
use windows::Media::Playback::{IMediaPlaybackSource, MediaPlayer, MediaPlayerFailedEventArgs};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;

use crate::config::Config;
use crate::discovery::{self, report_p2p, P2pState};
use crate::engine::{ready, CastInfo, Status, StatusFn};
use crate::media::{FrameOutput, MediaBackend};

enum Command {
    Disconnect,
    Stop,
}

/// Runs until `stop` fires. Same contract as the engine's own `run`.
pub(crate) async fn run(
    cfg: Arc<Config>,
    media: Arc<dyn MediaBackend>,
    status: StatusFn,
    disconnect: Arc<Notify>,
    stop: oneshot::Receiver<()>,
) {
    status(Status::Starting);
    // mDNS for GNOME Network Displays (Windows' receiver answers on TCP 7250 itself).
    let advertiser = match discovery::start(&cfg).await {
        Ok(a) => Some(a),
        Err(e) => {
            warn!(error = format!("{e:#}"), "mDNS publishing failed");
            None
        }
    };

    let (tx, rx) = mpsc::channel::<Command>();
    let thread = {
        let (cfg, status) = (cfg.clone(), status.clone());
        let frames = media.frame_output();
        std::thread::Builder::new().name("miracast-receiver".into()).spawn(move || {
            // SAFETY: COM for this thread, balanced below.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if let Err(e) = serve(&cfg, &status, frames, rx) {
                warn!(error = format!("{e:#}"), "Windows Miracast receiver stopped");
                report_p2p(P2pState::Failed(format!("{e:#}")));
                status(Status::Failed(format!("{e:#}")));
            }
            if com.is_ok() {
                // SAFETY: matches the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
        })
    };
    let thread = match thread {
        Ok(t) => t,
        Err(e) => {
            status(Status::Failed(format!("starting the receiver thread: {e}")));
            return;
        }
    };

    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = disconnect.notified() => { let _ = tx.send(Command::Disconnect); }
            _ = &mut stop => break,
        }
    }
    let _ = tx.send(Command::Stop);
    let _ = tokio::task::spawn_blocking(move || thread.join()).await;
    if let Some(a) = advertiser {
        a.shutdown().await;
    }
}

/// What the event handlers share.
struct Shared {
    cfg: Config,
    status: StatusFn,
    frames: Option<FrameOutput>,
    connection: Mutex<Option<MiracastReceiverConnection>>,
    source: Mutex<String>,
    player: Mutex<Option<MediaPlayer>>,
    casting: AtomicBool,
}

impl Shared {
    fn ready(&self, last_error: Option<String>) {
        self.casting.store(false, Ordering::Relaxed);
        (self.status)(ready(&self.cfg, last_error));
    }
}

fn serve(cfg: &Config, status: &StatusFn, frames: Option<FrameOutput>, rx: mpsc::Receiver<Command>) -> Result<()> {
    let receiver = MiracastReceiver::new().context("Windows' Miracast receiver is not available")?;
    let st = receiver.GetStatus()?;
    info!(listening = ?st.ListeningStatus()?, wifi = ?st.WiFiStatus()?, "Windows Miracast receiver");
    if st.WiFiStatus()? == MiracastReceiverWiFiStatus::MiracastNotSupported {
        report_p2p(P2pState::Unsupported(
            "this PC's Wi-Fi can't do Miracast, so phones and Win + K can't find it".into(),
        ));
    }

    let settings = receiver.GetDefaultSettings()?;
    settings.SetFriendlyName(&HSTRING::from(cfg.receiver.name.as_str()))?;
    settings.SetModelName(&HSTRING::from("LunaCast"))?;
    settings.SetModelNumber(&HSTRING::from(crate::VERSION.trim()))?;
    settings.SetAuthorizationMethod(MiracastReceiverAuthorizationMethod::PinDisplayIfRequested)?;
    settings.SetRequireAuthorizationFromKnownTransmitters(false)?;
    let applied = receiver.DisconnectAllAndApplySettings(&settings)?;
    if applied.Status()? != MiracastReceiverApplySettingsStatus::Success {
        bail!("Windows refused the receiver settings ({:?})", applied.Status()?);
    }

    let session = receiver
        .CreateSessionAsync(None::<&CoreApplicationView>)?
        .get()
        .context("creating the Miracast session")?;
    session.SetAllowConnectionTakeover(true)?;

    let shared = Arc::new(Shared {
        cfg: cfg.clone(),
        status: status.clone(),
        frames,
        connection: Mutex::new(None),
        source: Mutex::new(String::new()),
        player: Mutex::new(None),
        casting: AtomicBool::new(false),
    });

    let s = shared.clone();
    session.ConnectionCreated(&TypedEventHandler::new(
        move |_, args: Ref<'_, MiracastReceiverConnectionCreatedEventArgs>| {
            if let Some(a) = args.as_ref() {
                let connection = a.Connection()?;
                let name = connection.Transmitter()?.Name()?.to_string();
                info!(source = %name, "Miracast source connected");
                *s.source.lock().unwrap() = name.clone();
                *s.connection.lock().unwrap() = Some(connection);
                // Windows makes a PIN only when the sender asks for one.
                let pin = a.Pin().map(|p| p.to_string()).unwrap_or_default();
                if pin.is_empty() {
                    (s.status)(Status::Connecting { source: name, step: 1 });
                } else {
                    info!(source = %name, "the sender asked for a PIN");
                    (s.status)(Status::ShowPin { source: name, pin });
                }
            }
            Ok(())
        },
    ))?;

    let s = shared.clone();
    session.MediaSourceCreated(&TypedEventHandler::new(
        move |_, args: Ref<'_, MiracastReceiverMediaSourceCreatedEventArgs>| {
            if let Some(a) = args.as_ref() {
                let source = s.source.lock().unwrap().clone();
                (s.status)(Status::Connecting { source, step: 2 });
                if let Err(e) = play(&s, a.MediaSource()?) {
                    warn!(error = format!("{e:#}"), "starting playback");
                }
            }
            Ok(())
        },
    ))?;

    let s = shared.clone();
    session.Disconnected(&TypedEventHandler::new(move |_, _: Ref<'_, MiracastReceiverDisconnectedEventArgs>| {
        info!("Miracast source disconnected");
        stop_playback(&s);
        s.ready(None);
        Ok(())
    }))?;

    let started = session.Start()?;
    if started.Status()? != MiracastReceiverSessionStartStatus::Success {
        let why = match started.Status()? {
            MiracastReceiverSessionStartStatus::MiracastNotSupported => {
                "this PC can't receive Miracast (Wi-Fi or graphics driver)".to_string()
            }
            MiracastReceiverSessionStartStatus::AccessDenied => {
                "Windows denied access to its Miracast receiver".to_string()
            }
            other => format!("Windows' Miracast receiver didn't start ({other:?})"),
        };
        bail!(why);
    }
    let listening = receiver.GetStatus()?.ListeningStatus()?;
    info!(name = %cfg.receiver.name, ?listening, "waiting for Miracast sources (phones, Win + K)");
    if listening == MiracastReceiverListeningStatus::Listening {
        report_p2p(P2pState::Advertising);
    } else if listening == MiracastReceiverListeningStatus::DisabledByPolicy {
        report_p2p(P2pState::Failed("Miracast receiving is turned off by a Windows policy".into()));
    }
    shared.ready(None);

    for command in rx {
        match command {
            Command::Disconnect => {
                if let Some(c) = shared.connection.lock().unwrap().take() {
                    let _ = c.Disconnect(MiracastReceiverDisconnectReason::Finished);
                }
                stop_playback(&shared);
                shared.ready(None);
            }
            Command::Stop => break,
        }
    }
    stop_playback(&shared);
    let _ = session.Close();
    report_p2p(P2pState::Off);
    Ok(())
}

fn stop_playback(s: &Shared) {
    if let Some(player) = s.player.lock().unwrap().take() {
        let _ = player.Close();
    }
    s.connection.lock().unwrap().take();
}

/// Plays the stream without a window and forwards every frame as RGBA.
fn play(s: &Arc<Shared>, source: windows::Media::Core::MediaSource) -> Result<()> {
    let player = MediaPlayer::new()?;
    player.SetRealTimePlayback(true)?;
    player.SetIsVideoFrameServerEnabled(true)?;

    let copier = Mutex::new(FrameCopier::new().context("Direct3D 11 for the video frames")?);
    let sh = s.clone();
    player.VideoFrameAvailable(&TypedEventHandler::new(move |p: Ref<'_, MediaPlayer>, _: Ref<'_, IInspectable>| {
        let Some(p) = p.as_ref() else { return Ok(()) };
        let session = p.PlaybackSession()?;
        let (w, h) = (session.NaturalVideoWidth()?, session.NaturalVideoHeight()?);
        if w == 0 || h == 0 {
            return Ok(());
        }
        if !sh.casting.swap(true, Ordering::Relaxed) {
            let source = sh.source.lock().unwrap().clone();
            info!(%source, width = w, height = h, "first picture decoded");
            (sh.status)(Status::Casting(CastInfo { source, video: None, audio: None, uibc: false }));
        }
        if let Some(frames) = &sh.frames {
            match copier.lock().unwrap().copy(p, w, h) {
                Ok(rgba) => frames(w, h, rgba),
                Err(e) => warn!(%e, "copying a video frame"),
            }
        }
        Ok(())
    }))?;

    let sh = s.clone();
    player.MediaFailed(&TypedEventHandler::new(move |_, args: Ref<'_, MediaPlayerFailedEventArgs>| {
        let why = args
            .as_ref()
            .map(|a| format!("{:?} {}", a.Error().ok(), a.ErrorMessage().map(|m| m.to_string()).unwrap_or_default()))
            .unwrap_or_default();
        warn!(%why, "Windows couldn't play the stream");
        sh.ready(Some(format!("Windows couldn't play the stream: {why}")));
        Ok(())
    }))?;

    player.SetSource(&source.cast::<IMediaPlaybackSource>()?)?;
    player.Play()?;
    if let Some(old) = s.player.lock().unwrap().replace(player) {
        let _ = old.Close();
    }
    Ok(())
}

/// Copies MediaPlayer frames into a CPU-readable texture.
struct FrameCopier {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    size: (u32, u32),
    target: Option<(ID3D11Texture2D, IDirect3DSurface, ID3D11Texture2D)>,
}

// SAFETY: the D3D11 device is created with multithread protection, and the copier is
// only used behind a Mutex.
unsafe impl Send for FrameCopier {}

impl FrameCopier {
    fn new() -> Result<Self> {
        let mut device = None;
        let mut context = None;
        // SAFETY: plain device creation with out-pointers.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device: ID3D11Device = device.context("no Direct3D 11 device")?;
        let context = context.context("no Direct3D 11 context")?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: MediaPlayer renders into our texture from its own thread.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok(Self { device, context, size: (0, 0), target: None })
    }

    fn textures(&mut self, w: u32, h: u32) -> Result<()> {
        if self.size == (w, h) && self.target.is_some() {
            return Ok(());
        }
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut render = None;
        // SAFETY: valid descriptor, out-pointer.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut render))? };
        let render: ID3D11Texture2D = render.context("render texture")?;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        // SAFETY: as above.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        let staging: ID3D11Texture2D = staging.context("staging texture")?;
        let dxgi: IDXGISurface = render.cast()?;
        // SAFETY: wraps our own DXGI surface for WinRT.
        let surface: IDirect3DSurface = unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi)? }.cast()?;
        self.target = Some((render, surface, staging));
        self.size = (w, h);
        Ok(())
    }

    fn copy(&mut self, player: &MediaPlayer, w: u32, h: u32) -> Result<Vec<u8>> {
        self.textures(w, h)?;
        let (render, surface, staging) = self.target.as_ref().unwrap();
        player.CopyFrameToVideoSurface(surface)?;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // SAFETY: both textures belong to this device and have the same size; the mapped
        // rows are read within RowPitch and unmapped before returning.
        unsafe {
            self.context.CopyResource(staging, render);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
            let row = w as usize * 4;
            for y in 0..h as usize {
                let s = &src[y * pitch..y * pitch + row];
                let d = &mut rgba[y * row..(y + 1) * row];
                for (dp, sp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                    dp[0] = sp[2];
                    dp[1] = sp[1];
                    dp[2] = sp[0];
                    dp[3] = 255;
                }
            }
            self.context.Unmap(staging, 0);
        }
        Ok(rgba)
    }
}
