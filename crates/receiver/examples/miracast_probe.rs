//! Windows only: checks whether Windows' own Miracast receiver API (MiracastReceiver)
//! works from a desktop app without a UWP view. If it does, Windows advertises the
//! receiver to phones (Wi-Fi Direct) and Win + K, and hands the app the stream.
//!
//!   miracast_probe.exe [seconds]      (default 120: cast from a phone meanwhile)

#[cfg(not(windows))]
fn main() {
    eprintln!("miracast_probe runs on Windows only");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use std::time::Duration;
    use windows::core::{Ref, HSTRING};
    use windows::ApplicationModel::Core::CoreApplicationView;
    use windows::Foundation::TypedEventHandler;
    use windows::Media::Miracast::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    let seconds: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(120);
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };

    let receiver = MiracastReceiver::new()?;
    let status = receiver.GetStatus()?;
    println!(
        "status: listening={:?} wifi={:?} takeover={} max_connections={}",
        status.ListeningStatus()?,
        status.WiFiStatus()?,
        status.IsConnectionTakeoverSupported()?,
        status.MaxSimultaneousConnections()?
    );

    let settings = receiver.GetDefaultSettings()?;
    println!(
        "default settings: name={:?} model={:?} auth={:?}",
        settings.FriendlyName()?,
        settings.ModelName()?,
        settings.AuthorizationMethod()?
    );
    settings.SetFriendlyName(&HSTRING::from("LumaCast"))?;
    settings.SetModelName(&HSTRING::from("LumaCast"))?;
    settings.SetAuthorizationMethod(MiracastReceiverAuthorizationMethod::None)?;
    let applied = receiver.DisconnectAllAndApplySettings(&settings)?;
    println!("apply settings: {:?} {:?}", applied.Status()?, applied.ExtendedError().map(|e| e.message()));

    let session = match receiver.CreateSessionAsync(None::<&CoreApplicationView>).and_then(|op| op.get()) {
        Ok(s) => s,
        Err(e) => {
            println!("CreateSessionAsync(null) failed: {e}");
            return Ok(());
        }
    };
    println!("session created");

    session.ConnectionCreated(&TypedEventHandler::new(
        |_, args: Ref<'_, MiracastReceiverConnectionCreatedEventArgs>| {
            if let Some(a) = args.as_ref() {
                let t = a.Connection()?.Transmitter()?;
                println!("CONNECTION from {:?} ({:?})", t.Name()?, t.MacAddress()?);
            }
            Ok(())
        },
    ))?;
    session.MediaSourceCreated(&TypedEventHandler::new(
        |_, args: Ref<'_, MiracastReceiverMediaSourceCreatedEventArgs>| {
            if let Some(a) = args.as_ref() {
                println!("MEDIA SOURCE created: playing it");
                play(a.MediaSource()?)?;
            }
            Ok(())
        },
    ))?;
    session.Disconnected(&TypedEventHandler::new(
        |_, args: Ref<'_, MiracastReceiverDisconnectedEventArgs>| {
            if let Some(a) = args.as_ref() {
                println!("disconnected: {:?}", a.Connection().and_then(|c| c.Transmitter()).and_then(|t| t.Name()));
            }
            Ok(())
        },
    ))?;

    let started = session.Start()?;
    println!("session start: {:?} {:?}", started.Status()?, started.ExtendedError().map(|e| e.message()));
    let status = receiver.GetStatus()?;
    println!("status now: listening={:?} wifi={:?}", status.ListeningStatus()?, status.WiFiStatus()?);
    println!("cast from your phone to \"LumaCast\" now; waiting {seconds} s");
    std::thread::sleep(Duration::from_secs(seconds));
    session.Close()?;
    Ok(())
}

/// Plays the stream in frame-server mode (no window) and counts the decoded frames.
#[cfg(windows)]
fn play(source: windows::Media::Core::MediaSource) -> windows::core::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use windows::core::{IInspectable, Interface, Ref};
    use windows::Foundation::TypedEventHandler;
    use windows::Media::Playback::*;

    static PLAYER: Mutex<Option<MediaPlayer>> = Mutex::new(None);
    static FRAMES: AtomicU64 = AtomicU64::new(0);

    let player = MediaPlayer::new()?;
    player.SetRealTimePlayback(true)?;
    player.SetIsVideoFrameServerEnabled(true)?;
    FRAMES.store(0, Ordering::Relaxed);
    player.VideoFrameAvailable(&TypedEventHandler::new(|p: Ref<'_, MediaPlayer>, _: Ref<'_, IInspectable>| {
        let n = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n % 300 == 0 {
            let (w, h) = p
                .as_ref()
                .and_then(|p| p.PlaybackSession().ok())
                .map(|s| (s.NaturalVideoWidth().unwrap_or(0), s.NaturalVideoHeight().unwrap_or(0)))
                .unwrap_or((0, 0));
            println!("video frames: {n} ({w}x{h})");
        }
        Ok(())
    }))?;
    player.MediaFailed(&TypedEventHandler::new(|_, args: Ref<'_, MediaPlayerFailedEventArgs>| {
        if let Some(a) = args.as_ref() {
            println!("MEDIA FAILED: {:?} {:?} {}", a.Error()?, a.ErrorMessage()?, a.ExtendedErrorCode()?);
        }
        Ok(())
    }))?;
    player.MediaOpened(&TypedEventHandler::new(|_, _: Ref<'_, IInspectable>| {
        println!("media opened");
        Ok(())
    }))?;
    player.SetSource(&source.cast::<IMediaPlaybackSource>()?)?;
    player.Play()?;
    *PLAYER.lock().unwrap() = Some(player);
    Ok(())
}
