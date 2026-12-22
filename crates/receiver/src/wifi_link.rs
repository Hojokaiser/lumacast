//! Linux: what the Wi-Fi Direct link really uses, read from the driver (nl80211), so the
//! settings can show the truth instead of the wish. Read-only; works without root.

use std::io;

/// One Wi-Fi Direct group interface that is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P2pLink {
    pub interface: String,
    /// This PC owns the group (true) or joined the phone's (false).
    pub owner: bool,
    pub freq_mhz: u32,
    pub width_mhz: u32,
}

impl std::fmt::Display for P2pLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let band = match self.freq_mhz {
            0..=2500 => "2.4 GHz",
            5925.. => "6 GHz",
            _ => "5 GHz",
        };
        write!(f, "{band}, {} MHz, {} MHz wide", self.freq_mhz, self.width_mhz)
    }
}

const NETLINK_GENERIC: i32 = 16;
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NL80211_CMD_GET_INTERFACE: u8 = 5;
const NL80211_ATTR_IFNAME: u16 = 4;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_WIPHY_FREQ: u16 = 38;
const NL80211_ATTR_CHANNEL_WIDTH: u16 = 159;
const NL80211_IFTYPE_P2P_CLIENT: u32 = 8;
const NL80211_IFTYPE_P2P_GO: u32 = 9;

/// Every Wi-Fi Direct group interface with a channel.
pub fn p2p_links() -> io::Result<Vec<P2pLink>> {
    Ok(interfaces()?.into_iter().filter_map(|(kind, link)| matches!(kind, NL80211_IFTYPE_P2P_GO | NL80211_IFTYPE_P2P_CLIENT).then_some(link)).collect())
}

/// Every Wi-Fi interface with a channel, with its nl80211 type.
fn interfaces() -> io::Result<Vec<(u32, P2pLink)>> {
    let sock = Netlink::open()?;
    let family = sock.family_id("nl80211")?;
    let mut links = Vec::new();
    for attrs in sock.dump(family, NL80211_CMD_GET_INTERFACE, &[])? {
        let get = |t: u16| attrs.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_slice());
        let u32_of = |t: u16| get(t).and_then(|v| v.get(..4)).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
        let Some(kind) = u32_of(NL80211_ATTR_IFTYPE) else { continue };
        let owner = kind == NL80211_IFTYPE_P2P_GO;
        let Some(freq_mhz) = u32_of(NL80211_ATTR_WIPHY_FREQ) else { continue };
        let width_mhz = match u32_of(NL80211_ATTR_CHANNEL_WIDTH) {
            Some(0 | 1) => 20, // 20 MHz without HT, 20 MHz HT
            Some(2) => 40,
            Some(3) => 80,
            Some(4 | 5) => 160, // 80+80, 160
            Some(13) => 320,
            _ => 20,
        };
        let interface = get(NL80211_ATTR_IFNAME)
            .map(|v| String::from_utf8_lossy(v).trim_end_matches('\0').to_string())
            .unwrap_or_default();
        links.push((kind, P2pLink { interface, owner, freq_mhz, width_mhz }));
    }
    Ok(links)
}

const NL80211_CMD_GET_STATION: u8 = 17;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_STA_INFO: u16 = 21;
const NL80211_STA_INFO_TX_BITRATE: u16 = 8;
const NL80211_STA_INFO_RX_BITRATE: u16 = 14;
const NL80211_RATE_INFO_BITRATE: u16 = 1;
const NL80211_RATE_INFO_BITRATE32: u16 = 5;

/// The speed a Wi-Fi interface talks to its router (or group) right now, in Mbit/s: the faster
/// of sending and receiving, as the driver reports it. `None` when not connected.
pub fn link_mbps(interface: &str) -> Option<u64> {
    let name = std::ffi::CString::new(interface).ok()?;
    // SAFETY: NUL-terminated name.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    if index == 0 {
        return None;
    }
    let sock = Netlink::open().ok()?;
    let family = sock.family_id("nl80211").ok()?;
    let mut payload = Vec::new();
    attr(&mut payload, NL80211_ATTR_IFINDEX, &index.to_ne_bytes());
    let stations = sock.dump(family, NL80211_CMD_GET_STATION, &payload).ok()?;
    stations
        .iter()
        .filter_map(|a| a.iter().find(|(k, _)| *k == NL80211_ATTR_STA_INFO))
        .flat_map(|(_, info)| attrs(info))
        .filter(|(k, _)| matches!(*k, NL80211_STA_INFO_TX_BITRATE | NL80211_STA_INFO_RX_BITRATE))
        .filter_map(|(_, rate)| {
            let rate = attrs(&rate);
            let get = |t: u16| rate.iter().find(|(k, _)| *k == t).map(|(_, v)| v.clone());
            let units = get(NL80211_RATE_INFO_BITRATE32)
                .and_then(|v| v.get(..4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]])))
                .or_else(|| get(NL80211_RATE_INFO_BITRATE).and_then(|v| v.get(..2).map(|b| u16::from_ne_bytes([b[0], b[1]]) as u32)))?;
            // In units of 100 kbit/s.
            Some(u64::from(units) / 10)
        })
        .filter(|m| *m > 0)
        .max()
}

struct Netlink(i32);

impl Drop for Netlink {
    fn drop(&mut self) {
        // SAFETY: our own descriptor, closed once.
        unsafe { libc::close(self.0) };
    }
}

fn attr(buf: &mut Vec<u8>, kind: u16, data: &[u8]) {
    let len = 4 + data.len();
    buf.extend_from_slice(&(len as u16).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(data);
    buf.resize(buf.len().next_multiple_of(4), 0);
}

fn attrs(mut data: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    while data.len() >= 4 {
        let len = u16::from_ne_bytes([data[0], data[1]]) as usize;
        let kind = u16::from_ne_bytes([data[2], data[3]]) & 0x3FFF;
        if len < 4 || len > data.len() {
            break;
        }
        out.push((kind, data[4..len].to_vec()));
        data = &data[len.next_multiple_of(4).min(data.len())..];
    }
    out
}

impl Netlink {
    fn open() -> io::Result<Self> {
        // SAFETY: plain socket call; the descriptor is owned by the returned value.
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, NETLINK_GENERIC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let sock = Self(fd);
        let timeout = libc::timeval { tv_sec: 1, tv_usec: 0 };
        // SAFETY: valid descriptor and option value.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&timeout as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as u32,
            )
        };
        Ok(sock)
    }

    /// Sends one generic netlink request; returns the attributes of every reply message.
    fn request(&self, family: u16, cmd: u8, flags: u16, payload: &[u8]) -> io::Result<Vec<Vec<(u16, Vec<u8>)>>> {
        let mut msg = Vec::new();
        let len = 16 + 4 + payload.len();
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&family.to_ne_bytes());
        msg.extend_from_slice(&(NLM_F_REQUEST | flags).to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes()); // sequence
        msg.extend_from_slice(&0u32.to_ne_bytes()); // port: the kernel picks
        msg.extend_from_slice(&[cmd, 1, 0, 0]); // genl header: command, version
        msg.extend_from_slice(payload);
        // SAFETY: sending our own buffer.
        if unsafe { libc::send(self.0, msg.as_ptr().cast(), msg.len(), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut replies = Vec::new();
        let mut buf = vec![0u8; 65_536];
        loop {
            // SAFETY: receiving into our own buffer.
            let n = unsafe { libc::recv(self.0, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut data = &buf[..n as usize];
            while data.len() >= 16 {
                let len = u32::from_ne_bytes([data[0], data[1], data[2], data[3]]) as usize;
                let kind = u16::from_ne_bytes([data[4], data[5]]);
                if len < 16 || len > data.len() {
                    return Ok(replies);
                }
                match kind {
                    NLMSG_DONE => return Ok(replies),
                    NLMSG_ERROR => {
                        let code = i32::from_ne_bytes([data[16], data[17], data[18], data[19]]);
                        if code != 0 {
                            return Err(io::Error::from_raw_os_error(-code));
                        }
                        return Ok(replies);
                    }
                    _ if len >= 20 => replies.push(attrs(&data[20..len])),
                    _ => {}
                }
                data = &data[len.next_multiple_of(4).min(data.len())..];
            }
            if flags & NLM_F_DUMP == 0 && !replies.is_empty() {
                return Ok(replies);
            }
        }
    }

    fn family_id(&self, name: &str) -> io::Result<u16> {
        let mut payload = Vec::new();
        let mut z = name.as_bytes().to_vec();
        z.push(0);
        attr(&mut payload, CTRL_ATTR_FAMILY_NAME, &z);
        let replies = self.request(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, 0, &payload)?;
        replies
            .iter()
            .flatten()
            .find(|(k, _)| *k == CTRL_ATTR_FAMILY_ID)
            .and_then(|(_, v)| v.get(..2).map(|b| u16::from_ne_bytes([b[0], b[1]])))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no nl80211 (no Wi-Fi driver)"))
    }

    fn dump(&self, family: u16, cmd: u8, payload: &[u8]) -> io::Result<Vec<Vec<(u16, Vec<u8>)>>> {
        self.request(family, cmd, NLM_F_DUMP, payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_round_trip() {
        let mut buf = Vec::new();
        attr(&mut buf, 5, &9u32.to_ne_bytes());
        attr(&mut buf, 4, b"p2p-wl0\0");
        assert_eq!(attrs(&buf), vec![(5, 9u32.to_ne_bytes().to_vec()), (4, b"p2p-wl0\0".to_vec())]);
    }

    #[test]
    fn reads_the_driver() {
        // No Wi-Fi Direct group is up in a test: this only checks the netlink exchange.
        match interfaces() {
            Ok(links) => {
                eprintln!("{links:?}");
                assert!(links.iter().all(|(_, l)| l.freq_mhz > 0));
            }
            Err(e) => eprintln!("no nl80211 here: {e}"),
        }
    }

    #[test]
    fn reads_the_wifi_speed() {
        for (_, l) in interfaces().unwrap_or_default() {
            eprintln!("{} {:?} Mbit/s", l.interface, link_mbps(&l.interface));
        }
    }

    #[test]
    fn link_reads_like_a_person_would_say_it() {
        let l = P2pLink { interface: "p2p-wl0-0".into(), owner: true, freq_mhz: 5220, width_mhz: 20 };
        assert_eq!(l.to_string(), "5 GHz, 5220 MHz, 20 MHz wide");
    }
}
