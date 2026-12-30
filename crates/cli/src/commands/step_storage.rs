//! The device's storage while its own system is resized: the size on the
//! bar, what goes with it, the resize, and what a restart in its middle
//! leaves. The marks are the flow's events; nothing here resizes.
use super::flow_view::{Act, Answer, Answers, Ask, Cx, Guard, Live, Local, SplitAt, Step, StepId, What};
use super::split_bar::{in_gb, GB};
use super::step_device::leave;
use super::step_found::erase_notes;
use super::storage::{all_of, Adds, Storage};
use orchard_flow::SnapshotOffer as Offer;
use orchard_cache::{Code, Error};
use orchard_flow::{Event, Helper, Layout, Link, SnapshotOffer, State};

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let (os, word, name) = (cx.os(), cx.word(), cx.system());
    let resizing = format!("Resizing {os}");
    let app = flow.helper().is_some_and(Helper::is_app);
    match &flow.state {
        State::ChooseSplit { layout, .. } => choose(cx, layout),
        State::Splitting { .. } if flow.split_cancelling => {
            // Asked of the device: how it went ends the run, nothing else.
            let mut step = Step::new(StepId::Wait, "split cancelling").live(Live::Now("Cancelling".into()));
            step.guard = Some(Guard { warns: String::new(), send: Vec::new(), now: None, fails: None });
            step
        }
        // A cancel that wasn't taken: the resize goes on without this run.
        State::Splitting { .. } if flow.split_problem.is_some() => {
            let why = flow.split_problem.clone().unwrap_or_default();
            let again = if cx.program.ends == super::flow_view::EndsAt::Room { "run orchard resize --ramdisk again to see how it ends" } else { "run the install again to see how it ends" };
            match why == orchard_flow::SPLIT_CANCEL_LOST {
                true => Step::fails(Error::new(Code::NoDevice, cx.says(orchard_flow::SPLIT_CANCEL_LOST)).hint(again)),
                false => Step::fails(Error::new(Code::Refused, format!("{}: {why}", cx.says("the resize couldn't be cancelled and goes on on your iPad"))).hint(again)),
            }
        }
        State::Splitting { link, progress, .. } => {
            let live = match (link, progress) {
                (Link::Lost, _) => Live::Now(format!("{resizing}, reconnecting to your {word}")),
                (_, Some(progress)) => Live::Percent(resizing.clone(), progress.percent()),
                _ => Live::Now(resizing.clone()),
            };
            let mut step = Step::new(StepId::Wait, "splitting").live(live);
            step.clock = Some("splitting".into());
            step.guard = Some(match flow.helper() {
                Some(Helper::Ramdisk) => Guard {
                    warns: format!("Press Ctrl-C again to cancel: {os} is put back as it was"),
                    send: vec![Event::CancelSplit],
                    now: Some("Cancelling".into()),
                    fails: None,
                },
                _ => Guard {
                    warns: format!("{os} is being resized. Press Ctrl-C again to leave anyway."),
                    send: Vec::new(),
                    now: None,
                    fails: Some(Error::new(Code::Refused, format!("{os} is still being resized on your {word}")).hint("Leave it connected and run the install again to see how it ends.")),
                },
            });
            step
        }
        State::SplitDone { .. } => {
            // The snapshot went first, by itself: said by itself, also where
            // nothing else was left to do.
            let removing = cx.local.split.marked.as_ref().is_some_and(|marked| marked.removing);
            let (snapshot, erased) = match removing {
                true => (cx.local.split.named.first().cloned(), cx.local.split.named.get(1..).unwrap_or_default().to_vec()),
                false => (None, cx.local.split.named.clone()),
            };
            let (said, timed) = match cx.local.split.change {
                _ if flow.split_unchanged && cx.local.split.change.is_none() => (format!("Resized {os}"), false),
                // Watched to its end from an earlier run.
                None => (format!("Resized {os}"), false),
                // Its size stays: what went is what was done.
                Some((before, after)) if in_gb(before) == in_gb(after) && !erased.is_empty() && !flow.split_unchanged => (format!("Erased {}", erased.join(" and ")), false),
                Some((before, after)) if in_gb(before) == in_gb(after) => (format!("{os} has {} GB already", in_gb(after)), false),
                Some((before, after)) => (format!("Resized {os} from {} GB to {} GB", in_gb(before), in_gb(after)), true),
            };
            // A run that only made room ends here: the device restarts.
            let step = match flow.options.only_room {
                true => Step::new(StepId::Wait, "split done"),
                false => Step::waiting("split done", cx.says("Waiting for your iPad")),
            };
            let step = match snapshot {
                Some(snapshot) => step.says("snapshot removed", What::Done(format!("Removed {snapshot}"), false)),
                None => step,
            };
            step.says("resized", What::Done(said, timed)).sends(flow.unasked(cx.program.app))
        }
        State::SplitInterrupted { record, .. } => {
            let text = cx.says(&format!("Your iPad restarted while iPadOS was being resized.\n{}", orchard_flow::resume::interrupted_terminal_text(record, app, &name)));
            match app {
                true => Step::waiting("split interrupted", cx.says("Waiting for Orchard Installer on your iPad")).notice("interrupted", text),
                // From DFU mode the helper looks at it again.
                false => Step::waiting("split interrupted", cx.says("Waiting for your iPad")).notice("interrupted", text).sends([Event::Continue]),
            }
        }
        State::SplitStopped { record, .. } => {
            let text = orchard_flow::resume::stopped_text(record, false, orchard_flow::resume::LogWord::Send, &name);
            Step::fails(Error::new(Code::Io, format!("{os} couldn't be resized")).hint(cx.says(&text)))
        }
        _ => unreachable!("a storage state"),
    }
}

/// The storage as the person sees and changes it.
pub fn storage(layout: &Layout, os: &str) -> Storage {
    let held = layout.snapshot.as_ref().and_then(|s| s.frees_gb);
    let exact = layout.bytes();
    Storage {
        total: exact.total,
        os: os.to_owned(),
        now: exact.ipados,
        used: exact.used.saturating_sub(u64::from(held.unwrap_or(0)) * GB),
        floor: exact.floor,
        snapshot: layout.snapshot.is_some(),
        held,
        removable: matches!(layout.snapshot_offer(), Some((_, Offer::Remove))),
        parts: layout.outside.iter().map(|p| (p.name.clone(), p.gb)).collect(),
        stays: layout.stays.iter().map(|(name, bytes)| (name.to_lowercase(), format!("{:.1}", *bytes as f64 / 1e9))).collect(),
        adds: None,
        whole: false,
    }
}

/// The partitions after iOS as a person sees them: a system by its name
/// (`Flow::shown`), with the helper partition before it (its boot
/// partition) counted into it. Nothing is left out: every partition is
/// there, by itself or in its system, and the GB add up.
fn shown_parts(flow: &orchard_flow::Flow, layout: &Layout) -> Vec<(String, u32)> {
    let mut parts = Vec::new();
    let mut helper: Option<(String, u32)> = None;
    for partition in &layout.outside {
        let shown = flow.shown(partition);
        if shown.helper {
            parts.extend(helper.replace((shown.name, partition.gb)));
            continue;
        }
        match helper.take() {
            Some((_, gb)) if shown.system => parts.push((shown.name, partition.gb + gb)),
            before => {
                parts.extend(before);
                parts.push((shown.name, partition.gb));
            }
        }
    }
    parts.extend(helper);
    parts
}

/// The storage as the person sees and changes it on the split screen.
fn disk(cx: &Cx, layout: &Layout) -> Storage {
    let flow = cx.flow;
    let mut disk = storage(layout, cx.os());
    disk.parts = shown_parts(flow, layout);
    disk.removable = matches!(layout.snapshot_offer().map(|(_, offer)| offer), Some(SnapshotOffer::Remove | SnapshotOffer::RestartAndRemove));
    // An app on the device is told whole GB.
    disk.whole = flow.helper() != Some(Helper::Ramdisk);
    if !flow.options.only_room {
        disk.adds = Some(Adds { name: cx.system(), needs: flow.space.minimum_gb(), recommends: flow.space.recommended_gb(), gets: orchard_flow::suggested_size(layout, &flow.space) });
    }
    disk
}

fn choose(cx: &Cx, layout: &Layout) -> Step {
    let (flow, answers) = (cx.flow, &cx.program.answers);
    let (os, name) = (cx.os(), cx.system());
    if flow.snapshot_busy() || flow.split_after_snapshot.is_some() {
        let now = if flow.renaming_snapshot { cx.says("Restarting your iPad without the snapshot") } else { "Removing the snapshot".to_owned() };
        return Step::waiting("snapshot", now);
    }
    let disk = disk(cx, layout);
    let asked = |mut step: Step| {
        if let Some(why) = &flow.snapshot_problem {
            step = step.notice(&format!("snapshot {why}"), format!("The snapshot wasn't removed: {why}"));
        }
        if let Some(why) = &flow.split_problem {
            step = step.notice(&format!("split {why}"), format!("{os} wasn't resized: {why}"));
        }
        step
    };
    // A size from the flags that was refused is no question to ask again.
    if let (Some(why), Some(Some(_))) = (&flow.split_problem, answers.split) {
        return Step::fails(Error::new(Code::Refused, format!("{os} wasn't resized: {why}")));
    }
    // Everything on it can go instead, where it starts without its own.
    if cx.local.split.erase {
        return Step::new(StepId::SplitErase, "split erase").ask(Ask::Erase { things: all_of(layout, os), notes: erase_notes(cx), above: None });
    }
    if !disk.has_room() {
        if flow.whole_ipad_offered() && !answers.no_split {
            let title = format!("{name} needs {} GB, more than {os} can spare", flow.space.minimum_gb());
            return Step::new(StepId::NoRoomToSplit, "split no room").ask(Ask::Pick { title, told: Vec::new(), names: vec![format!("Erase {os}"), "Leave".into()] });
        }
        let spare = disk.total.saturating_sub(disk.least(disk.removable));
        return Step::fails(Error::new(Code::Refused, format!("{name} needs {} GB, and {os} can spare {} GB", flow.space.minimum_gb(), in_gb(spare))).hint(cx.says("Delete some apps or files on your iPad, then install again.")));
    }
    // The size the flags give: no screen, only what it erases is asked.
    if let (Some(Some(new)), None) = (answers.split, &cx.local.split.marked) {
        let bytes = disk.total.saturating_sub(u64::from(new) * GB);
        let removing = disk.removable && (answers.remove_snapshot || bytes < disk.least(false));
        if bytes < disk.least(removing) {
            return Step::fails(Error::new(Code::InvalidInput, format!("{os} can spare {} GB, not {new}", in_gb(disk.total - disk.least(removing)))).hint("Nothing was changed."));
        }
        let going = disk.erased(removing);
        let flagged = flagged(answers, &disk);
        if !going.iter().all(|thing| flagged.contains(thing)) {
            return asked(Step::new(StepId::Split, "split named").ask(Ask::Erase { things: going, notes: Vec::new(), above: None }));
        }
        let mut step = Step::waiting("split given", format!("Resizing {os}")).sends(marks(cx, &disk, layout, bytes, removing));
        // The size as it was and as it goes, for what is said of it after.
        step.local = Some(Local { split: SplitAt { change: Some((disk.now, bytes)), ..cx.local.split.clone() }, ..cx.local.clone() });
        // Its own step where an app does it; the ramdisk's has none.
        if disk.whole {
            step = step.answered("split storage", "Storage", disk.change(bytes));
        }
        return step;
    }
    if cx.local.split.marked.is_some() && flow.split_problem.is_none() && flow.snapshot_problem.is_none() {
        // Approved: the flow does what the marks say.
        return Step::waiting("split approved", format!("Resizing {os}"));
    }
    let approved = cx.local.split.named.iter().cloned().chain(flagged(answers, &disk)).collect();
    asked(Step::new(StepId::Split, "split").ask(Ask::Storage { disk, from: cx.local.split.marked.clone(), approved }))
}

/// What the flags approve of what a size can erase, each only what it
/// names: the snapshot goes by --remove-snapshot alone, the partitions
/// after it by --yes or --erase-linux. The rest takes the typed word.
fn flagged(answers: &Answers, disk: &Storage) -> Vec<String> {
    let partitions = disk.erased(false);
    let snapshot: Vec<String> = disk.erased(true).into_iter().filter(|thing| !partitions.contains(thing)).collect();
    let mut named = Vec::new();
    if answers.remove_snapshot {
        named.extend(snapshot);
    }
    if answers.yes || answers.erase_linux {
        named.extend(partitions);
    }
    named
}

/// The events of an approved size: the mark, what goes with it, and on.
fn marks(cx: &Cx, disk: &Storage, layout: &Layout, bytes: u64, removing: bool) -> Vec<Event> {
    let mut events = vec![match disk.whole {
        true => Event::SetOmarchySize(disk.new_whole(bytes)),
        false => Event::SetIpadosBytes(bytes),
    }];
    if disk.removable {
        events.push(Event::MarkSnapshot(removing));
    }
    events.extend([Event::Approve(true), Event::Continue]);
    // Partitions after it: the flow asks once more for them, also where
    // the snapshot goes first.
    if !layout.outside.is_empty() {
        events.push(Event::Continue);
    }
    let _ = cx;
    events
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    let State::ChooseSplit { layout, .. } = &flow.state else {
        return if answer == Answer::Left { leave(cx) } else { Act::default() };
    };
    let disk = disk(cx, layout);
    let split = |split: SplitAt| Local { split, ..cx.local.clone() };
    match (step.id, answer) {
        (StepId::Split, Answer::Marked(at)) => {
            let events = marks(cx, &disk, layout, at.size.bytes, at.removing);
            let named = disk.erased(at.removing);
            let change = Some((disk.now, at.size.bytes));
            Act::send(events).with(split(SplitAt { marked: Some(at), named, change, ..cx.local.split.clone() }))
        }
        // The word for what a size from the flags erases.
        (StepId::Split, Answer::Word) => {
            let Some(Some(new)) = cx.program.answers.split else { return Act::default() };
            let bytes = disk.total.saturating_sub(u64::from(new) * GB);
            let removing = disk.removable && (cx.program.answers.remove_snapshot || bytes < disk.least(false));
            let marked = super::storage::Marked { size: super::split_bar::Chosen { bytes, ..Default::default() }, removing };
            let mut act = Act::send(marks(cx, &disk, layout, bytes, removing)).with(split(SplitAt { marked: Some(marked), named: disk.erased(removing), change: Some((disk.now, bytes)), ..cx.local.split.clone() }));
            if disk.whole {
                act = act.says("split storage", "Storage", &disk.change(bytes));
            }
            act
        }
        (StepId::NoRoomToSplit, Answer::Row(0)) => Act::local(split(SplitAt { erase: true, ..cx.local.split.clone() })),
        (StepId::SplitErase, Answer::Word) => Act::send([Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]),
        (StepId::SplitErase, Answer::Left) => Act::local(split(SplitAt { erase: false, ..cx.local.split.clone() })),
        (_, Answer::Left) | (StepId::NoRoomToSplit, _) => leave(cx),
        _ => Act::default(),
    }
}
