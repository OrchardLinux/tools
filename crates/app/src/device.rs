//! The persistent device drawing (spec: "Device states"): one drawing per
//! button layout, with the screen off or lit, a glyph, the error tint, the
//! buttons the user has to press highlighted, and rings while waiting.
//! Geometry is the .pen file's, in a 290×400 frame.
use crate::theme::*;
use gpui::{div, img, prelude::*, px, svg, Div, Hsla, Pixels};
use orchard_flow::{DeviceView, Glyph, Screen, Tint};
use orchard_flow::{Model, Sequence};

pub const WIDTH: f32 = 290.;
pub const HEIGHT: f32 = 400.;

fn at(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// The colors a drawing is in, from its state.
struct Paint {
    body_line: Hsla,
    screen: Hsla,
    screen_line: Hsla,
    idle_button: Hsla,
    pressed_button: Hsla,
}

fn paint(view: &DeviceView) -> Paint {
    let error = view.tint == Tint::Error;
    let (screen, screen_line) = match (error, view.screen) {
        (true, _) => (c(0x1c1720), ca(0xf7768e40)),
        (false, Screen::Lit) => (c(0x22263a), ca(0x7aa2f740)),
        (false, Screen::Off) => (c(0x16161e), c(LINE)),
    };
    Paint {
        body_line: if error { ca(0xf7768eb3) } else { c(0x414868) },
        screen,
        screen_line,
        idle_button: if error { ca(0xf7768eb3) } else { c(0x414868) },
        pressed_button: c(BLUE),
    }
}

/// Which physical buttons a sequence asks for.
#[derive(Clone, Copy, PartialEq)]
enum Button {
    Home,
    /// Power on iPads with a Home button, Top on those without.
    Top,
    Side,
    VolumeUp,
    VolumeDown,
    /// The Siri Remote's Menu and Play/Pause (Apple TV HD).
    Menu,
    PlayPause,
    /// The cable at the Apple TV 4K's diagnostics port, lit while it
    /// restarts into DFU mode (its button pressed, if it has one).
    Cable,
}

fn pressed(sequence: Option<Sequence>, model: Model) -> &'static [Button] {
    match (sequence, model) {
        (None, _) => &[],
        (Some(Sequence::HomePower), Model::IpadHome | Model::Ipod) => &[Button::Home, Button::Top],
        (Some(Sequence::HomePower), _) => &[Button::Home, Button::Side],
        (Some(Sequence::VolumeDownSide), _) => &[Button::VolumeDown, Button::Side],
        (Some(Sequence::VolumeSequence), Model::IpadNoHome) => &[Button::VolumeUp, Button::VolumeDown, Button::Top],
        (Some(Sequence::VolumeSequence), _) => &[Button::VolumeUp, Button::VolumeDown, Button::Side],
        (Some(Sequence::MenuPlayPause), _) => &[Button::Menu, Button::PlayPause],
        (Some(Sequence::Cable), _) => &[Button::Cable],
    }
}

/// A small ring spinner for lists, distinct from the device's spokes: a
/// faint circle with a blue arc turning once a second.
pub fn ring(size: f32, seconds: f32) -> Div {
    let turn = gpui::radians(seconds.rem_euclid(1.0) * std::f32::consts::TAU);
    div()
        .relative()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .child(at(0., 0., size, size).child(svg().path("device/ring-track.svg").size_full().text_color(c(PANEL_LINE))))
        .child(
            at(0., 0., size, size)
                .child(svg().path("device/ring-arc.svg").size_full().text_color(c(BLUE)).with_transformation(gpui::Transformation::rotate(turn))),
        )
}

/// The glyph, centred on the body of `width`×367 at `left`.
fn glyph(glyph: Glyph, left: f32, width: f32, step: usize) -> Option<Div> {
    let centre = |w: f32, h: f32| at(left + (width - w) / 2., 16. + (367. - h) / 2., w, h);
    Some(match glyph {
        Glyph::None => return None,
        Glyph::Check => centre(44., 44.).child(svg().path("device/check.svg").size_full().text_color(ca(0xc0caf599))),
        Glyph::Spinner => {
            // The design's eight spokes, brightest first, turning one step at a time.
            const ALPHA: [f32; 8] = [1.0, 0.8863, 0.7725, 0.6588, 0.5412, 0.4275, 0.3137, 0.2];
            let mut spinner = centre(32., 32.).opacity(0.6);
            for i in 0..8 {
                let alpha = ALPHA[(i + 8 - step % 8) % 8];
                let color = Hsla { a: alpha, ..c(SUBTITLE) };
                spinner = spinner.child(at(0., 0., 32., 32.).child(svg().path(format!("device/spoke-{}.svg", i + 1)).size_full().text_color(color)));
            }
            spinner
        }
        // The stamp's wordmark; without one, the system's name.
        Glyph::Wordmark if crate::assets::WORDMARK.get().is_some() => {
            centre(120., 28.15).child(svg().path("device/wordmark.svg").size_full().text_color(ca(0xc0caf566)))
        }
        Glyph::Wordmark => centre(160., 28.)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(18.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(ca(0xc0caf566))
            .child(orchard_flow::system_name()),
        Glyph::Sad => centre(52., 52.)
            .flex()
            .items_center()
            .justify_center()
            .font_family(MONO)
            .text_size(px(40.))
            .text_color(c(MUTED))
            .child(":("),
        Glyph::Unplugged => centre(36., 36.).child(svg().path("device/unplugged.svg").size_full().text_color(c(RED))),
        Glyph::Alert => centre(36., 36.).child(svg().path("device/alert.svg").size_full().text_color(c(RED))),
        Glyph::Usb => centre(36., 36.).child(svg().path("icons/plug.svg").size_full().text_color(c(MUTED))),
    })
}

/// The body's drop shadow (design: 0 16 40 #00000033), baked with dithering
/// by tools/shadows.py: drawn by the GPU it bands on the dark window.
fn shadow(model: Model, left: f32, width: f32) -> Div {
    let name = match model {
        Model::IpadHome | Model::Ipod => "ipad-home",
        Model::IpadNoHome => "ipad-no-home",
        Model::IphoneHome => "iphone-home",
        Model::IphoneNoHome => "iphone-no-home",
        Model::AppleTvRemote | Model::AppleTvCable | Model::FireTvStick | Model::Galaxy => unreachable!("drawn without a body's shadow"),
    };
    shadow_of(name, left, 16., width, 367.)
}

/// The baked shadow `shadow-NAME.png` of a body at `x`, `y`, `w`×`h`.
fn shadow_of(name: &str, x: f32, y: f32, w: f32, h: f32) -> Div {
    const MARGIN: f32 = 80.;
    at(x - MARGIN, y - MARGIN, w + 2. * MARGIN, h + 2. * MARGIN).child(img(format!("device/shadow-{name}.png")).size_full())
}

/// While waiting, waves leave the device and travel outward, fading as
/// they grow, like a radio ping: one every PERIOD / WAVES seconds.
pub fn waves(view: &DeviceView, seconds: f32) -> Option<Div> {
    if !view.rings {
        return None;
    }
    const PERIOD: f32 = 6.0;
    const WAVES: usize = 3;
    const FROM: f32 = 340.;
    const TO: f32 = 540.;
    let error = view.tint == Tint::Error;
    // The design's innermost ring, the brightest, is where a wave starts.
    let base = if error { ca(0xf7768e21) } else { ca(0x7aa2f716) };
    let mut layer = div().absolute().left(px(0.)).top(px(0.)).w(px(WIDTH)).h(px(HEIGHT));
    for i in 0..WAVES {
        let t = (seconds / PERIOD + i as f32 / WAVES as f32).rem_euclid(1.0);
        let size = FROM + (TO - FROM) * (1. - (1. - t).powi(2));
        // Fades in over the first tenth, then out as it grows.
        let alpha = base.a * 2.2 * (t * 10.).min(1.) * (1. - t).powf(1.6);
        let x = (WIDTH - size) / 2.;
        let y = 16. + 367. / 2. - size / 2.;
        layer = layer.child(at(x, y, size, size).rounded_full().border_1().border_color(Hsla { a: alpha, ..base }));
    }
    Some(layer)
}

fn bar(x: f32, y: f32, w: f32, h: f32, color: Hsla, radius: [f32; 4]) -> Div {
    let r = |v: f32| -> Pixels { px(v) };
    at(x, y, w, h)
        .bg(color)
        .rounded_tl(r(radius[0]))
        .rounded_tr(r(radius[1]))
        .rounded_br(r(radius[2]))
        .rounded_bl(r(radius[3]))
}

/// `view`'s device, or for `view.pair` (1.11) the iPhone with a Home button
/// in front on the left and the iPad without one behind on the right, every
/// button of both in sight.
pub fn drawing(view: &DeviceView, seconds: f32, guide: Option<crate::guide::Look>) -> Div {
    drawing_shaded(view, seconds, guide, 1.)
}

/// [`drawing`] with its shadow at `shade` (0…1): a device that appears
/// fades in first and casts its shadow after.
pub fn drawing_shaded(view: &DeviceView, seconds: f32, guide: Option<crate::guide::Look>, shade: f32) -> Div {
    if !view.pair {
        return device_shaded(view, seconds, guide, shade);
    }
    let iphone = DeviceView { model: Model::IphoneHome, rings: false, pair: false, ..*view };
    let ipad = DeviceView { pair: false, ..*view };
    div()
        .relative()
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .flex_none()
        .child(at(35., -10., WIDTH, HEIGHT).child(device_shaded(&ipad, seconds, guide, shade)))
        .child(at(-85., 20., WIDTH, HEIGHT).child(device_shaded(&iphone, seconds, guide, shade)))
}

/// Only the screen of the device as `view` describes it, with its glyph, at
/// the place it has in [`device`]: what a change on the same device fades
/// out over the new look, the frame and its shadow staying as they are.
pub fn screen_only(view: &DeviceView, seconds: f32) -> Div {
    let step = (seconds * 10.) as usize;
    let p = paint(view);
    let mut frame = div().relative().w(px(WIDTH)).h(px(HEIGHT)).flex_none();
    // Inside the body, the screen sits within its 1 px border: one more.
    let screen = |x: f32, y: f32, w: f32, h: f32, r: f32| at(x + 1., y + 16. + 1., w, h).bg(p.screen).rounded(px(r)).border_1().border_color(p.screen_line);
    let (left, width) = match view.model {
        // No screen, no glyph: nothing to fade.
        Model::AppleTvRemote | Model::AppleTvCable | Model::FireTvStick | Model::Galaxy => return frame,
        Model::IpadHome | Model::Ipod => {
            frame = frame.child(screen(15. + 17., 33., 226., 301., 1.));
            (15., 260.)
        }
        Model::IpadNoHome => {
            frame = frame.child(screen(12.5 + 15., 15., 235., 337., 18.));
            (12.5, 265.)
        }
        Model::IphoneHome => {
            frame = frame.child(screen(56. + 11.5, 45.5, 155., 276., 1.));
            (56., 178.)
        }
        Model::IphoneNoHome => {
            frame = frame
                .child(at(54.5 + 10. + 1., 16. + 10. + 1., 161., 347.).child(svg().path("device/notch-screen-fill.svg").size_full().text_color(p.screen)))
                .child(at(54.5 + 10. + 1., 16. + 10. + 1., 161., 347.).child(svg().path("device/notch-screen-line.svg").size_full().text_color(p.screen_line)));
            (54.5, 181.)
        }
    };
    if let Some(g) = glyph(view.glyph, left, width, step) {
        frame = frame.child(g);
    }
    frame
}

/// The device as `view` describes it, `seconds` into the app's life (for
/// the spinner). The waves are a separate layer ([`waves`]).
pub fn device(view: &DeviceView, seconds: f32, guide: Option<crate::guide::Look>) -> Div {
    device_shaded(view, seconds, guide, 1.)
}

/// [`device`] with its shadow at `shade` (0…1).
pub fn device_shaded(view: &DeviceView, seconds: f32, guide: Option<crate::guide::Look>, shade: f32) -> Div {
    // The shadow, as faded as asked (none at all at 0).
    let shadow = |model: Model, left: f32, width: f32| if shade <= 0.001 { div() } else { shadow(model, left, width).opacity(shade) };
    let step = (seconds * 10.) as usize;
    let p = paint(view);
    let pressed = pressed(view.buttons, view.model);
    // Each pressed button in its own colour (theme::button_color's). While
    // "Guide me" runs, the ones of the moment glow and the rest are muted.
    // The remote's Menu and the cable are held as Home is, Play/Pause as Power.
    let as_guide = |b: Button| match b {
        Button::Top | Button::Side | Button::PlayPause => crate::guide::Button::Power,
        Button::Home | Button::Menu | Button::Cable => crate::guide::Button::Home,
        Button::VolumeUp => crate::guide::Button::VolumeUp,
        Button::VolumeDown => crate::guide::Button::VolumeDown,
    };
    // How lit the button is, 0…1 (fading in and out with the guide's timeline).
    let level = |b: Button| if pressed.contains(&b) { guide.map(|g| g.levels[as_guide(b).slot()]).unwrap_or(0.) } else { 0. };
    // How far the run's look is faded in (0…1): muted buttons come back with it.
    let fade = guide.map(|g| g.fade).unwrap_or(0.);
    let button = |b: Button| {
        if !pressed.contains(&b) {
            return p.idle_button;
        }
        let mut color = match b {
            Button::Top | Button::Side | Button::PlayPause => c(BUTTON_POWER),
            Button::VolumeUp => c(BUTTON_VOLUME_UP),
            Button::Home | Button::VolumeDown | Button::Menu | Button::Cable => c(BUTTON_OTHER),
        };
        if guide.is_some() {
            color.a = 1. - (1. - (0.35 + 0.65 * level(b))) * fade;
        }
        color
    };
    // The glow: a soft halo in the button's colour.
    let shine = |d: Div, b: Button| {
        let lit = level(b);
        if lit < 0.01 {
            return d;
        }
        let mut halo = button(b);
        halo.a = 0.8 * lit * fade;
        d.shadow(vec![gpui::BoxShadow { color: halo, offset: gpui::point(px(0.), px(0.)), blur_radius: px(10.), spread_radius: px(1.) }])
    };
    let mut frame = div().relative().w(px(WIDTH)).h(px(HEIGHT)).flex_none();
    let body = |left: f32, width: f32, radius: f32| {
        at(left, 16., width, 367.).bg(c(0x1f2230)).rounded(px(radius)).border_1().border_color(p.body_line)
    };
    let screen = |x: f32, y: f32, w: f32, h: f32, r: f32| at(x, y, w, h).bg(p.screen).rounded(px(r)).border_1().border_color(p.screen_line);
    let (body_left, body_width) = match view.model {
        // No drawing of it yet: the frame stays empty.
        Model::Galaxy => return frame,
        // Opened for its way into download mode (5.23): the board.
        Model::FireTvStick => {
            let shadows = |d: Div, parts: &[(&str, f32, f32, f32, f32)]| {
                if shade <= 0.001 {
                    return d;
                }
                parts.iter().fold(d, |d, &(name, x, y, w, h)| d.child(shadow_of(name, x, y, w, h).opacity(shade)))
            };
            // Opened for its way into download mode (5.23): the board.
            if view.open {
                return board(&p, frame, board_seconds(), shadows);
            }
            if let Some(seconds) = board_closing() {
                return board(&p, frame, seconds, shadows);
            }
            return fire_tv(&p, frame, &shadows);
        }
        Model::AppleTvRemote | Model::AppleTvCable => {
            let shadows = |d: Div, parts: &[(&str, f32, f32, f32, f32)]| {
                if shade <= 0.001 {
                    return d;
                }
                parts.iter().fold(d, |d, &(name, x, y, w, h)| d.child(shadow_of(name, x, y, w, h).opacity(shade)))
            };
            return apple_tv(view, &p, frame, shadows, &button, &shine, &level, fade);
        }
        Model::IpadHome | Model::Ipod => {
            frame = frame.child(shadow(Model::IpadHome, 15., 260.));
            frame = frame
                .child(
                    body(15., 260., 22.)
                        .child(screen(17., 33., 226., 301., 1.))
                        .child(at(127., 14., 5., 5.).rounded_full().bg(c(0x414868)))
                        .child(shine(at(121., 342., 18., 18.).rounded_full().border_2().border_color(button(Button::Home)), Button::Home)),
                )
                .child(shine(bar(241., 12., 17., 4., button(Button::Top), [2., 2., 0., 0.]), Button::Top));
            (15., 260.)
        }
        Model::IpadNoHome => {
            frame = frame.child(shadow(Model::IpadNoHome, 12.5, 265.));
            frame = frame
                .child(body(12.5, 265., 27.).child(screen(15., 15., 235., 337., 18.)))
                .child(shine(bar(220., 12., 18., 4., button(Button::Top), [2., 2., 0., 0.]), Button::Top))
                .child(shine(bar(277.5, 53., 4., 26., button(Button::VolumeUp), [0., 2., 2., 0.]), Button::VolumeUp))
                .child(shine(bar(277.5, 86., 4., 26., button(Button::VolumeDown), [0., 2., 2., 0.]), Button::VolumeDown));
            (12.5, 265.)
        }
        Model::IphoneHome => {
            frame = frame.child(shadow(Model::IphoneHome, 56., 178.));
            frame = frame
                .child(
                    body(56., 178., 26.)
                        .child(screen(11.5, 45.5, 155., 276., 1.))
                        .child(at(69., 21., 40., 4.).rounded(px(2.)).bg(c(0x414868)))
                        .child(at(52., 19., 7., 7.).rounded_full().bg(c(0x414868)))
                        .child(shine(at(75.5, 330., 27., 27.).rounded_full().border_2().border_color(button(Button::Home)), Button::Home)),
                )
                .child(shine(bar(234., 114., 3., 34., button(Button::Side), [0., 1.5, 1.5, 0.]), Button::Side))
                .child(bar(53., 69., 3., 15., p.idle_button, [1.5, 0., 0., 1.5]))
                .child(shine(bar(53., 109., 3., 24., button(Button::VolumeUp), [1.5, 0., 0., 1.5]), Button::VolumeUp))
                .child(shine(bar(53., 141., 3., 24., button(Button::VolumeDown), [1.5, 0., 0., 1.5]), Button::VolumeDown));
            (56., 178.)
        }
        Model::IphoneNoHome => {
            frame = frame.child(shadow(Model::IphoneNoHome, 54.5, 181.));
            // The notched screen is a path: fill and outline drawn separately.
            frame = frame
                .child(
                    body(54.5, 181., 30.)
                        .child(at(10., 10., 161., 347.).child(svg().path("device/notch-screen-fill.svg").size_full().text_color(p.screen)))
                        .child(at(10., 10., 161., 347.).child(svg().path("device/notch-screen-line.svg").size_full().text_color(p.screen_line))),
                )
                .child(shine(bar(235.5, 113., 3., 30., button(Button::Side), [0., 1.5, 1.5, 0.]), Button::Side))
                .child(bar(51.5, 93., 3., 13., p.idle_button, [1.5, 0., 0., 1.5]))
                .child(shine(bar(51.5, 134., 3., 24., button(Button::VolumeUp), [1.5, 0., 0., 1.5]), Button::VolumeUp))
                .child(shine(bar(51.5, 169., 3., 24., button(Button::VolumeDown), [1.5, 0., 0., 1.5]), Button::VolumeDown));
            (54.5, 181.)
        }
    };
    if let Some(g) = glyph(view.glyph, body_left, body_width, step) {
        frame = frame.child(g);
    }
    frame
}

/// When the board (5.23) last opened (`true`) or closed (`false`), for its
/// transitions: the zoom in as it opens, the same zoom backwards as it closes.
static BOARD_SINCE: std::sync::Mutex<Option<(std::time::Instant, bool)>> = std::sync::Mutex::new(None);

/// The board opens now (`true`), or closes (`false`): a close only plays
/// back after an open (no zoom out where the board never showed).
pub fn board_opened(open: bool) {
    let mut since = BOARD_SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let was_open = since.is_some_and(|(_, o)| o);
    *since = (open || was_open).then(|| (std::time::Instant::now(), open));
}

/// Seconds into the board's opening; past its end where none runs.
fn board_seconds() -> f32 {
    match *BOARD_SINCE.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((at, true)) => at.elapsed().as_secs_f32(),
        _ => f32::MAX,
    }
}

/// While the board closes: where its opening is, played backwards (the
/// points go out, then the zoom out to the stick).
fn board_closing() -> Option<f32> {
    match *BOARD_SINCE.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((at, false)) => {
            let t = at.elapsed().as_secs_f32();
            (t < POINTS).then_some(POINTS - t)
        }
        _ => None,
    }
}

/// How long the board's transition takes: the zoom as long as the app's
/// device slides (420 ms), then the points (OfxmA's order).
const OPENING: f32 = 0.42;
const POINTS: f32 = 0.78;

/// Whether the board's transition still moves (frames are drawn for it).
pub fn board_animating() -> bool {
    board_seconds() < POINTS || board_closing().is_some()
}

/// The board drawing's place in the 290×400 frame: its SVG (TS5pC, 431×400)
/// sits as the design's 360 px column has it.
const BOARD_X: f32 = -45.5;

/// The Fire TV Stick opened (5.23, TS5pC): its board with the CLK and GND
/// points and their magnifiers, the dashed wire between them. As the screen
/// opens (OfxmA) the view zooms into the very stick the screen before showed
/// (`fire_tv`, same frame): the stick's outline becomes the board's, the
/// remote and the cable leave the picture as the zoom passes them, and the
/// board's parts come up inside the outline as one image (no shape fades on
/// its own, so nothing blinks). Then the points, their magnifiers and the
/// wire light up, and it stays. Closing plays it backwards.
///
/// The board, its points and the cable (a copy tinted #414868) are SVG
/// images: gpui rasterises an image once (at 2x) and only scales it, so the
/// zoom draws nothing again per frame. They are loaded with the stick's
/// drawing on the screens before (`fire_tv_parts`), else the first one
/// arrived partway through the zoom and popped up whole.
fn board(p: &Paint, frame: Div, seconds: f32, shadows: impl Fn(Div, &[(&str, f32, f32, f32, f32)]) -> Div) -> Div {
    // Snappy: an ease-out (quartic) that starts fast and settles softly.
    let smooth = |t: f32| 1. - (1. - t.clamp(0., 1.)).powi(4);
    let z = smooth(seconds / OPENING);
    // Fades ease in and out (no jump at their start); only the movement is snappy.
    let fade = |t: f32| {
        let t = t.clamp(0., 1.);
        t * t * (3. - 2. * t)
    };
    let points = fade((seconds - OPENING) / (POINTS - OPENING));
    // The stick's body as `fire_tv` draws it, and the board's body: in the
    // board drawing's own space (TS5pC) and where it ends up in the frame.
    let (sx, sy, sw, sh): (f32, f32, f32, f32) = (34.5, 175., 143., 50.);
    let (bx, by, bw, bh) = (60.5, 85., 310., 103.);
    let (fx, fy) = (BOARD_X + bx, by);
    let s0 = sw / bw;
    // A zoom: the scale grows evenly (geometrically), the centre glides.
    let scale = s0 * (1. / s0).powf(z);
    let (cx0, cy0) = (sx + sw / 2., sy + sh / 2.);
    let (cx, cy) = (cx0 + (fx + bw / 2. - cx0) * z, cy0 + (fy + bh / 2. - cy0) * z);
    // The stick's drawing (fire_tv's space) and the board's (TS5pC's) in the frame.
    let zoom = scale / s0;
    let stick_at = |x: f32, y: f32, w: f32, h: f32| at(cx + (x - cx0) * zoom, cy + (y - cy0) * zoom, w * zoom, h * zoom);
    let board_at = |x: f32, y: f32, w: f32, h: f32| at(cx + (x - bx - bw / 2.) * scale, cy + (y - by - bh / 2.) * scale, w * scale, h * scale);
    let line = p.body_line;
    let mut frame = frame;
    // Remote and cable fade as the zoom passes them: gone by 60 % of it.
    let rest = 1. - (z / 0.6).clamp(0., 1.);
    if rest > 0.001 {
        let mut around = at(0., 0., WIDTH, HEIGHT).opacity(rest);
        // The cable and the remote, zoomed with the stick: they leave the picture.
        // As an image (the cable in its idle colour), scaled as the board's layers.
        around = around.child(stick_at(0., 0., 290., 422.).child(img("device/firetv-cable-zoom.svg").size_full()));
        around = around.child(stick_at(177.5, 194., 8., 12.).rounded(px(2. * zoom)).bg(p.idle_button));
        around = shadows(around, &[("firetv-remote", cx + (208.5 - cx0) * zoom, cy + (82. - cy0) * zoom, 64. * zoom, 236. * zoom)]);
        let mut remote = stick_at(208.5, 82., 64., 236.).bg(c(0x1f2230)).rounded(px(32. * zoom)).border_1().border_color(line);
        let ring = |x: f32, y: f32, d: f32| border_w(at((x - 208.5 - 1.) * zoom, (y - 82. - 1.) * zoom, d * zoom, d * zoom).rounded_full(), 1.5).border_color(p.idle_button);
        for (x, y, d) in [(232.5, 102., 16.), (217.5, 132., 46.), (230.5, 145., 20.)] {
            remote = remote.child(ring(x, y, d));
        }
        for y in [202., 228.] {
            for x in [216.5, 233.5, 250.5] {
                remote = remote.child(ring(x, y, 14.));
            }
        }
        frame = frame.child(around.child(remote));
    }
    // The outline: the stick's plug and body becoming the board's, solid.
    let lerp = |a: f32, b: f32| a + (b - a) * z;
    // The stick zoomed and the board as it grows: equal widths, the height from one to the other.
    let (w, h) = (bw * scale, lerp(sh * zoom, bh * scale));
    let body = (cx - w / 2., cy - h / 2., w, h);
    let plug0 = (cx + (18.5 - cx0) * zoom, cy + (188. - cy0) * zoom, 17. * zoom, 24. * zoom);
    let plug1 = (cx + (10.634 - bx - bw / 2.) * scale, cy + (107.44 - by - bh / 2.) * scale, 66.49 * scale, 62.33 * scale);
    let plug = (lerp(plug0.0, plug1.0), lerp(plug0.1, plug1.1), lerp(plug0.2, plug1.2), lerp(plug0.3, plug1.3));
    frame = shadows(frame, &[("firetv-stick", body.0, body.1, body.2, body.3)]);
    frame = frame
        .child(at(plug.0, plug.1, plug.2, plug.3).bg(c(0x1f2230)).rounded(px(2.)).border_1().border_color(line))
        .child(at(body.0, body.1, body.2, body.3).bg(c(0x1f2230)).rounded(px(lerp(12. * zoom, 6.))).border_1().border_color(line));
    // The board's parts inside, as one image over the solid outline.
    let parts = fade((z - 0.25) / 0.75);
    if parts > 0.001 {
        frame = frame.child(board_at(0., 0., 431., 400.).opacity(parts).child(img("device/firetv-board.svg").size_full()));
    }
    if points > 0.001 {
        frame = frame.child(at(BOARD_X, 0., 431., 400.).opacity(points).child(img("device/firetv-points.svg").size_full()));
    }
    frame
}

/// The Fire TV Stick ("Device · Fire TV Stick", H1Bic): the stick with its
/// cable going down, and the remote beside it. No screen and no glyph: its
/// states are its outlines (`p`: red for an error) and the waves while
/// waiting (Device states · Fire TV Stick, TEMnv).
fn fire_tv(p: &Paint, frame: Div, shadows: &impl Fn(Div, &[(&str, f32, f32, f32, f32)]) -> Div) -> Div {
    fire_tv_parts(p, frame, shadows, true)
}

/// [`fire_tv`], or without the stick itself (`stick` false): its remote and
/// cable alone, as they fade while the board grows out of the stick (5.23).
fn fire_tv_parts(p: &Paint, frame: Div, shadows: &impl Fn(Div, &[(&str, f32, f32, f32, f32)]) -> Div, stick: bool) -> Div {
    let line = p.body_line;
    // The cable and the plug in the stick's port, then the stick over them.
    let mut frame = frame
        .child(at(0., 0., 290., 422.).child(svg().path("device/firetv-cable.svg").size_full().text_color(p.idle_button)));
    if stick {
        frame = frame.child(at(18.5, 188., 17., 24.).bg(c(0x1f2230)).rounded(px(2.)).border_1().border_color(line));
        frame = shadows(frame, &[("firetv-stick", 34.5, 175., 143., 50.)]).child(at(34.5, 175., 143., 50.).bg(c(0x1f2230)).rounded(px(12.)).border_1().border_color(line));
        frame = frame.child(at(173.5, 194., 2., 12.).rounded(px(1.)).bg(p.idle_button));
    }
    frame = frame.child(at(177.5, 194., 8., 12.).rounded(px(2.)).bg(p.idle_button));
    // The remote: its buttons are 1.5 px rings.
    frame = shadows(frame, &[("firetv-remote", 208.5, 82., 64., 236.)]);
    // At their places in the frame; children sit inside the remote's 1 px border.
    let ring = |x: f32, y: f32, d: f32| border_w(at(x - 208.5 - 1., y - 82. - 1., d, d).rounded_full(), 1.5).border_color(p.idle_button);
    let mut remote = at(208.5, 82., 64., 236.).bg(c(0x1f2230)).rounded(px(32.)).border_1().border_color(line);
    for (x, y, d) in [(232.5, 102., 16.), (217.5, 132., 46.), (230.5, 145., 20.)] {
        remote = remote.child(ring(x, y, d));
    }
    for y in [202., 228.] {
        for x in [216.5, 233.5, 250.5] {
            remote = remote.child(ring(x, y, 14.));
        }
    }
    // The board's pictures, loaded here already and never seen: gpui loads
    // an image the first time it is drawn, and the board's would otherwise
    // arrive only partway through its zoom (5.23) and pop up whole.
    let preload = |name: &'static str| at(0., 0., 1., 1.).opacity(0.).child(img(name).size_full());
    frame.child(remote).child(preload("device/firetv-board.svg")).child(preload("device/firetv-points.svg")).child(preload("device/firetv-cable-zoom.svg"))
}

/// A border of `width` (fractional, as the design's 1.5 px button strokes).
fn border_w(mut d: Div, width: f32) -> Div {
    let w: gpui::AbsoluteLength = px(width).into();
    let edges = &mut d.style().border_widths;
    (edges.top, edges.right, edges.bottom, edges.left) = (Some(w), Some(w), Some(w), Some(w));
    d
}

/// The Apple TV ("Device · Apple TV (box and Siri Remote)", WC7pD): the box
/// with the Siri Remote beside it (Apple TV HD), or with the diagnostics
/// cable and, where it goes out and back in, the power cord (Apple TV 4K).
/// No screen and no glyph: its states are its outlines (`p`, as every
/// drawing's: red for an error), its buttons and its cables (Device states ·
/// Apple TV).
#[allow(clippy::too_many_arguments)]
fn apple_tv(
    view: &DeviceView,
    p: &Paint,
    mut frame: Div,
    shadows: impl Fn(Div, &[(&str, f32, f32, f32, f32)]) -> Div,
    button: &dyn Fn(Button) -> Hsla,
    shine: &dyn Fn(Div, Button) -> Div,
    level: &dyn Fn(Button) -> f32,
    fade: f32,
) -> Div {
    // The box: 16 px corners on top, 8 below; the line where its top ends,
    // and the status light. Children sit inside the 1 px border.
    let body = |x: f32, y: f32| {
        at(x, y, 186., 159.5)
            .bg(c(0x1f2230))
            .rounded_tl(px(16.))
            .rounded_tr(px(16.))
            .rounded_br(px(8.))
            .rounded_bl(px(8.))
            .border_1()
            .border_color(p.body_line)
            .child(at(0., 92., 184., 1.).bg(c(LINE)))
            .child(at(159., 123., 4., 4.).rounded_full().bg(p.idle_button))
    };
    // A cable (path and plug), in `color`; lit, with the design's glow.
    let cable = |frame: Div, name: &str, plug_x: f32, color: Hsla, glow: f32| {
        let mut frame = frame;
        if glow > 0.01 {
            let mut halo = color;
            halo.a = 0.8 * glow;
            frame = frame.child(at(0., 0., WIDTH, HEIGHT).child(svg().path(format!("device/appletv-{name}-glow.svg")).size_full().text_color(halo)));
        }
        frame
            .child(at(0., 0., WIDTH, HEIGHT).child(svg().path(format!("device/appletv-{name}.svg")).size_full().text_color(color)))
            .child(at(plug_x, 338., 8., 16.).rounded(px(2.)).bg(color))
    };
    match view.model {
        Model::AppleTvCable => {
            // Lit while the run restarts it (5.21); otherwise as idle as the rest.
            let lit = level(Button::Cable) * fade;
            let mut color = p.idle_button;
            if lit > 0.01 {
                color = c(BUTTON_OTHER);
            }
            if view.cord {
                frame = cable(frame, "cord", 30., c(BUTTON_POWER), 0.);
            }
            frame = cable(frame, "cable", 252., color, lit);
            frame = shadows(frame, &[("appletv-box", 52., 110., 186., 159.5)]);
            frame.child(body(52., 110.))
        }
        _ => {
            // Each part over its own shadow: the remote's falls on the box.
            frame = shadows(frame, &[("appletv-box", 12., 158.5, 186., 159.5)]).child(body(12., 158.5));
            frame = shadows(frame, &[("appletv-remote", 212., 82., 72., 236.)]);
            // The remote's buttons: round, 21 px, 1.5 px outlines; the
            // volume rocker 21×53.
            let key = |x: f32, y: f32, h: f32, color: Hsla| border_w(at(x, y, 21., h).rounded(px(10.5)), 1.5).border_color(color);
            let remote = at(212., 82., 72., 236.)
                .bg(c(0x1f2230))
                .rounded(px(10.))
                .border_1()
                .border_color(p.body_line)
                // The touch surface's lower edge.
                .child(at(0., 86., 70., 1.).bg(c(LINE)))
                .child(shine(key(6.5, 98.5, 21., button(Button::Menu)), Button::Menu))
                .child(key(42.5, 98.5, 21., p.idle_button))
                .child(key(6.5, 130.5, 21., p.idle_button))
                .child(shine(key(6.5, 162.5, 21., button(Button::PlayPause)), Button::PlayPause))
                .child(key(42.5, 130.5, 53., p.idle_button));
            frame.child(remote)
        }
    }
}
