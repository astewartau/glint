//! Background decoding. Full images and thumbnails have separate thread pools
//! so a folder full of thumbnails never delays the photo being looked at.
//! Both pools always take the most useful job next, so racing through a
//! folder never leaves them working on pictures already skipped past.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::ColorImage;

use crate::{decode, thumbs};

pub enum Done {
    Image {
        idx: usize,
        result: Result<decode::Loaded, String>,
    },
    Thumb {
        idx: usize,
        image: Option<ColorImage>,
    },
}

#[derive(Default)]
struct ImageQueue {
    /// Indices to load, most wanted first.
    wanted: Vec<usize>,
    /// Indices being loaded or already handed back.
    taken: HashSet<usize>,
    /// An image to reload at full resolution, after everything in `wanted`.
    hires: Option<usize>,
    /// Long side to decode at for normal loads: the screen's.
    target: u32,
}

#[derive(Default)]
struct ThumbQueue {
    pending: HashSet<usize>,
    center: usize,
    /// Held while the photo being looked at is still loading, so thumbnails
    /// don't compete with it for the disk or network.
    paused: bool,
}

struct Shared {
    paths: Vec<PathBuf>,
    /// Normal loads use embedded previews first (slow network folders).
    quick: bool,
    images: Mutex<ImageQueue>,
    images_ready: Condvar,
    thumbs: Mutex<ThumbQueue>,
    thumbs_ready: Condvar,
    done: Sender<Done>,
    ctx: OnceLock<egui::Context>,
}

pub struct Workers {
    shared: Arc<Shared>,
    pub done: Receiver<Done>,
}

impl Workers {
    /// `network` means the folder is on a network mount: read one image at a
    /// time, in order of importance, and few thumbnails at once.
    pub fn start(paths: Vec<PathBuf>, target: u32, network: bool) -> Self {
        let (tx, rx) = unbounded();
        let shared = Arc::new(Shared {
            paths,
            quick: network,
            images: Mutex::new(ImageQueue {
                target,
                ..Default::default()
            }),
            images_ready: Condvar::new(),
            thumbs: Mutex::default(),
            thumbs_ready: Condvar::new(),
            done: tx,
            ctx: OnceLock::new(),
        });
        let cores = thread::available_parallelism().map_or(4, |n| n.get());
        let (image_threads, thumb_threads) = if network {
            (1, 2)
        } else {
            (3, cores.saturating_sub(3).clamp(2, 8))
        };
        for _ in 0..image_threads {
            let s = shared.clone();
            thread::spawn(move || image_worker(&s));
        }
        for _ in 0..thumb_threads {
            let s = shared.clone();
            thread::spawn(move || thumb_worker(&s));
        }
        Workers { shared, done: rx }
    }

    /// Lets the workers wake the window when they finish something.
    pub fn set_context(&self, ctx: egui::Context) {
        let _ = self.shared.ctx.set(ctx);
    }

    /// Replaces the list of full images wanted, most important first.
    pub fn want_images(&self, order: Vec<usize>) {
        let mut q = self.shared.images.lock().unwrap();
        q.wanted = order;
        drop(q);
        self.shared.images_ready.notify_all();
    }

    /// Sets the long side normal loads aim for.
    pub fn set_target(&self, target: u32) {
        self.shared.images.lock().unwrap().target = target;
    }

    /// Asks for `idx` again at full resolution.
    pub fn want_hires(&self, idx: usize) {
        self.shared.images.lock().unwrap().hires = Some(idx);
        self.shared.images_ready.notify_all();
    }

    /// Allows an evicted image to be loaded again later.
    pub fn forget_image(&self, idx: usize) {
        self.shared.images.lock().unwrap().taken.remove(&idx);
    }

    pub fn want_thumbs(&self, indices: impl IntoIterator<Item = usize>, center: usize) {
        let mut q = self.shared.thumbs.lock().unwrap();
        q.pending.extend(indices);
        q.center = center;
        drop(q);
        self.shared.thumbs_ready.notify_all();
    }

    /// Holds thumbnail work while the current photo loads.
    pub fn pause_thumbs(&self, paused: bool) {
        let mut q = self.shared.thumbs.lock().unwrap();
        if q.paused != paused {
            q.paused = paused;
            drop(q);
            self.shared.thumbs_ready.notify_all();
        }
    }

    pub fn set_thumb_center(&self, center: usize) {
        self.shared.thumbs.lock().unwrap().center = center;
    }
}

impl Shared {
    fn send(&self, done: Done) {
        let _ = self.done.send(done);
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}

fn image_worker(s: &Shared) {
    loop {
        let (idx, target, mode) = {
            let mut q = s.images.lock().unwrap();
            loop {
                // The current photo, then its full-resolution upgrade if asked
                // for, then the neighbours.
                let current = q.wanted.first().copied().filter(|i| !q.taken.contains(i));
                if let Some(i) = current {
                    q.taken.insert(i);
                    let mode = if s.quick { decode::Mode::Quick } else { decode::Mode::Full };
                    break (i, q.target, mode);
                }
                if let Some(i) = q.hires.take() {
                    break (i, decode::MAX_TEXTURE, decode::Mode::Full);
                }
                let next = q.wanted.iter().copied().find(|i| !q.taken.contains(i));
                if let Some(i) = next {
                    q.taken.insert(i);
                    let mode = if s.quick { decode::Mode::Quick } else { decode::Mode::Full };
                    break (i, q.target, mode);
                }
                q = s.images_ready.wait(q).unwrap();
            }
        };
        let result = decode::load(&s.paths[idx], target, mode);
        s.send(Done::Image { idx, result });
    }
}

fn thumb_worker(s: &Shared) {
    loop {
        let idx = {
            let mut q = s.thumbs.lock().unwrap();
            loop {
                if q.paused {
                    q = s.thumbs_ready.wait(q).unwrap();
                    continue;
                }
                let center = q.center;
                let next = q.pending.iter().copied().min_by_key(|&i| i.abs_diff(center));
                if let Some(i) = next {
                    q.pending.remove(&i);
                    break i;
                }
                q = s.thumbs_ready.wait(q).unwrap();
            }
        };
        let path = &s.paths[idx];
        let image = thumbs::cached(path).or_else(|| {
            let img = decode::thumbnail(path, thumbs::SIZE).ok()?;
            thumbs::store(path, &img);
            Some(img)
        });
        s.send(Done::Thumb { idx, image });
    }
}
