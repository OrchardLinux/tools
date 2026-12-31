//! The screens after the device is found: USB access (1.10), the trouble
//! dialog (1.5), the split (2.x) and the install (3.x), as the .pen file
//! designs them. Copy is the approved copy, verbatim; the few lines the
//! designs don't cover are marked.
use crate::screens::{column, destructive, event_link, icon, paragraph, pressable, primary, secondary, status, steps_natural, title, Part, Step, Tone};
use crate::theme::*;
use crate::Installer;
use gpui::{div, linear_color_stop, linear_gradient, prelude::*, px, Context, Div, FontWeight, MouseButton, SharedString};
use orchard_flow::{Account, Event, Flow, Layout, Link, SnapshotOffer, State};
use std::time::Instant;

/// The text column's width on the full-width split screens (960 − 2 × 72).
const SPLIT_WIDTH: f32 = 816.;

fn header(title_text: impl Into<SharedString>, subtitle: impl Into<SharedString>, title_color: u32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(c(title_color)).child(title_text.into()))
        .child(paragraph(subtitle))
}

/// The system this installer installs (its stamp's name).
fn sys() -> &'static str {
    orchard_flow::system_name()
}

fn heading(text: impl Into<SharedString>) -> Div {
    div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(text.into())
}

fn actions() -> Div {
    div().flex().flex_row().items_center().gap(px(12.))
}

/// A primary button that does nothing until `enabled`.
fn gated(id: &'static str, label: &'static str, enabled: bool, event: Event, cx: &mut Context<Installer>) -> gpui::AnyElement {
    if enabled {
        primary(id, label, 18., 9., event, cx).into_any_element()
    } else {
        div()
            .px(px(18.))
            .py(px(9.))
            .bg(c(BLUE))
            .opacity(0.4)
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(ON_BLUE))
            .child(label)
            .into_any_element()
    }
}

/// "I have a backup and approve these changes."
fn approve(approved: bool, cx: &mut Context<Installer>) -> impl IntoElement {
    approve_with("I have a backup and approve these changes.", approved, cx)
}

/// The approval with its own words (11.8f's, where the backup is the
/// installer's).
fn approve_with(words: &'static str, approved: bool, cx: &mut Context<Installer>) -> impl IntoElement {
    // The box is the keyboard stop (its ring is a lighter border); the label
    // toggles it too.
    let boxed = div().id("approve").w(px(16.)).h(px(16.)).flex().items_center().justify_center().cursor_pointer().border_1();
    let boxed = if approved {
        boxed.bg(c(BLUE)).border_color(c(BLUE)).child(icon("check", 12., c(ON_BLUE)))
    } else {
        boxed.border_color(c(0x565f89))
    };
    let ring = if approved { c(TITLE) } else { c(BLUE) };
    let boxed = pressable(boxed, move |s| s.border_color(ring), cx, move |this, _, _| this.send(Event::Approve(!approved)));
    let label = div()
        .id("approve-label")
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(c(TEXT))
        .child(words)
        .on_click(cx.listener(move |this, _, _, _| this.send(Event::Approve(!approved))));
    div().flex().flex_row().items_center().gap(px(10.)).child(boxed).child(label)
}

/// "Allow SSH from this computer", with its (i) (3.2). `adb`: for a system
/// whose way in that is, "Allow USB debugging from this computer".
fn ssh_row(account: &Account, adb: bool, cx: &mut Context<Installer>) -> impl IntoElement {
    let on = account.ssh;
    let toggled = {
        let mut a = account.clone();
        a.ssh = !on;
        a
    };
    let boxed = div().id("ssh").w(px(16.)).h(px(16.)).flex().items_center().justify_center().cursor_pointer().border_1();
    let boxed = if on { boxed.bg(c(BLUE)).border_color(c(BLUE)).child(icon("check", 12., c(ON_BLUE))) } else { boxed.border_color(c(0x565f89)) };
    let ring = if on { c(TITLE) } else { c(BLUE) };
    let send = toggled.clone();
    let boxed = pressable(boxed, move |s| s.border_color(ring), cx, move |this, _, _| this.send(Event::EditAccount(send.clone())));
    let label = div()
        .id("ssh-label")
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(c(TEXT))
        .child(if adb { "Allow USB debugging from this computer" } else { "Allow SSH from this computer" })
        .on_click(cx.listener(move |this, _, _, _| this.send(Event::EditAccount(toggled.clone()))));
    let info = div().id("ssh-info").cursor_pointer().child(icon("info", 15., c(MUTED))).on_click(cx.listener(|this, _, _, cx| {
        this.ssh_info = true;
        cx.notify();
    }));
    div().flex().flex_row().items_center().gap(px(10.)).child(boxed).child(label).child(info)
}

/// 3.2i: what "Allow SSH from this computer" does.
pub fn ssh_dialog(installer: &Installer, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    // The same for USB debugging: what it adds, and no command to show.
    if installer.adb() {
        return crate::screens::dialog(480.)
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("USB debugging from this computer"))
            .child(crate::screens::paragraph(format!(
                "Adds this computer's adb key to {}, so adb reaches it from here over the USB cable, without a question on its screen.",
                sys()
            )))
            .child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(crate::screens::dialog_button("ssh-ok", "OK", true, Some(focus), cx, |this, cx| {
                this.ssh_info = false;
                cx.notify();
            })));
    }
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("SSH from this computer"))
        .child(crate::screens::paragraph(format!(
            "Adds this computer's SSH keys to {}, so you can sign in from here without a password, over the USB cable:",
            sys()
        )))
        .child(div().font_family(MONO).text_size(px(13.)).text_color(c(SUBTITLE)).child({
            // The name this device gets for plain ssh, where it is certain already.
            let name = installer.flow.state.device().zip(crate::EXECUTOR.get()).and_then(|(d, e)| orchard_runtime::ssh_config::coming_for(e, d));
            orchard_flow::ssh_command(&installer.username, name.as_deref())
        }))
        .child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(crate::screens::dialog_button("ssh-ok", "OK", true, Some(focus), cx, |this, cx| {
            this.ssh_info = false;
            cx.notify();
        })))
}

/// The red list of what a split (2.3) or the install (3.6) erases.
fn erase_alert(erased: &[&orchard_flow::Partition]) -> Div {
    let total: u32 = erased.iter().map(|p| p.gb).sum();
    let count = erased.len();
    let mut rows = div().w_full().flex().flex_col().gap(px(3.)).pl(px(23.));
    for p in erased {
        rows = rows.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(12.))
                .font_family(MONO)
                .text_size(px(12.))
                .child(div().w(px(120.)).flex_none().whitespace_nowrap().text_color(c(TEXT)).child(p.name.clone()))
                .child(div().w(px(110.)).flex_none().whitespace_nowrap().text_color(c(SUBTITLE)).child(p.filesystem.clone()))
                .child(div().whitespace_nowrap().text_color(c(SUBTITLE)).child(format!("{} GB", p.gb))),
        );
    }
    let noun = if count == 1 { "partition" } else { "partitions" };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .bg(ca(0xf7768e0f))
        .border_1()
        .border_color(ca(0xf7768e59))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(icon("triangle-alert", 15., c(RED)))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(RED)).child(format!("{count} {noun} ({total} GB) will be erased"))),
        )
        .child(rows)
}

/// A notice's tone (the designs' Notice component).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeTone {
    /// Worth knowing, or an offer: amber.
    Warning,
    /// Something failed: red, the failure as its title, the reason below.
    Danger,
}

/// The designs' Notice: a tinted box with an icon, a title and a text. More
/// (a link, a status) goes in as further children. Every box looks like this.
fn notice(tone: NoticeTone, head: impl Into<SharedString>, body: impl Into<SharedString>) -> Div {
    let (color, fill, line) = match tone {
        NoticeTone::Warning => (AMBER, 0xe0af680f, 0xe0af6852),
        NoticeTone::Danger => (RED, 0xf7768e0f, 0xf7768e52),
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .px(px(16.))
        .py(px(12.))
        .bg(ca(fill))
        .border_1()
        .border_color(ca(line))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(icon("triangle-alert", 15., c(color)))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(color)).child(head.into())),
        )
        .child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(SUBTITLE)).child(body.into()))
}

/// The system snapshot's box on the split screens (8.1b to 8.1e, 8.3b to
/// 8.3j), whatever the room: what it holds and the way to remove it, its
/// progress, or why the iPad refused; for one that can't go, why. None
/// only without a snapshot.
fn snapshot_box(layout: &Layout, flow: &Flow, seconds: f32, cx: &mut Context<Installer>) -> Option<Div> {
    let (_, offer) = layout.snapshot_offer()?;
    let mut boxed = match &flow.snapshot_problem {
        Some(reason) => {
            let (title, body) = orchard_flow::snapshot_failure(layout, offer, reason);
            notice(NoticeTone::Danger, title, body)
        }
        None => notice(NoticeTone::Warning, orchard_flow::snapshot_title(layout), orchard_flow::snapshot_body(layout, offer)),
    };
    let row = div().flex().flex_row().pt(px(4.));
    boxed = if offer == SnapshotOffer::Kept {
        boxed
    } else if flow.removing_snapshot {
        boxed.child(row.child(status("Removing the snapshot…", seconds)))
    } else if flow.renaming_snapshot {
        boxed.child(row.child(status(orchard_flow::for_device("Renaming the snapshot and restarting your iPad…"), seconds)))
    } else {
        let link = match offer {
            SnapshotOffer::Remove => event_link("remove-snapshot", "trash-2", "Remove snapshot…", Tone::Danger, Event::AskRemoveSnapshot(true), cx),
            SnapshotOffer::RestartAndRemove => event_link("restart-snapshot", "rotate-ccw", "Restart and remove…", Tone::Danger, Event::AskRestartSnapshot(true), cx),
            SnapshotOffer::Kept => unreachable!("handled above"),
        };
        boxed.child(row.child(link))
    };
    Some(boxed)
}

/// 8.1c / 8.3g: before the snapshot goes (it can't be brought back).
/// Cancel is the safe way out; Remove or Restart takes the step.
pub fn snapshot_dialog(offer: SnapshotOffer, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let (title, body) = orchard_flow::snapshot_confirm(offer);
    let (cancel, label, go) = match offer {
        SnapshotOffer::Remove | SnapshotOffer::Kept => (Event::AskRemoveSnapshot(false), "Remove", Event::RemoveSnapshot),
        SnapshotOffer::RestartAndRemove => (Event::AskRestartSnapshot(false), "Restart", Event::RestartSnapshot),
    };
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title))
        .child(crate::screens::paragraph(body))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(10.))
                .pt(px(4.))
                .child(secondary("cancel-snapshot", "Cancel", 16., 8., cancel, cx))
                .child(crate::screens::default_button("confirm-snapshot", label, go, focus, cx)),
        )
}

/// The two values above the split bar.
fn split_labels(ipados_gb: u32, omarchy_gb: u32) -> Div {
    let side = |name: &'static str, swatch: gpui::Hsla, value: u32, right: bool| {
        let mut col = div().flex().flex_col().gap(px(4.));
        if right {
            col = col.items_end();
        }
        col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(8.)).h(px(8.)).bg(swatch))
                .child(div().text_size(px(13.)).text_color(c(SUBTITLE)).child(name)),
        )
        .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(format!("{value} GB")))
    };
    div()
        .w_full()
        .flex()
        .flex_row()
        .justify_between()
        .items_end()
        .child(side(orchard_flow::device_os(), c(MUTED), ipados_gb, false))
        .child(side(sys(), c(BLUE), omarchy_gb, true))
}

/// What the bar says inside the Omarchy part.
enum OmarchyNote {
    None,
    Replaces,
    /// The least the system needs, in GB (its release).
    Needs(u32),
}

/// The split bar: iPadOS (with its used part), the divider, Omarchy A.
/// `omarchy_gb` may be fractional while the divider is dragged.
fn split_bar(layout: &Layout, omarchy_gb: f32, note: OmarchyNote, draggable: Option<(&gpui::FocusHandle, bool)>, cx: &mut Context<Installer>) -> impl IntoElement {
    let total = layout.total_gb.max(1) as f32;
    let ipados_w = SPLIT_WIDTH * (total - omarchy_gb) / total;
    // The used part keeps its true size: its label always inside it,
    // clipped when it is too narrow (the flow never lets iPadOS go below
    // what it keeps).
    let used_w = (SPLIT_WIDTH * layout.ipados_used_gb as f32 / total - 24.).max(0.);
    let part = |w: f32, fill: u32, label: String, color: u32| {
        div()
            .w(px(w))
            .h(px(32.))
            .flex_none()
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_center()
            .px(px(10.))
            .bg(c(fill))
            .child(div().flex_none().font_family(MONO).text_size(px(11.)).text_color(c(color)).whitespace_nowrap().child(label))
    };
    let needs = matches!(note, OmarchyNote::Needs(_));
    let minimum_gb = if let OmarchyNote::Needs(gb) = note { gb } else { 0 };
    let ipados = div().h_full();
    // Not enough room (8.3): the Needed box keeps its label's width, and
    // iPadOS takes the rest of the bar.
    let ipados = if needs { ipados.flex_1().min_w(px(0.)) } else { ipados.w(px(ipados_w)).flex_none() };
    let ipados = ipados
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .px(px(12.))
        .bg(c(0x1f2335))
        .border_1()
        .border_color(c(PANEL_LINE))
        .child(part(used_w, LINE, format!("{} GB used", layout.ipados_used_gb), FAINT));
    let mut omarchy = div().flex_1().min_w(px(0.)).h_full().overflow_hidden().flex().flex_row().items_center().justify_end().px(px(12.));
    if omarchy_gb > 0. {
        omarchy = omarchy.bg(linear_gradient(270., linear_color_stop(c(BLUE), 0.), linear_color_stop(c(0xbb9af7), 1.)));
    }
    omarchy = match note {
        OmarchyNote::None => omarchy,
        OmarchyNote::Replaces => omarchy.child(div().whitespace_nowrap().font_family(MONO).text_size(px(11.)).text_color(ca(0x1a1b26cc)).child("replaces existing Linux")),
        OmarchyNote::Needs(_) => omarchy,
    };
    let needed = div()
        .h_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .p(px(10.))
        .bg(ca(RED << 8 | 0x14))
        .border_1()
        .border_color(ca(RED << 8 | 0x80))
        .child(div().font_family(MONO).text_size(px(11.)).text_color(c(RED)).whitespace_nowrap().child(format!("needs {minimum_gb} GB")));
    // The divider, and its focus ring drawn last (above the gradient),
    // centred on the 4 px handle.
    let ring = draggable.is_some_and(|(_, ring)| ring);
    let handle = div().w(px(4.)).h(px(72.)).flex_none().bg(c(if needs { RED } else { TEXT }));
    let mut bar = div().id("split-bar").relative().w_full().h(px(56.)).flex().flex_row().items_center().child(ipados).child(handle);
    bar = if needs { bar.child(needed) } else { bar.child(omarchy) };
    if ring {
        bar = bar.child(div().absolute().left(px(ipados_w - 4.)).top(px(-12.)).w(px(12.)).h(px(80.)).border_1().border_color(c(BLUE)));
    }
    if draggable.is_some() {
        // The handle's grab area, wider than the 4 px line: the resize cursor.
        bar = bar.child(
            div().absolute().left(px(ipados_w - 6.)).top(px(-8.)).w(px(16.)).h(px(72.)).cursor(gpui::CursorStyle::ResizeLeftRight),
        );
    }
    if let Some((focus, _)) = draggable {
        let max = layout.max_omarchy_gb() as f32;
        let total_gb = layout.total_gb as f32;
        // Pressing on the bar puts the divider there and starts a drag; the
        // window follows the pointer from then on (Installer::drag_to).
        let start = omarchy_gb;
        bar = bar
            .track_focus(focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.drag = Some(crate::Drag { total_gb, max_gb: max, value: start, active: true });
                    this.drag_to(f32::from(e.position.x));
                    cx.notify();
                }),
            )
            // ← gives Omarchy A more, → less: 1 GB, 10 GB with Shift.
            .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
                let step = if e.keystroke.modifiers.shift { 10. } else { 1. };
                let delta = match e.keystroke.key.as_str() {
                    "left" => step,
                    "right" => -step,
                    _ => return,
                };
                let current = this.drag.as_ref().map(|d| d.value.round()).unwrap_or(start.round());
                this.drag = Some(crate::Drag { total_gb, max_gb: max, value: current, active: false });
                this.set_split(current + delta);
                cx.stop_propagation();
                cx.notify();
            }));
    }
    bar
}

fn split_subtitle() -> String {
    format!("Drag the divider to choose how much space {} gets. Your apps and data stay where they are.", sys())
}

/// 2.2 / 2.2b / 2.3: choose the split; 8.1b to 8.1e with a system snapshot.
#[allow(clippy::too_many_arguments)]
fn choose_split(layout: &Layout, shown_gb: f32, approved: bool, flow: &Flow, stuck: bool, seconds: f32, focus: &gpui::FocusHandle, ring: bool, cx: &mut Context<Installer>) -> Div {
    let connected = flow.companion;
    let max = layout.max_omarchy_gb();
    let replaces = !layout.outside.is_empty();
    let snapshot = snapshot_box(layout, flow, seconds, cx);
    // Little room, and no snapshot box that offers more: say how to get more.
    let little = max < orchard_flow::RECOMMENDED_OMARCHY_GB && !layout.offers_snapshot_removal();
    let slider = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(split_labels(layout.total_gb - shown_gb.round() as u32, shown_gb.round() as u32))
        .child(split_bar(layout, shown_gb, if replaces { OmarchyNote::Replaces } else { OmarchyNote::None }, Some((focus, ring)), cx));
    let mut col = div().w_full().flex().flex_col().gap(px(22.)).child(header("Split the storage", split_subtitle(), TITLE)).child(slider);
    if let Some(snapshot) = snapshot {
        col = col.child(snapshot);
    }
    if little {
        col = col.child(notice(
            NoticeTone::Warning,
            orchard_flow::for_device(&format!("iPadOS can only spare {max} GB")).to_owned(),
            orchard_flow::for_device(&format!("That's enough for {}, but tight. For more room, delete some apps or files on your iPad and check again.", sys())).to_owned(),
        ));
    }
    // With partitions to erase, Continue opens the confirmation dialog (the
    // red list and the backup approval live there, as on install). Nothing
    // splits while the snapshot is being removed or renamed.
    let label = if replaces { "Continue" } else { "Split storage" };
    let idle = connected && !flow.snapshot_busy();
    let ready = if replaces { idle } else { approved && idle };
    let mut buttons = actions().w_full().child(gated("split", label, ready, Event::Continue, cx));
    if little && connected {
        buttons = buttons.child(secondary("check-again", "Check again", 18., 9., Event::Retry, cx));
    }
    if flow.whole_ipad_offered() {
        buttons = buttons.child(whole_ipad_button(cx));
    }
    // The companion's connection dropped: it comes back by itself. Not back
    // after 15 s: the USB link is stuck; a replug clears it.
    if !connected {
        buttons = buttons.child(if stuck {
            div().ml(px(16.)).flex_1().min_w(px(0.)).text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(STUCK_LINE))
        } else {
            div().ml(px(16.)).child(status("Reconnecting…", seconds))
        });
    }
    // Why the last split didn't happen (the iPad's own words), in its box.
    let refused = flow.split_problem.as_deref().filter(|_| connected).map(|problem| notice(NoticeTone::Danger, orchard_flow::for_device("Your iPad didn't split the storage"), problem.to_owned()));
    if !replaces {
        col = col.child(approve(approved, cx));
    }
    if let Some(refused) = refused {
        col = col.child(refused);
    }
    col.child(buttons)
}

/// The companion's connection hasn't come back after 15 s (2.2s, 2.3s).
const STUCK_LINE: &str = "The connection stopped. Unplug the cable from your iPad and plug it back in.";

/// 2.3's confirmation, opened by Continue: what the split erases and the
/// backup approval (draft copy). Cancel is the safe default.
pub fn split_erase_dialog(layout: &Layout, approved: bool, connected: bool, stuck: bool, seconds: f32, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let cancel = div()
        .id("cancel-split")
        .track_focus(focus)
        .px(px(16.))
        .py(px(8.))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child("Cancel");
    let cancel = if crate::keyboard() { cancel.focus(|s| s.border_color(c(BLUE))) } else { cancel };
    let cancel = cancel.on_click(cx.listener(|this, _, _, _| this.send(Event::Cancel)));
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Before splitting"))
        .child(crate::screens::paragraph(orchard_flow::for_device(&format!("The partitions after iPadOS are erased, and {} gets their space.", sys())).to_owned()))
        .child(erase_alert(&layout.outside.iter().collect::<Vec<_>>()))
        .child(approve(approved, cx))
        // The companion's connection dropped: its own line above the buttons;
        // Split storage waits for it.
        .when(!connected, |d| {
            if stuck {
                d.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(STUCK_LINE)))
            } else {
                d.child(status("Reconnecting…", seconds))
            }
        })
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(10.))
                .pt(px(4.))
                .child(cancel)
                .child(gated("confirm-split", "Split storage", approved && connected, Event::Continue, cx)),
        )
}

/// 2.2c: not enough free space; 8.3b to 8.3j with a system snapshot,
/// whose box offers its way on.
fn no_room(layout: &Layout, flow: &Flow, seconds: f32, cx: &mut Context<Installer>) -> Div {
    let free = layout.max_omarchy_gb();
    let minimum = flow.space.minimum_gb();
    let mut subtitle = orchard_flow::for_device(&format!("{} needs at least {minimum} GB, and iPadOS can spare {free} GB right now.", sys())).to_owned();
    if let Some(hint) = orchard_flow::no_room_hint(layout) {
        subtitle = format!("{subtitle} {hint}");
    }
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.))
        .child(header(orchard_flow::for_device("Not enough free space on your iPad"), subtitle, TITLE))
        .child(div().w_full().flex().flex_col().gap(px(12.)).child(split_labels(layout.total_gb, 0)).child(split_bar(layout, 0., OmarchyNote::Needs(minimum), None, cx)));
    if let Some(snapshot) = snapshot_box(layout, flow, seconds, cx) {
        col = col.child(snapshot);
    }
    let mut buttons = actions().child(gated("check-again", "Check again", !flow.snapshot_busy(), Event::Retry, cx));
    if flow.whole_ipad_offered() {
        buttons = buttons.child(whole_ipad_button(cx));
    }
    col.child(buttons)
}

/// "Use the whole iPad instead" (8.1 to 8.20): secondary and red, after the
/// screen's other buttons, on every split screen of a board that starts
/// without iPadOS.
fn whole_ipad_button(cx: &mut Context<Installer>) -> impl IntoElement {
    destructive("whole-ipad", orchard_flow::for_device(WHOLE_IPAD_BUTTON), 18., 9., Event::AskWholeIpad(true), cx)
}

const WHOLE_IPAD_BUTTON: &str = "Use the whole iPad instead";

/// 8.21's backup approval: the split's checkbox, for this dialog's own
/// approval.
fn approve_whole(approved: bool, cx: &mut Context<Installer>) -> impl IntoElement {
    let boxed = div().id("approve-whole").w(px(16.)).h(px(16.)).flex().items_center().justify_center().cursor_pointer().border_1();
    let boxed = if approved { boxed.bg(c(BLUE)).border_color(c(BLUE)).child(icon("check", 12., c(ON_BLUE))) } else { boxed.border_color(c(0x565f89)) };
    let ring = if approved { c(TITLE) } else { c(BLUE) };
    let boxed = pressable(boxed, move |s| s.border_color(ring), cx, move |this, _, _| this.send(Event::ApproveWholeIpad(!approved)));
    let label = div()
        .id("approve-whole-label")
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(c(TEXT))
        .child("I have a backup and approve these changes.")
        .on_click(cx.listener(move |this, _, _, _| this.send(Event::ApproveWholeIpad(!approved))));
    div().flex().flex_row().items_center().gap(px(10.)).child(boxed).child(label)
}

/// 8.21: "Use the whole iPad?", over the split screen. What goes: iPadOS,
/// and any partition after it. Cancel is the safe default.
pub fn whole_ipad_dialog(layout: &Layout, approved: bool, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let cancel = div()
        .id("cancel-whole")
        .track_focus(focus)
        .px(px(16.))
        .py(px(8.))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child("Cancel");
    let cancel = if crate::keyboard() { cancel.focus(|s| s.border_color(c(BLUE))) } else { cancel };
    let cancel = cancel.on_click(cx.listener(|this, _, _, _| this.send(Event::Cancel)));
    let (title, body) = orchard_flow::whole_ipad_confirm(layout);
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(title))
        .child(crate::screens::paragraph(body))
        .child(whole_ipad_alert(layout))
        .child(approve_whole(approved, cx))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .pt(px(4.))
                // Skip recovery for Erase iPadOS (the start's Options).
                .child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Start, cx))
                .child(div().flex_1())
                .child(cancel)
                .child(gated("erase-ipados", orchard_flow::for_device("Erase iPadOS"), approved, Event::UseWholeIpad, cx)),
        )
}

/// 8.21's red list: iPadOS, then any partition after it.
fn whole_ipad_alert(layout: &Layout) -> Div {
    let row = |name: String, filesystem: String, gb: u32| {
        div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(12.))
            .font_family(MONO)
            .text_size(px(12.))
            .child(div().w(px(120.)).flex_none().whitespace_nowrap().text_color(c(TEXT)).child(name))
            .child(div().w(px(70.)).flex_none().whitespace_nowrap().text_color(c(SUBTITLE)).child(filesystem))
            .child(div().whitespace_nowrap().text_color(c(SUBTITLE)).child(format!("{gb} GB")))
    };
    let mut rows = div().w_full().flex().flex_col().gap(px(3.)).pl(px(23.)).child(row(orchard_flow::for_device("iPadOS").to_owned(), "APFS".into(), layout.ipados_gb));
    for p in &layout.outside {
        rows = rows.child(row(p.name.clone(), p.filesystem.clone(), p.gb));
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .bg(ca(0xf7768e0f))
        .border_1()
        .border_color(ca(0xf7768e59))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(icon("triangle-alert", 15., c(RED)))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(RED)).child(orchard_flow::whole_ipad_alert_title(layout))),
        )
        .child(rows)
}

/// The split's three steps (2.4, 2.4b, 2.5): done, now, later.
fn split_steps(lost: bool, grow: Option<bool>, seconds: f32) -> Div {
    let row = |label: &'static str, state: u8, first: bool| {
        let (color, weight) = match state {
            0 => (c(SUBTITLE), FontWeight::NORMAL),
            1 if lost => (c(RED), FontWeight::SEMIBOLD),
            1 => (c(TEXT), FontWeight::SEMIBOLD),
            _ => (c(MUTED), FontWeight::NORMAL),
        };
        let mark = match state {
            0 => icon("check", 14., c(GREEN)),
            1 if lost => icon("circle-alert", 14., c(RED)),
            1 => div().w(px(14.)).h(px(14.)).flex().items_center().justify_center().child(crate::device::ring(14., seconds)),
            _ => icon("circle", 14., c(MUTED)),
        };
        let mut r = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .child(mark)
            .child(div().text_size(px(14.)).font_weight(weight).text_color(color).child(label));
        if !first {
            r = r.border_t_1().border_color(c(PANEL_LINE));
        }
        r
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .bg(c(PANEL))
        .border_1()
        .border_color(c(PANEL_LINE))
        .child(row("Check storage", 0, true))
        .child(row(match grow { Some(true) => orchard_flow::for_device("Grow iPadOS"), Some(false) => orchard_flow::for_device("Shrink iPadOS"), None => "Remove the old partitions" }, 1, false))
        .child(row("Check the result", 2, false))
}

/// 8.11b: how far the shrink has got: the released part of the bar in the
/// gradient, the running step lighter after it, what is released and the
/// percent below.
fn shrink_progress(p: &orchard_flow::SplitProgress) -> Div {
    let (done, running) = p.fractions();
    let track = div()
        .w_full()
        .h(px(6.))
        .relative()
        .bg(c(PANEL))
        .border_1()
        .border_color(c(PANEL_LINE))
        .child(div().absolute().left(px(0.)).top(px(0.)).h(px(4.)).w(gpui::relative(done)).bg(linear_gradient(270., linear_color_stop(c(BLUE), 0.), linear_color_stop(c(0xbb9af7), 1.))))
        .child(div().absolute().left(gpui::relative(done)).top(px(0.)).h(px(4.)).w(gpui::relative(running)).bg(ca(0x7aa2f759)));
    div().w_full().flex().flex_col().gap(px(10.)).child(track).child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .justify_between()
            .child(div().text_size(px(13.)).text_color(c(MUTED)).child(p.released_text()))
            .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(format!("{}%", p.percent()))),
    )
}

/// 2.4 / 2.4b / 2.5: splitting, after a relaunch, or the link lost.
/// `ipados`: iPadOS's size (GB) after and before the split, when known.
/// `progress`: how far the shrink has got, once the companion said (8.11b).
fn splitting(link: Link, reopened: bool, continuing: Option<u32>, ipados: Option<(u32, u32)>, progress_now: Option<&orchard_flow::SplitProgress>, stuck: bool, since: Instant, seconds: f32) -> Div {
    let lost = link == Link::Lost;
    // Growing into removed partitions is quick; shrinking APFS takes long.
    // None: the same size, only the old partitions go.
    let grow = match ipados {
        Some((after, before)) if after == before => None,
        Some((after, before)) => Some(after > before),
        None => Some(false),
    };
    let progress = div().w_full().flex().flex_col().gap(px(10.)).child(split_steps(lost, grow, seconds));
    if lost {
        return column()
            .gap(px(24.))
            .child(header(orchard_flow::for_device("Reconnect your iPad"), orchard_flow::for_device("The connection to your iPad was lost. Plug it back in to continue."), RED))
            .child(progress);
    }
    let subtitle = if let Some(gb) = continuing {
        // 8.18: a split a restart interrupted goes on at the approved size.
        orchard_flow::for_device(&format!("Continuing after a restart: iPadOS is shrinking to {gb} GB.")).to_owned()
    } else if reopened {
        orchard_flow::for_device("The installer was closed while the storage was being split. Checking on your iPad…").to_owned()
    } else {
        match (ipados, grow) {
            (Some((gb, _)), Some(true)) => orchard_flow::for_device(&format!("iPadOS is growing to {gb} GB. This takes a moment.")).to_owned(),
            (Some((gb, _)), Some(false)) => orchard_flow::for_device(&format!("iPadOS is shrinking to {gb} GB.")).to_owned(),
            (Some(_), None) => format!("Removing the old {} partitions. This takes a moment.", sys()),
            (None, _) => orchard_flow::for_device("iPadOS is shrinking.").to_owned(),
        }
    };
    // The engine's times once the companion sent them (8.11b), else only
    // what the window knows.
    let status = orchard_flow::progress::liveness_text(progress_now, orchard_flow::progress::unix_now(), since.elapsed().as_secs());
    // Only after a minute (fading in), its place kept from the start so
    // nothing moves (after a relaunch too); at once with the engine's word.
    let after = since.elapsed().as_secs_f32();
    let visible = if progress_now.and_then(|p| p.confirmed_at).is_some() { 1. } else { ((after - 60.) / 0.4).clamp(0., 1.) };
    let liveness = div()
        .opacity(visible)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(c(GREEN)))
        .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(status));
    // The window lost sight of the split (stuck USB link): a replug clears it.
    let liveness = if stuck {
        div().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("The connection stopped. Unplug the cable from your iPad and plug it back in. This doesn't affect the split."))
    } else {
        liveness
    };
    column()
        .gap(px(24.))
        .child(header("Splitting the storage", subtitle, TITLE))
        .children(progress_now.filter(|_| grow == Some(false)).map(shrink_progress))
        .child(progress.child(liveness))
        .child(notice(
            NoticeTone::Warning,
            orchard_flow::for_device("Keep your iPad connected and leave it alone"),
            "It may freeze or look idle for a long time. That doesn't mean it's finished or failed. Don't restart or unplug it. Closing this window won't stop it.",
        ))
}

/// 2.6: split done.
fn split_done(layout: Option<&Layout>, omarchy_gb: u32, cx: &mut Context<Installer>) -> Div {
    let mut col = div().w_full().flex().flex_col().gap(px(22.)).child(header(
        orchard_flow::for_device("Your iPad is ready"),
        orchard_flow::for_device(&format!("iPadOS and {} now each have their own space. Your apps and data are where they were.", sys())).to_owned(),
        TITLE,
    ));
    if let Some(layout) = layout {
        col = col.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(split_labels(layout.total_gb - omarchy_gb, omarchy_gb))
                .child(split_bar(layout, omarchy_gb as f32, OmarchyNote::None, None, cx)),
        );
    }
    col.child(
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(heading(format!("Next, install {}", sys())))
            .child(paragraph(orchard_flow::for_device(&format!("Your iPad restarts and the installer walks you through the next steps to install {}.", sys())))),
    )
    .child(actions().child(primary("continue", "Continue", 18., 9., Event::Continue, cx)).child(div().ml(px(12.)).child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Start, cx))))
}

/// 8.16 / 8.17: the iPad restarted while the storage was being split. As
/// 2.8: another program has the device open. It is named, with the link
/// that quits it; the notice goes when it has let go. Nothing waits for it.
pub(crate) fn used_notice(flow: &Flow, cx: &mut Context<Installer>) -> Option<Div> {
    let (_, program) = flow.used_by.as_ref()?;
    Some(
        notice(NoticeTone::Warning, orchard_flow::for_device(&format!("{program} is using your iPad")).to_owned(), orchard_flow::for_device("Quit it before you go on. It can keep the installer from starting your iPad.").to_owned())
            .child(div().pt(px(4.)).flex().flex_row().child(event_link("quit-user", "circle-x", format!("Quit {program}"), Tone::Danger, Event::QuitUser, cx))),
    )
}

/// usbmuxd doesn't answer while the iPad runs iPadOS: said, with the
/// command that fixes it on this computer and the link that copies it. It
/// goes once usbmuxd answers again.
pub(crate) fn usbmuxd_notice(installer: &Installer, cx: &mut Context<Installer>) -> Option<Div> {
    let problem = installer.flow.usbmuxd.as_ref()?;
    let (head, body) = problem.text();
    let Some(command) = problem.command.clone() else {
        return Some(notice(NoticeTone::Warning, head, orchard_flow::for_device(&body).to_owned()));
    };
    let intro = orchard_flow::for_device("Orchard reaches your iPad through usbmuxd while it runs iPadOS.").to_owned();
    let label = if problem.installed { "Start usbmuxd" } else { "Install usbmuxd" };
    let mut box_ = notice(NoticeTone::Warning, head, intro);
    box_ = match &installer.flow.usbmuxd_fix {
        // The system's password prompt is up, or it runs.
        Some(orchard_flow::UsbmuxdFix::Running) => box_.child(status(if problem.installed { "Starting usbmuxd…" } else { "Installing usbmuxd…" }, installer.seconds())),
        fix => {
            let failed = match fix {
                Some(orchard_flow::UsbmuxdFix::Failed(why)) => Some(div().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(format!("That didn't work: {why}. In a terminal: {command}"))),
                _ => None,
            };
            box_.children(failed).child(div().pt(px(4.)).flex().flex_row().child(event_link("fix-usbmuxd", "play", label, Tone::Accent, Event::FixUsbmuxd, cx)))
        }
    };
    Some(box_)
}

/// Found, with what comes next: through DFU mode (Continue), or the helper
/// app opened again (a Status while the window waits for it); the Options
/// change the way for this round.
fn split_interrupted(device: &orchard_flow::Device, record: &orchard_flow::SplitRecord, app_helper: bool, seconds: f32, cx: &mut Context<Installer>) -> Div {
    let (name, _) = crate::screens::kind(device);
    let header = div().flex().flex_col().gap(px(12.)).w_full().child(title(format!("Found your {name}"))).child(crate::screens::model_line(device, "supported", BLUE));
    let body = orchard_flow::resume::interrupted_text(record, app_helper, sys());
    let next = div().w_full().flex().flex_col().gap(px(10.)).child(heading("Next, finish the split")).child(paragraph(orchard_flow::for_device(&body).to_owned()));
    let first = if app_helper {
        status(orchard_flow::for_device("Waiting for Orchard Installer on your iPad…"), seconds).into_any_element()
    } else {
        primary("continue", "Continue", 18., 9., Event::Continue, cx).into_any_element()
    };
    column()
        .child(header)
        .child(next)
        .child(actions().child(first).child(div().ml(px(12.)).child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Helper, cx))))
}

/// 8.19 / 8.19b: the installer stopped after restarts at the same step. With
/// enough already free, the install there is offered; Save log is the muted
/// link last in the row (the log holds the iPad's panic reports).
fn split_stopped(record: &orchard_flow::SplitRecord, cx: &mut Context<Installer>) -> Div {
    let offer = record.installs_in_free_space();
    let text = orchard_flow::resume::stopped_text(record, offer, orchard_flow::resume::LogWord::Save, sys());
    let mut row = actions();
    if offer {
        let label = format!("Install {} in {} GB", sys(), record.free_gb());
        let button = div()
            .id("install-in-free-space")
            .px(px(17.))
            .py(px(8.))
            .border_1()
            .border_color(c(BLUE))
            .bg(c(BLUE))
            .hover(|s| s.bg(c(0x93b4f9)).border_color(c(0x93b4f9)))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(ON_BLUE))
            .cursor_pointer()
            .child(label)
            .child(icon("arrow-up-right", 14., c(ON_BLUE)));
        row = row.child(pressable(button, |s| s.border_color(c(TITLE)), cx, |this, _, _| this.send(Event::Continue)));
    }
    column()
        .child(header("The storage couldn't be split", orchard_flow::for_device(&text).to_owned(), RED))
        .children(record.step_text().map(|t| div().w_full().font_family(MONO).text_size(px(12.)).line_height(px(18.)).text_color(c(SUBTITLE)).child(t)))
        .child(row.child(div().when(offer, |d| d.ml(px(12.))).child(save_log_link(cx))).when(offer, |r| r.child(div().ml(px(12.)).child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Helper, cx)))))
}

/// "Save log" as the designs' muted Link: opens the logs folder.
fn save_log_link(cx: &mut Context<Installer>) -> impl IntoElement {
    let frame = pressable(crate::screens::link("save-log"), crate::screens::link_ring, cx, |_, _, cx| {
        let Some(logs) = crate::LOGS.get() else { return };
        let _ = std::fs::create_dir_all(logs);
        cx.open_url(&format!("file://{}", logs.display()));
    });
    crate::screens::link_look(frame, "chevron-right", "Save log", Tone::Muted)
}

/// 2.1b / 3.2r: palera1n sits after checkm8 until the cable is replugged at
/// the device. No buttons: it closes by itself once the device is back.
pub fn replug_dialog() -> Div {
    crate::screens::dialog(420.)
        .items_center()
        .child(icon("plug", 28., c(BLUE)))
        .child(div().w_full().text_center().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(orchard_flow::for_device("Reconnect the cable at your iPad")))
        .child(
            div().w_full().text_center().text_size(px(14.)).line_height(px(21.)).text_color(c(SUBTITLE)).child(
                orchard_flow::for_device("Starting your iPad has stalled. Unplugging the cable at your iPad and plugging it back in usually fixes this. It continues by itself."),
            ),
        )
}

/// Row 6: the device is being started, for the helper (with palera1n's or
/// checkra1n's Details) or out of recovery mode. `slow`: well past the
/// usual time, with the way out.
fn starting_ipad(installer: &mut Installer, slow: bool, details: bool, cx: &mut Context<Installer>) -> Div {
    const STEPS: &[Step] = &[
        Step { parts: &[Part::Text("Leave it connected")], duration: None },
        Step { parts: &[Part::Text("Unlock your iPad when the Lock Screen appears")], duration: None },
    ];
    // An Apple TV has no Lock Screen: its step is left out.
    let steps = if orchard_flow::device_locks() { STEPS } else { &STEPS[..1] };
    let attempt = installer.flow.start_attempt;
    let mut panel = div().w_full().flex().flex_col().gap(px(16.));
    if slow {
        panel = panel.child(
            div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(
                "Your iPad hasn't answered yet. If it shows the Lock Screen or Home Screen and nothing happens, start over.",
            )),
        );
    } else {
        panel = panel.children(attempt_line(attempt));
    }
    let mut column = column()
        .child(header(orchard_flow::for_device("Starting your iPad"), "This takes about a minute. This window moves on as soon as it's ready.", TITLE))
        .child(panel.child(steps_natural(steps)));
    if slow {
        column = column.child(actions().child(secondary("start-over", "Start over", 16., 9., Event::Retry, cx)));
    }
    if details {
        column = column.child(crate::details::details(installer, cx));
    }
    column
}

/// "Attempt 3. …" while the exploit is tried again (2.1a, 3.2, the launcher).
pub(crate) fn attempt_line(attempt: u32) -> Option<Div> {
    (attempt > 1).then(|| {
        div()
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(c(MUTED))
            .child(orchard_flow::for_device(&format!("Attempt {attempt}. The installer keeps trying while your iPad stays in DFU mode.")))
    })
}

/// Rows 5 and 10: a round into DFU mode. The steps are up from the start;
/// they wait for Start once the device is in recovery mode.
/// `awaits_start`: the device runs iOS (or Orchard Linux) and Start is
/// what restarts it into recovery mode; nothing does before.
fn dfu_again(installer: &mut Installer, device: &orchard_flow::Device, why: orchard_flow::Again, run: Option<orchard_flow::recovery::Run>, seen: Option<orchard_flow::UsbMode>, awaits_start: bool, cx: &mut Context<Installer>) -> Div {
    use orchard_flow::recovery::{Phase, Run};
    use orchard_flow::{Again, UsbMode};
    // Why the start didn't work, in the tool's words (every real error shows).
    let problem = installer.flow.start_problem.clone();
    let reason = problem.filter(|_| matches!(why, Again::Retry | Again::RetryPrepare)).map(|p| {
        let mut text = orchard_flow::for_device(&p).to_owned();
        if let Some(first) = text.get(..1) {
            text = first.to_uppercase() + &text[1..];
        }
        div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(&format!("Starting your iPad didn't work. {text}")))
    });
    // Locked, or not trusted yet: the installer keeps asking it meanwhile.
    // An Apple TV has no Lock Screen to unlock: nothing to say.
    let reason = reason.or_else(|| {
        installer.flow.enter_problem.as_ref().filter(|_| orchard_flow::device_locks()).map(|_| {
            div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("Unlock your iPad and tap Trust, so the installer can restart it."))
        })
    });
    // Where the installer can't restart the device, the user does.
    let stuck = run.is_none() && !awaits_start && seen.is_some_and(orchard_flow::rules::user_restarts);
    let reason = if stuck {
        let steps = crate::screens::restart_steps(device);
        // A round that installs needs no iPadOS: DFU mode straight away is
        // as good (it goes on from there by itself either way).
        let text = match why.installs() {
            true => format!("Put your iPad in DFU mode with its buttons, or restart it normally: {steps}. The installer goes on by itself."),
            false => format!("Restart your iPad normally first: {steps}. The installer goes on by itself."),
        };
        Some(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(&text)))
    } else {
        reason
    };
    // On a Mac the Finder offers to update or restore a device in recovery
    // mode (5.14): said for the whole round, unless another line stands.
    let reason = reason.or_else(|| {
        (cfg!(target_os = "macos") && seen != Some(UsbMode::Dfu)).then(|| {
            div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("Your Mac may ask to update or restore your iPad. Click Cancel there."))
        })
    });
    // tvOS couldn't be reached (an Apple TV 4K): the power cord out and
    // back in, the cable connected (5.22), until DFU mode or a run from
    // recovery mode.
    if installer.flow.power_cord && run.is_none() && matches!(seen, None | Some(UsbMode::Normal)) {
        // No note: the Finder's offer and the unlock words are about
        // recovery mode and tvOS, which this way skips.
        let header = crate::screens::dfu_header(device, None);
        let links = div().w(px(440.)).mt(px(-20.)).flex().flex_row().child(crate::screens::trouble(cx));
        return column().child(header).child(crate::recovery_screen::power_cord_steps()).child(links);
    }
    let at = match (&run, seen) {
        (Some(_), _) | (_, Some(UsbMode::Recovery)) => "recovery mode",
        (_, Some(UsbMode::Dfu)) => "DFU mode",
        (_, Some(UsbMode::PwnedDfu)) => "pwned DFU mode",
        (_, Some(UsbMode::Pongo)) => "PongoOS",
        (_, Some(UsbMode::M1n1)) => "m1n1",
        (_, Some(UsbMode::Install | UsbMode::Installed)) => "Linux",
        _ => "restarting",
    };
    // Start sends a device running iOS into recovery mode; on its way there
    // the steps can be read, not started.
    let waits = run.is_none() && seen != Some(UsbMode::Dfu) && !awaits_start;
    let shown = run.unwrap_or(Run { device: device.clone(), phase: Phase::ready() });
    // A note belongs to the header: 12 px under the device's line, not a
    // block of its own with the column's 44 px around it.
    let header = div().flex().flex_col().gap(px(12.)).w_full().child(crate::screens::dfu_header(device, Some(at))).children(reason);
    let header = crate::recovery_screen::dim_while_running(header, &shown);
    // How the start goes is chosen before it: the helper's for the split,
    // the system's otherwise.
    let options = if why.installs() || installer.app == orchard_flow::App::Launcher { orchard_flow::rules::OptionsFor::Start } else { orchard_flow::rules::OptionsFor::Helper };
    column().child(header).children(crate::recovery_screen::body(installer, &shown, waits, Some(options), cx))
}

/// 10.4, 10.5: the user brings the device into pwned DFU mode with a board.
fn wait_pwned(device: &orchard_flow::Device, failed: u32, restarting: bool, cx: &mut Context<Installer>) -> Div {
    const STEPS: &[Step] = &[Step { parts: &[Part::Text("Use your usbliter8 board. This window moves on by itself.")], duration: None }];
    let head = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(crate::screens::title(orchard_flow::for_device("Put your iPad in pwned DFU mode")))
        .child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(device.name.clone()));
    let mut panel = div().w_full().flex().flex_col().gap(px(16.));
    if failed > 0 {
        panel = panel.child(
            div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("That didn't work. Your iPad started iPadOS again. Try again with your usbliter8 board.")),
        );
    }
    // Out of the helper's iOS first: a board doesn't take it from there.
    if restarting {
        panel = panel.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device("Your iPad restarts normally first. Wait for it, then use your board.")));
    }
    // In a row, so the link is as wide as its text; 24 px below the steps.
    let links = div().flex().flex_row().mt(px(-20.)).child(crate::screens::trouble(cx));
    column().child(head).child(panel.child(steps_natural(STEPS))).child(links)
}

/// The installer takes the device from its own jailbroken iOS into kDFU
/// mode (kloader over SSH), then waits for it there. `problem`: why the
/// last try didn't get there; Try again needs it running iOS.
fn entering_kdfu(installer: &mut Installer, device: &orchard_flow::Device, left: bool, problem: Option<&str>, connected: bool, cx: &mut Context<Installer>) -> Div {
    if let Some(problem) = problem {
        let mut again = actions().child(gated("kdfu-again", "Try again", connected, Event::Retry, cx));
        if !connected {
            again = again.child(div().ml(px(16.)).text_size(px(13.)).text_color(c(AMBER)).child(orchard_flow::for_device("Start your iPad normally and unlock it, then try again.")));
        }
        return column()
            .child(header("It didn't get into kDFU mode", device.name.clone(), RED))
            .child(div().w_full().font_family(MONO).text_size(px(12.)).line_height(px(18.)).text_color(c(SUBTITLE)).child(problem.to_owned()))
            .child(again)
            .child(crate::details::details(installer, cx));
    }
    const STARTING: &[Step] = &[
        Step { parts: &[Part::Text("Leave it connected and unlocked")], duration: None },
        Step { parts: &[Part::Text("The screen goes dark: that is kDFU mode starting")], duration: None },
    ];
    const WAITING: &[Step] = &[
        Step { parts: &[Part::Text("Leave it connected. The screen stays dark.")], duration: None },
        Step { parts: &[Part::Text("It shows up in kDFU mode within a few minutes. This window moves on by itself.")], duration: None },
    ];
    let (title, subtitle, steps) = if left {
        ("Waiting for kDFU mode", orchard_flow::for_device("Your iPad left iPadOS."), WAITING)
    } else {
        ("Entering kDFU mode", orchard_flow::for_device("Your iPad runs a jailbroken iPadOS: the installer signs in over the cable and starts kloader, which restarts it into kDFU mode."), STARTING)
    };
    column().child(header(title, subtitle, TITLE)).child(steps_natural(steps)).child(crate::details::details(installer, cx))
}

/// iOS's root password, for the sign-in over the cable that starts
/// kloader. It goes only to the device.
fn kdfu_password(installer: &Installer, problem: Option<&str>, ready: bool, cx: &mut Context<Installer>) -> Div {
    let mut head = header("Enter the root password", orchard_flow::for_device("The installer signs in to your iPad over the cable as root to start kDFU mode. A jailbroken iPadOS uses alpine unless you changed it. The password goes only to your iPad."), TITLE);
    if let Some(problem) = problem {
        head = head.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(problem.to_owned()));
    }
    let mut form = div().w_full().flex().flex_col().bg(c(PANEL)).border_1().border_color(c(PANEL_LINE));
    if let Some(field) = installer.ios_password.clone() {
        form = form.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .px(px(16.))
                .py(px(12.))
                .child(div().w(px(130.)).flex_none().text_size(px(14.)).text_color(c(TEXT)).child("Root password"))
                .child(div().flex_1().child(field.into_any_element())),
        );
    }
    let buttons = actions().child(gated("kdfu-sign-in", "Continue", ready, Event::Continue, cx));
    column().gap(px(22.)).child(head).child(form).child(buttons)
}

/// 7.6: the helper app is signed and installed.
fn helper_installing(installer: &mut Installer, cx: &mut Context<Installer>) -> Div {
    const STEPS: &[Step] = &[
        Step { parts: &[Part::Text("Leave it connected")], duration: None },
        Step { parts: &[Part::Text("Keep your iPad unlocked")], duration: None },
    ];
    column()
        .child(header("Installing the helper app", "This takes about a minute. This window moves on as soon as it's ready.", TITLE))
        .child(steps_natural(STEPS))
        .child(crate::details::details(installer, cx))
}

/// 7.1 to 7.5: the Apple sign-in and its code. `problem`: Apple's answer
/// to the last try.
fn helper_sign_in(installer: &Installer, code: bool, problem: Option<&str>, busy: bool, cx: &mut Context<Installer>) -> Div {
    let subtitle = if code {
        "Enter the code Apple sent to your devices."
    } else {
        orchard_flow::for_device("Your iPad only accepts the helper app when it's signed with an Apple ID. Your sign-in goes only to Apple.")
    };
    let mut head = header("Sign in with your Apple ID", subtitle, TITLE);
    if let Some(problem) = problem {
        head = head.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(problem.to_owned()));
    }
    let row = |label: &'static str, value: gpui::AnyElement, first: bool| {
        let mut r = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .child(div().w(px(130.)).flex_none().text_size(px(14.)).text_color(c(TEXT)).child(label))
            .child(div().flex_1().child(value));
        if !first {
            r = r.border_t_1().border_color(c(PANEL_LINE));
        }
        r
    };
    let mut form = div().w_full().flex().flex_col().bg(c(PANEL)).border_1().border_color(c(PANEL_LINE));
    let mut ready = false;
    if code {
        if let Some(field) = installer.sign_in_code.clone() {
            ready = !field.read(cx).text().is_empty();
            form = form.child(row("Verification code", field.into_any_element(), true));
        }
    } else if let Some([apple_id, password]) = installer.sign_in.clone() {
        ready = !apple_id.read(cx).text().is_empty() && !password.read(cx).text().is_empty();
        form = form.child(row("Apple ID", apple_id.into_any_element(), true)).child(row("Password", password.into_any_element(), false));
    }
    let mut buttons = actions().child(gated("sign-in", if code { "Continue" } else { "Sign in" }, ready && !busy, Event::Continue, cx));
    if !code {
        let why = pressable(crate::screens::link("why-sign-in"), crate::screens::link_ring, cx, |this, _, cx| {
            this.why_sign_in = true;
            cx.notify();
        })
        .py(px(4.))
        .child(div().text_size(px(14.)).text_color(c(MUTED)).child("Why is this necessary?"));
        buttons = buttons.child(div().ml(px(16.)).child(why));
    }
    column().gap(px(22.)).child(head).child(form).child(buttons)
}

/// 7.2: what the Apple ID is for.
pub fn why_sign_in_dialog(_installer: &Installer, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Why sign in with an Apple ID?"))
        .child(crate::screens::paragraph(orchard_flow::for_device(
            "iPadOS only opens apps that are signed. Apple lets you sign apps for your own devices with your Apple ID, for free. The installer uses it to sign the helper app for this iPad.",
        )))
        .child(crate::screens::paragraph("Your Apple ID, password and code go only to Apple. With a free Apple ID the signature lasts 7 days."))
        .child(div().w_full().flex().flex_row().justify_end().pt(px(4.)).child(crate::screens::dialog_button("why-ok", "OK", true, Some(focus), cx, |this, cx| {
            this.why_sign_in = false;
            cx.notify();
        })))
}

/// 7.7: signing or installing the helper app failed, with why.
fn helper_failed(reason: &str, connected: bool, cx: &mut Context<Installer>) -> Div {
    // Off the cable there is nothing to try on: the button waits for it.
    let mut again = actions().child(gated("try-again", "Try again", connected, Event::Retry, cx));
    if !connected {
        again = again.child(div().ml(px(16.)).text_size(px(13.)).text_color(c(AMBER)).child(orchard_flow::for_device("Your iPad isn't connected. Plug it back in and unlock it.")));
    }
    column()
        .child(header("The helper app couldn't be installed", orchard_flow::for_device("Your iPad and its data weren't touched."), RED))
        .child(div().w_full().font_family(MONO).text_size(px(12.)).line_height(px(18.)).text_color(c(SUBTITLE)).child(orchard_flow::for_device(reason).to_owned()))
        .child(again)
}

/// 7.8: the helper app is on the device; the rest is the user's there.
/// `amethyst`: in Amethyst (iOS 12 and 13), which have no Developer Mode,
/// and where the device restarts once on the first run (tools#115).
fn helper_steps(amethyst: bool, cx: &mut Context<Installer>) -> Div {
    const STEPS: &[Step] = &[
        Step { parts: &[Part::Text("Turn on Developer Mode in Settings > Privacy & Security, if it isn't on yet. Your iPad restarts. Confirm Turn On.")], duration: None },
        Step { parts: &[Part::Text("Trust your Apple ID in Settings > General > VPN & Device Management")], duration: None },
        Step { parts: &[Part::Text("Open Orchard Installer and tap Continue")], duration: None },
    ];
    const AMETHYST_STEPS: &[Step] = &[
        Step { parts: &[Part::Text("Trust your Apple ID in Settings > General > Profiles & Device Management")], duration: None },
        Step { parts: &[Part::Text("Open Orchard Installer and tap Continue")], duration: None },
    ];
    // The app can get lost over the restarts on the way: once more, then.
    let again = pressable(crate::screens::link("install-again"), crate::screens::link_ring, cx, |this, _, _| this.send(Event::Retry))
        .py(px(4.))
        .child(div().text_size(px(14.)).text_color(c(MUTED)).child("Install the app again"));
    let (note, steps) = match amethyst {
        true => (orchard_flow::for_device("Your iPad restarts once. Open Orchard Installer again when it's back."), AMETHYST_STEPS),
        false => ("The screen restarts once after step 3. If Orchard Installer doesn't open again by itself, reopen it within 20 seconds.", STEPS),
    };
    let note = div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(note);
    column()
        .child(header("Set up the helper app", orchard_flow::for_device("Orchard Installer is now on your iPad. Do these steps there. This window moves on as soon as it's ready."), TITLE))
        .child(div().w_full().flex().flex_col().gap(px(16.)).child(note).child(steps_natural(steps)))
        .child(div().flex().flex_row().mt(px(-20.)).child(again))
}

/// 3.2: create the account while the install system starts.
fn create_account(installer: &Installer, account: &Account, ready: bool, cx: &mut Context<Installer>) -> Div {
    // The fields exist while the form shows and while it fades out; drawn
    // without them (never expected: it aborted the app), nothing shows.
    let Some(inputs) = installer.inputs.as_ref() else { return div() };
    let username = installer.username.clone();
    let row = |label: &'static str, value: gpui::AnyElement, first: bool| {
        let mut r = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .child(div().w(px(130.)).flex_none().text_size(px(14.)).text_color(c(TEXT)).child(label))
            .child(div().flex_1().child(value));
        if !first {
            r = r.border_t_1().border_color(c(PANEL_LINE));
        }
        r
    };
    let form = div()
        .w_full()
        .flex()
        .flex_col()
        .bg(c(PANEL))
        .border_1()
        .border_color(c(PANEL_LINE))
        // Set by the release: shown, not editable.
        .child(row("Username", div().font_family(MONO).text_size(px(13.)).text_color(c(MUTED)).child(username).into_any_element(), true))
        .child(row("Password", secret(inputs, 0, cx), false))
        .child(row("Repeat password", secret(inputs, 1, cx), false))
        // Only where the release asks for a PIN.
        .when(installer.pin, |form| {
            form.child(row("Lock screen PIN", secret(inputs, 2, cx), false)).child(row("Repeat PIN", secret(inputs, 3, cx), false))
        });
    // A system without an account here: no form, and nothing typed counts.
    let none = installer.no_account();
    let valid = account.valid() || none;
    // The device is ready and a file of the system isn't: Install stays off.
    let downloading = installer.flow.downloading();
    // What still keeps "Install" off, once the user has typed something.
    // Well past the usual time without the install system: the safety net
    // for anything that didn't report itself (draft copy).
    let slow = matches!(installer.flow.state, State::CreateAccount { env: None, slow: true, .. });
    let problem = account_problem(account).or(if slow {
        Some(orchard_flow::for_device("Your iPad is taking longer than usual. If nothing happens, start over."))
    } else if !ready && installer.flow.start_attempt > 1 {
        Some(orchard_flow::for_device(&format!("Starting your iPad: attempt {}. The installer keeps trying while it stays in DFU mode.", installer.flow.start_attempt)))
    } else if valid && !ready {
        Some(orchard_flow::for_device("Your iPad is still getting ready."))
    } else if let Some(asset) = downloading.filter(|_| valid) {
        // With how far it is, while the download says.
        Some(orchard_flow::for_device(&match installer.download_percent {
            Some(percent) => format!("{}: {percent}%", asset.downloading()),
            None => format!("{}.", asset.downloading()),
        }))
    } else {
        None
    });
    let hint = problem.map(|p| div().text_size(px(13.)).text_color(c(if valid { MUTED } else { AMBER })).child(p));
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(title(if none { format!("Install {}", sys()) } else { "Create your account".to_owned() }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.))
                        .child(div().min_w(px(0.)).text_size(px(14.)).line_height(px(20.)).text_color(c(SUBTITLE)).child(match (installer.flow.resuming, none) {
                            (true, false) => "The install continues where it stopped once you've entered your account again.",
                            (true, true) => "The install continues where it stopped.",
                            (false, false) => orchard_flow::for_device("Your iPad is getting ready in the meantime."),
                            (false, true) => orchard_flow::for_device("Your iPad is getting ready."),
                        }))
                        // 3.2d: the start's Details, in a dialog (3.2e).
                        .when(!installer.flow.resuming, |d| {
                            d.child(div().id("details-info").flex_none().pt(px(2.5)).cursor_pointer().child(icon("info", 15., c(MUTED))).on_click(cx.listener(|this, _, _, cx| {
                                this.details_info = true;
                                cx.notify();
                            })))
                        }),
                )
                // 11.9: macOS holds a USB device it hasn't seen back until
                // the user allows it, and the install system is one.
                .when(cfg!(target_os = "macos") && !ready && !installer.flow.resuming, |d| {
                    d.child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::ALLOW_ACCESSORY))
                }),
        )
        .when(!none, |d| d.child(form))
        // This computer's way in: SSH for the account, or USB debugging.
        .when(!none || installer.adb(), |d| d.child(ssh_row(account, installer.adb(), cx)))
        // The hint beside the button, well apart from it.
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(28.))
                .child(gated("install", "Install", valid && ready && downloading.is_none(), Event::Continue, cx))
                .children(slow.then(|| secondary("start-over", "Start over", 16., 9., Event::Retry, cx)))
                .children(hint),
        )
}

/// A password or PIN field with its eye button (3.2) to show what's typed.
fn secret(inputs: &[gpui::Entity<crate::input::TextInput>; 4], i: usize, cx: &mut Context<Installer>) -> gpui::AnyElement {
    let input = inputs[i].clone();
    let shown = !input.read(cx).masked();
    // Not a Tab stop (Tab goes field to field): the mouse, or ⌘⇧H in the field.
    let shortcut = if cfg!(target_os = "macos") { "⌘⇧H" } else { "Ctrl+Shift+H" };
    let tip = format!("{} ({shortcut})", if shown { "Hide" } else { "Show" });
    let eye = div()
        .id(("eye", i))
        .w(px(18.))
        .h(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tooltip(move |_, cx| cx.new(|_| crate::screens::Tip(tip.clone().into())).into())
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(inputs) = this.inputs.as_ref() {
                inputs[i].update(cx, |field, cx| {
                    let masked = field.masked();
                    field.set_masked(!masked, cx)
                });
            }
        }))
        .child(icon("eye", 14., c(if shown { BLUE } else { MUTED })));
    div().w_full().flex().flex_row().items_center().gap(px(8.)).child(div().flex_1().child(input)).child(eye).into_any_element()
}

/// Why the account isn't ready yet, in the order a user fills the form;
/// nothing for fields not started. Not in the designs: a line under the form.
fn account_problem(a: &Account) -> Option<&'static str> {
    if !a.password.is_empty() && a.password.chars().count() < 8 {
        return Some("The password needs at least 8 characters.");
    }
    if !a.password_again.is_empty() && a.password != a.password_again {
        return Some("The passwords don't match.");
    }
    if !a.pin.is_empty() && a.pin.len() != 6 {
        return Some("The PIN has 6 digits.");
    }
    if !a.pin_again.is_empty() && a.pin != a.pin_again {
        return Some("The PINs don't match.");
    }
    None
}

/// 3.6 as a dialog over the account form, opened by Install: what the
/// install erases, and the backup approval. Cancel is the safe default.
pub fn erase_dialog(layout: &Layout, approved: bool, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let cancel = div()
        .id("cancel-erase")
        .track_focus(focus)
        .px(px(16.))
        .py(px(8.))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child("Cancel");
    let cancel = if crate::keyboard() { cancel.focus(|s| s.border_color(c(BLUE))) } else { cancel };
    let cancel = cancel.on_click(cx.listener(|this, _, _, _| this.send(Event::Cancel)));
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Before installing"))
        .child(crate::screens::paragraph(orchard_flow::erases_text()))
        .child(erase_alert(&layout.erased()))
        .child(approve(approved, cx))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(10.))
                .pt(px(4.))
                .child(cancel)
                .child(gated("confirm-erase", "Install", approved, Event::Continue, cx)),
        )
}

/// 3.4: installing. `stage`: what is under way, under the bar.
fn installing(percent: u8, shown: f32, streamed: bool, since: Instant, stage: Option<String>) -> Div {
    let p = percent.min(100) as f32 / 100.;
    let bar = (shown / 100.).clamp(0., 1.);
    // The time left from the rate so far; none until there is a rate.
    let elapsed = since.elapsed().as_secs_f32();
    let subtitle = if !streamed && p > 0.05 {
        let left = (elapsed / p * (1. - p) / 60.).ceil().max(1.) as u32;
        let unit = if left == 1 { "minute" } else { "minutes" };
        orchard_flow::for_device(&format!("About {left} {unit} left. Keep your iPad connected.")).to_owned()
    } else {
        orchard_flow::for_device("Keep your iPad connected.").to_owned()
    };
    let track = div()
        .w_full()
        .h(px(6.))
        .relative()
        .bg(c(PANEL))
        .border_1()
        .border_color(c(PANEL_LINE))
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .h(px(4.))
                .w(gpui::relative(bar))
                .bg(linear_gradient(270., linear_color_stop(c(BLUE), 0.), linear_color_stop(c(0xbb9af7), 1.))),
        );
    // "Finishing up" after the image is written is not in the designs.
    let stage = stage.unwrap_or_else(|| if streamed { "Finishing up" } else { "Writing the system" }.to_owned());
    column()
        .child(header(format!("Installing {}", sys()), subtitle, TITLE))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(track)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .child(div().text_size(px(13.)).text_color(c(MUTED)).child(stage))
                        .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(format!("{percent}%"))),
                ),
        )
}

/// 3.5: the system is starting.
/// 12.3, and 12.3b once the system said it is ready: only the title changes.
/// `whole_ipad`: iPadOS was erased for it, so none starts after a restart.
/// `own_kernel`: the system brings its own kernel, so it is installed and
/// not started: the device restarts, and nothing of the system runs yet.
fn starting(took: Option<std::time::Duration>, ready: bool, whole_ipad: bool, ssh: Option<String>, own_kernel: bool, cx: &mut Context<Installer>) -> Div {
    // Tighter than column(): the title with its time, then two short sections.
    let section = || div().w(px(342.)).flex().flex_col().gap(px(10.));
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(28.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(title(format!("{} is {}", sys(), if own_kernel { "installed" } else if ready { "ready" } else { "starting" })))
                // The install time (Omarchy's own installer shows it too), in the
                // progress bar's gradient, one shade per character.
                .children(took.map(|t| div().font_family(MONO).text_size(px(13.)).child(gradient_text(&format!("Installed {} in {:.1}s", sys(), t.as_secs_f64()))))),
        )
        .child(
            section()
                .child(heading(if own_kernel { "Starting it" } else { "Starting it again later" }))
                .child({
                    // "Orchard" in the accent: the app to open.
                    let restart = if whole_ipad {
                        orchard_flow::RESTART_WITHOUT_IPADOS
                    } else if own_kernel {
                        "Your iPad restarts into iPadOS."
                    } else {
                        "Your iPad starts iPadOS again after a restart."
                    };
                    let back = if own_kernel { "start" } else { "get back to" };
                    let text_35 = orchard_flow::for_device(&format!("{restart} To {back} {}, open the new Orchard app on this computer and plug in your iPad.", sys())).to_owned();
                    let at = text_35.find("Orchard").unwrap();
                    let blue = gpui::HighlightStyle { color: Some(c(BLUE)), ..Default::default() };
                    div()
                        .w_full()
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .text_color(c(SUBTITLE))
                        .child(gpui::StyledText::new(text_35).with_highlights(vec![(at..at + "Orchard".len(), blue)]))
                }),
        )
        // The started system's USB network is a new accessory to macOS: it
        // asks while this screen shows. Under the sign-in, which needs it.
        .children({
            let allow = (cfg!(target_os = "macos") && !own_kernel).then(|| div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::ALLOW_ACCESSORY));
            match ssh {
                Some(ssh) => Some(
                    section()
                        .child(heading("Signing in from this computer"))
                        .child(div().font_family(MONO).text_size(px(13.)).text_color(c(SUBTITLE)).child(ssh))
                        .children(allow),
                ),
                None => allow.map(|allow| section().child(allow)),
            }
        })
        .child(actions().pt(px(8.)).child(primary("done", "Done", 18., 9., Event::Continue, cx)))
}

/// 12.3f: the title with the install time, the one line of what to do, and
/// Done; no way to start it again later (it starts by itself) and no SSH
/// over the cable it is no longer on.
fn starting_by_itself(took: Option<std::time::Duration>, ready: bool, line: &'static str, cx: &mut Context<Installer>) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(28.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(title(format!("{} is {}", sys(), if ready { "ready" } else { "starting" })))
                .children(took.map(|t| div().font_family(MONO).text_size(px(13.)).child(gradient_text(&format!("Installed {} in {:.1}s", sys(), t.as_secs_f64()))))),
        )
        .child(crate::screens::paragraph(line))
        .child(actions().pt(px(8.)).child(primary("done", "Done", 18., 9., Event::Continue, cx)))
}

/// 5.23: the steps into download mode, with the warning in the header; a
/// static list, nothing to start, only "Having trouble?". The window moves
/// on by itself once the device is there.
fn download_steps(device: &orchard_flow::Device) -> Div {
    let mut head = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .child(crate::screens::title(orchard_flow::download_title(device)))
        .child(div().text_size(px(15.)).text_color(c(SUBTITLE)).child(device.name.clone()));
    if let Some((title, body)) = orchard_flow::download_notice(device.model) {
        head = head.child(notice(NoticeTone::Warning, title, body));
    }
    // No "Having trouble?": the steps and the drawing are all there is to it.
    column().child(head).child(crate::recovery_screen::download_steps(device.model))
}

/// 11.8f as a dialog over the account form: the device's own system goes
/// with all of its storage, after a backup to this computer; one row of
/// what is erased, and the approval. Cancel is the safe default.
pub fn whole_device_dialog(device: &orchard_flow::Device, layout: &Layout, approved: bool, focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    let cancel = div()
        .id("cancel-erase")
        .track_focus(focus)
        .px(px(16.))
        .py(px(8.))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child("Cancel");
    let cancel = if crate::keyboard() { cancel.focus(|s| s.border_color(c(BLUE))) } else { cancel };
    let cancel = cancel.on_click(cx.listener(|this, _, _, _| this.send(Event::Cancel)));
    let (what, storage, gb) = orchard_flow::whole_device_row(device, layout);
    let row = div()
        .w_full()
        .flex()
        .flex_row()
        .gap(px(12.))
        .font_family(MONO)
        .text_size(px(12.))
        .pl(px(23.))
        .child(div().w(px(120.)).flex_none().whitespace_nowrap().text_color(c(TEXT)).child(what))
        .child(div().w(px(70.)).flex_none().whitespace_nowrap().text_color(c(SUBTITLE)).child(storage))
        .child(div().whitespace_nowrap().text_color(c(SUBTITLE)).child(format!("{gb} GB")));
    let alert = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .bg(ca(0xf7768e0f))
        .border_1()
        .border_color(ca(0xf7768e59))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(icon("triangle-alert", 15., c(RED)))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(RED)).child(orchard_flow::whole_device_alert_title(device, layout))),
        )
        .child(row);
    crate::screens::dialog(480.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Before installing"))
        .child(crate::screens::paragraph(orchard_flow::whole_device_body(device, sys())))
        .child(alert)
        .child(approve_with(orchard_flow::WHOLE_DEVICE_APPROVE, approved, cx))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(10.))
                .pt(px(4.))
                .child(cancel)
                .child(gated("confirm-erase", "Install", approved, Event::Continue, cx)),
        )
}

/// Monospace text in the progress bar's blue-to-violet gradient.
pub(crate) fn gradient_text(text: &str) -> gpui::StyledText {
    let (from, to) = ((0x7a, 0xa2, 0xf7), (0xbb, 0x9a, 0xf7));
    let n = text.chars().count().max(2) - 1;
    let mut runs = Vec::new();
    for (i, (at, ch)) in text.char_indices().enumerate() {
        let mix = |a: u32, b: u32| (a as f32 + (b as f32 - a as f32) * i as f32 / n as f32).round() as u32;
        let rgb = (mix(from.0, to.0) << 16) | (mix(from.1, to.1) << 8) | mix(from.2, to.2);
        runs.push((at..at + ch.len_utf8(), gpui::HighlightStyle { color: Some(c(rgb)), ..Default::default() }));
    }
    gpui::StyledText::new(text.to_owned()).with_highlights(runs)
}

/// 3.7: storage not prepared.
/// "Use the whole iPad instead" stands here too, where the board starts
/// without iPadOS: a split may not be possible on it at all (tools#453).
fn not_prepared(flow: &Flow, cx: &mut Context<Installer>) -> Div {
    let mut buttons = actions().child(primary("continue", "Continue", 18., 9., Event::Continue, cx));
    if flow.whole_ipad_from_here() {
        buttons = buttons.child(whole_ipad_button(cx));
    }
    column()
        .child(header(
            orchard_flow::for_device("Your iPad's storage is not prepared yet"),
            orchard_flow::for_device(&format!("Your iPad restarts and the installer walks you through the next steps to split the storage between iPadOS and {}.", sys())).to_owned(),
            RED,
        ))
        .child(buttons.child(div().ml(px(12.)).child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Helper, cx))))
}

/// 3.9: the install failed.
fn install_failed(device: &orchard_flow::Device, flow: &Flow, reason: Option<&str>, cx: &mut Context<Installer>) -> Div {
    let mut text = flow.install_failed_text();
    // The Fire TV Stick has its own way back, into download mode.
    if !device.whole_device {
        text.push_str(orchard_flow::for_device(" To retry, your iPad restarts and the installer walks you through the next steps again."));
    }
    column()
        .child(header(format!("{} couldn't be installed", sys()), text, RED))
        // What went wrong, in the device's or the installer's own words.
        .children(reason.map(|r| div().w_full().font_family(MONO).text_size(px(12.)).line_height(px(18.)).text_color(c(SUBTITLE)).child(r.to_owned())))
        .child(actions().child(primary("retry", "Try again", 18., 9., Event::Retry, cx)).child(save_log(cx)).child(div().ml(px(12.)).child(crate::screens::options_link(orchard_flow::rules::OptionsFor::Start, cx))))
}

/// Opens the logs folder in orchard's cache (the design's "Save log").
fn save_log(cx: &mut Context<Installer>) -> impl IntoElement {
    let button = div()
        .id("save-log")
        .px(px(16.))
        .py(px(9.))
        .border_1()
        .border_color(c(0x3b4261))
        .hover(|s| s.border_color(c(0x565f89)).bg(c(PANEL)))
        .text_size(px(14.))
        .text_color(c(TEXT))
        .cursor_pointer()
        .child("Save log");
    pressable(button, |s| s.border_color(c(BLUE)), cx, |_, _, cx| {
        let Some(logs) = crate::LOGS.get() else { return };
        let _ = std::fs::create_dir_all(logs);
        cx.open_url(&format!("file://{}", logs.display()));
    })
}

/// 1.10: USB access on Linux.
fn usb_access(cx: &mut Context<Installer>) -> Div {
    column()
        .child(header(
            "Allow access to USB devices",
            "The installer needs permission to talk to your device over USB. This is set up once and stays in place for later installs.",
            TITLE,
        ))
        .child(
            actions()
                .child(primary("allow", "Allow access", 18., 9., Event::Continue, cx))
                .child(div().text_size(px(13.)).text_color(c(MUTED)).child("You'll be asked for your password.")),
        )
}

/// 1.5: tips for getting into DFU mode.
pub fn trouble_dialog(focus: &gpui::FocusHandle, cx: &mut Context<Installer>) -> Div {
    const TIPS: [(&str, &str); 4] = [
        ("Don't use Apple's USB-C to Lightning cable", "It isn't supported: starting the device fails with it. Any other USB-C to Lightning cable works, and so does a USB-A to Lightning cable."),
        ("Quit other apps that use USB", "Browsers such as Chrome, Brave and Edge, and apps such as ChatGPT, access USB devices in the background, even with WebUSB turned off."),
        ("Try another computer", "A Mac instead of Linux, or the other way round, can behave differently over USB."),
        ("Vary the timing", "If the Apple logo appears or nothing changes, hold each step a little shorter or longer."),
    ];
    let mut tips = div().w_full().flex().flex_col().bg(c(PANEL)).border_1().border_color(c(PANEL_LINE));
    for (i, (head, body)) in TIPS.iter().enumerate() {
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(format!("{}", i + 1)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TEXT)).child(*head))
                    .child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(SUBTITLE)).child(*body)),
            );
        if i > 0 {
            row = row.border_t_1().border_color(c(PANEL_LINE));
        }
        tips = tips.child(row);
    }
    let footer = div()
        .w_full()
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .child({
            let report = crate::screens::link("report").py(px(2.)).text_size(px(13.)).text_color(c(BLUE)).child("Something else fixed it for you? Tell us");
            pressable(report, crate::screens::link_ring, cx, |_, _, cx| cx.open_url(REPORT))
        })
        .child(
            div()
                .id("trouble-done")
                .track_focus(focus)
                .px(px(17.))
                .py(px(7.))
                .border_1()
                .border_color(c(BLUE))
                .bg(c(BLUE))
                .hover(|s| s.bg(c(0x93b4f9)).border_color(c(0x93b4f9)))
                .when(crate::keyboard(), |b| b.focus(|s| s.border_color(c(TITLE))))
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(ON_BLUE))
                .cursor_pointer()
                .child("Done")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.trouble = false;
                    cx.notify();
                })),
        );
    
    crate::screens::dialog(520.)
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child("Having trouble?"))
        .child(paragraph("Getting into DFU mode can be tricky, and what gets in the way differs from setup to setup. These have fixed it for some people:"))
        .child(tips)
        .child(footer)
}

/// Where "Tell us" goes.
const REPORT: &str = "https://github.com/OrchardLinux/orchard/issues";

/// The screens of this module, if the state is one of them.
pub fn text_column(installer: &mut Installer, cx: &mut Context<Installer>) -> Option<gpui::AnyElement> {
    let state = installer.flow.state.clone();
    Some(match &state {
        State::UsbAccessNeeded => usb_access(cx).into_any_element(),
        State::WaitingForIpados { slow, .. } => starting_ipad(installer, *slow, true, cx).into_any_element(),
        // The restart out of recovery mode has no log to show.
        State::Restarting { slow, .. } => starting_ipad(installer, *slow, false, cx).into_any_element(),
        State::HelperInstalling { .. } => helper_installing(installer, cx).into_any_element(),
        State::HelperSignIn { problem, busy, .. } => helper_sign_in(installer, false, problem.as_deref(), *busy, cx).into_any_element(),
        State::HelperCode { problem, busy, .. } => helper_sign_in(installer, true, problem.as_deref(), *busy, cx).into_any_element(),
        State::HelperInstallFailed { reason, .. } => {
            let connected = matches!(installer.flow.at, Some((_, orchard_flow::UsbMode::Normal)));
            helper_failed(reason, connected, cx).into_any_element()
        }
        State::HelperSteps { .. } => helper_steps(installer.flow.helper() == Some(orchard_flow::Helper::Amethyst), cx).into_any_element(),
        State::WaitPwned { device, failed, restarting, .. } => wait_pwned(device, *failed, *restarting, cx).into_any_element(),
        State::DownloadSteps { device } => download_steps(device).into_any_element(),
        State::EnteringKdfu { device, left, problem, .. } => {
            let connected = matches!(installer.flow.at, Some((_, orchard_flow::UsbMode::Normal)));
            entering_kdfu(installer, device, *left, problem.as_deref(), connected, cx).into_any_element()
        }
        State::KdfuPassword { problem, password, .. } => {
            let connected = matches!(installer.flow.at, Some((_, orchard_flow::UsbMode::Normal)));
            kdfu_password(installer, problem.as_deref(), !password.is_empty() && connected, cx).into_any_element()
        }
        State::ChooseSplit { layout, omarchy_gb, approved, .. } => {
            installer.layout = Some(layout.clone());
            let seconds = installer.seconds();
            let flow = installer.flow.clone();
            // Below the release's minimum no room; between it and its
            // recommendation the split goes on as above it.
            // TODO(space-confirm): once Henrik approves its design, Split
            // storage asks first where flow.space_check() says
            // below_recommended ("less than the recommended …, install
            // anyway?"). It never refuses there.
            if layout.max_omarchy_gb() < flow.space.minimum_gb() {
                no_room(layout, &flow, seconds, cx).into_any_element()
            } else {
                // While dragging, the window's own position; else the flow's.
                let shown = installer.drag.as_ref().map(|d| d.value).unwrap_or(*omarchy_gb as f32);
                let (focus, ring) = (installer.slider_focus.clone(), installer.slider_ring);
                let stuck = installer.link_stuck();
                choose_split(layout, shown, *approved, &flow, stuck, seconds, &focus, ring, cx).into_any_element()
            }
        }
        State::Splitting { link, reopened, omarchy_gb, progress, .. } => {
            let ipados = installer.layout.as_ref().map(|l| (l.total_gb - omarchy_gb, l.ipados_gb));
            let seconds = installer.started.elapsed().as_secs_f32();
            let continuing = installer.flow.continuing;
            splitting(*link, *reopened, continuing, ipados, progress.as_ref(), installer.link_stuck(), installer.since, seconds).into_any_element()
        }
        State::SplitDone { omarchy_gb, .. } => {
            let layout = installer.layout.clone();
            split_done(layout.as_ref(), *omarchy_gb, cx).into_any_element()
        }
        State::SplitInterrupted { device, record } => {
            let app_helper = installer.flow.helper().is_some_and(orchard_flow::Helper::is_app);
            split_interrupted(device, record, app_helper, installer.seconds(), cx).into_any_element()
        }
        State::SplitStopped { record, .. } => split_stopped(record, cx).into_any_element(),
        // Skip recovery: the buttons' steps straight from iOS (1.2), until
        // DFU mode; recovery mode reached anyway gets its guided run.
        State::DfuAgain { device, recovery: None, seen, by_hand: true, .. } if *seen != Some(orchard_flow::UsbMode::Dfu) => {
            let at = seen.and_then(crate::screens::mode_word);
            let links = div().w(px(440.)).mt(px(-20.)).flex().flex_row().child(crate::screens::trouble(cx));
            column().child(crate::screens::dfu_header(device, at)).child(crate::recovery_screen::by_hand_steps(device.sequence)).child(links).into_any_element()
        }
        State::DfuAgain { device, why, recovery, seen, awaits_start, .. } => dfu_again(installer, device, *why, recovery.clone(), *seen, *awaits_start, cx).into_any_element(),
        State::CreateAccount { account, env, .. } => create_account(installer, account, env.is_some(), cx).into_any_element(),
        // The erase dialog (3.6) sits over the form: what was typed stays.
        State::ConfirmErase { account, .. } => create_account(installer, account, true, cx).into_any_element(),
        State::NotPrepared { .. } => not_prepared(&installer.flow, cx).into_any_element(),
        State::Installing { percent, link: Link::Lost, streamed: false, .. } => {
            let _ = percent;
            column()
                .gap(px(24.))
                .child(header(orchard_flow::for_device("Reconnect your iPad"), orchard_flow::for_device("The connection to your iPad was lost. Plug it back in to continue."), RED))
                .into_any_element()
        }
        // 99 % at most while the image is written; once it is written and
        // verified ("Finishing up") the bar is full.
        // A whole device's backup comes first (12.1): its own bar, then the system's.
        State::Installing { device, .. } if installer.flow.backup.is_some() => {
            let percent = installer.flow.backup.unwrap_or(0).min(99);
            let stage = format!("Backing up the {}", orchard_flow::whole_word(device.model));
            installing(percent, percent as f32, false, installer.since, Some(stage)).into_any_element()
        }
        State::Installing { percent, streamed, .. } => {
            let percent = if installer.finish_hold.is_some() || *streamed { 100 } else { (*percent).min(99) };
            installer.progress.set(percent as f32);
            installing(percent, installer.progress.value(), *streamed, installer.since, None).into_any_element()
        }
        State::InstallFailed { device } => {
            let reason = installer.flow.install_problem.clone();
            install_failed(device, &installer.flow, reason.as_deref(), cx).into_any_element()
        }
        // 12.3f: a device that starts by itself where it belongs.
        State::Starting { device, .. } if orchard_flow::after_install(device.model).is_some() => {
            let line = orchard_flow::after_install(device.model).unwrap_or_default();
            starting_by_itself(crate::install_took(), installer.flow.system_ready, line, cx).into_any_element()
        }
        State::Starting { .. } => {
            let took = crate::install_took();
            // Nothing of a system with its own kernel runs yet: no sign-in to name.
            let own_kernel = installer.own_kernel();
            // (USB debugging has no sign-in to name: adb finds the device itself.)
            let ssh = (installer.ssh_chosen && !own_kernel && !installer.adb()).then(|| orchard_flow::ssh_command(&installer.username, installer.flow.ssh_name.as_deref()));
            starting(took, installer.flow.system_ready, installer.flow.whole_ipad, ssh, own_kernel, cx).into_any_element()
        }
        _ => return None,
    })
}

