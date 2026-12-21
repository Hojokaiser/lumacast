//! Makes the receiver visible to Windows ([MS-MICE] 3.1.3):
//! mDNS `<friendly name>._display._tcp.local` plus Wi-Fi P2P with the MICE vendor extension.
//!
//! Wi-Fi P2P advertising: wpa_supplicant over D-Bus on Linux, the WinRT Wi-Fi Direct
//! publisher on Windows. Android TV uses its own helper (apps/lumacast).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use mice::discovery::{self as disc, VendorExtension};
use tracing::{info, warn};

use crate::config::Config;

pub struct Advertiser {
    _mdns: Option<ServiceDaemon>,
    #[cfg(target_os = "linux")]
    p2p: Option<crate::p2p_dbus::P2pAdvertiser>,
    #[cfg(windows)]
    p2p: Option<crate::p2p_windows::P2pAdvertiser>,
}

impl Advertiser {
    pub async fn shutdown(self) {
        #[cfg(target_os = "linux")]
        if let Some(p2p) = self.p2p {
            p2p.shutdown().await;
        }
        #[cfg(windows)]
        drop(self.p2p);
        report_p2p(P2pState::Off);
    }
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

pub async fn start(cfg: &Config) -> Result<Advertiser> {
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

    if cfg.wifi.p2p_advertise {
        report_p2p(P2pState::Starting);
    } else {
        report_p2p(P2pState::Off);
    }

    #[cfg(target_os = "linux")]
    let p2p = if cfg.wifi.p2p_advertise {
        match crate::p2p_dbus::P2pAdvertiser::start(cfg, plan).await {
            Ok(p) => {
                report_p2p(P2pState::Advertising);
                Some(p)
            }
            Err(e) => {
                warn!(error = format!("{e:#}"), "Wi-Fi P2P advertising unavailable; phones and Win+K won't list this receiver");
                if crate::linux_setup::is_access_denied(&e) {
                    report_p2p(P2pState::NeedsPermission);
                } else {
                    report_p2p(P2pState::Failed(format!("{e:#}")));
                }
                None
            }
        }
    } else {
        None
    };
    // Windows: Windows' own Miracast receiver advertises (windows_receiver.rs); apps
    // can't add the Wi-Fi Display IE themselves (p2p_windows.rs).
    #[cfg(windows)]
    let p2p: Option<crate::p2p_windows::P2pAdvertiser> = {
        let _ = plan;
        None
    };
    #[cfg(not(any(target_os = "linux", windows)))]
    if cfg.wifi.p2p_advertise {
        let _ = plan;
        info!("Wi-Fi P2P advertising is done by the platform helper here");
    }

    Ok(Advertiser {
        _mdns: mdns,
        #[cfg(any(target_os = "linux", windows))]
        p2p,
    })
}

fn publish_mdns(friendly_name: &str, host: &str) -> Result<ServiceDaemon> {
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
    daemon.register(info).context("registering _display._tcp")?;
    info!(%friendly_name, %host, port = mice::MICE_PORT, "published _display._tcp");
    Ok(daemon)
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
