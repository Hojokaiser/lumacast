//! Windows: LumaCast receives phones itself. It doesn't need Windows' Miracast receiver, which
//! comes only with the optional Wireless Display app.
//!
//! A phone only lists a receiver whose Wi-Fi Direct frames carry the Wi-Fi Display IE.
//! Windows' public `WiFiDirectAdvertisement` refuses that IE (it rejects the Wi-Fi Alliance
//! and Microsoft OUIs for app-supplied IEs). But Windows' own Miracast IE provider in
//! `WiFiDisplay.dll` writes the IE itself when asked, and `wlanapi.dll` lets an ordinary
//! process ask it. This was found and measured by the castaway project (MIT licensed):
//! <https://github.com/schlarpc/castaway/issues/410>, `examples/wfd-sink-provider.rs`.
//! These calls are undocumented, so any Windows update may change them; every step logs
//! its result to `%LOCALAPPDATA%\Lumacast\lumacast.log`.
//!
//! Then:
//! 1. `WiFiDirectAdvertisementPublisher` keeps the PC discoverable over Wi-Fi Direct.
//! 2. The Miracast provider is told: enable, control port 7236, device type Primary Sink.
//! 3. `WiFiDirectConnectionListener` accepts the phone's connection request.
//! 4. The phone's address goes to the engine, which runs LumaCast's own RTSP session and
//!    playback (Cisco's OpenH264, LPCM and AAC-LC), as on Linux.

use std::ffi::c_void;
use std::net::{IpAddr, SocketAddr};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};
use windows::core::{s, HSTRING};
use windows::Devices::WiFiDirect::{
    WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher, WiFiDirectAdvertisementPublisherStatus,
    WiFiDirectConnectionListener, WiFiDirectConnectionParameters, WiFiDirectConnectionRequestedEventArgs,
    WiFiDirectConnectionStatus, WiFiDirectDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::engine::DirectSource;

/// `{B7D94B4D-5DB1-4E70-B5C3-DD003EEEBE66}`: Windows' Miracast IE provider (WiFiDisplay.dll).
#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}
const MIRACAST_IE_PROVIDER: Guid =
    Guid { data1: 0xB7D9_4B4D, data2: 0x5DB1, data3: 0x4E70, data4: [0xB5, 0xC3, 0xDD, 0x00, 0x3E, 0xEE, 0xBE, 0x66] };

const CMD_ENABLE: u32 = 0;
const CMD_DISABLE: u32 = 1;
const CMD_SET_SINK_MODE: u32 = 3;
const PRIMARY_SINK: u32 = 1;
/// The source's RTSP port (Wi-Fi Display default), and ours in the IE.
const RTSP_PORT: u16 = 7236;

type OpenHandle = unsafe extern "system" fn(u32, *mut u32, *mut *mut c_void) -> u32;
type CloseHandle = unsafe extern "system" fn(*mut c_void) -> u32;
type NotifyEx = unsafe extern "system" fn(*mut c_void, *const Guid, u32, *const u8) -> u32;

/// The provider's 20-byte command message.
fn message(command: u32, word1: u32, port: u16) -> [u8; 20] {
    let mut m = [0u8; 20];
    m[0..4].copy_from_slice(&command.to_ne_bytes());
    m[4..8].copy_from_slice(&word1.to_ne_bytes());
    m[16..18].copy_from_slice(&port.to_ne_bytes());
    m
}

struct Provider {
    notify: NotifyEx,
    close: Option<CloseHandle>,
    handle: *mut c_void,
}

impl Provider {
    fn open() -> Result<Self> {
        // SAFETY: loading a system DLL and resolving exports whose signatures were taken
        // from their disassembly (see the module comment); each is checked for presence.
        unsafe {
            let dll: HMODULE = LoadLibraryW(&HSTRING::from("wlanapi.dll")).context("loading wlanapi.dll")?;
            let notify = GetProcAddress(dll, s!("WlanNotifyVsIeProviderExInt"))
                .ok_or_else(|| anyhow!("this Windows has no WlanNotifyVsIeProviderExInt"))?;
            let open = GetProcAddress(dll, s!("WFDOpenHandleInt"))
                .or_else(|| GetProcAddress(dll, s!("WFDOpenHandle")))
                .ok_or_else(|| anyhow!("this Windows has no WFDOpenHandle"))?;
            let close = GetProcAddress(dll, s!("WFDCloseHandle"));
            let notify: NotifyEx = std::mem::transmute(notify);
            let open: OpenHandle = std::mem::transmute(open);
            let close: Option<CloseHandle> = close.map(|f| std::mem::transmute(f));
            let mut version = 0u32;
            let mut handle: *mut c_void = std::ptr::null_mut();
            let rc = open(1, &mut version, &mut handle);
            info!(rc, version, "own receiver: WFDOpenHandle");
            if rc == 5 {
                bail!("Windows refused Wi-Fi Direct (access denied, error 5). Start LumaCast as administrator");
            }
            if rc != 0 {
                bail!("Windows refused the Wi-Fi Direct handle (error {rc})");
            }
            Ok(Self { notify, close, handle })
        }
    }

    fn call(&self, what: &str, msg: [u8; 20]) -> u32 {
        // SAFETY: the export takes (handle, provider GUID, length, message); both buffers
        // outlive this synchronous call.
        let rc = unsafe { (self.notify)(self.handle, &MIRACAST_IE_PROVIDER, msg.len() as u32, msg.as_ptr()) };
        if rc == 0 {
            info!(what, "own receiver: Miracast provider accepted");
        } else {
            warn!(what, rc, "own receiver: Miracast provider refused (13 = content, 87 = shape, 1168 = no provider)");
        }
        rc
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.call("set_sink_mode(0)", message(CMD_SET_SINK_MODE, 0, 0));
        self.call("disable", message(CMD_DISABLE, 0, 0));
        if let Some(close) = self.close {
            // SAFETY: the handle WFDOpenHandle returned, closed once.
            unsafe { close(self.handle) };
        }
    }
}

pub struct OwnSink {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for OwnSink {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl OwnSink {
    /// Starts advertising and accepting phones; each phone that connects is sent to `direct`.
    pub fn start(direct: UnboundedSender<DirectSource>) -> Result<Self> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let thread = std::thread::Builder::new().name("own-receiver".into()).spawn(move || {
            // SAFETY: COM for this thread, balanced below.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            match setup(direct) {
                Ok(running) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = stop_rx.recv();
                    drop(running);
                    info!("own receiver stopped");
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            if com.is_ok() {
                // SAFETY: balanced with the call above.
                unsafe { CoUninitialize() };
            }
        })?;
        ready_rx.recv_timeout(Duration::from_secs(15)).map_err(|_| anyhow!("own receiver didn't start in time"))??;
        Ok(Self { stop: Some(stop_tx), thread: Some(thread) })
    }
}

struct Running {
    publisher: WiFiDirectAdvertisementPublisher,
    _listener: WiFiDirectConnectionListener,
    _provider: Provider,
    _device: Arc<Mutex<Option<WiFiDirectDevice>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.publisher.Stop();
    }
}

fn setup(direct: UnboundedSender<DirectSource>) -> Result<Running> {
    info!(windows = %windows_version(), "starting LumaCast's own Windows receiver (experimental)");
    let publisher = WiFiDirectAdvertisementPublisher::new().context("this PC has no Wi-Fi Direct")?;
    let ad = publisher.Advertisement()?;
    ad.SetListenStateDiscoverability(WiFiDirectAdvertisementListenStateDiscoverability::Normal)?;
    // Phones negotiate who owns the group; Windows answers for us (see the listener).
    ad.SetIsAutonomousGroupOwnerEnabled(false)?;
    publisher.StatusChanged(&TypedEventHandler::new(|_, args: windows::core::Ref<'_, _>| {
        let args: &Option<windows::Devices::WiFiDirect::WiFiDirectAdvertisementPublisherStatusChangedEventArgs> = &args;
        if let Some(a) = args.as_ref() {
            info!(status = ?a.Status().ok(), error = ?a.Error().ok(), "own receiver: Wi-Fi Direct advertisement");
            if a.Status().ok() == Some(WiFiDirectAdvertisementPublisherStatus::Aborted) {
                let why = a.Error().map_or_else(|_| "Windows stopped advertising".into(), crate::p2p_windows::explain);
                crate::discovery::report_p2p(crate::discovery::P2pState::Failed(why));
            }
        }
        Ok(())
    }))?;
    publisher.Start().context("starting Wi-Fi Direct advertising")?;

    let provider = Provider::open()?;
    if provider.call("enable", message(CMD_ENABLE, 0, RTSP_PORT)) != 0 {
        bail!("Windows' Miracast provider refused to enable");
    }
    if provider.call("set_sink_mode(1)", message(CMD_SET_SINK_MODE, PRIMARY_SINK, 0)) != 0 {
        bail!("Windows' Miracast provider refused sink mode");
    }

    // The phone connected now; letting go of it closes its connection.
    let device: Arc<Mutex<Option<WiFiDirectDevice>>> = Arc::default();
    let listener = WiFiDirectConnectionListener::new()?;
    let kept = device.clone();
    listener.ConnectionRequested(&TypedEventHandler::new(
        move |_, args: windows::core::Ref<'_, WiFiDirectConnectionRequestedEventArgs>| {
            let Some(args) = args.as_ref() else { return Ok(()) };
            let request = args.GetConnectionRequest()?;
            let info = request.DeviceInformation()?;
            let (id, name) = (info.Id()?, info.Name().map(|n| n.to_string()).unwrap_or_default());
            info!(source = %name, "own receiver: connection request");
            let (direct, kept) = (direct.clone(), kept.clone());
            std::thread::spawn(move || match accept(&id, &name) {
                Ok((device, ip)) => {
                    info!(source = %name, %ip, "own receiver: Wi-Fi Direct connected");
                    *kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(device);
                    let _ = direct.send(DirectSource { name, rtsp: SocketAddr::new(ip, RTSP_PORT) });
                }
                Err(e) => warn!(source = %name, error = format!("{e:#}"), "own receiver: connection failed"),
            });
            Ok(())
        },
    ))?;
    info!("own receiver: ready, phones should list this PC now");
    Ok(Running { publisher, _listener: listener, _provider: provider, _device: device })
}

fn accept(id: &HSTRING, name: &str) -> Result<(WiFiDirectDevice, IpAddr)> {
    let params = WiFiDirectConnectionParameters::new()?;
    // The phone usually asks to be the client: we own the group.
    params.SetGroupOwnerIntent(15)?;
    let device = WiFiDirectDevice::FromIdAsync2(id, &params)?.get().context("Wi-Fi Direct connection")?;
    let source = name.to_string();
    device.ConnectionStatusChanged(&TypedEventHandler::new(move |d: windows::core::Ref<'_, WiFiDirectDevice>, _| {
        if let Some(d) = d.as_ref() {
            if d.ConnectionStatus().ok() == Some(WiFiDirectConnectionStatus::Disconnected) {
                info!(source = %source, "own receiver: Wi-Fi Direct disconnected");
            }
        }
        Ok(())
    }))?;
    // Windows runs DHCP on the group; wait for the phone's address.
    for _ in 0..40 {
        if let Ok(pairs) = device.GetConnectionEndpointPairs() {
            if pairs.Size()? > 0 {
                let remote = pairs.GetAt(0)?.RemoteHostName()?.CanonicalName()?.to_string();
                if let Ok(ip) = remote.parse::<IpAddr>() {
                    return Ok((device, ip));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("the phone got no network address on the Wi-Fi Direct link")
}

fn windows_version() -> String {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let get = |name: &str| -> Option<String> {
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: reading a string value into a buffer of the given size.
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(key),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        rc.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
    };
    format!("{} build {}", get("DisplayVersion").unwrap_or_default(), get("CurrentBuildNumber").unwrap_or_default())
}
