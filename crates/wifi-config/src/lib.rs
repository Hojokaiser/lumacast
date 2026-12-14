//! Radio settings for the Wi-Fi Direct side of the receiver.
//!
//! Covers band (2.4 / 5 / 6 GHz), channel, Wi-Fi generation (4/5/6/7) and channel
//! width, validates the combination, and turns it into wpa_supplicant P2P settings.
//!
//! Hardware note: most Wi-Fi chips support only *single-channel* concurrency.
//! While the receiver is connected to a router, any P2P group must use the
//! router's channel ([`resolve_go_channel`] models that). With MICE, streaming
//! goes over the existing LAN and these settings only matter for the
//! Wi-Fi Direct fallback.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Band {
    #[serde(rename = "2.4ghz")]
    Ghz2_4,
    #[serde(rename = "5ghz")]
    Ghz5,
    #[serde(rename = "6ghz")]
    Ghz6,
}

impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Band::Ghz2_4 => "2.4 GHz",
            Band::Ghz5 => "5 GHz",
            Band::Ghz6 => "6 GHz",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Generation {
    /// 802.11n (HT)
    Wifi4,
    /// 802.11ac (VHT)
    Wifi5,
    /// 802.11ax (HE), including 6E
    Wifi6,
    /// 802.11be (EHT)
    Wifi7,
}

impl fmt::Display for Generation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Generation::Wifi4 => "Wi-Fi 4",
            Generation::Wifi5 => "Wi-Fi 5",
            Generation::Wifi6 => "Wi-Fi 6",
            Generation::Wifi7 => "Wi-Fi 7",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Width {
    #[serde(rename = "20mhz")]
    Mhz20,
    #[serde(rename = "40mhz")]
    Mhz40,
    #[serde(rename = "80mhz")]
    Mhz80,
    #[serde(rename = "160mhz")]
    Mhz160,
    #[serde(rename = "320mhz")]
    Mhz320,
}

impl Width {
    pub fn mhz(self) -> u16 {
        match self {
            Width::Mhz20 => 20,
            Width::Mhz40 => 40,
            Width::Mhz80 => 80,
            Width::Mhz160 => 160,
            Width::Mhz320 => 320,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RadioSettings {
    pub band: Band,
    /// `None` = pick automatically.
    pub channel: Option<u16>,
    pub generation: Generation,
    pub width: Width,
    /// ISO 3166-1 alpha-2 regulatory country, e.g. "US", "DE".
    pub country: String,
}

impl Default for RadioSettings {
    fn default() -> Self {
        Self {
            band: Band::Ghz5,
            // Automatic. Must be the default: "Automatic" is saved by omitting the
            // field, so any other default would turn it into a fixed channel on load.
            channel: None,
            generation: Generation::Wifi6,
            width: Width::Mhz80,
            country: "US".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RadioError {
    #[error("channel {channel} does not exist in the {band} band")]
    InvalidChannel { band: Band, channel: u16 },
    #[error("channel {0} is a DFS (radar) channel; a Wi-Fi Direct group owner cannot start on it")]
    DfsChannel(u16),
    #[error("{generation} cannot operate in the {band} band")]
    GenerationBand { generation: Generation, band: Band },
    #[error("{width} MHz channels are not available in the {band} band")]
    WidthBand { width: u16, band: Band },
    #[error("{width} MHz channels need {required} or newer")]
    WidthGeneration { width: u16, required: Generation },
    #[error("country must be a two-letter code, got {0:?}")]
    Country(String),
}

/// All channel numbers of a band (before regulatory filtering, which happens at runtime).
pub fn channels(band: Band) -> Vec<u16> {
    match band {
        Band::Ghz2_4 => (1..=13).collect(),
        Band::Ghz5 => [36, 40, 44, 48, 52, 56, 60, 64]
            .into_iter()
            .chain((100..=144).step_by(4))
            .chain((149..=177).step_by(4))
            .collect(),
        Band::Ghz6 => (1..=233).step_by(4).collect(),
    }
}

/// 6 GHz preferred scanning channels; clients find these fastest.
pub fn is_psc(channel: u16) -> bool {
    channel >= 5 && (channel - 5) % 16 == 0
}

pub fn is_dfs(band: Band, channel: u16) -> bool {
    band == Band::Ghz5 && (52..=144).contains(&channel)
}

pub fn freq_mhz(band: Band, channel: u16) -> Result<u32, RadioError> {
    if !channels(band).contains(&channel) {
        return Err(RadioError::InvalidChannel { band, channel });
    }
    let ch = u32::from(channel);
    Ok(match band {
        Band::Ghz2_4 => 2407 + 5 * ch,
        Band::Ghz5 => 5000 + 5 * ch,
        Band::Ghz6 => 5950 + 5 * ch,
    })
}

/// Global operating class (IEEE 802.11 Annex E) for a 20 MHz primary channel.
pub fn op_class(band: Band, channel: u16) -> Result<u8, RadioError> {
    freq_mhz(band, channel)?;
    Ok(match (band, channel) {
        (Band::Ghz2_4, _) => 81,
        (Band::Ghz5, 36..=48) => 115,
        (Band::Ghz5, 52..=64) => 118,
        (Band::Ghz5, 100..=144) => 121,
        (Band::Ghz5, _) => 125,
        (Band::Ghz6, _) => 131,
    })
}

pub fn default_channel(band: Band) -> u16 {
    match band {
        Band::Ghz2_4 => 6,
        Band::Ghz5 => 36,
        Band::Ghz6 => 37, // first PSC
    }
}

impl RadioSettings {
    pub fn validate(&self) -> Result<(), RadioError> {
        if self.country.len() != 2 || !self.country.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(RadioError::Country(self.country.clone()));
        }

        let generation_ok = match self.band {
            Band::Ghz2_4 => self.generation != Generation::Wifi5,
            Band::Ghz5 => true,
            Band::Ghz6 => self.generation >= Generation::Wifi6,
        };
        if !generation_ok {
            return Err(RadioError::GenerationBand { generation: self.generation, band: self.band });
        }

        let max_width = match self.band {
            Band::Ghz2_4 => Width::Mhz40,
            Band::Ghz5 => Width::Mhz160,
            Band::Ghz6 => Width::Mhz320,
        };
        if self.width > max_width {
            return Err(RadioError::WidthBand { width: self.width.mhz(), band: self.band });
        }

        let required = match self.width {
            Width::Mhz20 | Width::Mhz40 => Generation::Wifi4,
            Width::Mhz80 | Width::Mhz160 => Generation::Wifi5,
            Width::Mhz320 => Generation::Wifi7,
        };
        if self.generation < required {
            return Err(RadioError::WidthGeneration { width: self.width.mhz(), required });
        }

        if let Some(channel) = self.channel {
            freq_mhz(self.band, channel)?;
            if is_dfs(self.band, channel) {
                return Err(RadioError::DfsChannel(channel));
            }
        }
        Ok(())
    }

    pub fn effective_channel(&self) -> u16 {
        self.channel.unwrap_or_else(|| default_channel(self.band))
    }
}

/// The receiver's current connection to a router, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaLink {
    pub band: Band,
    pub channel: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoChannel {
    pub band: Band,
    pub channel: u16,
    pub freq_mhz: u32,
    /// True when the chip's single-channel concurrency forced the router's channel.
    pub forced_by_sta: bool,
}

/// Picks the channel a P2P group owner would actually use.
///
/// `multi_channel` = the adapter reports `#channels > 1` for the
/// managed + P2P-GO interface combination (`iw list`).
pub fn resolve_go_channel(
    settings: &RadioSettings,
    sta: Option<StaLink>,
    multi_channel: bool,
) -> Result<GoChannel, RadioError> {
    if let (Some(sta), false) = (sta, multi_channel) {
        return Ok(GoChannel {
            band: sta.band,
            channel: sta.channel,
            freq_mhz: freq_mhz(sta.band, sta.channel)?,
            forced_by_sta: true,
        });
    }
    settings.validate()?;
    let channel = settings.effective_channel();
    Ok(GoChannel {
        band: settings.band,
        channel,
        freq_mhz: freq_mhz(settings.band, channel)?,
        forced_by_sta: false,
    })
}

/// `wpa_supplicant.conf` / `wpa_cli set` key-value pairs for the P2P interface.
pub fn wpa_supplicant_settings(settings: &RadioSettings, device_name: &str) -> Result<Vec<(String, String)>, RadioError> {
    settings.validate()?;
    let channel = settings.effective_channel();
    let class = op_class(settings.band, channel)?;
    let mut out: Vec<(String, String)> = vec![
        ("country".into(), settings.country.to_ascii_uppercase()),
        ("device_name".into(), device_name.into()),
        ("device_type".into(), "7-0050F204-1".into()),
        ("p2p_go_intent".into(), "15".into()),
        // Listening must stay on a 2.4 GHz social channel so sources can find us.
        ("p2p_listen_reg_class".into(), "81".into()),
        ("p2p_listen_channel".into(), "6".into()),
        ("p2p_oper_reg_class".into(), class.to_string()),
        ("p2p_oper_channel".into(), channel.to_string()),
        ("p2p_pref_chan".into(), format!("{class}:{channel}")),
    ];
    if settings.width >= Width::Mhz40 {
        out.push(("p2p_go_ht40".into(), "1".into()));
    }
    if settings.generation >= Generation::Wifi5 && settings.band != Band::Ghz2_4 {
        out.push(("p2p_go_vht".into(), "1".into()));
    }
    if settings.generation >= Generation::Wifi6 {
        out.push(("p2p_go_he".into(), "1".into()));
    }
    if settings.band == Band::Ghz6 {
        out.push(("p2p_6ghz_disable".into(), "0".into()));
    }
    // Wi-Fi 7 (EHT) group owner support depends on the wpa_supplicant build; it is
    // requested at group creation in `group_add_args`.
    Ok(out)
}

/// Arguments for `wpa_cli p2p_group_add` that start the receiver's group.
pub fn group_add_args(settings: &RadioSettings) -> Result<Vec<String>, RadioError> {
    settings.validate()?;
    let channel = settings.effective_channel();
    let mut args = vec![format!("freq={}", freq_mhz(settings.band, channel)?)];
    if settings.width >= Width::Mhz40 {
        args.push("ht40".into());
    }
    if settings.generation >= Generation::Wifi5 && settings.band != Band::Ghz2_4 {
        args.push("vht".into());
    }
    if settings.generation >= Generation::Wifi6 {
        args.push("he".into());
    }
    if settings.width >= Width::Mhz80 {
        args.push(format!("max_oper_chwidth={}", settings.width.mhz()));
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(band: Band, channel: Option<u16>, generation: Generation, width: Width) -> RadioSettings {
        RadioSettings { band, channel, generation, width, country: "US".into() }
    }

    #[test]
    fn frequencies() {
        assert_eq!(freq_mhz(Band::Ghz2_4, 6), Ok(2437));
        assert_eq!(freq_mhz(Band::Ghz5, 36), Ok(5180));
        assert_eq!(freq_mhz(Band::Ghz6, 37), Ok(6135));
        assert!(freq_mhz(Band::Ghz5, 38).is_err());
    }

    #[test]
    fn op_classes() {
        assert_eq!(op_class(Band::Ghz2_4, 11), Ok(81));
        assert_eq!(op_class(Band::Ghz5, 149), Ok(125));
        assert_eq!(op_class(Band::Ghz6, 5), Ok(131));
    }

    #[test]
    fn validation_rules() {
        assert!(RadioSettings::default().validate().is_ok());
        assert!(s(Band::Ghz2_4, Some(6), Generation::Wifi6, Width::Mhz40).validate().is_ok());
        assert!(matches!(
            s(Band::Ghz2_4, Some(6), Generation::Wifi5, Width::Mhz20).validate(),
            Err(RadioError::GenerationBand { .. })
        ));
        assert!(matches!(
            s(Band::Ghz2_4, Some(6), Generation::Wifi6, Width::Mhz80).validate(),
            Err(RadioError::WidthBand { .. })
        ));
        assert!(matches!(
            s(Band::Ghz6, Some(37), Generation::Wifi6, Width::Mhz320).validate(),
            Err(RadioError::WidthGeneration { .. })
        ));
        assert!(s(Band::Ghz6, Some(37), Generation::Wifi7, Width::Mhz320).validate().is_ok());
        assert_eq!(
            s(Band::Ghz5, Some(100), Generation::Wifi6, Width::Mhz80).validate(),
            Err(RadioError::DfsChannel(100))
        );
    }

    #[test]
    fn single_channel_concurrency_follows_router() {
        let sta = StaLink { band: Band::Ghz5, channel: 149 };
        let go = resolve_go_channel(&RadioSettings::default(), Some(sta), false).unwrap();
        assert!(go.forced_by_sta);
        assert_eq!(go.channel, 149);
        let go = resolve_go_channel(&RadioSettings::default(), Some(sta), true).unwrap();
        assert_eq!((go.channel, go.forced_by_sta), (36, false));
    }

    #[test]
    fn wpa_settings_for_wifi6_5ghz() {
        let kv = wpa_supplicant_settings(&RadioSettings::default(), "Living Room").unwrap();
        let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("p2p_pref_chan"), Some("115:36"));
        assert_eq!(get("p2p_go_vht"), Some("1"));
        assert_eq!(get("p2p_go_he"), Some("1"));
        assert_eq!(
            group_add_args(&RadioSettings::default()).unwrap(),
            ["freq=5180", "ht40", "vht", "he", "max_oper_chwidth=80"]
        );
    }

    #[test]
    fn psc() {
        assert!(is_psc(5) && is_psc(37) && !is_psc(1));
    }
}
