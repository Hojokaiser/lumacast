//! Headless Lumacast receiver (no UI): video opens in a GStreamer window.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, Subcommand};
use lumacast_receiver::{config, Engine, GstLaunch, Status};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "lumacastd", version, about = "Lumacast Miracast receiver (headless)")]
struct Cli {
    /// Config file. Default: $XDG_CONFIG_HOME/lumacast/lumacast.toml, else /etc/lumacast/lumacast.toml.
    #[arg(short, long)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the receiver (default).
    Run,
    /// Validate the radio settings and print the wpa_supplicant P2P plan.
    WifiPlan,
    /// Print a default configuration file.
    DefaultConfig,
    /// Linux: let phones cast to this PC (asks for the admin password once).
    EnablePhones,
    /// Linux: undo `enable-phones`.
    DisablePhones,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let cli = Cli::parse();
    let config_path = cli.config.clone().unwrap_or_else(config::default_path);

    match cli.command.unwrap_or(Cmd::Run) {
        Cmd::DefaultConfig => print!("{}", toml::to_string_pretty(&config::Config::default())?),
        Cmd::WifiPlan => wifi_plan(&config::load(&config_path)?)?,
        cmd @ (Cmd::EnablePhones | Cmd::DisablePhones) => {
            let enable = matches!(cmd, Cmd::EnablePhones);
            #[cfg(target_os = "linux")]
            {
                lumacast_receiver::linux_setup::set_phone_casting(enable)?;
                println!("Phone casting {}.", if enable { "enabled" } else { "disabled" });
            }
            #[cfg(not(target_os = "linux"))]
            anyhow::bail!("only needed on Linux (enable = {enable})");
        }
        Cmd::Run => {
            if cli.config.is_none() {
                config::write_default_if_missing(&config_path);
            }
            info!(config = %config_path.display(), "starting");
            let cfg = Arc::new(config::load(&config_path)?);
            let engine = Engine::start(
                cfg,
                Arc::new(GstLaunch),
                Arc::new(|s: Status| info!(status = ?s, "status")),
            );
            tokio::signal::ctrl_c().await?;
            info!("shutting down");
            engine.stop().await;
        }
    }
    Ok(())
}

fn wifi_plan(cfg: &config::Config) -> Result<()> {
    let radio = &cfg.wifi.radio;
    radio.validate()?;
    let channel = radio.effective_channel();
    println!(
        "{} / channel {} ({} MHz) / {} / {} MHz wide / country {}",
        radio.band,
        channel,
        wifi_config::freq_mhz(radio.band, channel)?,
        radio.generation,
        radio.width.mhz(),
        radio.country,
    );
    println!("\n# wpa_supplicant.conf (P2P)");
    for (k, v) in wifi_config::wpa_supplicant_settings(radio, &cfg.receiver.name)? {
        println!("{k}={v}");
    }
    println!("\n# group owner (Wi-Fi Direct fallback)");
    println!("wpa_cli -i {} p2p_group_add {}", cfg.wifi.p2p_interface, wifi_config::group_add_args(radio)?.join(" "));
    println!(
        "\nNote: if the adapter only supports single-channel concurrency, the group follows\n\
         the router's channel while connected. Check with: iw list | grep -A6 'valid interface combinations'"
    );
    Ok(())
}
