//! What this device's Wi-Fi hardware can do, for the settings screen.
//!
//! Linux asks NetworkManager (bands, Wi-Fi Direct) and the kernel (generation). Windows asks
//! its WLAN service and Miracast receiver. Android asks `WifiManager` (in the app's
//! android.rs). `None` means the system didn't say.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WifiHardware {
    pub ghz5: Option<bool>,
    pub ghz6: Option<bool>,
    /// Wi-Fi Direct, which phones and Win + K need to find the receiver.
    pub wifi_direct: Option<bool>,
    /// Newest Wi-Fi generation: 4, 5, 6 or 7.
    pub generation: Option<u8>,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::WifiHardware;
    use anyhow::{bail, Result};
    use zbus::zvariant::OwnedObjectPath;
    use zbus::{Connection, Proxy};

    const NM: &str = "org.freedesktop.NetworkManager";
    const TYPE_WIFI: u32 = 2;
    const TYPE_WIFI_P2P: u32 = 30;
    // NM80211DeviceWifiCapabilities.
    const FREQ_VALID: u32 = 0x100;
    const FREQ_5GHZ: u32 = 0x400;
    const FREQ_6GHZ: u32 = 0x800;

    /// 5 and 6 GHz support from NetworkManager's capability bits.
    pub(super) fn bands(capabilities: u32) -> (Option<bool>, Option<bool>) {
        if capabilities & FREQ_VALID == 0 {
            return (None, None);
        }
        (Some(capabilities & FREQ_5GHZ != 0), Some(capabilities & FREQ_6GHZ != 0))
    }

    /// Reads the first Wi-Fi adapter. Fails without NetworkManager or a Wi-Fi adapter.
    pub async fn detect() -> Result<WifiHardware> {
        let conn = Connection::system().await?;
        let nm = Proxy::new(&conn, NM, "/org/freedesktop/NetworkManager", NM).await?;
        let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).await?;
        let mut adapter = None;
        let mut wifi_direct = false;
        for path in devices {
            let device = Proxy::new(&conn, NM, path.clone(), "org.freedesktop.NetworkManager.Device").await?;
            match device.get_property::<u32>("DeviceType").await {
                Ok(TYPE_WIFI) if adapter.is_none() => adapter = Some(path),
                Ok(TYPE_WIFI_P2P) => wifi_direct = true,
                _ => {}
            }
        }
        let Some(adapter) = adapter else { bail!("no Wi-Fi adapter") };
        let wireless = Proxy::new(&conn, NM, adapter, "org.freedesktop.NetworkManager.Device.Wireless").await?;
        let (ghz5, ghz6) = bands(wireless.get_property("WirelessCapabilities").await?);
        // NetworkManager hides the Wi-Fi Direct device while Wi-Fi is off, so absent isn't a no then.
        let on: bool = nm.get_property("WirelessEnabled").await.unwrap_or(false);
        Ok(WifiHardware {
            ghz5,
            ghz6,
            wifi_direct: if wifi_direct || on { Some(wifi_direct) } else { None },
            generation: super::nl80211::generation().ok().flatten(),
        })
    }
}

/// The newest Wi-Fi generation of any adapter, from the kernel's nl80211 (no rights needed).
#[cfg(target_os = "linux")]
mod nl80211 {
    use std::io::{Error, Result};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    const GENL_ID_CTRL: u16 = 0x10;
    const CTRL_CMD_GETFAMILY: u8 = 3;
    const CTRL_ATTR_FAMILY_ID: u16 = 1;
    const CTRL_ATTR_FAMILY_NAME: u16 = 2;
    const CMD_GET_WIPHY: u8 = 1;
    const ATTR_WIPHY_BANDS: u16 = 22;
    const ATTR_SPLIT_WIPHY_DUMP: u16 = 174;
    const BAND_HT_CAPA: u16 = 4;
    const BAND_VHT_CAPA: u16 = 8;
    const BAND_IFTYPE_DATA: u16 = 9;
    const IFTYPE_HE_CAP_MAC: u16 = 2;
    const IFTYPE_EHT_CAP_MAC: u16 = 8;

    /// Netlink attributes: 2-byte length (with this header), 2-byte type, data, padded to 4.
    pub(super) fn attributes(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
        std::iter::from_fn(move || {
            let len = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?) as usize;
            let kind = u16::from_ne_bytes(data.get(2..4)?.try_into().ok()?) & 0x3FFF;
            let body = data.get(4..len)?;
            data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
            Some((kind, body))
        })
    }

    pub(super) fn attribute(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut out = ((4 + body.len()) as u16).to_ne_bytes().to_vec();
        out.extend_from_slice(&kind.to_ne_bytes());
        out.extend_from_slice(body);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    }

    /// The newest generation in one wiphy message's attributes.
    pub(super) fn newest(message: &[u8]) -> Option<u8> {
        let mut best = None;
        for (_, bands) in attributes(message).filter(|(k, _)| *k == ATTR_WIPHY_BANDS) {
            for (kind, data) in attributes(bands).flat_map(|(_, band)| attributes(band)) {
                let found = match kind {
                    BAND_HT_CAPA => Some(4),
                    BAND_VHT_CAPA => Some(5),
                    BAND_IFTYPE_DATA => attributes(data)
                        .flat_map(|(_, iftype)| attributes(iftype))
                        .filter_map(|(k, _)| match k {
                            IFTYPE_HE_CAP_MAC => Some(6),
                            IFTYPE_EHT_CAP_MAC => Some(7),
                            _ => None,
                        })
                        .max(),
                    _ => None,
                };
                best = best.max(found);
            }
        }
        best
    }

    /// Sends one generic netlink request and hands every answer's attributes to `each`.
    fn request(fd: &OwnedFd, family: u16, dump: bool, command: u8, attrs: &[u8], mut each: impl FnMut(&[u8])) -> Result<()> {
        let flags: u16 = if dump { 0x301 } else { 0x1 };
        let mut msg = ((20 + attrs.len()) as u32).to_ne_bytes().to_vec();
        msg.extend_from_slice(&family.to_ne_bytes());
        msg.extend_from_slice(&flags.to_ne_bytes());
        msg.extend_from_slice(&[0; 8]);
        msg.extend_from_slice(&[command, 1, 0, 0]);
        msg.extend_from_slice(attrs);
        // SAFETY: valid socket and buffer.
        if unsafe { libc::send(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) } < 0 {
            return Err(Error::last_os_error());
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // SAFETY: as above; the socket has a receive timeout.
            let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                return Err(Error::last_os_error());
            }
            let mut rest = &buf[..n as usize];
            while rest.len() >= 16 {
                let len = u32::from_ne_bytes(rest[..4].try_into().unwrap()) as usize;
                let kind = u16::from_ne_bytes(rest[4..6].try_into().unwrap());
                let Some(message) = rest.get(..len).filter(|m| m.len() >= 16) else { break };
                match kind {
                    NLMSG_DONE => return Ok(()),
                    NLMSG_ERROR => {
                        let code = message.get(16..20).map_or(0, |b| i32::from_ne_bytes(b.try_into().unwrap()));
                        return if code == 0 { Ok(()) } else { Err(Error::from_raw_os_error(-code)) };
                    }
                    _ => each(message.get(20..).unwrap_or_default()),
                }
                rest = rest.get(len.next_multiple_of(4)..).unwrap_or_default();
            }
            if !dump {
                return Ok(());
            }
        }
    }

    pub fn generation() -> Result<Option<u8>> {
        // SAFETY: plain socket creation; the descriptor is owned from here on.
        let fd = unsafe {
            let raw = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_GENERIC);
            if raw < 0 {
                return Err(Error::last_os_error());
            }
            let timeout = libc::timeval { tv_sec: 2, tv_usec: 0 };
            libc::setsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&timeout as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as u32,
            );
            OwnedFd::from_raw_fd(raw)
        };
        let mut family = None;
        request(&fd, GENL_ID_CTRL, false, CTRL_CMD_GETFAMILY, &attribute(CTRL_ATTR_FAMILY_NAME, b"nl80211\0"), |m| {
            family = attributes(m)
                .find(|(k, _)| *k == CTRL_ATTR_FAMILY_ID)
                .and_then(|(_, b)| Some(u16::from_ne_bytes(b.get(..2)?.try_into().ok()?)));
        })?;
        let Some(family) = family else { return Ok(None) };
        let mut best = None;
        request(&fd, family, true, CMD_GET_WIPHY, &attribute(ATTR_SPLIT_WIPHY_DUMP, &[]), |m| best = best.max(newest(m)))?;
        Ok(best)
    }
}

#[cfg(target_os = "linux")]
pub use linux::detect;

/// What Windows' WLAN service says, as (5 GHz, 6 GHz, generation). `phys` are DOT11_PHY_TYPE
/// values; `drivers` is the output of `netsh wlan show drivers`, whose band list is the only
/// place Windows names 6 GHz.
#[cfg(any(windows, test))]
fn windows_bands(phys: &[i32], drivers: &str) -> (Option<bool>, Option<bool>, Option<u8>) {
    const OFDM_11A: i32 = 4;
    const HT: i32 = 7;
    const VHT: i32 = 8;
    const HE: i32 = 10;
    const EHT: i32 = 11;
    let listed = |band: &str| drivers.lines().any(|l| l.trim().replace(' ', "").starts_with(band));
    let has_list = listed("2.4GHz") || listed("5GHz");
    let generation = [(EHT, 7), (HE, 6), (VHT, 5), (HT, 4)].into_iter().find(|(p, _)| phys.contains(p)).map(|(_, g)| g);
    let ghz5 = if has_list {
        Some(listed("5GHz"))
    } else if phys.is_empty() {
        None
    } else {
        Some(phys.contains(&OFDM_11A) || phys.contains(&VHT))
    };
    let ghz6 = if has_list {
        Some(listed("6GHz"))
    } else {
        // 6 GHz needs Wi-Fi 6 or newer, but not every such adapter has it.
        generation.filter(|g| *g < 6).map(|_| false)
    };
    (ghz5, ghz6, generation)
}

/// Blocks for a moment; call it off the UI thread.
#[cfg(windows)]
pub fn detect() -> anyhow::Result<WifiHardware> {
    use std::os::windows::process::CommandExt;
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Devices::WiFiDirect::WiFiDirectDevice;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::WiFi::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut phys = Vec::new();
    // SAFETY: the lists come from the WLAN service, are only read within their stated
    // lengths and are freed once; the handle is closed at the end.
    unsafe {
        let (mut version, mut handle) = (0, HANDLE::default());
        let rc = WlanOpenHandle(2, None, &mut version, &mut handle);
        anyhow::ensure!(rc == 0, "Windows' WLAN service isn't available ({rc})");
        let mut list = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut list) == 0 && !list.is_null() {
            let first = (&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
            if (*list).dwNumberOfItems > 0 {
                let mut capability = std::ptr::null_mut();
                let guid = (*first).InterfaceGuid;
                if WlanGetInterfaceCapability(handle, &guid, None, &mut capability) == 0 && !capability.is_null() {
                    let c = &*capability;
                    phys = c.dot11PhyTypes.iter().take(c.dwNumberOfSupportedPhys as usize).map(|p| p.0).collect();
                    WlanFreeMemory(capability.cast());
                }
            }
            WlanFreeMemory(list.cast());
        }
        WlanCloseHandle(handle, None);
    }
    anyhow::ensure!(!phys.is_empty(), "no Wi-Fi adapter");
    let drivers = std::process::Command::new("netsh")
        .args(["wlan", "show", "drivers"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let (ghz5, ghz6, generation) = windows_bands(&phys, &drivers);

    // SAFETY: COM for this thread, balanced below.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Wi-Fi Direct: whether Windows lists a Wi-Fi Direct adapter (no Wireless Display app needed).
    let found = WiFiDirectDevice::GetDeviceSelector()
        .and_then(|selector| DeviceInformation::FindAllAsyncAqsFilter(&selector))
        .and_then(|op| op.get())
        .and_then(|list| list.Size());
    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    let wifi_direct = found.ok().map(|n| n > 0);
    Ok(WifiHardware { ghz5, ghz6, wifi_direct, generation })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux::bands;
    use super::nl80211::{attribute, newest};
    use super::windows_bands;

    #[test]
    fn generation_from_nl80211_attributes() {
        let wiphy = |band: Vec<u8>| attribute(22, &attribute(0, &band));
        assert_eq!(newest(&wiphy(attribute(4, &[0, 0]))), Some(4));
        assert_eq!(newest(&wiphy([attribute(4, &[0, 0]), attribute(8, &[0; 4])].concat())), Some(5));
        let iftype = |k: u16| attribute(9, &attribute(0, &[attribute(2, &[0; 6]), attribute(k, &[0; 2])].concat()));
        assert_eq!(newest(&wiphy(iftype(3))), Some(6));
        assert_eq!(newest(&wiphy(iftype(8))), Some(7));
        assert_eq!(newest(&attribute(1, &[0; 4])), None);
        assert_eq!(newest(&[9, 0, 22]), None, "cut short");
    }

    #[test]
    fn windows_bands_from_radio_types_and_band_list() {
        // 802.11b/g/n only.
        assert_eq!(windows_bands(&[5, 6, 7], ""), (Some(false), Some(false), Some(4)));
        // Wi-Fi 5 laptop.
        assert_eq!(windows_bands(&[5, 4, 6, 7, 8], ""), (Some(true), Some(false), Some(5)));
        // Wi-Fi 6 without a band list: 6 GHz stays open.
        assert_eq!(windows_bands(&[5, 4, 6, 7, 8, 10], "Radio types supported : 802.11ax"), (Some(true), None, Some(6)));
        let list = "    Number of supported bands : 2\r\n    2.4 GHz [ 0 MHz ]\r\n    5 GHz [ 0 MHz ]\r\n";
        assert_eq!(windows_bands(&[4, 7, 8, 10], list), (Some(true), Some(false), Some(6)));
        assert_eq!(windows_bands(&[4, 8, 11], &format!("{list}    6 GHz [ 0 MHz ]")), (Some(true), Some(true), Some(7)));
        assert_eq!(windows_bands(&[], ""), (None, None, None));
    }

    /// Prints this PC's adapter: cargo test -p lumacast-receiver -- --ignored --nocapture hardware
    #[tokio::test]
    #[ignore = "needs a Wi-Fi adapter"]
    async fn hardware_of_this_pc() {
        println!("{:?}", super::nl80211::generation());
        println!("{:?}", super::detect().await);
    }

    #[test]
    fn bands_from_networkmanager_bits() {
        assert_eq!(bands(12287), (Some(true), Some(true)), "Intel BE200");
        assert_eq!(bands(0x100 | 0x200 | 0x400), (Some(true), Some(false)));
        assert_eq!(bands(0x100 | 0x200), (Some(false), Some(false)), "2.4 GHz only");
        assert_eq!(bands(0xFF), (None, None), "the driver didn't say");
    }
}
