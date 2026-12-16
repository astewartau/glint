#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app;
mod apps;
mod cr3;
mod decode;
mod raw;
mod settings;
mod thumbs;
mod workers;

use std::path::{Path, PathBuf};

/// Long side decoded for the first image, before the screen size is known.
const FIRST_TARGET: u32 = 2560;

/// The images in `dir`, in natural order ("img2" before "img10").
fn list(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    !p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                        && decode::is_image(p)
                })
                .collect()
        })
        .unwrap_or_default();
    paths.sort_by(|a, b| {
        natord::compare_ignore_case(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    paths
}

/// `glint --check FILE...`: decode each file without a window and report the
/// result and time taken, for testing formats and speed.
fn check(files: &[PathBuf]) {
    for f in files {
        let t = std::time::Instant::now();
        let full = decode::load(f, FIRST_TARGET, decode::Mode::Full);
        let full_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let thumb = decode::thumbnail(f, thumbs::SIZE);
        let thumb_ms = t.elapsed().as_secs_f64() * 1000.0;
        match (full, thumb) {
            (Ok(l), Ok(th)) => println!(
                "ok    {:>7.1} ms  thumb {:>6.1} ms  {}x{} (texture {}x{}{}, thumb {}x{})  {}",
                full_ms, thumb_ms, l.full[0], l.full[1], l.image.size[0], l.image.size[1],
                if l.complete { "" } else { ", reduced" }, th.size[0], th.size[1],
                f.display()
            ),
            (Err(e), _) | (_, Err(e)) => println!("FAIL  {e}  {}", f.display()),
        }
    }
}

/// When the process started, for `GLINT_TIMING=1`.
pub static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Whether `dir` is on a network or FUSE mount (NAS shares, rclone, sshfs),
/// where every read is slow and costs bandwidth.
fn on_network(dir: &Path) -> bool {
    let Ok(dir) = std::fs::canonicalize(dir) else {
        return false;
    };
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    // The mount with the longest mount point containing `dir` is the one it's on.
    let mut best: Option<(usize, String)> = None;
    for line in mounts.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let Some(sep) = fields.iter().position(|f| *f == "-") else { continue };
        let (Some(point), Some(fstype)) = (fields.get(4), fields.get(sep + 1)) else { continue };
        let point = point.replace("\\040", " ");
        if dir.starts_with(&point) && best.as_ref().is_none_or(|(len, _)| point.len() > *len) {
            best = Some((point.len(), fstype.to_string()));
        }
    }
    best.is_some_and(|(_, fs)| {
        fs.starts_with("fuse")
            || ["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "afs", "ceph", "glusterfs"]
                .contains(&fs.as_str())
    })
}

fn main() -> eframe::Result {
    START.get_or_init(std::time::Instant::now);
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if args.first().is_some_and(|a| a.as_os_str() == "--apps") {
        // What the "Open with" menu would offer for each file.
        for f in &args[1..] {
            let c = apps::for_file(f);
            let names = |v: &[apps::App]| v.iter().map(|a| a.name.clone()).collect::<Vec<_>>().join(", ");
            println!("{}\n  for this type: {}\n  more apps: {}", f.display(), names(&c.matching), names(&c.other));
        }
        return Ok(());
    }
    if args.first().is_some_and(|a| a.as_os_str() == "--check") {
        check(&args[1..]);
        return Ok(());
    }
    let arg = args.into_iter().next();
    let target = arg.unwrap_or_else(|| PathBuf::from("."));

    let dir = if target.is_dir() {
        target.clone()
    } else {
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf()
    };
    let network = on_network(&dir);
    let (mut paths, current) = if target.is_dir() {
        (list(&target), 0)
    } else {
        let dir = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut paths = list(dir);
        let name = target.file_name();
        let idx = match paths.iter().position(|p| p.file_name() == name) {
            Some(i) => i,
            None => {
                // Opened explicitly, so show it even with an unknown extension.
                paths.insert(0, target.clone());
                0
            }
        };
        (paths, idx)
    };
    paths.shrink_to_fit();

    // Start decoding before the window exists, so the two overlap.
    let workers = workers::Workers::start(paths.clone(), FIRST_TARGET, network);
    if !paths.is_empty() {
        workers.want_images(vec![current]);
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("glint")
            .with_app_id("glint")
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([320.0, 240.0])
            .with_transparent(true),
        vsync: true,
        ..Default::default()
    };
    eframe::run_native(
        "glint",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::Viewer::new(&cc.egui_ctx, paths, current, workers, network)))
        }),
    )
}
