//! The install itself and how a run ends: what is written and how far,
//! a write that failed, and the frame's end with how to get in.
use super::flow_view::{Close, Cx, End, Guard, Live, Step, StepId, What};
use orchard_cache::{Code, Error};
use orchard_flow::{Link, State, UsbMode};

/// What an iPhone 5 keeps when a write to it failed.
const PARTLY_WRITTEN: &str = "iOS and its data are untouched. The Linux partition is only partly written.";
/// How long an iPhone 5 may take back into its iOS.
const BACK_IN_IOS: f32 = 300.;

/// Where a device is after the install of a system with its own kernel.
const OWN_KERNEL_RESTARTS: &str = "Your iPad restarts into iPadOS.";

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let name = cx.system();
    match &flow.state {
        State::Installing { percent, streamed, step, link, device } => {
            let live = match (flow.downloading(), flow.backup) {
                (Some(asset), _) => Live::Fetching(asset.downloading(), asset),
                (_, Some(percent)) => Live::Percent(format!("Backing up the {}", orchard_flow::whole_word(device.model)), percent.into()),
                _ if *streamed => Live::At(format!("Finishing {name}"), step.clone().unwrap_or_default()),
                _ => Live::Percent(format!("Installing {name}"), (*percent).into()),
            };
            let mut at = Step::new(StepId::Wait, "installing").live(live);
            if *link == Link::Lost {
                at = at.notice("link lost", cx.says("The connection to your iPad dropped. Plug the cable back in, it goes on where it was."));
            }
            at.clock = Some("installing".into());
            at.guard = Some(Guard {
                warns: format!("Press Ctrl-C again to stop: {name} is then only partly installed"),
                send: Vec::new(),
                now: None,
                fails: Some(Error::new(Code::Refused, format!("{name} is only partly installed")).hint("Run the install again.")),
            });
            at
        }
        State::InstallFailed { device } => {
            let why = flow.install_problem.clone().unwrap_or_else(|| "the install system stopped".into());
            let failed = Error::new(Code::Io, format!("{name} couldn't be installed: {why}"));
            // An iPhone 5 goes back to its iOS by itself.
            if super::install::returning_iphone(&flow.state).is_some() {
                let back = cx.at() == Some(UsbMode::Normal);
                if !back && cx.local.seconds < BACK_IN_IOS {
                    let mut waits = Step::waiting("back in ios", "Waiting for it to start iOS");
                    waits.clock = Some("back in ios".into());
                    return waits;
                }
                let now = if back { "It runs iOS again." } else { "It hasn't started iOS yet: hold the Home and power buttons until the Apple logo appears." };
                return Step::fails(failed.hint(format!("{PARTLY_WRITTEN} {now}")));
            }
            let _ = device;
            Step::fails(failed.hint(flow.install_failed_text()))
        }
        State::Starting { device, title } => match cx.installer() {
            true => installed(cx, device, &name),
            false => super::step_start::started(cx, device, title),
        },
        _ => unreachable!("an install's state"),
    }
}

/// The system is written and starts: the run's result, and how to get in.
fn installed(cx: &Cx, device: &orchard_flow::Device, name: &str) -> Step {
    let flow = cx.flow;
    let achieved = What::Done(format!("Installed {name}"), true);
    let model = device.model;
    let end = |close: Close| {
        let mut step = Step::ends(End::Done(close));
        step.said.push(super::flow_view::Said { key: "installed".into(), what: What::Achieved(format!("Installed {name}")) });
        step
    };
    let _ = achieved;
    // Its storage is a file here, served until the system lets it go.
    if let Some(path) = &flow.disk_file {
        return end(Close { serves: Some(path.clone()), ..Close::default() });
    }
    // One that starts by itself where it belongs has nothing to wait for.
    if let Some(line) = orchard_flow::after_install(model) {
        return end(Close { note: line.to_owned(), ..Close::default() });
    }
    // A system with its own kernel is written, not started: the device
    // restarts into its own system, and a launch starts the new one.
    if flow.release.as_ref().is_some_and(|release| release.own_kernel) {
        // Where the device restarts to: into the system by itself, into
        // recovery mode where its own system was erased, else into its own.
        let own = orchard_flow::starts_by_itself(model, name);
        let commands = if own.is_none() { vec![("Start it", "orchard launch".to_owned())] } else { Vec::new() };
        let note = own.unwrap_or_else(|| cx.says(if flow.whole_ipad { orchard_flow::RESTART_WITHOUT_IPADOS } else { OWN_KERNEL_RESTARTS }));
        return end(Close { commands, note, ..Close::default() });
    }
    // The system says when it is up, where its release has it do so.
    let listens = flow.release.as_ref().is_some_and(|release| release.ready) && cx.program.ready > 0;
    if listens && !flow.system_ready && cx.local.seconds < cx.program.ready as f32 {
        // Its USB network is a new accessory to macOS.
        let mut step = Step::waiting("system starts", format!("Starting {name}{}", if cfg!(target_os = "macos") { " · click Allow if your Mac asks" } else { "" }));
        step.said.push(super::flow_view::Said { key: "installed".into(), what: What::Achieved(format!("Installed {name}")) });
        step.clock = Some("system starts".into());
        return step;
    }
    let mut close = Close::default();
    match (listens, flow.system_ready) {
        (true, true) => close.says = format!("{name} is running."),
        (true, false) => close.warns = Some(format!("{name} hasn't said yet that it is up. Look at the screen of your {}.", cx.word())),
        _ => {}
    }
    // (USB debugging has no sign-in to name: adb finds the device itself.)
    let by_ssh = flow.release.as_ref().is_none_or(|release| release.access == orchard_flow::WayIn::Ssh);
    let account = flow.answered.as_ref().map(|(_, account)| account).filter(|account| account.ssh && by_ssh);
    if let Some(account) = account {
        close.commands.push(("Sign in", orchard_flow::ssh_command(&account.username, flow.ssh_name.as_deref())));
    }
    let own = orchard_flow::starts_by_itself(model, name);
    if own.is_none() {
        close.commands.push(("After a restart", "orchard launch".to_owned()));
    }
    close.note = own.unwrap_or_else(|| if flow.whole_ipad { cx.says(orchard_flow::RESTART_WITHOUT_IPADOS) } else { String::new() });
    end(close)
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::{device, flow, program};
    use super::super::flow_view::{view, End, Local};
    use orchard_flow::{Account, App, State, WayIn};

    /// A system with its own kernel is installed, not started: the end
    /// names the launch, waits for nothing and gives no SSH sign-in.
    #[test]
    fn a_system_with_its_own_kernel_ends_installed_with_the_launch() {
        let mut flow = flow(State::Starting { device: device(), title: "Android".into() });
        flow.release = Some(orchard_flow::ReleaseInfo { name: "Android".into(), no_account: true, access: WayIn::Adb, own_kernel: true, ..Default::default() });
        flow.answered = Some((device(), Account { ssh: true, none: true, ..Account::default() }));
        let mut listens = program(App::Installer);
        listens.ready = 90;
        let step = view(&flow, &listens, &Local::default());
        let Some(End::Done(close)) = &step.end else { panic!("{step:?}") };
        assert_eq!(close.commands, [("Start it", "orchard launch".to_owned())]);
        assert_eq!((close.says.as_str(), close.note.as_str(), &close.warns), ("", "Your iPad restarts into iPadOS.", &None));
    }

    /// Its own system erased for it: the restart leads into recovery mode,
    /// not into a system that is gone.
    #[test]
    fn an_own_kernel_after_erasing_ipados_restarts_into_recovery_mode() {
        let mut flow = flow(State::Starting { device: device(), title: "Android".into() });
        flow.release = Some(orchard_flow::ReleaseInfo { name: "Android".into(), own_kernel: true, ..Default::default() });
        flow.whole_ipad = true;
        let step = view(&flow, &program(App::Installer), &Local::default());
        let Some(End::Done(close)) = &step.end else { panic!("{step:?}") };
        assert_eq!(close.note, "Without iPadOS, your iPad comes up in recovery mode after a restart.");
        assert_eq!(close.commands, [("Start it", "orchard launch".to_owned())]);
    }

    /// SSH's sign-in is named only where SSH is the system's way in.
    #[test]
    fn usb_debugging_has_no_ssh_sign_in_at_the_end() {
        let ends = |access| {
            let mut flow = flow(State::Starting { device: device(), title: "Omarchy A".into() });
            flow.release = Some(orchard_flow::ReleaseInfo { name: "Omarchy A".into(), access, ..Default::default() });
            flow.answered = Some((device(), Account { username: "tablet".into(), ssh: true, ..Account::default() }));
            let step = view(&flow, &program(App::Installer), &Local::default());
            let Some(End::Done(close)) = step.end else { panic!("{step:?}") };
            close.commands.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
        };
        assert_eq!(ends(WayIn::Ssh), ["Sign in", "After a restart"]);
        assert_eq!(ends(WayIn::Adb), ["After a restart"]);
    }
}
