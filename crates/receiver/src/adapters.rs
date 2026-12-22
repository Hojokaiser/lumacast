//! The device's Wi-Fi and LAN adapters (chip, driver, connection), for the settings screen.
//!
//! Linux reads sysfs and the PCI/USB name lists that come with the Flatpak runtime. Windows
//! asks IP Helper and the driver's registry entry. Android's part is in the app's android.rs.

use std::net::Ipv4Addr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    WiFi,
    Lan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub kind: AdapterKind,
    /// The chip or adapter, e.g. "Intel BE200 320MHz".
    pub name: String,
    /// The system's name for the connection, which tells equal chips apart: "enp3s0", "Ethernet 2".
    pub interface: String,
    pub driver: Option<String>,
    pub connected: bool,
    /// Speed of the connection right now.
    pub mbps: Option<u64>,
    /// Fastest LAN speed the chip can do (Linux only).
    pub max_mbps: Option<u64>,
    pub address: Option<Ipv4Addr>,
}

/// Physical adapters, Wi-Fi first. Reads files or asks the system, so call it off the UI thread.
#[cfg(any(target_os = "linux", windows))]
pub fn list() -> Vec<Adapter> {
    let mut adapters = system::list();
    adapters.sort_by_key(|a| (a.kind == AdapterKind::Lan, !a.connected, a.interface.clone()));
    adapters
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Adapter, AdapterKind};
    use std::collections::HashSet;
    use std::fs::{canonicalize, read_to_string};
    use std::path::Path;

    const NAME_LISTS: [&str; 2] = ["/usr/share/hwdata", "/usr/share/misc"];

    fn line(path: &Path) -> Option<String> {
        let text = read_to_string(path).ok()?.trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// "Intel Corporation" -> "Intel".
    pub(super) fn short_vendor(vendor: &str) -> String {
        let mut name = vendor.split([',', '[']).next().unwrap_or(vendor).trim();
        for suffix in [" and subsidiaries", " Corporation", " Corp.", " Elec.", " Inc.", " Co.", " Technology", " Semiconductor"] {
            name = name.strip_suffix(suffix).unwrap_or(name);
        }
        name.trim().to_owned()
    }

    /// Looks an adapter up in pci.ids or usb.ids: vendor lines start in the first column, device
    /// lines after one tab, PCI subsystem lines after two.
    pub(super) fn lookup(ids: &str, vendor: &str, device: &str, subsystem: Option<(&str, &str)>) -> Option<String> {
        let entry = |line: &str, id: &str| line.strip_prefix(id).and_then(|r| r.strip_prefix("  ")).map(|n| n.trim().to_owned());
        let mut lines = ids.lines().filter(|l| !l.starts_with('#') && !l.is_empty());
        let maker = short_vendor(&lines.find_map(|l| entry(l, vendor))?);
        let mut lines = lines.take_while(|l| l.starts_with('\t'));
        let Some(mut name) = lines.find_map(|l| entry(l.strip_prefix('\t')?, device)) else {
            return Some(format!("{maker} {vendor}:{device}"));
        };
        if let Some((v, d)) = subsystem {
            let wanted = format!("{v} {d}");
            let exact = lines.take_while(|l| l.starts_with("\t\t")).find_map(|l| entry(&l[2..], &wanted));
            if let Some(exact) = exact {
                // Drop the code name: "BE200 320MHz [Gale Peak]".
                name = exact.split(" [").next().unwrap_or(&exact).to_owned();
            }
        }
        Some(format!("{maker} {name}"))
    }

    fn from_list(file: &str, vendor: &str, device: &str, subsystem: Option<(&str, &str)>) -> Option<String> {
        NAME_LISTS.iter().find_map(|dir| {
            let ids = std::fs::read(Path::new(dir).join(file)).ok()?;
            lookup(&String::from_utf8_lossy(&ids), vendor, device, subsystem)
        })
    }

    /// Makers of Wi-Fi chips on SDIO (tablets, boards like the Raspberry Pi); no list names the chips.
    const SDIO_MAKERS: [(&str, &str); 6] = [
        ("02d0", "Broadcom"),
        ("04b4", "Cypress"),
        ("024c", "Realtek"),
        ("037a", "MediaTek"),
        ("0271", "Qualcomm Atheros"),
        ("02df", "Marvell"),
    ];

    /// The chip's name, whatever its maker and however it's attached. `bus` is the kernel's name
    /// for that. `None` for parts built into a board's main chip, which carry no ids.
    pub(super) fn name(device: &Path, bus: &str) -> Option<String> {
        let hex = |file: &str| line(&device.join(file)).map(|v| v.trim_start_matches("0x").to_lowercase());
        match bus {
            "pci" => {
                let (v, d) = (hex("vendor")?, hex("device")?);
                // Only the chip maker's own subsystem entry is more exact; a laptop maker's would hide the chip.
                let sub = hex("subsystem_vendor").filter(|s| *s == v).zip(hex("subsystem_device"));
                let sub = sub.as_ref().map(|(v, d)| (v.as_str(), d.as_str()));
                Some(from_list("pci.ids", &v, &d, sub).unwrap_or(format!("PCI {v}:{d}")))
            }
            "usb" => {
                // The network interface belongs to a function of the USB device above it.
                let usb = device.parent()?;
                let (v, d) = (line(&usb.join("idVendor"))?, line(&usb.join("idProduct"))?);
                Some(match (line(&usb.join("manufacturer")), line(&usb.join("product"))) {
                    (Some(maker), Some(product)) => format!("{} {product} (USB)", short_vendor(&maker)),
                    _ => from_list("usb.ids", &v, &d, None).map_or(format!("USB {v}:{d}"), |n| format!("{n} (USB)")),
                })
            }
            "sdio" => {
                let (v, d) = (hex("vendor")?, hex("device")?);
                let maker = SDIO_MAKERS.iter().find(|(id, _)| *id == v).map_or("SDIO", |(_, maker)| maker);
                Some(format!("{maker} {v}:{d}"))
            }
            _ => None,
        }
    }

    pub fn list() -> Vec<Adapter> {
        let addresses = if_addrs::get_if_addrs().unwrap_or_default();
        let mut interfaces: Vec<_> = std::fs::read_dir("/sys/class/net").into_iter().flatten().flatten().map(|e| e.path()).collect();
        // Wi-Fi Direct groups ("p2p-wlan0-0") are extra interfaces of the same chip: the main one
        // must come first, so the chip is shown with its real connection.
        let p2p = |p: &std::path::PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("p2p-"));
        interfaces.sort_by_key(|p| (p2p(p), p.clone()));
        let mut seen_wifi = HashSet::new();
        let mut found = Vec::new();
        for path in interfaces {
            // Bridges, VPNs and other virtual interfaces have no device.
            let Ok(device) = canonicalize(path.join("device")) else { continue };
            let wifi = path.join("phy80211").exists() || path.join("wireless").exists();
            // ARPHRD_ETHER; mobile modems aren't LAN.
            let mobile = read_to_string(path.join("uevent")).is_ok_and(|u| u.contains("DEVTYPE=wwan"));
            if line(&path.join("type")).as_deref() != Some("1") || mobile {
                continue;
            }
            // A Wi-Fi Direct group is a second interface of the same chip.
            if wifi && !seen_wifi.insert(device.clone()) {
                continue;
            }
            let bus = canonicalize(device.join("subsystem")).ok().and_then(|b| Some(b.file_name()?.to_string_lossy().into_owned()));
            let bus = bus.unwrap_or_default();
            let driver = canonicalize(device.join("driver")).ok().and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned()));
            let interface = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let connected = line(&path.join("carrier")).as_deref() == Some("1");
            found.push(Adapter {
                kind: if wifi { AdapterKind::WiFi } else { AdapterKind::Lan },
                name: name(&device, &bus).unwrap_or_else(|| if wifi { "Built-in Wi-Fi".into() } else { "Built-in Ethernet".into() }),
                driver,
                connected,
                max_mbps: if wifi { None } else { super::ethtool::max_mbps(&interface) },
                mbps: if wifi {
                    crate::wifi_link::link_mbps(&interface).filter(|_| connected)
                } else {
                    line(&path.join("speed")).and_then(|s| s.parse().ok()).filter(|s| connected && *s > 0)
                },
                address: addresses.iter().filter(|a| a.name == interface).find_map(|a| match a.ip() {
                    std::net::IpAddr::V4(ip) => Some(ip),
                    _ => None,
                }),
                interface,
            });
        }
        found
    }
}

/// What speeds a LAN chip supports, also without a cable (ethtool's ETHTOOL_GLINKSETTINGS, which
/// needs no rights).
#[cfg(target_os = "linux")]
mod ethtool {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const SIOCETHTOOL: u32 = 0x8946;
    const ETHTOOL_GLINKSETTINGS: u32 = 0x4C;
    /// Offset of link_mode_masks_nwords, and of the masks, in struct ethtool_link_settings.
    const NWORDS: usize = 15;
    const MASKS: usize = 48;
    /// ETHTOOL_LINK_MODE_*_BIT numbers by speed, fastest first.
    const SPEEDS: [(u64, &[usize]); 8] = [
        (40000, &[23, 24, 25, 26]),
        (25000, &[31, 32, 33]),
        (10000, &[12, 18, 19, 20, 42, 43, 44, 45, 46]),
        (5000, &[48]),
        (2500, &[15, 47]),
        (1000, &[4, 5, 17, 41]),
        (100, &[2, 3]),
        (10, &[0, 1]),
    ];

    /// `supported` is the bit mask of link modes, in 32-bit words.
    pub(super) fn fastest(supported: &[u32]) -> Option<u64> {
        let has = |bit: &usize| supported.get(bit / 32).is_some_and(|w| w & (1 << (bit % 32)) != 0);
        SPEEDS.iter().find(|(_, bits)| bits.iter().any(has)).map(|(speed, _)| *speed)
    }

    pub fn max_mbps(interface: &str) -> Option<u64> {
        // SAFETY: plain socket creation; the descriptor is owned from here on.
        let fd = unsafe {
            let raw = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            if raw < 0 {
                return None;
            }
            OwnedFd::from_raw_fd(raw)
        };
        // The header and three masks of at most 127 words each.
        let mut data = [0u32; (MASKS + 3 * 127 * 4) / 4];
        let mut ask = |words: u8| -> Option<(i8, Vec<u32>)> {
            data.fill(0);
            data[0] = ETHTOOL_GLINKSETTINGS;
            data[NWORDS / 4] = u32::from_ne_bytes([0, 0, 0, words]);
            // SAFETY: zeroed ifreq; the kernel writes at most the header and 3 * `words` words.
            let rc = unsafe {
                let mut request: libc::ifreq = std::mem::zeroed();
                for (to, from) in request.ifr_name.iter_mut().zip(interface.bytes().take(libc::IFNAMSIZ - 1)) {
                    *to = from as libc::c_char;
                }
                request.ifr_ifru.ifru_data = data.as_mut_ptr().cast();
                libc::ioctl(fd.as_raw_fd(), SIOCETHTOOL as _, &mut request)
            };
            let answered = data[NWORDS / 4].to_ne_bytes()[NWORDS % 4] as i8;
            (rc == 0).then(|| (answered, data[MASKS / 4..][..words as usize].to_vec()))
        };
        // The first call only tells how many words the kernel uses, as a negative number.
        let (words, _) = ask(0)?;
        let (_, supported) = ask(words.checked_neg().filter(|w| *w > 0)? as u8)?;
        fastest(&supported)
    }
}

#[cfg(windows)]
mod system {
    use super::{Adapter, AdapterKind};
    use windows::core::{w, GUID, HSTRING};
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

    const IF_TYPE_ETHERNET: u32 = 6;
    const IF_TYPE_WIFI: u32 = 71;
    const MEDIUM_BLUETOOTH: i32 = 10;
    /// Bit 0 of InterfaceAndOperStatusFlags: a real adapter, not a filter, VPN or virtual switch.
    const HARDWARE_INTERFACE: u8 = 1;
    const CONNECTED: i32 = 1;

    fn text(wide: &[u16]) -> String {
        let end = wide.iter().position(|c| *c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end])
    }

    fn registry(key: &HSTRING, value: windows::core::PCWSTR) -> Option<String> {
        let mut buf = [0u16; 256];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: `size` is the buffer's size in bytes.
        let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
        rc.is_ok().then(|| text(&buf))
    }

    /// The driver's version, from the network class entry that belongs to the adapter.
    fn driver(id: &GUID) -> Option<String> {
        let wanted = format!("{{{id:?}}}");
        (0..200).find_map(|n| {
            let key = HSTRING::from(format!(r"SYSTEM\CurrentControlSet\Control\Class\{{4d36e972-e325-11ce-bfc1-08002be10318}}\{n:04}"));
            if !registry(&key, w!("NetCfgInstanceId"))?.eq_ignore_ascii_case(&wanted) {
                return None;
            }
            registry(&key, w!("DriverVersion"))
        })
    }

    pub fn list() -> Vec<Adapter> {
        let addresses = if_addrs::get_if_addrs().unwrap_or_default();
        let mut table = std::ptr::null_mut();
        // SAFETY: the table is read within its stated length and freed once.
        let rows: Vec<MIB_IF_ROW2> = unsafe {
            if GetIfTable2(&mut table).is_err() || table.is_null() {
                return Vec::new();
            }
            let first = (&raw const (*table).Table).cast::<MIB_IF_ROW2>();
            let rows = std::slice::from_raw_parts(first, (*table).NumEntries as usize).to_vec();
            FreeMibTable(table.cast());
            rows
        };
        rows.iter()
            .filter(|r| r.InterfaceAndOperStatusFlags._bitfield & HARDWARE_INTERFACE != 0 && r.PhysicalMediumType.0 != MEDIUM_BLUETOOTH)
            .filter_map(|r| {
                let kind = match r.Type {
                    IF_TYPE_WIFI => AdapterKind::WiFi,
                    IF_TYPE_ETHERNET => AdapterKind::Lan,
                    _ => return None,
                };
                let connected = r.MediaConnectState.0 == CONNECTED;
                Some(Adapter {
                    kind,
                    name: text(&r.Description).replace("(R)", "").replace("(TM)", ""),
                    interface: text(&r.Alias),
                    driver: driver(&r.InterfaceGuid),
                    connected,
                    max_mbps: None,
                    mbps: Some(r.TransmitLinkSpeed / 1_000_000).filter(|s| connected && *s > 0 && *s < 1_000_000),
                    address: addresses.iter().filter(|a| a.index == Some(r.InterfaceIndex)).find_map(|a| match a.ip() {
                        std::net::IpAddr::V4(ip) => Some(ip),
                        _ => None,
                    }),
                })
            })
            .collect()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::system::{lookup, name, short_vendor};

    const IDS: &str = "# comment\n10ec  Realtek Semiconductor Co., Ltd.\n\t8168  RTL8111 Gigabit\n8086  Intel Corporation\n\t153b  Ethernet Connection I217-V\n\t272b  Wi-Fi 7 AX1775*\n\t\t8086 00f0  BE200 320MHz [Gale Peak]\n\t\t8086 02f4  BE202 160MHz\n\t2730  Other\n\t\t8086 00ff  Wrong\n";

    #[test]
    fn names_from_the_pci_list() {
        assert_eq!(lookup(IDS, "8086", "153b", Some(("1462", "7816"))).unwrap(), "Intel Ethernet Connection I217-V");
        assert_eq!(lookup(IDS, "8086", "272b", Some(("8086", "00f0"))).unwrap(), "Intel BE200 320MHz");
        assert_eq!(lookup(IDS, "8086", "272b", Some(("8086", "00ff"))).unwrap(), "Intel Wi-Fi 7 AX1775*", "not the next device's entry");
        assert_eq!(lookup(IDS, "8086", "ffff", None).unwrap(), "Intel 8086:ffff");
        assert_eq!(lookup(IDS, "8086", "8168", None).unwrap(), "Intel 8086:8168", "another vendor's device");
        assert_eq!(lookup(IDS, "ffff", "0001", None), None);
    }

    #[test]
    fn fastest_lan_speed() {
        use super::ethtool::fastest;
        assert_eq!(fastest(&[0b10_1111, 0]), Some(1000));
        assert_eq!(fastest(&[0b10_1111, 1 << (47 - 32)]), Some(2500));
        assert_eq!(fastest(&[0b1111]), Some(100));
        assert_eq!(fastest(&[1 << 6, 0]), None, "only a port type");
        assert_eq!(fastest(&[]), None);
    }

    #[test]
    fn short_vendor_names() {
        assert_eq!(short_vendor("Intel Corporation"), "Intel");
        assert_eq!(short_vendor("Realtek Semiconductor Co., Ltd."), "Realtek");
        assert_eq!(short_vendor("ASIX Elec. Corp."), "ASIX");
        assert_eq!(short_vendor("Broadcom Inc. and subsidiaries"), "Broadcom");
    }

    #[test]
    fn names_on_other_buses() {
        let root = std::env::temp_dir().join(format!("lumacast-adapters-{}", std::process::id()));
        let device = root.join("1-1:1.0");
        std::fs::create_dir_all(&device).unwrap();
        let write = |file: &str, text: &str| std::fs::write(root.join(file), text).unwrap();
        // Raspberry Pi: SDIO ids must not be looked up as PCI ids.
        write("1-1:1.0/vendor", "0x02d0\n");
        write("1-1:1.0/device", "0xa9a6\n");
        assert_eq!(name(&device, "sdio").unwrap(), "Broadcom 02d0:a9a6");
        assert_eq!(name(&device, "platform"), None, "built into the main chip");
        assert_eq!(name(&device, "virtio"), None);
        write("idVendor", "0bda\n");
        write("idProduct", "8153\n");
        write("manufacturer", "Realtek\n");
        write("product", "USB 10/100/1000 LAN\n");
        assert_eq!(name(&device, "usb").unwrap(), "Realtek USB 10/100/1000 LAN (USB)");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Other makers' chips against the runtime's real lists (run inside the Flatpak).
    #[test]
    #[ignore = "needs pci.ids and usb.ids"]
    fn common_chips_of_this_pc_lists() {
        let read = |f: &str| String::from_utf8_lossy(&std::fs::read(format!("/usr/share/hwdata/{f}")).unwrap()).into_owned();
        let (pci, usb) = (read("pci.ids"), read("usb.ids"));
        for id in ["10ec:8168", "10ec:8125", "10ec:b852", "10ec:c822", "14c3:7961", "14c3:0616", "14c3:7925", "17cb:1103", "17cb:1107", "168c:003e", "14e4:43a0", "14e4:165f", "8086:51f0", "8086:15f3", "1969:e091", "1d6a:d107"] {
            let (v, d) = id.split_once(':').unwrap();
            println!("PCI {id} = {:?}", lookup(&pci, v, d, None));
        }
        for id in ["0bda:8812", "0bda:8153", "0e8d:7961", "148f:5370", "0cf3:9271", "0b95:1790"] {
            let (v, d) = id.split_once(':').unwrap();
            println!("USB {id} = {:?}", lookup(&usb, v, d, None));
        }
    }

    /// Prints this PC's adapters: cargo test -p lumacast-receiver -- --ignored --nocapture adapters
    #[test]
    #[ignore = "depends on the PC"]
    fn adapters_of_this_pc() {
        for adapter in super::list() {
            println!("{adapter:?}");
        }
    }
}
