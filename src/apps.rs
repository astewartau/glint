//! "Open with": the installed applications (from their `.desktop` files) that
//! can open a file, and launching one with it.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::path::Path;
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::OnceLock;

#[derive(Clone)]
pub struct App {
    pub name: String,
    exec: String,
    mime_types: Vec<String>,
}

/// Apps for `path`: those declaring its type, then other image apps.
pub struct Choices {
    pub matching: Vec<App>,
    pub other: Vec<App>,
}

#[cfg(target_os = "linux")]
fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut dirs = vec![std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))];
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').map(PathBuf::from));
    dirs
}

#[cfg(target_os = "linux")]
/// The MIME type for a file, from its extension and the shared MIME database.
fn mime_type(path: &Path) -> Option<String> {
    static GLOBS: OnceLock<HashMap<String, String>> = OnceLock::new();
    let globs = GLOBS.get_or_init(|| {
        let mut map = HashMap::new();
        for dir in data_dirs().iter().rev() {
            let Ok(text) = std::fs::read_to_string(dir.join("mime/globs2")) else { continue };
            // Lines are `weight:type:glob`, highest weight first; keep the first seen.
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                let mut parts = line.splitn(3, ':');
                let (_, Some(mime), Some(glob)) = (parts.next(), parts.next(), parts.next()) else {
                    continue;
                };
                let glob = glob.split(':').next().unwrap_or(glob);
                if let Some(ext) = glob.strip_prefix("*.") {
                    map.entry(ext.to_ascii_lowercase()).or_insert_with(|| mime.to_string());
                }
            }
        }
        map
    });
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    globs.get(&ext).cloned()
}

#[cfg(target_os = "linux")]
/// All visible applications, keyed by desktop file id (earlier dirs win).
fn installed() -> &'static Vec<App> {
    static APPS: OnceLock<Vec<App>> = OnceLock::new();
    APPS.get_or_init(|| {
        let mut by_id: HashMap<String, Option<App>> = HashMap::new();
        for dir in data_dirs() {
            let Ok(entries) = std::fs::read_dir(dir.join("applications")) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                if by_id.contains_key(&id) {
                    continue;
                }
                // A hidden entry still shadows the same id further down.
                by_id.insert(id.clone(), parse(&path).filter(|_| id != "glint.desktop"));
            }
        }
        let mut apps: Vec<App> = by_id.into_values().flatten().collect();
        apps.sort_by_key(|a| a.name.to_lowercase());
        apps
    })
}

#[cfg(target_os = "linux")]
fn parse(path: &Path) -> Option<App> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let (mut name, mut exec, mut mime, mut try_exec) = (None, None, Vec::new(), None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        match key.trim() {
            "Type" if value.trim() != "Application" => return None,
            "NoDisplay" | "Hidden" if value.trim() == "true" => return None,
            "Name" => name = Some(value.trim().to_string()),
            "Exec" => exec = Some(value.trim().to_string()),
            "TryExec" => try_exec = Some(value.trim().to_string()),
            "MimeType" => {
                mime = value.split(';').filter(|s| !s.is_empty()).map(String::from).collect()
            }
            _ => {}
        }
    }
    if let Some(t) = try_exec {
        if !program_exists(&t) {
            return None;
        }
    }
    Some(App { name: name?, exec: exec?, mime_types: mime })
}

#[cfg(target_os = "linux")]
fn program_exists(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).exists();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// Elsewhere, hand the file to the system's default app.
#[cfg(not(target_os = "linux"))]
pub fn for_file(_path: &Path) -> Choices {
    let exec = if cfg!(target_os = "macos") { "open %f" } else { "explorer %f" };
    let app = App { name: "Default app".into(), exec: exec.into(), mime_types: Vec::new() };
    Choices { matching: vec![app], other: Vec::new() }
}

#[cfg(target_os = "linux")]
pub fn for_file(path: &Path) -> Choices {
    let mime = mime_type(path);
    let (mut matching, mut other) = (Vec::new(), Vec::new());
    for app in installed() {
        if mime.as_ref().is_some_and(|m| app.mime_types.contains(m)) {
            matching.push(app.clone());
        } else if app.mime_types.iter().any(|m| m.starts_with("image/")) {
            other.push(app.clone());
        }
    }
    Choices { matching, other }
}

/// Starts `app` with `file`, detached from glint.
pub fn launch(app: &App, file: &Path) -> Result<(), String> {
    let file = file.to_string_lossy().into_owned();
    let mut args = Vec::new();
    let mut used = false;
    for token in split_exec(&app.exec) {
        match token.as_str() {
            "%f" | "%F" | "%u" | "%U" => {
                args.push(file.clone());
                used = true;
            }
            // Icon, name and location codes, and deprecated ones, are dropped.
            "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            _ => args.push(token.replace("%%", "%")),
        }
    }
    if !used {
        args.push(file);
    }
    let (program, rest) = args.split_first().ok_or("empty Exec line")?;
    Command::new(program)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("couldn't start {}: {e}", app.name))
}

/// Splits an Exec line into arguments, honouring the spec's double quotes
/// and backslash escapes.
fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !quoted => {
                if any || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            _ => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        args.push(cur);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::split_exec;

    #[test]
    fn splits_exec_lines() {
        assert_eq!(split_exec("gimp-3.2 %U"), ["gimp-3.2", "%U"]);
        assert_eq!(
            split_exec(r#"/usr/bin/flatpak run --command=darktable org.darktable.Darktable %U"#),
            ["/usr/bin/flatpak", "run", "--command=darktable", "org.darktable.Darktable", "%U"]
        );
        assert_eq!(
            split_exec(r#""/opt/My App/bin/app" --title "a \"b\"" %f"#),
            ["/opt/My App/bin/app", "--title", r#"a "b""#, "%f"]
        );
        assert_eq!(split_exec(r#"app """#), ["app", ""]);
    }
}
