//! The one app's own screens (installer-app.pen, the rows above the
//! installer's): Found asks Install or Start a system, "Choose a system"
//! picks a system of orchard's list and its channel, and the launcher's
//! screens lead into installing. Built only from the file's components:
//! List and System Row, Setting Row with the Segmented switch, Info Row.
use crate::screens::{badge, column, kind, mode_word, model_text, paragraph, pressable, primary, secondary, title, waiting_line};
use crate::theme::*;
use crate::Installer;
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, SharedString};
use orchard_flow::{Channel, Device, Event, State, UsbMode};

/// The List component: 342 wide; past six and a half rows it scrolls, the
/// next row's text cut through its middle (so it plainly goes on), with the
/// floating scrollbar.
pub(crate) const VISIBLE_ROWS: f32 = 6.5;
/// System Row: 6 px above and below 20 px of text, as tall as the switch.
pub(crate) const ROW: f32 = 32.;
pub(crate) const ROW_GAP: f32 = 2.;
pub(crate) const INSET: f32 = 4.;

/// System Row: the check first on the selected row, the space for it on the
/// others. A click selects it; the keyboard moves through the list as one
/// stop (see [`list`]), so a row is no Tab stop of its own.
fn system_row(i: usize, count: usize, name: SharedString, selected: bool, event: Event, cx: &mut Context<Installer>) -> gpui::Stateful<Div> {
    let check = if selected { crate::screens::icon("check", 14., c(BLUE)) } else { div().w(px(14.)).h(px(14.)) };
    let row = div()
        .id(("system-row", i))
        .w_full()
        .h(px(ROW))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .text_size(px(14.))
        .child(check.flex_none())
        .child(div().flex_1().min_w(px(0.)).truncate().child(name));
    let row = if selected {
        row.bg(ca(0x7aa2f726)).text_color(c(BLUE)).font_weight(FontWeight::SEMIBOLD)
    } else {
        row.text_color(c(TEXT)).cursor_pointer()
    };
    row.on_click(cx.listener(move |this, _, _, cx| {
        this.select(event.clone());
        this.reveal_row(i, count);
        cx.notify();
    }))
}

/// The List: rows of System Row in a framed, inset panel.
/// One Tab stop for the whole list, as a list box: ↑ ↓ (Home, End) move the
/// selection and keep it in view, Enter takes it (`enter`). The focus ring
/// is the frame's own border in blue, so nothing in it moves.
fn list(rows: Vec<(SharedString, bool, Event)>, select: fn(usize) -> Event, enter: Event, installer: &Installer, cx: &mut Context<Installer>) -> gpui::Stateful<Div> {
    let count = rows.len();
    let selected = rows.iter().position(|(_, s, _)| *s).unwrap_or(0);
    let n = rows.len() as f32;
    // The inset above and below belongs to what scrolls: rows pass under
    // the frame's edge, not under an empty band inside it.
    let content = INSET + n * ROW + (n - 1.).max(0.) * ROW_GAP + INSET;
    let room = visible_height();
    let scrolls = content > room;
    let mut inner = div().id("systems").w_full().py(px(INSET)).flex().flex_col().gap(px(ROW_GAP));
    if scrolls {
        inner = inner.h(px(room)).overflow_y_scroll().track_scroll(&installer.systems_scroll).on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()));
    }
    for (i, (name, selected, event)) in rows.into_iter().enumerate() {
        inner = inner.child(system_row(i, count, name, selected, event, cx));
    }
    let mut frame = div().id("systems-list").relative().w_full().px(px(INSET)).bg(c(0x16161e)).border_1().border_color(c(PANEL_LINE)).child(inner);
    frame = if crate::keyboard() { frame.focus(|s| s.border_color(c(BLUE))) } else { frame };
    frame = if crate::focusable_now() { frame.tab_index(0) } else { frame.tab_index(0).tab_stop(false) };
    frame = frame.on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
        let to = match e.keystroke.key.as_str() {
            "up" => selected.saturating_sub(1),
            "down" => (selected + 1).min(count.saturating_sub(1)),
            "home" => 0,
            "end" => count.saturating_sub(1),
            "enter" => {
                this.send(enter.clone());
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        if to != selected {
            // The highlight and the scroll in the same frame.
            this.select(select(to));
            this.reveal_row(to, count);
            cx.notify();
        }
    }));
    if scrolls {
        frame = frame.child(scrollbar(&installer.systems_scroll, content, room));
    }
    frame
}

/// The List's height for `count` rows, inset included.
pub(crate) fn content_height(count: usize) -> f32 {
    let n = count as f32;
    INSET + n * ROW + (n - 1.).max(0.) * ROW_GAP + INSET
}

/// The List's floating scrollbar, 3 px from the edge: no room is kept for it.
pub(crate) fn scrollbar(handle: &gpui::ScrollHandle, content: f32, room: f32) -> Div {
    let track = room - 12.;
    let thumb = (track * room / content).max(24.);
    let max = (content - room).max(1.);
    let scrolled = (-f32::from(handle.offset().y)).clamp(0., max);
    let top = 6. + (track - thumb) * scrolled / max;
    div().absolute().right(px(3.)).top(px(top)).w(px(3.)).h(px(thumb)).rounded(px(2.)).bg(c(0x3b4261))
}

/// A List's row fully in view in `handle`, with the inset's gap to the
/// frame's edge, the same for every row (the first and last too): it
/// scrolls only as far as that takes, and not at all for a row in view.
pub(crate) fn reveal_in(handle: &gpui::ScrollHandle, at: usize, count: usize) {
    let content = content_height(count);
    let room = visible_height();
    let max = (content - room).max(0.);
    let scrolled = (-f32::from(handle.offset().y)).clamp(0., max);
    let top = INSET + at as f32 * (ROW + ROW_GAP);
    let bottom = top + ROW;
    let to = if top - INSET < scrolled {
        top - INSET
    } else if bottom + INSET > scrolled + room {
        bottom + INSET - room
    } else {
        scrolled
    };
    handle.set_offset(gpui::point(px(0.), px(-to.clamp(0., max))));
}

/// The Segmented switch: one choice selected, the others muted; one that
/// doesn't apply stays where it is, greyed and not clickable, so the row
/// never changes size.
fn segmented(choices: Vec<(&'static str, &'static str, bool, bool, Event)>, cx: &mut Context<Installer>) -> Div {
    let mut frame = div().flex().flex_row().border_1().border_color(c(0x3b4261));
    for (at, (id, label, selected, available, event)) in choices.into_iter().enumerate() {
        // As wide as its bold form, so choosing another moves nothing.
        let text = div()
            .relative()
            .child(div().opacity(0.).font_weight(FontWeight::SEMIBOLD).child(label))
            .child(div().absolute().left(px(0.)).top(px(0.)).size_full().flex().items_center().justify_center().child(label));
        // 6 + 18 + 6 inside the frame: 32 px, the Setting Row's height.
        let mut el = div().id(id).px(px(12.)).py(px(6.)).text_size(px(14.)).line_height(px(18.)).child(text);
        if at > 0 {
            el = el.border_l_1().border_color(c(0x3b4261));
        }
        el = if selected {
            el.bg(ca(0x7aa2f726)).text_color(c(BLUE)).font_weight(FontWeight::SEMIBOLD)
        } else if available {
            el.text_color(c(MUTED)).cursor_pointer()
        } else {
            el.text_color(c(MUTED)).opacity(0.4)
        };
        if !selected && available {
            el = pressable(el, crate::screens::link_ring, cx, move |this, _, cx| {
                this.select(event.clone());
                cx.notify();
            });
        }
        frame = frame.child(el);
    }
    frame
}

/// Setting Row: the label (inset 5 px, as the switch's border and padding
/// set its text in) and the setting at the far end.
fn setting_row(label: &'static str, value: Div) -> Div {
    div()
        .w_full()
        .h(px(ROW))
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .gap(px(16.))
        .child(div().px(px(5.)).text_size(px(14.)).text_color(c(TEXT)).child(label))
        .child(value)
}

/// Info Row: a label and its value, where there is nothing to choose.
fn info_row(label: &'static str, value: SharedString) -> Div {
    div()
        .w_full()
        .h(px(ROW))
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .gap(px(16.))
        .text_size(px(14.))
        .text_color(c(TEXT))
        // Inset as the Setting Row's label, so labels line up row to row.
        .child(div().px(px(5.)).child(label))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
}

fn ch_id(channel: Channel) -> &'static str {
    match channel {
        Channel::Stable => "channel-stable",
        Channel::Dev => "channel-dev",
        Channel::Edge => "channel-edge",
    }
}

fn actions() -> Div {
    div().flex().flex_row().items_center().gap(px(12.))
}

/// Found (one app): the device, then Install or Start a system; in DFU
/// mode Start and Install a new system; a link's: the device and Continue
/// (into "Choose a system" with its system).
pub fn install_or_start(device: &Device, mode: UsbMode, link: bool, cx: &mut Context<Installer>) -> AnyElement {
    let (name, _) = kind(device);
    let mut line = div().flex().flex_row().items_center().gap(px(10.)).child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(model_text(device))).child(badge("supported", BLUE));
    if let Some(word) = mode_word(mode) {
        line = line.child(badge(word, AMBER));
    }
    // In DFU mode: Start (what's installed, straight away; the list only
    // where more than one is), Install a new system, and how it starts.
    let dfu = matches!(mode, UsbMode::Dfu | UsbMode::PwnedDfu);
    let buttons = if link {
        actions().child(primary("install", "Continue", 18., 9., Event::Install, cx))
    } else if dfu {
        actions()
            .child(primary("start", "Start", 18., 9., Event::StartSystem, cx))
            .child(secondary("install-new", "Install a new system", 16., 9., Event::Install, cx))
            .child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Start, cx))
    } else {
        actions().child(primary("install", "Install", 18., 9., Event::Install, cx)).child(secondary("start-system", "Start a system", 16., 9., Event::StartSystem, cx))
    };
    column()
        .child(div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("Found your {name}"))).child(line))
        .child(buttons)
        .into_any_element()
}

/// "Choose a system": the list (an Info Row for a single system), the
/// version where the system has more than one channel, Continue.
pub fn choose_system(installer: &Installer, selected: usize, channel: Channel, cx: &mut Context<Installer>) -> AnyElement {
    let flow = &installer.flow;
    let seconds = installer.started.elapsed().as_secs_f32();
    let mut next = div().w(px(342.)).flex().flex_col();
    if flow.systems.is_empty() {
        let waiting = match &flow.systems_problem {
            Some(_) => "Can't reach orchard's list of systems. Trying again…",
            None => "Getting the list of systems…",
        };
        next = next.child(waiting_line(waiting, seconds));
        return column().child(title("Choose a system")).child(next).into_any_element();
    }
    let system = &flow.systems[selected.min(flow.systems.len() - 1)];
    // The system: a Select of orchard's list, or the one a link names.
    // As the Options dialog spaces its rows.
    next = next.gap(px(20.));
    // A system the device can't install is in the list, muted, and says why.
    let device = flow.state.device();
    fn why_not<'a>(s: &'a orchard_flow::System, device: Option<&Device>) -> Option<&'a str> {
        device.and_then(|d| s.unavailable_on(d))
    }
    next = if flow.systems.len() == 1 {
        next.child(info_row("System", system.name.clone().into()))
    } else {
        let labels = flow.systems.iter().map(|s| SharedString::from(s.name.clone())).collect();
        let off = flow.systems.iter().map(|s| why_not(s, device).is_some()).collect();
        let at = selected.min(flow.systems.len() - 1);
        next.child(setting_row("System", div().child(crate::select::select_some("system", labels, off, at, true, |this, i| this.select(Event::SelectSystem(i)), installer, cx))))
    };
    if let Some(device) = device {
        let (kind, _) = kind(device);
        for s in flow.systems.iter() {
            if let Some(why) = why_not(s, Some(device)) {
                next = next.child(div().text_size(px(13.)).line_height(px(18.)).text_color(c(FAINT)).child(format!("{} isn't available for this {kind}: {why}", s.name)));
            }
        }
    }
    // The selected system's channels, in the switch: two where it has both,
    // the one it has otherwise (every system has at least one).
    let choices = system.channels.iter().map(|o| (ch_id(o.channel), o.channel.label(), o.channel == channel, true, Event::SetChannel(o.channel))).collect();
    next = next.child(setting_row("Version", segmented(choices, cx)));
    column()
        .child(title("Choose a system"))
        .child(next)
        .child(actions().child(primary("continue", "Continue", 18., 9., Event::Continue, cx)))
        .into_any_element()
}

/// "Start a system" (the launcher's list in the one app): the installed
/// systems, Start, and Install a new system.
pub fn start_a_system(installer: &Installer, entries: &[orchard_flow::Entry], selected: usize, cx: &mut Context<Installer>) -> AnyElement {
    let rows = entries.iter().enumerate().map(|(i, e)| (SharedString::from(e.title.clone()), i == selected, Event::SelectEntry(i))).collect();
    column()
        .child(title("Start a system"))
        .child(div().w(px(342.)).flex().flex_col().gap(px(12.)).child(list(rows, Event::SelectEntry, Event::Continue, installer, cx)))
        .child(actions().child(primary("start", "Start", 18., 9., Event::Continue, cx)).child(secondary("install-new", "Install a new system", 16., 9., Event::Install, cx)))
        .into_any_element()
}

/// Nothing installed (one app): Install a system.
pub fn nothing_installed(device: &Device, cx: &mut Context<Installer>) -> AnyElement {
    column()
        .child(title(format!("Nothing installed on this {}", kind(device).0)))
        .child(div().w(px(342.)).child(paragraph("Install a system to get started.")))
        .child(actions().child(primary("install-system", "Install a system", 18., 9., Event::Install, cx)))
        .into_any_element()
}

/// The one app's screens, where the state is one of them.
pub fn text_column(installer: &Installer, cx: &mut Context<Installer>) -> Option<AnyElement> {
    if !installer.flow.one_app {
        return None;
    }
    let state = installer.flow.state.clone();
    Some(match &state {
        State::Found { device, mode, confirm_skip: false, restart: false } if installer.flow.asks_install_or_start() => {
            install_or_start(device, *mode, installer.flow.only_system.is_some(), cx)
        }
        State::ChooseSystem { selected, channel, .. } => choose_system(installer, *selected, *channel, cx),
        State::ChooseEntry { entries, selected, .. } => start_a_system(installer, entries, *selected, cx),
        State::NothingInstalled { device } => nothing_installed(device, cx),
        _ => return None,
    })
}

impl Installer {
    /// A row of the page's list fully in view (see [`reveal_in`]).
    pub(crate) fn reveal_row(&self, at: usize, count: usize) {
        reveal_in(&self.systems_scroll, at, count);
    }
}

/// The scrolling list's height inside its frame: six and a half rows.
pub(crate) fn visible_height() -> f32 {
    INSET + VISIBLE_ROWS * ROW + (VISIBLE_ROWS - 0.5).floor() * ROW_GAP
}
