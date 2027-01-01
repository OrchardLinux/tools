//! "Choose a system": the list of systems, then the chosen one's version.
//! The lit row is the flow's: each move fetches that choice ahead.
use super::flow_view::{Act, Answer, Ask, Cx, End, Local, Step, StepId};
use orchard_cache::{Code, Error};
use orchard_flow::{Event, State};

const READING: &str = "Reading the list of systems";

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let State::ChooseSystem { device, selected, channel, .. } = &flow.state else { return Step::reading("system", READING) };
    if let Some(end) = problem(cx) {
        return Step::ends(end);
    }
    if flow.systems.is_empty() {
        return Step::reading("systems", READING);
    }
    let named = flow.only_system.is_some();
    let Some(system) = flow.systems.get(*selected) else { return Step::reading("systems", READING) };
    // A system that was named is no question: only its version is.
    if named || cx.local.version {
        let rows: Vec<(String, String)> = system.channels.iter().map(|offer| (offer.title.clone(), offer.description.clone().unwrap_or_default())).collect();
        let on = system.channels.iter().position(|offer| offer.channel == *channel).unwrap_or(0);
        let mut step = Step::new(StepId::Version, format!("version {}", system.id)).ask(Ask::Select { title: "Version".into(), rows, on });
        if named {
            step = step.answered(&format!("system {}", system.id), "System", system.name.clone());
        }
        return step;
    }
    let rows: Vec<(String, String, Option<String>)> = flow.systems.iter().map(|s| (s.name.clone(), String::new(), s.unavailable.tag(device.arm).map(str::to_owned))).collect();
    if rows.iter().all(|(.., off)| off.is_some()) {
        return Step::fails(Error::new(Code::Unsupported, "no system is available for this device yet"));
    }
    Step::new(StepId::System, "system").ask(Ask::List { title: "System".into(), rows, asks: Vec::new(), on: *selected })
}

/// Why no system can be chosen: orchard's list can't be read, or it
/// doesn't have what the flags name.
pub fn problem(cx: &Cx) -> Option<End> {
    let flow = cx.flow;
    let answers = &cx.program.answers;
    // A channel the named system doesn't have.
    if let (Some(system), Some(wanted)) = (flow.systems.first().filter(|_| flow.only_system.is_some()), &answers.channel) {
        if orchard_flow::Channel::parse(wanted).and_then(|wanted| system.named(wanted)).is_none() {
            let names: Vec<&str> = system.channels.iter().map(|offer| offer.channel.name()).collect();
            return Some(End::Failed(Error::new(Code::InvalidInput, format!("{} has no channel {wanted}", system.name)).hint(format!("It has: {}", names.join(", ")))));
        }
    }
    let why = flow.systems_problem.as_ref()?;
    // "orchard lists no system X (it lists a, b)".
    let listed = why.strip_prefix("orchard lists no system ").and_then(|rest| rest.strip_suffix(')')).and_then(|rest| rest.split_once(" (it lists "));
    Some(End::Failed(match listed {
        Some((id, known)) => Error::new(Code::InvalidInput, format!("there is no system {id}")).hint(format!("There are: {known}")),
        None if !flow.systems.is_empty() => Error::new(Code::InvalidInput, why.clone()),
        None => Error::new(Code::Network, "the list of systems couldn't be read").hint("Check this computer's internet connection and run this again."),
    }))
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    let State::ChooseSystem { selected, channel, .. } = &flow.state else { return Act::default() };
    let offered = |i: usize| flow.systems.get(*selected).and_then(|system| system.channels.get(i)).map(|offer| offer.channel);
    match (step.id, answer) {
        (StepId::System, Answer::Moved(i)) => Act::send([Event::SelectSystem(i)]),
        (StepId::System, Answer::Row(i)) => {
            let several = flow.systems.get(i).is_some_and(|system| system.channels.len() > 1) && flow.channel.is_none();
            let select = (i != *selected).then_some(Event::SelectSystem(i));
            match several {
                true => Act::send(select).with(Local { version: true, ..cx.local.clone() }),
                false => Act::send(select.into_iter().chain([Event::Continue])),
            }
        }
        (StepId::Version, Answer::Moved(i)) => Act::send(offered(i).map(Event::SetChannel)),
        (StepId::Version, Answer::Row(i)) => {
            let set = offered(i).filter(|taken| taken != channel).map(Event::SetChannel);
            Act::send(set.into_iter().chain([Event::Continue]))
        }
        (_, Answer::Left) => Act::left(),
        _ => Act::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::program;
    use super::super::flow_view::{Answers, Program};
    use super::*;
    use orchard_flow::{rules::Orchard, App, Channel, Flow, Offer, System};

    /// tools#439: the flag's dev or edge is the system's channel of either name.
    #[test]
    fn the_flags_dev_and_edge_are_the_same_channel() {
        let refused = |own: &[&str], asked: &str| {
            let channels = own.iter().map(|name| Offer::new(Channel::parse(name).unwrap(), Orchard::Dev)).collect();
            let system = System { id: "omarchy-a".into(), name: "Omarchy A".into(), formerly: Vec::new(), unavailable: Default::default(), channels };
            let flow = Flow { only_system: Some("omarchy-a".into()), systems: vec![system], ..Flow::new() };
            let program = Program { answers: Answers { channel: Some(asked.into()), ..Default::default() }, ..program(App::Installer) };
            problem(&Cx { flow: &flow, program: &program, local: &Local::default() }).is_some()
        };
        assert!(!refused(&["stable", "edge"], "dev"));
        assert!(!refused(&["stable", "dev"], "edge"));
        // One it really lacks is still refused.
        assert!(refused(&["stable", "edge"], "nightly"));
        assert!(refused(&["stable"], "dev"));
    }
}
