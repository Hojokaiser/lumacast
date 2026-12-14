//! Windows only: finds out which information elements Windows' Wi-Fi Direct advertiser
//! accepts. Starts one WiFiDirectAdvertisementPublisher per variant and prints the status
//! Windows reports after a few seconds.
//!
//!   p2p_probe.exe

#[cfg(not(windows))]
fn main() {
    eprintln!("p2p_probe runs on Windows only");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::Devices::WiFiDirect::*;
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };

    let wfd: Vec<u8> = vec![0xDD, 13, 0x50, 0x6F, 0x9A, 0x0A, 0x00, 0x00, 0x06, 0x00, 0x11, 0x1C, 0x44, 0x00, 0xC8];
    let ext = [0x00u8, 0x01, 0x37, 0x20, 0x01, 0x00, 0x01, 0x05];
    let mut wsc = vec![0xDD, (4 + 4 + ext.len()) as u8, 0x00, 0x50, 0xF2, 0x04, 0x10, 0x49, 0x00, ext.len() as u8];
    wsc.extend_from_slice(&ext);
    let custom: Vec<u8> = vec![0xDD, 6, 0x02, 0x11, 0x22, 0x01, 0xAA, 0xBB];
    let both: Vec<u8> = [wfd.clone(), wsc.clone()].concat();

    let variants: Vec<(&str, Option<Vec<u8>>, bool)> = vec![
        ("no IEs, listen off", None, false),
        ("no IEs, listen on", None, true),
        ("custom OUI IE", Some(custom), true),
        ("WFD IE only", Some(wfd), true),
        ("WSC IE only", Some(wsc), true),
        ("WFD + WSC", Some(both), true),
    ];

    for (name, ies, listen) in variants {
        let result = (|| -> windows::core::Result<String> {
            let publisher = WiFiDirectAdvertisementPublisher::new()?;
            let adv = publisher.Advertisement()?;
            if listen {
                adv.SetListenStateDiscoverability(WiFiDirectAdvertisementListenStateDiscoverability::Normal)?;
            }
            if let Some(raw) = &ies {
                let w = DataWriter::new()?;
                w.WriteBytes(raw)?;
                let elements = WiFiDirectInformationElement::CreateFromBuffer(&w.DetachBuffer()?)?;
                adv.SetInformationElements(&elements)?;
            }
            let log = Arc::new(Mutex::new(Vec::<String>::new()));
            let log2 = log.clone();
            publisher.StatusChanged(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<'_, WiFiDirectAdvertisementPublisherStatusChangedEventArgs>| {
                    if let Some(a) = args.as_ref() {
                        log2.lock().unwrap().push(format!("{:?}/{:?}", a.Status()?, a.Error()?));
                    }
                    Ok(())
                },
            ))?;
            publisher.Start()?;
            std::thread::sleep(Duration::from_secs(4));
            let status = publisher.Status()?;
            let _ = publisher.Stop();
            std::thread::sleep(Duration::from_millis(500));
            Ok(format!("final={status:?} events={:?}", log.lock().unwrap()))
        })();
        match result {
            Ok(s) => println!("{name:22} {s}"),
            Err(e) => println!("{name:22} ERROR {e}"),
        }
    }
    Ok(())
}
