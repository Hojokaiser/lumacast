//! Android 11+: starts the discovery helper from the app itself, without a PC.
//!
//! The helper needs adb-shell rights. With Wireless debugging switched on, Android runs an
//! adb server on the device; this module is an adb client for that server, over 127.0.0.1
//! only. The first time, Android wants a pairing code; after that it knows LumaCast's key
//! (kept in the app's private folder). Devices that offer plain network debugging on port
//! 5555 (many TVs) ask "Allow debugging?" on screen instead.
//!
//! The ports are found by trying local ones: they change every time, and Android doesn't let
//! apps read them.

use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use libadb::keys::rsa::rand_core::OsRng;
use libadb::keys::{store, AdbKey, KeyName};
use libadb::pairing::{pair, PairingError};
use libadb::shell::v2 as shell_v2;
use libadb::tls::{TlsClientConfig, TlsIdentity};
use libadb::transport::runtime::{Runtime, Tokio};
use libadb::transport::tls::MaybeTls;
use libadb::{Connection, ConnectionConfig, Feature, HostBanner};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

/// Plain network debugging.
pub const CLASSIC_PORT: u16 = 5555;
/// Wireless debugging and pairing listen on ports the kernel picks, all above this.
const FIRST_DYNAMIC_PORT: u16 = 30_000;
const LOCALHOST: &str = "127.0.0.1";

/// Starts the helper detached from the adb connection and prints its first log lines.
/// The helper's full name never appears as one word, or `pkill -f` would kill this shell too.
pub const START_HELPER: &str = "P=io.github.lumacast; pkill -f \"$P.Helper\"; \
A=$(pm path $P.Lumacast | head -n 1 | cut -d: -f2); L=/data/local/tmp/lumacast-helper.log; \
CLASSPATH=$A nohup setsid app_process / $P.Helper </dev/null >$L 2>&1 & \
sleep 3; cat /data/local/tmp/lumacast-helper.log";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    /// Wireless debugging: accepts paired keys only.
    Wireless,
    /// Network debugging: asks on screen.
    Classic,
}

/// Result of trying a pairing code.
#[derive(Debug, PartialEq, Eq)]
pub enum Paired {
    Yes,
    WrongCode,
    /// No pairing screen is open.
    NoPairingScreen,
}

pub struct SelfAdb {
    key: AdbKey,
    tls: TlsClientConfig,
}

/// Whether LumaCast has a key Android may already know.
pub fn has_key(dir: &Path) -> bool {
    dir.join("adbkey").exists()
}

/// Makes the key file. libadb would do it, but it saves a new key with a hard link, which
/// Android refuses to every app ("Permission denied (os error 13)"). A rename is allowed.
fn create_key(dir: &Path, name: KeyName<'_>) -> Result<()> {
    let key = AdbKey::generate(&mut OsRng, name).map_err(|e| anyhow!("{e}"))?;
    let pem = key.to_pkcs8_pem().map_err(|e| anyhow!("{e}"))?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let unfinished = dir.join("adbkey.new");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let save = || -> std::io::Result<()> {
        let mut file = options.open(&unfinished)?;
        std::io::Write::write_all(&mut file, pem.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&unfinished, dir.join("adbkey"))
    };
    save().with_context(|| format!("saving LumaCast's debugging key in {}", dir.display()))
}

impl SelfAdb {
    pub fn open(dir: &Path) -> Result<Self> {
        let name = KeyName::new("LumaCast@this-device").map_err(|e| anyhow!("{e}"))?;
        if !has_key(dir) {
            create_key(dir, name)?;
        }
        let key = store::load_or_generate(dir, &mut OsRng, name).map_err(|e| anyhow!("{e}"))?;
        let identity = TlsIdentity::from_key(&key, &mut OsRng).map_err(|e| anyhow!("{e}"))?;
        let tls = TlsClientConfig::adb(&identity).map_err(|e| anyhow!("{e}"))?;
        Ok(Self { key, tls })
    }

    /// Tries the code on every local port that could be the pairing screen's.
    pub async fn pair(&self, ports: &[u16], code: &str) -> Result<Paired> {
        for &port in ports {
            let Ok(socket) = Tokio::connect_tcp(LOCALHOST, port).await else { continue };
            let mut transport = MaybeTls::plain(socket);
            let mut rng = OsRng;
            let attempt = pair(&mut transport, &self.tls, &self.key, code, &mut rng);
            match timeout(Duration::from_secs(4), attempt).await {
                Ok(Ok(_)) => return Ok(Paired::Yes),
                Ok(Err(PairingError::WrongCode)) => return Ok(Paired::WrongCode),
                // Some other program's port, or it didn't answer.
                Ok(Err(_)) | Err(_) => {}
            }
        }
        Ok(Paired::NoPairingScreen)
    }

    /// Runs `command` as the adb shell user and returns what it printed.
    pub async fn shell(&mut self, port: u16, command: &str, limit: Duration) -> Result<String> {
        let run = async {
            let socket = Tokio::connect_tcp(LOCALHOST, port).await.map_err(|e| anyhow!("{e}"))?;
            let mut conn = Connection::connect_tls(
                MaybeTls::plain(socket),
                &mut self.key,
                HostBanner::Features(&[Feature::ShellV2]),
                ConnectionConfig::new(),
                &self.tls,
            )
            .await
            .map_err(|e| anyhow!("{e}"))
            .context("Android refused the connection")?;
            let mut rx = [0u8; 16 * 1024];
            let out = shell_v2::exec(&mut conn, command, &mut rx).await.map_err(|e| anyhow!("{e}"))?;
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            Ok(text)
        };
        timeout(limit, run).await.unwrap_or_else(|_| bail!("Android didn't answer in time"))
    }
}

/// Every local TCP port in the range that accepts connections.
pub async fn open_ports(first: u16, last: u16) -> Vec<u16> {
    const AT_ONCE: usize = 200;
    let mut ports = first..=last;
    let mut tries = JoinSet::new();
    let mut open = Vec::new();
    loop {
        while tries.len() < AT_ONCE {
            let Some(port) = ports.next() else { break };
            tries.spawn(async move {
                let connect = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
                matches!(timeout(Duration::from_millis(500), connect).await, Ok(Ok(_))).then_some(port)
            });
        }
        match tries.join_next().await {
            Some(result) => open.extend(result.ok().flatten()),
            None => break,
        }
    }
    open.sort_unstable();
    open
}

pub async fn dynamic_ports() -> Vec<u16> {
    open_ports(FIRST_DYNAMIC_PORT, u16::MAX).await
}

/// The first of `ports` that is an adb server, and the kind.
pub async fn find_server(ports: &[u16]) -> Option<(u16, Server)> {
    for &port in ports {
        if let Ok(Ok(Some(server))) = timeout(Duration::from_secs(1), identify(port)).await {
            return Some((port, server));
        }
    }
    None
}

/// Says hello in the adb protocol: wireless debugging answers STLS, the classic kind AUTH
/// (or CNXN when it trusts everyone).
async fn identify(port: u16) -> std::io::Result<Option<Server>> {
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    socket.write_all(&hello()).await?;
    let mut command = [0u8; 4];
    socket.read_exact(&mut command).await?;
    Ok(match &command {
        b"STLS" => Some(Server::Wireless),
        b"AUTH" | b"CNXN" => Some(Server::Classic),
        _ => None,
    })
}

fn hello() -> Vec<u8> {
    let banner = b"host::";
    let command = u32::from_le_bytes(*b"CNXN");
    let sum: u32 = banner.iter().map(|b| u32::from(*b)).sum();
    let mut packet = Vec::new();
    for word in [command, 0x0100_0001, 256 * 1024, banner.len() as u32, sum, !command] {
        packet.extend_from_slice(&word.to_le_bytes());
    }
    packet.extend_from_slice(banner);
    packet
}

/// The six digits out of what was typed ("123 456" is fine).
pub fn clean_code(typed: &str) -> Option<String> {
    let digits: String = typed.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn codes_are_six_digits() {
        assert_eq!(clean_code(" 123 456\n").as_deref(), Some("123456"));
        assert_eq!(clean_code("12345"), None);
        assert_eq!(clean_code("12a456"), None);
    }

    /// `pkill -f` matches whole command lines, so the start command must not match itself.
    #[test]
    fn start_command_does_not_kill_its_own_shell() {
        assert!(!START_HELPER.contains("io.github.lumacast.Helper"));
        assert!(START_HELPER.contains("$P.Helper"));
    }

    #[tokio::test]
    async fn tells_adb_servers_from_other_ports() {
        async fn server(reply: &'static [u8]) -> u16 {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            tokio::spawn(async move {
                loop {
                    let (mut s, _) = l.accept().await.unwrap();
                    let mut hello = [0u8; 30];
                    if s.read_exact(&mut hello).await.is_ok() {
                        assert_eq!(&hello[..4], b"CNXN");
                        assert_eq!(&hello[24..], b"host::");
                        let _ = s.write_all(reply).await;
                    }
                }
            });
            port
        }
        let web = server(b"HTTP/1.1 400").await;
        let wireless = server(b"STLS\0\0\0\x01").await;
        let classic = server(b"AUTH\x01\0\0\0").await;
        assert_eq!(find_server(&[web]).await, None);
        assert_eq!(find_server(&[web, wireless]).await, Some((wireless, Server::Wireless)));
        assert_eq!(find_server(&[classic]).await, Some((classic, Server::Classic)));

        let lo = web.min(wireless).min(classic);
        let hi = web.max(wireless).max(classic);
        let open = open_ports(lo, hi).await;
        assert!([web, wireless, classic].iter().all(|p| open.contains(p)));
    }

    /// Android remembers the key, so it must stay the same, and only LumaCast may read it.
    #[test]
    fn key_is_made_once_and_kept_private() {
        let dir = std::env::temp_dir().join(format!("lumacast-key-{}", std::process::id()));
        SelfAdb::open(&dir).unwrap();
        let first = std::fs::read(dir.join("adbkey")).unwrap();
        SelfAdb::open(&dir).unwrap();
        assert_eq!(first, std::fs::read(dir.join("adbkey")).unwrap());
        assert!(!dir.join("adbkey.new").exists());
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(dir.join("adbkey")).unwrap());
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_skips_ports_that_are_something_else() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let _ = s.write_all(b"not tls at all, sorry").await;
            }
        });
        let dir = std::env::temp_dir().join(format!("lumacast-adb-{}", std::process::id()));
        let adb = SelfAdb::open(&dir).unwrap();
        assert!(has_key(&dir));
        assert_eq!(adb.pair(&[port], "123456").await.unwrap(), Paired::NoPairingScreen);
        let _ = std::fs::remove_dir_all(dir);
    }
}
