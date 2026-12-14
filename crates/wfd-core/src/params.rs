//! `text/parameters` bodies used by GET_PARAMETER / SET_PARAMETER.

/// Parameter names from a GET_PARAMETER body (one per line).
pub fn parse_names(body: &str) -> Vec<String> {
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `name: value` pairs from a SET_PARAMETER body or a GET_PARAMETER reply.
pub fn parse_values(body: &str) -> Vec<(String, String)> {
    body.lines()
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_owned(), v.trim().to_owned()))
        })
        .collect()
}

pub fn format_values<'a>(values: impl IntoIterator<Item = (&'a str, String)>) -> String {
    let mut out = String::new();
    for (k, v) in values {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(&v);
        out.push_str("\r\n");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Lpcm,
    Ac3,
}

/// Reads the codec the source picked from `wfd_audio_codecs` in M4.
pub fn parse_audio_codec(value: &str) -> Option<AudioCodec> {
    match value.split_whitespace().next()?.to_ascii_uppercase().as_str() {
        "AAC" => Some(AudioCodec::Aac),
        "LPCM" => Some(AudioCodec::Lpcm),
        "AC3" => Some(AudioCodec::Ac3),
        _ => None,
    }
}

/// The UIBC capability the source selected (from `wfd_uibc_capability` in M4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UibcCapability {
    pub generic: bool,
    pub hidc: bool,
    /// TCP port on the source that the sink connects to for sending input.
    pub port: Option<u16>,
}

impl UibcCapability {
    pub fn parse(value: &str) -> Option<Self> {
        if value.trim().eq_ignore_ascii_case("none") {
            return None;
        }
        let mut cap = Self::default();
        for part in value.split(';') {
            let Some((k, v)) = part.split_once('=') else { continue };
            match k.trim() {
                "input_category_list" => {
                    for category in v.split(',') {
                        match category.trim().to_ascii_uppercase().as_str() {
                            "GENERIC" => cap.generic = true,
                            "HIDC" => cap.hidc = true,
                            _ => {}
                        }
                    }
                }
                "port" => cap.port = v.trim().parse().ok(),
                _ => {}
            }
        }
        Some(cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values_with_colons_in_value() {
        let v = parse_values("wfd_presentation_URL: rtsp://10.0.0.2/wfd1.0/streamid=0 none\r\n");
        assert_eq!(v[0].0, "wfd_presentation_URL");
        assert_eq!(v[0].1, "rtsp://10.0.0.2/wfd1.0/streamid=0 none");
    }

    #[test]
    fn parses_uibc() {
        let cap = UibcCapability::parse(
            "input_category_list=GENERIC, HIDC;generic_cap_list=Keyboard, Mouse;hidc_cap_list=Mouse/USB;port=7239",
        )
        .unwrap();
        assert!(cap.generic && cap.hidc);
        assert_eq!(cap.port, Some(7239));
        assert!(UibcCapability::parse("none").is_none());
    }

    #[test]
    fn parses_audio() {
        assert_eq!(parse_audio_codec("AAC 00000001 00"), Some(AudioCodec::Aac));
        assert_eq!(parse_audio_codec("none"), None);
    }
}
