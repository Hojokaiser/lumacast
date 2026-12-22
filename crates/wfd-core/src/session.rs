//! WFD sink session state machine (RTSP M1–M16, sink side).
//!
//! The sink is the RTSP *client*: it opens the TCP connection to the source,
//! but the source sends the first request (M1).
//!
//! ```text
//! source -> sink  M1  OPTIONS               sink replies, then sends M2 OPTIONS
//! source -> sink  M3  GET_PARAMETER         sink reports its capabilities
//! source -> sink  M4  SET_PARAMETER         source picks formats, URL, UIBC
//! source -> sink  M5  SET_PARAMETER trigger SETUP / PLAY / PAUSE / TEARDOWN
//! sink   -> source M6 SETUP, M7 PLAY        media starts
//! source -> sink  M16 GET_PARAMETER (empty) keep-alive
//! ```

use std::collections::HashMap;

use crate::params::{self, AudioCodec, UibcCapability};
use crate::rtsp::Message;
use crate::video::{self, VideoLimits, VideoMode};

pub const WFD_REQUIRE: &str = "org.wfa.wfd1.0";
const SINK_PUBLIC: &str = "org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER";

#[derive(Debug, Clone)]
pub struct SinkConfig {
    /// Local UDP port that receives the RTP/MPEG-TS stream.
    pub rtp_port: u16,
    pub video: VideoLimits,
    pub audio: bool,
    /// Also offer AAC-LC sound (48 kHz stereo) next to the mandatory LPCM.
    pub aac: bool,
    /// Offer the UIBC back-channel (keyboard/mouse from the receiver to the source).
    pub uibc: bool,
}

impl Default for SinkConfig {
    fn default() -> Self {
        Self { rtp_port: 1028, video: VideoLimits::default(), audio: true, aac: false, uibc: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaParams {
    pub rtp_port: u16,
    pub video: Option<VideoMode>,
    pub audio: Option<AudioCodec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Write this message to the RTSP connection.
    Send(Message),
    /// Start receiving and decoding the stream.
    StartMedia(MediaParams),
    StopMedia,
    /// The source offered a UIBC channel (connect once it is enabled).
    UibcAvailable(UibcCapability),
    UibcEnabled(bool),
    /// The session is over; close the connection.
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    AwaitingOptions,
    Negotiating,
    SettingUp,
    Starting,
    Playing,
    Paused,
    TearingDown,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Options,
    Setup,
    Play,
    Pause,
    Teardown,
    IdrRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Setup,
    Play,
    Pause,
    Teardown,
}

pub struct WfdSink {
    cfg: SinkConfig,
    source_host: String,
    state: State,
    next_cseq: u32,
    pending: HashMap<u32, Pending>,
    presentation_url: Option<String>,
    session_id: Option<String>,
    video: Option<VideoMode>,
    audio: Option<AudioCodec>,
}

impl WfdSink {
    pub fn new(cfg: SinkConfig, source_host: impl Into<String>) -> Self {
        Self {
            cfg,
            source_host: source_host.into(),
            state: State::AwaitingOptions,
            next_cseq: 1,
            pending: HashMap::new(),
            presentation_url: None,
            session_id: None,
            video: None,
            audio: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The video mode the source chose in M4 (used to scale UIBC coordinates).
    pub fn negotiated_video(&self) -> Option<VideoMode> {
        self.video
    }

    /// Feeds one message received from the source.
    pub fn handle(&mut self, msg: Message) -> Vec<Event> {
        let mut events = Vec::new();
        match msg.method() {
            Some(method) => self.on_request(method, &msg, &mut events),
            None => self.on_response(&msg, &mut events),
        }
        events
    }

    /// Ends the session from the receiver side (e.g. the user pressed "Disconnect").
    pub fn teardown(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        if self.session_id.is_some() && self.state != State::Closed {
            self.trigger(Trigger::Teardown, &mut events);
        } else {
            self.state = State::Closed;
            events.push(Event::Closed);
        }
        events
    }

    /// Asks the source for a fresh IDR frame, e.g. after packet loss corrupted the picture.
    pub fn request_idr(&mut self) -> Option<Message> {
        if self.state != State::Playing {
            return None;
        }
        Some(
            self.new_request("SET_PARAMETER", "rtsp://localhost/wfd1.0", Pending::IdrRequest)
                .with_body("text/parameters", "wfd_idr_request\r\n"),
        )
    }

    fn on_request(&mut self, method: &str, msg: &Message, events: &mut Vec<Event>) {
        let cseq = msg.cseq().unwrap_or(0);
        match method {
            "OPTIONS" => {
                events.push(Event::Send(reply(cseq).with_header("Public", SINK_PUBLIC)));
                if self.state == State::AwaitingOptions {
                    self.state = State::Negotiating;
                    let m2 = self
                        .new_request("OPTIONS", "*", Pending::Options)
                        .with_header("Require", WFD_REQUIRE);
                    events.push(Event::Send(m2));
                }
            }
            "GET_PARAMETER" => {
                let names = params::parse_names(&msg.body_text());
                let response = if names.is_empty() {
                    reply(cseq) // M16 keep-alive
                } else {
                    let body = params::format_values(names.iter().map(|n| (n.as_str(), self.capability(n))));
                    reply(cseq).with_body("text/parameters", body)
                };
                events.push(Event::Send(response));
            }
            "SET_PARAMETER" => self.on_set_parameter(cseq, msg, events),
            _ => events.push(Event::Send(
                Message::response(501, "Not Implemented").with_header("CSeq", cseq.to_string()),
            )),
        }
    }

    fn on_set_parameter(&mut self, cseq: u32, msg: &Message, events: &mut Vec<Event>) {
        let mut side_events = Vec::new();
        let mut triggers = Vec::new();

        for (name, value) in params::parse_values(&msg.body_text()) {
            match name.as_str() {
                "wfd_trigger_method" => match value.to_ascii_uppercase().as_str() {
                    "SETUP" => triggers.push(Trigger::Setup),
                    "PLAY" => triggers.push(Trigger::Play),
                    "PAUSE" => triggers.push(Trigger::Pause),
                    "TEARDOWN" => triggers.push(Trigger::Teardown),
                    _ => {}
                },
                "wfd_presentation_URL" => {
                    self.presentation_url = value
                        .split_whitespace()
                        .next()
                        .filter(|u| *u != "none")
                        .map(str::to_owned);
                }
                "wfd_video_formats" => self.video = video::parse_selected_format(&value),
                "wfd_audio_codecs" => self.audio = params::parse_audio_codec(&value),
                "wfd_uibc_capability" => {
                    if let Some(cap) = UibcCapability::parse(&value) {
                        side_events.push(Event::UibcAvailable(cap));
                    }
                }
                "wfd_uibc_setting" => {
                    side_events.push(Event::UibcEnabled(value.eq_ignore_ascii_case("enable")));
                }
                _ => {}
            }
        }

        events.push(Event::Send(reply(cseq)));
        events.extend(side_events);
        for trigger in triggers {
            self.trigger(trigger, events);
        }
    }

    fn trigger(&mut self, trigger: Trigger, events: &mut Vec<Event>) {
        let url = self.media_url();
        let request = match trigger {
            Trigger::Setup => {
                self.state = State::SettingUp;
                self.new_request("SETUP", &url, Pending::Setup).with_header(
                    "Transport",
                    format!("RTP/AVP/UDP;unicast;client_port={}", self.cfg.rtp_port),
                )
            }
            Trigger::Play => self.new_request("PLAY", &url, Pending::Play),
            Trigger::Pause => self.new_request("PAUSE", &url, Pending::Pause),
            Trigger::Teardown => {
                self.state = State::TearingDown;
                self.new_request("TEARDOWN", &url, Pending::Teardown)
            }
        };
        events.push(Event::Send(request));
    }

    fn on_response(&mut self, msg: &Message, events: &mut Vec<Event>) {
        let Some(kind) = msg.cseq().and_then(|c| self.pending.remove(&c)) else {
            return;
        };
        let ok = msg.status().is_some_and(|c| (200..300).contains(&c));

        match kind {
            Pending::Options | Pending::IdrRequest => {}
            Pending::Setup if ok => {
                self.session_id = msg
                    .header("Session")
                    .map(|s| s.split(';').next().unwrap_or(s).trim().to_owned());
                self.state = State::Starting;
                let url = self.media_url();
                let play = self.new_request("PLAY", &url, Pending::Play);
                events.push(Event::Send(play));
            }
            Pending::Play if ok => {
                let resumed = self.state == State::Paused;
                self.state = State::Playing;
                if !resumed {
                    events.push(Event::StartMedia(MediaParams {
                        rtp_port: self.cfg.rtp_port,
                        video: self.video,
                        audio: self.audio,
                    }));
                }
            }
            Pending::Pause if ok => self.state = State::Paused,
            Pending::Pause => {}
            Pending::Teardown => self.close(events),
            Pending::Setup | Pending::Play => self.close(events),
        }
    }

    fn close(&mut self, events: &mut Vec<Event>) {
        self.state = State::Closed;
        events.push(Event::StopMedia);
        events.push(Event::Closed);
    }

    fn capability(&self, name: &str) -> String {
        match name {
            "wfd_video_formats" => video::sink_video_formats(&self.cfg.video),
            // LPCM 48 kHz stereo is mandatory. AAC-LC (48 kHz stereo) only when the media
            // backend can play it; HE-AAC and other AAC profiles are never offered.
            "wfd_audio_codecs" if self.cfg.audio && self.cfg.aac => "AAC 00000001 00, LPCM 00000002 00".into(),
            "wfd_audio_codecs" if self.cfg.audio => "LPCM 00000002 00".into(),
            "wfd_client_rtp_ports" => format!("RTP/AVP/UDP;unicast {} 0 mode=play", self.cfg.rtp_port),
            "wfd_uibc_capability" if self.cfg.uibc => {
                "input_category_list=GENERIC, HIDC;generic_cap_list=Keyboard, Mouse;\
                 hidc_cap_list=Keyboard/USB, Mouse/USB;port=none"
                    .into()
            }
            "wfd_connector_type" => "05".into(),
            // wfd_content_protection (no HDCP), wfd_display_edid, wfd_coupled_sink,
            // microsoft_* / intel_* extensions and anything unknown.
            _ => "none".into(),
        }
    }

    fn media_url(&self) -> String {
        self.presentation_url
            .clone()
            .unwrap_or_else(|| format!("rtsp://{}/wfd1.0/streamid=0", self.source_host))
    }

    fn new_request(&mut self, method: &str, uri: &str, pending: Pending) -> Message {
        let cseq = self.next_cseq;
        self.next_cseq += 1;
        self.pending.insert(cseq, pending);
        let mut msg = Message::request(method, uri).with_header("CSeq", cseq.to_string());
        if let (Some(session), false) = (&self.session_id, matches!(method, "OPTIONS" | "SETUP")) {
            msg = msg.with_header("Session", session.clone());
        }
        msg
    }
}

fn reply(cseq: u32) -> Message {
    Message::ok().with_header("CSeq", cseq.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::parse_values;

    fn sent(events: &[Event]) -> Vec<&Message> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Send(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    fn source_request(method: &str, cseq: u32, body: &str) -> Message {
        let msg = Message::request(method, "rtsp://localhost/wfd1.0").with_header("CSeq", cseq.to_string());
        if body.is_empty() {
            msg
        } else {
            msg.with_body("text/parameters", body)
        }
    }

    #[test]
    fn full_session_m1_to_teardown() {
        let mut sink = WfdSink::new(SinkConfig::default(), "192.168.1.10");

        // M1 -> reply + M2
        let ev = sink.handle(Message::request("OPTIONS", "*").with_header("CSeq", "1").with_header("Require", WFD_REQUIRE));
        let out = sent(&ev);
        assert_eq!(out[0].status(), Some(200));
        assert_eq!(out[0].cseq(), Some(1));
        assert!(out[0].header("Public").unwrap().contains("org.wfa.wfd1.0"));
        assert_eq!(out[1].method(), Some("OPTIONS"));
        let m2_cseq = out[1].cseq().unwrap();
        assert!(sink.handle(Message::ok().with_header("CSeq", m2_cseq.to_string())).is_empty());

        // M3
        let ev = sink.handle(source_request(
            "GET_PARAMETER",
            2,
            "wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_client_rtp_ports\r\nmicrosoft_cursor\r\n",
        ));
        let values = parse_values(&sent(&ev)[0].body_text());
        assert_eq!(values.len(), 4);
        assert_eq!(values[2].1, "RTP/AVP/UDP;unicast 1028 0 mode=play");
        assert_eq!(values[3], ("microsoft_cursor".into(), "none".into()));

        // M4
        let ev = sink.handle(source_request(
            "SET_PARAMETER",
            3,
            "wfd_video_formats: 00 00 02 10 00000080 00000000 00000000 00 0000 0000 00 none none\r\n\
             wfd_audio_codecs: AAC 00000001 00\r\n\
             wfd_presentation_URL: rtsp://192.168.1.10/wfd1.0/streamid=0 none\r\n\
             wfd_uibc_capability: input_category_list=GENERIC;generic_cap_list=Keyboard, Mouse;hidc_cap_list=none;port=7239\r\n",
        ));
        assert_eq!(sent(&ev)[0].status(), Some(200));
        assert!(ev.iter().any(|e| matches!(e, Event::UibcAvailable(c) if c.port == Some(7239))));
        assert_eq!(sink.negotiated_video().unwrap().height, 1080);

        // M5 SETUP trigger -> reply + M6
        let ev = sink.handle(source_request("SET_PARAMETER", 4, "wfd_trigger_method: SETUP\r\n"));
        let out = sent(&ev);
        assert_eq!(out[0].status(), Some(200));
        let setup = out[1];
        assert_eq!(setup.method(), Some("SETUP"));
        assert_eq!(setup.uri(), Some("rtsp://192.168.1.10/wfd1.0/streamid=0"));
        assert_eq!(setup.header("Transport"), Some("RTP/AVP/UDP;unicast;client_port=1028"));

        // M6 reply -> M7 PLAY with session
        let ev = sink.handle(
            Message::ok()
                .with_header("CSeq", setup.cseq().unwrap().to_string())
                .with_header("Session", "6B8B4567;timeout=30")
                .with_header("Transport", "RTP/AVP/UDP;unicast;client_port=1028;server_port=5000"),
        );
        let play = sent(&ev)[0].clone();
        assert_eq!(play.method(), Some("PLAY"));
        assert_eq!(play.header("Session"), Some("6B8B4567"));

        // M7 reply -> media starts
        let ev = sink.handle(Message::ok().with_header("CSeq", play.cseq().unwrap().to_string()));
        assert_eq!(
            ev,
            vec![Event::StartMedia(MediaParams {
                rtp_port: 1028,
                video: sink.negotiated_video(),
                audio: Some(AudioCodec::Aac),
            })]
        );
        assert_eq!(sink.state(), State::Playing);
        assert!(sink.request_idr().is_some());

        // M16 keep-alive
        let ev = sink.handle(source_request("GET_PARAMETER", 6, ""));
        let ka = sent(&ev)[0];
        assert_eq!((ka.status(), ka.cseq()), (Some(200), Some(6)));
        assert!(ka.body.is_empty());

        // Source-triggered teardown
        let ev = sink.handle(source_request("SET_PARAMETER", 7, "wfd_trigger_method: TEARDOWN\r\n"));
        let teardown = sent(&ev)[1].clone();
        assert_eq!(teardown.method(), Some("TEARDOWN"));
        assert_eq!(teardown.header("Session"), Some("6B8B4567"));
        let ev = sink.handle(Message::ok().with_header("CSeq", teardown.cseq().unwrap().to_string()));
        assert_eq!(ev, vec![Event::StopMedia, Event::Closed]);
        assert_eq!(sink.state(), State::Closed);
    }

    #[test]
    fn disabled_features_report_none() {
        let cfg = SinkConfig { audio: false, uibc: false, ..SinkConfig::default() };
        let mut sink = WfdSink::new(cfg, "10.0.0.1");
        let ev = sink.handle(source_request("GET_PARAMETER", 2, "wfd_audio_codecs\r\nwfd_uibc_capability\r\n"));
        let values = parse_values(&sent(&ev)[0].body_text());
        assert!(values.iter().all(|(_, v)| v == "none"));
    }

    #[test]
    fn failed_setup_closes_session() {
        let mut sink = WfdSink::new(SinkConfig::default(), "10.0.0.1");
        let ev = sink.handle(source_request("SET_PARAMETER", 4, "wfd_trigger_method: SETUP\r\n"));
        let setup_cseq = sent(&ev)[1].cseq().unwrap();
        let ev = sink.handle(Message::response(454, "Session Not Found").with_header("CSeq", setup_cseq.to_string()));
        assert!(ev.contains(&Event::Closed));
    }
}
