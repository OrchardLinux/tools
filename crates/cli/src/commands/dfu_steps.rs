//! The steps into DFU mode as one list: what to do with the buttons, the
//! lit row counting down. The steps and their times are the installers'
//! (`orchard_flow::recovery`); which row is lit and how far it is, the
//! flow says ([`super::step_dfu`]).
use super::prompts::{cells, ink, strong};
use super::term::{self, BLUE, GREEN, MUTED, SUB, TITLE, YELLOW};
use orchard_flow::recovery::{self, Part};
use orchard_flow::{for_device, Sequence};

/// The cells of a row's countdown.
const COUNT: usize = 20;

/// A row: what to do, and for how many seconds (0: no time of its own).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub secs: u32,
}

pub(super) fn rows(of: Vec<(Vec<Part>, Option<&'static str>)>) -> Vec<Row> {
    of.into_iter()
        .map(|(parts, time)| {
            let text: String = parts
                .into_iter()
                .map(|part| match part {
                    Part::Text(text) => for_device(&text.replace("this window", "this").replace(" together", "")).to_owned(),
                    Part::Button(name) => name.to_owned(),
                    Part::Start => "Press Enter to start".to_owned(),
                })
                .collect();
            Row { text, secs: time.map_or(0, |time| time.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)) }
        })
        .collect()
}

/// The buttons alone: the same list as the guided way, with a start and a
/// moment to get ready. Every row between them has a time to be lit for.
pub(super) fn by_hand(sequence: Sequence) -> Vec<Row> {
    let steps = rows(recovery::by_hand_rows(sequence));
    if sequence == Sequence::Cable {
        return steps;
    }
    let last = steps.len() - 1;
    let start = [Row { text: "Press Enter to start".into(), secs: 0 }, Row { text: "Get ready".into(), secs: recovery::GET_READY.as_secs() as u32 }];
    start.into_iter().chain(steps.into_iter().enumerate().map(|(i, row)| Row { secs: if i < last { row.secs.max(3) } else { 0 }, ..row })).collect()
}

/// The list: row `at` is lit, `done` of its time over (0 to 1). Only
/// colours, the seconds and the bar change; a note has its own row below.
pub(super) fn list(steps: &[Row], at: Option<usize>, done: f32, note: Option<&str>, room: usize) -> Vec<String> {
    let wide = steps.iter().map(|row| term::text_width(&row.text)).max().unwrap_or(0).min(room.saturating_sub(3));
    let mut shown: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let (lit, over) = (at == Some(i), at.is_some_and(|at| i < at));
            let mark = if over { ink(GREEN, "✓") } else { ink(if lit { BLUE } else { MUTED }, &(i + 1).to_string()) };
            let text = term::cut_end(&row.text, wide);
            let text = format!("{text}{}", " ".repeat(wide - term::text_width(&text)));
            let text = if lit { strong(TITLE, &text) } else { ink(if over { MUTED } else { SUB }, &text) };
            let mut line = format!("{mark}  {text}");
            // The number, the text, the seconds and the bar.
            let mut left = room.saturating_sub(3 + wide);
            if row.secs > 0 && !over && left >= 6 {
                let secs = if lit { (row.secs as f32 * (1. - done)).ceil() as u32 } else { row.secs };
                line += &format!("  {}", ink(if lit { TITLE } else { MUTED }, &format!("{secs:>2} s")));
                left -= 6;
                let bar = COUNT.min(left.saturating_sub(2));
                if lit && bar >= 5 {
                    line += &format!("  {}", cells((done * bar as f32) as usize, bar));
                }
            }
            line
        })
        .collect();
    if let Some(note) = note {
        shown.extend(term::wrap_spans(&[term::s(note, YELLOW)], room, 0).iter().map(|row| ink(YELLOW, &row.iter().map(|(text, _)| text.as_str()).collect::<String>())));
    }
    shown
}

/// The list with its fourth row half over, for a picture.
#[cfg(test)]
pub fn half_way(room: usize) -> Vec<String> {
    list(&by_hand(Sequence::HomePower), Some(3), 0.45, None, room)
}

/// Both ways as they are drawn, for the screens' own test.
#[cfg(test)]
pub fn shown_for_a_look(ui: &super::prompts::Ui) {
    let steps = by_hand(Sequence::HomePower);
    for (i, row) in steps.iter().enumerate() {
        for tenth in 0..10 {
            ui.step("DFU mode", |room| list(&steps, Some(i), if row.secs > 0 { tenth as f32 / 10. } else { 0. }, None, room));
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }
    ui.step_over("DFU mode", Some("Ready, let go of the buttons"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(rows: Vec<String>) -> Vec<String> {
        rows.iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect()
    }

    #[test]
    fn one_list_from_the_start_to_the_end() {
        let steps = rows(recovery::rows(Sequence::HomePower));
        assert_eq!(
            plain(list(&steps, Some(0), 0., None, 76)),
            ["1  Press Enter to start", "2  Get ready                            3 s", "3  Hold Home and Power                  4 s", "4  Let go of Power, keep holding Home  12 s", "5  Let go when this changes"]
        );
        assert_eq!(
            plain(list(&steps, Some(2), 0.5, None, 76)),
            ["✓  Press Enter to start", "✓  Get ready", "3  Hold Home and Power                  2 s  ██████████░░░░░░░░░░", "4  Let go of Power, keep holding Home  12 s", "5  Let go when this changes"]
        );
    }

    #[test]
    fn the_buttons_alone_have_a_start_and_a_time_each() {
        for sequence in [Sequence::HomePower, Sequence::VolumeDownSide, Sequence::VolumeSequence, Sequence::MenuPlayPause] {
            let steps = by_hand(sequence);
            assert_eq!((steps[0].text.as_str(), steps[1].text.as_str(), steps[1].secs), ("Press Enter to start", "Get ready", 3));
            assert!(steps[1..steps.len() - 1].iter().all(|row| row.secs >= 3) && steps.last().unwrap().secs == 0, "{steps:?}");
            assert_eq!(steps.last().unwrap().text, "Let go when this changes");
        }
        assert_eq!(by_hand(Sequence::HomePower)[2], Row { text: "Hold Home and Power".into(), secs: 10 });
        assert_eq!(by_hand(Sequence::Cable).len(), 3, "the power cord needs no start");
    }

    #[test]
    fn the_list_fits_a_narrow_window() {
        let steps = by_hand(Sequence::VolumeSequence);
        for room in [24usize, 40, 57, 76] {
            for row in plain(list(&steps, Some(4), 0.3, Some("That didn't work. Press Enter to try again."), room)) {
                assert!(term::text_width(&row) <= room, "{room}: {row}");
            }
        }
    }
}
