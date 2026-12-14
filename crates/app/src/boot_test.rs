//! Boot Test (`orchard boot-test`): one window to start a boot chain by hand,
//! a step at a time, and see what USB shows meanwhile. Every press and
//! everything that happens goes into one log, the run log; the window decides
//! nothing by itself (orchard_runtime::bench).
//!
//! As designs/boot-test.pen ("Boot Test · Tokyo Night") has it: the header
//! holds what is set before a run (the chain, the cable); three columns hold
//! the device (its state, and what can be done to it at any time), the
//! chain's steps, and what a step runs with; the log has the full width.
use crate::input::TextInput;
use crate::screens::icon;
use crate::theme::*;
use gpui::{div, prelude::*, px, size, App, Application, Bounds, ClipboardItem, Context, Div, ElementId, Entity, FontWeight, ScrollHandle, SharedString, Stateful, TitlebarOptions, Window, WindowBounds, WindowOptions};
use orchard_runtime::bench::{self, Access, Bench, Chain, Program, Ready};
use orchard_usb::{Device, Mode};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The darker ground of the header, the boxes and the log.
const DEEP: u32 = 0x16161e;
/// The outline of a control.
const EDGE: u32 = 0x3b4261;
/// The ground of the picked segment and of a pressed-on button.
const PICKED: u32 = 0x282f45;

/// How many of the log's last lines the window shows; Copy takes the file.
const SHOWN: usize = 600;

/// What the watching thread last saw, for the window to draw.
#[derive(Default, Clone)]
struct Seen {
    devices: Vec<Device>,
    /// For the device the window is on: whether this account may open it,
    /// the kernel drivers on it, and the other programs that have it open.
    access: Option<Access>,
    drivers: Vec<String>,
    programs: Vec<(u32, String)>,
}

struct BootTest {
    bench: Bench,
    seen: Arc<Mutex<Seen>>,
    /// Where the device was last seen: the port a switch acts on when
    /// nothing is listed there.
    location: Option<String>,
    cable_maker: Option<&'static str>,
    cable_plug: Option<&'static str>,
    /// The chain whose steps are listed; with Pongo, the program that loads it.
    pongo: bool,
    program: Program,
    /// gaster's timing as typed, in ms: a request's timeout, the least and
    /// the most wait before the abort.
    timing: [Entity<TextInput>; 3],
    computer: SharedString,
    scroll: ScrollHandle,
    shown: usize,
    copied_at: Option<Instant>,
}

/// Opens the window and stays until it is closed.
pub fn run() {
    orchard_runtime::session_log::start("boot-test");
    let (events, kept) = std::sync::mpsc::channel();
    // Nobody reads the executor's events here; they are taken off the channel.
    std::thread::spawn(move || for _ in kept {});
    let executor = match orchard_runtime::driver::Options::new(orchard_flow::App::Installer).executor(events) {
        Ok(executor) => executor,
        Err(e) => {
            eprintln!("boot-test: {}", e.message);
            return;
        }
    };
    let bench = Bench::start(executor);
    let computer = bench::computer();
    for line in &computer {
        bench::say("setup", line);
    }
    let computer: SharedString = computer.iter().map(|l| l.trim_start_matches("CPU: ").trim_start_matches("System: ").to_owned()).rev().collect::<Vec<_>>().join(" · ").into();

    // USB, looked at five times a second: opens nothing, sends nothing.
    let seen = Arc::new(Mutex::new(Seen::default()));
    let theirs = seen.clone();
    let steps = bench.clone();
    std::thread::spawn(move || {
        let mut watch = bench::Watch::new();
        let mut on: Option<(String, u8, Instant)> = None;
        let mut access = None;
        let mut paths: Vec<String> = Vec::new();
        let mut held: Vec<(u32, String)> = Vec::new();
        loop {
            let devices = watch.look();
            let device = devices.first();
            let key = device.map(|d| (d.location.clone(), d.address));
            if key != on.as_ref().map(|(location, address, _)| (location.clone(), *address)) {
                on = key.map(|(location, address)| (location, address, Instant::now()));
                access = device.map(|d| bench::access(&d.location));
                if let Some(d) = device.filter(|d| !paths.contains(&d.location)) {
                    paths.push(d.location.clone());
                    for line in bench::usb_path(&d.location) {
                        bench::say("setup", &line);
                    }
                }
            } else if let (Some(d), Some((_, _, since)), false) = (device, &on, steps.running()) {
                // Linux hands a new device to this account a moment after it
                // appears: said when it happens, never waited for.
                if access == Some(Access::Denied) && bench::access(&d.location) == Access::Open {
                    access = Some(Access::Open);
                    bench::say("usb", &format!("this account may open the device now · {} ms after it appeared", since.elapsed().as_millis()));
                }
            }
            let drivers = device.map(|d| bench::drivers(&d.location)).unwrap_or_default();
            // Who else has it open, said whenever that changes.
            let programs = device.map(|d| bench::programs(&d.location)).unwrap_or_default();
            if programs != held {
                for (pid, name) in programs.iter().filter(|p| !held.contains(p)) {
                    bench::say("usb", &format!("another program has the device open: {name} (pid {pid})"));
                }
                for (pid, name) in held.iter().filter(|p| !programs.contains(p)) {
                    bench::say("usb", &format!("{name} (pid {pid}) no longer has the device open"));
                }
                held = programs.clone();
            }
            *theirs.lock().expect("seen lock") = Seen { devices, access, drivers, programs };
            std::thread::sleep(Duration::from_millis(200));
        }
    });

    Application::new().with_assets(crate::assets::Assets).run(move |cx: &mut App| {
        let fonts = crate::assets::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect();
        cx.text_system().add_fonts(fonts).expect("fonts");
        crate::input::bind_keys(cx);
        cx.bind_keys([gpui::KeyBinding::new(if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" }, crate::Quit, None)]);
        cx.on_action(|_: &crate::Quit, cx| cx.quit());
        let window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(820.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("Orchard Boot Test".into()), ..Default::default() }),
            ..Default::default()
        };
        cx.open_window(window, |window, cx| {
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                true
            });
            cx.new(|cx| {
                // Redraw for what the watcher saw and the log's new lines.
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                    if this.update(cx, |_: &mut BootTest, cx| cx.notify()).is_err() {
                        break;
                    }
                })
                .detach();
                // The fields start with what the installer runs gaster with here.
                let timing = bench.timing().map(|value| {
                    cx.new(|cx| {
                        let mut field = TextInput::new(cx, "", false, Some(4)).ink(TITLE);
                        field.set_text(&value.to_string(), cx);
                        field
                    })
                });
                BootTest { timing, bench, seen, location: None, cable_maker: None, cable_plug: None, pongo: false, program: Program::Palera1n3, computer, scroll: ScrollHandle::new(), shown: 0, copied_at: None }
            })
        })
        .expect("window");
        cx.activate(true);
    });
}

fn text(content: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div().text_size(px(size)).text_color(c(color)).child(content.into())
}

/// A group's small heading.
fn caption(content: &'static str) -> Div {
    div().font_family(MONO).text_size(px(11.)).text_color(c(MUTED)).child(content)
}

/// How a button looks: outlined, the filled one a chain expects next, or
/// the red one that ends or removes something.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Plain,
    Expected,
    Danger,
}

/// A button; `enabled` off dims it and takes its click away.
fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, look: Look, enabled: bool, cx: &mut Context<BootTest>, act: impl Fn(&mut BootTest, &mut Context<BootTest>) + 'static) -> Stateful<Div> {
    let face = div().id(id).flex().flex_row().items_center().justify_center().px(px(12.)).py(px(6.)).text_size(px(13.)).border_1().child(label.into());
    let face = match (look, enabled) {
        (_, false) => face.border_color(c(PANEL_LINE)).text_color(c(MUTED)),
        (Look::Plain, true) => face.border_color(c(EDGE)).text_color(c(TEXT)).hover(|s| s.bg(c(PICKED))),
        (Look::Expected, true) => face.border_color(c(BLUE)).bg(c(BLUE)).text_color(c(ON_BLUE)).font_weight(FontWeight::SEMIBOLD).hover(|s| s.opacity(0.9)),
        (Look::Danger, true) => face.border_color(ca(0xf7768e66)).text_color(c(RED)).hover(|s| s.bg(ca(0xf7768e14))),
    };
    if !enabled {
        return face;
    }
    face.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
        act(this, cx);
        cx.notify();
    }))
}

/// One choice of a pick, to stand in a row with the others.
fn segment(id: &'static str, label: &'static str, on: bool, enabled: bool, first: bool, cx: &mut Context<BootTest>, act: impl Fn(&mut BootTest) + 'static) -> Stateful<Div> {
    // An invisible bold copy holds the width the label has when picked, so
    // picking another choice moves nothing; the label is drawn over it.
    let shown = div().absolute().inset_0().flex().items_center().justify_center().child(label);
    let shown = if on { shown.font_weight(FontWeight::SEMIBOLD) } else { shown };
    let face = div()
        .id(id)
        .relative()
        .px(px(11.))
        .py(px(5.))
        .text_size(px(13.))
        .bg(c(if on { PICKED } else { WINDOW }))
        .text_color(c(if on { BLUE } else { MUTED }))
        .border_color(c(EDGE))
        .child(div().invisible().font_weight(FontWeight::SEMIBOLD).child(label))
        .child(shown);
    let face = if first { face } else { face.border_l_1() };
    if !enabled {
        return face.opacity(0.5);
    }
    face.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
        act(this);
        cx.notify();
    }))
}

/// A pick: its heading and its choices in one outline, red while nothing is
/// picked that has to be.
fn pick(heading: &'static str, attention: bool, choices: Vec<Stateful<Div>>) -> Div {
    let choices = div().flex().flex_row().border_1().border_color(c(if attention { RED } else { EDGE })).children(choices);
    if heading.is_empty() {
        return div().child(choices);
    }
    div().flex().flex_row().items_center().gap(px(10.)).child(div().font_family(MONO).text_size(px(11.)).text_color(c(if attention { RED } else { MUTED })).child(heading)).child(choices)
}

/// A small link in the log's head: an icon and a word. The arrow's drawing
/// fills its box where the others leave a margin, so it is set smaller.
fn link(id: &'static str, symbol: &'static str, label: &'static str, enabled: bool, cx: &mut Context<BootTest>, act: impl Fn(&mut BootTest, &mut Context<BootTest>) + 'static) -> Stateful<Div> {
    let face = div().id(id).flex().flex_row().items_center().gap(px(6.)).font_family(MONO).text_size(px(12.)).text_color(c(FAINT)).child(icon(symbol, if symbol == "arrow-up-right" { 9. } else { 13. }, c(FAINT))).child(label);
    if !enabled {
        return face.opacity(0.4);
    }
    face.cursor_pointer().hover(|s| s.text_color(c(TEXT))).on_click(cx.listener(move |this, _, _, cx| {
        act(this, cx);
        cx.notify();
    }))
}

/// One line of the state box: what it is, what it says, and a button where
/// there is something to do about it.
fn state_row(key: &'static str, value: impl Into<SharedString>, bad: bool, action: Option<Stateful<Div>>, last: bool) -> Div {
    let row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(7.))
        .border_color(c(PANEL_LINE))
        .child(div().w(px(84.)).flex_none().child(text(key, 13., FAINT)))
        .child(div().flex_1().min_w(px(0.)).text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(if bad { RED } else { TITLE })).child(value.into()));
    let row = if bad { row.bg(ca(0xf7768e14)) } else { row };
    let row = if last { row } else { row.border_b_1() };
    match action {
        Some(action) => row.child(action),
        None => row,
    }
}

/// A row of the device's actions: what they act on, and the buttons.
fn action_row(key: &'static str, buttons: Vec<Stateful<Div>>) -> Div {
    div().w_full().flex().flex_row().items_center().gap(px(8.)).child(div().w(px(56.)).flex_none().child(text(key, 13., FAINT))).children(buttons.into_iter().map(|b| b.flex_1()))
}

/// A log line as the run log writes it, `[SSS.s] [source] text`: when, who
/// said it, and what.
fn log_line(line: &str) -> Div {
    let (time, rest) = line.strip_prefix('[').and_then(|l| l.split_once("] ")).unwrap_or(("", line));
    let (source, said) = rest.strip_prefix('[').and_then(|r| r.split_once("] ")).unwrap_or(("", rest));
    let alarming = said.contains("another program has the device open") || said.contains("may not open") || said.contains("error -");
    let (who, words, strong) = match source {
        "you" => (BLUE, TITLE, true),
        "ok" => (GREEN, TEXT, false),
        "failed" => (RED, RED, false),
        _ if alarming => (RED, RED, false),
        _ => (MUTED, FAINT, false),
    };
    // A program's name with its version is its first word here.
    let source = source.split(' ').next().unwrap_or_default();
    let said = div().flex_1().min_w(px(0.)).text_color(c(words)).child(SharedString::from(said.trim_start_matches("> ").to_owned()));
    // Its own height, whatever the panel's: a line that gave way to the
    // others would squeeze the top of the log out of sight.
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .gap(px(14.))
        .child(div().w(px(48.)).flex_none().text_color(c(MUTED)).child(SharedString::from(time.to_owned())))
        .child(div().w(px(72.)).flex_none().text_color(c(who)).child(SharedString::from(source.to_owned())))
        .child(if strong { said.font_weight(FontWeight::SEMIBOLD) } else { said })
}

impl BootTest {
    /// The device the window is on: the first Apple device USB lists.
    fn device(&self) -> (Option<Device>, Seen) {
        let seen = self.seen.lock().expect("seen lock").clone();
        (seen.devices.first().cloned(), seen)
    }

    /// The cable as picked, once both picks are made.
    fn cable(&self) -> Option<String> {
        Some(format!("{}, {} plug", self.cable_maker?, self.cable_plug?))
    }

    fn chain(&self) -> Chain {
        if self.pongo {
            Chain::Pongo(self.program)
        } else {
            Chain::Gaster
        }
    }

    /// gaster's timing as the fields have it; an empty field is the
    /// installer's value.
    fn typed_timing(&self, cx: &App) -> [u32; 3] {
        let mut timing = bench::orchard_timing();
        for (value, field) in timing.iter_mut().zip(&self.timing) {
            if let Ok(typed) = field.read(cx).text().parse() {
                *value = typed;
            }
        }
        timing
    }

    /// The settings a step starts under, for its line in the log.
    fn settings(&self) -> String {
        let [request, least, most] = self.bench.timing();
        format!("cable: {} · busy CPU: {} · gaster timing: requests {request} ms, abort after {least} to {most} ms", self.cable().unwrap_or_else(|| "not picked".to_owned()), if self.bench.busy_cpu() { "on" } else { "off" })
    }

    /// A change of the cable is a line of its own in the log.
    fn pick_cable(&mut self, pick: impl FnOnce(&mut BootTest)) {
        let before = self.cable();
        pick(self);
        match (before, self.cable()) {
            (None, Some(now)) => bench::say("you", &format!("> Cable in use: {now}")),
            (Some(before), Some(now)) if before != now => bench::say("you", &format!("> Cable switched: {before} → {now}")),
            _ => {}
        }
    }

    /// Runs `act` beside the steps, as what can be pressed at any time.
    fn beside(act: impl FnOnce() + Send + 'static) {
        std::thread::spawn(act);
    }
}

/// A press that does `act` to the device listed now, beside the steps.
fn on_device(device: &Option<Device>, act: fn(&Device)) -> impl Fn(&mut BootTest, &mut Context<BootTest>) + 'static {
    let device = device.clone();
    move |_, _| {
        if let Some(device) = device.clone() {
            BootTest::beside(move || act(&device));
        }
    }
}

impl Render for BootTest {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (device, seen) = self.device();
        if let Some(device) = &device {
            self.location = Some(device.location.clone());
        }
        let running = self.bench.running();
        // Nothing can be pressed before the cable is picked: every line of
        // the log then has a cable it was made with.
        let cable = self.cable().is_some();
        let free = cable && !running;
        let present = cable && device.is_some();

        // The header: what is set before a run.
        let (name, detail) = match (&device, self.bench.board()) {
            (Some(d), Some((display, board))) => (display, format!("{board} · port {}", d.location)),
            (Some(d), None) => (d.product.clone().unwrap_or_else(|| "Apple device".to_owned()), format!("{}port {}", d.identity.chip.as_deref().map(|chip| format!("chip {chip} · ")).unwrap_or_default(), d.location)),
            (None, _) => ("No Apple device on USB".to_owned(), String::new()),
        };
        let more = if seen.devices.len() > 1 { format!(" · {} Apple devices connected, this is the first", seen.devices.len()) } else { String::new() };
        let facts = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().flex().flex_row().items_center().gap(px(10.)).child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(c(TITLE)).child(SharedString::from(name))).child(div().font_family(MONO).text_size(px(12.)).text_color(c(FAINT)).child(SharedString::from(format!("{detail}{more}")))))
            .child(div().w_full().truncate().font_family(MONO).text_size(px(12.)).text_color(c(MUTED)).child(self.computer.clone()));
        let pongo = self.pongo;
        let program = self.program;
        let chain_pick = pick(
            "CHAIN",
            false,
            vec![
                segment("chain-gaster", "gaster → iBSS → m1n1", !pongo, free, true, cx, |this| {
                    if this.pongo {
                        this.pongo = false;
                        bench::say("you", &format!("> Chain: {}", this.chain().label()));
                    }
                }),
                segment("chain-pongo", "Pongo → m1n1", pongo, free, false, cx, |this| {
                    if !this.pongo {
                        this.pongo = true;
                        bench::say("you", &format!("> Chain: {}, with {}", this.chain().label(), this.program.label()));
                    }
                }),
            ],
        );
        let program_pick = pongo.then(|| {
            pick(
                "PROGRAM",
                false,
                Program::ALL
                    .into_iter()
                    .zip(["program-p3", "program-p2", "program-c012", "program-c1337"])
                    .enumerate()
                    .map(|(index, (each, id))| {
                        segment(id, each.label(), each == program, free, index == 0, cx, move |this| {
                            if this.program != each {
                                this.program = each;
                                bench::say("you", &format!("> Program: {}", each.label()));
                            }
                        })
                    })
                    .collect(),
            )
        });
        let (maker, plug) = (self.cable_maker, self.cable_plug);
        let cable_pick = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(pick(
                "CABLE IN USE",
                maker.is_none(),
                vec![
                    segment("cable-apple", "Apple", maker == Some("Apple"), !running, true, cx, |this| this.pick_cable(|this| this.cable_maker = Some("Apple"))),
                    segment("cable-other", "Other", maker == Some("other maker"), !running, false, cx, |this| this.pick_cable(|this| this.cable_maker = Some("other maker"))),
                ],
            ))
            .child(pick(
                "",
                plug.is_none(),
                vec![
                    segment("cable-a", "USB-A", plug == Some("USB-A"), !running, true, cx, |this| this.pick_cable(|this| this.cable_plug = Some("USB-A"))),
                    segment("cable-c", "USB-C", plug == Some("USB-C"), !running, false, cx, |this| this.pick_cable(|this| this.cable_plug = Some("USB-C"))),
                ],
            ));
        let header = div().w_full().flex_none().flex().flex_row().items_center().gap(px(24.)).px(px(20.)).py(px(12.)).bg(c(DEEP)).border_b_1().border_color(c(PANEL_LINE)).child(facts).child(chain_pick).child(cable_pick);

        // The device: what it is doing now, and what can be done to it at any time.
        let mode = device.as_ref().map(bench::mode_label).unwrap_or_else(|| "gone".to_owned());
        let (can_open, refused) = match seen.access {
            _ if device.is_none() => ("no device".to_owned(), false),
            Some(Access::Open) => ("yes".to_owned(), false),
            Some(Access::Denied) => ("no permission".to_owned(), true),
            Some(Access::Absent) => ("no USB node (between stages)".to_owned(), false),
            Some(Access::NotChecked) | None => ("not asked on this system".to_owned(), false),
        };
        let rule = refused.then(|| button("usb-rule", "Install USB rule", Look::Danger, cable, cx, |_, _| BootTest::beside(bench::install_usb_rule)).px(px(9.)).py(px(3.)).text_size(px(12.)));
        let drivers: Vec<String> = seen.drivers.iter().filter(|d| !(running && d.as_str() == "usbfs")).map(|d| if d == "usbfs" { "a program (usbfs)".to_owned() } else { format!("driver {d}") }).collect();
        let nobody = drivers.is_empty() && seen.programs.is_empty();
        let mut state = div().w_full().flex().flex_col().bg(c(DEEP)).border_1().border_color(c(PANEL_LINE)).child(state_row("Mode", mode, false, None, false)).child(state_row("Can open it", can_open, refused, rule, false));
        if nobody || !drivers.is_empty() {
            state = state.child(state_row("Held by", if nobody { "nothing else".to_owned() } else { drivers.join(", ") }, !nobody, None, seen.programs.is_empty()));
        }
        // Each program that has the device open, with a way to ask it to quit.
        let last = seen.programs.len().saturating_sub(1);
        for (index, (pid, name)) in seen.programs.iter().enumerate() {
            let (pid, name) = (*pid, name.clone());
            let shown = format!("{name} (pid {pid})");
            let quit = button(("quit", index), "Quit it", Look::Danger, cable, cx, move |_, _| bench::quit_program(pid, &name)).px(px(9.)).py(px(3.)).text_size(px(12.));
            state = state.child(state_row("Held by", shown, true, Some(quit), index == last));
        }
        let cache = self.bench.cache().to_owned();
        let location = self.location.clone();
        let in_dfu = cable && device.as_ref().is_some_and(|d| d.mode == Mode::Dfu);
        let to_recovery = device.clone();
        let actions = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(action_row(
                "Mode",
                vec![
                    // From iOS, and from Orchard Linux, which restarts itself into it.
                    button("go-recovery", "Go to recovery", Look::Plain, cable && device.as_ref().is_some_and(|d| matches!(d.mode, Mode::Normal | Mode::Linux)), cx, move |_, _| {
                        if let Some(device) = to_recovery.clone() {
                            let cache = cache.clone();
                            BootTest::beside(move || bench::go_to_recovery(&device, &cache));
                        }
                    }),
                    button("back-ios", "Back to iOS", Look::Plain, cable && device.as_ref().is_some_and(|d| d.mode == Mode::Recovery), cx, on_device(&device, bench::back_to_ios)),
                ],
            ))
            .child(action_row(
                "USB",
                vec![
                    button("reset-device", "Reset device", Look::Plain, present, cx, on_device(&device, bench::reset_device)),
                    button("port", if cfg!(target_os = "linux") { "Port off and on" } else { "Port off and on: Linux only" }, Look::Plain, cable && location.is_some() && cfg!(target_os = "linux"), cx, move |_, _| {
                        if let Some(location) = location.clone() {
                            BootTest::beside(move || bench::port_off_on(&location));
                        }
                    }),
                ],
            ))
            .child(action_row(
                "DFU",
                vec![
                    button("dfu-state", "Ask state", Look::Plain, in_dfu, cx, on_device(&device, bench::ask_dfu_state)),
                    button("dfu-clear", "Clear", Look::Plain, in_dfu, cx, on_device(&device, bench::dfu_clear)),
                    button("dfu-abort", "Abort", Look::Plain, in_dfu, cx, on_device(&device, bench::dfu_abort)),
                ],
            ))
            .child(action_row(
                "Replug",
                vec![
                    button("replug-device", "At the device…", Look::Plain, cable, cx, |_, _| bench::say("you", "> About to replug the cable at the device end")),
                    button("replug-computer", "At the computer…", Look::Plain, cable, cx, |_, _| bench::say("you", "> About to replug the cable at the computer end")),
                ],
            ));
        let device_column = div().w(px(380.)).flex_none().flex().flex_col().gap(px(12.)).child(caption("DEVICE")).child(state).child(actions);

        // The chain's steps, in the order it expects them. Every step can be
        // pressed whenever there is a device and no step runs.
        let now = self.bench.running_step();
        let mut next_seen = false;
        let step_rows = self
            .bench
            .steps(device.as_ref(), self.chain())
            .into_iter()
            .enumerate()
            .map(|(index, (step, ready))| {
                let expected = matches!(ready, Ready::Now) && !next_seen;
                next_seen |= matches!(ready, Ready::Now);
                let target = device.clone();
                let press = if now == Some(step) {
                    // The step that runs: its button stops it.
                    button(("step", index), "Stop", Look::Danger, true, cx, |this, _| this.bench.stop())
                } else {
                    button(("step", index), step.label(), if expected { Look::Expected } else { Look::Plain }, present && !running, cx, move |this, cx| {
                        if let Some(device) = &target {
                            // The timing as it is typed now goes with the step.
                            this.bench.set_timing(this.typed_timing(cx));
                            this.bench.run(step, device, &this.settings());
                        }
                    })
                };
                let hint = match &ready {
                    _ if now == Some(step) => div().child(text("running", 12., BLUE)),
                    Ready::Done(seconds) => div().flex().flex_row().items_center().gap(px(6.)).child(icon("check", 13., c(GREEN))).child(text(format!("done · {seconds:.1} s"), 12., GREEN)),
                    Ready::Now if expected => div().child(text("expected next", 12., TEXT)),
                    Ready::Now => div().child(text("possible now", 12., FAINT)),
                    Ready::Needs(what) => div().child(text(format!("expects: {}", what.trim_start_matches("needs ")), 12., MUTED)),
                };
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(div().w(px(16.)).flex_none().flex().justify_end().font_family(MONO).text_size(px(12.)).text_color(c(if expected { BLUE } else { MUTED })).child(SharedString::from((index + 1).to_string())))
                    .child(press.w(px(190.)).flex_none())
                    .child(hint.flex_1().min_w(px(0.)))
            })
            .collect::<Vec<_>>();
        // With Pongo, which program loads it: the first step's own choice, so it stands with the steps.
        let steps_column = div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(12.)).child(caption("STEPS")).children(program_pick).child(div().w_full().flex().flex_col().gap(px(6.)).children(step_rows));

        // What the next step runs with.
        let busy = self.bench.busy_cpu();
        let toggle = div().id("busy").w(px(34.)).h(px(20.)).flex_none().flex().flex_row().items_center().p(px(3.)).rounded(px(10.)).bg(c(if busy { BLUE } else { EDGE })).child(div().w(px(14.)).h(px(14.)).rounded(px(7.)).bg(c(TEXT)));
        let toggle = if busy { toggle.justify_end() } else { toggle };
        let toggle = if free {
            toggle.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                this.bench.set_busy_cpu(!busy);
                cx.notify();
            }))
        } else {
            toggle.opacity(0.5)
        };
        let timing_row = |index: usize, name: &'static str, last: bool| {
            let field = div().w(px(52.)).px(px(8.)).py(px(2.)).border_1().border_color(c(EDGE)).bg(c(WINDOW)).child(self.timing[index].clone());
            let row = div().w_full().flex().flex_row().items_center().gap(px(8.)).px(px(12.)).py(px(6.)).border_color(c(PANEL_LINE)).child(div().flex_1().min_w(px(0.)).child(text(name, 13., FAINT))).child(field).child(div().font_family(MONO).text_size(px(11.)).text_color(c(MUTED)).child("ms"));
            if last {
                row
            } else {
                row.border_b_1()
            }
        };
        let timing_box = div().w_full().flex().flex_col().bg(c(DEEP)).border_1().border_color(c(PANEL_LINE)).child(timing_row(0, "A USB request may take", false)).child(timing_row(1, "Shortest wait before abort", false)).child(timing_row(2, "Longest wait before abort", true));
        let changed = self.typed_timing(cx) != bench::orchard_timing();
        let reset = div().id("timing-reset").font_family(MONO).text_size(px(11.)).text_color(c(if changed && free { BLUE } else { MUTED })).child("reset");
        let reset = if changed && free {
            reset.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                // Back to what the installer runs gaster with here.
                for (field, value) in this.timing.clone().into_iter().zip(bench::orchard_timing()) {
                    field.update(cx, |field, cx| field.set_text(&value.to_string(), cx));
                }
                cx.notify();
            }))
        } else {
            reset
        };
        let busy_note = if cfg!(target_os = "linux") { "Loads the other cores while it is on; steps run on the one left" } else { "Loads the other cores while it is on" };
        let settings_column = div()
            .w(px(300.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(caption("RUN SETTINGS"))
            .child(div().w_full().flex().flex_row().items_center().gap(px(10.)).child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(3.)).child(text("Busy CPU", 14., TEXT)).child(text(busy_note, 12., FAINT))).child(toggle))
            .child(div().pt(px(6.)).child(text("Exploit timing", 14., TEXT)))
            .child(timing_box)
            .child(div().w_full().flex().flex_row().justify_end().child(reset));

        let line = || div().w(px(1.)).flex_none().bg(c(PANEL_LINE));
        let controls = div().w_full().flex_none().flex().flex_row().gap(px(24.)).px(px(20.)).py(px(18.)).child(device_column).child(line()).child(steps_column).child(line()).child(settings_column);

        // The one log, across the window. Start over clears the view: what
        // is shown begins at its line; the file keeps what came before.
        let mut lines = orchard_runtime::session_log::tail(SHOWN);
        if let Some(from) = lines.iter().rposition(|l| l.ends_with("[you] > Start over")) {
            lines.drain(..from);
        }
        if lines.len() != self.shown || lines.len() == SHOWN {
            self.shown = lines.len();
            self.scroll.scroll_to_bottom();
        }
        let saved = match orchard_runtime::session_log::path() {
            Some(path) => format!("saved as it is written · {}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => "not saved: the log file could not be opened".to_owned(),
        };
        let copied = self.copied_at.is_some_and(|at| at.elapsed() < Duration::from_millis(1500));
        let log_head = div()
            .w_full()
            .h(px(36.))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(16.))
            .px(px(20.))
            .border_b_1()
            .border_color(c(PANEL_LINE))
            .child(div().flex_1().min_w(px(0.)).flex().flex_row().items_center().gap(px(12.)).child(caption("LOG")).child(div().font_family(MONO).text_size(px(11.)).text_color(c(MUTED)).child(SharedString::from(saved))))
            .child(link("start-over", "rotate-ccw", "Start over", free, cx, |this, _| this.bench.start_over()))
            .child(link("copy", if copied { "check" } else { "copy" }, if copied { "Copied" } else { "Copy" }, true, cx, |this, cx| {
                let log = orchard_runtime::session_log::path().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
                cx.write_to_clipboard(ClipboardItem::new_string(log));
                this.copied_at = Some(Instant::now());
            }))
            .child(link("show-log", "arrow-up-right", "Show file", true, cx, |_, _| {
                // Every start of the window has a log file of its own, kept.
                if let Some(path) = orchard_runtime::session_log::path() {
                    let _ = if cfg!(target_os = "macos") { std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn() } else { std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn() };
                }
            }));
        let log = div().id("log").flex_1().min_h(px(0.)).w_full().overflow_y_scroll().track_scroll(&self.scroll).flex().flex_col().gap(px(4.)).px(px(20.)).py(px(12.)).font_family(MONO).text_size(px(12.)).children(lines.iter().map(|l| log_line(l)));
        let log_area = div().w_full().flex_1().min_h(px(140.)).flex().flex_col().bg(c(DEEP)).border_t_1().border_color(c(PANEL_LINE)).child(log_head).child(log);

        div().size_full().flex().flex_col().bg(c(WINDOW)).font_family(SANS).text_color(c(TEXT)).child(header).child(controls).child(log_area)
    }
}
