//! One-time setup so phones can cast to this Linux PC (Linux only).
//!
//! Phones only list a receiver that answers Wi-Fi Direct searches with a Wi-Fi Display
//! IE. On Linux that means configuring the host's wpa_supplicant over the system D-Bus,
//! which only root may do by default, and NetworkManager has no API for it. So the app
//! asks once, with the desktop's normal admin password prompt (polkit / `pkexec`), to
//! install a D-Bus policy that lets **this user** talk to wpa_supplicant.
//!
//! In the Flatpak this runs `pkexec` on the host through `flatpak-spawn --host`
//! (needs `--talk-name=org.freedesktop.Flatpak`). Turning phone casting off removes the file.

use std::process::Command;

use anyhow::{bail, Context, Result};

/// Where the policy goes on the host.
pub const POLICY_PATH: &str = "/etc/dbus-1/system.d/io.github.lumacast.Lumacast.conf";

/// Installs (or, with `enable == false`, removes) the D-Bus policy. Blocks while the
/// password prompt is open; call it off the UI thread.
pub fn set_phone_casting(enable: bool) -> Result<()> {
    let user = current_user()?;
    let mut cmd = if in_flatpak() {
        let mut c = Command::new("flatpak-spawn");
        c.args(["--host", "pkexec"]);
        c
    } else {
        Command::new("pkexec")
    };
    cmd.args(["/bin/sh", "-c", SCRIPT, "lumacast-setup", if enable { "enable" } else { "disable" }, POLICY_PATH]);
    cmd.arg(policy(&user));
    let out = cmd.output().context("couldn't ask for the admin password (pkexec)")?;
    match out.status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 = the user cancelled or wasn't allowed, 127 = no polkit agent.
        Some(126) => bail!("the password prompt was cancelled"),
        Some(127) => bail!("no password prompt is available; run this instead: {}", manual_command(enable)),
        _ => {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            if err.is_empty() {
                bail!("setup failed; run this instead: {}", manual_command(enable))
            }
            bail!("{err}; run this instead: {}", manual_command(enable))
        }
    }
}

/// The same setup as one terminal command, for systems without a polkit agent.
pub fn manual_command(enable: bool) -> String {
    let verb = if enable { "enable-phones" } else { "disable-phones" };
    if in_flatpak() {
        format!("flatpak run io.github.lumacast.Lumacast {verb}")
    } else if let Some(appimage) = std::env::var_os("APPIMAGE") {
        format!("\"{}\" {verb}", appimage.to_string_lossy())
    } else {
        format!("lumacast {verb}")
    }
}

/// Runs as root through pkexec: writes or removes the policy, then makes the
/// bus re-read its configuration (works for dbus-daemon and dbus-broker).
const SCRIPT: &str = r#"set -e
action="$1"; path="$2"; policy="$3"
if [ "$action" = enable ]; then
  mkdir -p "$(dirname "$path")"
  printf '%s\n' "$policy" > "$path.tmp"
  chmod 644 "$path.tmp"
  mv -f "$path.tmp" "$path"
else
  rm -f "$path"
fi
busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null 2>&1 \
  || dbus-send --system --type=method_call --dest=org.freedesktop.DBus / org.freedesktop.DBus.ReloadConfig >/dev/null 2>&1 \
  || true
"#;

/// The policy: this user may configure wpa_supplicant and hear its signals.
pub fn policy(user: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<!-- Installed by LunaCast so phones can cast to this PC over Wi-Fi Direct.
     Remove it by turning "Phones & Win + K" off in LunaCast, or delete this file. -->
<busconfig>
  <policy user="{user}">
    <allow send_destination="fi.w1.wpa_supplicant1"/>
    <allow receive_sender="fi.w1.wpa_supplicant1" receive_type="signal"/>
  </policy>
</busconfig>"#
    )
}

fn in_flatpak() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

/// The login name, checked so it can't break out of the XML attribute.
pub(crate) fn current_user() -> Result<String> {
    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).context("can't tell which user is logged in")?;
    if user.is_empty() || !user.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        bail!("unusual user name {user:?}; ask your administrator to install {POLICY_PATH}");
    }
    Ok(user)
}

/// True when a D-Bus error means "not allowed" (the policy isn't installed).
pub fn is_access_denied(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.to_string().contains("AccessDenied"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_names_the_user() {
        let p = policy("alice");
        assert!(p.contains(r#"<policy user="alice">"#));
        assert!(p.contains(r#"send_destination="fi.w1.wpa_supplicant1""#));
    }

    /// The root script itself, pointed at a temp folder instead of /etc.
    #[test]
    fn script_writes_and_removes_the_policy() {
        let dir = std::env::temp_dir().join(format!("lumacast-setup-{}", std::process::id()));
        let path = dir.join("system.d/io.github.lumacast.Lumacast.conf");
        let run = |action: &str| {
            let status = Command::new("/bin/sh")
                .args(["-c", SCRIPT, "lumacast-setup", action, path.to_str().unwrap(), &policy("alice")])
                .status()
                .unwrap();
            assert!(status.success());
        };
        run("enable");
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written.trim_end(), policy("alice"));
        run("disable");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn access_denied_is_recognised() {
        let e = anyhow::anyhow!("org.freedesktop.DBus.Error.AccessDenied: Rejected send message").context("setting WFDIEs");
        assert!(is_access_denied(&e));
        assert!(!is_access_denied(&anyhow::anyhow!("wpa_supplicant does not manage wlan0")));
    }
}
