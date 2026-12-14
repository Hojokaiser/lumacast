//! How a MICE receiver makes itself visible to Windows ([MS-MICE] 2.2.8, 3.1.3).
//!
//! 1. Register `<friendly name>._display._tcp.local` on port 7250 with TXT
//!    `container_id=<GUID>`.
//! 2. Listen on TCP 7250.
//! 3. Be discoverable as a standard Miracast sink (Wi-Fi P2P), except that every
//!    Beacon and Probe Response carries a WSC Vendor Extension attribute
//!    (`0x1049`, OUI `00 01 37`) holding the MICE attributes built here.
//!
//! wpa_supplicant adds the `0x1049` header and length itself, so
//! [`VendorExtension::encode`] returns the OUI followed by the attributes.

use std::net::IpAddr;

use thiserror::Error;

/// DNS-SD service type that the receiver publishes on port 7250.
pub const DNS_SD_SERVICE: &str = "_display._tcp.local.";
pub const TXT_CONTAINER_ID: &str = "container_id";

/// WSC OUI for MICE attributes.
pub const MICE_OUI: [u8; 3] = [0x00, 0x01, 0x37];

pub mod attr {
    pub const CAPABILITY: u16 = 0x2001;
    pub const HOST_NAME: u16 = 0x2002;
    pub const BSSID: u16 = 0x2003;
    pub const CONNECTION_PREFERENCE: u16 = 0x2004;
    pub const IP_ADDRESS: u16 = 0x2005;
}

/// Capability bits (2.2.8.1). The spec numbers bits MSB-first; these are the
/// resulting values in the byte: `X(2) D(1) C(3) B(1) A(1)`.
pub mod capability {
    pub const MICE_SUPPORTED: u8 = 0x01;
    pub const STREAM_ENCRYPTION: u8 = 0x02;
    pub const VERSION_1: u8 = 0x01 << 2;
    pub const PIN_SUPPORTED: u8 = 0x20;
}

/// WSC primary device type "7-0050F204-1": category Displays, Wi-Fi Alliance OUI, Television.
pub const PRIMARY_DEVICE_TYPE: [u8; 8] = [0x00, 0x07, 0x00, 0x50, 0xF2, 0x04, 0x00, 0x01];
pub const PRIMARY_DEVICE_TYPE_STR: &str = "7-0050F204-1";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DiscoveryError {
    #[error("host name {0:?} is not usable for MICE (must be non-empty ASCII without '.')")]
    BadHostName(String),
    #[error("MICE vendor extension too large")]
    TooLarge,
}

/// The MICE WSC Vendor Extension attribute body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorExtension {
    pub capability: u8,
    /// Unqualified host name (2.2.8.2). Exactly one, ASCII, no '.'.
    pub host_name: String,
    /// BSSID of the access point the receiver is associated with (optional).
    pub bssid: Option<[u8; 6]>,
    /// Addresses that let the source skip name resolution. Windows tries the first one,
    /// so put the address on the shared network first.
    pub ip_addresses: Vec<IpAddr>,
}

impl VendorExtension {
    /// A receiver without stream encryption or PIN support (so sources go straight to SOURCE_READY).
    pub fn new(host_name: impl Into<String>) -> Self {
        Self {
            capability: capability::MICE_SUPPORTED | capability::VERSION_1,
            host_name: host_name.into(),
            bssid: None,
            ip_addresses: Vec::new(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, DiscoveryError> {
        if !is_valid_host_name(&self.host_name) {
            return Err(DiscoveryError::BadHostName(self.host_name.clone()));
        }
        let mut out = MICE_OUI.to_vec();
        push_attr(&mut out, attr::CAPABILITY, &[self.capability])?;
        push_attr(&mut out, attr::HOST_NAME, self.host_name.as_bytes())?;
        if let Some(bssid) = &self.bssid {
            push_attr(&mut out, attr::BSSID, bssid)?;
        }
        for ip in &self.ip_addresses {
            push_attr(&mut out, attr::IP_ADDRESS, ip.to_string().as_bytes())?;
        }
        // The WSC attribute length field is 16 bits, but keep well inside an IE.
        if out.len() > 250 {
            return Err(DiscoveryError::TooLarge);
        }
        Ok(out)
    }
}

pub fn is_valid_host_name(name: &str) -> bool {
    !name.is_empty() && name.is_ascii() && !name.contains('.') && !name.chars().any(char::is_whitespace)
}

/// Reduces a system host name to the unqualified form MICE requires (`tv.lan` -> `tv`).
pub fn unqualified_host_name(name: &str) -> String {
    name.split('.').next().unwrap_or_default().trim().to_owned()
}

fn push_attr(out: &mut Vec<u8>, id: u16, value: &[u8]) -> Result<(), DiscoveryError> {
    let len = u16::try_from(value.len()).map_err(|_| DiscoveryError::TooLarge)?;
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

/// WFD information element subelements for a standard Miracast sink
/// (Wi-Fi Display spec: subelement 0 = device information, 7 = extended capability).
///
/// Device information: primary sink, session available, **no** content protection
/// (claiming HDCP that we cannot do makes sources fail), RTSP port 7236, 300 Mbit/s.
pub fn wfd_ies(rtsp_port: u16, uibc: bool) -> Vec<u8> {
    const PRIMARY_SINK: u16 = 0b01;
    const SESSION_AVAILABLE: u16 = 0b01 << 4;
    let device_info = PRIMARY_SINK | SESSION_AVAILABLE;
    let mut out = vec![0x00, 0x00, 0x06];
    out.extend_from_slice(&device_info.to_be_bytes());
    out.extend_from_slice(&rtsp_port.to_be_bytes());
    out.extend_from_slice(&300u16.to_be_bytes());
    if uibc {
        out.extend_from_slice(&[0x07, 0x00, 0x02, 0x00, 0x01]); // UIBC supported
    }
    out
}

/// Splits WFD subelements into `(id, hex of length+payload)`, the arguments of
/// `wpa_cli wfd_subelem_set <id> <hex>`.
pub fn wfd_subelem_args(ie: &[u8]) -> Vec<(u8, String)> {
    let mut out = Vec::new();
    let mut rest = ie;
    while rest.len() >= 3 {
        let id = rest[0];
        let len = u16::from_be_bytes([rest[1], rest[2]]) as usize;
        let end = (3 + len).min(rest.len());
        out.push((id, hex(&rest[1..end])));
        rest = &rest[end..];
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn capability_byte_matches_spec_layout() {
        assert_eq!(VendorExtension::new("tv").capability, 0x05);
        assert_eq!(
            capability::MICE_SUPPORTED | capability::VERSION_1 | capability::STREAM_ENCRYPTION | capability::PIN_SUPPORTED,
            0x27
        );
    }

    #[test]
    fn vendor_extension_layout() {
        let mut ve = VendorExtension::new("tv");
        ve.ip_addresses.push(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)));
        ve.bssid = Some([1, 2, 3, 4, 5, 6]);
        let h = hex(&ve.encode().unwrap());
        assert_eq!(
            h,
            [
                "000137",
                "2001000105",
                "200200027476",
                "20030006010203040506",
                &format!("20050008{}", hex(b"10.0.0.5")),
            ]
            .concat()
        );
    }

    #[test]
    fn rejects_qualified_host_names() {
        assert!(VendorExtension::new("tv.lan").encode().is_err());
        assert_eq!(unqualified_host_name("tv.lan"), "tv");
    }

    #[test]
    fn wfd_ie_has_no_content_protection() {
        let ie = wfd_ies(7236, true);
        assert_eq!(hex(&ie), "00000600111c44012c0700020001");
        let device_info = u16::from_be_bytes([ie[3], ie[4]]);
        assert_eq!(device_info & 0x0100, 0, "content protection bit must be clear");
        assert_eq!(
            wfd_subelem_args(&ie),
            vec![(0, "000600111c44012c".to_owned()), (7, "00020001".to_owned())]
        );
    }
}
