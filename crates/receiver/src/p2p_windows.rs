//! Wi-Fi Direct advertising on Windows, so other PCs list this receiver in Win+K.
//!
//! [MS-MICE] 3.1.3: a source lists a sink from its Wi-Fi Direct probe responses, which
//! must carry the Wi-Fi Display IE and the MICE vendor extension in a WSC IE. Windows
//! apps can add vendor IEs to the PC's Wi-Fi Direct advertisement with
//! `WiFiDirectAdvertisementPublisher`; listen-state discoverability makes the radio
//! answer searches while the PC stays connected to its Wi-Fi (or Ethernet).
//!
//! Windows advertises the PC's computer name as the Wi-Fi Direct device name; apps
//! can't change it. The Miracast name sent over the network is still the receiver name.

// Not used now: windows_own.rs advertises through Windows' Miracast IE provider instead.
#![cfg_attr(windows, allow(dead_code))]

use std::net::Ipv4Addr;
use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::{anyhow, bail, Context, Result};
use tracing::{info, warn};
use windows::Devices::WiFiDirect::{
    WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
    WiFiDirectAdvertisementPublisherStatus, WiFiDirectError, WiFiDirectInformationElement,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataWriter, IBuffer};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::discovery::{report_p2p, AdvertisePlan, LinkKind, P2pState};

/// Vendor-specific information element ID.
const EID_VENDOR: u8 = 0xDD;
/// Wi-Fi Alliance OUI and the Wi-Fi Display OUI type.
const WFD_OUI: [u8; 4] = [0x50, 0x6F, 0x9A, 0x0A];
/// Microsoft OUI with type 4: Wi-Fi Simple Configuration (WSC).
const WSC_OUI: [u8; 4] = [0x00, 0x50, 0xF2, 0x04];
/// WSC Vendor Extension attribute.
const WSC_VENDOR_EXTENSION: [u8; 2] = [0x10, 0x49];

pub struct P2pAdvertiser {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl P2pAdvertiser {
    /// Starts advertising. Returns once Windows accepted the advertisement; whether the
    /// radio actually started is reported through [`P2pState`].
    pub fn start(plan: AdvertisePlan) -> Result<Self> {
        let raw = information_elements(&plan)?;
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let thread = std::thread::Builder::new()
            .name("wifi-direct".into())
            .spawn(move || {
                // SAFETY: plain COM initialisation for this thread, balanced below.
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                match publish(&raw) {
                    Ok(publisher) => {
                        let _ = ready_tx.send(Ok(()));
                        // Runs until the advertiser is dropped (sender dropped or stop sent).
                        let _ = stop_rx.recv();
                        let running = publisher.Status().is_ok_and(|s| s == WiFiDirectAdvertisementPublisherStatus::Started);
                        if !running {
                            // Already aborted or stopped by Windows; Stop() would fail.
                        } else if let Err(e) = publisher.Stop() {
                            warn!(%e, "stopping Wi-Fi Direct advertising");
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
                if com.is_ok() {
                    // SAFETY: matches the successful CoInitializeEx above.
                    unsafe { CoUninitialize() };
                }
            })
            .context("starting the Wi-Fi Direct thread")?;
        ready_rx.recv().map_err(|_| anyhow!("the Wi-Fi Direct thread ended early"))??;
        info!(name = %plan.device_name, "Wi-Fi Direct advertisement requested");
        Ok(Self { stop: Some(stop_tx), thread: Some(thread) })
    }
}

impl Drop for P2pAdvertiser {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The two vendor IEs, as raw bytes (ID, length, body), in the order Windows parses them.
fn information_elements(plan: &AdvertisePlan) -> Result<Vec<u8>> {
    let mut wfd = WFD_OUI.to_vec();
    wfd.extend_from_slice(&plan.wfd_ies);

    let ext_len = u16::try_from(plan.vendor_extension.len()).context("MICE vendor extension too long")?;
    let mut wsc = WSC_OUI.to_vec();
    wsc.extend_from_slice(&WSC_VENDOR_EXTENSION);
    wsc.extend_from_slice(&ext_len.to_be_bytes());
    wsc.extend_from_slice(&plan.vendor_extension);

    let mut raw = Vec::new();
    for body in [wfd, wsc] {
        let Ok(len) = u8::try_from(body.len()) else { bail!("information element longer than 255 bytes") };
        raw.push(EID_VENDOR);
        raw.push(len);
        raw.extend_from_slice(&body);
    }
    Ok(raw)
}

fn buffer(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

fn publish(raw: &[u8]) -> Result<WiFiDirectAdvertisementPublisher> {
    let publisher = WiFiDirectAdvertisementPublisher::new().context("this PC has no Wi-Fi Direct support")?;
    let advertisement = publisher.Advertisement()?;
    advertisement.SetListenStateDiscoverability(WiFiDirectAdvertisementListenStateDiscoverability::Normal)?;
    // Let Windows parse the IEs: this also checks that it accepts them.
    let elements = WiFiDirectInformationElement::CreateFromBuffer(&buffer(raw)?)
        .context("Windows rejected the Miracast information elements")?;
    advertisement.SetInformationElements(&elements).context("Windows rejected the Miracast information elements")?;

    publisher.StatusChanged(&TypedEventHandler::new(move |_, args| {
        let args: &Option<windows::Devices::WiFiDirect::WiFiDirectAdvertisementPublisherStatusChangedEventArgs> = &args;
        if let Some(args) = args.as_ref() {
            let status = args.Status()?;
            let error = args.Error()?;
            info!(?status, ?error, "Wi-Fi Direct advertisement");
            match status {
                WiFiDirectAdvertisementPublisherStatus::Started => report_p2p(P2pState::Advertising),
                WiFiDirectAdvertisementPublisherStatus::Aborted => report_p2p(P2pState::Failed(explain(error))),
                _ => {}
            }
        }
        Ok(())
    }))?;
    publisher.Start().context("starting Wi-Fi Direct advertising")?;
    Ok(publisher)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ies_are_framed_vendor_elements() {
        let plan = AdvertisePlan { device_name: "TV".into(), wfd_ies: vec![0, 0, 6, 0, 0x11, 0x1C, 0x44, 0, 0xC8], vendor_extension: vec![0, 1, 0x37, 0x20, 0x01, 0, 1, 5] };
        let raw = information_elements(&plan).unwrap();
        assert_eq!(&raw[..6], &[0xDD, 13, 0x50, 0x6F, 0x9A, 0x0A]);
        let wsc = &raw[15..];
        assert_eq!(&wsc[..10], &[0xDD, 16, 0x00, 0x50, 0xF2, 0x04, 0x10, 0x49, 0, 8]);
        assert_eq!(wsc.len(), 18);
    }
}
