//! Automatic updates on Windows: looks for a newer version, checks the file and swaps the
//! executable while the panel is closed. Nothing about the user or the PC is sent.
use crate::model::Shared;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

const SITE: &str = "https://media.ardenivo.com";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_SIZE: u64 = 50 << 20;
const TEST: bool = cfg!(feature = "prueba");
const FIRST_CHECK: Duration = Duration::from_secs(if TEST { 4 } else { 60 });
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// `--comprobar 1.2.3` ends well only if this executable is that version.
pub const CHECK_ARG: &str = "--comprobar";
/// `--esperar <pid>` waits for the copy being replaced to end.
pub const WAIT_ARG: &str = "--esperar";

/// Version already downloaded and waiting for the panel to be closed.
static READY: Mutex<Option<String>> = Mutex::new(None);

pub fn ready() -> Option<String> {
    READY.lock().ok()?.clone()
}

/// In the panel, which learns it from the background process.
pub fn set_ready(version: Option<String>) {
    if let Ok(mut ready) = READY.lock() {
        *ready = version;
    }
}

#[derive(Deserialize)]
struct Release {
    version: String,
    sha256: String,
}

fn parse(v: &str) -> Option<[u32; 3]> {
    let mut parts = v.split('.').map(|p| p.parse().ok());
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

fn is_newer(other: &str, own: &str) -> bool {
    matches!((parse(other), parse(own)), (Some(a), Some(b)) if a > b)
}

/// Handles the arguments used between versions. Returns the exit code when there is nothing else to do.
pub fn handle_args() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    if let Some(v) = value(CHECK_ARG) {
        return Some(if v == VERSION { 0 } else { 3 });
    }
    if let Some(pid) = value(WAIT_ARG).and_then(|p| p.parse().ok()) {
        unsafe {
            if let Ok(old) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(old, 15_000);
                let _ = CloseHandle(old);
            }
        }
    }
    None
}

/// The curl that Windows 10 and 11 include, with TLS checked by the system.
fn fetch(url: &str, to: Option<&Path>) -> Option<Vec<u8>> {
    let curl = PathBuf::from(std::env::var_os("SystemRoot")?).join(r"System32\curl.exe");
    let mut cmd = Command::new(curl);
    cmd.args(["--fail", "--silent", "--proto", if TEST { "=http,https" } else { "=https" }]);
    cmd.args(["--connect-timeout", "15", "--max-time", "600", "--max-filesize", &MAX_SIZE.to_string()]);
    if let Some(to) = to {
        cmd.arg("--output").arg(to);
    }
    let out = cmd.arg(url).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn site() -> String {
    std::env::var("PULSO_SITIO").ok().filter(|_| TEST).unwrap_or_else(|| SITE.to_owned())
}

/// Downloads a newer version next to the executable. It is kept only if its hash matches and it
/// starts on this PC saying it is that version, which also makes update loops impossible.
fn download(new: &Path) -> Option<String> {
    let site = site();
    let release: Release = serde_json::from_slice(&fetch(&format!("{site}/pulso/version.json"), None)?).ok()?;
    if !is_newer(&release.version, VERSION) {
        return None;
    }
    let ok = fetch(&format!("{site}/descargas/Pulso.exe?v={}", release.version), Some(new)).is_some()
        && std::fs::read(new).is_ok_and(|b| {
            let hash: String = Sha256::digest(&b).iter().map(|b| format!("{b:02x}")).collect();
            hash == release.sha256
        })
        && starts(new, &release.version);
    if !ok {
        let _ = std::fs::remove_file(new);
        return None;
    }
    Some(release.version)
}

fn starts(exe: &Path, version: &str) -> bool {
    let Ok(mut child) = Command::new(exe).args([CHECK_ARG, version]).spawn() else { return false };
    let limit = Instant::now() + Duration::from_secs(20);
    while Instant::now() < limit {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Windows lets a running executable be renamed, so the new one takes its name and place.
fn swap(exe: &Path, new: &Path, old: &Path) -> bool {
    let _ = std::fs::remove_file(old);
    if std::fs::rename(exe, old).is_err() {
        return false;
    }
    let pid = std::process::id().to_string();
    let started = std::fs::rename(new, exe).is_ok()
        && Command::new(exe).args(["--segundo-plano", WAIT_ARG, &pid]).spawn().is_ok();
    if !started {
        let _ = std::fs::remove_file(exe);
        let _ = std::fs::rename(old, exe);
    }
    started
}

/// A game or a video in full screen. Automatic tests do not wait for the user to finish theirs.
fn busy() -> bool {
    crate::platform::fullscreen_monitor().is_some() && !(TEST && std::env::var_os("PULSO_SIN_FOCO").is_some())
}

/// `quit` closes this copy in order; the new one is already waiting for that.
pub fn start(shared: Arc<Shared>, quit: impl Fn() + Send + 'static) {
    let Ok(exe) = std::env::current_exe() else { return };
    let (new, old) = (exe.with_file_name("pulso-nuevo.exe"), exe.with_file_name("pulso-anterior.exe"));
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        let _ = std::fs::remove_file(&old);
        loop {
            let on = shared.settings.lock().is_ok_and(|s| s.auto_update);
            if on && let Some(version) = download(&new) {
                if let Ok(mut ready) = READY.lock() {
                    *ready = Some(version);
                }
                // Never under the user's eyes nor during a game.
                while shared.panel_open.load(Ordering::Relaxed) || busy() {
                    std::thread::sleep(Duration::from_secs(1));
                }
                if swap(&exe, &new, &old) {
                    return quit();
                }
                if let Ok(mut ready) = READY.lock() {
                    *ready = None;
                }
            }
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_higher_versions_are_newer() {
        assert!(is_newer("0.1.10", "0.1.9") && is_newer("1.0.0", "0.9.9"));
        for v in ["0.1.1", "0.1.0", "", "0.2", "0.1.2.1", "x.y.z"] {
            assert!(!is_newer(v, "0.1.1"), "{v}");
        }
    }
}
