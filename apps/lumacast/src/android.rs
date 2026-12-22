//! Android TV: entry point and playback with the platform's hardware decoders.
//!
//! RTP/MPEG-TS arrives on UDP, `lumacast_receiver::ts` splits it into H.264 and AAC,
//! MediaCodec decodes. Video is drawn straight into `VideoWindow.java`; only if that window
//! can't be shown does it go through an ImageReader as RGBA for the shared Slint UI. Audio
//! plays through AAudio.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use lumacast_receiver::ts::{lpcm_samples, Demuxer, StreamKind};
use lumacast_receiver::adapters::{Adapter, AdapterKind};
use lumacast_receiver::wifi_hardware::WifiHardware;
use lumacast_receiver::{config, discovery, Config, MediaBackend, MediaSession};
use mice::discovery::hex;
use ndk::audio::{AudioDirection, AudioFormat, AudioStream, AudioStreamBuilder};
use ndk::hardware_buffer::HardwareBufferUsage;
use ndk::media::image_reader::{AcquireResult, ImageFormat, ImageReader};
use ndk::media::media_codec::{
    DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection,
};
use ndk::media::media_format::MediaFormat;
use ndk::native_window::NativeWindow;
use slint::android::AndroidApp;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{error, info, warn};
use wfd_core::{AudioCodec, MediaParams};

use crate::self_adb::{self, Paired, SelfAdb, Server};
use crate::app::{frame_sink, report_win_k, FrameSink};
use crate::state::{Platform, WinK};

pub fn main(app: AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("Lumacast"));
    let data_dir = app.internal_data_path().unwrap_or_else(|| "/data/local/tmp".into());

    // mDNS needs the multicast lock on Android, or multicast packets are filtered out.
    let _multicast = match acquire_multicast_lock(&app) {
        Ok(lock) => Some(lock),
        Err(e) => {
            warn!(error = format!("{e:#}"), "no multicast lock; Windows may not find this TV over mDNS");
            None
        }
    };

    let win_k = match vendor_elements_support(&app) {
        Ok(state) => state,
        Err(e) => {
            warn!(error = format!("{e:#}"), "can't tell whether the Wi-Fi driver allows Wi-Fi Direct data");
            WinK::HelperNotRunning
        }
    };
    info!(?win_k, "Wi-Fi Direct announcing without the helper");
    let _ = WITHOUT_HELPER.set(win_k.clone());
    match Java::new(&app, data_dir.clone()) {
        Ok(java) => drop(JAVA.set(java)),
        Err(e) => warn!(error = format!("{e:#}"), "the helper can't be started from the app"),
    }

    if let Err(e) = slint::android::init(app) {
        error!(%e, "Slint Android backend failed");
        return;
    }
    report_win_k(win_k);
    let config_path = data_dir.join("lumacast.toml");
    serve_helper(config_path.clone());
    start_helper(false);
    let media: Arc<dyn MediaBackend> = Arc::new(AndroidMedia { on_frame: frame_sink() });
    if let Err(e) = crate::run(Platform::AndroidTv, config_path, media) {
        error!(error = format!("{e:#}"), "LumaCast stopped");
    }
}

fn acquire_multicast_lock(app: &AndroidApp) -> Result<jni::objects::GlobalRef> {
    // SAFETY: android-activity hands out valid JavaVM and Activity pointers for the app's lifetime.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }?;
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr().cast()) };
    let service = env.new_string("wifi")?;
    let wifi = env
        .call_method(&activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[(&service).into()])?
        .l()?;
    let tag = env.new_string("lumacast-mdns")?;
    let lock = env
        .call_method(
            &wifi,
            "createMulticastLock",
            "(Ljava/lang/String;)Landroid/net/wifi/WifiManager$MulticastLock;",
            &[(&tag).into()],
        )?
        .l()?;
    env.call_method(&lock, "setReferenceCounted", "(Z)V", &[false.into()])?;
    env.call_method(&lock, "acquire", "()V", &[])?;
    info!("multicast lock acquired");
    Ok(env.new_global_ref(lock)?)
}

/// Shows the Wi-Fi and LAN hardware (called on a thread of its own).
pub fn detect_hardware() {
    let Some(java) = JAVA.get() else { return };
    match adapters(java) {
        Ok(adapters) => crate::app::report_adapters(adapters),
        Err(e) => warn!(error = format!("{e:#}"), "can't read the network adapters"),
    }
    match wifi_hardware(java) {
        Ok(hardware) => crate::app::report_wifi_hardware(hardware),
        Err(e) => warn!(error = format!("{e:#}"), "can't read the Wi-Fi hardware"),
    }
}

/// Android keeps the Wi-Fi chip's name from apps, so this names the processor, which it is
/// usually part of. The helper adds the Wi-Fi driver (`WIFI` line).
fn adapters(java: &Java) -> Result<Vec<Adapter>> {
    let addresses = if_addrs::get_if_addrs().unwrap_or_default();
    // (interface, address) of every interface of a kind; there may be several LAN adapters.
    let on = |prefix: &str| {
        let mut found: Vec<(String, std::net::Ipv4Addr)> = Vec::new();
        for a in &addresses {
            if let (true, std::net::IpAddr::V4(ip)) = (a.name.starts_with(prefix), a.ip()) {
                if found.iter().all(|(name, _)| *name != a.name) {
                    found.push((a.name.clone(), ip));
                }
            }
        }
        found.sort();
        found
    };
    let (chip, wifi, ethernet) = java.call(|env, _, activity| {
        let mut build = |field: &str| -> jni::errors::Result<String> {
            let value = env.get_static_field("android/os/Build", field, "Ljava/lang/String;")?.l()?;
            Ok(if value.is_null() { String::new() } else { env.get_string(&value.into())?.into() })
        };
        // Build.SOC_* are new in Android 12.
        let chip = if java.sdk >= 31 {
            format!("{} {}", build("SOC_MANUFACTURER")?, build("SOC_MODEL")?)
        } else {
            build("HARDWARE")?
        };
        let manager = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
        let mut has = |feature: &str| -> jni::errors::Result<bool> {
            let feature = env.new_string(feature)?;
            env.call_method(&manager, "hasSystemFeature", "(Ljava/lang/String;)Z", &[(&feature).into()])?.z()
        };
        Ok((chip, has("android.hardware.wifi")?, has("android.hardware.ethernet")?))
    })?;
    let mut found = Vec::new();
    let adapter = |kind, name: &str, interface: &str, address: Option<std::net::Ipv4Addr>| Adapter {
        kind,
        name: name.into(),
        interface: interface.into(),
        driver: None,
        connected: address.is_some(),
        mbps: None,
        max_mbps: None,
        address,
    };
    if wifi {
        let (interface, address) = on("wlan").into_iter().next().unzip();
        let name = format!("Processor {chip} (Android hides the Wi-Fi chip's name)");
        found.push(adapter(AdapterKind::WiFi, &name, interface.as_deref().unwrap_or_default(), address));
    }
    let lan = on("eth");
    if lan.is_empty() && ethernet {
        found.push(adapter(AdapterKind::Lan, "Ethernet", "eth0", None));
    }
    found.extend(lan.iter().map(|(interface, ip)| adapter(AdapterKind::Lan, "Ethernet", interface, Some(*ip))));
    Ok(found)
}

/// `WifiManager`'s band and Wi-Fi Direct support (no permission dialog).
fn wifi_hardware(java: &Java) -> Result<WifiHardware> {
    let mut env = java.vm.attach_current_thread()?;
    let activity = java.activity.as_obj();
    let service = env.new_string("wifi")?;
    let wifi = env
        .call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[(&service).into()])?
        .l()?;
    if wifi.is_null() {
        return Err(anyhow!("no Wi-Fi"));
    }
    let mut ask = |method: &str| {
        let answer = env.call_method(&wifi, method, "()Z", &[]).and_then(|v| v.z());
        if answer.is_err() {
            // is6GHzBandSupported is new in Android 11.
            let _ = env.exception_clear();
        }
        answer.ok()
    };
    let wifi_on = ask("isWifiEnabled") == Some(true);
    let (ghz5, ghz6, wifi_direct) = (ask("is5GHzBandSupported"), ask("is6GHzBandSupported"), ask("isP2pSupported"));
    // ScanResult.WIFI_STANDARD_*: 4 = n, 5 = ac, 6 = ax, 8 = be. Android 11 and newer.
    let mut generation = None;
    for (standard, number) in [(8, 7), (6, 6), (5, 5), (4, 4)] {
        match env.call_method(&wifi, "isWifiStandardSupported", "(I)Z", &[jni::objects::JValue::Int(standard)]).and_then(|v| v.z()) {
            Ok(true) => {
                generation = Some(number);
                break;
            }
            Ok(false) => {}
            Err(_) => {
                let _ = env.exception_clear();
            }
        }
    }
    // With Wi-Fi off, some devices answer "no" for bands they do have.
    if !wifi_on {
        return Ok(WifiHardware { ghz5: ghz5.filter(|yes| *yes), ghz6: ghz6.filter(|yes| *yes), wifi_direct, generation: None });
    }
    Ok(WifiHardware { ghz5, ghz6, wifi_direct, generation })
}

/// What to show while the helper isn't running. Found once at the start.
static WITHOUT_HELPER: std::sync::OnceLock<WinK> = std::sync::OnceLock::new();

/// Asks Android whether this device could announce a receiver once the helper runs:
/// `WifiP2pManager#isSetVendorElementsSupported` (Android 13+, public, no permission dialog).
fn vendor_elements_support(app: &AndroidApp) -> Result<WinK> {
    // SAFETY: android-activity hands out valid JavaVM and Activity pointers for the app's lifetime.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }?;
    let mut env = vm.attach_current_thread()?;
    let sdk = env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()?;
    if sdk < 30 {
        return Ok(WinK::Unsupported("it runs Android 10 or older, which has no way to announce a receiver".into()));
    }
    let activity = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr().cast()) };
    if sdk < 33 {
        // Android 11 and 12: whether the helper may announce a receiver depends on the device, so
        // let the person try. The helper reports "unsupported" with the reason if Android refuses.
        return Ok(WinK::HelperNotRunning);
    }
    let service = env.new_string("wifip2p")?;
    let p2p = env
        .call_method(&activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[(&service).into()])?
        .l()?;
    if p2p.is_null() {
        return Ok(WinK::Unsupported("it has no Wi-Fi Direct".into()));
    }
    let supported = env.call_method(&p2p, "isSetVendorElementsSupported", "()Z", &[]).and_then(|v| v.z());
    if supported.is_err() {
        // A pending Java exception would crash the next call.
        let _ = env.exception_clear();
    }
    Ok(if supported? { WinK::DriverReady } else { WinK::Unsupported(explain("wifi-driver")) })
}

// ---------------------------------------------------------------- Win+K helper link

/// Local port the discovery helper (android/helper/Helper.java, running with adb-shell
/// rights) connects to. Bound to 127.0.0.1 only.
const HELPER_PORT: u16 = 7251;

/// Feeds the helper the receiver name and discovery data, and reports Win+K visibility.
fn serve_helper(config_path: PathBuf) {
    let spawned = std::thread::Builder::new().name("helper-link".into()).spawn(move || {
        let listener = match TcpListener::bind(("127.0.0.1", HELPER_PORT)) {
            Ok(l) => l,
            Err(e) => return warn!(%e, "can't open the helper port; Win+K discovery unavailable"),
        };
        for conn in listener.incoming() {
            let Ok(stream) = conn else { continue };
            info!("discovery helper connected");
            HELPER_CONNECTED.store(true, Ordering::Relaxed);
            if let Err(e) = talk_to_helper(stream, &config_path) {
                info!(error = format!("{e:#}"), "discovery helper disconnected");
            }
            HELPER_CONNECTED.store(false, Ordering::Relaxed);
            report_win_k(WITHOUT_HELPER.get().cloned().unwrap_or(WinK::HelperNotRunning));
        }
    });
    if let Err(e) = spawned {
        warn!(%e, "helper link thread");
    }
}

fn explain(reason: &str) -> String {
    match reason {
        "needs-android-11" => "it runs Android 10 or older, and Android 11 is needed".into(),
        "wifi-driver" => "its Wi-Fi driver doesn't allow extra Wi-Fi Direct data".into(),
        other => other.to_owned(),
    }
}

fn talk_to_helper(stream: TcpStream, config_path: &Path) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let mut hello = String::new();
    reader.read_line(&mut hello).context("waiting for the helper's HELLO")?;
    let supported = hello
        .split_whitespace()
        .find_map(|w| w.strip_prefix("supported="))
        .unwrap_or("no:unknown")
        .to_owned();
    if let Some(reason) = supported.strip_prefix("no:") {
        report_win_k(WinK::Unsupported(explain(reason)));
    }

    let mut last_sent = String::new();
    let mut line = String::new();
    loop {
        if supported == "yes" {
            // Re-read each round so name changes and Wi-Fi <-> Ethernet moves (new IP) reach Windows.
            let cfg = config::load(config_path).unwrap_or_default();
            let plan = discovery::advertise_plan(&cfg, &discovery::advertised_host(&cfg))?;
            let msg = format!(
                "CONFIG\t{}\t{}\t{}\n",
                plan.device_name.replace(['\t', '\n'], " "),
                hex(&plan.wfd_ies),
                hex(&plan.vendor_extension)
            );
            if msg != last_sent {
                writer.write_all(msg.as_bytes())?;
                last_sent = msg;
            }
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                let reply = line.trim_end_matches(['\r', '\n']);
                // Not trimmed at the front of a field: the chip may be empty ("LAN\teth0\t\tdriver").
                if let Some(rest) = reply.strip_prefix("LAN\t") {
                    let mut f = rest.split('\t');
                    let short = |s: &str| s.chars().take(80).collect::<String>();
                    if let (Some(interface), Some(chip), Some(driver)) = (f.next(), f.next(), f.next()) {
                        crate::app::report_lan_chip(short(interface), short(chip), short(driver));
                    }
                    continue;
                }
                if let Some(driver) = reply.strip_prefix("WIFI\t") {
                    crate::app::report_wifi_driver(driver.chars().take(120).collect());
                    continue;
                }
                if let Some(rest) = reply.strip_prefix("PEER\t") {
                    // A phone set up a Wi-Fi Direct group with the TV: "<name>\t<ip>\t<rtsp port>".
                    let mut f = rest.split('\t');
                    let (name, ip, port) = (f.next(), f.next(), f.next());
                    match (name, ip.and_then(|s| s.parse().ok()), port.and_then(|s| s.parse().ok())) {
                        (Some(name), Some(ip), Some(port)) => {
                            info!(%name, %ip, port, "phone connected over Wi-Fi Direct");
                            crate::app::cast_from(lumacast_receiver::DirectSource {
                                name: name.to_owned(),
                                rtsp: std::net::SocketAddr::new(ip, port),
                            });
                        }
                        _ => warn!(%reply, "bad PEER line from the helper"),
                    }
                } else if let Some(rest) = reply.strip_prefix("STATE ") {
                    if rest.starts_with("ok") {
                        info!("visible in Win+K");
                        report_win_k(WinK::Visible);
                    } else if let Some(why) = rest.strip_prefix("unsupported ") {
                        warn!(%why, "helper can't advertise on this Android version");
                        report_win_k(WinK::Unsupported(why.to_owned()));
                    } else if let Some(err) = rest.strip_prefix("error ") {
                        warn!(%err, "helper couldn't advertise");
                        report_win_k(WinK::Failed(err.to_owned()));
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

// ---------------------------------------------------------------- starting the helper

static HELPER_CONNECTED: AtomicBool = AtomicBool::new(false);
static STARTING: AtomicBool = AtomicBool::new(false);
/// The switch was turned on: the next try may show setup steps.
static ASKED: AtomicBool = AtomicBool::new(false);
static JAVA: OnceLock<Java> = OnceLock::new();

/// Calls into `PairPrompt.java` from any thread.
struct Java {
    vm: jni::JavaVM,
    activity: jni::objects::GlobalRef,
    prompt: jni::objects::GlobalRef,
    video: jni::objects::GlobalRef,
    sdk: i32,
    data_dir: PathBuf,
}

impl Java {
    fn new(app: &AndroidApp, data_dir: PathBuf) -> Result<Self> {
        // SAFETY: android-activity hands out valid JavaVM and Activity pointers for the app's lifetime.
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }?;
        let (activity, prompt, video, sdk) = {
            let mut env = vm.attach_current_thread()?;
            let activity = env.new_global_ref(unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr().cast()) })?;
            let sdk = env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()?;
            // Native threads only see system classes, so ask the app's own class loader.
            let loader = env.call_method(&activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let mut load = |name: &str| -> Result<jni::objects::GlobalRef> {
                let name = env.new_string(name)?;
                let class = env
                    .call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[(&name).into()])
                    .and_then(|c| c.l());
                if class.is_err() {
                    let _ = env.exception_clear();
                }
                Ok(env.new_global_ref(class?)?)
            };
            let prompt = load("io.github.lumacast.PairPrompt")?;
            let video = load("io.github.lumacast.VideoWindow")?;
            (activity, prompt, video, sdk)
        };
        Ok(Self { vm, activity, prompt, video, sdk, data_dir })
    }

    fn call<T>(
        &self,
        f: impl FnOnce(&mut jni::JNIEnv, &jni::objects::JClass, &jni::objects::JObject) -> jni::errors::Result<T>,
    ) -> Result<T> {
        self.call_on(&self.prompt, f)
    }

    fn call_on<T>(
        &self,
        class: &jni::objects::GlobalRef,
        f: impl FnOnce(&mut jni::JNIEnv, &jni::objects::JClass, &jni::objects::JObject) -> jni::errors::Result<T>,
    ) -> Result<T> {
        let mut env = self.vm.attach_current_thread()?;
        let class = jni::objects::JClass::from(env.new_local_ref(class)?);
        let result = f(&mut env, &class, self.activity.as_obj());
        if result.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        Ok(result?)
    }

    /// Shows the window the picture is drawn into.
    fn open_video(&self, width: i32, height: i32) -> Result<bool> {
        self.call_on(&self.video, |env, class, activity| {
            env.call_static_method(class, "open", "(Landroid/app/Activity;II)Z", &[activity.into(), width.into(), height.into()])?.z()
        })
    }

    /// Where the picture goes, or `None` while the app is in the background.
    fn video_surface(&self) -> Result<Option<NativeWindow>> {
        self.call_on(&self.video, |env, class, _| {
            let surface = env.call_static_method(class, "surface", "()Landroid/view/Surface;", &[])?.l()?;
            if surface.is_null() {
                return Ok(None);
            }
            // SAFETY: a live JNIEnv and a Surface object.
            let window = unsafe { NativeWindow::from_surface(env.get_raw().cast(), surface.as_raw().cast()) };
            env.delete_local_ref(surface)?;
            Ok(window)
        })
    }

    fn close_video(&self) -> Result<()> {
        self.call_on(&self.video, |env, class, activity| {
            env.call_static_method(class, "close", "(Landroid/app/Activity;)V", &[activity.into()])?.v()
        })
    }

    fn ask(&self, method: &str) -> Result<bool> {
        self.call(|env, class, activity| {
            env.call_static_method(class, method, "(Landroid/app/Activity;)Z", &[activity.into()])?.z()
        })
    }

    fn tell(&self, method: &str) -> Result<()> {
        self.call(|env, class, activity| {
            env.call_static_method(class, method, "(Landroid/app/Activity;)V", &[activity.into()])?.v()
        })
    }

    fn toast(&self, text: &str) -> Result<()> {
        self.call(|env, class, activity| {
            let text = env.new_string(text)?;
            env.call_static_method(class, "toast", "(Landroid/app/Activity;Ljava/lang/String;)V", &[activity.into(), (&text).into()])?.v()
        })
    }

    fn plain(&self, method: &str) -> Result<()> {
        self.call(|env, class, _| env.call_static_method(class, method, "()V", &[])?.v())
    }

    fn notify(&self, title: &str, text: &str, input: bool) -> Result<()> {
        self.call(|env, class, activity| {
            let (title, text) = (env.new_string(title)?, env.new_string(text)?);
            env.call_static_method(
                class,
                "show",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Z)V",
                &[activity.into(), (&title).into(), (&text).into(), input.into()],
            )?
            .v()
        })
    }

    fn wait_for_code(&self, limit: Duration) -> Result<Option<String>> {
        self.call(|env, class, _| {
            let code = env
                .call_static_method(class, "waitForCode", "(J)Ljava/lang/String;", &[(limit.as_millis() as i64).into()])?
                .l()?;
            if code.is_null() {
                return Ok(None);
            }
            Ok(Some(env.get_string(&code.into())?.into()))
        })
    }
}

/// Starts the discovery helper through this device's own adb server. `asked` is false for the
/// quiet try at the app's start, which only uses a pairing made earlier.
pub fn start_helper(asked: bool) {
    let Some(java) = JAVA.get() else {
        if asked {
            report_win_k(WinK::NotStarted("LumaCast couldn't prepare the setup. Close and reopen it.".into()));
        }
        return;
    };
    if !asked && !self_adb::has_key(&java.data_dir) {
        return;
    }
    if asked {
        ASKED.store(true, Ordering::SeqCst);
    }
    // A quiet try may be running; it picks the request up when it ends.
    if STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("start-helper".into()).spawn(move || loop {
        let asked = ASKED.swap(false, Ordering::SeqCst);
        if !asked {
            // A helper from before may still be running; it reconnects within 3 seconds.
            std::thread::sleep(Duration::from_secs(5));
        }
        if !HELPER_CONNECTED.load(Ordering::Relaxed) {
            match run_start_helper(java, asked) {
                Ok(()) => info!("helper started from the app"),
                Err(e) if asked => {
                    warn!(error = format!("{e:#}"), "helper not started");
                    report_win_k(WinK::NotStarted(format!("{e:#}")));
                }
                Err(e) => info!(error = format!("{e:#}"), "helper not started on its own"),
            }
        }
        let _ = java.plain("codeDone");
        STARTING.store(false, Ordering::SeqCst);
        // Switched on while this try ran: try again, this time with the setup steps.
        if !ASKED.load(Ordering::SeqCst) || STARTING.swap(true, Ordering::SeqCst) {
            break;
        }
    });
    if let Err(e) = spawned {
        STARTING.store(false, Ordering::SeqCst);
        warn!(%e, "start-helper thread");
    }
}

/// Errors are shown to the person, so they say what to do.
fn run_start_helper(java: &Java, asked: bool) -> Result<()> {
    if java.sdk < 30 {
        return Err(anyhow!("This needs Android 11 or newer."));
    }
    if asked && !java.ask("developerOptionsOn")? {
        let how = if java.ask("isTv")? {
            "Developer mode is off, and LumaCast needs it. In Settings > System > About, press the Android TV OS build 7 times."
        } else {
            "Developer mode is off, and LumaCast needs it. In Settings > About phone, tap Build number 7 times (on Samsung it's under Software information)."
        };
        java.toast(how)?;
        java.tell("openSettings")?;
        return Err(anyhow!(how));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut adb = SelfAdb::open(&java.data_dir)?;

    // 1. A pairing from before.
    if let Some((port, Server::Wireless)) = rt.block_on(async { self_adb::find_server(&self_adb::dynamic_ports().await).await }) {
        match rt.block_on(launch(&mut adb, port, Duration::from_secs(15))) {
            Ok(()) => return Ok(()),
            Err(e) => info!(error = format!("{e:#}"), "not paired yet, or the helper didn't start"),
        }
    }
    if !asked {
        return Err(anyhow!("Wireless debugging is off or not paired"));
    }

    // 2. Plain network debugging: Android asks on screen, over this app.
    if rt.block_on(self_adb::find_server(&[self_adb::CLASSIC_PORT])).is_some() {
        return rt
            .block_on(launch(&mut adb, self_adb::CLASSIC_PORT, Duration::from_secs(60)))
            .context("Choose Allow when Android asks about debugging.");
    }

    // 3. Pair, with the code typed into a notification.
    if java.ask("isTv")? {
        return Err(anyhow!(
            "Turn on USB debugging or Network debugging in this TV's Developer options. If the TV only offers Wireless debugging, start the helper from a PC once with start-helper.cmd."
        ));
    }
    if !java.ask("canNotify")? {
        java.tell("askToNotify")?;
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(500));
            if java.ask("canNotify")? {
                break;
            }
        }
        if !java.ask("canNotify")? {
            return Err(anyhow!("Allow notifications for LumaCast: the pairing code is typed into one."));
        }
    }
    pair_with_code(java, &rt, &adb)?;

    let found = rt.block_on(async { self_adb::find_server(&self_adb::dynamic_ports().await).await });
    let Some((port, _)) = found else {
        java.notify("LumaCast is paired", "Keep Wireless debugging on and switch on Phones & Win + K in LumaCast again.", false)?;
        return Err(anyhow!("Paired, but Wireless debugging is off now. Turn it on."));
    };
    let result = rt.block_on(launch(&mut adb, port, Duration::from_secs(20)));
    match &result {
        Ok(()) => java.notify("LumaCast is set up", "Go back to LumaCast. It shows whether phones and PCs can find this device.", false)?,
        Err(_) => java.notify("LumaCast didn't start the helper", "Go back to LumaCast for the reason.", false)?,
    }
    result
}

fn pair_with_code(java: &Java, rt: &tokio::runtime::Runtime, adb: &SelfAdb) -> Result<()> {
    const STEPS: &str = "Open Wireless debugging, switch it on and choose Pair device with pairing code. Leave the code on screen, pull down this notification and enter it.";
    java.plain("forgetCodes")?;
    java.notify("Enter the pairing code", STEPS, true)?;
    java.toast(if java.ask("wirelessDebuggingOff")? {
        "Wireless debugging is off. Turn it on here, then choose Pair device with pairing code."
    } else {
        "Open Wireless debugging, then choose Pair device with pairing code."
    })?;
    java.tell("openSettings")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Some(typed) = java.wait_for_code(left)? else {
            java.notify("Setup stopped", "No pairing code was entered. Start again from LumaCast's settings.", false)?;
            return Err(anyhow!("No pairing code was entered within 5 minutes."));
        };
        let problem = match self_adb::clean_code(&typed) {
            None => "The code has 6 digits.",
            Some(code) => {
                let outcome = rt.block_on(async {
                    let mut ports = self_adb::dynamic_ports().await;
                    // The other Wireless debugging port isn't the pairing one.
                    if let Some((server, _)) = self_adb::find_server(&ports).await {
                        ports.retain(|p| *p != server);
                    }
                    adb.pair(&ports, &code).await
                })?;
                match outcome {
                    // The app stays awake until the helper runs (codeDone in start_helper).
                    Paired::Yes => return Ok(()),
                    Paired::WrongCode => "That code was wrong. Open Pair device with pairing code again for a new one.",
                    Paired::NoPairingScreen => "The pairing screen isn't open. Keep it open while you enter the code.",
                }
            }
        };
        java.notify(problem, STEPS, true)?;
        java.plain("codeDone")?;
    }
}

async fn launch(adb: &mut SelfAdb, port: u16, limit: Duration) -> Result<()> {
    let log = adb.shell(port, self_adb::START_HELPER, limit).await?;
    info!(%log, "helper log");
    if log.contains("lumacast-helper: starting") {
        Ok(())
    } else {
        Err(anyhow!("The helper didn't start: {}", log.trim().lines().last().unwrap_or("no reason given")))
    }
}

// ---------------------------------------------------------------- playback

/// Moves the picture aside for the app's bar at the top and its message at the bottom
/// (their sizes are in ui/screens.slint: 9.5rem, and 9.2rem from the bottom; 56.25rem high).
pub fn video_insets(top: bool, bottom: bool) {
    use std::sync::atomic::AtomicU8;
    static LAST: AtomicU8 = AtomicU8::new(0);
    let now = u8::from(top) | u8::from(bottom) << 1;
    if LAST.swap(now, Ordering::Relaxed) == now {
        return;
    }
    let Some(java) = JAVA.get() else { return };
    let (top, bottom) = (if top { 170 } else { 0 }, if bottom { 175 } else { 0 });
    let moved = java.call_on(&java.video, |env, class, activity| {
        env.call_static_method(class, "insets", "(Landroid/app/Activity;II)V", &[activity.into(), top.into(), bottom.into()])?.v()
    });
    if let Err(e) = moved {
        warn!(error = format!("{e:#}"), "can't move the picture");
    }
}

struct AndroidMedia {
    on_frame: FrameSink,
}

struct Playing {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    key_frame_needed: Arc<AtomicBool>,
}

impl MediaSession for Playing {
    fn needs_key_frame(&self) -> bool {
        self.key_frame_needed.load(Ordering::Relaxed)
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl MediaBackend for AndroidMedia {
    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        let socket = UdpSocket::bind(("0.0.0.0", params.rtp_port)).with_context(|| format!("UDP port {}", params.rtp_port))?;
        socket.set_read_timeout(Some(Duration::from_millis(10)))?;
        let _ = socket2_buffer(&socket);
        let (width, height) = params.video.map(|v| (v.width as i32, v.height as i32)).unwrap_or((1920, 1080));
        let audio = params.audio.filter(|_| cfg.audio.enabled);
        let stop = Arc::new(AtomicBool::new(false));
        let on_frame = self.on_frame.clone();
        let running = stop.clone();
        let key_frame_needed = Arc::new(AtomicBool::new(false));
        let needed = key_frame_needed.clone();
        let thread = std::thread::Builder::new().name("lumacast-media".into()).spawn(move || {
            let played = Video::new(width, height, on_frame, needed).and_then(|video| play(socket, video, audio, &running));
            if let Err(e) = played {
                error!(error = format!("{e:#}"), "playback stopped");
            }
        })?;
        info!(width, height, ?audio, "playback started");
        Ok(Box::new(Playing { stop, thread: Some(thread), key_frame_needed }))
    }
}

/// Larger receive buffer so bursts of 1080p packets aren't dropped.
fn socket2_buffer(socket: &UdpSocket) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let size: libc::c_int = 4 * 1024 * 1024;
    // SAFETY: valid socket fd and a correctly sized option value.
    let rc = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&size as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Decodes H.264 and puts it on the screen. The decoder is replaced when it fails, and when
/// the app comes back from the background with a new place to draw.
struct Video {
    to: Screen,
    size: (i32, i32),
    decoder: Option<MediaCodec>,
    retry_at: std::time::Instant,
    /// A new decoder can only start at a key frame.
    key_frame_needed: Arc<AtomicBool>,
}

enum Screen {
    Window(&'static Java),
    Images(ImageReader, FrameSink),
}

impl Video {
    fn new(width: i32, height: i32, on_frame: FrameSink, key_frame_needed: Arc<AtomicBool>) -> Result<Self> {
        let window = JAVA.get().filter(|java| {
            java.open_video(width, height).unwrap_or_else(|e| {
                warn!(error = format!("{e:#}"), "no video window");
                false
            })
        });
        let to = match window {
            Some(java) => Screen::Window(java),
            None => {
                warn!("drawing the picture through the app, which is slower");
                // Two images is the least acquire_latest_image works with. More would make the
                // decoder need more buffers than some have (the Mi Box S has fewer than 9).
                let (format, usage) = (ImageFormat::YUV_420_888, HardwareBufferUsage::CPU_READ_OFTEN);
                Screen::Images(ImageReader::new_with_usage(width, height, format, usage, 2).context("creating ImageReader")?, on_frame)
            }
        };
        Ok(Self { to, size: (width, height), decoder: None, retry_at: std::time::Instant::now(), key_frame_needed })
    }

    fn surface(&self) -> Result<Option<NativeWindow>> {
        match &self.to {
            Screen::Window(java) => java.video_surface(),
            Screen::Images(reader, _) => Ok(Some(reader.window().context("ImageReader surface")?)),
        }
    }

    fn start(&mut self) -> Result<()> {
        let Some(surface) = self.surface()? else { return Ok(()) };
        let own = MediaCodec::from_decoder_type("video/avc").ok_or_else(|| anyhow!("no H.264 decoder"))?;
        let decoder = start_video_decoder(own, &surface, self.size).or_else(|e| {
            warn!(error = format!("{e:#}"), "the device's H.264 decoder didn't start, using the software one");
            let software = ["c2.android.avc.decoder", "OMX.google.h264.decoder"].into_iter().find_map(MediaCodec::from_codec_name);
            start_video_decoder(software.ok_or(e)?, &surface, self.size)
        })?;
        self.decoder = Some(decoder);
        self.key_frame_needed.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn push(&mut self, data: &[u8], pts_us: i64) {
        if self.decoder.is_none() {
            if std::time::Instant::now() < self.retry_at {
                return;
            }
            self.retry_at = std::time::Instant::now() + Duration::from_millis(500);
            if let Err(e) = self.start() {
                warn!(error = format!("{e:#}"), "can't decode the picture");
            }
        }
        let Some(decoder) = &self.decoder else { return };
        if self.key_frame_needed.load(Ordering::Relaxed) {
            if !has_key_frame(data) {
                return;
            }
            self.key_frame_needed.store(false, Ordering::Relaxed);
        }
        if let Err(e) = queue(decoder, data, pts_us) {
            self.failed(e);
        }
    }

    /// Puts decoded frames on the screen.
    fn show(&mut self) {
        if let Err(e) = self.try_show() {
            self.failed(e);
        }
    }

    fn try_show(&self) -> Result<()> {
        let Some(decoder) = &self.decoder else { return Ok(()) };
        loop {
            match decoder.dequeue_output_buffer(Duration::ZERO)? {
                DequeuedOutputBufferInfoResult::Buffer(out) => decoder.release_output_buffer(out, true)?,
                DequeuedOutputBufferInfoResult::TryAgainLater => break,
                _ => {}
            }
        }
        if let Screen::Images(reader, on_frame) = &self.to {
            if let AcquireResult::Image(image) = reader.acquire_latest_image()? {
                if let Some(rgba) = yuv_to_rgba(&image) {
                    on_frame(rgba);
                }
            }
        }
        Ok(())
    }

    fn failed(&mut self, e: anyhow::Error) {
        warn!(error = format!("{e:#}"), "the picture stopped, starting it again");
        self.decoder = None;
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if let Some(decoder) = self.decoder.take() {
            let _ = decoder.stop();
        }
        if let Screen::Window(java) = self.to {
            let _ = java.close_video();
        }
    }
}

/// Whether an H.264 frame (Annex B) holds a picture that needs no earlier ones.
fn has_key_frame(data: &[u8]) -> bool {
    data.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5)
}

fn start_video_decoder(codec: MediaCodec, surface: &NativeWindow, (width, height): (i32, i32)) -> Result<MediaCodec> {
    let mut format = MediaFormat::new();
    format.set_str("mime", "video/avc");
    format.set_i32("width", width);
    format.set_i32("height", height);
    format.set_i32("low-latency", 1);
    codec.configure(&format, Some(surface), MediaCodecDirection::Decoder).context("configuring H.264 decoder")?;
    codec.start().context("starting H.264 decoder")?;
    Ok(codec)
}

/// Plays sound: a short queue evens out the network, because a stream that runs dry crackles.
struct Sound {
    /// `None` when the source sends plain PCM.
    decoder: Option<MediaCodec>,
    stream: AudioStream,
    /// Interleaved stereo PCM16 waiting for the stream.
    waiting: VecDeque<i16>,
    filling: bool,
    ran_dry: i32,
}

impl Sound {
    /// Stereo samples at 48 kHz in `ms` milliseconds.
    const fn samples(ms: usize) -> usize {
        ms * 48 * 2
    }
    const START_AT: usize = Self::samples(60);
    /// More than this is delay: skip ahead.
    const AT_MOST: usize = Self::samples(250);

    fn new(audio: AudioCodec) -> Result<Self> {
        let decoder = match audio {
            AudioCodec::Aac => Some(aac_decoder()?),
            AudioCodec::Lpcm => None,
            other => return Err(anyhow!("{other:?} sound isn't supported")),
        };
        let stream = AudioStreamBuilder::new()?
            .direction(AudioDirection::Output)
            .format(AudioFormat::PCM_I16)
            .channel_count(2)
            .sample_rate(48_000)
            .open_stream()
            .context("opening audio output")?;
        stream.request_start()?;
        Ok(Self { decoder, stream, waiting: VecDeque::new(), filling: true, ran_dry: 0 })
    }

    /// Hands decoded sound to the stream, as much as fits without waiting.
    fn play(&mut self) -> Result<()> {
        if let Some(decoder) = &self.decoder {
            loop {
                match decoder.dequeue_output_buffer(Duration::ZERO)? {
                    DequeuedOutputBufferInfoResult::Buffer(out) => {
                        self.waiting.extend(out.buffer().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                        decoder.release_output_buffer(out, false)?;
                    }
                    DequeuedOutputBufferInfoResult::TryAgainLater => break,
                    _ => {}
                }
            }
        }
        if self.waiting.len() > Self::AT_MOST {
            self.waiting.drain(..self.waiting.len() - Self::START_AT);
        }
        let ran_dry = self.stream.x_run_count();
        if ran_dry != self.ran_dry {
            self.ran_dry = ran_dry;
            self.filling = true;
        }
        if self.filling && self.waiting.len() < Self::START_AT {
            return Ok(());
        }
        self.filling = false;
        let pcm = self.waiting.make_contiguous();
        // SAFETY: `pcm` holds `len / 2` interleaved stereo PCM16 frames.
        let written = unsafe { self.stream.write(pcm.as_ptr().cast(), (pcm.len() / 2) as i32, 0) }?;
        self.waiting.drain(..written as usize * 2);
        Ok(())
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        if let Some(decoder) = &self.decoder {
            let _ = decoder.stop();
        }
        let _ = self.stream.request_stop();
    }
}

fn aac_decoder() -> Result<MediaCodec> {
    let codec = MediaCodec::from_decoder_type("audio/mp4a-latm").ok_or_else(|| anyhow!("no AAC decoder"))?;
    let mut format = MediaFormat::new();
    format.set_str("mime", "audio/mp4a-latm");
    format.set_i32("sample-rate", 48_000);
    format.set_i32("channel-count", 2);
    format.set_i32("is-adts", 1);
    codec.configure(&format, None, MediaCodecDirection::Decoder).context("configuring AAC decoder")?;
    codec.start().context("starting AAC decoder")?;
    Ok(codec)
}

fn queue(codec: &MediaCodec, data: &[u8], pts_us: i64) -> Result<()> {
    match codec.dequeue_input_buffer(Duration::from_millis(10))? {
        DequeuedInputBufferResult::Buffer(mut input) => {
            let dst = input.buffer_mut();
            let n = data.len().min(dst.len());
            for (d, s) in dst[..n].iter_mut().zip(&data[..n]) {
                d.write(*s);
            }
            codec.queue_input_buffer(input, 0, n, pts_us.max(0) as u64, 0)?;
        }
        DequeuedInputBufferResult::TryAgainLater => warn!("decoder busy, dropped a frame"),
    }
    Ok(())
}

fn play(socket: UdpSocket, mut video: Video, audio: Option<AudioCodec>, running: &AtomicBool) -> Result<()> {
    let mut sound = audio.and_then(|audio| {
        Sound::new(audio).inspect_err(|e| warn!(error = format!("{e:#}"), "no sound")).ok()
    });

    let mut demux = Demuxer::new();
    let mut packet = vec![0u8; 65_536];
    while !running.load(Ordering::Relaxed) {
        match socket.recv(&mut packet) {
            Ok(n) => {
                for frame in demux.push_rtp(&packet[..n]) {
                    match frame.kind {
                        StreamKind::H264 => video.push(&frame.data, frame.pts_us),
                        StreamKind::Aac => {
                            if let Some(Sound { decoder: Some(decoder), .. }) = &sound {
                                queue(decoder, &frame.data, frame.pts_us)?;
                            }
                        }
                        StreamKind::Lpcm => {
                            if let Some(sound) = &mut sound {
                                sound.waiting.extend(lpcm_samples(&frame.data));
                            }
                        }
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }

        video.show();

        if let Some(Err(e)) = sound.as_mut().map(Sound::play) {
            // Happens when the TV switches its sound output, e.g. to headphones.
            warn!(error = format!("{e:#}"), "sound stopped, starting it again");
            drop(sound.take());
            sound = audio.and_then(|audio| Sound::new(audio).ok());
        }
    }
    Ok(())
}

/// BT.601 limited-range YUV 4:2:0 (any plane layout) to RGBA.
fn yuv_to_rgba(image: &ndk::media::image_reader::Image) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let width = image.width().ok()? as usize;
    let height = image.height().ok()? as usize;
    let y_plane = image.plane_data(0).ok()?;
    let u_plane = image.plane_data(1).ok()?;
    let v_plane = image.plane_data(2).ok()?;
    let y_stride = image.plane_row_stride(0).ok()? as usize;
    let uv_stride = image.plane_row_stride(1).ok()? as usize;
    let uv_step = image.plane_pixel_stride(1).ok()? as usize;

    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width as u32, height as u32);
    let pixels = out.make_mut_slice();
    for y in 0..height {
        let y_row = &y_plane[y * y_stride..];
        let uv_row = (y / 2) * uv_stride;
        for x in 0..width {
            let c = y_row[x] as i32 - 16;
            let uv = uv_row + (x / 2) * uv_step;
            let d = *u_plane.get(uv)? as i32 - 128;
            let e = *v_plane.get(uv)? as i32 - 128;
            let r = (298 * c + 409 * e + 128) >> 8;
            let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
            let b = (298 * c + 516 * d + 128) >> 8;
            pixels[y * width + x] =
                Rgba8Pixel { r: r.clamp(0, 255) as u8, g: g.clamp(0, 255) as u8, b: b.clamp(0, 255) as u8, a: 255 };
        }
    }
    Some(out)
}

/// `std::__ndk1::__hash_memory(const void*, size_t)`: the prebuilt Skia library is compiled
/// against a newer libc++ than NDK r27 ships, and only this function is missing. Without it
/// Android refuses to load the app's library. Any good hash works, because every user of it
/// calls this one. FNV-1a. Remove it when building with an NDK whose libc++ has the function.
#[cfg(target_arch = "aarch64")] // 32-bit ARM builds Skia from source, with the NDK's own libc++.
#[export_name = "_ZNSt6__ndk113__hash_memoryEPKvm"]
unsafe extern "C" fn libcxx_hash_memory(data: *const u8, len: usize) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for i in 0..len {
        // SAFETY: the caller passes `len` readable bytes.
        hash = (hash ^ u64::from(unsafe { *data.add(i) })).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash as usize
}
