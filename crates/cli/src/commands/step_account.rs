//! The account, typed while the device starts, and the storage as the
//! install system read it: where the system goes, what that erases, and
//! what to do where there is no room.
use super::account_step::{Form, Known};
use super::flow_view::{AccountAt, Act, Answer, Ask, Cx, Live, Local, PlaceAt, Said, Step, StepId, What};
use super::step_device::leave;
use super::step_found::erase_notes;
use super::storage::{all_of, Place};
use orchard_cache::{Code, Error};
use orchard_flow::{Account, Again, Device, Event, Layout, State, Stuck};

/// The account's questions as the release and the flags have them.
fn known(cx: &Cx) -> Known {
    let answers = &cx.program.answers;
    let release = cx.flow.release.as_ref();
    Known {
        user: release.and_then(|release| release.account_user.clone()).unwrap_or_else(|| "user".into()),
        password: answers.password.clone(),
        wants_pin: release.is_some_and(|release| release.account_pin),
        pin: answers.pin.clone(),
        ssh: answers.ssh,
        access: super::account_step::access_title(release),
        none: no_account(cx),
    }
}

/// The account the flags give whole: nobody is asked.
fn given(cx: &Cx) -> Option<(Account, String)> {
    // Without an account and without a way in, the flow's own account is it.
    if no_account(cx) && account_step(cx).is_none() {
        return None;
    }
    let form = Form::new(known(cx));
    form.answered().then(|| (form.account(), form.answer()))
}

/// The release sets no account ([`orchard_flow::ReleaseInfo::no_account`]).
fn no_account(cx: &Cx) -> bool {
    cx.flow.release.as_ref().is_some_and(|release| release.no_account)
}

/// What the account's step asks for a release: the one place that says
/// whether there is a form at all (a release may set none).
fn account_step(cx: &Cx) -> Option<Ask> {
    let release = cx.flow.release.as_ref()?;
    // No account to set: the one question left is letting this computer
    // in, where the system has a way for it that needs no account.
    if release.no_account && release.access != orchard_flow::WayIn::Adb {
        return None;
    }
    Some(Ask::Account { known: known(cx), needs: meanwhile(cx) })
}

/// --usb-debugging names a way in: a system with another one doesn't take
/// it for its own, and the run ends before anything is done.
pub fn wrong_way(cx: &Cx) -> Option<Step> {
    let release = cx.flow.release.as_ref().filter(|_| cx.installer() && cx.program.answers.usb_debugging)?;
    (release.access != orchard_flow::WayIn::Adb).then(|| Step::fails(Error::new(Code::InvalidInput, super::install::wrong_way(&release.name))))
}

/// The account's form, where it is the step: from the moment the start
/// goes on by itself until it is answered, also through a start that
/// failed meanwhile.
pub fn asking(cx: &Cx) -> Option<Step> {
    let flow = cx.flow;
    if !cx.installer() || cx.local.account == AccountAt::Done || given(cx).is_some() {
        return None;
    }
    let open = cx.local.account == AccountAt::Asking;
    let goes_on = match &flow.state {
        // (Without an account the flow's is valid by itself: the way in is asked.)
        State::CreateAccount { account, .. } => !account.valid() || account.none,
        State::EnteringKdfu { left: true, problem: None, .. } => true,
        State::DfuAgain { why: Again::Retry, recovery: None, by_hand: false, .. } => open && flow.start_problem.is_some(),
        _ => false,
    };
    if !goes_on {
        return None;
    }
    let mut step = Step::new(StepId::Account, "account").now(cx.says("Starting your iPad")).ask(account_step(cx)?);
    // Open from here on, through whatever the start does meanwhile.
    step.local = (!open).then(|| Local { account: AccountAt::Asking, ..cx.local.clone() });
    Some(step)
}

/// What the device needs from the person while the account is answered;
/// None while it goes on by itself.
fn meanwhile(cx: &Cx) -> Option<String> {
    let flow = cx.flow;
    match flow.stuck() {
        Some(Stuck::Allow) => return Some("Your Mac asks to connect it: click Allow".into()),
        Some(Stuck::Plug) => return Some(cx.says("Unplug the cable at your iPad and plug it back in")),
        None if flow.boot_stalled => return Some(cx.says("Unplug the cable at your iPad and plug it back in")),
        None => {}
    }
    if flow.refusing() {
        return Some("Unplug the devices you don't want to install on".into());
    }
    // Said, with the way on, once the account is there.
    matches!(flow.state, State::DfuAgain { .. }).then(|| cx.says("Starting your iPad didn't work, it is tried again after this"))
}

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let starting = cx.says("Starting your iPad");
    if let Some(step) = unreadable(cx) {
        return step;
    }
    // A device the install takes whole that was started before it could
    // be asked (found in download mode): asked here.
    if let Some(step) = super::step_found::whole(cx) {
        return step;
    }
    let mut step = match &flow.state {
        // Erased from the install system, which reads the storage again.
        State::CreateAccount { env: None, .. } if flow.whole_ipad && cx.at() == Some(orchard_flow::UsbMode::Install) => Step::waiting("storage erased", "Reading the storage"),
        State::CreateAccount { env: None, .. } => {
            let mut step = Step::waiting("starting", starting);
            if let Some(asset) = flow.start_waits_for().filter(|_| !flow.boot_stalled) {
                step.live = Some(Live::Fetching(asset.downloading(), asset));
            }
            step
        }
        State::CreateAccount { device, env: Some(layout), .. } => storage(cx, device, layout),
        State::NotPrepared { device, env: Some(layout) } => storage(cx, device, layout),
        State::NotPrepared { .. } => Step::waiting("not prepared", starting),
        State::ConfirmErase { device, layout, .. } => confirm(cx, device, layout),
        _ => unreachable!("an install system's state"),
    };
    // The account the flags give: its own step, and the flow's from here.
    if let (Some((account, answer)), State::CreateAccount { account: has, .. }) = (given(cx), &flow.state) {
        let title = if no_account(cx) { super::account_step::access_title(flow.release.as_ref()) } else { "Account" };
        step.said.insert(0, Said { key: "account".into(), what: What::Answered(title.into(), answer) });
        if *has != account {
            // A step of its own: what a step sends goes out once.
            step.key.push_str(" account");
            step.send.insert(0, Event::EditAccount(account));
        }
    }
    step
}

/// The install system couldn't read the device's storage: the Storage
/// question again, with the rows the flow still offers and what the
/// install system said. Nobody to ask: the run ends with that, and nothing
/// was written.
fn unreadable(cx: &Cx) -> Option<Step> {
    let flow = cx.flow;
    let device = cx.device()?;
    if flow.storage_unreadable.as_ref() != Some(&device.id) {
        return None;
    }
    let rows = flow.storage_choices(cx.program.app).filter(|_| !matches!(flow.state, State::Found { .. }))?;
    let why = flow.install_problem.clone().unwrap_or_default();
    if cx.yes() || cx.program.answers.script || cx.program.answers.no_split || cx.program.answers.split.is_some() {
        let failed = Error::new(Code::Io, format!("{} couldn't be installed: {why}", cx.system()));
        return Some(Step::fails(failed.hint(format!("Nothing was written to the {}.", cx.word()))));
    }
    Some(super::step_found::storage(cx, &rows, "storage unreadable".into(), false).notice("storage unreadable", why))
}

/// Where the system goes on the storage the install system read, and the
/// approval of what that erases.
fn storage(cx: &Cx, device: &Device, layout: &Layout) -> Step {
    let (flow, answers) = (cx.flow, &cx.program.answers);
    let (os, name) = (cx.os(), cx.system());
    let starting = cx.says("Starting your iPad");
    let prepared = matches!(flow.state, State::CreateAccount { .. });
    // (Read again after an erase, the line that says so stands until it writes.)
    let go = || match flow.whole_ipad {
        true => Step::new(StepId::Wait, "storage goes").sends(prepared.then_some(Event::Continue)),
        false => Step::waiting("storage goes", starting.clone()).sends(prepared.then_some(Event::Continue)),
    };
    // A disk file, or an empty one: the plan is on the device from an
    // earlier run.
    if answers.disk || flow.disk_install || layout.total_gb == 0 {
        return go();
    }
    // What a device gives up whole is asked for by the flow, with the word.
    let apple = !device.whole_device && !orchard_flow::replaces_data(device.model);
    if !apple {
        return go();
    }
    let resizable = !device.arm && !answers.no_split;
    let erasable = !answers.no_split && flow.whole_ipad_from_here();
    if cx.local.place == PlaceAt::EraseAll && erasable {
        return Step::new(StepId::EraseAll, "erase all").ask(Ask::Erase { things: all_of(layout, os), notes: erase_notes(cx), above: None });
    }
    // Erased here, approved: read again, and said where the system goes.
    if flow.whole_ipad && layout.ipados_gb > 0 {
        return Step::waiting("storage erased", "Reading the storage");
    }
    let disk = super::step_found::offers_disk(cx);
    let place = Place::of(layout, os, &name).filter(|_| layout.goes_in(&flow.space)).map(|place| Place { resizable, erasable, disk, ..place });
    match place {
        Some(place) if !prepared => Step::waiting("storage waits", starting).answered("storage", "Storage", place.answer()),
        Some(place) if answers.yes || flow.agreed_holds || flow.whole_ipad => match cx.local.placed {
            // Said already where it was agreed on.
            true => go(),
            false => go().answered("storage", "Storage", place.answer()),
        },
        Some(place) => Step::new(StepId::Place, "place").ask(Ask::Place(place, true)),
        None if flow.whole_ipad => Step::fails(Error::new(Code::Unsupported, format!("{name} needs {} GB, and this storage has {} GB", flow.space.minimum_gb(), layout.total_gb))),
        None if !resizable && !erasable => {
            let (title, body) = orchard_flow::no_room_text(Some(layout), &flow.space, &name, device.arm);
            Step::fails(Error::new(Code::Refused, title).hint(cx.says(&body)))
        }
        None => {
            let names = no_room(os, resizable, erasable).into_iter().map(|(name, _)| name).collect();
            Step::new(StepId::NoRoom, "no room").ask(Ask::Pick { title: format!("{name} needs {} GB beside {os}", flow.space.minimum_gb()), told: Vec::new(), names })
        }
    }
}

/// The flow asks before it erases: the word for what goes, named from the
/// layout it asks about. The flags' yes is an answer to this question as
/// it stands, never one remembered from another.
fn confirm(cx: &Cx, device: &Device, layout: &Layout) -> Step {
    let (os, name) = (cx.os(), cx.system());
    let apple = !device.whole_device && !orchard_flow::replaces_data(device.model);
    let place = Place::of(layout, os, &name).filter(|_| apple);
    let (things, notes) = match (apple, device.whole_device) {
        (true, _) => (place.as_ref().map(|place| place.erased()).unwrap_or_default(), Vec::new()),
        (false, true) => (vec![format!("{os} ({} GB)", layout.total_gb)], vec![orchard_flow::whole_device_body(device, &name)]),
        (false, false) => (layout.outside.iter().map(|p| format!("{} ({} GB)", p.name, p.gb)).collect(), vec![orchard_flow::erases_text().to_owned()]),
    };
    let goes = [Event::Approve(true), Event::Continue];
    if cx.yes() || cx.program.answers.disk || cx.flow.disk_install || things.is_empty() {
        let step = Step::waiting("confirm erase", cx.says("Starting your iPad")).sends(goes);
        return if cx.yes() && !apple { step.answered("erases", "Erases", things.join(", ")) } else { step };
    }
    // The storage's own step stays with it: where the system goes.
    let above = place.map(|place| ("Storage".to_owned(), place.answer()));
    Step::new(StepId::ConfirmErase, format!("confirm erase {}", things.join(" "))).ask(Ask::Erase { things, notes, above })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Resize,
    Erase,
    Leave,
}

/// No place beside the device's own system: what can be done about it.
fn no_room(os: &str, resizable: bool, erasable: bool) -> Vec<(String, Way)> {
    let mut ways = Vec::new();
    if resizable {
        ways.push((format!("Resize {os}, your apps and data stay"), Way::Resize));
    }
    if erasable {
        ways.push((format!("Erase {os}"), Way::Erase));
    }
    ways.push(("Leave".to_owned(), Way::Leave));
    ways
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    let place = |place: PlaceAt| Local { place, ..cx.local.clone() };
    // Room is made first: from the install system only the buttons lead on.
    let resize = || if matches!(flow.state, State::NotPrepared { .. }) { Event::Continue } else { Event::MakeRoom };
    match (step.id, answer) {
        (StepId::Account, Answer::Account(account)) => Act::send([Event::EditAccount(account)]).with(Local { account: AccountAt::Done, ..cx.local.clone() }),
        (StepId::Place, Answer::Install) => Act::send([Event::Continue]),
        (StepId::ConfirmErase, Answer::Word) => Act::send([Event::Approve(true), Event::Continue]),
        // Back to the storage it was asked on; a device that goes whole has none.
        (StepId::ConfirmErase, Answer::Left) if cx.device().is_some_and(|d| !d.whole_device && !orchard_flow::replaces_data(d.model)) => Act::send([Event::Cancel]),
        (StepId::Place, Answer::Resize) => Act::send([resize()]),
        (StepId::Place, Answer::EraseAll) => Act::local(place(PlaceAt::EraseAll)),
        (StepId::Place, Answer::Disk) if super::step_found::offers_disk(cx) => Act::send([Event::UseDiskFile]),
        (StepId::EraseAll, Answer::Word) => Act::send([Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]).with(place(PlaceAt::Screen)),
        (StepId::EraseAll, Answer::Left) => Act::local(place(PlaceAt::Screen)),
        (StepId::NoRoom, Answer::Row(i)) => {
            let Some(State::CreateAccount { device, .. } | State::NotPrepared { device, .. }) = Some(&flow.state) else { return Act::default() };
            let (resizable, erasable) = (!device.arm && !cx.program.answers.no_split, !cx.program.answers.no_split && flow.whole_ipad_from_here());
            let title = match &step.ask {
                Ask::Pick { title, .. } => title.clone(),
                _ => String::new(),
            };
            match no_room(cx.os(), resizable, erasable).get(i).map(|(_, way)| *way) {
                Some(Way::Resize) => Act::send([resize()]).says("no room resize", &title, &format!("Resize {}", cx.os())),
                Some(Way::Erase) => Act::local(place(PlaceAt::EraseAll)),
                _ => leave(cx),
            }
        }
        (_, Answer::Left) => leave(cx),
        _ => Act::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::{device, flow, program};
    use super::super::flow_view::{view, Answers, Program};
    use super::*;
    use orchard_flow::{App, UsbMode};

    fn starting() -> orchard_flow::Flow {
        let mut flow = flow(State::CreateAccount { device: device(), account: Account::default(), env: None, erase_approved: false, slow: false });
        flow.at = None;
        flow
    }

    #[test]
    fn the_account_is_asked_while_the_device_starts_and_through_a_failed_start() {
        let step = view(&starting(), &program(App::Installer), &Local::default());
        assert!(matches!(&step.ask, Ask::Account { known, needs: None } if known.user == "tablet" && known.wants_pin), "{step:?}");
        // The start fails meanwhile: the form stays, and says so.
        let mut failed = starting();
        failed.state = State::DfuAgain { device: device(), why: Again::Retry, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
        failed.start_problem = Some("it restarted normally instead".into());
        let open = Local { account: AccountAt::Asking, ..Local::default() };
        let again = view(&failed, &program(App::Installer), &open);
        assert_eq!(again.key, step.key);
        assert!(matches!(&again.ask, Ask::Account { needs: Some(needs), .. } if needs == "Starting your iPad didn't work, it is tried again after this"), "{again:?}");
        // Answered: the failed start is the question now.
        let done = view(&failed, &program(App::Installer), &Local { account: AccountAt::Done, ..Local::default() });
        assert_eq!(done.id, StepId::StartFailed);
    }

    /// A system without an account has no form: the start is the step. One
    /// whose way in is USB debugging asks that alone, and the flags answer it.
    #[test]
    fn a_system_without_an_account_asks_at_most_for_usb_debugging() {
        use orchard_flow::WayIn;
        let of = |access| {
            let mut flow = starting();
            flow.release = Some(orchard_flow::ReleaseInfo { name: "Android".into(), no_account: true, access, ..Default::default() });
            flow.state = State::CreateAccount { device: device(), account: Account { none: true, ..Account::default() }, env: None, erase_approved: false, slow: false };
            flow
        };
        let step = view(&of(WayIn::Ssh), &program(App::Installer), &Local::default());
        assert_eq!((step.ask.clone(), step.send.is_empty()), (Ask::Nothing, true), "{step:?}");
        let step = view(&of(WayIn::Adb), &program(App::Installer), &Local::default());
        let Ask::Account { known, .. } = &step.ask else { panic!("{step:?}") };
        assert!(known.none && known.access == "USB debugging");
        let form = Form::new(known.clone());
        assert_eq!(form.account(), Account { ssh: true, none: true, ..Account::default() });
        let rows = form.rows(60, None).join("\n");
        assert!(rows.contains("USB debugging") && !rows.contains("Password") && !rows.contains("SSH"), "{rows}");
        // Answered: the storage's turn, as ever.
        let done = view(&of(WayIn::Adb), &program(App::Installer), &Local { account: AccountAt::Done, ..Local::default() });
        assert_eq!(done.ask, Ask::Nothing);
        // --no-ssh answers it.
        let answers = Answers { ssh: Some(false), ..Default::default() };
        let step = view(&of(WayIn::Adb), &Program { answers, ..program(App::Installer) }, &Local::default());
        assert_eq!(step.ask, Ask::Nothing);
        assert!(step.said.iter().any(|said| matches!(&said.what, What::Answered(title, answer) if title == "USB debugging" && answer == "No USB debugging")), "{step:?}");
    }

    /// --usb-debugging on a system whose way in is SSH is refused with the
    /// way it has; on one whose way in it is, it is the answer.
    #[test]
    fn usb_debugging_is_not_taken_for_ssh() {
        let answers = || Answers { usb_debugging: true, ssh: Some(true), password: Some("correct horse".into()), pin: Some("123456".into()), ..Default::default() };
        let step = view(&starting(), &Program { answers: answers(), ..program(App::Installer) }, &Local::default());
        let Some(super::super::flow_view::End::Failed(error)) = &step.end else { panic!("{step:?}") };
        assert_eq!(error.message, "--usb-debugging: Omarchy A lets this computer in by SSH, not by USB debugging. Use --ssh.");
        let mut adb = starting();
        adb.release.as_mut().unwrap().access = orchard_flow::WayIn::Adb;
        let step = view(&adb, &Program { answers: answers(), ..program(App::Installer) }, &Local::default());
        assert!(matches!(&step.send[..], [Event::EditAccount(account)] if account.ssh), "{step:?}");
    }

    #[test]
    fn what_the_flags_give_is_the_flows_account_at_once() {
        let answers = Answers { password: Some("correct horse".into()), pin: Some("123456".into()), ssh: Some(true), ..Default::default() };
        let step = view(&starting(), &Program { answers, ..program(App::Installer) }, &Local::default());
        assert!(matches!(&step.send[..], [Event::EditAccount(account)] if account.valid() && account.ssh), "{step:?}");
        assert!(step.said.iter().any(|said| matches!(&said.what, What::Answered(title, _) if title == "Account")));
    }

    #[test]
    fn the_storage_is_asked_once_the_install_system_read_it() {
        let layout = super::super::flow_view::tests::existing();
        let mut flow = starting();
        flow.at = Some((device().id, UsbMode::Install));
        flow.state = State::CreateAccount { device: device(), account: Account::default(), env: Some(layout), erase_approved: false, slow: false };
        let done = Local { account: AccountAt::Done, ..Local::default() };
        let step = view(&flow, &program(App::Installer), &done);
        assert!(matches!(&step.ask, Ask::Place(place, true) if place.erased() == ["Debian (31 GB)"] && place.erasable), "{step:?}");
        // --yes approves it; what goes is said in its step.
        let yes = Program { answers: Answers { yes: true, ..Default::default() }, ..program(App::Installer) };
        let step = view(&flow, &yes, &done);
        assert_eq!((step.ask.clone(), step.send.clone()), (Ask::Nothing, vec![Event::Continue]), "{step:?}");
    }
}
