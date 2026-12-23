//! The guided run from recovery mode into DFU mode (R.1i–R.5i in
//! installer-app.pen; the Apple TV's 5.15–5.22): the steps, Start in the
//! first, the lit step's countdown, Stop until the restart, and the buttons
//! (or the cable) glowing on the device.
//! The flow decides the phases (orchard_flow::recovery); this only shows them.
use crate::screens::{countdown, icon, primary, trouble};
use crate::theme::*;
use crate::Installer;
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight};
use orchard_flow::recovery::{self, Part, Phase, Run, Way};
use orchard_flow::Event;
use std::time::Instant;

/// How much the rest darkens while the run is under way (as "Guide me").
const DIM: f32 = 0.28;

/// Seconds into the run's current phase (the window's own clock: the flow
/// keeps none), started anew whenever the phase changes.
pub fn seconds_in(installer: &mut Installer, phase: &Phase) -> f32 {
    let key = std::mem::discriminant(phase);
    match installer.recovery_since {
        Some((k, at)) if k == key => at.elapsed().as_secs_f32(),
        _ => {
            installer.recovery_since = Some((key, Instant::now()));
            0.
        }
    }
}

/// The header dims with the rest while the run is under way.
pub fn dim_while_running(header: Div, run: &Run) -> Div {
    header.opacity(if run.phase.running() { DIM } else { 1. })
}

/// The note above the steps, if any: the last attempt came back in recovery
/// mode (R.5i), or why the installer couldn't reach the device.
pub fn note(run: &Run) -> Option<Div> {
    let cable = run.way() == Way::Cable;
    if run.phase == Phase::Waiting {
        let said = if cable {
            "That didn't work. Your iPad is restarting, which can take up to a minute."
        } else {
            "That didn't work. Let go of all buttons. Your iPad is restarting, which can take up to a minute."
        };
        return Some(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(AMBER)).child(orchard_flow::for_device(said)));
    }
    let Phase::Ready { again, problem } = &run.phase else { return None };
    let text = match problem {
        Some(why) => {
            let mut text = orchard_flow::for_device(why).to_owned();
            if let Some(first) = text.get(..1) {
                text = first.to_uppercase() + &text[1..];
            }
            text
        }
        None if *again && cable => orchard_flow::for_device("That didn't work. Your iPad is in recovery mode again. Click Start to try again.").to_owned(),
        None if *again => orchard_flow::for_device("That didn't work. Your iPad is in recovery mode again. Start holding as soon as step 3 lights up.").to_owned(),
        None => return None,
    };
    Some(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(c(if problem.is_some() { MUTED } else { AMBER })).child(text))
}

/// A step's words, the buttons in their colours.
fn words(parts: &[Part]) -> Vec<Div> {
    parts
        .iter()
        .map(|part| match *part {
            Part::Text(t) => div().whitespace_nowrap().child(orchard_flow::for_device(t)),
            Part::Button(b) => div().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).text_color(c(button_color(b))).child(b),
            Part::Start => div().whitespace_nowrap().child("Click Start"),
        })
        .collect()
}

/// A table of steps (R.1i, 5.16, 5.20, 5.22): `row` draws each row's end
/// (Start, the countdown or the duration) into it. `running`: the rest
/// darkens around the lit row.
fn table(rows: Vec<(Vec<Part>, Option<&'static str>)>, running: bool, lit: Option<usize>, end: impl FnMut(Div, usize, Option<&'static str>) -> Div) -> Div {
    table_of(rows, (48., 49.), running, lit, end)
}

/// [`table`] with its rows `heights` high (the first, the others).
fn table_of(rows: Vec<(Vec<Part>, Option<&'static str>)>, heights: (f32, f32), running: bool, lit: Option<usize>, mut end: impl FnMut(Div, usize, Option<&'static str>) -> Div) -> Div {
    // The column is as wide as its content: the table sets the 440 px.
    let mut table = div().w(px(440.)).flex().flex_col().border_1();
    let (mut bg, mut line) = (c(PANEL), c(PANEL_LINE));
    if running {
        bg.a *= 1. - 0.72;
        line.a *= 1. - 0.72;
    }
    table = table.bg(bg).border_color(line);
    for (i, (parts, duration)) in rows.into_iter().enumerate() {
        let is_lit = lit == Some(i);
        let mut row = div()
            .w_full()
            .h(px(if i == 0 { heights.0 } else { heights.1 }))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .flex_none()
            .pl(px(22.))
            .pr(px(18.))
            .child(div().w(px(16.)).font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(format!("{}", i + 1)))
            .child(div().flex().flex_row().items_center().text_size(px(14.)).text_color(c(TEXT)).children(words(&parts)))
            .child(div().flex_1());
        if i > 0 {
            row = row.border_t_1().border_color(line);
        }
        if running {
            row = if is_lit { row.bg(c(PANEL)) } else { row.opacity(DIM) };
        }
        table = table.child(end(row, i, duration));
    }
    table
}

/// The steps; Start in the first, the countdown on the lit one. `waits`:
/// the device is not in recovery mode yet, so Start can't be pressed.
pub fn steps(run: &Run, seconds: f32, waits: bool, cx: &mut Context<Installer>) -> Div {
    let (hold, power) = recovery::buttons(run.device.sequence);
    let running = run.phase.running();
    let lit = run.row();
    // The countdown in place of the duration: the colour of the button that
    // ends it (Power's, Home's while letting go, blue to get ready).
    let count = recovery::countdown(run, seconds).map(|(left, progress)| {
        let color = match run.phase {
            Phase::GetReady => BLUE,
            Phase::LetGo if run.way() == recovery::Way::Buttons => button_color(hold),
            _ => button_color(power),
        };
        (left, progress, color)
    });
    table(recovery::rows(run.device.sequence), running, lit, |row, i, duration| {
        match (count.filter(|_| lit == Some(i)), i, duration) {
            (Some((left, progress, color)), _, _) => row
                .child(div().font_family(MONO).text_size(px(12.)).text_color(c(SUBTITLE)).child(format!("{}", left.ceil() as u32)))
                .child(countdown(progress, c(color))),
            // Pressed, or not to be pressed yet: its shape, without a press.
            (None, 0, _) if running || waits => row.child(
                // No border: dimmed over its own fill it would stand out.
                div()
                    .px(px(12.))
                    .py(px(2.))
                    .bg(c(BLUE))
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(ON_BLUE))
                    .opacity(if waits { DIM } else { 1. })
                    .child("Start"),
            ),
            (None, 0, _) => row.child(primary("recovery-start", "Start", 12., 2., Event::Continue, cx)),
            (None, _, Some(d)) => row.child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(d)),
            _ => row,
        }
    })
}

/// 5.22: tvOS couldn't be reached, so the power cord goes out and back in,
/// the cable connected; nothing to start, the window waits for DFU mode.
pub fn power_cord_steps() -> Div {
    table(recovery::power_cord_rows(), false, None, |row, _, _| row)
}

/// 5.23: the steps into download mode (the Fire TV Stick's), a static list
/// of 44 px rows: nothing lit, nothing to start; the window waits.
pub fn download_steps(model: orchard_flow::Model) -> Div {
    table_of(recovery::download_rows(model), (44., 44.), false, None, |row, _, _| row)
}

/// "Skip recovery": into DFU mode with the buttons straight from the
/// device's own system (1.2's steps), nothing to start.
pub fn by_hand_steps(sequence: orchard_flow::Sequence) -> Div {
    table(recovery::by_hand_rows(sequence), false, None, |row, _, duration| match duration {
        Some(d) => row.child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(d)),
        None => row,
    })
}

/// Under the steps: the help link on the left, as on the other DFU screens,
/// and on the right Stop until the restart, or the Options before Start.
pub fn actions(run: &Run, options: Option<orchard_flow::rules::OptionsFor>, cx: &mut Context<Installer>) -> Div {
    let stop = run.stoppable().then(|| {
        div()
            .id("recovery-stop")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .py(px(4.))
            .cursor_pointer()
            .child(icon("square", 13., c(MUTED)))
            .child(div().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child("Stop"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.send(Event::Cancel);
                cx.notify();
            }))
    });
    div()
        .w(px(440.))
        .mt(px(-20.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(div().opacity(if run.phase.running() { DIM } else { 1. }).child(trouble(cx)))
        .children(stop)
        .children(options.filter(|_| !run.phase.running()).map(|kind| crate::screens::options_link(kind, cx)))
}

/// The note, the steps and the row under them, for a screen's column.
pub fn body(installer: &mut Installer, run: &Run, waits: bool, options: Option<orchard_flow::rules::OptionsFor>, cx: &mut Context<Installer>) -> Vec<AnyElement> {
    let seconds = seconds_in(installer, &run.phase);
    let mut out = Vec::new();
    if let Some(note) = note(run) {
        out.push(note.into_any_element());
    }
    out.push(steps(run, seconds, waits, cx).into_any_element());
    out.push(actions(run, options, cx).into_any_element());
    out
}

/// The buttons on the device: dimmed while waiting to start, both lit while
/// held, the one still held lit while letting go.
pub fn glow(run: &Run) -> Option<crate::guide::Look> {
    if matches!(run.phase, Phase::Ready { .. }) {
        return None;
    }
    let (home, power) = recovery::held(run);
    // Slots: Home, Power, Volume Up, Volume Down (guide::levels). The
    // remote's Menu and the cable take Home's (device::as_guide).
    let mut levels = [0.; 4];
    match run.device.sequence {
        orchard_flow::Sequence::VolumeDownSide | orchard_flow::Sequence::VolumeSequence => levels[3] = home,
        _ => levels[0] = home,
    }
    levels[1] = power;
    Some(crate::guide::Look { levels, fade: 1. })
}
