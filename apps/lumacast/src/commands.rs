//! Linux command-line uses of the app, so the packages need no second program:
//!
//! * `lumacast enable-phones` / `disable-phones`: the one-time setup for phones and Win + K,
//!   for systems without a password prompt (see `lumacast_receiver::linux_setup`).
//! * `lumacast --daemon [config file]`: the receiver without a window; video opens in a
//!   GStreamer window. `apps/lumacastd` has the same plus developer commands.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use lumacast_receiver::{config, Engine, GstLaunch, Status};
use tracing::info;

/// Runs a command if the arguments name one; `None` means: start the app.
pub fn run(args: &[String]) -> Option<Result<()>> {
    match args.first().map(String::as_str) {
        Some(cmd @ ("enable-phones" | "disable-phones")) => {
            let enable = cmd == "enable-phones";
            Some(lumacast_receiver::linux_setup::set_phone_casting(enable).map(|()| {
                println!("Phone casting {}.", if enable { "enabled" } else { "disabled" });
            }))
        }
        Some("--daemon") => Some(daemon(args.get(1).map(PathBuf::from))),
        Some("--help" | "-h") => {
            println!(
                "LunaCast {}\n\nUsage: lumacast [enable-phones | disable-phones | --daemon [config file]]\n\
                 Without arguments, the app opens.",
                lumacast_receiver::VERSION.trim()
            );
            Some(Ok(()))
        }
        _ => None,
    }
}

fn daemon(config: Option<PathBuf>) -> Result<()> {
    let path = config.clone().unwrap_or_else(config::default_path);
    if config.is_none() {
        config::write_default_if_missing(&path);
    }
    info!(config = %path.display(), "starting without a window");
    let cfg = Arc::new(config::load(&path)?);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        let engine = Engine::start(cfg, Arc::new(GstLaunch), Arc::new(|s: Status| info!(status = ?s, "status")));
        tokio::signal::ctrl_c().await?;
        info!("shutting down");
        engine.stop().await;
        Ok(())
    })
}
