//! Windows: what Wi-Fi Direct's error codes mean, and which kind of adapter carries the network.
//! The advertising itself is in windows_own.rs.

use std::net::Ipv4Addr;

use windows::Devices::WiFiDirect::WiFiDirectError;

use crate::discovery::LinkKind;

pub(crate) fn explain(error: WiFiDirectError) -> String {
    match error {
        WiFiDirectError::RadioNotAvailable => "Wi-Fi is switched off, or this PC has no Wi-Fi adapter".into(),
        WiFiDirectError::ResourceInUse => {
            "Wi-Fi Direct is busy. Windows' own \"Projecting to this PC\" or another casting app may be using it".into()
        }
        // Tested on Windows 11 (Intel BE200): plain and custom-OUI advertisements start, but
        // Windows aborts with Success as soon as the Wi-Fi Display or WSC IE is added. Windows
        // keeps those for its own "Projecting to this PC" receiver.
        WiFiDirectError::Success => {
            "Windows doesn't let apps advertise a Miracast receiver over Wi-Fi Direct, so Win + K can't list this PC. \
             GNOME Network Displays still finds it on the network"
                .into()
        }
        other => format!("Windows stopped advertising ({other:?})"),
    }
}

/// Wi-Fi or Ethernet for the adapter that has `ip` (the default route's address).
pub fn link_kind(ip: Ipv4Addr) -> Option<LinkKind> {
    use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;

    let mut size: u32 = 16 * 1024;
    for _ in 0..3 {
        // u64 elements keep the buffer aligned for IP_ADAPTER_ADDRESSES_LH.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `buf` holds at least `size` bytes and outlives every pointer read below.
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                None,
                Some(head),
                &mut size,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if rc != 0 {
            return None;
        }
        let mut adapter = head as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            // SAFETY: a linked list Windows wrote into `buf`.
            let a = unsafe { &*adapter };
            let mut unicast = a.FirstUnicastAddress;
            while !unicast.is_null() {
                // SAFETY: as above.
                let u = unsafe { &*unicast };
                let sa = u.Address.lpSockaddr;
                // SAFETY: AF_INET socket addresses are SOCKADDR_IN.
                if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                    let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                    let addr = Ipv4Addr::from(u32::from_be(unsafe { sin.sin_addr.S_un.S_addr }));
                    if addr == ip {
                        return Some(match a.IfType {
                            IF_TYPE_IEEE80211 => LinkKind::WiFi,
                            IF_TYPE_ETHERNET_CSMACD => LinkKind::Ethernet,
                            _ => LinkKind::Other,
                        });
                    }
                }
                unicast = u.Next;
            }
            adapter = a.Next;
        }
        return None;
    }
    None
}
