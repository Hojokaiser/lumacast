//! Makes the receiver visible to Windows ([MS-MICE] 3.1.3):
//! mDNS `<friendly name>._display._tcp.local` plus Wi-Fi P2P with the MICE vendor extension.
//!
//! Wi-Fi P2P advertising: wpa_supplicant over D-Bus on Linux, the WinRT Wi-Fi Direct
//! publisher on Windows. Android TV uses its own helper (apps/lumacast).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use mice::discovery::{self as disc, VendorExtension};
use tracing::{info, warn};

use crate::config::Config;

/// Keeps the receiver visible until it is shut down or dropped.
pub struct Advertiser {
    mdns: Option<Mdns>,
    #[cfg(target_os = "linux")]
    p2p: Option<P2pTask>,
}

impl Advertiser {
    pub async fn shutdown(self) {
        #[cfg(target_os = "linux")]
        if let Some(p2p) = self.p2p {
            drop(p2p.stop);
            let _ = p2p.task.await;
        }
        if let Some(mdns) = self.mdns {
            mdns.shutdown().await;
        }
    }
}

/// The network announcement. The library's thread runs until it is told to stop, so dropping
/// only its handle would leave the thread, its sockets and the old name behind.
struct Mdns {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Mdns {
    /// Says goodbye on the network and waits (briefly) until that is sent.
    async fn shutdown(self) {
        if let Some(stopped) = self.close() {
            let _ = tokio::time::timeout(Duration::from_millis(500), stopped.recv_async()).await;
        }
    }

    fn close(&self) -> Option<mdns_sd::Receiver<mdns_sd::DaemonStatus>> {
        let _ = self.daemon.unregister(&self.fullname);
        self.daemon.shutdown().ok()
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Wi-Fi Direct advertising in the background: it starts without holding up the receiver, and
/// tries again when Wi-Fi was off or wpa_supplicant wasn't ready yet.
#[cfg(target_os = "linux")]
struct P2pTask {
    /// Dropping this ends the task, which then withdraws the announcement.
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "linux")]
fn advertise_p2p(cfg: Config, host: String) -> P2pTask {
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut wait = Duration::from_secs(5);
        let mut last_error = String::new();
        loop {
            // Never cut short: what was announced so far must be withdrawn again.
            let started = match advertise_plan(&cfg, &host) {
                Ok(plan) => crate::p2p_dbus::P2pAdvertiser::start(&cfg, plan).await,
                Err(e) => Err(e),
            };
            match started {
                Ok(p2p) => {
                    report_p2p(P2pState::Advertising);
                    let _ = (&mut stopped).await;
                    p2p.shutdown().await;
                    return;
                }
                Err(e) if crate::linux_setup::is_access_denied(&e) => {
                    warn!(error = format!("{e:#}"), "Wi-Fi P2P advertising needs the one-time setup");
                    report_p2p(P2pState::NeedsPermission);
                    return;
                }
                Err(e) => {
                    let error = format!("{e:#}");
                    if error != last_error {
                        warn!(%error, "Wi-Fi P2P advertising unavailable; phones and Win+K won't list this receiver");
                        report_p2p(P2pState::Failed(error.clone()));
                        last_error = error;
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => wait = (wait * 2).min(Duration::from_secs(60)),
                _ = &mut stopped => return,
            }
        }
    });
    P2pTask { stop, task }
}

/// Whether PCs can find this receiver over Wi-Fi Direct (what Win+K needs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P2pState {
    /// Not advertising (switched off, or the engine stopped).
    Off,
    /// Being set up.
    Starting,
    /// Answering Wi-Fi Direct searches with the Miracast data.
    Advertising,
    /// This device can't do it; the text says why.
    Unsupported(String),
    /// It should work but failed; the text says why.
    Failed(String),
    /// Linux: wpa_supplicant refused us; the one-time setup in [`crate::linux_setup`] fixes it.
    NeedsPermission,
}

type P2pObserver = Box<dyn Fn(P2pState) + Send + Sync>;
static P2P_OBSERVER: OnceLock<P2pObserver> = OnceLock::new();

/// Registers the one function that hears about Wi-Fi Direct advertising (the UI). Later calls are ignored.
pub fn on_p2p_state(f: impl Fn(P2pState) + Send + Sync + 'static) {
    let _ = P2P_OBSERVER.set(Box::new(f));
}

/// Rings when a phone's cast has ended, so its Wi-Fi Direct connection can be closed too.
pub(crate) static DIRECT_ENDED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Where a phone that connected over Wi-Fi Direct is handed to the running engine.
static DIRECT: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<crate::engine::DirectSource>>> =
    std::sync::Mutex::new(None);

pub(crate) fn set_direct_sink(tx: tokio::sync::mpsc::UnboundedSender<crate::engine::DirectSource>) {
    *DIRECT.lock().unwrap() = Some(tx);
}

/// Starts casting from a phone; false if no engine is running.
#[allow(dead_code)]
pub(crate) fn direct_source(src: crate::engine::DirectSource) -> bool {
    DIRECT.lock().unwrap().as_ref().is_some_and(|tx| tx.send(src).is_ok())
}

pub(crate) fn report_p2p(state: P2pState) {
    if let Some(f) = P2P_OBSERVER.get() {
        f(state);
    }
}

/// Everything wpa_supplicant needs to advertise the receiver.
#[derive(Debug, Clone)]
pub struct AdvertisePlan {
    pub device_name: String,
    pub wfd_ies: Vec<u8>,
    pub vendor_extension: Vec<u8>,
}

pub fn host_name() -> String {
    disc::unqualified_host_name(&gethostname::gethostname().to_string_lossy())
}

/// Host name to advertise. Android reports "localhost", which is useless to Windows,
/// so fall back to a name derived from the receiver name ("Living Room TV" -> "Living-Room-TV").
/// Windows connects by the advertised IP address anyway; the name is a fallback.
pub fn advertised_host(cfg: &Config) -> String {
    let host = host_name();
    if disc::is_valid_host_name(&host) && !host.eq_ignore_ascii_case("localhost") {
        return host;
    }
    host_from_name(&cfg.receiver.name)
}

fn host_from_name(name: &str) -> String {
    let derived: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(15)
        .collect();
    if derived.is_empty() { "lumacast".into() } else { derived.trim_end_matches('-').to_owned() }
}

/// How the receiver is connected right now, judged by the interface that carries the default route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    WiFi,
    Ethernet,
    Other,
}

#[cfg(windows)]
pub fn link_kind() -> Option<LinkKind> {
    crate::p2p_windows::link_kind(default_route_ipv4()?)
}

#[cfg(not(windows))]
pub fn link_kind() -> Option<LinkKind> {
    let ip = default_route_ipv4()?;
    let iface = if_addrs::get_if_addrs().ok()?.into_iter().find(|i| i.ip() == IpAddr::V4(ip))?;
    Some(link_kind_for(&iface.name))
}

#[cfg_attr(windows, allow(dead_code))]
fn link_kind_for(name: &str) -> LinkKind {
    if name.starts_with("wl") || name.starts_with("wifi") {
        LinkKind::WiFi
    } else if name.starts_with("eth") || name.starts_with("en") || name.starts_with("usb") {
        LinkKind::Ethernet
    } else {
        LinkKind::Other
    }
}

/// Stable per-host container ID, so Windows recognises the receiver across restarts.
pub fn container_id(host: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, format!("{host}.lumacast").as_bytes())
        .hyphenated()
        .to_string()
        .to_uppercase()
}

/// IPv4 address of the default route. `connect` on UDP only selects a route; nothing is sent.
pub fn default_route_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?; // TEST-NET-1
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

pub fn advertise_plan(cfg: &Config, host: &str) -> Result<AdvertisePlan> {
    let mut ve = VendorExtension::new(host);
    if let Some(ip) = cfg.wifi.advertise_ip.or_else(default_route_ipv4) {
        ve.ip_addresses.push(IpAddr::V4(ip));
    } else {
        warn!("no IPv4 address found; Windows will have to resolve {host} by name");
    }
    Ok(AdvertisePlan {
        device_name: cfg.receiver.name.clone(),
        wfd_ies: disc::wfd_ies(mice::DEFAULT_SOURCE_RTSP_PORT, cfg.input.uibc),
        vendor_extension: ve.encode().context("building the MICE vendor extension")?,
    })
}

pub fn start(cfg: &Config) -> Result<Advertiser> {
    let host = advertised_host(cfg);
    if !disc::is_valid_host_name(&host) {
        anyhow::bail!("host name {host:?} cannot be used for MICE (needs ASCII, no spaces)");
    }
    let mdns = if cfg.network.mdns { Some(publish_mdns(&cfg.receiver.name, &host)?) } else { None };
    let plan = advertise_plan(cfg, &host)?;
    info!(
        name = %plan.device_name,
        %host,
        vendor_extension = %disc::hex(&plan.vendor_extension),
        "discovery plan"
    );

    // Windows: LumaCast's own receiver (windows_own.rs) advertises and reports; Android: the helper.
    #[cfg(target_os = "linux")]
    report_p2p(if cfg.wifi.p2p_advertise { P2pState::Starting } else { P2pState::Off });

    Ok(Advertiser {
        mdns,
        #[cfg(target_os = "linux")]
        p2p: cfg.wifi.p2p_advertise.then(|| advertise_p2p(cfg.clone(), host)),
    })
}

fn publish_mdns(friendly_name: &str, host: &str) -> Result<Mdns> {
    let daemon = ServiceDaemon::new().context("starting mDNS responder")?;
    let props: HashMap<String, String> =
        [(disc::TXT_CONTAINER_ID.to_owned(), format!("{{{}}}", container_id(host)))].into_iter().collect();
    // 3.1.3: the instance name is the friendly name.
    let info = ServiceInfo::new(
        disc::DNS_SD_SERVICE,
        friendly_name,
        &format!("{host}.local."),
        "",
        mice::MICE_PORT,
        props,
    )
    .context("building DNS-SD record")?
    .enable_addr_auto();
    let mdns = Mdns { fullname: info.get_fullname().to_owned(), daemon };
    mdns.daemon.register(info).context("registering _display._tcp")?;
    info!(%friendly_name, %host, port = mice::MICE_PORT, "published _display._tcp");
    Ok(mdns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_id_is_stable_uppercase_uuid() {
        let a = container_id("tv");
        assert_eq!(a, container_id("tv"));
        assert_eq!(a.len(), 36);
        assert_eq!(a, a.to_uppercase());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nothing_stays_behind_after_shutdown() {
        let threads = || {
            std::fs::read_dir("/proc/self/task")
                .unwrap()
                .filter_map(|t| std::fs::read_to_string(t.ok()?.path().join("comm")).ok())
                .filter(|name| name.to_lowercase().starts_with("mdns"))
                .count()
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            for _ in 0..3 {
                let mdns = publish_mdns("LumaCast test", "lumacast-test").unwrap();
                // A thread names itself a moment after it starts.
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(threads(), 1);
                mdns.shutdown().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(threads(), 0);
            }
        });
    }

    #[test]
    fn link_kinds() {
        assert_eq!(link_kind_for("wlan0"), LinkKind::WiFi);
        assert_eq!(link_kind_for("wlp3s0"), LinkKind::WiFi);
        assert_eq!(link_kind_for("eth0"), LinkKind::Ethernet);
        assert_eq!(link_kind_for("enp2s0"), LinkKind::Ethernet);
        assert_eq!(link_kind_for("tun0"), LinkKind::Other);
    }

    #[test]
    fn host_derived_from_name_is_mice_safe() {
        assert_eq!(host_from_name("Living Room TV"), "Living-Room-TV");
        assert_eq!(host_from_name("Büro (4K) TV!"), "B-ro-4K-TV");
        assert_eq!(host_from_name("A very long receiver name"), "A-very-long-rec");
        assert_eq!(host_from_name("!!!"), "lumacast");
        for name in ["Living Room TV", "x.y", "Wohnzimmer"] {
            assert!(disc::is_valid_host_name(&host_from_name(name)));
        }
    }

    #[test]
    fn plan_uses_configured_ip_first() {
        let mut cfg = Config::default();
        cfg.wifi.advertise_ip = Some(Ipv4Addr::new(192, 168, 1, 50));
        let plan = advertise_plan(&cfg, "livingroom").unwrap();
        let hex = disc::hex(&plan.vendor_extension);
        assert!(hex.starts_with("0001372001000105"));
        assert!(hex.ends_with(&disc::hex(b"192.168.1.50")));
        assert_eq!(plan.device_name, cfg.receiver.name);
    }
}
