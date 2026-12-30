//! The loop itself, fed by hand: the flows a driver would send, and what
//! the run makes of them.
use super::super::prompts::tests::asked;
use super::super::term::Input;
use super::tests::ONE;
use super::*;
use orchard_flow::{App, Helper, Link, State, UsbMode};

/// What the loop is given besides its flows.
#[derive(Default)]
struct Fed {
    /// Each flow, and the seconds after the one before it.
    flows: Vec<(f32, Flow)>,
    /// Ctrl-C presses, and the seconds into the run.
    presses: Vec<(f32, usize)>,
    /// Keys, and the seconds into the run.
    keys: Vec<(f32, &'static str)>,
    /// The driver ends behind its last flow.
    hangs_up: bool,
}

fn program(ends: flow_view::EndsAt) -> Program {
    Program { app: App::Installer, answers: flow_view::Answers::default(), ends, demo: false, ready: 0 }
}

/// How the run ended, what it sent, and how long it took.
fn run_with(program: &Program, fed: Fed) -> (Ended, Vec<Event>, Duration) {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    PRESSES.store(0, Ordering::SeqCst);
    let (ui, _written, input): (Ui, _, Input) = asked();
    let (events, sent) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let (over, ended) = std::sync::mpsc::channel::<()>();
    let (flows, presses, keys, hangs_up) = (fed.flows, fed.presses, fed.keys, fed.hangs_up);
    let presser = std::thread::spawn(move || {
        let since = Instant::now();
        for (at, count) in presses {
            std::thread::sleep(Duration::from_secs_f32(at).saturating_sub(since.elapsed()));
            PRESSES.store(count, Ordering::SeqCst);
        }
    });
    let typist = std::thread::spawn(move || {
        let since = Instant::now();
        for (at, key) in keys {
            std::thread::sleep(Duration::from_secs_f32(at).saturating_sub(since.elapsed()));
            input.give(key.as_bytes());
        }
    });
    let feeder = std::thread::spawn(move || {
        for (after, flow) in flows {
            std::thread::sleep(Duration::from_secs_f32(after));
            let _ = tx.send(flow);
        }
        // A driver that stays is there until the run is over.
        if !hangs_up {
            let _ = ended.recv_timeout(Duration::from_secs(30));
        }
    });
    let mut run = Loop {
        ui: &ui,
        program,
        events,
        flows: &rx,
        quit: Arc::new(AtomicBool::new(program.ends != flow_view::EndsAt::Room)),
        flow: Flow::new(),
        local: Local::default(),
        said: HashSet::new(),
        noticed: HashSet::new(),
        sent: None,
        clock: (None, Instant::now()),
        began: HashMap::new(),
        waits: None,
        wait: None,
        warned: false,
        ending: None,
        clash: None,
        since: (String::new(), Instant::now()),
        answered: None,
    };
    let since = Instant::now();
    let ended = run.run();
    let took = since.elapsed();
    drop(over);
    for thread in [presser, typist, feeder] {
        thread.join().unwrap();
    }
    PRESSES.store(0, Ordering::SeqCst);
    (ended, sent.try_iter().collect(), took)
}

fn started() -> Flow {
    let mut flow = Flow::new();
    flow.options.wait_for_start = true;
    flow.system_chosen = true;
    flow.release = Some(orchard_flow::ReleaseInfo { name: "Omarchy A".into(), ..Default::default() });
    flow
}

/// The ramdisk's resize under way.
fn resizing() -> Flow {
    let mut device = orchard_runtime::demo::the_ipad();
    device.os = orchard_flow::OsVersion::Exact(orchard_flow::Version(16, 5, 0));
    device.routes.access.insert(0, orchard_flow::Access { named: false, helper: Helper::Ramdisk, versions: vec![(orchard_flow::Version(12, 0, 0), None)] });
    let mut flow = started();
    flow.options.helper = Some(Helper::Ramdisk);
    flow.at = Some((device.id.clone(), UsbMode::Normal));
    flow.state = State::Splitting { device, omarchy_gb: 32, link: Link::Up, reopened: false, progress: None };
    assert_eq!(flow.helper(), Some(Helper::Ramdisk));
    flow
}

/// Ctrl-C twice during the ramdisk's resize: the cancel is asked of the
/// device once, and the run ends as the flow says it went, also where
/// that takes longer than a moment. Here: the device wasn't found.
#[test]
fn a_cancel_that_wasnt_taken_says_so() {
    let step = |flow, event| orchard_flow::step(App::Installer, flow, event).0;
    let cancelling = step(resizing(), Event::CancelSplit);
    assert!(cancelling.split_cancelling);
    let lost = step(cancelling.clone(), Event::SplitCancelFailed(orchard_flow::SPLIT_CANCEL_LOST.into()));
    // Further presses while it is cancelled change nothing.
    let fed = Fed { flows: vec![(0., resizing()), (0.6, cancelling), (11., lost)], presses: vec![(0.3, 2), (1.5, 2)], ..Default::default() };
    let (ended, sent, took) = run_with(&program(Default::default()), fed);
    let Ended::Failed(e) = ended else { panic!("ended otherwise") };
    assert_eq!((e.code, e.message.as_str()), (Code::NoDevice, orchard_flow::SPLIT_CANCEL_LOST));
    assert_eq!(e.hint.as_deref(), Some("run the install again to see how it ends"));
    assert!(took > Duration::from_secs(11), "{took:?}");
    assert_eq!(sent, vec![Event::CancelSplit, Event::Quit]);
}

/// The same, taken: iOS is as it was, said in the flow's words.
#[test]
fn a_cancel_that_was_taken_says_so() {
    let step = |flow, event| orchard_flow::step(App::Installer, flow, event).0;
    let cancelling = step(resizing(), Event::CancelSplit);
    let cancelled = step(cancelling.clone(), Event::SplitCancelled);
    assert_eq!(cancelled.split_problem.as_deref(), Some(orchard_flow::SPLIT_CANCELLED));
    let fed = Fed { flows: vec![(0., resizing()), (0.6, cancelling), (0.5, cancelled)], presses: vec![(0.3, 2)], ..Default::default() };
    let (ended, sent, _) = run_with(&program(Default::default()), fed);
    let Ended::Failed(e) = ended else { panic!("ended otherwise") };
    assert_eq!(e.code, Code::Refused);
    assert!(e.message.starts_with("the resize was cancelled:"), "{}", e.message);
    assert_eq!(sent, vec![Event::CancelSplit, Event::Quit]);
}

/// The iPhone 5 whose install failed is back in iOS: the driver sends that
/// flow and ends. The run says why the install failed, whether the driver
/// is still there or not.
#[test]
fn the_iphone_5_back_in_ios_ends_with_why_the_install_failed() {
    let mut device = orchard_runtime::demo::the_ipad();
    device.board = "n42".into();
    let mut failed = started();
    failed.install_problem = Some("the write stopped at 41%".into());
    failed.state = State::InstallFailed { device: device.clone() };
    failed.at = None;
    let mut back = failed.clone();
    back.at = Some((device.id.clone(), UsbMode::Normal));
    for hangs_up in [false, true] {
        let fed = Fed { flows: vec![(0., failed.clone()), (0., back.clone())], hangs_up, ..Default::default() };
        let (ended, ..) = run_with(&program(Default::default()), fed);
        let Ended::Failed(e) = ended else { panic!("ended otherwise") };
        assert!(e.message.contains("couldn't be installed: the write stopped at 41%"), "{hangs_up}: {}", e.message);
    }
}

/// Esc where the run waits for a device: the flow is told once that the
/// run is over.
#[test]
fn leaving_tells_the_flow_once() {
    let mut connect = started();
    connect.state = State::Connect;
    let fed = Fed { flows: vec![(0., connect)], keys: vec![(0.4, "\x1b")], ..Default::default() };
    let (ended, sent, _) = run_with(&program(Default::default()), fed);
    assert!(matches!(ended, Ended::Left));
    assert_eq!(sent, vec![Event::Quit]);
}

/// Esc leaves every step that only waits, not only one that waits for a
/// device: here the app being put on the device.
#[test]
fn esc_leaves_a_step_that_waits_for_something_else_than_a_device() {
    let device = orchard_runtime::demo::the_ipad();
    let mut putting = started();
    putting.at = Some((device.id.clone(), UsbMode::Normal));
    putting.state = State::HelperInstalling { device };
    let fed = Fed { flows: vec![(0., putting)], keys: vec![(0.4, "\x1b")], ..Default::default() };
    let (ended, sent, took) = run_with(&program(Default::default()), fed);
    assert!(matches!(ended, Ended::Left) && took < Duration::from_secs(5), "{took:?}");
    assert_eq!(sent, vec![Event::Quit]);
}

/// A script (`orchard resize --ramdisk --size N </dev/null`, or --json)
/// with no device connected and no --wait: told so once USB was looked
/// at, in place of waiting for good.
#[test]
fn a_script_with_no_device_is_told_so() {
    let mut script = program(flow_view::EndsAt::Room);
    script.answers.script = true;
    let mut connect = Flow::new();
    connect.options = orchard_flow::Options { wait_for_start: true, only_room: true, ..Default::default() };
    let (ended, _, took) = run_with(&script, Fed { flows: vec![(0., connect.clone())], ..Default::default() });
    let Ended::Failed(e) = ended else { panic!("ended otherwise") };
    assert_eq!((e.code, e.message.as_str()), (Code::NoDevice, "no iPhone or iPad is connected"));
    assert!(took > Duration::from_secs(3) && took < Duration::from_secs(8), "{took:?}");
    // One that comes within that moment is taken.
    let device = orchard_runtime::demo::the_ipad();
    let mut several = connect.clone();
    several.state = State::Several { devices: vec![orchard_flow::Seen { device: device.clone(), mode: UsbMode::Normal }, orchard_flow::Seen { device: orchard_flow::Device { id: orchard_flow::DeviceId("beef".into()), ..device }, mode: UsbMode::Normal }] };
    // Several: a script names one.
    let (ended, ..) = run_with(&script, Fed { flows: vec![(0., connect), (1., several)], ..Default::default() });
    let Ended::Failed(e) = ended else { panic!("ended otherwise") };
    assert_eq!((e.code, e.message.as_str(), e.hint.as_deref()), (Code::Ambiguous, "2 iPhones or iPads are connected", Some(orchard_device::select::NAME_ONE)));
}

/// A demo never ends for a way outside the flow: there the device, USB
/// and the downloads are real. Whatever the step says, the loop refuses.
#[test]
fn a_demo_never_leaves_the_flow() {
    let mut demo = program(flow_view::EndsAt::Room);
    demo.demo = true;
    let (ended, told) = {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let (ui, _written, _input) = asked();
        let (events, sent) = std::sync::mpsc::channel();
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut the = Loop { ui: &ui, program: &demo, events, flows: &rx, quit: Arc::new(AtomicBool::new(true)), flow: Flow::new(), local: Local::default(), said: HashSet::new(), noticed: HashSet::new(), sent: None, clock: (None, Instant::now()), began: HashMap::new(), waits: None, wait: None, warned: false, ending: None, clash: None, since: (String::new(), Instant::now()), answered: None };
        let ended = the.end(End::Route(Helper::Palera1n));
        (ended, sent.try_iter().collect::<Vec<_>>())
    };
    let Ended::Failed(e) = ended else { panic!("it left the flow") };
    assert_eq!(e.code, Code::Unsupported);
    assert_eq!(told, vec![Event::Quit]);
}
