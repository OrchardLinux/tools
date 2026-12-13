//! Boot Test (`orchard boot-test`): one plain window to start a boot chain
//! by hand, a step at a time, and see what USB shows meanwhile. Every press
//! and everything that happens goes into one log, the run log; the window
//! decides nothing by itself (orchard_runtime::bench). Not the installer's
//! look on purpose: a tool to find out what a setup does.
use crate::theme::{c, MONO, SANS};
use gpui::{div, prelude::*, px, size, App, Application, Bounds, ClipboardItem, Context, Div, ScrollHandle, SharedString, Stateful, TitlebarOptions, Window, WindowBounds, WindowOptions};
use orchard_runtime::bench::{self, Access, Bench, Chain, Program, Ready};
use orchard_usb::{Device, Mode};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PAPER: u32 = 0xffffff;
const BAR: u32 = 0xe4e4e4;
const INK: u32 = 0x000000;
const GREY: u32 = 0x666666;
const FAINT: u32 = 0xa0a0a0;
const EDGE: u32 = 0x808080;
const SOFT_EDGE: u32 = 0xd0d0d0;
const BUTTON: u32 = 0xf4f4f4;
const BAD: u32 = 0xb00000;
const BAD_PAPER: u32 = 0xfdecec;
const GOOD: u32 = 0x006600;
const WARN: u32 = 0x9a5b00;

/// How many of the log's last lines the window shows; Copy log takes all.
const SHOWN: usize = 500;

/// What the watching thread last saw, for the window to draw.
#[derive(Default, Clone)]
struct Seen {
    devices: Vec<Device>,
    /// For the device the window is on: whether this account may open it,
    /// and the kernel drivers on it.
    access: Option<Access>,
    drivers: Vec<String>,
    /// Other programs that have it open (macOS), with their process numbers.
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
    /// gaster's timing as typed: a request's timeout, the least and the most
    /// wait before the abort, in ms. An empty field is gaster's own value.
    timing: [gpui::Entity<crate::input::TextInput>; 3],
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
    let computer: SharedString = computer.iter().skip(1).cloned().collect::<Vec<_>>().join(" · ").into();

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
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(980.), px(800.)), cx))),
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
                let timing = ["5", "0", "5"].map(|own| cx.new(|cx| crate::input::TextInput::new(cx, own, false, Some(4)).ink(INK)));
                BootTest { timing, bench, seen, location: None, cable_maker: None, cable_plug: None, pongo: false, program: Program::Palera1n3, computer, scroll: ScrollHandle::new(), shown: 0, copied_at: None }
            })
        })
        .expect("window");
        cx.activate(true);
    });
}

fn label(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div().text_size(px(size)).text_color(c(color)).child(text.into())
}

fn caption(text: &'static str) -> Div {
    label(text, 12., GREY).pt(px(6.))
}

/// A plain button; `enabled` off greys it and takes its click away.
fn button(id: impl Into<gpui::ElementId>, text: impl Into<SharedString>, enabled: bool, strong: bool, cx: &mut Context<BootTest>, act: impl Fn(&mut BootTest, &mut Context<BootTest>) + 'static) -> Stateful<Div> {
    let face = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .px(px(10.))
        .py(px(5.))
        .bg(c(if enabled { BUTTON } else { 0xfafafa }))
        .border_color(c(if enabled { EDGE } else { SOFT_EDGE }))
        .text_size(px(13.))
        .text_color(c(if enabled { INK } else { FAINT }))
        .child(text.into());
    let face = if strong && enabled { face.border_2().font_weight(gpui::FontWeight::BOLD) } else { face.border_1() };
    if !enabled {
        return face;
    }
    face.cursor_pointer().hover(|s| s.bg(c(0xe8e8e8))).on_click(cx.listener(move |this, _, _, cx| {
        act(this, cx);
        cx.notify();
    }))
}

/// A pick of two: the chosen one has the dot.
fn radio(id: &'static str, text: &'static str, chosen: bool, cx: &mut Context<BootTest>, act: impl Fn(&mut BootTest) + 'static) -> Stateful<Div> {
    let dot = div().w(px(12.)).h(px(12.)).rounded(px(6.)).border_1().border_color(c(INK)).flex().items_center().justify_center().child(div().w(px(6.)).h(px(6.)).rounded(px(3.)).bg(c(if chosen { INK } else { PAPER })));
    div().id(id).flex().flex_row().items_center().gap(px(5.)).cursor_pointer().child(dot).child(label(text, 13., INK)).on_click(cx.listener(move |this, _, _, cx| {
        let before = this.cable();
        act(this);
        // The cable is a setting of every step after it: a change is a line of its own.
        match (before, this.cable()) {
            (None, Some(now)) => bench::say("you", &format!("> Cable in use: {now}")),
            (Some(before), Some(now)) if before != now => bench::say("you", &format!("> Cable switched: {before} → {now}")),
            _ => {}
        }
        cx.notify();
    }))
}

/// One row of a box: what it is, what it says, and a button where there is
/// something to do about it.
fn state_row(key: &'static str, value: impl Into<SharedString>, bad: bool, action: Option<Stateful<Div>>) -> Div {
    let row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(5.))
        .bg(c(if bad { BAD_PAPER } else { PAPER }))
        .child(div().w(px(70.)).flex_none().child(label(key, 12., GREY)))
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).font_weight(gpui::FontWeight::BOLD).text_color(c(if bad { BAD } else { INK })).child(value.into()));
    match action {
        Some(action) => row.child(action),
        None => row,
    }
}

fn boxed() -> Div {
    div().w_full().flex().flex_col().border_1().border_color(c(EDGE))
}

/// A log line as the run log writes it, `[SSS.s] [source] text`, drawn by
/// who said it.
fn log_line(line: &str) -> Div {
    let (time, rest) = line.strip_prefix('[').and_then(|l| l.split_once("] ")).unwrap_or(("", line));
    let (source, text) = rest.strip_prefix('[').and_then(|r| r.split_once("] ")).unwrap_or(("", rest));
    let (color, strong) = match source {
        "you" => (INK, true),
        "failed" => (BAD, false),
        "ok" => (GOOD, false),
        "note" => (WARN, false),
        _ if text.contains("error") || text.contains("no permission") => (BAD, false),
        _ => (0x333333, false),
    };
    let said = match source {
        "" | "you" | "ok" | "failed" | "usb" | "bench" => text.to_owned(),
        other => format!("{other}: {text}"),
    };
    let said = div().flex_1().min_w(px(0.)).text_color(c(color)).child(SharedString::from(said));
    // Its own height, whatever the panel's: a line that gave way to the
    // others would squeeze the top of the log out of sight.
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .gap(px(12.))
        .child(div().w(px(64.)).flex_none().text_color(c(0x888888)).child(SharedString::from(time.to_owned())))
        .child(if strong { said.font_weight(gpui::FontWeight::BOLD) } else { said })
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

    /// gaster's timing as the fields have it: what is typed, else gaster's own.
    fn typed_timing(&self, cx: &App) -> [u32; 3] {
        let mut timing = bench::GASTER_TIMING;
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

    /// Runs `act` beside the steps, as what can be pressed at any time.
    fn beside(act: impl FnOnce() + Send + 'static) {
        std::thread::spawn(act);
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

        // The device and the computer, and the one thing nobody can read.
        let device_line = match &device {
            Some(d) => format!("{} at port {}{}", d.product.clone().unwrap_or_else(|| "Apple device".to_owned()), d.location, if seen.devices.len() > 1 { format!(" · {} Apple devices connected, this is the first", seen.devices.len()) } else { String::new() }),
            None => "No Apple device on USB".to_owned(),
        };
        let (maker, plug) = (self.cable_maker, self.cable_plug);
        let cable_line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(16.))
            .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::BOLD).text_color(c(if cable { INK } else { BAD })).child("Cable in use:"))
            .child(radio("cable-apple", "Apple", maker == Some("Apple"), cx, |this| this.cable_maker = Some("Apple")))
            .child(radio("cable-other", "Other maker", maker == Some("other maker"), cx, |this| this.cable_maker = Some("other maker")))
            .child(div().w(px(1.)).h(px(14.)).bg(c(SOFT_EDGE)))
            .child(radio("cable-a", "USB-A plug", plug == Some("USB-A"), cx, |this| this.cable_plug = Some("USB-A")))
            .child(radio("cable-c", "USB-C plug", plug == Some("USB-C"), cx, |this| this.cable_plug = Some("USB-C")));
        let top = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(c(SOFT_EDGE))
            .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::BOLD).text_color(c(INK)).child(SharedString::from(device_line)))
            .child(label(self.computer.clone(), 12., GREY))
            .child(cable_line);

        // The one log.
        // Start over clears the view: what is shown begins at its line. The
        // file keeps everything from before it.
        let mut lines = orchard_runtime::session_log::tail(SHOWN);
        if let Some(from) = lines.iter().rposition(|l| l.ends_with("[you] > Start over")) {
            lines.drain(..from);
        }
        if lines.len() != self.shown || lines.len() == SHOWN {
            self.shown = lines.len();
            self.scroll.scroll_to_bottom();
        }
        let log = div()
            .id("log")
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(8.))
            .border_1()
            .border_color(c(EDGE))
            .font_family(MONO)
            .text_size(px(12.))
            .children(lines.iter().map(|l| log_line(l)));
        let copied = self.copied_at.is_some_and(|at| at.elapsed() < Duration::from_millis(1500));
        let log_column = div().flex_1().min_w(px(0.)).h_full().flex().flex_col().gap(px(6.)).child(label("Live log", 12., GREY)).child(log);

        // The device right now.
        let mode = device.as_ref().map(bench::mode_label).unwrap_or_else(|| "gone".to_owned());
        // From iOS, and from Orchard Linux, which restarts itself into it.
        let in_ios = device.as_ref().is_some_and(|d| matches!(d.mode, Mode::Normal | Mode::Linux));
        let cache = self.bench.cache().to_owned();
        let in_recovery = device.as_ref().is_some_and(|d| d.mode == Mode::Recovery);
        let to_recovery = device.clone();
        let to_ios = device.clone();
        let mode_buttons = div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(6.))
            .child(button("go-recovery", "Go to recovery", cable && in_ios, false, cx, move |_, _| {
                if let Some(device) = to_recovery.clone() {
                    let cache = cache.clone();
                    BootTest::beside(move || bench::go_to_recovery(&device, &cache));
                }
            }).flex_1())
            .child(button("back-ios", "Back to iOS", cable && in_recovery, false, cx, move |_, _| {
                if let Some(device) = to_ios.clone() {
                    BootTest::beside(move || bench::back_to_ios(&device));
                }
            }).flex_1());

        // This computer and the device: nothing here is done by itself.
        let (can_open, refused) = match seen.access {
            _ if device.is_none() => ("no device".to_owned(), false),
            Some(Access::Open) => ("yes".to_owned(), false),
            Some(Access::Denied) => ("no permission".to_owned(), true),
            Some(Access::Absent) => ("no USB node (between stages)".to_owned(), false),
            Some(Access::NotChecked) | None => ("not asked on this system; a refused open shows in the log".to_owned(), false),
        };
        let rule = refused.then(|| button("usb-rule", "Install USB rule (admin)", cable, false, cx, |_, _| BootTest::beside(bench::install_usb_rule)));
        let others: Vec<String> = seen.drivers.iter().filter(|d| !(running && d.as_str() == "usbfs")).map(|d| if d == "usbfs" { "a program (usbfs)".to_owned() } else { format!("driver {d}") }).collect();
        let computer_box = boxed()
            .child(state_row("Can open it", can_open, refused, rule))
            .child(div().w_full().h(px(1.)).bg(c(0xe0e0e0)))
            .child(state_row("Also on it", if others.is_empty() && seen.programs.is_empty() { "nothing else seen".to_owned() } else if others.is_empty() { format!("{} other program{}", seen.programs.len(), if seen.programs.len() == 1 { "" } else { "s" }) } else { others.join(", ") }, !others.is_empty() || !seen.programs.is_empty(), None))
            // Each program that has the device open, with a way to ask it to quit.
            .children(seen.programs.iter().enumerate().map(|(index, (pid, name))| {
                let (pid, name) = (*pid, name.clone());
                let shown = format!("{name} (pid {pid})");
                state_row("has it open", shown, true, Some(button(("quit", index), "Quit it", cable, false, cx, move |_, _| bench::quit_program(pid, &name))))
            }));

        // The chain's steps: only what the device's state allows can be pressed.
        let chain = self.chain();
        let steps = self.bench.steps(device.as_ref(), chain);
        // The chain, and for Pongo the program: a pick, greyed like the rest
        // until the cable is picked and while a step runs.
        let pick = cable && !running;
        let picks = |rows: Vec<Stateful<Div>>| div().w_full().flex().flex_row().flex_wrap().items_center().gap_x(px(14.)).gap_y(px(4.)).opacity(if pick { 1. } else { 0.45 }).children(rows);
        let chain_picks = picks(vec![
            radio("chain-gaster", "gaster → iBSS → m1n1", !self.pongo, cx, move |this| {
                if pick && this.pongo {
                    this.pongo = false;
                    bench::say("you", &format!("> Chain: {}", this.chain().label()));
                }
            }),
            radio("chain-pongo", "Pongo → m1n1", self.pongo, cx, move |this| {
                if pick && !this.pongo {
                    this.pongo = true;
                    bench::say("you", &format!("> Chain: {}, with {}", this.chain().label(), this.program.label()));
                }
            }),
        ]);
        let program = self.program;
        let program_picks = self.pongo.then(|| {
            picks(
                Program::ALL
                    .into_iter()
                    .zip(["program-p3", "program-p2", "program-c012", "program-c1337"])
                    .map(|(each, id)| {
                        radio(id, each.label(), each == program, cx, move |this| {
                            if pick && this.program != each {
                                this.program = each;
                                bench::say("you", &format!("> Program: {}", each.label()));
                            }
                        })
                    })
                    .collect(),
            )
        });
        let now = self.bench.running_step();
        let mut next_seen = false;
        let step_rows = steps.into_iter().enumerate().map(|(index, (step, ready))| {
            let ready = match ready {
                Ready::Now if device.is_none() => Ready::Needs("needs a device"),
                Ready::Now if !cable => Ready::Needs("pick the cable in use first"),
                other => other,
            };
            // Every step can be pressed whenever there is a device and no
            // step runs: the order is what the chain expects, not a lock. The
            // one it expects next is bold; the others say what they expect.
            let free = cable && device.is_some() && !running;
            let (expected, info, color) = match &ready {
                Ready::Now => (true, "expected next".to_owned(), GREY),
                Ready::Done(seconds) => (false, format!("done · {seconds:.1} s · can be pressed again"), GOOD),
                Ready::Needs(what) if free => (false, format!("not expected now: {what}"), GREY),
                Ready::Needs(what) => (false, (*what).to_owned(), FAINT),
            };
            let enabled = free;
            let strong = expected && enabled && !next_seen;
            next_seen |= expected;
            let target = device.clone();
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(14.)).flex_none().child(label((index + 1).to_string(), 13., if enabled || matches!(ready, Ready::Done(_)) { INK } else { FAINT })))
                .child(if now == Some(step) {
                    // The step that runs: its button stops it.
                    button(("step", index), "Stop", true, true, cx, |this, _| this.bench.stop()).w(px(160.)).flex_none()
                } else {
                    button(("step", index), step.label(), enabled, strong, cx, move |this, cx| {
                        if let Some(device) = &target {
                            // The timing as it is typed now goes with the step.
                            this.bench.set_timing(this.typed_timing(cx));
                            this.bench.run(step, device, &this.settings());
                        }
                    })
                    .w(px(160.))
                    .flex_none()
                })
                .child(div().flex_1().min_w(px(0.)).child(if now == Some(step) { label(format!("{} runs", step.label()), 11., INK) } else { label(info, 11., color) }))
        }).collect::<Vec<_>>();

        // At any time: each press is its own line in the log.
        let location = self.location.clone();
        let at = device.clone();
        let asked = device.clone();
        let aborted = device.clone();
        let busy = self.bench.busy_cpu();
        // gaster's three timing values, typed: an empty field is gaster's own,
        // which it shows greyed. They take effect with the next step, whose
        // line in the log names them; typing is not logged.
        let change = cable && !running;
        let changed = self.timing.iter().any(|field| !field.read(cx).text().is_empty());
        let timing_row = |index: usize, name: &'static str, last: bool| {
            let field = div().w(px(56.)).px(px(6.)).py(px(2.)).border_1().border_color(c(EDGE)).bg(c(PAPER)).child(self.timing[index].clone());
            let row = div().w_full().flex().flex_row().items_center().gap(px(6.)).px(px(8.)).py(px(5.)).child(div().flex_1().min_w(px(0.)).child(label(name, 13., INK))).child(field).child(label("ms", 13., GREY));
            if last {
                row
            } else {
                row.border_b_1().border_color(c(0xe0e0e0))
            }
        };
        let timing_box = boxed().child(timing_row(0, "A USB request may take", false)).child(timing_row(1, "Shortest wait before the abort", false)).child(timing_row(2, "Longest wait before the abort", true));
        let pair = |a: Stateful<Div>, b: Stateful<Div>| div().w_full().flex().flex_row().gap(px(6.)).child(a.flex_1()).child(b.flex_1());
        let any_time = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(pair(
                button("reset-device", "Reset device (USB)", cable && device.is_some(), false, cx, move |_, _| {
                    if let Some(device) = at.clone() {
                        BootTest::beside(move || bench::reset_device(&device));
                    }
                }),
                button("port", if cfg!(target_os = "linux") { "Port off and on" } else { "Port off and on (Linux)" }, cable && location.is_some(), false, cx, move |_, _| {
                    if let Some(location) = location.clone() {
                        BootTest::beside(move || bench::port_off_on(&location));
                    }
                }),
            ))
            .child(pair(
                button("replug-device", "Replug at the device…", cable, false, cx, |_, _| bench::say("you", "> About to replug the cable at the device end")),
                button("replug-computer", "Replug at computer…", cable, false, cx, |_, _| bench::say("you", "> About to replug the cable at the computer end")),
            ))
            .child(pair(
                button("dfu-state", "Ask DFU state", cable && device.is_some(), false, cx, move |_, _| {
                    if let Some(device) = asked.clone() {
                        BootTest::beside(move || bench::ask_dfu_state(&device));
                    }
                }),
                button("dfu-abort", "DFU abort", cable && device.is_some(), false, cx, move |_, _| {
                    if let Some(device) = aborted.clone() {
                        BootTest::beside(move || bench::dfu_abort(&device));
                    }
                }),
            ))
            .child(pair(
                button("busy", if busy { "Busy CPU: on" } else { "Busy CPU: off" }, cable && !running, false, cx, move |this, _| this.bench.set_busy_cpu(!busy)),
                button("start-over", "Start over", cable && !running, false, cx, |this, _| this.bench.start_over()),
            ));

        let controls = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label("Device right now", 12., GREY))
            .child(boxed().child(state_row("Mode", mode, false, None)))
            .child(mode_buttons)
            .child(caption("This computer (everything runs as this account)"))
            .child(computer_box)
            .child(caption("Chain"))
            .child(chain_picks)
            .children(program_picks)
            .child(caption("Steps, in order"))
            .children(step_rows)
            .child(caption("At any time (goes into the log)"))
            .child(any_time)
            .child(caption(if changed { "Exploit timing (typed; empty = gaster's own)" } else { "Exploit timing (gaster's own; type to change)" }))
            .child(timing_box)
            .children(changed.then(|| {
                button("timing-own", "Back to gaster's own: 5 ms, 0 ms, 5 ms", change, false, cx, |this, cx| {
                    for field in this.timing.clone() {
                        field.update(cx, |field, cx| field.clear(cx));
                    }
                    this.bench.set_timing(bench::GASTER_TIMING);
                })
            }))
            .child(div().h(px(6.)))
            .child(button("show-log", "Show the log file (and earlier ones)", true, false, cx, |_, _| {
                // Every start of the window has a log file of its own, kept.
                if let Some(path) = orchard_runtime::session_log::path() {
                    let _ = if cfg!(target_os = "macos") { std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn() } else { std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn() };
                }
            }))
            .child(button("copy", if copied { "Copied" } else { "Copy log" }, true, false, cx, |this, cx| {
                let log = orchard_runtime::session_log::path().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
                cx.write_to_clipboard(ClipboardItem::new_string(log));
                this.copied_at = Some(Instant::now());
            }));

        let status = match (&device, running) {
            (Some(d), true) => format!("A step is running · device: {} at {}", bench::mode_label(d), d.location),
            (Some(d), false) => format!("Device: {} at {}", bench::mode_label(d), d.location),
            (None, _) => "Device: gone".to_owned(),
        };
        // The log is a file from the first line on; nothing has to be saved by hand.
        let saved = match orchard_runtime::session_log::path() {
            Some(path) => format!("Saved as it is written: {}", path.display()),
            None => "The log could not be opened as a file: Copy log is all there is".to_owned(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(PAPER))
            .font_family(SANS)
            .text_color(c(INK))
            .child(top)
            .child(div().flex_1().min_h(px(0.)).w_full().flex().flex_row().gap(px(12.)).p(px(12.)).child(log_column).child(div().id("controls").w(px(330.)).flex_none().h_full().overflow_y_scroll().pr(px(8.)).child(controls)))
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .gap(px(16.))
                    .px(px(10.))
                    .py(px(4.))
                    .bg(c(BAR))
                    .border_t_1()
                    .border_color(c(SOFT_EDGE))
                    .child(label(status, 12., INK))
                    .child(label(saved, 12., GREY)),
            )
    }
}
