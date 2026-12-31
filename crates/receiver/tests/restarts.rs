//! Changing settings again and again must end with the latest ones in use and nothing left over.
#![cfg(target_os = "linux")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumacast_receiver::{Config, Engine, GstLaunch, Status};

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// Uses port 7250, so a running LumaCast on the same PC only delays the last check:
/// the receiver must then report the port and take over once it is free.
#[test]
fn the_latest_settings_win_and_nothing_piles_up() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let seen: Arc<Mutex<Vec<Status>>> = Arc::default();
        let log = seen.clone();
        let cfg = |i: u32| {
            let mut cfg = Config::default();
            cfg.receiver.name = format!("Test {i}");
            cfg.wifi.p2p_advertise = false; // leave this PC's Wi-Fi alone
            Arc::new(cfg)
        };
        // Another program has the port at first.
        let other = tokio::net::TcpListener::bind(("0.0.0.0", mice::MICE_PORT)).await;
        let engine = Engine::start(cfg(0), Arc::new(GstLaunch), Arc::new(move |s| log.lock().unwrap().push(s)));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(matches!(seen.lock().unwrap().last(), Some(Status::Failed(_))), "{:?}", seen.lock().unwrap());
        if other.is_err() {
            return; // LumaCast is running here; the rest would wait for it
        }
        drop(other);
        engine.apply(cfg(1));
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = threads();
        for i in 2..40 {
            engine.apply(cfg(i));
            tokio::time::sleep(Duration::from_millis(u64::from(i % 4) * 15)).await;
        }
        tokio::time::sleep(Duration::from_millis(900)).await;
        match seen.lock().unwrap().last() {
            Some(Status::Ready { name, last_error: None, .. }) => assert_eq!(name, "Test 39"),
            other => panic!("{other:?}"),
        }
        assert_eq!(threads(), before, "threads pile up");
        engine.stop().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(tokio::net::TcpListener::bind(("0.0.0.0", mice::MICE_PORT)).await.is_ok(), "the port is free again");
    });
}
