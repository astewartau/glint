use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use egui::{
    pos2, vec2, Align2, Color32, Context, CornerRadius, FontId, Key, PointerButton,
    Pos2, Rect, Sense, Stroke, StrokeKind, TextureFilter, TextureHandle, TextureOptions,
    TextureWrapMode, Vec2, ViewportCommand,
};

use crate::{actions, apps};
use crate::settings::{Backdrop, Settings};
use crate::workers::{Done, Workers};

const STRIP_HEIGHT: f32 = 88.0;
const CELL: Vec2 = vec2(76.0, 64.0);
/// How quickly a flung pan slows down at the default glide length.
const FRICTION: f32 = 5.5;
const MAX_SCALE: f32 = 64.0;
/// Full images kept in memory on each side of the current one.
const KEEP: usize = 3;
/// The same on a network folder, where every read is expensive.
const KEEP_NETWORK: usize = 1;

enum Slot {
    Loading,
    Ready {
        tex: TextureHandle,
        full: [u32; 2],
        /// Whether the texture has all the detail the file has.
        complete: bool,
        /// Whether a full-resolution reload has been asked for.
        upgrading: bool,
    },
    Failed(String),
}

enum ThumbSlot {
    Requested,
    Ready(TextureHandle),
    Failed,
}

/// Where zooming pivots: a fixed image point under a fixed screen point.
#[derive(Clone, Copy)]
struct Anchor {
    screen: Pos2,
    image: Vec2,
}

pub struct Viewer {
    paths: Vec<PathBuf>,
    current: usize,
    workers: Workers,
    images: HashMap<usize, Slot>,
    thumbs: HashMap<usize, ThumbSlot>,

    // View, in points. `offset` is the image centre relative to the view centre;
    // `scale` is image pixels to physical screen pixels (1.0 = 100%).
    scale: f32,
    target_scale: f32,
    offset: Vec2,
    target_offset: Vec2,
    anchor: Option<Anchor>,
    velocity: Vec2,
    fit: bool,

    settings: Settings,
    settings_open: bool,
    /// "Open with" choices for the image they were found for.
    open_with: Option<(usize, apps::Choices)>,
    /// A short message at the bottom of the window, and when it appeared.
    toast: Option<(String, Instant)>,
    /// A small repeating checkerboard, made on first use.
    checker: Option<TextureHandle>,
    /// When the zoom last changed (for the fading zoom readout), and the
    /// image and scale last seen, to tell zooming apart from changing image.
    zoom_changed: Option<Instant>,
    last_zoom: (usize, f32),
    /// A message from a background task (copying), shown as a toast.
    pending_toast: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// The folder is on a network mount: preload less, thumbnail only what's visible.
    network: bool,
    /// The direction last moved through the folder, so loading runs ahead of it.
    forward: bool,

    strip_x: f32,
    strip_target: f32,
    strip_user_until: Option<Instant>,

    last_nav: Instant,
    title: String,
    target_set: bool,
    timed: bool,
}

/// A rotating arc, the usual loading indicator. `t` is the time in seconds.
fn spinner(painter: &egui::Painter, center: Pos2, radius: f32, width: f32, color: Color32, t: f32) {
    let start = t * 5.0;
    let sweep = 4.2;
    let points: Vec<Pos2> = (0..=28)
        .map(|k| {
            let a = start + sweep * k as f32 / 28.0;
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(width, color)));
}

fn texture_options() -> TextureOptions {
    TextureOptions {
        magnification: TextureFilter::Linear,
        minification: TextureFilter::Linear,
        wrap_mode: TextureWrapMode::ClampToEdge,
        mipmap_mode: Some(TextureFilter::Linear),
    }
}

impl Viewer {
    pub fn new(
        ctx: &Context,
        paths: Vec<PathBuf>,
        current: usize,
        workers: Workers,
        network: bool,
    ) -> Self {
        workers.set_context(ctx.clone());
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::TRANSPARENT;
        // Menus and the settings window: dark and slightly see-through.
        visuals.window_fill = Color32::from_rgba_premultiplied(24, 24, 28, 238);
        ctx.set_visuals(visuals);
        ctx.style_mut(|style| style.interaction.selectable_labels = false);
        let mut v = Viewer {
            paths,
            current,
            workers,
            images: HashMap::new(),
            thumbs: HashMap::new(),
            scale: 1.0,
            target_scale: 1.0,
            offset: Vec2::ZERO,
            target_offset: Vec2::ZERO,
            anchor: None,
            velocity: Vec2::ZERO,
            fit: true,
            settings: Settings::load(),
            settings_open: false,
            open_with: None,
            toast: None,
            checker: None,
            zoom_changed: None,
            last_zoom: (usize::MAX, 0.0),
            pending_toast: Default::default(),
            network,
            forward: true,
            strip_x: 0.0,
            strip_target: 0.0,
            strip_user_until: None,
            last_nav: Instant::now(),
            title: String::new(),
            target_set: false,
            timed: false,
        };
        v.request_around();
        v
    }

    fn len(&self) -> usize {
        self.paths.len()
    }

    /// Asks for the current image and its neighbours, ahead in the direction of travel first.
    fn request_around(&mut self) {
        let n = self.len();
        if n == 0 {
            return;
        }
        let mut order = vec![self.current];
        let keep = if self.network { KEEP_NETWORK } else { KEEP };
        for d in 1..=keep.min(n / 2 + 1) {
            let (next, prev) = ((self.current + d) % n, (self.current + n - d % n) % n);
            if self.forward {
                order.extend([next, prev]);
            } else {
                order.extend([prev, next]);
            }
        }
        order.dedup();
        for &i in &order {
            self.images.entry(i).or_insert(Slot::Loading);
        }
        // Drop images that have fallen out of range.
        let keep: Vec<usize> = order.clone();
        let evict: Vec<usize> = self
            .images
            .keys()
            .copied()
            .filter(|i| !keep.contains(i))
            .collect();
        for i in evict {
            self.images.remove(&i);
            self.workers.forget_image(i);
        }
        self.workers.want_images(order);
        self.workers.set_thumb_center(self.current);
    }

    fn go(&mut self, idx: usize) {
        if self.len() == 0 || idx == self.current {
            return;
        }
        self.current = idx;
        self.fit = true;
        self.anchor = None;
        self.velocity = Vec2::ZERO;
        self.offset = Vec2::ZERO;
        self.target_offset = Vec2::ZERO;
        self.scale = 0.0; // snapped to the fit size on the next frame
        self.last_nav = Instant::now();
        self.strip_user_until = None;
        self.request_around();
    }

    fn step(&mut self, delta: isize) {
        let n = self.len() as isize;
        if n == 0 {
            return;
        }
        let i = self.current as isize + delta;
        let i = if self.settings.wrap_around { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
        self.forward = delta > 0;
        self.go(i as usize);
    }

    /// Thumbnails wait while the photo being looked at is still loading.
    fn pause_thumbs_while_loading(&self) {
        self.workers.pause_thumbs(self.current_loading().is_some());
    }

    /// What is still loading for the photo being looked at, if anything.
    fn current_loading(&self) -> Option<&'static str> {
        if self.paths.is_empty() {
            return None;
        }
        match self.images.get(&self.current) {
            Some(Slot::Loading) | None => Some("Loading"),
            Some(Slot::Ready { upgrading: true, .. }) => Some("Loading full resolution"),
            _ => None,
        }
    }

    fn receive(&mut self, ctx: &Context) {
        while let Ok(done) = self.workers.done.try_recv() {
            match done {
                Done::Image { idx, result } => {
                    if !self.images.contains_key(&idx) {
                        continue; // navigated away meanwhile
                    }
                    let was_ready = matches!(self.images.get(&idx), Some(Slot::Ready { .. }));
                    if let Ok(l) = &result {
                        if idx == self.current && !was_ready {
                            self.replace_placeholder(l.full);
                        }
                    }
                    let slot = match result {
                        Ok(l) => Slot::Ready {
                            tex: ctx.load_texture(format!("img{idx}"), l.image, texture_options()),
                            full: l.full,
                            complete: l.complete,
                            upgrading: false,
                        },
                        Err(e) => match self.images.get_mut(&idx) {
                            // A failed full-resolution reload keeps what is already
                            // shown, and isn't tried again.
                            Some(Slot::Ready { complete, upgrading, .. }) => {
                                *complete = true;
                                *upgrading = false;
                                continue;
                            }
                            _ => Slot::Failed(e),
                        },
                    };
                    self.images.insert(idx, slot);
                }
                Done::Thumb { idx, image } => {
                    let slot = match image {
                        Some(img) => {
                            ThumbSlot::Ready(ctx.load_texture(format!("th{idx}"), img, texture_options()))
                        }
                        None => ThumbSlot::Failed,
                    };
                    self.thumbs.insert(idx, slot);
                }
            }
        }
    }

    /// Keeps the view steady when the full image replaces its enlarged thumbnail.
    fn replace_placeholder(&mut self, full: [u32; 2]) {
        self.last_zoom = (usize::MAX, 0.0); // not a zoom the user made
        if self.fit {
            self.scale = 0.0; // snap to the new fit size
            return;
        }
        if let Some(ThumbSlot::Ready(t)) = self.thumbs.get(&self.current) {
            let ratio = t.size_vec2().x / full[0] as f32;
            self.scale *= ratio;
            self.target_scale *= ratio;
            if let Some(a) = &mut self.anchor {
                a.image /= ratio;
            }
        }
    }

    /// The current image's full size, from the image or else its thumbnail's shape.
    fn current_size(&self) -> Option<Vec2> {
        match self.images.get(&self.current) {
            Some(Slot::Ready { full, .. }) => Some(vec2(full[0] as f32, full[1] as f32)),
            _ => match self.thumbs.get(&self.current) {
                Some(ThumbSlot::Ready(t)) => Some(t.size_vec2()),
                _ => None,
            },
        }
    }

    fn fit_scale(&self, view: Rect, size: Vec2, ppp: f32) -> f32 {
        let s = (view.width() * ppp / size.x).min(view.height() * ppp / size.y);
        // Small images stay at 100% rather than being blown up, unless asked.
        if !self.settings.enlarge_small
            && matches!(self.images.get(&self.current), Some(Slot::Ready { .. }))
        {
            s.min(1.0)
        } else {
            s
        }
    }

    fn zoom_by(&mut self, factor: f32, at: Pos2, view: Rect, size: Vec2, ppp: f32) {
        let min = (self.fit_scale(view, size, ppp) * 0.25).min(0.05);
        let target = (self.target_scale * factor).clamp(min, MAX_SCALE);
        self.zoom_to(target, at, view, ppp);
    }

    fn zoom_to(&mut self, target: f32, at: Pos2, view: Rect, ppp: f32) {
        // Keep the image point under `at` fixed while the zoom animates.
        let image = (at - view.center() - self.offset) / (self.scale / ppp);
        self.anchor = Some(Anchor { screen: at, image });
        self.target_scale = target;
        self.fit = false;
        self.velocity = Vec2::ZERO;
    }

    fn fit_view(&mut self) {
        self.fit = true;
        self.anchor = None;
        self.velocity = Vec2::ZERO;
        self.target_offset = Vec2::ZERO;
    }

    /// The nearest offset that keeps the image centred where it is smaller
    /// than the view, and the view covered where it is larger.
    fn constrain(&self, offset: Vec2, view: Rect, size: Vec2, ppp: f32) -> Vec2 {
        let shown = size * (self.target_scale / ppp);
        let slack = ((shown - view.size()) / 2.0).max(Vec2::ZERO);
        vec2(offset.x.clamp(-slack.x, slack.x), offset.y.clamp(-slack.y, slack.y))
    }

    /// Advances animations; returns whether anything is still moving.
    fn animate(&mut self, dt: f32, view: Rect, size: Vec2, ppp: f32, dragging: bool) -> bool {
        if self.fit {
            self.target_scale = self.fit_scale(view, size, ppp);
            self.target_offset = Vec2::ZERO;
        }
        if self.scale <= 0.0 {
            // A new image appears at its resting size, not zooming in from nothing.
            self.scale = self.target_scale;
            self.offset = self.target_offset;
            return false;
        }
        let k = 1.0 - (-self.settings.animation_speed * dt).exp();
        let mut moving = false;

        // Ease in log space, so zooming in and out feel equally smooth.
        let ratio = self.target_scale / self.scale;
        if (ratio - 1.0).abs() > 1e-4 {
            self.scale *= ratio.powf(k);
            moving = true;
        } else {
            self.scale = self.target_scale;
        }

        if let Some(a) = self.anchor {
            self.offset = a.screen - view.center() - a.image * (self.scale / ppp);
            self.target_offset = a.screen - view.center() - a.image * (self.target_scale / ppp);
            if !moving {
                self.anchor = None;
            }
        } else if dragging {
            // The drag itself moves the image; momentum applies after letting go.
            self.target_offset = self.offset;
        } else if self.velocity.length() > 5.0 {
            self.offset += self.velocity * dt;
            self.target_offset = self.offset;
            self.velocity *= (-FRICTION / self.settings.glide_length * dt).exp();
            // A fling stops at the edges rather than throwing the image away.
            let limited = self.constrain(self.offset, view, size, ppp);
            if limited.x != self.offset.x {
                self.velocity.x = 0.0;
            }
            if limited.y != self.offset.y {
                self.velocity.y = 0.0;
            }
            moving = true;
        } else {
            self.velocity = Vec2::ZERO;
            if !dragging {
                self.target_offset = self.constrain(self.target_offset, view, size, ppp);
            }
            let d = self.target_offset - self.offset;
            if d.length() > 0.2 {
                self.offset += d * k;
                moving = true;
            } else {
                self.offset = self.target_offset;
            }
        }
        moving
    }

    /// Asks for full resolution once the image is shown larger than its texture.
    /// On a network folder the quick preview is always followed by the full
    /// image; elsewhere the full image is only loaded when zoomed past the
    /// screen-sized one.
    fn upgrade_if_zoomed(&mut self) {
        let shown = self.scale.max(self.target_scale);
        let network = self.network;
        if let Some(Slot::Ready { tex, full, complete: false, upgrading }) =
            self.images.get_mut(&self.current)
        {
            if !*upgrading && (network || full[0] as f32 * shown > tex.size()[0] as f32 * 1.02) {
                *upgrading = true;
                self.workers.want_hires(self.current);
            }
        }
    }

    fn keyboard(&mut self, ctx: &Context, view: Rect, size: Option<Vec2>, ppp: f32) {
        if self.settings_open {
            // Keys belong to the settings window; Esc closes it.
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.settings_open = false;
            }
            return;
        }
        let (next, prev, home, end) = ctx.input(|i| {
            let any = |keys: &[Key]| keys.iter().any(|k| i.key_pressed(*k));
            (
                any(&[Key::ArrowRight, Key::ArrowDown, Key::Space, Key::PageDown, Key::L, Key::J]),
                any(&[Key::ArrowLeft, Key::ArrowUp, Key::Backspace, Key::PageUp, Key::H, Key::K]),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
            )
        });
        if next {
            self.step(1);
        }
        if prev {
            self.step(-1);
        }
        if home {
            self.go(0);
        }
        if end && self.len() > 0 {
            self.go(self.len() - 1);
        }

        // Read the keys first: sending a viewport command while `ctx.input`
        // holds its lock deadlocks.
        let (toggle_full, quit, copy) = ctx.input(|i| {
            (
                i.key_pressed(Key::F) || i.key_pressed(Key::F11),
                i.key_pressed(Key::Escape) || i.key_pressed(Key::Q),
                // egui turns Ctrl+C (Cmd+C on macOS) into a Copy event.
                i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
            )
        });
        if copy {
            self.copy_image(ctx);
        }
        if toggle_full {
            self.toggle_fullscreen(ctx);
        }
        if quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if ctx.input(|i| i.key_pressed(Key::T)) {
            self.settings.show_strip = !self.settings.show_strip;
            self.settings.save();
        }

        let Some(size) = size else { return };
        let center = view.center();
        let (zoom_in, zoom_out, fit, actual) = ctx.input(|i| {
            (
                i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals),
                i.key_pressed(Key::Minus),
                i.key_pressed(Key::Num0) || i.key_pressed(Key::Z),
                i.key_pressed(Key::Num1),
            )
        });
        if zoom_in {
            self.zoom_by(1.5, center, view, size, ppp);
        }
        if zoom_out {
            self.zoom_by(1.0 / 1.5, center, view, size, ppp);
        }
        if fit {
            self.fit_view();
        }
        if actual {
            self.zoom_to(1.0, center, view, ppp);
        }
    }

    fn context_menu(&mut self, ctx: &Context, response: &egui::Response, view: Rect, ppp: f32) {
        response.context_menu(|ui| {
            ui.set_min_width(190.0);
            self.open_with_menu(ui);
            if ui.button("Copy image\tCtrl+C").clicked() {
                self.copy_image(ctx);
                ui.close_menu();
            }
            if ui.button("Copy path").clicked() {
                self.copy_path();
                ui.close_menu();
            }
            if ui.button("Show in folder").clicked() {
                if let Some(path) = self.paths.get(self.current) {
                    if let Err(e) = actions::show_in_folder(path) {
                        self.toast = Some((format!("Couldn't open the folder: {e}"), Instant::now()));
                    }
                }
                ui.close_menu();
            }
            ui.separator();
            if ui.button("Fit to window\t0").clicked() {
                self.fit_view();
                ui.close_menu();
            }
            if ui.button("Actual size\t1").clicked() {
                self.zoom_to(1.0, view.center(), view, ppp);
                ui.close_menu();
            }
            if ui.button("Fullscreen\tF").clicked() {
                self.toggle_fullscreen(ctx);
                ui.close_menu();
            }
            if ui.checkbox(&mut self.settings.show_strip, "Photo strip").changed() {
                self.settings.save();
            }
            ui.separator();
            if ui.button("Settings…").clicked() {
                self.settings_open = true;
                ui.close_menu();
            }
            if ui.button("Quit\tEsc").clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                ui.close_menu();
            }
        });
    }

    fn open_with_menu(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.paths.get(self.current).cloned() else { return };
        if self.open_with.as_ref().is_none_or(|(i, _)| *i != self.current) {
            self.open_with = Some((self.current, apps::for_file(&path)));
        }
        let mut launch = None;
        ui.menu_button("Open with", |ui| {
            let Some((_, choices)) = &self.open_with else { return };
            ui.set_min_width(180.0);
            for app in &choices.matching {
                if ui.button(&app.name).clicked() {
                    launch = Some(app.clone());
                }
            }
            if !choices.other.is_empty() {
                if !choices.matching.is_empty() {
                    ui.separator();
                }
                ui.menu_button("More apps", |ui| {
                    ui.set_min_width(180.0);
                    for app in &choices.other {
                        if ui.button(&app.name).clicked() {
                            launch = Some(app.clone());
                        }
                    }
                });
            }
            if choices.matching.is_empty() && choices.other.is_empty() {
                ui.label("No apps found");
            }
        });
        if let Some(app) = launch {
            ui.close_menu();
            match apps::launch(&app, &path) {
                Ok(()) => self.toast = Some((format!("Opening in {}", app.name), Instant::now())),
                Err(e) => self.toast = Some((e, Instant::now())),
            }
        }
    }

    /// Fills `rect` with what should show through transparent parts of an
    /// image. `square` is the checkerboard's square size in points.
    fn draw_backdrop(&mut self, ctx: &Context, painter: &egui::Painter, rect: Rect, square: f32) {
        let color = match self.settings.image_background {
            Backdrop::None => return,
            Backdrop::White => Color32::WHITE,
            Backdrop::Black => Color32::BLACK,
            Backdrop::Custom([r, g, b]) => Color32::from_rgb(r, g, b),
            Backdrop::Checker => {
                let tex = self.checker.get_or_insert_with(|| {
                    let (light, dark) = (Color32::from_gray(204), Color32::from_gray(153));
                    let img = egui::ColorImage {
                        size: [2, 2],
                        pixels: vec![light, dark, dark, light],
                    };
                    ctx.load_texture(
                        "checker",
                        img,
                        TextureOptions {
                            magnification: TextureFilter::Nearest,
                            minification: TextureFilter::Nearest,
                            wrap_mode: TextureWrapMode::Repeat,
                            mipmap_mode: None,
                        },
                    )
                });
                // Each texel is one square, anchored to the image's corner.
                let uv = Rect::from_min_size(pos2(0.0, 0.0), rect.size() / (2.0 * square));
                painter.image(tex.id(), rect, uv, Color32::WHITE);
                return;
            }
        };
        painter.rect_filled(rect, CornerRadius::ZERO, color);
    }

    fn draw_toast(&mut self, painter: &egui::Painter, view: Rect) -> bool {
        let Some((text, since)) = &self.toast else { return false };
        let age = since.elapsed().as_secs_f32();
        if age > 2.5 {
            self.toast = None;
            return false;
        }
        let alpha = if age < 2.0 { 1.0 } else { 1.0 - (age - 2.0) / 0.5 };
        let galley = painter.layout_no_wrap(
            text.clone(),
            FontId::proportional(14.0),
            Color32::from_white_alpha((235.0 * alpha) as u8),
        );
        let pos = pos2(view.center().x - galley.size().x / 2.0, view.bottom() - 24.0 - galley.size().y);
        let bg = Rect::from_min_size(pos, galley.size()).expand2(vec2(12.0, 7.0));
        painter.rect_filled(bg, CornerRadius::same(255), Color32::from_black_alpha((170.0 * alpha) as u8));
        painter.galley(pos, galley, Color32::WHITE);
        true
    }

    /// Copies the current image at full resolution, in the background.
    fn copy_image(&mut self, ctx: &Context) {
        let Some(path) = self.paths.get(self.current).cloned() else { return };
        self.toast = Some(("Copying…".into(), Instant::now()));
        let pending = self.pending_toast.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let msg = match actions::copy_image(&path) {
                Ok(()) => "Copied image".to_string(),
                Err(e) => format!("Couldn't copy: {e}"),
            };
            *pending.lock().unwrap() = Some(msg);
            ctx.request_repaint();
        });
    }

    fn copy_path(&mut self) {
        let Some(path) = self.paths.get(self.current) else { return };
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let msg = match actions::copy_text(&abs.to_string_lossy()) {
            Ok(()) => "Copied path".to_string(),
            Err(e) => format!("Couldn't copy: {e}"),
        };
        self.toast = Some((msg, Instant::now()));
    }

    fn toggle_fullscreen(&self, ctx: &Context) {
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
    }

    fn update_title(&mut self, ctx: &Context) {
        let title = match self.paths.get(self.current) {
            Some(p) => format!(
                "{} — {}/{} — glint",
                p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
                self.current + 1,
                self.len()
            ),
            None => "glint".to_string(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn draw_strip(&mut self, ui: &mut egui::Ui, rect: Rect, dt: f32) -> bool {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(120));
        let n = self.len();
        let total = n as f32 * CELL.x;
        let max_x = (total - rect.width()).max(0.0);

        let response = ui.interact(rect, ui.id().with("strip"), Sense::click());
        let scroll = ui.input(|i| {
            if response.hovered() {
                i.raw_scroll_delta.y + i.raw_scroll_delta.x
            } else {
                0.0
            }
        });
        if scroll != 0.0 {
            self.strip_target = (self.strip_target - scroll * 1.5).clamp(0.0, max_x);
            self.strip_user_until = Some(Instant::now() + std::time::Duration::from_secs(4));
        }
        let user = self.strip_user_until.is_some_and(|t| Instant::now() < t);
        if !user {
            let centre = self.current as f32 * CELL.x + CELL.x / 2.0 - rect.width() / 2.0;
            self.strip_target = centre.clamp(0.0, max_x);
        }
        let k = 1.0 - (-self.settings.animation_speed * dt).exp();
        let d = self.strip_target - self.strip_x;
        let mut moving = d.abs() > 0.3;
        let t = ui.input(|i| i.time) as f32;
        self.strip_x = if moving { self.strip_x + d * k } else { self.strip_target };

        // When the strip is narrower than the window, centre it.
        let left = rect.left() + ((rect.width() - total) / 2.0).max(0.0) - self.strip_x;
        let first = (((rect.left() - left) / CELL.x).floor().max(0.0)) as usize;
        let last = ((((rect.right() - left) / CELL.x).ceil()) as usize).min(n);

        // Ask for thumbnails a little beyond what is visible.
        let ahead = if self.network { 2 } else { 40 };
        let wanted: Vec<usize> = (first.saturating_sub(ahead)..(last + ahead).min(n))
            .filter(|i| !self.thumbs.contains_key(i))
            .collect();
        for &i in &wanted {
            self.thumbs.insert(i, ThumbSlot::Requested);
        }
        if !wanted.is_empty() {
            self.workers.want_thumbs(wanted, self.current);
        }

        let hover = response.hover_pos();
        let mut clicked = None;
        for i in first..last {
            let x = left + i as f32 * CELL.x;
            let cell = Rect::from_min_size(
                pos2(x + 3.0, rect.center().y - CELL.y / 2.0),
                vec2(CELL.x - 6.0, CELL.y),
            );
            let current = i == self.current;
            let hovered = hover.is_some_and(|p| cell.contains(p));
            let bg = if current {
                Color32::from_white_alpha(40)
            } else if hovered {
                Color32::from_white_alpha(22)
            } else {
                Color32::from_white_alpha(8)
            };
            painter.rect_filled(cell, CornerRadius::same(4), bg);
            if matches!(self.thumbs.get(&i), Some(ThumbSlot::Requested)) {
                spinner(&painter, cell.center(), 9.0, 2.0, Color32::from_white_alpha(110), t);
                moving = true;
            }
            if let Some(ThumbSlot::Ready(tex)) = self.thumbs.get(&i) {
                let inner = cell.shrink(3.0);
                let s = tex.size_vec2();
                let f = (inner.width() / s.x).min(inner.height() / s.y);
                let r = Rect::from_center_size(inner.center(), s * f);
                let id = tex.id();
                self.draw_backdrop(ui.ctx(), &painter, r, 4.0);
                let tex_id = id;
                let tint = if current || hovered {
                    Color32::WHITE
                } else {
                    Color32::from_gray(185)
                };
                painter.image(tex_id, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
            }
            if current {
                painter.rect_stroke(
                    cell,
                    CornerRadius::same(4),
                    Stroke::new(2.0_f32, Color32::from_white_alpha(220)),
                    StrokeKind::Inside,
                );
            }
            if hovered && response.clicked() {
                clicked = Some(i);
            }
        }
        if let Some(i) = clicked {
            self.go(i);
        }
        moving
    }

    /// Shows what is loading for the current photo; returns whether anything is.
    fn draw_loading(&self, painter: &egui::Painter, view: Rect, showing: bool, t: f32) -> bool {
        let Some(label) = self.current_loading() else {
            return false;
        };
        if !showing {
            // Nothing on screen yet: a larger spinner in the middle.
            spinner(painter, view.center(), 22.0, 3.0, Color32::from_white_alpha(170), t);
        }
        let galley = painter.layout_no_wrap(
            label.to_string(),
            FontId::proportional(13.0),
            Color32::from_white_alpha(220),
        );
        let pad = vec2(10.0, 6.0);
        let icon = 16.0;
        let size = vec2(icon + 8.0 + galley.size().x, galley.size().y.max(icon)) + pad * 2.0;
        let pill = Rect::from_min_size(view.right_top() + vec2(-14.0 - size.x, 12.0), size);
        painter.rect_filled(pill, CornerRadius::same(255), Color32::from_black_alpha(150));
        let c = pos2(pill.left() + pad.x + icon / 2.0, pill.center().y);
        spinner(painter, c, icon / 2.0 - 1.0, 2.0, Color32::from_white_alpha(220), t);
        painter.galley(
            pos2(pill.left() + pad.x + icon + 8.0, pill.center().y - galley.size().y / 2.0),
            galley,
            Color32::WHITE,
        );
        true
    }

    /// Starts the zoom readout when the scale changes on the same image.
    fn note_zoom_change(&mut self) {
        let (idx, scale) = self.last_zoom;
        if idx == self.current && scale > 0.0 && (self.scale / scale - 1.0).abs() > 1e-3 {
            self.zoom_changed = Some(Instant::now());
        }
        self.last_zoom = (self.current, self.scale);
    }

    /// The zoom level, bottom right, fading out after zooming stops.
    fn draw_zoom(&self, painter: &egui::Painter, view: Rect) -> bool {
        let Some(t) = self.zoom_changed else { return false };
        let age = t.elapsed().as_secs_f32();
        let alpha = if age < 1.2 { 1.0 } else { 1.0 - (age - 1.2) / 0.5 };
        if alpha <= 0.0 {
            return false;
        }
        let pct = self.scale * 100.0;
        let text = if pct < 10.0 { format!("{pct:.1}%") } else { format!("{pct:.0}%") };
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(14.0),
            Color32::from_white_alpha((235.0 * alpha) as u8),
        );
        let pos = view.right_bottom() - vec2(14.0 + galley.size().x, 12.0 + galley.size().y);
        let bg = Rect::from_min_size(pos, galley.size()).expand2(vec2(9.0, 5.0));
        painter.rect_filled(bg, CornerRadius::same(6), Color32::from_black_alpha((140.0 * alpha) as u8));
        painter.galley(pos, galley, Color32::WHITE);
        true
    }

    fn draw_info(&self, painter: &egui::Painter, view: Rect) {
        let age = self.last_nav.elapsed().as_secs_f32();
        let alpha = if age < 1.6 { 1.0 } else { (1.0 - (age - 1.6) / 0.5).max(0.0) };
        if alpha <= 0.0 || self.paths.is_empty() {
            return;
        }
        let name = self.paths[self.current]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut text = format!("{}   {}/{}", name, self.current + 1, self.len());
        if let Some(Slot::Ready { full, .. }) = self.images.get(&self.current) {
            text.push_str(&format!("   {}×{}", full[0], full[1]));
        }
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(14.0),
            Color32::from_white_alpha((230.0 * alpha) as u8),
        );
        let pos = view.left_top() + vec2(14.0, 12.0);
        let bg = Rect::from_min_size(pos, galley.size()).expand2(vec2(9.0, 5.0));
        painter.rect_filled(bg, CornerRadius::same(6), Color32::from_black_alpha((140.0 * alpha) as u8));
        painter.galley(pos, galley, Color32::WHITE);
    }
}

impl eframe::App for Viewer {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Premultiplied: a dark, see-through backdrop.
        let a = self.settings.background_opacity;
        [0.02 * a, 0.02 * a, 0.026 * a, a]
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.receive(ctx);
        if let Some(msg) = self.pending_toast.lock().unwrap().take() {
            self.toast = Some((msg, Instant::now()));
        }
        self.pause_thumbs_while_loading();
        self.update_title(ctx);
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        let ppp = ctx.pixels_per_point();
        if !self.target_set {
            // Decode at the screen's size; anything bigger is only needed on zoom.
            if let Some(m) = ctx.input(|i| i.viewport().monitor_size) {
                self.workers.set_target((m.x.max(m.y) * ppp).ceil() as u32);
                self.target_set = true;
            }
        }
        let mut moving = false;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let (view, strip_rect) = if self.settings.show_strip && self.len() > 1 {
                    let (top, bottom) = full.split_top_bottom_at_y(full.bottom() - STRIP_HEIGHT);
                    (top, Some(bottom))
                } else {
                    (full, None)
                };

                let size = self.current_size();
                self.keyboard(ctx, view, size, ppp);
                let size = self.current_size();

                let response = ui.interact(view, ui.id().with("view"), Sense::click_and_drag());
                if let Some(size) = size {
                    // Wheel and pinch zoom around the pointer.
                    let (scroll, pinch, hover) =
                        ui.input(|i| (i.raw_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
                    // `hovered` is false under the settings window or a menu.
                    if let Some(p) = hover.filter(|_| response.hovered()) {
                        let factor = pinch * self.settings.wheel_factor(scroll.y);
                        if (factor - 1.0).abs() > 1e-4 {
                            self.zoom_by(factor, p, view, size, ppp);
                        }
                    }
                    if response.dragged_by(PointerButton::Primary) {
                        let d = response.drag_delta();
                        self.offset += d;
                        self.target_offset = self.offset;
                        self.anchor = None;
                        self.fit = false;
                        if dt > 0.0 {
                            self.velocity = self.velocity * 0.4 + (d / dt) * 0.6;
                        }
                    } else if response.drag_stopped() {
                        // A pointer that stopped before letting go doesn't fling.
                        let idle = ui.input(|i| i.pointer.time_since_last_movement());
                        if idle > 0.06 || !self.settings.glide {
                            self.velocity = Vec2::ZERO;
                        }
                    }
                    if response.double_clicked() {
                        if self.fit || self.target_scale < 0.999 {
                            let at = response.interact_pointer_pos().unwrap_or(view.center());
                            self.zoom_to(1.0, at, view, ppp);
                        } else {
                            self.fit_view();
                        }
                    }
                    moving |= self.animate(dt, view, size, ppp, response.dragged());
                    self.note_zoom_change();
                    self.upgrade_if_zoomed();
                }

                let painter = ui.painter_at(view);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                if let Some(size) = size {
                    let rect = Rect::from_center_size(
                        view.center() + self.offset,
                        size * (self.scale / ppp),
                    );
                    if matches!(self.images.get(&self.current), Some(Slot::Ready { .. }))
                        || matches!(self.thumbs.get(&self.current), Some(ThumbSlot::Ready(_)))
                    {
                        self.draw_backdrop(ctx, &painter, rect, 12.0);
                    }
                    match self.images.get(&self.current) {
                        Some(Slot::Ready { tex, .. }) => {
                            painter.image(tex.id(), rect, uv, Color32::WHITE);
                            if !self.timed && std::env::var_os("GLINT_TIMING").is_some() {
                                if let Some(start) = crate::START.get() {
                                    eprintln!("first image drawn after {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
                                }
                            }
                            self.timed = true;
                        }
                        _ => {
                            // Show the thumbnail, enlarged, until the full image arrives.
                            if let Some(ThumbSlot::Ready(t)) = self.thumbs.get(&self.current) {
                                painter.image(t.id(), rect, uv, Color32::from_gray(200));
                            }
                        }
                    }
                }
                match self.images.get(&self.current) {
                    Some(Slot::Failed(e)) => {
                        painter.text(
                            view.center(),
                            Align2::CENTER_CENTER,
                            format!("Can't open this image\n{e}"),
                            FontId::proportional(16.0),
                            Color32::from_white_alpha(200),
                        );
                    }
                    _ if self.paths.is_empty() => {
                        painter.text(
                            view.center(),
                            Align2::CENTER_CENTER,
                            "No images here",
                            FontId::proportional(18.0),
                            Color32::from_white_alpha(200),
                        );
                    }
                    _ => {}
                }
                self.draw_info(&painter, view);
                if self.draw_zoom(&painter, view) {
                    moving = true;
                }
                if self.draw_loading(&painter, view, size.is_some(), ui.input(|i| i.time) as f32) {
                    moving = true;
                }
                self.context_menu(ctx, &response, view, ppp);
                if self.draw_toast(&painter, view) {
                    moving = true;
                }
                if self.last_nav.elapsed().as_secs_f32() < 2.2 {
                    moving = true;
                }

                if let Some(r) = strip_rect {
                    moving |= self.draw_strip(ui, r, dt);
                }
            });

        if self.settings_open {
            let mut open = true;
            let changed = egui::Window::new("Settings")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| self.settings.ui(ui))
                .and_then(|r| r.inner)
                .unwrap_or(false);
            if changed {
                self.settings.save();
            }
            self.settings_open = open;
        }

        if moving {
            ctx.request_repaint();
        }
    }
}
