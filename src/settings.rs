//! Preferences, saved as `key = value` lines in `~/.config/glint/settings.conf`.

use std::path::PathBuf;

/// What shows through transparent parts of an image.
#[derive(Clone, Copy, PartialEq)]
pub enum Backdrop {
    White,
    Black,
    Checker,
    /// The see-through window background.
    None,
    Custom([u8; 3]),
}

impl Backdrop {
    fn to_conf(self) -> String {
        match self {
            Backdrop::White => "white".into(),
            Backdrop::Black => "black".into(),
            Backdrop::Checker => "checker".into(),
            Backdrop::None => "none".into(),
            Backdrop::Custom([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }

    fn from_conf(v: &str) -> Option<Self> {
        Some(match v {
            "white" => Backdrop::White,
            "black" => Backdrop::Black,
            "checker" => Backdrop::Checker,
            "none" => Backdrop::None,
            _ => {
                let hex = v.strip_prefix('#')?;
                if hex.len() != 6 {
                    return None;
                }
                let c = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                Backdrop::Custom([c(0)?, c(2)?, c(4)?])
            }
        })
    }

    fn label(self) -> &'static str {
        match self {
            Backdrop::White => "White",
            Backdrop::Black => "Black",
            Backdrop::Checker => "Checkerboard",
            Backdrop::None => "None (see-through)",
            Backdrop::Custom(_) => "Custom colour",
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Settings {
    /// How much one wheel step zooms, in percent.
    pub wheel_zoom: f32,
    /// Zoom towards the pointer when scrolling down instead of up.
    pub invert_wheel: bool,
    /// How quickly zoom and pan animations settle (higher is snappier).
    pub animation_speed: f32,
    /// Whether a flicked pan keeps gliding.
    pub glide: bool,
    /// How long a glide lasts (higher glides further).
    pub glide_length: f32,
    /// Opacity of the window background, 0 to 1.
    pub background_opacity: f32,
    pub show_strip: bool,
    /// Blow small images up to fill the window when fitting.
    pub enlarge_small: bool,
    /// Go from the last image back to the first, and vice versa.
    pub wrap_around: bool,
    /// Shown behind transparent parts of images.
    pub image_background: Backdrop,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            wheel_zoom: 12.0,
            invert_wheel: false,
            animation_speed: 16.0,
            glide: true,
            glide_length: 1.0,
            background_opacity: 0.72,
            show_strip: true,
            enlarge_small: false,
            wrap_around: true,
            image_background: Backdrop::White,
        }
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("glint").join("settings.conf"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Settings::default();
        let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return s;
        };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            let num = |v: &str, lo: f32, hi: f32| v.parse::<f32>().ok().map(|x| x.clamp(lo, hi));
            let flag = |v: &str| v.parse::<bool>().ok();
            match key {
                "wheel_zoom" => s.wheel_zoom = num(value, 2.0, 60.0).unwrap_or(s.wheel_zoom),
                "invert_wheel" => s.invert_wheel = flag(value).unwrap_or(s.invert_wheel),
                "animation_speed" => {
                    s.animation_speed = num(value, 4.0, 60.0).unwrap_or(s.animation_speed)
                }
                "glide" => s.glide = flag(value).unwrap_or(s.glide),
                "glide_length" => s.glide_length = num(value, 0.3, 3.0).unwrap_or(s.glide_length),
                "background_opacity" => {
                    s.background_opacity = num(value, 0.0, 1.0).unwrap_or(s.background_opacity)
                }
                "show_strip" => s.show_strip = flag(value).unwrap_or(s.show_strip),
                "enlarge_small" => s.enlarge_small = flag(value).unwrap_or(s.enlarge_small),
                "wrap_around" => s.wrap_around = flag(value).unwrap_or(s.wrap_around),
                "image_background" => {
                    s.image_background = Backdrop::from_conf(value).unwrap_or(s.image_background)
                }
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text = format!(
            "# glint settings (also editable from the right-click menu)\n\
             wheel_zoom = {}\ninvert_wheel = {}\nanimation_speed = {}\nglide = {}\n\
             glide_length = {}\nbackground_opacity = {}\nshow_strip = {}\n\
             enlarge_small = {}\nwrap_around = {}\nimage_background = {}\n",
            self.wheel_zoom,
            self.invert_wheel,
            self.animation_speed,
            self.glide,
            self.glide_length,
            self.background_opacity,
            self.show_strip,
            self.enlarge_small,
            self.wrap_around,
            self.image_background.to_conf(),
        );
        let _ = std::fs::write(p, text);
    }

    /// Zoom factor for a vertical scroll of `delta` points (40 per wheel step).
    pub fn wheel_factor(&self, delta: f32) -> f32 {
        let sign = if self.invert_wheel { -1.0 } else { 1.0 };
        (1.0 + self.wheel_zoom / 100.0).powf(sign * delta / 40.0)
    }

    /// The settings window's contents. Returns whether anything changed.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> bool {
        let before = self.clone();
        egui::Grid::new("settings")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("Zoom per wheel step");
                ui.add(egui::Slider::new(&mut self.wheel_zoom, 2.0..=60.0).suffix("%").integer());
                ui.end_row();

                ui.label("Wheel direction");
                ui.checkbox(&mut self.invert_wheel, "Scroll down to zoom in");
                ui.end_row();

                ui.label("Animation snappiness");
                ui.add(egui::Slider::new(&mut self.animation_speed, 4.0..=60.0).integer());
                ui.end_row();

                ui.label("Glide after a flick");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.glide, "");
                    ui.add_enabled(
                        self.glide,
                        egui::Slider::new(&mut self.glide_length, 0.3..=3.0).text("length"),
                    );
                });
                ui.end_row();

                ui.label("Background opacity");
                ui.add(egui::Slider::new(&mut self.background_opacity, 0.0..=1.0));
                ui.end_row();

                ui.label("Photo strip");
                ui.checkbox(&mut self.show_strip, "Show (T)");
                ui.end_row();

                ui.label("Small images");
                ui.checkbox(&mut self.enlarge_small, "Enlarge to fit the window");
                ui.end_row();

                ui.label("At the end of the folder");
                ui.checkbox(&mut self.wrap_around, "Wrap around to the start");
                ui.end_row();

                ui.label("Behind transparency");
                ui.horizontal(|ui| {
                    let custom = match self.image_background {
                        Backdrop::Custom(c) => c,
                        _ => [128, 128, 128],
                    };
                    egui::ComboBox::from_id_salt("backdrop")
                        .selected_text(self.image_background.label())
                        .show_ui(ui, |ui| {
                            for b in [
                                Backdrop::White,
                                Backdrop::Black,
                                Backdrop::Checker,
                                Backdrop::None,
                                Backdrop::Custom(custom),
                            ] {
                                ui.selectable_value(&mut self.image_background, b, b.label());
                            }
                        });
                    if let Backdrop::Custom(c) = &mut self.image_background {
                        ui.color_edit_button_srgb(c);
                    }
                });
                ui.end_row();
            });
        ui.add_space(6.0);
        if ui.button("Reset to defaults").clicked() {
            *self = Settings::default();
        }
        *self != before
    }
}
