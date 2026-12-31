//! Development tool: pretends to be a Windows PC casting over MICE.
//!
//! Connects to a receiver on TCP 7250, sends SOURCE_READY, runs the RTSP source
//! side (M1–M7) and streams a GStreamer test pattern as RTP/MPEG-TS.
//!
//!   cargo run -p lumacast-receiver --example fake_source -- 127.0.0.1 [seconds]
//!
//! Needs gst-launch-1.0 with x264enc (gstreamer1.0-plugins-ugly).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wfd_core::rtsp::{Decoder, Message};

const RTSP_PORT: u16 = 7236;

struct Rtsp {
    stream: TcpStream,
    decoder: Decoder,
    cseq: u32,
}

impl Rtsp {
    async fn send(&mut self, msg: Message) -> Result<()> {
        println!("-> {:?}", msg.start);
        self.stream.write_all(&msg.to_bytes()).await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<Message> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(msg) = self.decoder.next_message()? {
                println!("<- {:?}", msg.start);
                return Ok(msg);
            }
            let n = self.stream.read(&mut buf).await?;
            if n == 0 {
                bail!("receiver closed RTSP");
            }
            self.decoder.push(&buf[..n]);
        }
    }

    async fn request(&mut self, method: &str, uri: &str, body: Option<&str>) -> Result<Message> {
        self.cseq += 1;
        let mut msg = Message::request(method, uri).with_header("CSeq", self.cseq.to_string());
        if let Some(body) = body {
            msg = msg.with_body("text/parameters", body);
        }
        self.send(msg).await?;
        let reply = self.recv().await?;
        if reply.status() != Some(200) {
            bail!("{method} failed: {:?}", reply.start);
        }
        Ok(reply)
    }

    async fn answer(&mut self, extra: &[(&str, String)]) -> Result<Message> {
        let req = self.recv().await?;
        let mut reply = Message::ok().with_header("CSeq", req.cseq().unwrap_or(0).to_string());
        for (k, v) in extra {
            reply = reply.with_header(k, v.clone());
        }
        self.send(reply).await?;
        Ok(req)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let receiver = args.next().unwrap_or_else(|| "127.0.0.1".into());
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(15);

    let listener = TcpListener::bind(("0.0.0.0", RTSP_PORT)).await.context("binding 7236")?;
    let mut mice = TcpStream::connect((receiver.as_str(), mice::MICE_PORT)).await.context("connecting to 7250")?;
    let name: Vec<u8> = "FAKE-PC".encode_utf16().flat_map(u16::to_be_bytes).collect();
    let ready = mice::Message::new(mice::Command::SourceReady)
        .with_tlv(mice::tlv::FRIENDLY_NAME, name)
        .with_tlv(mice::tlv::RTSP_PORT, RTSP_PORT.to_be_bytes())
        .with_tlv(mice::tlv::SOURCE_ID, [7u8; 16]);
    mice.write_all(&ready.encode()?).await?;
    println!("sent SOURCE_READY, waiting for the receiver's RTSP connection");

    let (stream, peer) = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await??;
    println!("receiver connected from {peer}");
    let mut rtsp = Rtsp { stream, decoder: Decoder::new(), cseq: 0 };

    // M1, then the receiver's M2
    rtsp.request("OPTIONS", "*", None).await?;
    rtsp.answer(&[("Public", "org.wfa.wfd1.0, SETUP, TEARDOWN, PLAY, PAUSE, GET_PARAMETER, SET_PARAMETER".into())])
        .await?;
    // M3
    let caps = rtsp
        .request(
            "GET_PARAMETER",
            "rtsp://localhost/wfd1.0",
            Some("wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_client_rtp_ports\r\nwfd_uibc_capability\r\n"),
        )
        .await?;
    println!("receiver capabilities:\n{}", caps.body_text());
    let rtp_port: u16 = wfd_core::params::parse_values(&caps.body_text())
        .into_iter()
        .find(|(k, _)| k == "wfd_client_rtp_ports")
        .and_then(|(_, v)| v.split_whitespace().nth(1).and_then(|p| p.parse().ok()))
        .unwrap_or(1028);
    // M4: 1280x720p30 (CEA bit 5), AAC
    let host = peer.ip();
    rtsp.request(
        "SET_PARAMETER",
        "rtsp://localhost/wfd1.0",
        Some(&format!(
            "wfd_video_formats: 00 00 02 04 00000020 00000000 00000000 00 0000 0000 00 none none\r\n\
             wfd_audio_codecs: AAC 00000001 00\r\n\
             wfd_presentation_URL: rtsp://{host}/wfd1.0/streamid=0 none\r\n\
             wfd_client_rtp_ports: RTP/AVP/UDP;unicast {rtp_port} 0 mode=play\r\n"
        )),
    )
    .await?;
    // M5 trigger SETUP, then answer M6 SETUP and M7 PLAY
    rtsp.request("SET_PARAMETER", "rtsp://localhost/wfd1.0", Some("wfd_trigger_method: SETUP\r\n")).await?;
    rtsp.answer(&[
        ("Session", "6B8B4567;timeout=30".into()),
        ("Transport", format!("RTP/AVP/UDP;unicast;client_port={rtp_port};server_port=5000")),
    ])
    .await?;
    rtsp.answer(&[("Session", "6B8B4567".into())]).await?;

    // FAKE_VIDEO=1920x1080@60 and FAKE_PATTERN=ball (any videotestsrc pattern) for load tests.
    let video = std::env::var("FAKE_VIDEO").unwrap_or_else(|_| "1280x720@30".into());
    let (size, fps) = video.split_once('@').unwrap_or((video.as_str(), "30"));
    let (width, height) = size.split_once('x').unwrap_or(("1280", "720"));
    let pattern = std::env::var("FAKE_PATTERN").unwrap_or_else(|_| "smpte".into());
    let pipeline = format!(
        "videotestsrc is-live=true pattern={pattern} ! video/x-raw,width={width},height={height},framerate={fps}/1 \
         ! timeoverlay font-desc=\"Sans 36\" ! x264enc tune=zerolatency speed-preset=ultrafast key-int-max=60 bitrate=8000 \
         ! video/x-h264,profile=constrained-baseline ! mpegtsmux name=mux alignment=7 \
         ! rtpmp2tpay ! udpsink host={host} port={rtp_port} \
         audiotestsrc is-live=true volume=0.05 ! audio/x-raw,rate=48000,channels=2 ! audioconvert ! avenc_aac ! aacparse ! mux."
    );
    println!("streaming test pattern to {host}:{rtp_port} for {seconds} s");
    let mut gst = tokio::process::Command::new("gst-launch-1.0")
        .args(["-q", "-e"])
        .args(shell_split(&pipeline))
        .kill_on_drop(true)
        .spawn()
        .context("starting gst-launch-1.0")?;

    tokio::time::sleep(Duration::from_secs(seconds)).await;
    gst.kill().await.ok();

    // End like Windows: STOP_PROJECTION on 7250
    let stop = mice::Message::stop_projection("FAKE-PC", Some(&[7u8; 16]));
    mice.write_all(&stop.encode()?).await?;
    println!("sent STOP_PROJECTION");
    tokio::time::sleep(Duration::from_millis(500)).await;
    Ok(())
}

/// Splits a gst-launch description into arguments, keeping quoted parts together.
fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
