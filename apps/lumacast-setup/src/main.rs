//! LumaCast Setup for Windows: a standard install without an installer tool.
//!
//! * Installs for the current user into `%LOCALAPPDATA%\Programs\LumaCast`; no administrator
//!   rights are needed.
//! * Adds LumaCast to the Start menu and to Settings > Apps > Installed apps, with an uninstaller
//!   (a copy of this program, `uninstall.exe`).
//! * The LumaCast program is packed inside, deflate-compressed (see build.rs).
//!
//! `lumacast-setup.exe /uninstall` (or `uninstall.exe`) removes it again. Settings and the log in
//! `%APPDATA%\Lumacast` and `%LOCALAPPDATA%\Lumacast` are kept.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("LumaCast Setup is for Windows.");
}

#[cfg(windows)]
fn main() {
    windows_setup::main();
}

#[cfg(windows)]
mod windows_setup {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};

    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MESSAGEBOX_STYLE,
    };

    const VERSION: &str = include_str!("../../../VERSION");
    const PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lumacast.exe.deflate"));
    const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LumaCast";
    const TITLE: &str = "LumaCast Setup";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn main() {
        // SAFETY: once, at the start of the only thread that uses COM.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let uninstall = std::env::args().any(|a| a.eq_ignore_ascii_case("/uninstall"))
            || std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.eq_ignore_ascii_case("uninstall.exe")))
                .unwrap_or(false);
        let result = match install_dir() {
            None => Err("Windows didn't say where the user's programs go (LOCALAPPDATA).".into()),
            Some(dir) if uninstall => remove(&dir),
            Some(dir) => install(&dir),
        };
        if let Err(e) = result {
            message(&e, MB_OK | MB_ICONERROR);
        }
    }

    fn install(dir: &Path) -> Result<(), String> {
        let version = VERSION.trim();
        let question = format!(
            "Install LumaCast {version} for this Windows user?\n\nIt goes to {}, with an entry in the Start menu. \
             No administrator rights are needed.",
            dir.display()
        );
        if !ask(&question) {
            return Ok(());
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        let program = miniz_oxide::inflate::decompress_to_vec(PROGRAM).map_err(|_| "This setup file is damaged.".to_string())?;
        let exe = dir.join("lumacast.exe");
        std::fs::write(&exe, &program).map_err(|e| format!("Couldn't write {}: {e}\n\nIf LumaCast is open, close it and try again.", exe.display()))?;
        let uninstaller = dir.join("uninstall.exe");
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        if me != uninstaller {
            std::fs::copy(&me, &uninstaller).map_err(|e| format!("Couldn't write {}: {e}", uninstaller.display()))?;
        }
        if let Some(link) = start_menu_link() {
            shortcut(&link, &exe, dir).map_err(|e| format!("Couldn't add LumaCast to the Start menu: {e}"))?;
        }
        register(dir, &exe, &uninstaller, version, program.len())?;
        if ask("LumaCast is installed. Start it now?") {
            let _ = std::process::Command::new(&exe).current_dir(dir).spawn();
        }
        Ok(())
    }

    fn remove(dir: &Path) -> Result<(), String> {
        if !ask("Remove LumaCast from this PC?\n\nYour settings are kept.") {
            return Ok(());
        }
        let exe = dir.join("lumacast.exe");
        if exe.exists() {
            std::fs::remove_file(&exe).map_err(|_| "LumaCast is still open. Close it and try again.".to_string())?;
        }
        if let Some(link) = start_menu_link() {
            let _ = std::fs::remove_file(link);
        }
        // SAFETY: deletes only LumaCast's own key under the current user.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY)) };
        // This program runs from the folder, so the folder goes a moment after it closes.
        let script = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
        let _ = std::process::Command::new("cmd.exe").args(["/c", &script]).creation_flags(CREATE_NO_WINDOW).spawn();
        message("LumaCast is removed.", MB_OK | MB_ICONINFORMATION);
        Ok(())
    }

    fn install_dir() -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join("LumaCast"))
    }

    fn start_menu_link() -> Option<PathBuf> {
        let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
        Some(appdata.join(r"Microsoft\Windows\Start Menu\Programs\LumaCast.lnk"))
    }

    fn shortcut(link: &Path, exe: &Path, dir: &Path) -> windows::core::Result<()> {
        // SAFETY: COM is initialised in `main`; the strings live through each call.
        unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(exe.as_os_str()))?;
            shell.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
            shell.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
            shell.SetDescription(&HSTRING::from("Miracast receiver"))?;
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
        }
    }

    /// Settings > Apps > Installed apps.
    fn register(dir: &Path, exe: &Path, uninstaller: &Path, version: &str, size: usize) -> Result<(), String> {
        let text = [
            ("DisplayName", "LumaCast".to_string()),
            ("DisplayVersion", version.to_string()),
            ("Publisher", "LumaCast".to_string()),
            ("DisplayIcon", exe.display().to_string()),
            ("InstallLocation", dir.display().to_string()),
            ("UninstallString", format!("\"{}\" /uninstall", uninstaller.display())),
            ("URLInfoAbout", "https://github.com/Hojokaiser/lumacast".to_string()),
        ];
        for (name, value) in text {
            let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
            set(name, REG_SZ.0, data.as_ptr().cast(), (data.len() * 2) as u32)?;
        }
        let numbers = [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", (size / 1024) as u32)];
        for (name, value) in numbers {
            set(name, REG_DWORD.0, (&raw const value).cast(), 4)?;
        }
        Ok(())
    }

    fn set(name: &str, kind: u32, data: *const core::ffi::c_void, len: u32) -> Result<(), String> {
        // SAFETY: `data` points at `len` readable bytes for the duration of the call.
        let rc = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), &HSTRING::from(name), kind, Some(data), len) };
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Couldn't register LumaCast with Windows ({})", rc.0))
        }
    }

    fn ask(text: &str) -> bool {
        message(text, MB_YESNO | MB_ICONQUESTION) == IDYES.0
    }

    fn message(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
        // SAFETY: plain message box without an owner window.
        unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(TITLE), style).0 }
    }
}
