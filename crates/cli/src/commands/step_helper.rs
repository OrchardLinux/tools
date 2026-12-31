//! The device's own system with our helper in it: the app that is put on
//! it (its sign-in with Apple, the steps on the device), and the start of
//! iOS or of the ramdisk from DFU mode.
use super::flow_view::{Act, Answer, Ask, Cx, Live, Local, Step, StepId, What};
use super::step_device::leave;
use orchard_flow::{Event, Helper, State, UsbMode};

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let answers = &cx.program.answers;
    match &flow.state {
        State::HelperInstalling { .. } => Step::waiting("helper installing", cx.says("Putting Orchard Installer on your iPad, keep it unlocked")),
        State::HelperInstallFailed { reason, .. } => {
            let rows = vec![("Try again".to_owned(), String::new()), ("Leave".to_owned(), "nothing was changed".to_owned())];
            Step::new(StepId::HelperFailed, "helper failed").notice(&format!("helper {reason}"), reason.clone()).ask(Ask::Select { title: "The app couldn't be installed".into(), rows, on: 0 })
        }
        State::HelperSignIn { busy: true, .. } => Step::waiting("signing in", "Signing in"),
        State::HelperSignIn { problem, .. } => {
            // The flags answer once; after a refusal it is asked.
            if let (false, None, Some(id), Some(password)) = (cx.local.signed_in, problem, &answers.apple_id, &answers.apple_password) {
                return Step::waiting("sign in given", "Signing in").sends([Event::EditSignIn { apple_id: id.trim().into(), password: password.as_str().into() }, Event::Continue]);
            }
            let typed = cx.local.apple_id.clone().or_else(|| answers.apple_id.clone().filter(|_| !cx.local.signed_in));
            let mut step = match typed {
                Some(id) => Step::new(StepId::ApplePassword, "apple password").ask(Ask::Line { title: format!("Password for {}", id.trim()), secret: true, problem: None, stays: false, busy: false }),
                None => Step::new(StepId::AppleId, "apple id").ask(Ask::Line { title: "Apple ID".into(), secret: false, problem: None, stays: false, busy: false }),
            };
            match problem {
                Some(why) => step = step.notice(&format!("sign in {why}"), why.clone()),
                None => step = step.says("sign in", What::Tell(cx.says("Your iPad takes the app only signed with an Apple ID. Your sign-in goes only to Apple. With a free Apple ID it lasts 7 days."))),
            }
            step
        }
        State::HelperCode { busy: true, .. } => Step::waiting("checking code", "Checking the code"),
        State::HelperCode { problem, .. } => {
            let step = Step::new(StepId::AppleCode, "apple code").ask(Ask::Line { title: "Code Apple sent to your devices".into(), secret: false, problem: None, stays: false, busy: false });
            match problem {
                Some(why) => step.notice(&format!("code {why}"), why.clone()),
                None => step,
            }
        }
        State::HelperSteps { .. } => {
            let (steps, note) = super::install::helper_steps(flow.helper());
            let steps = steps.iter().map(|step| cx.says(step)).collect();
            Step::waiting("helper steps", cx.says("Waiting for Orchard Installer on your iPad")).says("helper steps", What::Steps(cx.says("On your iPad"), steps, cx.says(note)))
        }
        State::WaitingForIpados { slow, .. } => waiting(cx, *slow),
        _ => unreachable!("a helper's state"),
    }
}

/// What the helper's start starts, as its running line says it and as a
/// start that failed names it: the ramdisk, or the device's own system.
pub fn starting(cx: &Cx) -> String {
    match cx.flow.helper() {
        Some(Helper::Ramdisk) => "Starting the ramdisk".to_owned(),
        _ => cx.says("Starting iPadOS"),
    }
}

/// The helper starts: what it still downloads, then the start itself, and
/// for the ramdisk the read of the storage once it is up.
fn waiting(cx: &Cx, slow: bool) -> Step {
    let flow = cx.flow;
    // A resize that was cancelled: the storage is as it was, and the run ends.
    if flow.split_problem.as_deref() == Some(orchard_flow::SPLIT_CANCELLED) {
        return Step::fails(orchard_cache::Error::new(orchard_cache::Code::Refused, cx.says(orchard_flow::SPLIT_CANCELLED)));
    }
    let ramdisk = flow.helper() == Some(Helper::Ramdisk);
    let mut step = match (ramdisk, cx.at()) {
        (true, Some(UsbMode::Normal)) => Step::waiting("ramdisk up", "Reading the storage"),
        (true, _) => Step::waiting("ramdisk", starting(cx)),
        (false, _) => Step::waiting(format!("ipados {slow}"), starting(cx)),
    };
    if let Some(asset) = flow.start_waits_for().filter(|_| !flow.boot_stalled) {
        step.live = Some(Live::Fetching(asset.downloading(), asset));
    }
    if slow && !ramdisk {
        step = step.notice("slow", cx.says("Your iPad hasn't answered yet. If it shows the Lock Screen, unlock it."));
    }
    step
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let answers = &cx.program.answers;
    match (step.id, answer) {
        (StepId::HelperFailed, Answer::Row(0)) => Act::send([Event::Retry]).with(Local { signed_in: true, ..cx.local.clone() }),
        (StepId::HelperFailed, _) => leave(cx),
        (StepId::AppleId, Answer::Typed(id)) => Act::local(Local { apple_id: Some(id.trim().to_owned()), ..cx.local.clone() }),
        (StepId::ApplePassword, Answer::Typed(password)) => {
            let id = cx.local.apple_id.clone().or_else(|| answers.apple_id.clone()).unwrap_or_default();
            Act::send([Event::EditSignIn { apple_id: id.trim().into(), password: password.into() }, Event::Continue]).with(Local { apple_id: None, signed_in: true, ..cx.local.clone() })
        }
        (StepId::AppleCode, Answer::Typed(code)) => Act::send([Event::EditCode(code.trim().into()), Event::Continue]),
        (_, Answer::Left) => leave(cx),
        _ => Act::default(),
    }
}
