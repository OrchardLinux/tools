//! The text column of each screen, as the .pen file designs it. Copy is the
//! approved copy, verbatim.
use crate::theme::*;
use crate::Installer;
use gpui::{div, prelude::*, px, svg, AnyElement, Context, Div, FontWeight, Hsla, SharedString};
use orchard_flow::ScreenKind;
use orchard_flow::rules::{FoundView, Next};
use orchard_flow::{Device, Event, Model, OsVersion, Sequence, State, UsbMode};

/// Makes a clickable element a keyboard stop too: Tab reaches it, Enter or
/// Space press it, and `ring` styles it while focused.
pub fn pressable(
    el: gpui::Stateful<Div>,
    ring: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
    cx: &mut Context<Installer>,
    act: impl Fn(&mut Installer, &mut gpui::Window, &mut Context<Installer>) + 'static,
) -> gpui::Stateful<Div> {
    // Rings only while navigating by keyboard. gpui turns Enter and Space on
    // a focused element into a click, so on_click covers the keyboard too.
    let el = if crate::keyboard() { el.focus(ring) } else { el };
    // Behind an open dialog, no keyboard stop (the dialog traps focus); in
    // the dialog, after its default choice.
    let el = if !crate::focusable_now() {
        // Still focusable (focus returns here when the dialog closes), but
        // out of the Tab order.
        el.tab_index(0).tab_stop(false)
    } else if crate::in_dialog() {
        el.tab_index(1)
    } else {
        el.tab_index(0)
    };
    el.on_click(cx.listener(move |this, e: &gpui::ClickEvent, window, cx| {
        // The key that closed a dialog finishes as a press on whatever got
        // focus back; ignore that one.
        if matches!(e, gpui::ClickEvent::Keyboard(_)) && this.dialog_closed_at.is_some_and(|t| t.elapsed().as_millis() < 400) {
            return;
        }
        act(this, window, cx)
    }))
}

/// A link's frame: invisible at rest (the padding is cancelled by a negative
/// margin, so it sits where the text would), a ghost button when focused.
pub fn link(id: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .px(px(6.))
        .mx(px(-6.))
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .hover(|s| s.opacity(0.8))
}

/// The ghost button look of a focused link.
pub fn link_ring(s: gpui::StyleRefinement) -> gpui::StyleRefinement {
    s.bg(c(PANEL)).border_color(c(LINE))
}

/// A Lucide icon from the designs, `size` px, in `color`.
pub fn icon(name: &str, size: f32, color: Hsla) -> Div {
    icon_turned(name, size, color, 0.)
}

/// The same, turned clockwise by `turn` (0…1, a full turn).
pub fn icon_turned(name: &str, size: f32, color: Hsla, turn: f32) -> Div {
    div()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(SharedString::from(format!("icons/{name}.svg")))
                .size(px(size * 0.92))
                .text_color(color)
                .with_transformation(gpui::Transformation::rotate(gpui::percentage(turn))),
        )
}

pub fn column() -> Div {
    div().w_full().flex().flex_col().gap(px(44.))
}

/// A run of instruction text.
pub enum Part {
    Text(&'static str),
}

use Part::Text as T;

pub struct Step {
    pub parts: &'static [Part],
    pub duration: Option<&'static str>,
}

/// The table's height for `rows` rows (fractional while it animates): each
/// row 48 px, a 1 px line between rows, the 1 px frame.
fn table_height(rows: f32) -> f32 {
    rows * 48. + (rows - 1.).max(0.) + 2.
}

/// The step table at its natural height, for steps that wrap.
pub fn steps_natural(steps: &'static [Step]) -> Div {
    table(steps, None, None)
}

/// How much "Guide me" darkens what isn't the moment's (at full fade).
const GUIDE_DARKEN: f32 = 0.72;

/// The countdown circle of a guided step: a faint disc, filled clockwise
/// from the top as `progress` (0…1) goes, in `color`.
pub(crate) fn countdown(progress: f32, color: gpui::Hsla) -> impl IntoElement {
    let size = 16.;
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = gpui::point(bounds.origin.x + px(size / 2.), bounds.origin.y + px(size / 2.));
            let r = size / 2.;
            let disc = |from: f32, sweep: f32| {
                let mut path = gpui::PathBuilder::fill();
                path.move_to(center);
                let steps = (48. * sweep.abs()).ceil().max(2.) as usize;
                for i in 0..=steps {
                    let a = (from + sweep * i as f32 / steps as f32) * std::f32::consts::TAU;
                    path.line_to(gpui::point(center.x + px(r * a.sin()), center.y - px(r * a.cos())));
                }
                path.close();
                path.build().ok()
            };
            if let Some(track) = disc(0., 1.) {
                window.paint_path(track, c(PANEL_LINE));
            }
            if progress > 0.001 {
                if let Some(done) = disc(0., progress.min(1.)) {
                    window.paint_path(done, color);
                }
            }
        },
    )
    .w(px(size))
    .h(px(size))
    .flex_none()
}

/// The colour of a guided step's countdown: Power's when it is held, else
/// the last glowing button's.
fn guide_color(glow: &[crate::guide::Button]) -> gpui::Hsla {
    use crate::guide::Button as G;
    let name = if glow.contains(&G::Power) {
        "Power"
    } else {
        match glow.last() {
            Some(G::VolumeUp) => "Volume Up",
            _ => "",
        }
    };
    c(button_color(name))
}

fn table(steps: &'static [Step], rows: Option<f32>, guide: Option<(Option<crate::guide::Moment>, [f32; 6], f32)>) -> Div {
    let mut list = div().w_full();
    if let Some(rows) = rows {
        list = list.h(px(table_height(rows))).overflow_hidden();
    }
    let fixed = rows.is_some();
    // "Guide me" fades the table's own background and frame with the rest;
    // the moment's row keeps the full background below.
    let table_fade = 1. - GUIDE_DARKEN * guide.map(|(_, _, d)| d).unwrap_or(0.);
    let faded = |rgb: u32| {
        let mut color = c(rgb);
        color.a *= table_fade;
        color
    };
    let mut list = list
        .flex()
        .flex_col()
        .bg(faded(PANEL))
        .border_1()
        .border_color(faded(PANEL_LINE));
    for (i, step) in steps.iter().enumerate() {
        let moment = guide.and_then(|(m, _, _)| m).filter(|m| m.row == i);
        // How highlighted this row is (0…1, cross-fading between steps).
        let lit = guide.map(|(_, h, _)| h.get(i).copied().unwrap_or(0.)).unwrap_or(0.);
        let mut instruction = div().flex().flex_row().items_center().text_size(px(14.)).text_color(c(TEXT));
        // "Get ready" stands in for the cable step during the run.
        let get_ready: &'static [Part] = &[T("Get ready")];
        // It stays until the run is over and its darkening has faded.
        let running = guide.is_some_and(|(_, _, d)| d > 0.001);
        let parts = if running && i == 0 { get_ready } else { step.parts };
        for part in parts {
            let only = parts.len() == 1;
            instruction = match part {
                // A step of one plain run may wrap (2.1); runs with button names stay on one line.
                Part::Text(t) if only => instruction.flex_1().min_w(px(0.)).line_height(px(20.)).child(div().w_full().child(orchard_flow::for_device(t))),
                Part::Text(t) => instruction.child(div().whitespace_nowrap().child(orchard_flow::for_device(t))),
            };
        }
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .flex_none()
            .pt(px(12.))
            .pb(px(12.))
            .pl(px(22.))
            .pr(px(18.))
            .child(
                div().w(px(16.)).h(px(24.)).flex().items_center().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(format!("{}", i + 1)),
            )
            .child(instruction)
            // A single run of text fills the row itself; the spacer only pushes
            // a duration to the right of a step with button names.
            .when(parts.len() != 1 || !matches!(parts[0], Part::Text(_)), |r| r.child(div().flex_1()));
        if guide.is_some() {
            // Dark like the rest, brought back by its highlight: opacity and
            // background follow it, so the highlight cross-fades between rows.
            let mut bg = c(PANEL);
            bg.a = lit;
            row = row.bg(bg).opacity(table_fade + (1. - table_fade) * lit);
        }
        match moment {
            // The moment's row: its countdown instead of the duration.
            Some(m) => {
                if let Some(progress) = m.progress {
                    // The seconds left (none while settling), then the circle.
                    if let Some(left) = m.remaining {
                        row = row.child(div().font_family(MONO).text_size(px(12.)).text_color(c(SUBTITLE)).child(format!("{}", left.ceil() as u32)));
                    }
                    row = row.child(countdown(progress, guide_color(m.glow)));
                }
            }
            None => {
                if let Some(d) = step.duration {
                    row = row.child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(d));
                }
            }
        }
        if fixed {
            row = row.h(px(if i == 0 { 48. } else { 49. }));
        }
        if i > 0 {
            row = row.border_t_1().border_color(faded(PANEL_LINE));
        }
        list = list.child(row);
    }
    list
}

pub(crate) fn trouble(cx: &mut Context<Installer>) -> gpui::Stateful<Div> {
    let frame = pressable(link("trouble"), link_ring, cx, |this, _, cx| {
        this.trouble = true;
        cx.notify();
    });
    link_look(frame, "life-buoy", "Having trouble?", Tone::Accent)
}

/// A link's colour (the designs' Link component, `tone`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Help, as "Having trouble?".
    Accent,
    /// Another way, as "Options" and "Details".
    Muted,
    /// Something that can't be undone, as "Remove snapshot…".
    Danger,
}

impl Tone {
    fn color(self) -> Hsla {
        c(match self {
            Tone::Accent => BLUE,
            Tone::Muted => MUTED,
            Tone::Danger => RED,
        })
    }
}

/// The designs' Link: a 15 px icon and mono text in its tone, on a link
/// frame (`link`, made pressable by the caller). Every link looks like this.
pub fn link_look(frame: gpui::Stateful<Div>, icon_name: &str, label: impl Into<SharedString>, tone: Tone) -> gpui::Stateful<Div> {
    link_frame(frame).child(icon(icon_name, 15., tone.color())).child(link_text(label, tone))
}

/// The Link with its icon hidden (1.2's "Installing on a Fire TV Stick?").
pub fn link_look_plain(frame: gpui::Stateful<Div>, label: impl Into<SharedString>, tone: Tone) -> gpui::Stateful<Div> {
    link_frame(frame).child(link_text(label, tone))
}

fn link_frame(frame: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    frame.flex().flex_row().items_center().gap(px(6.)).py(px(4.))
}

fn link_text(label: impl Into<SharedString>, tone: Tone) -> Div {
    div().font_family(MONO).text_size(px(12.)).text_color(tone.color()).child(label.into())
}

/// A Link that sends a flow event.
pub fn event_link(id: &'static str, icon_name: &str, label: impl Into<SharedString>, tone: Tone, event: Event, cx: &mut Context<Installer>) -> gpui::Stateful<Div> {
    let frame = pressable(link(id), link_ring, cx, move |this, _, _| this.send(event.clone()));
    link_look(frame, icon_name, label, tone)
}

/// The header of a round into DFU mode: "Put your iPad in DFU mode", the
/// model and where the device is on its way there.
/// `at`: the mode badge after the device's name, if any (none while the
/// power cord goes out and back in, 5.22).
pub fn dfu_header(device: &Device, at: Option<&'static str>) -> Div {
    let (name, _) = kind(device);
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(title(format!("Put your {name} in DFU mode")))
        .child(div().flex().flex_row().items_center().gap(px(10.)).child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(device.name.clone())).children(at.map(|at| badge(at, AMBER))))
}

pub fn primary(id: &'static str, label: &'static str, padding_x: f32, padding_y: f32, event: Event, cx: &mut Context<Installer>) -> impl IntoElement {
    let button = div()
        .id(id)
        .px(px(padding_x - 1.))
        .py(px(padding_y - 1.))
        .border_1()
        .border_color(c(BLUE))
        .bg(c(BLUE))
        .hover(|s| s.bg(c(0x93b4f9)).border_color(c(0x93b4f9)))
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(ON_BLUE))
        .cursor_pointer()
        .child(label);
    pressable(button, |s| s.border_color(c(TITLE)), cx, move |this, _, _| this.send(event.clone()))
}

/// A dialog's default choice: a primary button that has focus when the
/// dialog opens and comes first in its Tab order, so Enter takes it.
pub fn default_button(id: &'static str, label: &'static str, event: Event, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> impl IntoElement {
    let button = div()
        .id(id)
        .track_focus(focus)
        .px(px(15.))
        .py(px(7.))
        .border_1()
        .border_color(c(BLUE))
        .bg(c(BLUE))
        .hover(|s| s.bg(c(0x93b4f9)).border_color(c(0x93b4f9)))
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(ON_BLUE))
        .cursor_pointer()
        .child(label);
    let button = if crate::keyboard() { button.focus(|s| s.border_color(c(TITLE))) } else { button };
    button.on_click(cx.listener(move |this, _, _, _| this.send(event.clone())))
}

/// An outlined button: another way.
pub fn secondary(id: &'static str, label: &'static str, padding_x: f32, padding_y: f32, event: Event, cx: &mut Context<Installer>) -> impl IntoElement {
    let button = div()
        .id(id)
        .px(px(padding_x))
        .py(px(padding_y))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child(label);
    pressable(button, |s| s.border_color(c(BLUE)), cx, move |this, _, _| this.send(event.clone()))
}

/// The red outlined button: another way that erases something ("Use the
/// whole iPad instead", the designs' destructive secondary Button).
pub fn destructive(id: &'static str, label: &'static str, padding_x: f32, padding_y: f32, event: Event, cx: &mut Context<Installer>) -> impl IntoElement {
    let button = div()
        .id(id)
        .px(px(padding_x))
        .py(px(padding_y))
        .border_1()
        .border_color(ca(0xf7768e80))
        .hover(|s| s.border_color(c(RED)).bg(ca(0xf7768e0f)))
        .text_size(px(14.))
        .text_color(c(RED))
        .cursor_pointer()
        .child(label);
    pressable(button, |s| s.border_color(c(RED)), cx, move |this, _, _| this.send(event.clone()))
}

/// The small outlined button (the title bar's "Restart to update"): 12 px,
/// as the designs' secondary small Button. Disabled, it is the same at 40 %
/// and takes no clicks.
pub fn secondary_small(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    cx: &mut Context<Installer>,
    act: impl Fn(&mut Installer, &mut gpui::Window, &mut Context<Installer>) + 'static,
) -> AnyElement {
    // The design's 2 × 12 padding includes the 1 px border.
    let button = div()
        .id(id)
        .px(px(11.))
        .py(px(1.))
        .border_1()
        .border_color(c(0x3b4261))
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(c(TEXT))
        .child(label);
    if !enabled {
        return button.opacity(0.4).into_any_element();
    }
    let button = button.cursor_pointer().hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)));
    pressable(button, |s| s.border_color(c(BLUE)), cx, act).into_any_element()
}

/// A small mono label in a 1 px frame of its color.
pub fn badge(label: impl Into<SharedString>, color: u32) -> Div {
    div()
        .px(px(7.))
        .py(px(2.))
        .border_1()
        .border_color(ca((color << 8) | 0x66))
        .font_family(MONO)
        .text_size(px(11.))
        .text_color(c(color))
        .child(label.into())
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(text.into())
}

/// The device's model on its own line (the launcher's screens).
fn model_name(device: &Device) -> Div {
    div().text_size(px(15.)).text_color(c(SUBTITLE)).child(device.name.clone())
}

pub(crate) fn model_line(device: &Device, label: &'static str, color: u32) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(device.name.clone()))
        .child(badge(label, color))
}

pub fn paragraph(text: impl Into<SharedString>) -> Div {
    div().w_full().text_size(px(14.)).line_height(px(21.)).text_color(c(SUBTITLE)).child(text.into())
}

pub(crate) fn kind(device: &Device) -> (&'static str, &'static str) {
    match device.model {
        Model::IpadHome | Model::IpadNoHome => ("iPad", "iPadOS"),
        Model::IphoneHome | Model::IphoneNoHome => ("iPhone", "iOS"),
        Model::Ipod => ("iPod touch", "iOS"),
        Model::AppleTvRemote | Model::AppleTvCable => ("Apple TV", "tvOS"),
        Model::FireTvStick => ("Fire TV Stick", "Fire OS"),
    }
}

/// The model, with the version where the device told it: "iPad (6th
/// generation) · iPadOS 16.5".
pub(crate) fn model_text(device: &Device) -> String {
    match device.os {
        OsVersion::Exact(version) => format!("{} · {} {version}", device.name, kind(device).1),
        _ => device.name.clone(),
    }
}

/// The mode a found device is in, as its badge says it; none while iOS runs.
pub(crate) fn mode_word(mode: UsbMode) -> Option<&'static str> {
    Some(match mode {
        UsbMode::Normal => return None,
        UsbMode::Dfu => "DFU mode",
        UsbMode::PwnedDfu => "pwned DFU mode",
        UsbMode::Recovery => "recovery mode",
        UsbMode::Pongo => "PongoOS",
        UsbMode::M1n1 => "m1n1",
        UsbMode::Install | UsbMode::Installed => "Linux",
    })
}

/// The designs' Status: what the window waits for, with the spinner. Every
/// waiting state shows it.
pub fn status(text: impl Into<SharedString>, seconds: f32) -> Div {
    waiting_line(text, seconds)
}

/// The same Status at 12 px (the title bar's "Updating…").
pub fn status_small(text: impl Into<SharedString>, seconds: f32) -> Div {
    div().flex().flex_row().items_center().gap(px(10.)).child(crate::device::ring(16., seconds)).child(div().text_size(px(12.)).line_height(px(17.)).text_color(c(MUTED)).child(text.into()))
}

/// What the window waits for, with a small spinner.
pub(crate) fn waiting_line(text: impl Into<SharedString>, seconds: f32) -> Div {
    div().flex().flex_row().items_center().gap(px(10.)).child(crate::device::ring(16., seconds)).child(div().text_size(px(14.)).text_color(c(MUTED)).child(text.into()))
}

/// 1.1: before anything is asked of the user: the system's name, large,
/// in the wordmark's colours.
fn welcome(cx: &mut Context<Installer>) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(44.))
        .child(wordmark())
        .child(primary("get-started", "Get started", 22., 11., Event::Continue, cx))
}

/// The system's wordmark where the installer has one (its stamp's), as wide
/// as the design's and as tall as its drawing asks; else its name.
fn wordmark() -> Div {
    const WIDTH: f32 = 520.;
    let shape = crate::assets::WORDMARK.get().and_then(|svg| {
        let text = String::from_utf8_lossy(&svg);
        let numbers: Vec<f32> = text.split("viewBox=\"").nth(1)?.split('"').next()?.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        match numbers.as_slice() {
            [_, _, w, h] if *w > 0. && *h > 0. => Some(h / w),
            _ => None,
        }
    });
    match shape {
        Some(ratio) => div().child(svg().path("device/wordmark.svg").w(px(WIDTH)).h(px(WIDTH * ratio)).text_color(c(BLUE))),
        None => div().text_size(px(72.)).font_weight(FontWeight::BOLD).child(crate::install_screens::gradient_text(orchard_flow::system_name())),
    }
}

/// The cable in its rings, where no one device is drawn (1.2, 1.3).
fn cable_art(rgb: u32, seconds: f32) -> Div {
    // Waves leave the plug and travel outward, fading as they grow, as
    // they leave the device on the other screens (device::waves).
    const PERIOD: f32 = 6.0;
    const WAVES: usize = 3;
    const FROM: f32 = 100.;
    const TO: f32 = 300.;
    let ring = |size: f32, alpha: f32| {
        let color = gpui::Hsla { a: alpha, ..c(rgb) };
        div().absolute().left(px((300. - size) / 2.)).top(px((300. - size) / 2.)).w(px(size)).h(px(size)).rounded_full().border_1().border_color(color)
    };
    let mut art = div().relative().w(px(300.)).h(px(300.)).flex_none();
    for i in 0..WAVES {
        let t = (seconds / PERIOD + i as f32 / WAVES as f32).rem_euclid(1.0);
        let size = FROM + (TO - FROM) * (1. - (1. - t).powi(2));
        // Fades in over the first tenth, then out as it grows.
        art = art.child(ring(size, 0.4 * (t * 10.).min(1.) * (1. - t).powf(1.6)));
    }
    art.child(ring(100., 0.5).bg(ca((rgb << 8) | 0x12)).flex().items_center().justify_center().child(icon("plug", 36., c(rgb))))
}

/// The art beside a screen's text, as the device is on the other screens.
fn beside_art(rgb: u32, seconds: f32, text: Div) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(48.))
        .child(div().w(px(328.)).flex_none().flex().flex_row().justify_center().child(cable_art(rgb, seconds)))
        .child(div().flex_1().min_w(px(0.)).child(text))
}

/// 1.2 (1.6 with a device that doesn't answer): nothing is connected yet.
/// `download`: the boards USB shows only in download mode, each with its
/// muted link to its steps (5.23).
fn connect(unresponsive: bool, usbmuxd: Option<Div>, download: &[Device], seconds: f32, cx: &mut Context<Installer>) -> Div {
    // From the flow's state (the driver asks usbmux once a second), not
    // asked here: this runs every frame.
    let usbmux_problem = usbmuxd.is_some();
    let mut head = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(title("Connect your device"))
        .child(paragraph("Plug your iPad or iPhone into this computer with a USB cable. Then unlock it and tap Trust."));
    if unresponsive {
        head = head.child(
            div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_runtime::usbmux::unresponsive_text_for(usbmux_problem)),
        );
    }
    // usbmuxd doesn't answer for the device running iPadOS.
    head = head.children(usbmuxd);
    let mut text = column().child(head).child(waiting_line("Looking for a device…", seconds));
    // In a row, so the link is as wide as its text.
    for device in download {
        let board = device.board.clone();
        let frame = pressable(link("download-steps"), link_ring, cx, move |this, _, _| this.send(Event::DownloadSteps(board.clone())));
        text = text.child(div().flex().flex_row().child(link_look_plain(frame, orchard_flow::download_link(device), Tone::Muted)));
    }
    beside_art(BLUE, seconds, text)
}

/// "Which iPadOS is on it?": asked where the device can't say.
fn version_question(device: &Device, cx: &mut Context<Installer>) -> Div {
    let os = kind(device).1;
    let below = device.os == OsVersion::Below15;
    let radio = |on: bool| {
        let mut circle = div().w(px(16.)).h(px(16.)).flex_none().rounded_full().border_1().border_color(c(if on { BLUE } else { MUTED })).flex().items_center().justify_center();
        if on {
            circle = circle.child(div().w(px(8.)).h(px(8.)).rounded_full().bg(c(BLUE)));
        }
        circle
    };
    let mut rows = div().flex().flex_col().gap(px(10.)).child(div().text_size(px(14.)).text_color(c(SUBTITLE)).child(format!("Which {os} is on it?")));
    for (id, label, on, answer) in [("version-15", format!("{os} 15 or later"), !below, OsVersion::AtLeast15), ("version-12", format!("{os} 12 to 14"), below, OsVersion::Below15)] {
        let row = div().id(id).flex().flex_row().items_center().gap(px(10.)).cursor_pointer().child(radio(on)).child(div().text_size(px(14.)).text_color(c(TEXT)).child(label));
        rows = rows.child(div().flex().flex_row().child(pressable(row, link_ring, cx, move |this, _, _| this.send(Event::SelectVersion(answer)))));
    }
    rows
}

/// "Starting Omarchy on this iPhone needs usbliter8".
fn board_notice(name: &str) -> Div {
    let head = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(icon("triangle-alert", 15., c(RED)))
        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(RED)).child(format!("Starting {} on this {name} needs usbliter8", orchard_flow::system_name())));
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .px(px(16.))
        .py(px(12.))
        .bg(ca(0xf7768e0f))
        .border_1()
        .border_color(ca(0xf7768e52))
        .child(head)
        .child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(SUBTITLE)).child(format!("You need an RP2350 board with usbliter8 on it, connected between this {name} and the computer.")))
}

/// Rows 2 to 4 (and the launcher's 14.2, 14.3): one device, in whatever
/// mode it is in; `view` says what comes next.
fn found(app: orchard_flow::App, one_app: bool, device: &Device, mode: UsbMode, view: FoundView, used: Vec<Div>, seconds: f32, cx: &mut Context<Installer>) -> Div {
    let (name, os) = kind(device);
    let sys = orchard_flow::system_name();
    if view.next == Next::VersionUnsupported {
        return version_unsupported(device, cx);
    }
    let support = badge("supported", BLUE);
    let mut line = div().flex().flex_row().items_center().gap(px(10.)).child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(model_text(device))).child(support);
    if let Some(word) = mode_word(mode) {
        line = line.child(badge(word, AMBER));
    }
    // The one app: the device was found already, and the system chosen;
    // this is the step that makes room for it.
    let room = matches!(view.next, Next::RoomAfterRestart | Next::RoomWithHelperApp | Next::RoomGuided | Next::RoomFromDfu);
    let make_room = one_app && room;
    let mut header = if make_room {
        div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("Make room for {sys}")))
    } else {
        div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("Found your {name}"))).child(line)
    };
    if view.version_question {
        header = header.child(version_question(device, cx));
    }
    if view.board_notice {
        header = header.child(board_notice(name));
    }
    // 2.8: another program has the device open; usbmuxd doesn't answer.
    header = header.children(used);
    let restart = || {
        let steps = restart_steps(device);
        format!("{}{}.", steps[..1].to_uppercase(), &steps[1..])
    };
    let (heading, body): (String, String) = match view.next {
        Next::RoomAfterRestart => ("Next, make room".into(), format!("Your {name} restarts and the installer walks you through the next steps to split the storage between {os} and {sys}.")),
        Next::RoomWithHelperApp => ("Next, make room".into(), format!("The installer starts a helper app on your {name} to split the storage between {os} and {sys}.")),
        Next::RoomGuided => ("Next, make room".into(), format!("The installer walks you through the next steps to split the storage between {os} and {sys}.")),
        Next::RoomFromDfu => ("Next, make room".into(), format!("The installer starts your {name} to split the storage between {os} and {sys}.")),
        Next::Install => (format!("Next, install {sys}"), format!("The installer starts your {name} and installs {sys}.")),
        Next::StartSystem if matches!(mode, UsbMode::Dfu | UsbMode::PwnedDfu) => {
            ("Next, start the installed system".into(), format!("Orchard starts the system installed on your {name}. If there is more than one, you choose."))
        }
        Next::StartSystem => ("Next, start the installed system".into(), format!("Your {name} restarts and Orchard walks you through the next steps. If more than one system is installed, you choose.")),
        Next::RestartNormally => ("Next, restart it normally".into(), restart()),
        Next::LinuxRunning => ("Linux is running".into(), format!("To install again, shut down Linux and start your {name} normally.")),
        Next::LinuxSteps => ("Put it in DFU mode".into(), format!("Linux is running, so use the buttons: it cannot enter DFU mode by itself.")),
        Next::PasscodeBlocksPalera1n => ("Turn off the passcode to use palera1n".into(), orchard_flow::rules::passcode_message(device)),
        Next::VersionUnsupported => unreachable!("shown above"),
    };
    let mut next = div().w_full().flex().flex_col().gap(px(10.));
    if !make_room {
        next = next.child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(heading));
    }
    next = next.child(paragraph(body));
    if view.next == Next::PasscodeBlocksPalera1n && orchard_flow::rules::helper_fit(device, orchard_flow::Helper::Dopamine) == orchard_flow::rules::Fit::Yes {
        next = next.child(paragraph("Or choose Dopamine in Options, which keeps your passcode."));
    }
    if view.can_skip {
        next = next.child(paragraph("If you have done this before, you can skip this step."));
    }
    if view.can_make_room {
        next = next.child(paragraph("If the storage isn't split yet, make room first."));
    }
    let mut column = column().child(header).child(next);
    if view.can_continue {
        let mut actions = div().flex().flex_row().items_center().gap(px(12.)).child(primary("continue", "Continue", 18., 9., Event::Continue, cx));
        if view.can_skip {
            actions = actions.child(secondary("skip", "Skip this step", 16., 9., Event::Skip, cx));
        }
        if view.can_make_room {
            actions = actions.child(secondary("make-room", "Make room first", 16., 9., Event::MakeRoom, cx));
        }
        if let Some(kind) = view.options {
            actions = actions.child(options_link(kind, cx));
        }
        column = column.child(actions);
    } else if view.next == Next::PasscodeBlocksPalera1n {
        let mut actions = div().flex().flex_row().items_center().gap(px(12.));
        if view.can_skip {
            actions = actions.child(secondary("skip", "Skip this step", 16., 9., Event::Skip, cx));
        }
        if let Some(kind) = view.options {
            actions = actions.child(options_link(kind, cx));
        }
        column = column.child(actions);
    } else {
        let _ = app;
        let waiting = match view.next {
            Next::LinuxSteps => "Waiting for DFU mode…".to_owned(),
            _ => format!("Waiting for {os}…"),
        };
        column = column.child(waiting_line(waiting, seconds));
    }
    column
}

/// 2.6: the device runs a version no helper takes.
fn version_unsupported(device: &Device, cx: &mut Context<Installer>) -> Div {
    let (name, os) = kind(device);
    let ranges: Vec<String> = device
        .routes
        .access
        .iter()
        .flat_map(|a| &a.versions)
        .map(|(from, to)| match to {
            Some(to) => format!("{from} to {to}"),
            None => format!("{from} or later"),
        })
        .collect();
    let header = div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("This {os} version isn't supported yet"))).child(
        div().flex().flex_row().items_center().gap(px(10.)).child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(model_text(device))).child(badge("not supported", RED)),
    );
    let supported = link("supported-versions")
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .py(px(2.))
        .child(div().text_size(px(14.)).text_color(c(BLUE)).child("See supported devices on GitHub"))
        .child(icon("arrow-up-right", 14., c(BLUE)));
    let link = div().pt(px(4.)).flex().flex_row().child(pressable(supported, link_ring, cx, |_, _, cx| cx.open_url(SUPPORTED_DEVICES)));
    column().child(header).child(div().w(px(342.)).flex().flex_col().gap(px(10.)).child(paragraph(format!("Making room on this {name} needs {os} {}.", ranges.join(" or ")))).child(link))
}

/// 1.7: in DFU, but not supported.
fn unsupported(device: &Device, cx: &mut Context<Installer>) -> Div {
    let (name, _) = kind(device);
    let leave = match device.sequence {
        Sequence::HomePower => "To leave this mode, hold Home and Power until the Apple logo appears.",
        Sequence::VolumeDownSide => "To leave this mode, hold Volume Down and Power until the Apple logo appears.",
        Sequence::VolumeSequence => "To leave this mode, press Volume Up, then Volume Down, then hold Power until the Apple logo appears.",
        Sequence::MenuPlayPause | Sequence::Cable => "To leave this mode, hold Menu and TV on the Siri Remote until the light on your Apple TV flashes.",
    };
    let header = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(title(format!("This {name} isn't supported yet")))
        .child(model_line(device, "not supported", RED));
    let supported = link("supported-devices")
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .py(px(2.))
        .child(div().text_size(px(14.)).text_color(c(BLUE)).child("See supported devices on GitHub"))
        .child(icon("arrow-up-right", 14., c(BLUE)));
    let link = div().pt(px(4.)).flex().flex_row().child(pressable(supported, link_ring, cx, |_, _, cx| cx.open_url(SUPPORTED_DEVICES)));
    column().child(header).child(div().w(px(342.)).flex().flex_col().gap(px(10.)).child(paragraph(leave)).child(link))
}

/// The system to install isn't available for this device (a link's
/// system): its name, and the list's reason.
fn not_available(device: &Device, not_for: &orchard_flow::NotFor) -> Div {
    let (name, _) = kind(device);
    let header = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(title(format!("{} isn't available for this {name}", not_for.system)))
        .child(model_line(device, "not available", RED));
    column().child(header).child(div().w(px(342.)).flex().flex_col().gap(px(10.)).child(paragraph(not_for.why.clone())))
}

/// Where the supported devices are listed.
const SUPPORTED_DEVICES: &str = "https://github.com/OrchardLinux/orchard/blob/main/docs/compatibility.md";

/// 1.8: several devices in DFU.
/// Every Apple device on USB, by name and what it runs (1.3).
/// With nothing but devices that other work holds, the words are the flow's
/// for that (`in_use`): there is nothing to disconnect.
fn several(devices: &[(String, String)], app: orchard_flow::App, in_use: Option<orchard_flow::InUse>, seconds: f32) -> Div {
    let (heading, hint) = match in_use {
        Some(said) => (said.title, said.hint),
        None => (
            orchard_flow::SEVERAL_TITLE,
            match app {
                orchard_flow::App::Installer => "Disconnect all but the one you want to install on.",
                orchard_flow::App::Launcher => "Disconnect all but the one you want to start.",
            }
            .to_owned(),
        ),
    };
    let mut list = div().w_full().flex().flex_col().bg(c(PANEL)).border_1().border_color(c(PANEL_LINE));
    for (i, (name, mode)) in devices.iter().enumerate() {
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .py(px(11.))
            .child(div().text_size(px(14.)).text_color(c(TEXT)).child(name.clone()))
            .child(badge(mode.clone(), BLUE));
        if i > 0 {
            row = row.border_t_1().border_color(c(PANEL_LINE));
        }
        list = list.child(row);
    }
    let text = column().child(title(heading)).child(
        div()
            .w(px(342.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(list)
            .child(div().text_size(px(14.)).text_color(c(SUBTITLE)).child(hint)),
    );
    beside_art(AMBER, seconds, text)
}

/// What covers the whole window, above the screen: 1.4's dialog.
pub fn overlay(installer: &Installer, cx: &mut Context<Installer>) -> Option<AnyElement> {
    // Open, or still fading out after closing: scrim fades, dialog rises 8 px.
    let shown = installer.dialog_fade.value();
    let kind = installer.dialog_kind?;
    if shown <= 0.001 {
        return None;
    }
    let open = dialog_open(installer);
    let root = installer.dialog_root.clone();
    let focus = installer.dialog_focus.clone();
    let dialog = match kind {
        crate::DialogKind::Trouble => crate::install_screens::trouble_dialog(installer, &focus, cx),
        crate::DialogKind::SshInfo => crate::install_screens::ssh_dialog(installer, &focus, cx),
        crate::DialogKind::Details => crate::details::dialog(installer, &focus, cx),
        crate::DialogKind::Skip => {
            // Out of iOS the install begins with a restart, except where a
            // board of the user's takes the device as it is.
            let restarts = matches!(&installer.flow.state, State::Found { device, mode: orchard_flow::UsbMode::Normal, .. } if !device.routes.needs_pwned());
            skip_dialog(restarts, &focus, cx)
        }
        crate::DialogKind::WhySignIn => crate::install_screens::why_sign_in_dialog(installer, &focus, cx),
        crate::DialogKind::Options => options_dialog(installer, &focus, cx),
        crate::DialogKind::Replug => crate::install_screens::replug_dialog(),
        crate::DialogKind::SplitErase => {
            let (layout, approved) = installer.split_erase_shown.clone()?;
            let (connected, stuck) = (installer.flow.companion, installer.link_stuck());
            crate::install_screens::split_erase_dialog(&layout, approved, connected, stuck, installer.seconds(), &focus, cx)
        }
        crate::DialogKind::WholeIpad => {
            let (layout, approved) = installer.whole_shown.clone()?;
            crate::install_screens::whole_ipad_dialog(&layout, approved, &focus, cx)
        }
        crate::DialogKind::Snapshot => {
            let (_, offer) = installer.snapshot_shown.clone()?;
            crate::install_screens::snapshot_dialog(offer, &focus, cx)
        }
        crate::DialogKind::Erase => {
            let (layout, approved) = installer.erase_shown.clone()?;
            match installer.erase_whole.clone() {
                Some(device) => crate::install_screens::whole_device_dialog(&device, &layout, approved, &focus, cx),
                None => crate::install_screens::erase_dialog(&layout, approved, &focus, cx),
            }
        }
        crate::DialogKind::Quit => quit_dialog(&installer.flow.state, &focus, cx),
        crate::DialogKind::QuitBlocked => quit_blocked_dialog(&installer.flow.state, &focus, cx),
        crate::DialogKind::Download => download_dialog(installer.download_shown.clone()?, &focus, cx),
    };
    let dialog = with_default_on_enter(dialog.track_focus(&root), cx).relative().top(px((1. - shown) * 8.));
    let mut scrim = scrim().opacity(shown).child(dialog);
    if !open {
        // Fading out: nothing in it can be pressed any more.
        scrim = scrim.child(div().absolute().left(px(0.)).top(px(0.)).size_full().occlude());
    }
    Some(scrim.into_any_element())
}

/// A dialog's frame, `width` wide.
pub fn dialog(width: f32) -> Div {
    div()
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(20.))
        .p(px(28.))
        .bg(c(WINDOW))
        .border_1()
        .border_color(c(LINE))
        .shadow(vec![gpui::BoxShadow {
            color: ca(0x00000080),
            offset: gpui::point(px(0.), px(20.)),
            blur_radius: px(50.),
            spread_radius: px(0.),
        }])
}

/// The dark scrim a dialog sits on, over the whole window; it takes the
/// clicks meant for the screen behind.
pub fn scrim() -> Div {
    div().absolute().left(px(0.)).top(px(0.)).size_full().bg(ca(0x0d0e14b3)).occlude().flex().flex_col().items_center().justify_center()
}

/// Enter with nothing in the dialog focused takes its default choice; a
/// focused button handles Enter itself.
fn with_default_on_enter(dialog: Div, cx: &mut Context<Installer>) -> Div {
    dialog.on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
        if e.keystroke.key != "enter" || !this.dialog_root.is_focused(window) {
            return;
        }
        if this.quitting.is_some() {
            this.quitting = None;
            cx.notify();
        } else if this.trouble {
            this.trouble = false;
            cx.notify();
        } else if this.options_open.is_some() {
            this.options_open = None;
            this.close_select();
            this.options_tip = None;
            cx.notify();
        } else if this.why_sign_in {
            this.why_sign_in = false;
            cx.notify();
        } else if matches!(this.flow.state, State::Found { confirm_skip: true, .. }) {
            this.send(Event::CancelSkip);
        } else if matches!(this.flow.state, State::ConfirmErase { .. }) || this.flow.confirming_split || this.flow.confirming_whole {
            this.send(Event::Cancel);
        } else if this.flow.confirming_snapshot {
            this.send(Event::AskRemoveSnapshot(false));
        } else if this.flow.confirming_restart {
            this.send(Event::AskRestartSnapshot(false));
        }
        cx.stop_propagation();
    }))
}

/// Whether a dialog covers the screen.
pub fn dialog_open(installer: &Installer) -> bool {
    open_dialog(installer).is_some()
}

/// Which dialog is open, if any.
pub fn open_dialog(installer: &Installer) -> Option<crate::DialogKind> {
    if let Some(ask) = installer.quitting {
        Some(match ask {
            crate::QuitAsk::Confirm => crate::DialogKind::Quit,
            crate::QuitAsk::Blocked => crate::DialogKind::QuitBlocked,
        })
    } else if failed_download(installer).is_some() {
        Some(crate::DialogKind::Download)
    } else if installer.trouble {
        Some(crate::DialogKind::Trouble)
    } else if installer.options_open.is_some() {
        Some(crate::DialogKind::Options)
    } else if installer.why_sign_in {
        Some(crate::DialogKind::WhySignIn)
    } else if installer.ssh_info {
        Some(crate::DialogKind::SshInfo)
    } else if installer.details_info {
        Some(crate::DialogKind::Details)
    } else if matches!(installer.flow.state, State::Found { confirm_skip: true, .. }) {
        Some(crate::DialogKind::Skip)
    } else if matches!(installer.flow.state, State::ConfirmErase { .. }) {
        Some(crate::DialogKind::Erase)
    } else if installer.flow.confirming_split {
        Some(crate::DialogKind::SplitErase)
    } else if installer.flow.confirming_whole {
        Some(crate::DialogKind::WholeIpad)
    } else if installer.flow.confirming_snapshot || installer.flow.confirming_restart {
        Some(crate::DialogKind::Snapshot)
    } else if installer.flow.boot_stalled {
        Some(crate::DialogKind::Replug)
    } else {
        None
    }
}

/// The "Options" link beside a screen's buttons.
pub fn options_link(kind: orchard_flow::rules::OptionsFor, cx: &mut Context<Installer>) -> gpui::Stateful<Div> {
    let frame = pressable(link("options"), link_ring, cx, move |this, _, cx| {
        this.close_select();
        this.options_tip = None;
        this.options_open = Some(kind);
        cx.notify();
    });
    // Text only: no icon.
    frame.py(px(4.)).child(div().font_family(MONO).text_size(px(12.)).text_color(Tone::Muted.color()).child("Options"))
}

/// 2.4 and 10.3: how the helper, or the system, is started. A choice that
/// can't work is greyed; a row that doesn't apply stays, disabled.
fn options_dialog(installer: &Installer, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    use orchard_flow::rules::{self, OptionsFor, PORT_RESETS};
    use orchard_flow::{Helper, Options, Palera1n, Start};
    // Closing, it fades out as it was (not as an empty frame).
    let (Some(kind_of), Some(device)) = (installer.options_open.or(installer.options_shown), installer.flow.state.device().cloned()) else { return dialog(520.) };
    let options = installer.flow.options.clone();
    let pwned = installer.flow.ctx().at == Some(UsbMode::PwnedDfu);
    // The two Linux rows; ORCHARD_DEMO_LINUX=1 shows them in the demo on a Mac.
    let linux = cfg!(target_os = "linux") || std::env::var_os("ORCHARD_DEMO_LINUX").is_some();
    let view = rules::options(kind_of, &options, &device, pwned, linux);
    let (name, _) = kind(&device);
    let sys = orchard_flow::system_name();

    // The choices, as one bordered row with a line between them.
    let segment = |at: usize, id: &'static str, label: &'static str, selected: bool, available: bool, chosen: Options, cx: &mut Context<Installer>| {
        // As wide as its bold form, so choosing another moves nothing.
        let text = div()
            .relative()
            .child(div().opacity(0.).font_weight(FontWeight::SEMIBOLD).child(label))
            .child(div().absolute().left(px(0.)).top(px(0.)).size_full().flex().items_center().justify_center().child(label));
        let mut el = div().id(id).px(px(14.)).py(px(7.)).text_size(px(13.)).child(text);
        if at > 0 {
            el = el.border_l_1().border_color(c(0x3b4261));
        }
        el = if selected {
            el.bg(ca(0x7aa2f726)).text_color(c(BLUE)).font_weight(FontWeight::SEMIBOLD)
        } else if available {
            el.text_color(c(TEXT)).cursor_pointer()
        } else {
            // Why it is greyed shows while the pointer is on it.
            el.text_color(c(MUTED)).opacity(0.6).on_hover(cx.listener(move |this, over: &bool, _, cx| {
                this.options_tip = if *over { Some(at) } else { this.options_tip.filter(|shown| *shown != at) };
                cx.notify();
            }))
        };
        if available && !selected {
            el = pressable(el, link_ring, cx, move |this, _, _| this.send(Event::SetOptions(chosen.clone())));
        }
        el
    };
    let mut segments = div().flex().flex_row().border_1().border_color(c(0x3b4261));
    let mut greyed = Vec::new();
    let (label, explanation): (String, String) = match kind_of {
        OptionsFor::Helper => {
            for (at, (id, text, helper)) in [
                ("helper-dopamine", "Dopamine", Helper::Dopamine),
                ("helper-amethyst", "Amethyst", Helper::Amethyst),
                ("helper-palera1n", "palera1n", Helper::Palera1n),
                ("helper-checkra1n", "checkra1n", Helper::Checkra1n),
                ("helper-ramdisk", "Ramdisk", Helper::Ramdisk),
            ].into_iter().enumerate() {
                let choice = view.helpers.iter().find(|c| c.value == helper).copied();
                let (selected, available) = choice.map_or((false, false), |c| (c.selected, c.available));
                if !available {
                    greyed.push((at, choice.and_then(|c| c.why).unwrap_or(rules::Unavailable::Device)));
                }
                segments = segments.child(segment(at, id, text, selected, available, Options { helper: Some(helper), ..options.clone() }, cx));
            }
            let line = match view.helpers.iter().find(|c| c.selected).map(|c| c.value) {
                Some(Helper::Dopamine) => format!("Jailbreaks your {name} without a restart."),
                // tools#115: the device restarts once on Amethyst's first run.
                Some(Helper::Amethyst) => format!("Jailbreaks your {name} without DFU mode. Your {name} restarts once."),
                Some(Helper::Ramdisk) => format!("Restarts your {name} via DFU mode into Apple's restore system, without a jailbreak. Experimental."),
                Some(_) => format!("Restarts your {name} via DFU mode into a temporary jailbreak."),
                None => String::new(),
            };
            ("Start the resize helper with".to_owned(), line)
        }
        OptionsFor::Start => {
            // In the flow's order: the device's default first, highlighted
            // until another is chosen.
            for (at, choice) in view.starts.iter().copied().enumerate() {
                let (id, text) = match choice.value {
                    Start::Palera1n => ("start-palera1n", "palera1n"),
                    Start::Checkra1n => ("start-checkra1n", "checkra1n"),
                    Start::Ibss => ("start-ibss", "iBSS"),
                };
                if !choice.available {
                    greyed.push((at, choice.why.unwrap_or(rules::Unavailable::Device)));
                }
                segments = segments.child(segment(at, id, text, choice.selected, choice.available, Options { start: Some(choice.value), ..options.clone() }, cx));
            }
            let line = match view.starts.iter().find(|c| c.selected).map(|c| c.value) {
                Some(Start::Ibss) => format!("Loads a patched iBoot, which starts {sys}."),
                Some(_) => format!("Loads PongoOS, which starts {sys}."),
                None => String::new(),
            };
            // The chosen system, by its name (not always Omarchy).
            (format!("Start {sys} with"), line)
        }
    };
    let done = |body: Div, cx: &mut Context<Installer>| {
        body.child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(dialog_button("options-done", "Done", true, Some(focus), cx, |this, cx| {
            this.options_open = None;
            this.close_select();
            this.options_tip = None;
            // What was chosen is fetched now, ahead of its step.
            this.send(Event::OptionsDone);
            cx.notify();
        })))
    };
    let title = div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Options");
    // Under the greyed choice, over what follows.
    // Why it is greyed: the model itself, the version of iOS it runs, or
    // pwned DFU mode.
    let (_, os) = kind(&device);
    let why_text = |why: rules::Unavailable| match why {
        rules::Unavailable::Device => format!("Not available for {}", device.name),
        rules::Unavailable::Version => match device.os {
            OsVersion::Exact(v) => format!("Not available for {os} {v}"),
            OsVersion::AtLeast15 => format!("Not available for {os} 15 or later"),
            OsVersion::Below15 => format!("Not available for {os} 12 to 14"),
            OsVersion::Unknown => format!("Not available for this {os} version"),
        },
        rules::Unavailable::PwnedDfu => "Not available from pwned DFU mode".to_owned(),
    };
    let tip = installer.options_tip.and_then(|at| greyed.iter().find(|(g, _)| *g == at).copied()).map(|(at, why)| {
        gpui::deferred(
            div()
                .absolute()
                .top(px(38.))
                .left(px(at as f32 * 84.))
                .px(px(8.))
                .py(px(4.))
                .bg(c(PANEL))
                .border_1()
                .border_color(c(PANEL_LINE))
                .text_size(px(12.))
                .text_color(c(TEXT))
                .whitespace_nowrap()
                .child(why_text(why)),
        )
        .with_priority(2)
    });
    let first = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(div().text_size(px(13.)).text_color(c(MUTED)).child(label))
        .child(div().relative().flex().flex_row().child(segments).children(tip))
        .child(div().text_size(px(13.)).text_color(c(MUTED)).child(explanation));

    // A row: its name and what it does on the left, its value on the right.
    let row = |title: &'static str, text: Option<String>, enabled: bool, value: AnyElement| {
        let mut left = div().flex().flex_col().gap(px(3.)).flex_1().min_w(px(0.)).child(div().text_size(px(14.)).text_color(c(TEXT)).child(title));
        if let Some(text) = text {
            left = left.child(div().text_size(px(12.)).text_color(c(MUTED)).child(text));
        }
        div().w_full().flex().flex_row().items_center().gap(px(16.)).opacity(if enabled { 1. } else { 0.35 }).child(left).child(value)
    };
    // A value with its choices: the app's Select.
    let dropdown = |id: &'static str, enabled: bool, choices: Vec<(String, bool, Options)>, cx: &mut Context<Installer>| -> AnyElement {
        let selected = choices.iter().position(|(_, s, _)| *s).unwrap_or(0);
        let labels = choices.iter().map(|(text, _, _)| SharedString::from(text.clone())).collect();
        let options: Vec<Options> = choices.into_iter().map(|(_, _, o)| o).collect();
        crate::select::select(id, labels, selected, enabled, move |this, i| this.select(Event::SetOptions(options[i].clone())), installer, cx)
    };
    let versions = vec![
        ("3.0 beta 4 (default)".to_owned(), options.palera1n == Palera1n::Three, Options { palera1n: Palera1n::Three, ..options.clone() }),
        ("2.4".to_owned(), options.palera1n == Palera1n::Two, Options { palera1n: Palera1n::Two, ..options.clone() }),
    ];
    let mut body = dialog(520.)
        .child(title)
        .child(first)
        .child(row("palera1n version", None, view.palera1n_enabled, dropdown("palera1n-version", view.palera1n_enabled, versions, cx)));
    if view.port_reset_shown {
        let resets = PORT_RESETS
            .iter()
            .map(|reset| {
                let text = match reset {
                    None => "Off".to_owned(),
                    Some(10) => "10 s (default)".to_owned(),
                    Some(seconds) => format!("{seconds} s"),
                };
                (text, options.port_reset == *reset, Options { port_reset: *reset, ..options.clone() })
            })
            .collect();
        body = body.child(row(
            "Reset USB port after",
            Some(format!("Brings your {name} back if it doesn't reconnect.")),
            view.port_reset_enabled,
            dropdown("port-reset", view.port_reset_enabled, resets, cx),
        ));
    }
    // Where this screen's button restarts the device into recovery mode:
    // the buttons' steps into DFU mode straight from iOS instead. For this
    // screen only (the flow drops it with the screen).
    if installer.flow.offers_skip_recovery(installer.app) {
        let on = options.skip_recovery;
        let knob = div().w(px(14.)).h(px(14.)).rounded_full().bg(c(TEXT));
        let mut toggle = div().id("skip-recovery").w(px(34.)).h(px(20.)).flex_none().rounded_full().px(px(3.)).flex().flex_row().items_center().bg(c(if on { BLUE } else { 0x3b4261 }));
        toggle = if on { toggle.justify_end() } else { toggle.justify_start() };
        let toggle = toggle.child(knob);
        let next = Options { skip_recovery: !on, ..options.clone() };
        let value = pressable(toggle.cursor_pointer(), link_ring, cx, move |this, _, _| this.send(Event::SetOptions(next.clone()))).into_any_element();
        body = body.child(row("Skip recovery", None, true, value));
    }
    if view.busy_cpu_shown {
        let on = options.busy_cpu;
        let knob = div().w(px(14.)).h(px(14.)).rounded_full().bg(c(TEXT));
        let mut toggle = div().id("busy-cpu").w(px(34.)).h(px(20.)).flex_none().rounded_full().px(px(3.)).flex().flex_row().items_center().bg(c(if on { BLUE } else { 0x3b4261 }));
        toggle = if on { toggle.justify_end() } else { toggle.justify_start() };
        let toggle = toggle.child(knob);
        let next = Options { busy_cpu: !on, ..options.clone() };
        let value = if view.busy_cpu_enabled {
            pressable(toggle.cursor_pointer(), link_ring, cx, move |this, _, _| this.send(Event::SetOptions(next.clone()))).into_any_element()
        } else {
            toggle.into_any_element()
        };
        body = body.child(row("Keep CPU cores busy", Some("Some computers only get in while they're under load.".into()), view.busy_cpu_enabled, value));
    }
    done(body, cx)
}

/// 1.4: are you sure you want to skip making room?
fn skip_dialog(restarts: bool, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    dialog(440.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Skip this step?"))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(paragraph(format!("{} can only be installed into storage that has been split off for it. That happens once, during the first install.", orchard_flow::system_name())))
                .child(paragraph(orchard_flow::for_device("Only skip it if this iPad has been set up before.")))
                // Out of iOS the install begins with a restart (2.5).
                .when(restarts, |d| {
                    d.child(paragraph(orchard_flow::for_device(&format!(
                        "Your iPad then restarts and the installer walks you through the next steps to install {}.",
                        orchard_flow::system_name()
                    ))))
                }),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(10.))
                .pt(px(4.))
                .child(secondary("confirm-skip", "Skip", 16., 8., Event::ConfirmSkip, cx))
                .child(default_button("cancel-skip", "Don't skip", Event::CancelSkip, focus, cx)),
        )
}

/// The screen's text column, with the usbmuxd notice above it while
/// usbmuxd doesn't answer for a device running iPadOS: every screen that
/// talks to the iPad in iPadOS depends on it.
pub fn text_column(installer: &mut Installer, kind: ScreenKind, cx: &mut Context<Installer>) -> AnyElement {
    // Connect and Found carry it in their header, as "X is using your iPad".
    let in_header = matches!(installer.flow.state, State::Connect | State::Found { .. }) && !installer.flow.welcome && !installer.flow.refusing();
    let screen = screen_column(installer, kind, cx);
    match crate::install_screens::usbmuxd_notice(installer, cx).filter(|_| !in_header) {
        Some(notice) => div().w_full().flex().flex_col().gap(px(12.)).child(notice).child(screen).into_any_element(),
        None => screen,
    }
}

fn screen_column(installer: &mut Installer, kind: ScreenKind, cx: &mut Context<Installer>) -> AnyElement {
    if installer.flow.welcome {
        return welcome(cx).into_any_element();
    }
    // Other Apple devices on USB: nothing goes on until they're gone.
    if installer.flow.refusing() {
        let rows: Vec<(String, String)> = installer.flow.others.iter().map(|o| (o.name.clone(), o.mode.clone())).collect();
        return several(&rows, installer.app, installer.flow.in_use(), installer.started.elapsed().as_secs_f32()).into_any_element();
    }
    if let Some(screen) = crate::one_app::text_column(installer, cx) {
        return screen;
    }
    if installer.app == orchard_flow::App::Launcher {
        if let Some(screen) = launcher_column(installer, cx) {
            return screen;
        }
    }
    if let Some(screen) = crate::install_screens::text_column(installer, cx) {
        return screen;
    }
    match (&installer.flow.state, kind) {
        (State::Connect, _) => {
            let muxd = crate::install_screens::usbmuxd_notice(installer, cx);
            let download = match installer.app {
                orchard_flow::App::Installer => installer.flow.download_boards.clone(),
                orchard_flow::App::Launcher => Vec::new(),
            };
            connect(installer.flow.unresponsive && muxd.is_none(), muxd, &download, installer.started.elapsed().as_secs_f32(), cx).into_any_element()
        }
        (State::Found { device, mode, restart, .. }, _) => {
            let view = orchard_flow::rules::found(installer.app, &installer.flow.options, device, *mode, *restart);
            // Locked since it started: what the iPad says of a split can't be
            // read yet, and Continue waits for it.
            let locked = matches!(installer.flow.split_check, Some(orchard_flow::SplitCheck::Locked));
            let used = crate::install_screens::used_notice(&installer.flow, cx).into_iter().chain(crate::install_screens::usbmuxd_notice(installer, cx)).collect::<Vec<_>>();
            found(installer.app, installer.flow.one_app, device, *mode, view, used, installer.started.elapsed().as_secs_f32(), cx)
                .when(locked, |d| d.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("Unlock your iPad and tap Trust."))))
                .into_any_element()
        }
        (State::Unsupported { device, not_for: Some(not_for) }, _) => not_available(device, not_for).into_any_element(),
        (State::Unsupported { device, not_for: None }, _) => unsupported(device, cx).into_any_element(),
        (State::Several { devices }, _) => {
            let rows: Vec<(String, String)> = devices.iter().map(|s| (s.device.name.clone(), mode_word(s.mode).unwrap_or(self::kind(&s.device).1).to_owned())).collect();
            several(&rows, installer.app, None, installer.started.elapsed().as_secs_f32()).into_any_element()
        }
        // Not drawn yet: the screen's name, so the flow can be followed.
        (_, kind) => column().child(div().text_size(px(24.)).text_color(c(TITLE)).child(format!("{kind:?}"))).into_any_element(),
    }
}

/// A small tooltip (the eye buttons' shortcut).
pub struct Tip(pub SharedString);

impl gpui::Render for Tip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .bg(c(PANEL))
            .border_1()
            .border_color(c(PANEL_LINE))
            .text_size(px(12.))
            .text_color(c(TEXT))
            .child(self.0.clone())
    }
}

/// The launcher's own screens (L.1a–L.5); L.1 is the DFU screen above.
fn launcher_column(installer: &mut Installer, cx: &mut Context<Installer>) -> Option<AnyElement> {
    let state = installer.flow.state.clone();
    Some(match &state {
        // L.1b: palera1n, Pongo and m1n1 start it and read what's installed
        // (as the installer's 2.1a): the replug dialog can come up here.
        State::Launching { device } => column()
            .child(title(format!("Starting your {}", kind(device).0)))
            .children(crate::install_screens::attempt_line(installer.flow.start_attempt))
            .child(crate::details::details(installer, cx))
            .into_any_element(),
        State::ChooseEntry { device, entries, selected } => choose_entry(device, entries, *selected, cx).into_any_element(),
        // Until m1n1 took the entry, the window stays connected (quitting
        // then cuts off the start): no Done yet.
        State::Starting { title: name, .. } if !installer.flow.entry_started => column()
            .child(title(format!("Starting {name}")))
            .into_any_element(),
        State::Starting { title: name, .. } => column()
            .child(header_owned(format!("{name} is starting"), format!("It's starting up on your {}. Carry on there.", installer.flow.state.device().map(|d| kind(d).0).unwrap_or("device"))))
            .child(div().flex().flex_row().child(primary("done", "Done", 18., 9., Event::Continue, cx)))
            .into_any_element(),
        // Neutral: the launcher doesn't know or advertise any system.
        State::NothingInstalled { device } => column()
            .child(div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("Nothing to start on this {}", kind(device).0))).child(model_line(device, "supported", BLUE)))
            .child(div().w(px(342.)).child(paragraph("No installed system was found on it. Install one first.")))
            .into_any_element(),
        _ => return None,
    })
}

fn header_owned(title_text: String, subtitle: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title_text))
        .child(div().text_size(px(14.)).line_height(px(20.)).text_color(c(SUBTITLE)).child(subtitle))
}

/// L.2 / L.3: the installed systems, one to pick (the default first selected);
/// the list scrolls past five.
fn choose_entry(device: &Device, entries: &[orchard_flow::Entry], selected: usize, cx: &mut Context<Installer>) -> Div {
    let mut list = div().id("entries").w_full().max_h(px(5. * 49.)).overflow_y_scroll().flex().flex_col().bg(c(PANEL)).border_1().border_color(c(PANEL_LINE));
    for (i, entry) in entries.iter().enumerate() {
        let chosen = i == selected;
        let radio = div()
            .w(px(14.))
            .h(px(14.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(c(if chosen { BLUE } else { 0x565f89 }))
            .when(chosen, |r| r.child(div().w(px(6.)).h(px(6.)).bg(c(BLUE))));
        let mut row = div()
            .id(("entry", i))
            .w_full()
            .h(px(48.))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .cursor_pointer()
            .when(chosen, |r| r.bg(c(0x24283b)))
            .hover(|s| s.bg(c(0x24283b)))
            .child(radio)
            .child(div().text_size(px(14.)).text_color(c(TEXT)).child(entry.title.clone()))
            .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(entry.kernel.clone()))
            .child(div().flex_1());
        if entry.default {
            row = row.child(badge("default", MUTED));
        }
        if i > 0 {
            row = row.border_t_1().border_color(c(PANEL_LINE));
        }
        let row = pressable(row, |s| s.border_color(c(BLUE)), cx, move |this, _, cx| { this.select(Event::SelectEntry(i)); cx.notify(); });
        list = list.child(row);
    }
    column()
        .child(div().flex().flex_col().gap(px(12.)).w_full().child(title("Choose a system")).child(model_name(device)))
        .child(list)
        .child(div().flex().flex_row().child(primary("start", "Start", 18., 9., Event::Continue, cx)))
}

/// A dialog button that runs `act` (not a flow event).
pub(crate) fn dialog_button(id: &'static str, label: &'static str, primary: bool, focus: Option<&gpui::FocusHandle>, cx: &mut Context<Installer>, act: impl Fn(&mut Installer, &mut Context<Installer>) + 'static) -> impl IntoElement {
    let mut button = div().id(id).px(px(if primary { 15. } else { 16. })).py(px(if primary { 7. } else { 8. })).border_1().text_size(px(14.)).cursor_pointer().child(label);
    if let Some(focus) = focus {
        button = button.track_focus(focus);
    }
    button = if primary {
        button
            .border_color(c(BLUE))
            .bg(c(BLUE))
            .hover(|s| s.bg(c(0x93b4f9)).border_color(c(0x93b4f9)))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(ON_BLUE))
            .when(crate::keyboard(), |b| b.focus(|s| s.border_color(c(TITLE))))
    } else {
        button.border_color(c(0x3b4261)).hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL))).text_color(c(TEXT))
    };
    button.on_click(cx.listener(move |this, _, _, cx| act(this, cx)))
}

/// How to force-restart this device, as a sentence ending in "appears".
pub(crate) fn restart_steps(device: &orchard_flow::Device) -> &'static str {
    orchard_flow::restart_steps(device.sequence)
}

/// What the quit dialog says, by where the iPad is (draft copy).
/// What quitting asks, where it leaves the device in a state worth saying;
/// None where it just quits.
pub fn quit_copy(state: &State) -> Option<(&'static str, String)> {
    let kind = |d: &orchard_flow::Device| kind(d).0;
    Some(match state {
        // The temporary iPadOS: quitting restarts the iPad into normal iPadOS.
        State::WaitingForIpados { device, .. } | State::ChooseSplit { device, .. } => {
            ("Quit Orchard?", orchard_flow::for_device(&format!("Your {} restarts into iPadOS. Nothing on it has been changed.", kind(device))).to_owned())
        }
        State::SplitDone { device, .. } => (
            "Quit Orchard?",
            orchard_flow::for_device(&format!("Your {} restarts into iPadOS. Its storage stays split, so you can install {} later.", kind(device), orchard_flow::system_name())).to_owned(),
        ),
        // In DFU mode: the installer can't restart it.
        State::Found { device, mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. } | State::DfuAgain { device, seen: Some(UsbMode::Dfu | UsbMode::PwnedDfu), .. } => (
            "Quit Orchard?",
            format!("Your {k} is in DFU mode. To use it normally again, restart it: {s}.", k = kind(device), s = restart_steps(device)),
        ),
        // In the install system.
        State::CreateAccount { device, .. } | State::ConfirmErase { device, .. } | State::NotPrepared { device, .. } | State::InstallFailed { device } => (
            "Quit Orchard?",
            format!("Your {k} is in a special startup mode for the installer. To use it normally again, restart it: {s}.", k = kind(device), s = restart_steps(device)),
        ),
        _ => return None,
    })
}

/// ⌘Q / close: really quit? Says how to get the device back to normal.
fn quit_dialog(state: &State, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let (title, body) = quit_copy(state).unwrap_or(("Quit Orchard?", String::new()));
    dialog(440.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title))
        .child(paragraph(body))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(10.))
                .pt(px(4.))
                // The flow quits (restarting the iPad first where it should).
                // A start handed to the device since the dialog opened: not now.
                .child(dialog_button("quit-confirm", "Quit", false, None, cx, |this, cx| {
                    if this.quit_refused() {
                        this.quitting = Some(crate::QuitAsk::Blocked);
                        cx.notify();
                    } else {
                        this.send(Event::Quit);
                    }
                }))
                .child(dialog_button("quit-cancel", "Cancel", true, Some(focus), cx, |this, cx| {
                    this.quitting = None;
                    cx.notify();
                })),
        )
}

/// The first asset that failed for good: why, and the reason.
pub fn failed_download(installer: &Installer) -> Option<(orchard_flow::assets::Asset, orchard_flow::Cause, String)> {
    installer.flow.failed_asset().map(|(a, cause, why)| (a, cause, why.to_owned()))
}

/// An asset failed for good (draft copy): what, why, and try again. Only a
/// network failure is called a download problem.
fn download_dialog(
    (asset, cause, why): (orchard_flow::assets::Asset, orchard_flow::Cause, String),
    focus: &gpui::FocusHandle,
    cx: &mut Context<Installer>,
) -> Div {
    let (title, text) = cause.copy(&asset.what());
    dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title))
        .child(paragraph(text))
        .child(div().w_full().font_family(MONO).text_size(px(12.)).line_height(px(18.)).text_color(c(SUBTITLE)).child(why))
        .child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(dialog_button(
            "download-retry",
            "Try again",
            true,
            Some(focus),
            cx,
            |this, _| this.send(Event::RetryAssets),
        )))
}

/// ⌘Q / close while the iPad splits, installs or a start is handed to it:
/// not now (draft copy).
fn quit_blocked_dialog(state: &State, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let (title, body) = match state {
        State::Splitting { .. } => ("Wait until the split is done".to_owned(), orchard_flow::for_device("Your iPad is splitting its storage. Quit once it's done.").to_owned()),
        State::Starting { title: name, .. } => (format!("Wait until {name} has started"), orchard_flow::for_device("Your iPad is still loading it. Quit once it's starting.").to_owned()),
        State::Installing { .. } => {
            let name = orchard_flow::system_name();
            (format!("Wait until {name} is installed"), orchard_flow::for_device(&format!("{name} is being installed on your iPad. Quit once it's done.")).to_owned())
        }
        // A start handed to the device before anything names it (the
        // launcher's, the install system's, iPadOS with the helper).
        _ => (orchard_flow::for_device("Wait until your iPad has started").to_owned(), orchard_flow::for_device("Your iPad is still loading it. Quit once it's starting.").to_owned()),
    };
    dialog(440.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title))
        .child(paragraph(body))
        .child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(dialog_button("quit-ok", "OK", true, Some(focus), cx, |this, cx| {
            this.quitting = None;
            cx.notify();
        })))
}
