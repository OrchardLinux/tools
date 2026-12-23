//! Everything the window draws that isn't code: the designs' Lucide icons,
//! the device glyphs and the fonts, built into the binary.
use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

macro_rules! embed {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $path)) as &[u8])),*]
    };
}

static FILES: &[(&str, &[u8])] = embed!(
    "icons/app-window.svg", "icons/arrow-up-right.svg", "icons/check.svg", "icons/chevron-right.svg", "icons/copy.svg",
    "icons/circle-alert.svg", "icons/circle.svg", "icons/eye.svg", "icons/info.svg", "icons/laptop.svg", "icons/life-buoy.svg",
    "icons/play.svg", "icons/plug-zap.svg", "icons/plug.svg", "icons/power-off.svg", "icons/rotate-ccw.svg", "icons/sliders-horizontal.svg", "icons/square.svg", "icons/tablet.svg", "icons/trash-2.svg", "icons/triangle-alert.svg",
    "device/alert.svg", "device/check.svg", "device/notch-screen-fill.svg", "device/notch-screen-line.svg",
    "device/spoke-1.svg", "device/spoke-2.svg", "device/spoke-3.svg", "device/spoke-4.svg",
    "device/spoke-5.svg", "device/spoke-6.svg", "device/spoke-7.svg", "device/spoke-8.svg",
    "device/unplugged.svg", "device/ring-track.svg", "device/ring-arc.svg",
    "device/shadow-ipad-home.png", "device/shadow-ipad-no-home.png",
    "device/shadow-iphone-home.png", "device/shadow-iphone-no-home.png",
    "device/appletv-cable.svg", "device/appletv-cable-glow.svg", "device/appletv-cord.svg", "device/appletv-cord-glow.svg",
    "device/shadow-appletv-box.png", "device/shadow-appletv-remote.png",
    "device/firetv-cable.svg", "device/firetv-board.png", "device/firetv-points.png", "device/firetv-cable-zoom.png",
    "device/shadow-firetv-stick.png", "device/shadow-firetv-remote.png",
);

pub static FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/SourceSans3-Regular.ttf"),
    include_bytes!("../assets/fonts/SourceSans3-Semibold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
];

/// The system's wordmark, from orchard's list, once a system is chosen.
pub static WORDMARK: Wordmark = Wordmark(std::sync::Mutex::new(None));

pub struct Wordmark(std::sync::Mutex<Option<Vec<u8>>>);

impl Wordmark {
    pub fn get(&self) -> Option<Vec<u8>> {
        self.0.lock().unwrap().clone()
    }

    pub fn set(&self, svg: Option<Vec<u8>>) {
        *self.0.lock().unwrap() = svg;
    }
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "device/wordmark.svg" {
            return Ok(WORDMARK.get().map(Cow::Owned));
        }
        Ok(FILES.iter().find(|(p, _)| *p == path).map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect())
    }
}
