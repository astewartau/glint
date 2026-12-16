mod app;
mod decode;
mod raw;
mod thumbs;
mod workers;

use std::path::{Path, PathBuf};

/// Textures larger than this on either side are shrunk (most GPUs allow 16384).
const MAX_TEXTURE: u32 = 16384;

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

fn main() -> eframe::Result {
    let arg = std::env::args_os().nth(1).map(PathBuf::from);
    let target = arg.unwrap_or_else(|| PathBuf::from("."));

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
    let workers = workers::Workers::start(paths.clone(), MAX_TEXTURE);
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
        Box::new(move |cc| Ok(Box::new(app::Viewer::new(&cc.egui_ctx, paths, current, workers)))),
    )
}
