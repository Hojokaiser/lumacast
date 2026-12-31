//! Linux: phones casting with classic Miracast (Wi-Fi Direct group, then RTSP).
//!
//! Phones find the receiver through the Wi-Fi Display IE that `p2p_dbus` publishes, and
//! then send a GO Negotiation Request (or a PBC Provision Discovery first). wpa_supplicant
//! reports it as a D-Bus signal. LumaCast lets NetworkManager answer it: it activates a
//! temporary `wifi-p2p` connection to that phone, so NetworkManager forms the group and
//! sets up the addresses (DHCP server when this PC is group owner, DHCP client otherwise).
//! Desktop users may control NetworkManager without root. Once the group is up, the
//! phone's address goes to the engine, which connects to the phone's RTSP port.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use tracing::{debug, info, warn};
use tokio::sync::Notify;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};
use zbus::{Connection, Proxy};

use crate::discovery;
use crate::engine::DirectSource;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_P2P_DEVICE: &str = "org.freedesktop.NetworkManager.Device.WifiP2P";
const NM_P2P_PEER: &str = "org.freedesktop.NetworkManager.WifiP2PPeer";
const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
const WPAS: &str = "fi.w1.wpa_supplicant1";
const WPAS_PEER: &str = "fi.w1.wpa_supplicant1.Peer";
/// NM_DEVICE_TYPE_WIFI_P2P
const DEVICE_TYPE_WIFI_P2P: u32 = 30;
/// NM_ACTIVE_CONNECTION_STATE_ACTIVATED / DEACTIVATED
const ACTIVATED: u32 = 2;
const DEACTIVATED: u32 = 4;
/// Worse than NetworkManager's defaults for Ethernet (100) and Wi-Fi (600), even with its
/// 20000 penalty for a network without internet access.
const P2P_ROUTE_METRIC: i64 = 30000;
/// WFD control port when the phone doesn't say.
const DEFAULT_RTSP_PORT: u16 = 7236;

/// NetworkManager's active connection to a phone, so it can be closed when LumaCast stops.
pub(crate) type ActivePhone = Arc<StdMutex<Option<OwnedObjectPath>>>;

/// Closes the Wi-Fi Direct connection to a phone, if there is one.
pub(crate) async fn disconnect(conn: &Connection, phone: &ActivePhone) {
    let active = phone.lock().unwrap().take();
    let Some(active) = active else { return };
    match Proxy::new(conn, NM, NM_PATH, NM).await {
        Ok(nm) => {
            if let Err(e) = nm.call_method("DeactivateConnection", &(&active,)).await {
                debug!(%e, "closing the Wi-Fi Direct connection");
            }
        }
        Err(e) => debug!(%e, "NetworkManager"),
    }
}

/// Answers phones until aborted. Retries when NetworkManager or wpa_supplicant go away.
///
/// NetworkManager clears wpa_supplicant's WFD IEs whenever a Wi-Fi Direct connection ends
/// or fails, which hides this PC from phones; `readvertise` asks `p2p_dbus` to put them back.
pub(crate) async fn accept(conn: Connection, wfd_ies: Vec<u8>, readvertise: Arc<Notify>, active: ActivePhone) {
    loop {
        if let Err(e) = run(&conn, &wfd_ies, &readvertise, &active).await {
            warn!(error = format!("{e:#}"), "phones can't cast over Wi-Fi Direct right now");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

async fn run(conn: &Connection, wfd_ies: &[u8], readvertise: &Arc<Notify>, active: &ActivePhone) -> Result<()> {
    let device = nm_p2p_device(conn).await?;
    let p2p: Proxy<'static> = Proxy::new(conn, NM, device.clone(), NM_P2P_DEVICE).await?;
    let mut go = crate::p2p_dbus::signal_stream(conn, "GONegotiationRequest").await?;
    let mut pd = crate::p2p_dbus::signal_stream(conn, "ProvisionDiscoveryPBCRequest").await?;
    // NetworkManager connects only to peers it has seen, so keep its peer list fresh.
    let mut find = tokio::time::interval(Duration::from_secs(540));
    // The phone being connected right now.
    let connecting: Arc<StdMutex<Option<(String, Instant)>>> = Arc::default();
    // Ends with this function, so nothing goes on answering phones after LumaCast stopped.
    let mut tasks = tokio::task::JoinSet::new();
    info!("ready for phones over Wi-Fi Direct (NetworkManager)");

    loop {
        let peer = tokio::select! {
            Some(_) = tasks.join_next() => continue,
            _ = find.tick() => {
                start_find(&p2p).await;
                continue;
            }
            msg = go.next() => {
                let msg = msg.ok_or_else(|| anyhow!("wpa_supplicant signals ended"))??;
                match peer_path(&msg) {
                    Some(p) => { debug!(peer = p.as_str(), "GO negotiation request"); p }
                    None => { warn!(signature = %msg.body().signature(), "unexpected GONegotiationRequest"); continue; }
                }
            }
            msg = pd.next() => {
                let msg = msg.ok_or_else(|| anyhow!("wpa_supplicant signals ended"))??;
                match peer_path(&msg) {
                    Some(p) => { debug!(peer = p.as_str(), "PBC provision discovery request"); p }
                    None => { warn!(signature = %msg.body().signature(), "unexpected ProvisionDiscoveryPBCRequest"); continue; }
                }
            }
        };
        let phone = match Phone::read(conn, &peer).await {
            Ok(p) => p,
            Err(e) => {
                warn!(error = format!("{e:#}"), "reading the phone's Wi-Fi Direct details");
                continue;
            }
        };
        // A phone sends PD and GO negotiation, and retries; answer once per attempt.
        {
            let mut current = connecting.lock().unwrap();
            if current.as_ref().is_some_and(|(mac, at)| *mac == phone.mac && at.elapsed() < Duration::from_secs(45)) {
                debug!(mac = %phone.mac, "already connecting this phone");
                continue;
            }
            *current = Some((phone.mac.clone(), Instant::now()));
        }
        info!(name = %phone.name, mac = %phone.mac, rtsp = phone.rtsp_port, "phone wants to cast");

        let (conn, device, p2p, wfd_ies) = (conn.clone(), device.clone(), p2p.clone(), wfd_ies.to_vec());
        let readvertise = readvertise.clone();
        let connecting = connecting.clone();
        let kept = active.clone();
        tasks.spawn(async move {
            match connect(&conn, &device, &p2p, &wfd_ies, &phone, &kept).await {
                Ok(active) => {
                    // Advertise again once the cast ends. Phones normally close the connection
                    // themselves; one that doesn't would keep the adapter busy for the next.
                    let closed = wait_deactivated(&active);
                    tokio::pin!(closed);
                    tokio::select! {
                        () = &mut closed => {}
                        () = discovery::DIRECT_ENDED.notified() => {
                            if tokio::time::timeout(Duration::from_secs(4), &mut closed).await.is_err() {
                                disconnect(&conn, &kept).await;
                            }
                        }
                    }
                    kept.lock().unwrap().take();
                    info!(name = %phone.name, "Wi-Fi Direct connection ended");
                }
                Err(e) => warn!(name = %phone.name, error = format!("{e:#}"), "phone couldn't connect"),
            }
            // Let the same phone try again right away.
            connecting.lock().unwrap().take_if(|(mac, _)| *mac == phone.mac);
            readvertise.notify_one();
        });
    }
}

/// The peer object path: the first argument of wpa_supplicant's P2P request signals
/// (the other arguments differ between wpa_supplicant versions).
fn peer_path(msg: &zbus::Message) -> Option<OwnedObjectPath> {
    let body = msg.body();
    if let Ok((path,)) = body.deserialize::<(OwnedObjectPath,)>() {
        return Some(path);
    }
    let s: Structure = body.deserialize().ok()?;
    OwnedObjectPath::try_from(s.fields().first()?.try_clone().ok()?).ok()
}

async fn wait_deactivated(active: &Proxy<'static>) {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match active.get_property::<u32>("State").await {
            Ok(DEACTIVATED) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

struct Phone {
    name: String,
    mac: String,
    rtsp_port: u16,
}

impl Phone {
    async fn read(conn: &Connection, path: &OwnedObjectPath) -> Result<Self> {
        let peer: Proxy<'static> = Proxy::new(conn, WPAS, path.clone(), WPAS_PEER).await?;
        let mac: Vec<u8> = peer.get_property("DeviceAddress").await.context("DeviceAddress")?;
        let name: String = peer.get_property("DeviceName").await.unwrap_or_default();
        let ies: Vec<u8> = peer.get_property("IEs").await.unwrap_or_default();
        Ok(Self {
            name: if name.is_empty() { "Phone".into() } else { name },
            mac: mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"),
            rtsp_port: rtsp_port(&ies).unwrap_or(DEFAULT_RTSP_PORT),
        })
    }
}

/// The session management control port from WFD Device Information (subelement 0).
fn rtsp_port(subelements: &[u8]) -> Option<u16> {
    let mut rest = subelements;
    while rest.len() >= 3 {
        let id = rest[0];
        let len = u16::from_be_bytes([rest[1], rest[2]]) as usize;
        let body = rest.get(3..3 + len)?;
        if id == 0 && len >= 4 {
            let port = u16::from_be_bytes([body[2], body[3]]);
            return (port != 0).then_some(port);
        }
        rest = &rest[3 + len..];
    }
    None
}

async fn nm_p2p_device(conn: &Connection) -> Result<OwnedObjectPath> {
    let nm: Proxy<'static> = Proxy::new(conn, NM, NM_PATH, NM)
        .await
        .context("NetworkManager is needed for phones")?;
    let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).await.context("NetworkManager GetDevices")?;
    for path in devices {
        let d: Proxy<'static> = Proxy::new(conn, NM, path.clone(), NM_DEVICE).await?;
        if d.get_property::<u32>("DeviceType").await.ok() == Some(DEVICE_TYPE_WIFI_P2P) {
            return Ok(path);
        }
    }
    bail!("NetworkManager has no Wi-Fi Direct device (Wi-Fi off, or the adapter lacks P2P)")
}

async fn start_find(p2p: &Proxy<'static>) {
    let options: HashMap<&str, Value> = HashMap::from([("timeout", Value::from(600i32))]);
    if let Err(e) = p2p.call_method("StartFind", &(options,)).await {
        debug!(%e, "NetworkManager StartFind");
    }
}

async fn nm_peer(conn: &Connection, p2p: &Proxy<'static>, mac: &str) -> Result<Option<OwnedObjectPath>> {
    let peers: Vec<OwnedObjectPath> = p2p.get_property("Peers").await?;
    for path in peers {
        let peer: Proxy<'static> = Proxy::new(conn, NM, path.clone(), NM_P2P_PEER).await?;
        let hw: String = peer.get_property("HwAddress").await.unwrap_or_default();
        if hw.eq_ignore_ascii_case(mac) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

async fn connect(
    conn: &Connection,
    device: &OwnedObjectPath,
    p2p: &Proxy<'static>,
    wfd_ies: &[u8],
    phone: &Phone,
    kept: &ActivePhone,
) -> Result<Proxy<'static>> {
    // The phone is searching right now, so NetworkManager sees it within a few seconds.
    let mut peer = nm_peer(conn, p2p, &phone.mac).await?;
    if peer.is_none() {
        start_find(p2p).await;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            peer = nm_peer(conn, p2p, &phone.mac).await?;
            if peer.is_some() {
                break;
            }
        }
    }
    let peer = peer.ok_or_else(|| anyhow!("NetworkManager doesn't see {} ({})", phone.name, phone.mac))?;
    debug!(peer = peer.as_str(), "NetworkManager peer found");

    let mut settings: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
    settings.insert(
        "connection",
        HashMap::from([
            ("id", Value::from(format!("LumaCast: {}", phone.name))),
            ("type", Value::from("wifi-p2p")),
            ("autoconnect", Value::from(false)),
            // Owned by this user: desktop users may add their own connections without a
            // password, while system-wide ones need an administrator on many distributions.
            ("permissions", Value::from(owner_permissions())),
        ]),
    );
    settings.insert(
        "wifi-p2p",
        HashMap::from([("peer", Value::from(phone.mac.as_str())), ("wfd-ies", Value::from(wfd_ies.to_vec()))]),
    );
    settings.insert("ipv4", stay_online_ipv4());
    settings.insert("ipv6", HashMap::from([("method", Value::from("ignore"))]));
    let options: HashMap<&str, Value> = HashMap::from([("persist", Value::from("volatile"))]);

    // Subscribed before activating, so the signal can't be missed.
    let mut started = crate::p2p_dbus::signal_stream(conn, "GroupStarted").await?;
    let nm: Proxy<'static> = Proxy::new(conn, NM, NM_PATH, NM).await?;
    let (_settings_path, active, _result): (OwnedObjectPath, OwnedObjectPath, HashMap<String, OwnedValue>) = nm
        .call("AddAndActivateConnection2", &(settings, device, &peer, options))
        .await
        .context("NetworkManager refused the Wi-Fi Direct connection")?;
    *kept.lock().unwrap() = Some(active.clone());
    info!(name = %phone.name, "forming the Wi-Fi Direct group");

    let result = hand_over(conn, device, active, &mut started, phone).await;
    if result.is_err() {
        // Don't leave a half-made group behind: the adapter supports only one.
        disconnect(conn, kept).await;
    }
    result
}

/// Waits for the group, finds the phone's address and gives it to the engine.
async fn hand_over(
    conn: &Connection,
    device: &OwnedObjectPath,
    active: OwnedObjectPath,
    started: &mut zbus::MessageStream,
    phone: &Phone,
) -> Result<Proxy<'static>> {
    let active: Proxy<'static> = Proxy::new(conn, NM, active, NM_ACTIVE).await?;
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut last = u32::MAX;
    loop {
        let state = active.get_property::<u32>("State").await;
        if let Ok(s) = state {
            if s != last {
                debug!(state = s, "Wi-Fi Direct connection state");
                last = s;
            }
        }
        match state {
            Ok(ACTIVATED) => break,
            Ok(DEACTIVATED) | Err(_) => bail!("the Wi-Fi Direct group didn't form ({})", device_reason(conn, device).await),
            Ok(_) if Instant::now() > deadline => bail!("timed out forming the Wi-Fi Direct group ({})", device_reason(conn, device).await),
            Ok(_) => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }

    let devices: Vec<OwnedObjectPath> = active.get_property("Devices").await?;
    let dev_path = devices.first().cloned().unwrap_or_else(|| device.clone());
    let dev: Proxy<'static> = Proxy::new(conn, NM, dev_path, NM_DEVICE).await?;
    let iface: String = dev.get_property("IpInterface").await.unwrap_or_default();
    let ip = match group_owner_address(started).await {
        Some(ip) => ip,
        None => phone_address(conn, &dev, &iface).await?,
    };
    info!(name = %phone.name, %ip, %iface, "Wi-Fi Direct group up");

    let src = DirectSource { name: phone.name.clone(), rtsp: SocketAddr::new(IpAddr::V4(ip), phone.rtsp_port) };
    if !discovery::direct_source(src) {
        bail!("the receiver isn't running");
    }
    Ok(active)
}

/// IPv4 for the group with the phone. When the phone owns the group it may offer itself as
/// router and DNS server; a high route metric and ignoring its DNS keep this PC's internet on
/// its LAN or Wi-Fi. The gateway stays visible, because `phone_address` reads it.
fn stay_online_ipv4() -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("method", Value::from("auto")),
        ("route-metric", Value::from(P2P_ROUTE_METRIC)),
        ("ignore-auto-dns", Value::from(true)),
    ])
}

/// `connection.permissions` for the current user (empty, meaning system-wide, if unknown).
fn owner_permissions() -> Vec<String> {
    crate::linux_setup::current_user().map(|u| vec![format!("user:{u}")]).unwrap_or_default()
}

/// NetworkManager's reason code for the P2P device's last state change, for the log.
async fn device_reason(conn: &Connection, device: &OwnedObjectPath) -> String {
    let Ok(dev) = Proxy::new(conn, NM, device.clone(), NM_DEVICE).await else {
        return "no reason given".into();
    };
    match dev.get_property::<(u32, u32)>("StateReason").await {
        // See NMDeviceStateReason, e.g. 39 = peer not found, 11 = supplicant timeout.
        Ok((state, reason)) => format!("device state {state}, NetworkManager reason {reason}"),
        Err(_) => "no reason given".into(),
    }
}

/// The phone's address when it owns the group and assigned ours while joining (Android does).
/// There is no DHCP then, so NetworkManager knows no gateway and nothing is in the ARP table.
async fn group_owner_address(started: &mut zbus::MessageStream) -> Option<Ipv4Addr> {
    let msg = tokio::time::timeout(Duration::from_secs(1), started.next()).await.ok()??.ok()?;
    let body = msg.body();
    let props: HashMap<String, OwnedValue> = body.deserialize().ok()?;
    let ip = go_address(&props);
    debug!(?ip, "group owner address from wpa_supplicant");
    ip
}

/// `IpAddrGo` of wpa_supplicant's GroupStarted signal, if we joined as a client.
fn go_address(props: &HashMap<String, OwnedValue>) -> Option<Ipv4Addr> {
    let role = String::try_from(props.get("role")?.try_clone().ok()?).ok()?;
    if role != "client" {
        return None;
    }
    let bytes = Vec::<u8>::try_from(props.get("IpAddrGo")?.try_clone().ok()?).ok()?;
    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?);
    (!ip.is_unspecified()).then_some(ip)
}

/// The phone's IPv4 address: the gateway when the phone owns the group, otherwise the
/// neighbour that got an address from NetworkManager's DHCP server.
async fn phone_address(conn: &Connection, dev: &Proxy<'static>, iface: &str) -> Result<Ipv4Addr> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(path) = dev.get_property::<OwnedObjectPath>("Ip4Config").await {
            if path.as_str() != "/" {
                let ip4: Proxy<'static> = Proxy::new(conn, NM, path, NM_IP4).await?;
                let gateway: String = ip4.get_property("Gateway").await.unwrap_or_default();
                if let Ok(ip) = gateway.parse() {
                    return Ok(ip);
                }
            }
        }
        if let Some(ip) = arp_neighbour(iface) {
            return Ok(ip);
        }
        if Instant::now() > deadline {
            bail!("the phone joined but got no address on {iface}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// First complete ARP entry on `iface` (`/proc/net/arp`: IP, type, flags, MAC, mask, device).
fn arp_neighbour(iface: &str) -> Option<Ipv4Addr> {
    let table = std::fs::read_to_string("/proc/net/arp").ok()?;
    parse_arp(&table, iface)
}

fn parse_arp(table: &str, iface: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        (f.len() >= 6 && f[5] == iface && f[2] != "0x0").then(|| f[0].parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtsp_port_from_device_info() {
        // Device information: type source, port 7236 (0x1C44), throughput 50.
        let ies = [0x00, 0x00, 0x06, 0x00, 0x10, 0x1C, 0x44, 0x00, 0x32];
        assert_eq!(rtsp_port(&ies), Some(7236));
        let other_first = [0x06, 0x00, 0x01, 0xAA, 0x00, 0x00, 0x06, 0x00, 0x10, 0x1F, 0x90, 0x00, 0x32];
        assert_eq!(rtsp_port(&other_first), Some(8080));
        assert_eq!(rtsp_port(&[]), None);
    }

    #[test]
    fn group_never_outranks_the_normal_network() {
        let ipv4 = stay_online_ipv4();
        assert_eq!(ipv4["route-metric"], Value::from(30000i64));
        assert_eq!(ipv4["ignore-auto-dns"], Value::from(true));
    }

    #[test]
    fn phone_address_from_group_started() {
        let props = |role: &str, go: Vec<u8>| {
            HashMap::from([
                ("role".to_owned(), Value::from(role).try_to_owned().unwrap()),
                ("IpAddrGo".to_owned(), Value::from(go).try_to_owned().unwrap()),
            ])
        };
        assert_eq!(go_address(&props("client", vec![192, 168, 49, 1])), Some(Ipv4Addr::new(192, 168, 49, 1)));
        assert_eq!(go_address(&props("GO", vec![192, 168, 49, 1])), None);
        assert_eq!(go_address(&props("client", vec![0, 0, 0, 0])), None);
        assert_eq!(go_address(&HashMap::new()), None);
    }

    #[test]
    fn arp_entry_on_group_interface() {
        let table = "IP address       HW type     Flags       HW address            Mask     Device\n\
                     192.168.1.1      0x1         0x2         02:00:00:00:00:01     *        wlan0\n\
                     10.42.0.55       0x1         0x0         00:00:00:00:00:00     *        p2p-wlan0-0\n\
                     10.42.0.60       0x1         0x2         02:00:00:00:00:02     *        p2p-wlan0-0\n";
        assert_eq!(parse_arp(table, "p2p-wlan0-0"), Some(Ipv4Addr::new(10, 42, 0, 60)));
        assert_eq!(parse_arp(table, "p2p-wlan0-1"), None);
    }
}
