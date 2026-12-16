//! Copying to the clipboard and showing a file in the system's file manager.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use crate::decode;

/// One clipboard for the whole run. On Linux the copied data is served by
/// glint itself, so it has to outlive the copy; a clipboard manager (Klipper
/// on KDE) keeps it after glint closes.
fn clipboard() -> Result<std::sync::MutexGuard<'static, arboard::Clipboard>, String> {
    static CLIP: OnceLock<Option<Mutex<arboard::Clipboard>>> = OnceLock::new();
    CLIP.get_or_init(|| arboard::Clipboard::new().ok().map(Mutex::new))
        .as_ref()
        .ok_or_else(|| "the clipboard isn't available".to_string())?
        .lock()
        .map_err(|_| "the clipboard is busy".to_string())
}

/// Copies the image at full resolution, keeping any transparency.
pub fn copy_image(path: &Path) -> Result<(), String> {
    let img = decode::full_rgba(path)?;
    let (w, h) = img.dimensions();
    clipboard()?
        .set_image(arboard::ImageData {
            width: w as usize,
            height: h as usize,
            bytes: img.into_raw().into(),
        })
        .map_err(|e| e.to_string())
}

pub fn copy_text(text: &str) -> Result<(), String> {
    clipboard()?.set_text(text).map_err(|e| e.to_string())
}

/// Opens the folder holding `path` with the file selected.
pub fn show_in_folder(path: &Path) -> Result<(), String> {
    let path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let spawn = |cmd: &mut Command| {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    if cfg!(target_os = "macos") {
        return spawn(Command::new("open").arg("-R").arg(&path));
    }
    if cfg!(windows) {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(&path);
        return spawn(Command::new("explorer").arg(arg));
    }
    // The freedesktop file-manager interface selects the file (Dolphin,
    // Nautilus, Nemo and others); fall back to just opening the folder.
    let uri = url::Url::from_file_path(&path)
        .map_err(|_| "unusual path".to_string())?
        .to_string();
    let selected = Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{uri}"))
        .arg("string:")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if selected {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(&path);
    spawn(Command::new("xdg-open").arg(dir))
}
