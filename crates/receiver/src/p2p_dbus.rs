//! Wi-Fi P2P advertisement through wpa_supplicant's D-Bus API (Linux).
//!
//! [MS-MICE] 3.1.3/3.1.5.1: every Probe Response (and Beacon) must carry the MICE
//! WSC Vendor Extension attribute.
//!
//! * `listen` mode puts it in the P2P device's WSC IE (`P2PDeviceConfig.VendorExtension`)
//!   and uses extended listen, so the radio spends most of its time with the router.
//! * `group` mode also starts an autonomous group and sets `Group.WPSVendorExtensions`,
//!   so beacons carry it too. This needs station + P2P-GO concurrency on the adapter.
//!
//! wpa_supplicant must run with `-u` (D-Bus) and P2P enabled, and this daemon needs
//! D-Bus permission for `fi.w1.wpa_supplicant1` (root, or a policy file for its user).

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use tracing::{debug, info, warn};
use zbus::message::Type as MessageType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::config::{AdvertiseMode, Config};
use crate::discovery::{report_p2p, AdvertisePlan, P2pState};

const SERVICE: &str = "fi.w1.wpa_supplicant1";
const ROOT_PATH: &str = "/fi/w1/wpa_supplicant1";
const P2P_IFACE: &str = "fi.w1.wpa_supplicant1.Interface.P2PDevice";
const WPS_IFACE: &str = "fi.w1.wpa_supplicant1.Interface.WPS";
const GROUP_IFACE: &str = "fi.w1.wpa_supplicant1.Group";
/// "Computer / PC" in Wi-Fi Direct's list of device types.
const COMPUTER_DEVICE_TYPE: [u8; 8] = [0, 1, 0, 0x50, 0xF2, 4, 0, 1];
const REAPPLY_EVERY: Duration = Duration::from_secs(60);

pub struct P2pAdvertiser {
    conn: Connection,
    interface: String,
    task: tokio::task::JoinHandle<()>,
    /// Answers phones (classic Miracast) through NetworkManager.
    phones: tokio::task::JoinHandle<()>,
    owned_group_iface: Arc<StdMutex<Option<OwnedObjectPath>>>,
    /// NetworkManager's connection to a phone, while there is one.
    phone: crate::p2p_phones::ActivePhone,
    /// What we announced, to withdraw it at the end.
    wfd_ies: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Listen {
    period_ms: i32,
    interval_ms: i32,
}

impl P2pAdvertiser {
    pub async fn start(cfg: &Config, plan: AdvertisePlan) -> Result<Self> {
        let conn = crate::system_bus().await.context("connecting to the system D-Bus")?;
        let interface = cfg.wifi.interface.clone();
        let listen = Listen {
            period_ms: i32::try_from(cfg.wifi.listen_period_ms)?,
            interval_ms: i32::try_from(cfg.wifi.listen_interval_ms)?,
        };
        if listen.period_ms <= 0 || listen.period_ms > listen.interval_ms {
            bail!("listen_period_ms must be > 0 and <= listen_interval_ms");
        }

        let oper = oper_channel(&cfg.wifi.radio)?;
        let p2p = match apply_device_config(&conn, &interface, &plan, listen, oper).await {
            Ok(p2p) => p2p,
            Err(e) => {
                // Half announced is worse than not at all: phones would list a PC that can't answer.
                let _ = stop_being_a_screen(&conn, &plan.wfd_ies).await;
                return Err(e);
            }
        };
        info!(%interface, mode = ?cfg.wifi.advertise_mode, "Wi-Fi P2P advertising active");

        let readvertise = Arc::new(tokio::sync::Notify::new());
        let phone = crate::p2p_phones::ActivePhone::default();
        let phones = tokio::spawn(crate::p2p_phones::accept(conn.clone(), plan.wfd_ies.clone(), readvertise.clone(), phone.clone()));
        let owned_group_iface = Arc::new(StdMutex::new(None));
        let wfd_ies = plan.wfd_ies.clone();
        let task = match cfg.wifi.advertise_mode {
            AdvertiseMode::Listen => {
                let conn = conn.clone();
                let interface = interface.clone();
                let cfg = cfg.clone();
                let mut plan = plan;
                tokio::spawn(async move {
                    // Re-apply periodically so a wpa_supplicant restart doesn't hide the receiver.
                    // NetworkManager also clears the WFD IEs after each phone connection.
                    let mut failed = false;
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(if failed { REAPPLY_EVERY / 6 } else { REAPPLY_EVERY }) => {}
                            _ = readvertise.notified() => debug!("re-advertising after a Wi-Fi Direct connection"),
                        }
                        // The address changes when the PC moves between LAN and Wi-Fi.
                        match crate::discovery::advertise_plan(&cfg, &crate::discovery::advertised_host(&cfg)) {
                            Ok(p) => plan = p,
                            Err(e) => warn!(error = format!("{e:#}"), "keeping the previous advertisement"),
                        }
                        match apply_device_config(&conn, &interface, &plan, listen, oper).await {
                            Ok(_) if failed => {
                                failed = false;
                                report_p2p(P2pState::Advertising);
                            }
                            Ok(_) => {}
                            Err(e) => {
                                warn!(error = format!("{e:#}"), "re-applying P2P advertisement failed");
                                if !failed {
                                    failed = true;
                                    report_p2p(P2pState::Failed(format!("{e:#}")));
                                }
                            }
                        }
                    }
                })
            }
            AdvertiseMode::Group => {
                let frequency = if cfg.wifi.pin_group_channel {
                    let radio = &cfg.wifi.radio;
                    Some(wifi_config::freq_mhz(radio.band, radio.effective_channel())? as i32)
                } else {
                    None
                };
                let conn = conn.clone();
                let owned = owned_group_iface.clone();
                let wide = group_options(&cfg.wifi.radio);
                tokio::spawn(maintain_group(conn, p2p, plan.vendor_extension, frequency, wide, owned))
            }
        };

        Ok(Self { conn, interface, task, phones, owned_group_iface, phone, wfd_ies })
    }

    /// Stops advertising and removes a group we created.
    pub async fn shutdown(self) {
        self.task.abort();
        self.phones.abort();
        // Until both are really gone, one of them could announce the PC again.
        let _ = self.task.await;
        let _ = self.phones.await;
        crate::p2p_phones::disconnect(&self.conn, &self.phone).await;
        let owned = self.owned_group_iface.lock().unwrap().take();
        if let Some(group_iface) = owned {
            if let Ok(p) = p2p_proxy(&self.conn, group_iface).await {
                let _ = p.call_method("Disconnect", &()).await;
            }
        }
        // wpa_supplicant keeps all of this after we leave. Phones would go on listing the PC as
        // a screen, then ask for a PIN that nobody shows.
        if let Err(e) = stop_being_a_screen(&self.conn, &self.wfd_ies).await {
            warn!(error = format!("{e:#}"), "can't withdraw the Miracast announcement");
        }
        if let Ok(p) = interface_proxy(&self.conn, &self.interface).await {
            let _ = p.call_method("ExtendedListen", &(listen_args(0, 0),)).await;
            let mut device: HashMap<&str, Value> = HashMap::new();
            let computer = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
            device.insert("DeviceName", Value::from(computer.trim()));
            device.insert("PrimaryDeviceType", Value::from(COMPUTER_DEVICE_TYPE.to_vec()));
            device.insert("VendorExtension", Value::from(Vec::<Vec<u8>>::new()));
            device.insert("PersistentReconnect", Value::from(false));
            device.insert("OperRegClass", Value::from(0u32));
            device.insert("OperChannel", Value::from(0u32));
            let _ = p.set_property("P2PDeviceConfig", device).await;
            let _ = set_wps_methods(&self.conn, &p, "").await;
        }
        info!("Wi-Fi P2P advertising stopped");
    }
}

/// Clears the Wi-Fi Display data, unless another program has put its own there.
async fn stop_being_a_screen(conn: &Connection, ours: &[u8]) -> Result<()> {
    let root: Proxy<'static> = Proxy::new(conn, SERVICE, ROOT_PATH, SERVICE).await?;
    let now: Vec<u8> = root.get_property("WFDIEs").await?;
    if now == ours {
        root.set_property("WFDIEs", Vec::<u8>::new()).await?;
    }
    Ok(())
}

async fn p2p_proxy(conn: &Connection, path: OwnedObjectPath) -> Result<Proxy<'static>> {
    Ok(Proxy::new(conn, SERVICE, path, P2P_IFACE).await?)
}

/// The configured Wi-Fi interface, or else the first one wpa_supplicant manages
/// (desktop distros name it `wlp2s0` and the like, not `wlan0`).
async fn interface_proxy(conn: &Connection, interface: &str) -> Result<Proxy<'static>> {
    let root: Proxy<'static> = Proxy::new(conn, SERVICE, ROOT_PATH, SERVICE).await?;
    let path: OwnedObjectPath = match root.call("GetInterface", &(interface,)).await {
        Ok(path) => path,
        Err(e) => {
            let e = anyhow::Error::from(e);
            if crate::linux_setup::is_access_denied(&e) {
                return Err(e.context("wpa_supplicant refused the request"));
            }
            any_wifi_interface(conn, &root)
                .await?
                .ok_or_else(|| e.context(format!("wpa_supplicant manages no Wi-Fi interface (looked for {interface})")))?
        }
    };
    p2p_proxy(conn, path).await
}

async fn any_wifi_interface(conn: &Connection, root: &Proxy<'static>) -> Result<Option<OwnedObjectPath>> {
    let paths: Vec<OwnedObjectPath> = root.get_property("Interfaces").await.context("listing Wi-Fi interfaces")?;
    for path in paths {
        let iface: Proxy<'static> = Proxy::new(conn, SERVICE, path.clone(), "fi.w1.wpa_supplicant1.Interface").await?;
        let name: String = iface.get_property("Ifname").await.unwrap_or_default();
        // Skip P2P device and group interfaces; the P2P methods live on the station interface.
        if !name.is_empty() && !name.starts_with("p2p-") {
            info!(interface = %name, "using Wi-Fi interface");
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn listen_args(period_ms: i32, interval_ms: i32) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([("period", Value::from(period_ms)), ("interval", Value::from(interval_ms))])
}

/// Operating class and channel preferred for a group this PC owns, from the Wi-Fi settings.
/// (0, 0) = Automatic: wpa_supplicant chooses, normally the router's channel, which keeps the
/// adapter on one channel. It also overrides the setting when the adapter can't use two.
fn oper_channel(radio: &wifi_config::RadioSettings) -> Result<(u32, u32)> {
    Ok(match radio.channel {
        Some(channel) => (wifi_config::op_class(radio.band, channel)?.into(), channel.into()),
        None => (0, 0),
    })
}

/// WFD IEs, device name/type, MICE vendor extension, operating channel, and extended listen.
async fn apply_device_config(
    conn: &Connection,
    interface: &str,
    plan: &AdvertisePlan,
    listen: Listen,
    oper: (u32, u32),
) -> Result<Proxy<'static>> {
    let root: Proxy<'static> = Proxy::new(conn, SERVICE, ROOT_PATH, SERVICE).await?;
    root.set_property("WFDIEs", plan.wfd_ies.clone()).await.context("setting WFDIEs")?;

    let p2p = interface_proxy(conn, interface).await?;
    let mut device: HashMap<&str, Value> = HashMap::new();
    device.insert("DeviceName", Value::from(plan.device_name.as_str()));
    device.insert("PrimaryDeviceType", Value::from(mice::discovery::PRIMARY_DEVICE_TYPE.to_vec()));
    device.insert("VendorExtension", Value::from(vec![plan.vendor_extension.clone()]));
    // A phone that cast to this PC before (e.g. under Windows on the same Wi-Fi card) first
    // invites it back into the group it remembers. With wpa_supplicant's default (false) the
    // answer is "currently unavailable" and some phones wait until they give up. With true
    // it is "unknown group": the phone forgets the group and starts a normal GO negotiation.
    device.insert("PersistentReconnect", Value::from(true));
    device.insert("OperRegClass", Value::from(oper.0));
    device.insert("OperChannel", Value::from(oper.1));
    p2p.set_property("P2PDeviceConfig", device).await.context("setting P2PDeviceConfig")?;

    // wpa_supplicant offers only PINs by default, so the phone asks for one nobody can see.
    // NetworkManager pairs by push button, the only method that works here: offer just that.
    set_wps_methods(conn, &p2p, "virtual_push_button").await.context("offering push-button pairing")?;

    p2p.call_method("ExtendedListen", &(listen_args(listen.period_ms, listen.interval_ms),))
        .await
        .context("starting extended listen")?;
    debug!(%interface, "P2P device advertisement applied");
    Ok(p2p)
}

/// Pairing methods offered to phones; "" restores wpa_supplicant's default (PINs).
async fn set_wps_methods(conn: &Connection, p2p: &Proxy<'static>, methods: &str) -> Result<()> {
    let wps: Proxy<'static> = Proxy::new(conn, SERVICE, p2p.path().to_owned(), WPS_IFACE).await?;
    wps.set_property("ConfigMethods", methods).await?;
    Ok(())
}

pub(crate) async fn signal_stream(conn: &Connection, member: &'static str) -> Result<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(P2P_IFACE)?
        .member(member)?
        .build();
    Ok(MessageStream::for_match_rule(rule, conn, Some(16)).await?)
}

async fn maintain_group(
    conn: Connection,
    p2p: Proxy<'static>,
    vendor_extension: Vec<u8>,
    frequency: Option<i32>,
    wide: GroupOptions,
    owned: Arc<StdMutex<Option<OwnedObjectPath>>>,
) {
    loop {
        match run_group(&conn, &p2p, &vendor_extension, frequency, wide, &owned).await {
            Ok(()) => info!("P2P group ended; starting a new one"),
            Err(e) => warn!(error = format!("{e:#}"), "P2P group advertising failed; retrying"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn run_group(
    conn: &Connection,
    p2p: &Proxy<'static>,
    vendor_extension: &[u8],
    frequency: Option<i32>,
    wide: GroupOptions,
    owned: &StdMutex<Option<OwnedObjectPath>>,
) -> Result<()> {
    let mut started = signal_stream(conn, "GroupStarted").await?;
    let mut finished = signal_stream(conn, "GroupFinished").await?;

    let group_path = match existing_group(p2p).await {
        Some(path) => {
            info!(group = path.as_str(), "reusing existing P2P group");
            path
        }
        None => {
            let mut args: HashMap<&str, Value> = HashMap::from([("persistent", Value::from(false))]);
            if let Some(freq) = frequency {
                args.insert("frequency", Value::from(freq));
            }
            let mut wide_args = args.clone();
            wide.insert_into(&mut wide_args);
            info!(?wide, "starting the P2P group");
            if let Err(e) = p2p.call_method("GroupAdd", &(wide_args,)).await {
                // wpa_supplicant before 2.10 rejects the width options: start a plain group.
                warn!(%e, "wpa_supplicant refused the Wi-Fi generation/width; starting a 20 MHz group");
                p2p.call_method("GroupAdd", &(args,)).await.context("GroupAdd")?;
            }
            let msg = tokio::time::timeout(Duration::from_secs(20), started.next())
                .await
                .context("timed out waiting for GroupStarted")?
                .ok_or_else(|| anyhow!("D-Bus signal stream ended"))??;
            let props: HashMap<String, OwnedValue> = msg.body().deserialize()?;
            if let Some(iface) = props.get("interface_object") {
                *owned.lock().unwrap() = Some(OwnedObjectPath::try_from(iface.try_clone()?)?);
            }
            let group = props.get("group_object").ok_or_else(|| anyhow!("GroupStarted without group_object"))?;
            OwnedObjectPath::try_from(group.try_clone()?)?
        }
    };

    let group: Proxy<'static> = Proxy::new(conn, SERVICE, group_path.clone(), GROUP_IFACE).await?;
    group
        .set_property("WPSVendorExtensions", vec![vendor_extension.to_vec()])
        .await
        .context("setting WPSVendorExtensions")?;
    info!(group = group_path.as_str(), "MICE vendor extension added to P2P group beacons");

    finished.next().await;
    *owned.lock().unwrap() = None;
    Ok(())
}

/// Generation and width for a group LumaCast starts itself (wpa_supplicant 2.10+ GroupAdd
/// options). A group that a phone negotiates through NetworkManager can't take these: the
/// D-Bus `Connect` path always builds a 20 MHz group (wpa_supplicant's dbus_new_handlers_p2p.c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupOptions {
    ht40: bool,
    vht: bool,
    he: bool,
    allow_6ghz: bool,
    max_oper_chwidth: i32,
}

pub(crate) fn group_options(radio: &wifi_config::RadioSettings) -> GroupOptions {
    use wifi_config::{Band, Generation, Width};
    let mhz = match radio.width {
        Width::Mhz20 => 20,
        Width::Mhz40 => 40,
        Width::Mhz80 => 80,
        Width::Mhz160 => 160,
        Width::Mhz320 => 320,
    };
    let at_least = |g: Generation| radio.generation as u8 >= g as u8;
    let not_2ghz = radio.band != Band::Ghz2_4;
    GroupOptions {
        ht40: mhz >= 40,
        vht: at_least(Generation::Wifi5) && not_2ghz && mhz >= 80,
        he: at_least(Generation::Wifi6),
        allow_6ghz: radio.band == Band::Ghz6,
        max_oper_chwidth: if not_2ghz { mhz } else { mhz.min(40) },
    }
}

impl GroupOptions {
    fn insert_into(self, args: &mut HashMap<&str, Value>) {
        args.insert("ht40", Value::from(self.ht40));
        args.insert("vht", Value::from(self.vht));
        args.insert("he", Value::from(self.he));
        if self.allow_6ghz {
            args.insert("allow_6ghz", Value::from(true));
        }
        args.insert("max_oper_chwidth", Value::from(self.max_oper_chwidth));
    }
}

async fn existing_group(p2p: &Proxy<'static>) -> Option<OwnedObjectPath> {
    let role: String = p2p.get_property("Role").await.ok()?;
    if role != "GO" {
        return None;
    }
    let group: OwnedObjectPath = p2p.get_property("Group").await.ok()?;
    (group.as_str() != "/").then_some(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wifi_config::{Band, RadioSettings};

    #[test]
    fn operating_channel_follows_the_wifi_settings() {
        assert_eq!(oper_channel(&RadioSettings::default()).unwrap(), (0, 0));
        let fixed = RadioSettings { band: Band::Ghz5, channel: Some(149), ..Default::default() };
        assert_eq!(oper_channel(&fixed).unwrap(), (125, 149));
    }
}

#[cfg(test)]
mod group_option_tests {
    use super::*;
    use wifi_config::{Band, Generation, RadioSettings, Width};

    #[test]
    fn wifi6_80mhz_on_5ghz_asks_for_everything() {
        let radio = RadioSettings { band: Band::Ghz5, generation: Generation::Wifi6, width: Width::Mhz80, ..Default::default() };
        let o = group_options(&radio);
        assert!(o.ht40 && o.vht && o.he && !o.allow_6ghz);
        assert_eq!(o.max_oper_chwidth, 80);
    }

    #[test]
    fn wifi4_20mhz_stays_plain() {
        let radio = RadioSettings { band: Band::Ghz2_4, generation: Generation::Wifi4, width: Width::Mhz20, ..Default::default() };
        let o = group_options(&radio);
        assert!(!o.ht40 && !o.vht && !o.he);
        assert_eq!(o.max_oper_chwidth, 20);
    }
}
