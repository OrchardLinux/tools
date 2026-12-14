//! Select (installer-app.pen's Select and Select Row): the value with a
//! chevron in a 1 px frame; it opens a menu built as the List, with the
//! check on the current value and a highlight that follows the keys and
//! the pointer. As a native select: Tab reaches it; Enter, Space, ↓ or ↑
//! open it; ↑ ↓ Home End move the highlight; Enter or Space take it; Esc
//! (the window's CloseDialog) and a click outside close it; Tab closes it
//! and moves on. It is as wide as its longest choice, so choosing another
//! never resizes it, and the menu is at least as wide as it.
use crate::one_app::{content_height, reveal_in, scrollbar, visible_height, INSET, ROW, ROW_GAP};
use crate::screens::{icon, icon_turned};
use crate::theme::*;
use crate::Installer;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, MouseButton, SharedString};
use std::rc::Rc;
use std::time::Instant;

/// The open menu: which Select, and the row highlighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Open {
    pub id: &'static str,
    pub highlight: usize,
}

type Pick = Rc<dyn Fn(&mut Installer, usize)>;

/// What a menu row needs beside its text more than the Select does: the
/// inset and padding before the check, the check and its gap, the padding
/// and inset after (4 + 12 + 14 + 10 + 12 + 4), less the Select's own
/// padding, chevron and gap (10 + 8 + 14 + 10).
const MENU_EXTRA: f32 = 56. - 42.;

impl Installer {
    fn open_select(&mut self, id: &'static str, highlight: usize, count: usize) {
        self.select_open = Some(Open { id, highlight });
        reveal_in(&self.select_scroll, highlight, count);
    }

    /// Closes the open menu, if any; whether one was open.
    pub(crate) fn close_select(&mut self) -> bool {
        let was = self.select_open.take().is_some();
        if was {
            self.select_closed_at = Some(Instant::now());
        }
        was
    }
}

/// A Select of `labels` with `selected` current; `pick` takes the chosen
/// one (it runs once the menu has closed).
pub fn select(
    id: &'static str,
    labels: Vec<SharedString>,
    selected: usize,
    enabled: bool,
    pick: impl Fn(&mut Installer, usize) + 'static,
    installer: &Installer,
    cx: &mut Context<Installer>,
) -> AnyElement {
    select_some(id, labels, Vec::new(), selected, enabled, pick, installer, cx)
}

/// A Select whose choices with a tag in `off` (`64-bit only`) are shown
/// muted, with their tag, and can't be taken.
#[allow(clippy::too_many_arguments)]
pub fn select_some(
    id: &'static str,
    labels: Vec<SharedString>,
    off: Vec<Option<SharedString>>,
    selected: usize,
    enabled: bool,
    pick: impl Fn(&mut Installer, usize) + 'static,
    installer: &Installer,
    cx: &mut Context<Installer>,
) -> AnyElement {
    let tag_of = |i: usize| off.get(i).cloned().flatten();
    let tags: Vec<Option<SharedString>> = (0..labels.len()).map(tag_of).collect();
    let is_off = Rc::new({
        let tags = tags.clone();
        move |i: usize| tags.get(i).is_some_and(Option::is_some)
    });
    let pick: Pick = Rc::new(pick);
    let count = labels.len();
    let open = installer.select_open.filter(|o| o.id == id).map(|o| o.highlight);
    // The current value, with every choice beside it at no height: the
    // Select is as wide as its widest choice in the menu, where the check
    // and the menu's inset take MENU_EXTRA more than the Select gives.
    let mut value = div().flex().flex_col().child(div().child(labels.get(selected).cloned().unwrap_or_default()));
    for (label, tag) in labels.iter().zip(&tags) {
        // A tagged choice is as wide as its name and its tag in the menu.
        let shown: SharedString = match tag {
            Some(tag) => format!("{label}   {tag}").into(),
            None => label.clone(),
        };
        value = value.child(div().h(px(0.)).overflow_hidden().whitespace_nowrap().pl(px(MENU_EXTRA)).child(shown));
    }
    let mut trigger = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(10.))
        .py(px(6.))
        .border_1()
        .border_color(c(if open.is_some() { BLUE } else { 0x3b4261 }))
        .text_size(px(14.))
        // 6 + 18 + 6 and the frame: 32 px, the Setting Row's height.
        .line_height(px(18.))
        .text_color(c(TEXT))
        .whitespace_nowrap()
        .child(value)
        .child(icon_turned("chevron-right", 14., c(FAINT), 0.25));
    if !enabled {
        return trigger.into_any_element();
    }
    trigger = trigger.cursor_pointer();
    trigger = if crate::keyboard() { trigger.focus(|s| s.border_color(c(BLUE))) } else { trigger };
    trigger = if crate::focusable_now() {
        if crate::in_dialog() { trigger.tab_index(1) } else { trigger.tab_index(0) }
    } else {
        trigger.tab_index(0).tab_stop(false)
    };
    let on_key = pick.clone();
    let key_off = is_off.clone();
    trigger = trigger
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            // The click that just closed it (outside the menu) doesn't open it again.
            let just_closed = this.select_closed_at.is_some_and(|t| t.elapsed().as_millis() < 300);
            if this.select_open.is_some_and(|o| o.id == id) {
                this.close_select();
            } else if !just_closed {
                this.open_select(id, selected, count);
            }
            cx.notify();
        }))
        .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
            let open = this.select_open.filter(|o| o.id == id).map(|o| o.highlight);
            let last = count.saturating_sub(1);
            match (open, e.keystroke.key.as_str()) {
                (None, "enter" | "space" | "down" | "up") => this.open_select(id, selected, count),
                (Some(h), "down") => this.open_select(id, (h + 1).min(last), count),
                (Some(h), "up") => this.open_select(id, h.saturating_sub(1), count),
                (Some(_), "home") => this.open_select(id, 0, count),
                (Some(_), "end") => this.open_select(id, last, count),
                (Some(h), "enter" | "space") if key_off(h) => return,
                (Some(h), "enter" | "space") => {
                    this.close_select();
                    on_key(this, h);
                }
                // Tab moves on as always; the menu closes on the way.
                (Some(_), "tab") => {
                    this.close_select();
                    cx.notify();
                    return;
                }
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
        }));
    let mut wrapper = div().relative().child(trigger);
    if let Some(highlight) = open {
        let content = content_height(count);
        let room = visible_height();
        let scrolls = content > room;
        let mut rows = div().id((id, usize::MAX)).w_full().py(px(INSET)).flex().flex_col().gap(px(ROW_GAP));
        if scrolls {
            rows = rows.h(px(room)).overflow_y_scroll().track_scroll(&installer.select_scroll).on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()));
        }
        for (i, label) in labels.into_iter().enumerate() {
            let current = i == selected;
            let off = is_off(i);
            let check = if current { icon("check", 14., c(BLUE)) } else { div().w(px(14.)).h(px(14.)) };
            let mut row = div()
                .id((id, i))
                .w_full()
                .h(px(ROW))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .px(px(12.))
                .text_size(px(14.))
                .whitespace_nowrap()
                .child(check.flex_none())
                .child(div().flex_1().min_w(px(0.)).truncate().child(label));
            if let Some(tag) = tags[i].clone() {
                row = row.child(div().flex_none().child(tag));
            }
            row = match (current, off) {
                (_, true) => row.text_color(c(MUTED)),
                (true, false) => row.text_color(c(BLUE)).font_weight(FontWeight::SEMIBOLD),
                (false, false) => row.text_color(c(TEXT)),
            };
            if !off {
                row = row.cursor_pointer();
            }
            if i == highlight {
                row = row.bg(ca(0x7aa2f726));
            }
            let chosen = pick.clone();
            row = row
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.select_open.is_some_and(|o| o.id == id && o.highlight != i) {
                        this.select_open = Some(Open { id, highlight: i });
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if off {
                        return;
                    }
                    this.close_select();
                    chosen(this, i);
                    cx.notify();
                }));
            rows = rows.child(row);
        }
        // Under the Select and exactly as wide: every row and its highlight
        // span it, and the scrollbar floats over the rows.
        let mut menu = div()
            .absolute()
            .top(px(36.))
            .left(px(0.))
            .w(gpui::relative(1.))
            .px(px(INSET))
            .bg(c(0x16161e))
            .border_1()
            .border_color(c(0x3b4261))
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.close_select() {
                    cx.notify();
                }
            }))
            .child(rows);
        if scrolls {
            menu = menu.child(scrollbar(&installer.select_scroll, content, room));
        }
        wrapper = wrapper.child(gpui::deferred(menu).with_priority(3));
    }
    wrapper.into_any_element()
}
