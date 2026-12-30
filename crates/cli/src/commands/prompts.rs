//! What a command shows and asks, in one look: cliclack's, in orchard's
//! colours. A question shrinks to its answer, what goes on turns on one line
//! that leaves nothing behind, and every line stands in the frame on the
//! left. The commands take these pieces and draw nothing of their own.
//!
//! The look is drawn here, by cliclack's theme; no prompt of the library
//! itself runs: one would hold the terminal until its answer.
//!
//! A person at the terminal gets this look, and every detail goes into the
//! run log only. A script gets one plain line per step and is asked nothing.
use super::split_bar::{self, Chosen, Ends, Press};
use super::storage::{self, Marked, Place, Storage};
use super::term::{self, Input, Term, Typed, BLUE, FG, GREEN, MUTED, RED, SUB, TITLE, TRACK, VIOLET, YELLOW};
use cliclack::{StringCursor, Theme, ThemeState};
use console::Style;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How a run ends that the person left at a question.
pub const LEFT: &str = "nothing was changed";
/// A choice's mark for the one to take, gone once it is chosen.
pub const RECOMMENDED: &str = " (recommended)";
/// The cells of a progress bar, where the terminal has the room.
const BAR: usize = 30;
const FRAMES: [&str; 4] = ["◒", "◐", "◓", "◑"];
/// What is typed to erase something.
const WORD: &str = "erase";

fn style(rgb: u32) -> Style {
    Style::new().true_color((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// TEXT in a colour.
pub fn ink(rgb: u32, text: &str) -> String {
    style(rgb).apply_to(text).to_string()
}

/// TEXT in a colour, bold.
pub fn strong(rgb: u32, text: &str) -> String {
    style(rgb).bold().apply_to(text).to_string()
}

/// COUNT of WIDTH cells in orchard's gradient.
pub fn cells(count: usize, width: usize) -> String {
    term::bar(count.min(width), width).iter().map(|(text, rgb)| ink(*rgb, text)).collect()
}

/// orchard's colours over cliclack's drawing. The hints always show, in one
/// column, and an answer drops its "(recommended)".
struct Look;

impl Theme for Look {
    fn bar_color(&self, state: &ThemeState) -> Style {
        style(match state {
            ThemeState::Active => BLUE,
            ThemeState::Cancel => RED,
            ThemeState::Submit => TRACK,
            ThemeState::Error(_) => YELLOW,
        })
    }
    fn state_symbol_color(&self, state: &ThemeState) -> Style {
        match state {
            ThemeState::Submit => style(GREEN),
            _ => self.bar_color(state),
        }
    }
    fn radio_symbol(&self, _: &ThemeState, selected: bool) -> String {
        if selected { ink(BLUE, "●") } else { ink(MUTED, "○") }
    }
    fn warning_symbol(&self) -> String {
        ink(YELLOW, "▲")
    }
    fn format_footer_with_message(&self, state: &ThemeState, message: &str) -> String {
        match state {
            ThemeState::Submit | ThemeState::Cancel => format!("{}\n", side(TRACK)),
            ThemeState::Error(why) => format!("{}\n", self.bar_color(state).apply_to(format!("└  {why}"))),
            _ => format!("{}\n", self.bar_color(state).apply_to(format!("└  {message}").trim_end())),
        }
    }
    fn format_select_item(&self, state: &ThemeState, selected: bool, label: &str, hint: &str) -> String {
        let bar = self.bar_color(state).apply_to("│");
        match state {
            // Left: the title says so alone.
            ThemeState::Submit if !selected => String::new(),
            ThemeState::Cancel => String::new(),
            ThemeState::Submit => format!("{bar}  {}\n", ink(SUB, label.trim_end().trim_end_matches(RECOMMENDED))),
            _ => format!("{bar}  {} {}   {}\n", self.radio_symbol(state, selected), ink(if selected { TITLE } else { SUB }, label), ink(MUTED, hint)),
        }
    }
}

/// The frame's left edge.
fn side(rgb: u32) -> String {
    ink(rgb, "│")
}

/// The block of a step that waits for the person: its title, its rows in
/// the frame, and the frame's end.
fn open(mark: &str, rgb: u32, title: &str, rows: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut block = vec![format!("{}  {title}", ink(rgb, mark))];
    block.extend(rows.into_iter().map(|row| format!("{}{row}", side(rgb))));
    block.push(ink(rgb, "└"));
    block
}

/// As [`open`], for a painted title and rows; `end` stands in the frame's
/// end, as a list says what is wrong there.
pub fn footed(title: &str, rows: Vec<String>, end: Option<&str>) -> Vec<String> {
    let rgb = if end.is_some() { YELLOW } else { BLUE };
    let mut block = open("◆", rgb, title, rows);
    if let (Some(end), Some(last)) = (end, block.last_mut()) {
        *last = ink(rgb, &format!("└  {end}"));
    }
    block
}

/// A try that failed, as a step of its own: why, and Enter for the next one.
/// `over`: as it stays, once that is pressed.
pub fn failed_rows(why: &str, over: bool, room: usize) -> Vec<String> {
    let title = strong(YELLOW, "That didn't work");
    let why = rich(why, FG, room.saturating_sub(3)).into_iter().map(|row| format!("  {row}"));
    if over {
        let rows = why.map(|row| format!("{}{row}", side(TRACK)));
        return [format!("{}  {title}", ink(YELLOW, "▲"))].into_iter().chain(rows).chain([side(TRACK)]).collect();
    }
    let keys = ink(MUTED, &term::cut_end("Enter try again · Esc cancel", room.saturating_sub(3)));
    open("▲", YELLOW, &title, why.chain([String::new(), format!("  {keys}")]))
}

/// A row of a list, as the lists draw theirs; the hint only where it fits.
pub fn choice_row(on: bool, name: &str, hint: &str, room: usize) -> String {
    let hint = if term::text_width(name) + term::text_width(hint) + 8 <= room { hint } else { "" };
    format!("  {} {}   {}", Look.radio_symbol(&ThemeState::Active, on), ink(if on { TITLE } else { SUB }, name), ink(MUTED, hint))
}

/// A step that is over: its title and its answer.
pub fn answer_rows(title: &str, answer: &str) -> Vec<String> {
    vec![format!("{}  {}", ink(GREEN, "◇"), strong(TITLE, title)), format!("{}  {}", side(TRACK), ink(SUB, answer)), side(TRACK)]
}

/// The frame's end and what stands below it ([`Ui::close`]).
fn closing(says: &str, commands: &[(&str, String)], note: &str, room: usize) -> Vec<String> {
    let text = |text: &str, rgb| match text {
        "" => vec![],
        text => [String::new()].into_iter().chain(rich(text, rgb, room.saturating_sub(3)).into_iter().map(|row| format!("   {row}"))).collect(),
    };
    let widest = commands.iter().map(|(what, _)| term::text_width(what)).max().unwrap_or(0);
    let rows = commands.iter().map(|(what, run)| format!("   {}   {}", ink(SUB, &format!("{what:<widest$}")), ink(BLUE, run)));
    let gap = (!commands.is_empty()).then(String::new);
    [vec![side(TRACK).replace('│', "└")], text(says, TITLE), gap.into_iter().chain(rows).collect(), text(note, MUTED), vec![String::new()]].concat()
}

/// TEXT in rows of at most ROOM columns, `**words**` in bold.
fn rich(text: &str, rgb: u32, room: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut bold = false;
    for row in term::wrap_spans(&[term::s(text, rgb)], room, 0) {
        let row: String = row.into_iter().map(|(text, _)| text).collect();
        let mut painted = String::new();
        for (i, part) in row.split("**").enumerate() {
            if i > 0 {
                bold = !bold;
            }
            if !part.is_empty() {
                painted += &if bold { strong(rgb, part) } else { ink(rgb, part) };
            }
        }
        rows.push(painted);
    }
    rows
}

/// A path after its label, in rows of at most ROOM columns: broken after
/// a `/` where it is longer, so that every row stays in the frame.
fn path_rows(label: &str, path: &str, room: usize) -> Vec<String> {
    let mut rows = vec![label.to_owned()];
    let mut piece = String::new();
    for ch in path.chars() {
        piece.push(ch);
        if ch == '/' || term::text_width(&piece) >= room {
            let row = rows.last_mut().expect("one row");
            if term::text_width(row) + term::text_width(&piece) > room && !row.is_empty() && row.as_str() != label {
                rows.push(String::new());
            }
            rows.last_mut().expect("one row").push_str(&piece);
            piece.clear();
        }
    }
    let row = rows.last_mut().expect("one row");
    if term::text_width(row) + term::text_width(&piece) > room && row.as_str() != label {
        rows.push(piece);
    } else {
        row.push_str(&piece);
    }
    rows
}

/// Steps for the person, with their numbers; `**words**` are bold.
pub fn numbered(steps: &[String], room: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        for (n, row) in rich(step, SUB, room.saturating_sub(3)).into_iter().enumerate() {
            let mark = if n == 0 { ink(BLUE, &(i + 1).to_string()) } else { " ".to_owned() };
            rows.push(format!("{mark}  {row}"));
        }
    }
    rows
}

/// "2 minutes", as a person says it.
pub fn spoken(time: Duration) -> String {
    let count = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    match time.as_secs() {
        secs @ 0..=89 => count(secs.max(1), "second"),
        secs => count((secs + 30) / 60, "minute"),
    }
}

/// A key at a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    /// Esc or Ctrl-D, or the terminal is gone.
    Leave,
    Up,
    Down,
    Left,
    Right,
    /// A character typed, and one taken back.
    Char(char),
    Back,
    /// The Delete key: the character after the mark, or as Backspace
    /// where the mark stands at the end.
    Delete,
    Tab,
    /// Shift with left and right.
    ShiftLeft,
    ShiftRight,
    Home,
    End,
    Other,
    /// None within the wait.
    Nothing,
}

/// The key of bytes from the terminal: `first`, and what `next` gives of an
/// arrow key's sequence or of a character's bytes (None once nothing follows
/// at once).
pub fn key_of(first: u8, next: &mut dyn FnMut() -> Option<u8>) -> Key {
    match first {
        b'\r' | b'\n' => Key::Enter,
        3 | 4 => Key::Leave,
        0x1b => {
            let mut seq = Vec::new();
            while seq.len() < 8 {
                match next() {
                    Some(b) => {
                        seq.push(b);
                        if seq.len() > 1 && (b.is_ascii_alphabetic() || b == b'~') {
                            break;
                        }
                    }
                    None => break,
                }
            }
            match seq.as_slice() {
                // Esc itself.
                [] => Key::Leave,
                [b'[' | b'O', b'A'] => Key::Up,
                [b'[' | b'O', b'B'] => Key::Down,
                [b'[' | b'O', b'C'] => Key::Right,
                [b'[' | b'O', b'D'] => Key::Left,
                [b'[', b'1', b';', _, b'D'] => Key::ShiftLeft,
                [b'[', b'1', b';', _, b'C'] => Key::ShiftRight,
                [b'[' | b'O', b'H'] | [b'[', b'1', b'~'] => Key::Home,
                [b'[' | b'O', b'F'] | [b'[', b'4', b'~'] => Key::End,
                [b'[', b'3', b'~'] => Key::Delete,
                _ => Key::Other,
            }
        }
        b'\t' => Key::Tab,
        0x7f | 8 => Key::Back,
        b' '..=b'~' => Key::Char(first as char),
        // A character of several bytes, all of which are there.
        0xc2..=0xf4 => {
            let mut bytes = vec![first];
            let more = match first {
                0xf0.. => 3,
                0xe0.. => 2,
                _ => 1,
            };
            bytes.extend((0..more).map_while(|_| next()));
            std::str::from_utf8(&bytes).ok().and_then(|text| text.chars().next()).map_or(Key::Other, Key::Char)
        }
        _ => Key::Other,
    }
}

/// The next key within WAIT, read to its sequence's end. Err: the terminal
/// is gone.
fn key_within(input: &Input, wait: Duration) -> Result<Key, Gone> {
    match input.typed(wait) {
        Typed::Nothing => Ok(Key::Nothing),
        Typed::Gone => Err(Gone),
        Typed::Byte(byte) => Ok(key_of(byte, &mut || match input.typed(Duration::from_millis(30)) {
            Typed::Byte(byte) => Some(byte),
            _ => None,
        })),
    }
}

/// The terminal is gone: nobody answers any more.
struct Gone;

/// A question as the one loop asks it ([`Ui::ask`]): its rows, what a key
/// makes of it, and what stays of it. Nothing in it waits or reads keys, so
/// what goes on beside it can end it or change what it shows.
pub trait Widget {
    type Answer;
    /// Its rows, in a terminal of ROOM columns.
    fn rows(&self, room: usize) -> Vec<String>;
    /// Where the terminal's own cursor stands in them: so many rows above
    /// the line under them, in this column (from 1). None: no cursor.
    fn cursor(&self) -> Option<(usize, usize)> {
        None
    }
    /// A key; None: still open.
    fn press(&mut self, key: Key) -> Option<Self::Answer>;
    /// The answer once the terminal is gone.
    fn gone(&mut self) -> Self::Answer;
    /// The rows that stay once it is over; none: what comes next is drawn
    /// in its place. `answer` None: it ended unanswered (what it asked about
    /// went away).
    fn closed(&self, answer: Option<&Self::Answer>, room: usize) -> Vec<String>;
    /// Ctrl-C is a key of this question (it leaves it), not the run's end.
    fn takes_ctrl_c(&self) -> bool {
        false
    }
}

/// What goes on beside a question says after each look at it ([`Ui::ask`]).
// Only a loop with something beside the question says the last two.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pump {
    /// Nothing changed.
    Idle,
    /// What the question shows changed: draw it again.
    Redraw,
    /// What it asked about went away: it ends unanswered.
    Moot,
}

/// The rows of a step the person left, or that went away.
pub fn left_rows(title: &str) -> Vec<String> {
    vec![format!("{}  {}", ink(RED, "■"), strong(TITLE, title)), side(TRACK)]
}

/// The systems or the like of a step: one of its rows; None: left.
pub struct List {
    title: String,
    /// A name, a hint, and why it can't be taken.
    rows: Vec<(String, String, Option<String>)>,
    /// Rows with a question of their own: taking one leaves nothing behind.
    asks: Vec<usize>,
    on: usize,
}

impl List {
    /// Rows shown at once; a longer list moves under the mark.
    const SHOWN: usize = 12;

    /// None where no row can be taken.
    pub fn new(title: &str, rows: &[(String, String, Option<String>)]) -> Option<List> {
        let on = rows.iter().position(|row| row.2.is_none())?;
        Some(List { title: title.to_owned(), rows: rows.to_vec(), asks: Vec::new(), on })
    }

    /// The rows `asks` have a question of their own, which can lead back here.
    pub fn asking(mut self, asks: &[usize]) -> List {
        self.asks = asks.to_vec();
        self
    }

    /// With row `on` lit to begin with, where it can be taken.
    pub fn at(mut self, on: usize) -> List {
        if on < self.rows.len() && self.can(on) {
            self.on = on;
        }
        self
    }

    /// The lit row.
    pub fn on(&self) -> usize {
        self.on
    }

    fn can(&self, i: usize) -> bool {
        self.rows[i].2.is_none()
    }
}

impl Widget for List {
    type Answer = Option<usize>;

    fn rows(&self, room: usize) -> Vec<String> {
        let names = self.rows.iter().map(|(name, ..)| term::text_width(name)).max().unwrap_or(0);
        let left = room.saturating_sub(names + 8);
        let from = self.on.saturating_sub(List::SHOWN / 2).min(self.rows.len().saturating_sub(List::SHOWN));
        let rows = self.rows.iter().enumerate().skip(from).take(List::SHOWN).map(|(i, (name, hint, off))| {
            let hint = term::cut_end(off.as_ref().unwrap_or(hint), left);
            let name = format!("{name}{}", " ".repeat(names - term::text_width(name)));
            let (mark, name) = match (off, i == self.on) {
                (Some(_), _) => (ink(TRACK, "·"), ink(MUTED, &name)),
                (None, on) => (Look.radio_symbol(&ThemeState::Active, on), ink(if on { TITLE } else { SUB }, &name)),
            };
            format!("  {mark} {name}   {}", ink(MUTED, &hint))
        });
        open("◆", BLUE, &strong(TITLE, &self.title), rows)
    }

    fn press(&mut self, key: Key) -> Option<Option<usize>> {
        match key {
            Key::Up => self.on = (0..self.on).rev().find(|i| self.can(*i)).unwrap_or(self.on),
            Key::Down | Key::Tab => self.on = (self.on + 1..self.rows.len()).find(|i| self.can(*i)).unwrap_or(self.on),
            Key::Enter => return Some(Some(self.on)),
            Key::Leave => return Some(None),
            _ => {}
        }
        None
    }

    fn gone(&mut self) -> Option<usize> {
        None
    }

    fn closed(&self, answer: Option<&Option<usize>>, room: usize) -> Vec<String> {
        match answer {
            Some(Some(on)) if self.asks.contains(on) => vec![],
            Some(Some(on)) => {
                shown(&format!("{}: {}", self.title, self.rows[*on].0));
                answer_rows(&self.title, &term::cut_end(&self.rows[*on].0, room.saturating_sub(3)))
            }
            Some(None) | None => {
                shown(&format!("{}: {}", self.title, if answer.is_some() { "left" } else { "no longer asked" }));
                left_rows(&self.title)
            }
        }
    }
}

/// One of a few rows, each a name and a hint in its own column, which
/// shrinks to the name that was taken: drawn by the theme row for row as
/// cliclack's own list was, whose place it takes. None: left.
pub struct Select {
    title: String,
    rows: Vec<(String, String)>,
    on: usize,
}

impl Select {
    /// None without rows.
    pub fn new(title: &str, rows: &[(String, String)]) -> Option<Select> {
        (!rows.is_empty()).then(|| Select { title: title.to_owned(), rows: rows.to_vec(), on: 0 })
    }

    /// With row `on` lit to begin with.
    pub fn at(mut self, on: usize) -> Select {
        self.on = on.min(self.rows.len() - 1);
        self
    }

    /// The lit row.
    pub fn on(&self) -> usize {
        self.on
    }

    /// The whole of it in a state, as cliclack puts a list together.
    fn frame(&self, state: &ThemeState, room: usize) -> Vec<String> {
        let names = self.rows.iter().map(|(name, _)| term::text_width(name)).max().unwrap_or(0);
        let left = room.saturating_sub(names + 8);
        let rows: String = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, (name, hint))| {
                let name = format!("{name}{}", " ".repeat(names - term::text_width(name)));
                Look.format_select_item(state, i == self.on, &name, &if left < 4 { String::new() } else { term::cut_end(hint, left) })
            })
            .collect();
        (Look.format_header(state, &strong(TITLE, &self.title)) + &rows + &Look.format_footer(state)).lines().map(str::to_owned).collect()
    }
}

impl Widget for Select {
    type Answer = Option<usize>;

    fn rows(&self, room: usize) -> Vec<String> {
        self.frame(&ThemeState::Active, room)
    }

    fn press(&mut self, key: Key) -> Option<Option<usize>> {
        match key {
            Key::Up | Key::Left | Key::Char('k' | 'h') => self.on = self.on.saturating_sub(1),
            Key::Down | Key::Right | Key::Char('j' | 'l') => self.on = (self.on + 1).min(self.rows.len() - 1),
            Key::Enter => return Some(Some(self.on)),
            Key::Leave => return Some(None),
            _ => {}
        }
        None
    }

    fn gone(&mut self) -> Option<usize> {
        None
    }

    fn closed(&self, answer: Option<&Option<usize>>, room: usize) -> Vec<String> {
        shown(&format!("{}: {}", self.title, answer.copied().flatten().map_or("left", |on| &self.rows[on].0)));
        self.frame(if answer.copied().flatten().is_some() { &ThemeState::Submit } else { &ThemeState::Cancel }, room)
    }

    fn takes_ctrl_c(&self) -> bool {
        true
    }
}

/// A line of text, or a secret typed unseen, with the mark where the next
/// key goes: drawn by the theme as cliclack's own input was, whose place it
/// takes. `check` says what is wrong with it, and it stays to be changed.
/// None: left.
pub struct Line<'a> {
    title: String,
    secret: bool,
    typed: StringCursor,
    /// What was wrong with it at the last Enter.
    wrong: Option<String>,
    check: Box<dyn Fn(&str) -> std::result::Result<(), String> + 'a>,
}

impl<'a> Line<'a> {
    pub fn new(title: &str, check: impl Fn(&str) -> std::result::Result<(), String> + 'a) -> Line<'a> {
        Line { title: title.to_owned(), secret: false, typed: StringCursor::default(), wrong: None, check: Box::new(check) }
    }

    /// As [`Line::new`], typed unseen; it reaches no log, a wrong one neither.
    pub fn secret(title: &str, check: impl Fn(&str) -> std::result::Result<(), String> + 'a) -> Line<'a> {
        Line { secret: true, ..Line::new(title, check) }
    }

    /// What was typed wasn't taken, and why: it is typed anew.
    pub fn refused(&mut self, why: &str) {
        self.typed = StringCursor::default();
        self.wrong = Some(why.to_owned());
    }

    /// The whole of it in a state, as cliclack puts an input together.
    fn frame(&self, state: &ThemeState) -> Vec<String> {
        let mut shown = self.typed.clone();
        if self.secret {
            shown.iter_mut().for_each(|c| *c = '•');
        }
        let typed = match !self.secret && self.typed.is_empty() {
            true => Look.format_placeholder(state, &StringCursor::default()),
            false => Look.format_input(state, &shown),
        };
        (Look.format_header(state, &strong(TITLE, &self.title)) + &typed + &Look.format_footer(state)).lines().map(str::to_owned).collect()
    }
}

impl Widget for Line<'_> {
    type Answer = Option<String>;

    fn rows(&self, _: usize) -> Vec<String> {
        self.frame(&self.wrong.clone().map_or(ThemeState::Active, ThemeState::Error))
    }

    fn press(&mut self, key: Key) -> Option<Option<String>> {
        if key != Key::Nothing {
            self.wrong = None;
        }
        match key {
            Key::Char(c) => self.typed.insert(c),
            Key::Back => self.typed.delete_left(),
            Key::Delete => self.typed.delete_right(),
            Key::Left => self.typed.move_left(),
            Key::Right => self.typed.move_right(),
            Key::Home => self.typed.move_home(),
            Key::End => self.typed.move_end(),
            Key::Enter => {
                let typed = self.typed.to_string();
                if self.secret {
                    // Before anything is done with it, a wrong one too.
                    orchard_cache::runlog::secret(&typed);
                }
                match if typed.is_empty() { Err("Input required".to_owned()) } else { (self.check)(&typed) } {
                    Ok(()) => return Some(Some(typed)),
                    // A secret that wasn't taken is typed anew: what stood
                    // there can't be seen, and more typed behind it is wrong
                    // again.
                    Err(why) if self.secret => self.refused(&why),
                    Err(why) => self.wrong = Some(why),
                }
            }
            Key::Leave => return Some(None),
            _ => {}
        }
        None
    }

    fn gone(&mut self) -> Option<String> {
        None
    }

    fn closed(&self, answer: Option<&Option<String>>, _: usize) -> Vec<String> {
        let given = answer.is_some_and(|answer| answer.is_some());
        shown(&format!("{}: {}", self.title, match (given, self.secret) {
            (false, _) => "left",
            (true, true) => "(hidden)",
            (true, false) => "(typed)",
        }));
        self.frame(if given { &ThemeState::Submit } else { &ThemeState::Cancel })
    }

    fn takes_ctrl_c(&self) -> bool {
        true
    }
}

/// A short list that leaves nothing behind, below the rows `above`: what
/// comes of it says the answer. With paragraphs under the question it is a
/// warning, and the last of them is what matters. None: Esc.
pub struct Pick {
    above: Vec<String>,
    title: String,
    told: Vec<String>,
    names: Vec<String>,
    on: usize,
}

impl Pick {
    pub fn new(above: &[String], title: &str, told: &[String], names: &[&str]) -> Pick {
        Pick { above: above.to_vec(), title: title.to_owned(), told: told.to_vec(), names: names.iter().map(|name| (*name).to_owned()).collect(), on: 0 }
    }
}

impl Widget for Pick {
    type Answer = Option<usize>;

    fn rows(&self, room: usize) -> Vec<String> {
        let room = room.saturating_sub(4);
        let rows = self.names.iter().enumerate().map(|(i, name)| format!("  {} {}", Look.radio_symbol(&ThemeState::Active, i == self.on), ink(if i == self.on { TITLE } else { SUB }, name)));
        let block = match self.told.split_last() {
            None => open("◆", BLUE, &strong(TITLE, &self.title), rows),
            Some((last, before)) => {
                let before = before.iter().map(|text| rich(text, FG, room));
                let told = before.chain([rich(&format!("**{last}**"), YELLOW, room)]).flat_map(|text| text.into_iter().map(|row| format!("  {row}")).chain([String::new()]));
                open("▲", YELLOW, &strong(YELLOW, &self.title), told.chain(rows))
            }
        };
        [self.above.clone(), block].concat()
    }

    fn press(&mut self, key: Key) -> Option<Option<usize>> {
        match split_bar::of(key) {
            Press::Enter => {
                shown(&format!("{} {}", self.title, self.names[self.on]));
                return Some(Some(self.on));
            }
            Press::Leave => return Some(None),
            // Up and down, as split_bar names them.
            Press::FarRight | Press::Left => self.on = self.on.saturating_sub(1),
            Press::FarLeft | Press::Right => self.on = (self.on + 1).min(self.names.len() - 1),
            _ => {}
        }
        None
    }

    fn gone(&mut self) -> Option<usize> {
        None
    }

    fn closed(&self, _: Option<&Option<usize>>, _: usize) -> Vec<String> {
        vec![]
    }
}

/// The word typed for `things` to go, below the rows `above`; `notes`: what
/// to know before, in rows of their own. False: Esc, and what asked takes
/// this one's place.
pub struct Erase {
    above: Vec<String>,
    things: Vec<String>,
    notes: Vec<String>,
    text: String,
    /// What was wrong with what was typed.
    said: Option<String>,
}

impl Erase {
    pub fn new(above: &[String], things: &[String], notes: &[String]) -> Erase {
        Erase { above: above.to_vec(), things: things.to_vec(), notes: notes.to_vec(), text: String::new(), said: None }
    }

    /// The title, and the things in rows of their own where they are several.
    fn named(&self) -> (String, &[String]) {
        match self.things.as_slice() {
            [one] => (format!("This erases {one}"), &[]),
            many => ("This erases".to_owned(), many),
        }
    }
}

impl Widget for Erase {
    type Answer = bool;

    fn rows(&self, room: usize) -> Vec<String> {
        let room = room.saturating_sub(4);
        let (title, list) = self.named();
        let mut rows: Vec<String> = list.iter().map(|thing| format!("  {}", ink(RED, &term::cut_end(thing, room)))).collect();
        for note in &self.notes {
            rows.push(String::new());
            rows.extend(rich(note, FG, room).into_iter().map(|row| format!("  {row}")));
        }
        if !self.notes.is_empty() {
            rows.push(String::new());
        }
        rows.push(format!("  {} {} {} {}", ink(FG, "Type"), strong(TITLE, WORD), ink(FG, "to continue:"), ink(TITLE, &self.text)));
        rows.push(format!("  {}", self.said.as_ref().map_or_else(|| ink(MUTED, "Esc goes back"), |said| ink(YELLOW, said))));
        [self.above.clone(), open("▲", RED, &strong(RED, &title), rows)].concat()
    }

    fn cursor(&self) -> Option<(usize, usize)> {
        Some((3, "│  Type  to continue: ".chars().count() + WORD.len() + self.text.len() + 1))
    }

    fn press(&mut self, key: Key) -> Option<bool> {
        match key {
            Key::Back | Key::Delete => {
                self.text.pop();
            }
            Key::Char(c @ ' '..='~') if self.text.len() < 12 => self.text.push(c),
            Key::Enter if self.text.trim().eq_ignore_ascii_case(WORD) => return Some(true),
            Key::Enter => {
                self.said = Some(match self.text.trim() {
                    "" => format!("Type {WORD}, or press Esc to go back"),
                    typed => format!("\"{typed}\" doesn't match, try again"),
                });
                self.text.clear();
            }
            Key::Leave => return Some(false),
            _ => {}
        }
        None
    }

    fn gone(&mut self) -> bool {
        false
    }

    fn closed(&self, answer: Option<&bool>, _: usize) -> Vec<String> {
        if answer != Some(&true) {
            return vec![];
        }
        let (title, list) = self.named();
        shown(&format!("This erases {}: approved", self.things.join(", ")));
        let mut rows = self.above.clone();
        rows.push(format!("{}  {}", ink(GREEN, "◇"), strong(TITLE, &title)));
        rows.extend(list.iter().map(|thing| format!("{}  {}", side(TRACK), ink(SUB, thing))));
        if list.is_empty() {
            rows.push(format!("{}  {}", side(TRACK), ink(SUB, WORD)));
        }
        rows.push(side(TRACK));
        rows
    }
}

/// The last question before something is done: one of two, or the word.
enum Sure {
    Pick(Pick),
    Erase(Erase),
    /// Nothing changes: nothing to ask, and these rows stay.
    Nothing(Vec<String>),
}

impl Sure {
    fn rows(&self, room: usize) -> Vec<String> {
        match self {
            Sure::Pick(pick) => pick.rows(room),
            Sure::Erase(erase) => erase.rows(room),
            Sure::Nothing(rows) => rows.clone(),
        }
    }

    /// Whether it is done; None: still open.
    fn press(&mut self, key: Key) -> Option<bool> {
        match self {
            Sure::Pick(pick) => pick.press(key).map(|on| on == Some(0)),
            Sure::Erase(erase) => erase.press(key),
            Sure::Nothing(_) => Some(true),
        }
    }

    /// What stays once it is done.
    fn done(&self, room: usize) -> Vec<String> {
        match self {
            Sure::Pick(pick) => pick.above.clone(),
            Sure::Erase(erase) => erase.closed(Some(&true), room),
            Sure::Nothing(rows) => rows.clone(),
        }
    }
}

/// Which of a storage screen's questions is open.
enum Stage {
    Screen,
    /// Whether the person really leaves.
    Leaving(Pick),
    Sure(Sure),
}

/// The device's storage, what the person marks on it, and the last question
/// before it is done; None where they leave. Every question after the
/// storage goes back to it, with the marks as they were.
pub struct StorageAsk<'a> {
    disk: &'a Storage,
    at: Marked,
    /// What may go already.
    approved: Box<dyn Fn(&[String]) -> bool + 'a>,
    coloured: bool,
    stage: Stage,
}

impl<'a> StorageAsk<'a> {
    /// `from`: the marks to begin with. `coloured`: [`Ui::coloured`].
    pub fn new(disk: &'a Storage, from: Option<Marked>, approved: impl Fn(&[String]) -> bool + 'a, coloured: bool) -> StorageAsk<'a> {
        StorageAsk { disk, at: from.unwrap_or_else(|| disk.start()), approved: Box::new(approved), coloured, stage: Stage::Screen }
    }
}

impl Widget for StorageAsk<'_> {
    type Answer = Option<Marked>;

    fn rows(&self, room: usize) -> Vec<String> {
        match &self.stage {
            Stage::Leaving(pick) => return pick.rows(room),
            Stage::Sure(sure) => return sure.rows(room),
            Stage::Screen => {}
        }
        let room = room.saturating_sub(1);
        let size = format!("{} GB", split_bar::in_gb(self.disk.total));
        let rows = storage::screen(self.disk, &self.at, room).into_iter().map(|line| if self.coloured { line.painted } else { line.plain });
        let mut title = format!("{}  {}", strong(TITLE, "Storage"), ink(MUTED, &size));
        if let Some(note) = &self.at.size.note {
            let left = room.saturating_sub("◆  Storage    ".chars().count() + size.len());
            title += &format!("  {}", ink(YELLOW, &term::cut_end(note, left)));
        }
        open("◆", BLUE, &title, rows)
    }

    fn cursor(&self) -> Option<(usize, usize)> {
        match &self.stage {
            Stage::Sure(Sure::Erase(erase)) => erase.cursor(),
            _ => None,
        }
    }

    fn press(&mut self, key: Key) -> Option<Option<Marked>> {
        let disk = self.disk;
        match &mut self.stage {
            Stage::Screen => {
                let (marked, ends) = storage::pressed(disk, &self.at, key);
                self.at = marked;
                match ends {
                    Some(Ends::Taken(bytes)) => {
                        self.at.size = Chosen { bytes, ..Default::default() };
                        let above = answer_rows("Storage", &disk.change(bytes));
                        let going = disk.erased(self.at.removing);
                        if !going.is_empty() && !(self.approved)(&going) {
                            self.stage = Stage::Sure(Sure::Erase(Erase::new(&above, &going, &[])));
                        } else if bytes == disk.now && !self.at.removing && disk.parts.is_empty() {
                            self.stage = Stage::Sure(Sure::Nothing(above));
                            return Some(Some(self.at.clone()));
                        } else {
                            self.stage = Stage::Sure(Sure::Pick(Pick::new(&above, &disk.question(bytes), &[], &["Resize", "Go back"])));
                        }
                    }
                    // Leaving gives up the whole way into the ramdisk: asked
                    // once more.
                    Some(Ends::Left) => self.stage = Stage::Leaving(Pick::new(&[], "Leave without resizing?", &[], &["Go back", &format!("Restart into {}", disk.os)])),
                    None => {}
                }
            }
            Stage::Leaving(pick) => match pick.press(key)? {
                Some(1) => return Some(None),
                _ => self.stage = Stage::Screen,
            },
            Stage::Sure(sure) => match sure.press(key)? {
                true => return Some(Some(self.at.clone())),
                false => self.stage = Stage::Screen,
            },
        }
        None
    }

    fn gone(&mut self) -> Option<Marked> {
        None
    }

    fn closed(&self, answer: Option<&Option<Marked>>, room: usize) -> Vec<String> {
        match (answer, &self.stage) {
            (Some(Some(at)), Stage::Sure(sure)) => {
                shown(&format!("Storage: {}", self.disk.change(at.size.bytes)));
                sure.done(room)
            }
            _ => {
                shown("Storage: left");
                left_rows("Storage")
            }
        }
    }
}

/// Where a system goes, with what stays and what is erased, and the last
/// question before it is installed.
pub struct PlaceAsk<'a> {
    place: &'a Place,
    coloured: bool,
    stage: Stage,
    /// What it erases is asked for by what comes after it, not here.
    erase_after: bool,
}

impl<'a> PlaceAsk<'a> {
    /// `coloured`: [`Ui::coloured`].
    pub fn new(place: &'a Place, coloured: bool) -> PlaceAsk<'a> {
        PlaceAsk { place, coloured, stage: Stage::Screen, erase_after: false }
    }

    /// As this one, where what it erases has its own question afterwards
    /// (the flow's): Enter on a storage that erases something is the answer.
    pub fn erase_asked_after(mut self) -> PlaceAsk<'a> {
        self.erase_after = true;
        self
    }
}

impl Widget for PlaceAsk<'_> {
    type Answer = Placed;

    fn rows(&self, room: usize) -> Vec<String> {
        match &self.stage {
            Stage::Leaving(pick) => return pick.rows(room),
            Stage::Sure(sure) => return sure.rows(room),
            Stage::Screen => {}
        }
        let title = format!("{}  {}", strong(TITLE, "Storage"), ink(MUTED, &format!("{} GB", self.place.total)));
        let rows = self.place.screen(room.saturating_sub(1)).into_iter().map(|line| if self.coloured { line.painted } else { line.plain });
        open("◆", BLUE, &title, rows)
    }

    fn cursor(&self) -> Option<(usize, usize)> {
        match &self.stage {
            Stage::Sure(Sure::Erase(erase)) => erase.cursor(),
            _ => None,
        }
    }

    fn press(&mut self, key: Key) -> Option<Placed> {
        let place = self.place;
        match &mut self.stage {
            Stage::Screen => match key {
                Key::Enter if self.erase_after && !place.erased().is_empty() => return Some(Placed::Install),
                Key::Enter => {
                    let above = answer_rows("Storage", &place.answer());
                    let going = place.erased();
                    self.stage = Stage::Sure(match going.is_empty() {
                        true => Sure::Pick(Pick::new(&above, &format!("Install {}?", place.name), &[], &["Install", "Go back"])),
                        false => Sure::Erase(Erase::new(&above, &going, &[])),
                    });
                }
                Key::Char('r' | 'R') if place.resizable && place.now > 0 => return Some(Placed::Resize),
                // Its question is the caller's, over this screen.
                Key::Char('e' | 'E') if place.erasable && place.now > 0 => return Some(Placed::Erase),
                Key::Leave => self.stage = Stage::Leaving(Pick::new(&[], "Leave without installing?", &[], &["Go back", "Leave"])),
                _ => {}
            },
            Stage::Leaving(pick) => match pick.press(key)? {
                Some(1) => return Some(Placed::Leave),
                _ => self.stage = Stage::Screen,
            },
            Stage::Sure(sure) => match sure.press(key)? {
                true => return Some(Placed::Install),
                false => self.stage = Stage::Screen,
            },
        }
        None
    }

    fn gone(&mut self) -> Placed {
        Placed::Leave
    }

    fn closed(&self, answer: Option<&Placed>, room: usize) -> Vec<String> {
        match (answer, &self.stage) {
            (Some(Placed::Install), Stage::Sure(sure)) => {
                shown(&format!("Storage: {}", self.place.answer()));
                sure.done(room)
            }
            // What it erases is asked next, with this step's answer above it.
            (Some(Placed::Install), _) => vec![],
            (Some(Placed::Resize), _) => {
                let answer = format!("Resize {}", self.place.os);
                shown(&format!("Storage: {answer}"));
                answer_rows("Storage", &term::cut_end(&answer, room.saturating_sub(3)))
            }
            (Some(Placed::Erase), _) => vec![],
            _ => {
                shown("Storage: left");
                left_rows("Storage")
            }
        }
    }
}

/// What the person does away from this computer: rows drawn by what goes on
/// beside them, until Enter (true), Esc (false) or their end.
// The install's one loop asks with it; the commands with loops of their own
// draw theirs with `Ui::step`.
#[allow(dead_code)]
pub struct Steps<'a> {
    title: String,
    /// The rows in so many columns.
    rows: Box<dyn Fn(usize) -> Vec<String> + 'a>,
    /// Whether Enter answers it; else it only waits.
    pub enter: bool,
    /// What stands as its answer.
    pub answer: String,
}

#[allow(dead_code)]
impl<'a> Steps<'a> {
    pub fn new(title: &str, rows: impl Fn(usize) -> Vec<String> + 'a) -> Steps<'a> {
        Steps { title: title.to_owned(), rows: Box::new(rows), enter: true, answer: "Ready".to_owned() }
    }

    /// Other rows, as the step went on.
    pub fn set(&mut self, rows: impl Fn(usize) -> Vec<String> + 'a) {
        self.rows = Box::new(rows);
    }
}

impl Widget for Steps<'_> {
    type Answer = bool;

    fn rows(&self, room: usize) -> Vec<String> {
        open("◆", BLUE, &strong(TITLE, &self.title), (self.rows)(room.saturating_sub(3)).into_iter().map(|row| format!("  {row}")))
    }

    fn press(&mut self, key: Key) -> Option<bool> {
        match key {
            Key::Enter if self.enter => Some(true),
            Key::Leave => Some(false),
            _ => None,
        }
    }

    fn gone(&mut self) -> bool {
        false
    }

    fn closed(&self, answer: Option<&bool>, room: usize) -> Vec<String> {
        match answer {
            Some(true) => {
                shown(&format!("{}: {}", self.title, self.answer));
                answer_rows(&self.title, &term::cut_end(&self.answer, room.saturating_sub(3)))
            }
            _ => {
                shown(&format!("{}: left", self.title));
                left_rows(&self.title)
            }
        }
    }
}

/// What turns on the last line.
enum Live {
    /// What goes on, and which part of it, muted.
    Turning(String, String),
    Filling(String, u32),
}

struct Screen {
    term: Term,
    live: Option<Live>,
    since: Instant,
    /// The rows of the block that is drawn over itself, the last thing on
    /// the terminal.
    drawn: usize,
    /// The rows of the step that waits for the person, while it is the
    /// block: what is said meanwhile goes above it, and it stays.
    open: Option<Vec<String>>,
    /// A question is asked ([`Ui::ask`]): the live line waits for its end.
    asking: bool,
    /// Where the terminal's cursor stands in the open step ([`Widget::cursor`]).
    pointed: Option<(usize, usize)>,
}

impl Screen {
    /// A warning above the live line, which stays.
    fn warn(&mut self, text: &str) {
        shown(&text.replace("**", ""));
        let room = self.room().saturating_sub(3);
        let rows: Vec<String> = text.lines().flat_map(|line| rich(line, YELLOW, room)).collect();
        let block: Vec<String> = Look.format_log(&rows.join("\n"), &Look.warning_symbol()).lines().map(str::to_owned).collect();
        self.above(&block);
    }

    /// Rows that stay, above the open step or the live line, which stay too.
    fn above(&mut self, rows: &[String]) {
        // A live line turns over a step that was left as it was.
        match self.open.take().filter(|_| self.asking || self.live.is_none()) {
            Some(open) => {
                let at = self.pointed;
                self.draw(&[rows, &open].concat());
                self.drawn = open.len();
                self.open = Some(open);
                if let Some(at) = at {
                    self.point(at);
                }
            }
            None => {
                let live = self.live.take();
                self.settle(rows);
                self.live = live;
                self.tick();
            }
        }
    }

    /// The columns a row may take.
    fn room(&self) -> usize {
        self.term.room().unwrap_or(79)
    }

    /// Draws ROWS over the block.
    fn draw(&mut self, rows: &[String]) {
        self.unpoint();
        self.term.draw(self.drawn, rows);
        self.drawn = rows.len();
        self.open = None;
    }

    /// The rows of a step that waits for the person.
    fn block(&mut self, rows: &[String]) {
        self.draw(rows);
        self.open = Some(rows.to_vec());
    }

    /// The terminal's cursor in the open step, until the next draw.
    fn point(&mut self, (up, column): (usize, usize)) {
        self.term.point(up, column);
        self.pointed = Some((up, column));
    }

    fn unpoint(&mut self) {
        if let Some((up, _)) = self.pointed.take() {
            self.term.unpoint(up);
        }
    }

    /// The block's last state, which stays.
    fn settle(&mut self, rows: &[String]) {
        self.live = None;
        self.draw(rows);
        self.drawn = 0;
    }

    fn tick(&mut self) {
        let mark = ink(VIOLET, FRAMES[(self.since.elapsed().as_millis() / 120) as usize % FRAMES.len()]);
        let room = self.room();
        let row = match &self.live {
            None => return,
            Some(_) if self.asking => return,
            Some(Live::Turning(text, part)) => {
                let text = term::cut_end(text, room.saturating_sub(3));
                let left = room.saturating_sub(term::text_width(&text) + 5);
                // No room for a word of it: none.
                let part = if part.is_empty() || left < 8 { String::new() } else { format!("  {}", ink(MUTED, &term::cut_end(part, left))) };
                format!("{mark}  {}{part}", ink(FG, &text))
            }
            Some(Live::Filling(text, percent)) => {
                let width = BAR.min(room.saturating_sub(term::text_width(text) + 11));
                format!("{mark}  {}  {}  {percent:>3}%", strong(TITLE, text), cells(width * *percent as usize / 100, width))
            }
        };
        self.draw(&[row]);
    }

    /// The title and the answer of a step that is over.
    fn answered(&mut self, title: &str, answer: &str) {
        shown(&format!("{title}: {answer}"));
        let rows = answer_rows(title, &term::cut_end(answer, self.room().saturating_sub(3)));
        self.settle(&rows);
    }

    /// What to do or to know, above the open step or the live line.
    fn tell(&mut self, text: &str) {
        let room = self.room().saturating_sub(3);
        let mut lines: Vec<String> = text.lines().flat_map(|line| rich(line, FG, room)).map(|row| format!("{}  {row}", side(TRACK))).collect();
        lines.push(side(TRACK));
        self.above(&lines);
    }

    /// A step the person left.
    fn left(&mut self, title: &str) {
        shown(&format!("{title}: left"));
        self.settle(&left_rows(title));
    }
}

/// What the person saw, in the run log.
fn shown(text: &str) {
    orchard_cache::runlog::line("shown", text);
}

/// How the question where a system goes was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    Install,
    /// The device's own system gets another size first.
    Resize,
    /// The device's own system goes too: asked with [`Ui::erases_all`].
    Erase,
    Leave,
}

pub struct Ui {
    /// None in a script.
    screen: Option<Arc<Mutex<Screen>>>,
    json: bool,
    ended: Arc<AtomicBool>,
    given: Given,
    /// What was said already of what can come up at any time.
    told: Arc<Told>,
}

#[derive(Default)]
struct Told {
    allow: AtomicBool,
    restore: AtomicBool,
    used: Mutex<super::install::UsedNotice>,
}

impl Told {
    /// The words for PROGRAM having the device open, unless they stand there.
    fn used(&self, program: Option<&str>, connected: bool) -> Option<String> {
        let say = self.used.lock().unwrap_or_else(|e| e.into_inner()).say(program, connected, Instant::now());
        program.filter(|_| say).map(|name| orchard_flow::for_device(&format!("{name} is using your iPad.")).to_owned())
    }
}

/// What the flags of a run say for every step in it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Given {
    /// --yes: what has a recommended answer takes it.
    pub yes: bool,
    /// --wait: how long the person is waited for at a step; None: no limit.
    pub wait: Option<Duration>,
}

impl Ui {
    /// As this one, in a run with these flags.
    pub fn with(mut self, yes: bool, wait: u64) -> Ui {
        self.given = Given { yes, wait: (wait > 0).then(|| Duration::from_secs(wait)) };
        self
    }

    pub fn yes(&self) -> bool {
        self.given.yes
    }

    /// Ends a step the person was waited for too long, by --wait.
    pub fn waited(&self, since: Instant) -> orchard_cache::Result<()> {
        match self.given.wait.filter(|limit| since.elapsed() > *limit) {
            Some(limit) => Err(orchard_cache::Error::new(orchard_cache::Code::NoDevice, format!("the device wasn't there within {}", spoken(limit))).hint("Give --wait more seconds, or leave it out to wait without a limit.")),
            None => Ok(()),
        }
    }

    /// Takes the terminal over where a person is at it; `title` is the
    /// command's.
    pub fn start(title: &str, json: bool) -> Ui {
        Ui::logged(title, json, None)
    }

    /// As [`Ui::start`], with the run log in the file `log`.
    pub fn logged(title: &str, json: bool, log: Option<&std::path::Path>) -> Ui {
        match !json && term::interactive() {
            true => {
                let usual = orchard_cache::runlog::default_path(title.rsplit(' ').next().unwrap_or(title));
                Ui::on(Term::new(log.or(usual.as_deref())), title)
            }
            false => Ui { screen: None, json, ended: Default::default(), given: Given::default(), told: Default::default() },
        }
    }

    pub(super) fn on(mut term: Term, title: &str) -> Ui {
        for set in [console::set_colors_enabled, console::set_colors_enabled_stderr, console::set_true_colors_enabled, console::set_true_colors_enabled_stderr] {
            set(term.coloured());
        }
        // Keys are read one at a time and never show where they are typed.
        term.keys(true);
        let mut screen = Screen { term, live: None, since: Instant::now(), drawn: 0, open: None, asking: false, pointed: None };
        let intro: Vec<String> = Look.format_intro(&strong(TITLE, title)).lines().map(str::to_owned).collect();
        screen.settle(&intro);
        let ui = Ui { screen: Some(Arc::new(Mutex::new(screen))), json: false, ended: Default::default(), given: Given::default(), told: Default::default() };
        // The live line turns while a step runs. A question holds the
        // terminal, so nothing is drawn into it.
        let (screen, ended) = (ui.screen.clone().expect("just set"), ui.ended.clone());
        std::thread::spawn(move || {
            while !ended.load(Ordering::SeqCst) {
                lock(&screen).tick();
                std::thread::sleep(Duration::from_millis(60));
            }
        });
        ui
    }

    /// Whether a person answers questions here.
    pub fn asks(&self) -> bool {
        self.screen.is_some()
    }

    fn screen(&self) -> Option<MutexGuard<'_, Screen>> {
        self.screen.as_ref().map(|screen| lock(screen))
    }

    fn plain(&self, text: &str) {
        if !self.json {
            eprintln!("{text}");
        }
        orchard_cache::runlog::shown("shown", text);
    }

    /// A detail: for the log, and for a script's output.
    pub fn say(&self, text: &str) {
        match self.asks() {
            true => orchard_cache::runlog::line("detail", text),
            false => self.plain(text),
        }
    }

    /// What goes on now, until the next step or line.
    pub fn now(&self, text: &str) {
        self.now_at(text, "");
    }

    /// As [`Ui::now`], with the part of it that runs.
    pub fn now_at(&self, text: &str, part: &str) {
        let said = if part.is_empty() { text.to_owned() } else { format!("{text}: {part}") };
        let Some(mut screen) = self.screen() else { return self.plain(&said) };
        // Said again, it turns on.
        if !matches!(&screen.live, Some(Live::Turning(now, at)) if now == text && at == part) {
            shown(&said);
            screen.live = Some(Live::Turning(text.to_owned(), part.to_owned()));
            screen.tick();
        }
    }

    /// How far what goes on now is.
    pub fn percent(&self, text: &str, percent: u32) {
        if let Some(mut screen) = self.screen() {
            screen.live = Some(Live::Filling(text.to_owned(), percent.min(100)));
            screen.tick();
        }
    }

    /// A step with nothing to ask: its title and what it is.
    pub fn answered(&self, title: &str, answer: &str) {
        match self.screen() {
            Some(mut screen) => screen.answered(title, answer),
            None => self.plain(&format!("{title}: {answer}")),
        }
    }

    /// What the command was for is done.
    pub fn done(&self, text: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(text) };
        shown(text);
        let room = screen.room().saturating_sub(3);
        let mut rows = term::wrap_spans(&[term::s(text, GREEN)], room, 0).into_iter().map(|row| strong(GREEN, &row.iter().map(|(t, _)| t.as_str()).collect::<String>()));
        let mut lines = vec![format!("{}  {}", ink(GREEN, "◇"), rows.next().unwrap_or_default())];
        lines.extend(rows.map(|row| format!("{}  {row}", side(TRACK))));
        lines.push(side(TRACK));
        screen.settle(&lines);
    }

    /// As [`Ui::done`], for the one thing the whole run was for: in
    /// orchard's gradient.
    pub fn achieved(&self, text: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(text) };
        shown(text);
        let room = screen.room().saturating_sub(3);
        let painted: String = term::gradient(&term::cut_end(text, room)).iter().map(|(text, rgb)| strong(*rgb, text)).collect();
        screen.settle(&[format!("{}  {painted}", ink(VIOLET, "◇")), side(TRACK)]);
    }

    /// The steps are over: the frame closes, and what is good to know now
    /// stands below it, no step of its own: a sentence, commands with what
    /// each is for, and a note.
    pub fn close(&self, says: &str, commands: &[(&str, String)], note: &str) {
        let screen = self.screen();
        let widest = commands.iter().map(|(what, _)| term::text_width(what)).max().unwrap_or(0);
        let plain: Vec<String> = [says.to_owned()].into_iter().chain(commands.iter().map(|(what, run)| format!("{what:<widest$}   {run}"))).chain([note.to_owned()]).filter(|line| !line.is_empty()).collect();
        let Some(mut screen) = screen else {
            plain.iter().for_each(|line| self.plain(line));
            return;
        };
        plain.iter().for_each(|line| shown(line));
        let rows = closing(says, commands, note, screen.room());
        screen.settle(&rows);
    }

    /// Something to know, a paragraph a line; `**words**` are bold. What
    /// goes on goes on below it.
    pub fn warn(&self, text: &str) {
        match self.screen() {
            Some(mut screen) => screen.warn(text),
            None => self.plain(&text.replace("**", "")),
        }
    }

    /// Looks after the device while the result is kept, and says what the
    /// person has to know, whenever it comes up. On macOS, to click Allow: it
    /// holds back each mode it hasn't seen until then, up to four on the way
    /// into the ramdisk (said once a run). And which other program has the
    /// device open, also one that was opened in the middle of the run.
    pub fn watch(&self, selector: orchard_device::select::Selector) -> Watching {
        let over = Arc::new(AtomicBool::new(false));
        if let Some(screen) = self.screen.clone() {
            let (over, ended, told) = (over.clone(), self.ended.clone(), self.told.clone());
            std::thread::spawn(move || {
                let mut next = Instant::now();
                // Since when macOS holds the device back, what the live line
                // said before, and whether the replug was offered.
                let mut held: Option<(Instant, Option<String>, bool)> = None;
                loop {
                    let there: Vec<_> = orchard_usb::list().unwrap_or_default().into_iter().filter(|d| selector.matches(d)).collect();
                    let asks = cfg!(target_os = "macos") && there.iter().any(|d| d.approval_pending);
                    // Looked up before the terminal is taken: it runs a tool.
                    let used = (Instant::now() >= next).then(|| {
                        next = Instant::now() + Duration::from_secs(1);
                        there.iter().find_map(|d| orchard_runtime::using::program(&d.location)).map(|(_, name)| name)
                    });
                    let mut screen = lock(&screen);
                    if over.load(Ordering::SeqCst) || ended.load(Ordering::SeqCst) {
                        return;
                    }
                    if asks && !told.allow.swap(true, Ordering::SeqCst) {
                        screen.warn(orchard_flow::for_device(ALLOW));
                    }
                    match &mut held {
                        // Only over a line of ours: a question or a list stays.
                        None if asks => {
                            let before = match &screen.live {
                                Some(Live::Turning(text, part)) if part.is_empty() && text != ALLOWING => Some(text.clone()),
                                _ => None,
                            };
                            if before.is_some() {
                                shown(ALLOWING);
                                screen.live = Some(Live::Turning(ALLOWING.into(), String::new()));
                            }
                            held = Some((Instant::now(), before, false));
                        }
                        // macOS asks again when it is plugged in again.
                        Some((since, _, offered)) if asks && !*offered && since.elapsed() >= ALLOW_AGAIN => {
                            *offered = true;
                            screen.warn(orchard_flow::for_device(REPLUG));
                        }
                        // Gone from USB is the replug itself: still waiting.
                        Some((_, before, _)) if !asks && !there.is_empty() => {
                            if let (Some(before), Some(Live::Turning(now, _))) = (before.take(), &screen.live) {
                                if now == ALLOWING {
                                    screen.live = Some(Live::Turning(before, String::new()));
                                }
                            }
                            held = None;
                        }
                        _ => {}
                    }
                    if let Some(text) = used.and_then(|name| told.used(name.as_deref(), !there.is_empty())) {
                        screen.warn(&text);
                    }
                    drop(screen);
                    std::thread::sleep(Duration::from_millis(500));
                }
            });
        }
        Watching(over)
    }

    /// Which other program has the device open, as looked up just now.
    pub fn used_by(&self, program: Option<&str>, connected: bool) {
        if let Some(text) = self.told.used(program, connected) {
            self.warn(&text);
        }
    }

    /// The same without waiting for macOS to ask.
    pub fn allow_now(&self) {
        if cfg!(target_os = "macos") && !self.told.allow.swap(true, Ordering::SeqCst) {
            self.warn(orchard_flow::for_device(ALLOW));
        }
    }

    /// Says to click Cancel when the Finder offers to update or restore the
    /// device, as it does for each in recovery or DFU mode: said once a run,
    /// when the device goes there or is found there.
    pub fn say_restore(&self) {
        if cfg!(target_os = "macos") && !self.told.restore.swap(true, Ordering::SeqCst) {
            self.warn(orchard_flow::for_device("If your Mac asks to update or restore your iPad, click **Cancel**."));
        }
    }

    /// What to do or to know, a paragraph a line; `**words**` are bold.
    pub fn tell(&self, text: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(&text.replace("**", "")) };
        shown(&text.replace("**", ""));
        screen.tell(text);
    }

    /// What the person does away from this computer, and a note under it.
    pub fn steps(&self, title: &str, steps: &[String], note: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(&format!("{title}: {}. {note}", steps.join("; "))) };
        shown(title);
        let room = screen.room().saturating_sub(3);
        let mut rows = vec![strong(TITLE, title)];
        rows.extend(numbered(steps, room));
        rows.extend(rich(note, SUB, room));
        let mut lines: Vec<String> = rows.into_iter().map(|row| format!("{}  {row}", side(TRACK))).collect();
        lines.push(side(TRACK));
        screen.above(&lines);
    }

    /// The run's last line.
    pub fn end(&self, text: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(text) };
        shown(text);
        let room = screen.room().saturating_sub(3);
        let rows = term::wrap_spans(&[term::s(text, FG)], room, 0).into_iter().map(|row| ink(FG, &row.iter().map(|(t, _)| t.as_str()).collect::<String>()));
        let text = rows.collect::<Vec<_>>().join("\n   ");
        screen.settle(&[Look.format_outro(&text).trim_end().to_owned()]);
    }

    /// A line of its own under everything that was drawn: how a run ended
    /// that Ctrl-C stopped.
    pub fn stopped(&self, text: &str) {
        let Some(mut screen) = self.screen() else { return self.plain(text) };
        shown(text);
        screen.settle(&[String::new(), format!("  {text}")]);
    }

    /// The run ends with this error. On the terminal it is said here (stderr
    /// goes into the log there); a script gets it from `output::finish`.
    pub fn failed(&self, error: &orchard_cache::Error) {
        // Left by the person: nothing failed.
        if error.message == LEFT {
            if self.asks() {
                // The hint is there once the device has left iOS.
                self.end(&match &error.hint {
                    Some(_) => format!("Nothing was changed. Your {} is restarting into {}", orchard_flow::device_word(), orchard_flow::device_os()),
                    None => "Nothing was changed".to_owned(),
                });
            }
            return;
        }
        let Some(mut screen) = self.screen() else { return };
        let room = screen.room().saturating_sub(3);
        let mut message = error.message.clone();
        if let Some(first) = message.get(..1) {
            message = first.to_uppercase() + &message[1..];
        }
        let mut rows: Vec<String> = term::wrap_spans(&[term::s(message, RED)], room, 0).iter().map(|row| strong(RED, &row.iter().map(|(t, _)| t.as_str()).collect::<String>())).collect();
        if let Some(hint) = &error.hint {
            rows.extend(hint.lines().flat_map(|line| rich(line, SUB, room)));
        }
        if let Some(log) = orchard_cache::runlog::path() {
            rows.extend(path_rows("Log: ", &log.display().to_string(), room).iter().map(|row| ink(MUTED, row)));
        }
        let title = rows.remove(0);
        screen.settle(&open("▲", RED, &title, rows.into_iter().map(|row| format!("  {row}"))));
    }

    /// One of `rows` (a name, and a hint in its own column); None where the
    /// person leaves.
    pub fn choose(&self, title: &str, rows: &[(String, String)]) -> Option<usize> {
        self.screen()?.settle(&[]);
        self.ask(&mut Select::new(title, rows)?, &mut idle).flatten()
    }

    /// A password, typed unseen; `check` says what is wrong with it, and it
    /// is asked again. None where the person leaves.
    pub fn password(&self, title: &str, check: impl Fn(&str) -> std::result::Result<(), String> + 'static) -> Option<String> {
        self.screen()?.settle(&[]);
        self.ask(&mut Line::secret(title, check), &mut idle).flatten()
    }

    /// Asks before `things` are erased, once for all of them: true when the
    /// word was typed. Esc goes back to what asked.
    pub fn erases(&self, things: &[String]) -> bool {
        self.erases_all(things, &[])
    }

    /// As [`Ui::erases`], for everything on the device, with what to know
    /// before it (`notes`).
    pub fn erases_all(&self, things: &[String], notes: &[String]) -> bool {
        self.ask(&mut Erase::new(&[], things, notes), &mut idle) == Some(true)
    }

    /// The device's storage, what the person marks on it, and the last
    /// question before it is done; None where they leave. Every question
    /// after the storage goes back to it, with the marks as they were.
    /// `from`: the marks to begin with. `approved`: what may go already.
    pub fn storage(&self, disk: &Storage, from: Option<Marked>, approved: impl Fn(&[String]) -> bool) -> Option<Marked> {
        self.screen()?.settle(&[]);
        self.ask(&mut StorageAsk::new(disk, from, approved, self.coloured()), &mut idle).flatten()
    }

    /// Whether this terminal shows colours (the storage screens are told).
    pub fn coloured(&self) -> bool {
        self.screen().is_some_and(|screen| screen.term.coloured())
    }

    /// Asks a question: the one loop every question runs in. It draws the
    /// widget when it changed, gives it each key, and after every look
    /// (50 ms at most) calls `pump`, which does what goes on beside the
    /// question and may change the widget ([`Pump::Redraw`]) or end the
    /// question unanswered ([`Pump::Moot`]). The terminal is held only
    /// while something is drawn: what is said meanwhile goes above the
    /// question. None: moot, or nobody is asked here.
    pub fn ask<W: Widget>(&self, widget: &mut W, pump: &mut dyn FnMut(&mut W) -> Pump) -> Option<W::Answer> {
        let shared = self.screen.as_ref()?;
        let input = {
            let mut screen = lock(shared);
            screen.asking = true;
            if widget.takes_ctrl_c() {
                screen.term.signals(false);
            }
            screen.term.input()
        };
        // A key pressed before it showed is no answer to it.
        input.forget();
        let close = |widget: &W, answer: Option<&W::Answer>| {
            let mut screen = lock(shared);
            let rows = widget.closed(answer, screen.room());
            screen.asking = false;
            screen.unpoint();
            screen.open = None;
            if !rows.is_empty() {
                screen.settle(&rows);
            }
            if widget.takes_ctrl_c() {
                screen.term.signals(true);
            }
        };
        let (mut dirty, mut drawn) = (true, 0);
        loop {
            {
                let mut screen = lock(shared);
                let room = screen.room();
                if dirty || room != drawn {
                    screen.block(&widget.rows(room));
                    if let Some(at) = widget.cursor() {
                        screen.point(at);
                    }
                    (dirty, drawn) = (false, room);
                }
            }
            let answer = match key_within(&input, LOOK) {
                Ok(Key::Nothing) => None,
                Ok(key) => {
                    dirty = true;
                    widget.press(key)
                }
                Err(Gone) => Some(widget.gone()),
            };
            if let Some(answer) = answer {
                close(widget, Some(&answer));
                return Some(answer);
            }
            match pump(widget) {
                Pump::Idle => {}
                Pump::Redraw => dirty = true,
                Pump::Moot => {
                    close(widget, None);
                    // Nor is a key meant for it an answer to the next one.
                    input.forget();
                    return None;
                }
            }
        }
    }

    /// A step's rows, drawn over the ones before ([`Ui::step_over`] ends it).
    pub fn step(&self, title: &str, rows: impl FnOnce(usize) -> Vec<String>) {
        if let Some(mut screen) = self.screen() {
            screen.live = None;
            let rows = rows(screen.room().saturating_sub(3));
            screen.block(&open("◆", BLUE, &strong(TITLE, title), rows.into_iter().map(|row| format!("  {row}"))));
        }
    }

    /// The step ends, with its answer; None: the person left it.
    pub fn step_over(&self, title: &str, answer: Option<&str>) {
        if let Some(mut screen) = self.screen() {
            match answer {
                Some(answer) => screen.answered(title, answer),
                None => screen.left(title),
            }
        }
    }

    /// Rows of several questions, drawn over the ones before; `over`: they
    /// stay.
    pub fn questions(&self, rows: impl FnOnce(usize) -> Vec<String>, over: bool) {
        if let Some(mut screen) = self.screen() {
            screen.live = None;
            let rows = rows(screen.room());
            if over {
                screen.settle(&rows);
            } else {
                screen.block(&rows);
            }
        }
    }

    /// A try that failed ([`failed_rows`]).
    pub fn didnt_work(&self, why: &str, over: bool) {
        if !over {
            shown(&format!("That didn't work: {why}"));
        }
        self.questions(|room| failed_rows(why, over, room), over);
    }

    /// The next key at a step, waited for at most this long. The terminal
    /// is not held meanwhile.
    pub fn key(&self, wait: Duration) -> Key {
        let Some(input) = self.screen().map(|screen| screen.term.input()) else { return Key::Nothing };
        key_within(&input, wait).unwrap_or(Key::Leave)
    }
}

/// How long a question waits for a key before it looks at what goes on
/// beside it.
const LOOK: Duration = Duration::from_millis(50);

/// The pump of a question nothing goes on beside.
fn idle<W>(_: &mut W) -> Pump {
    Pump::Idle
}

/// The live line while macOS holds the device back.
pub const ALLOWING: &str = "Waiting for you to click Allow";
/// How long Allow may take before the replug that brings the question back.
const ALLOW_AGAIN: Duration = Duration::from_secs(15);
/// What brings back a device that got lost on the way.
pub const REPLUG: &str = "Unplug the cable at your iPad and plug it back in.";
const ALLOW: &str = "If your Mac asks to connect your iPad, click **Allow** each time.";

/// The watch over the device ([`Ui::watch`]); ends when dropped.
pub struct Watching(Arc<AtomicBool>);

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // The ticker may hold the terminal a moment longer than this.
        if let Some(mut screen) = self.screen() {
            screen.settle(&[]);
            screen.term.leave();
        }
    }
}

fn lock(screen: &Mutex<Screen>) -> MutexGuard<'_, Screen> {
    screen.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_time_as_a_person_says_it() {
        for (secs, said) in [(0, "1 second"), (41, "41 seconds"), (89, "89 seconds"), (90, "2 minutes"), (149, "2 minutes"), (150, "3 minutes")] {
            assert_eq!(spoken(Duration::from_secs(secs)), said);
        }
    }

    #[test]
    fn bold_words_in_wrapped_text() {
        let plain = |text: &str, room| rich(text, YELLOW, room).iter().map(|row| console::strip_ansi_codes(row).into_owned()).collect::<Vec<_>>();
        assert_eq!(plain("If your Mac asks, click **Cancel**.", 79), ["If your Mac asks, click Cancel."]);
        assert_eq!(plain("If your Mac asks, click **Cancel**.", 20), ["If your Mac asks,", "click Cancel."]);
    }

    #[test]
    fn a_script_is_asked_nothing() {
        let ui = Ui { screen: None, json: true, ended: Default::default(), given: Given::default(), told: Default::default() };
        assert!(!ui.asks() && ui.choose("Device", &[("iPhone".into(), String::new())]).is_none() && !ui.erases(&["it".into()]) && ui.storage(&Storage::default(), None, |_| false).is_none());
    }

    /// The screens as they are drawn, to look at in a terminal: `cargo test
    /// -p orchard-cli --lib the_screens -- --ignored --nocapture`.
    #[test]
    #[ignore = "draws on the terminal and waits for keys"]
    fn the_screens() {
        let ui = Ui::on(Term::beside(), "orchard resize");
        let row = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        ui.now("Connect your iPhone or iPad by USB");
        std::thread::sleep(Duration::from_millis(900));
        let _ = ui.choose("Device", &[row("iPhone 6s", "iOS 15.3.1"), row("iPad Air 2", "Linux")]);
        let _ = ui.choose("Access method", &[row("Ramdisk (recommended)", "DFU"), row("palera1n", "DFU"), row("Dopamine", "Apple ID, app")]);
        ui.warn("Brave Browser is using your iPhone.");
        ui.warn("If your Mac asks to update or restore your iPhone, click **Cancel**.");
        for percent in 0..20 {
            ui.percent("Downloading", percent * 5);
            std::thread::sleep(Duration::from_millis(50));
        }
        super::super::dfu_steps::shown_for_a_look(&ui);
        ui.now("Starting the ramdisk");
        std::thread::sleep(Duration::from_millis(900));
        ui.warn("The ramdisk is iOS 15.8.8, installed is 15.3.1. If this fails, try:\nORCHARD_RAMDISK_VERSION=15.3.1 orchard resize");
        let disk = Storage { total: 32 * split_bar::GB, os: "iOS".into(), now: 28 * split_bar::GB, used: 14_300_000_000, floor: 20 * split_bar::GB, snapshot: true, held: Some(6), removable: true, parts: vec![("omarchy-a".into(), 4)], ..Default::default() };
        let disk = match std::env::var_os("ORCHARD_LOOK_BARE") {
            Some(_) => Storage { snapshot: false, held: None, removable: false, parts: vec![], floor: 14_300_000_000, ..disk },
            None => disk,
        };
        let marked = ui.storage(&disk, None, |_| false);
        if let Some(gb) = marked.map(|at| split_bar::in_gb(at.size.bytes)) {
            for percent in 0..=100 {
                ui.percent("Resizing iOS", percent);
                std::thread::sleep(Duration::from_millis(20));
            }
            ui.done(&format!("Resized iOS from 28 GB to {gb} GB in {}", spoken(Duration::from_secs(120))));
            ui.end("Your iPhone is restarting into iOS");
        } else {
            ui.failed(&orchard_cache::Error::new(orchard_cache::Code::Refused, LEFT));
        }
        ui.failed(&orchard_cache::Error::new(orchard_cache::Code::Refused, "the split stopped").hint("your iPhone restarts into iOS"));
    }

    /// What a terminal shows after the bytes a [`Term`] wrote: its rows,
    /// without their colours.
    pub(crate) fn shows(bytes: &[u8]) -> Vec<String> {
        let moves = String::from_utf8_lossy(bytes).into_owned();
        let (mut rows, mut r, mut c): (Vec<Vec<char>>, usize, usize) = (vec![vec![]], 0, 0);
        let mut chars = moves.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\x1b' if chars.peek() == Some(&'[') => {
                    chars.next();
                    let mut number = String::new();
                    let last = loop {
                        match chars.next() {
                            Some(ch) if ch.is_ascii_digit() || ch == ';' || ch == '?' => number.push(ch),
                            other => break other,
                        }
                    };
                    let n = number.parse().unwrap_or(1);
                    match last {
                        Some('A') => r = r.saturating_sub(n),
                        Some('B') => r += n,
                        Some('G') => c = n - 1,
                        Some('K') => rows[r].truncate(c),
                        Some('J') => {
                            rows[r].truncate(c);
                            rows.truncate(r + 1);
                        }
                        _ => {}
                    }
                }
                '\r' => c = 0,
                '\n' => (r, c) = (r + 1, 0),
                ch => {
                    if rows[r].len() <= c {
                        rows[r].resize(c + 1, ' ');
                    }
                    rows[r][c] = ch;
                    c += 1;
                }
            }
            if rows.len() <= r {
                rows.resize(r + 1, vec![]);
            }
        }
        rows.iter().map(|row| row.iter().collect::<String>().trim_end().to_owned()).collect()
    }

    /// What was written, to read while the screen still writes.
    #[derive(Clone, Default)]
    pub(crate) struct Written(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Written {
        pub(crate) fn shows(&self) -> Vec<String> {
            shows(&self.0.lock().unwrap())
        }
    }

    /// A person's terminal of 60 columns: what it shows, and the keys that
    /// are given to it. Nothing turns by itself in it.
    pub(crate) fn asked() -> (Ui, Written, Input) {
        let written = Written::default();
        let (term, input) = Term::given(Box::new(written.clone()), Some(60));
        let screen = Screen { term, live: None, since: Instant::now(), drawn: 0, open: None, asking: false, pointed: None };
        (Ui { screen: Some(Arc::new(Mutex::new(screen))), json: false, ended: Default::default(), given: Given::default(), told: Default::default() }, written, input)
    }

    /// Asks with `widget` and types `keys`, each once the one before is
    /// read; when they are used up and what they made of it is drawn, what
    /// it asked about goes away.
    fn types<W: Widget>(ui: &Ui, input: &Input, widget: &mut W, keys: &[&str]) -> Option<W::Answer> {
        let (mut keys, mut drawn) = (keys.iter(), false);
        ui.ask(widget, &mut |_| {
            if input.read() {
                match keys.next() {
                    Some(key) => input.give(key.as_bytes()),
                    None if drawn => return Pump::Moot,
                    None => drawn = true,
                }
            }
            Pump::Idle
        })
    }

    const UP: &str = "\x1b[A";
    const DOWN: &str = "\x1b[B";

    #[test]
    fn keys_are_read_from_their_bytes() {
        let key = |bytes: &[u8]| {
            let mut rest = bytes[1..].iter().copied();
            key_of(bytes[0], &mut || rest.next())
        };
        for (bytes, is) in [
            (&b"\r"[..], Key::Enter),
            (b"\x1b", Key::Leave),
            (b"\x03", Key::Leave),
            (b"\x1b[A", Key::Up),
            (b"\x1bOB", Key::Down),
            (b"\x1b[C", Key::Right),
            (b"\x1b[D", Key::Left),
            (b"\x1b[1;2D", Key::ShiftLeft),
            (b"\x1b[1;2C", Key::ShiftRight),
            (b"\x1b[H", Key::Home),
            (b"\x1b[4~", Key::End),
            (b"\x1b[5~", Key::Other),
            (b"\t", Key::Tab),
            (b"\x7f", Key::Back),
            (b"q", Key::Char('q')),
            ("é".as_bytes(), Key::Char('é')),
            ("€".as_bytes(), Key::Char('€')),
            (b"\xc3", Key::Other),
        ] {
            assert_eq!(key(bytes), is, "{bytes:?}");
        }
        // A sequence ends with its letter: what follows is the next key.
        let mut rest = b"[Bx".iter().copied();
        assert_eq!((key_of(0x1b, &mut || rest.next()), rest.next()), (Key::Down, Some(b'x')));
        // Two arrow keys that arrive together are two keys.
        let mut both = b"[B\x1b[B".iter().copied();
        assert_eq!((key_of(0x1b, &mut || both.next()), both.next().map(|first| key_of(first, &mut || both.next()))), (Key::Down, Some(Key::Down)));
        assert_eq!(key(b"\x1b[3~"), Key::Delete);
    }

    #[test]
    fn a_list_gives_the_row_under_its_mark() {
        let (ui, written, input) = asked();
        let row = |name: &str, hint: &str, off: Option<&str>| (name.to_owned(), hint.to_owned(), off.map(str::to_owned));
        let rows = [row("Omarchy A", "the tablet desktop", None), row("Debian", "", Some("needs 16 GB")), row("Alpine", "minimal", None)];
        let mut list = List::new("System", &rows).unwrap();
        assert_eq!(list.rows(60).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect::<Vec<_>>(), ["◆  System", "│  ● Omarchy A   the tablet desktop", "│  · Debian      needs 16 GB", "│  ○ Alpine      minimal", "└"]);
        // What can't be taken is passed over, and the ends don't wrap.
        assert_eq!(types(&ui, &input, &mut list, &[DOWN, DOWN, "\r"]), Some(Some(2)));
        assert_eq!(written.shows(), ["◇  System", "│  Alpine", "│", ""]);
        // Left, and a row with a question of its own, which leaves nothing.
        assert_eq!(types(&ui, &input, &mut List::new("System", &rows).unwrap(), &[UP, "\x1b"]), Some(None));
        assert_eq!(written.shows()[3..], ["■  System", "│", ""]);
        assert_eq!(types(&ui, &input, &mut List::new("Version", &rows).unwrap().asking(&[0]), &["\r"]), Some(Some(0)));
        assert_eq!(written.shows()[5..], ["◆  Version", "│  ● Omarchy A   the tablet desktop", "│  · Debian      needs 16 GB", "│  ○ Alpine      minimal", "└", ""]);
        assert!(List::new("System", &rows[1..2]).is_none());
    }

    #[test]
    fn a_pick_leaves_nothing_behind() {
        let (ui, written, input) = asked();
        let mut pick = Pick::new(&[], "Skip this step?", &["Linux needs room of its own.".into(), "Nothing can be installed without it.".into()], &["Don't skip", "Skip"]);
        assert_eq!(types(&ui, &input, &mut pick, &[DOWN, DOWN, "\r"]), Some(Some(1)));
        assert_eq!(written.shows(), ["▲  Skip this step?", "│  Linux needs room of its own.", "│", "│  Nothing can be installed without it.", "│", "│  ○ Don't skip", "│  ● Skip", "└", ""]);
        // What comes next is drawn in its place.
        ui.answered("Storage", "Skipped");
        assert_eq!(written.shows(), ["◇  Storage", "│  Skipped", "│", ""]);
        for (keys, answer) in [(&["k", "\r"][..], Some(0)), (&["j", "q"], None), (&["\x1b"], None)] {
            assert_eq!(types(&ui, &input, &mut Pick::new(&[], "Leave?", &[], &["Go back", "Leave"]), keys), Some(answer));
        }
    }

    #[test]
    fn the_word_is_typed_before_anything_is_erased() {
        let (ui, written, input) = asked();
        let things = ["omarchy-a (21 GB)".to_owned()];
        let mut erase = Erase::new(&[], &things, &[]);
        assert_eq!(types(&ui, &input, &mut erase, &["\r", "erasr", "\r"]), None);
        assert_eq!(written.shows(), ["▲  This erases omarchy-a (21 GB)", "│  Type erase to continue:", "│  \"erasr\" doesn't match, try again", "└", ""]);
        assert_eq!(types(&ui, &input, &mut erase, &["erasee", "\x7f", "\r"]), Some(true));
        assert_eq!(written.shows(), ["◇  This erases omarchy-a (21 GB)", "│  erase", "│", ""]);
        // The cursor stood where the word is typed, after its last letter.
        assert!(String::from_utf8_lossy(&written.0.lock().unwrap()).contains("\x1b[3A\x1b[33G"));
        // Esc goes back: what asked takes its place.
        let mut erase = Erase::new(&[], &["iOS".into(), "Debian".into()], &["Everything on it is lost.".into()]);
        assert_eq!(types(&ui, &input, &mut erase, &["\x1b"]), Some(false));
        assert_eq!(written.shows()[3..], ["▲  This erases", "│  iOS", "│  Debian", "│", "│  Everything on it is lost.", "│", "│  Type erase to continue:", "│  Esc goes back", "└", ""]);
    }

    #[test]
    fn the_storage_goes_back_to_its_marks_from_every_question_after_it() {
        let (ui, written, input) = asked();
        let disk = Storage { total: 32 * split_bar::GB, os: "iOS".into(), now: 28 * split_bar::GB, used: 14 * split_bar::GB, floor: 20 * split_bar::GB, parts: vec![("omarchy-a".into(), 4)], ..Default::default() };
        let titles = |asks: &StorageAsk| asks.rows(60).iter().map(|row| console::strip_ansi_codes(row).into_owned()).filter(|row| row.starts_with(['◆', '◇', '▲'])).collect::<Vec<_>>();
        // Enter asks for the word, Esc goes back, q asks whether to leave.
        let mut asks = StorageAsk::new(&disk, None, |_| false, false);
        assert_eq!(types(&ui, &input, &mut asks, &["\r"]), None);
        assert_eq!(titles(&asks), ["◇  Storage", "▲  This erases omarchy-a (4 GB)"]);
        assert_eq!(asks.cursor(), Some((3, 28)));
        assert_eq!(types(&ui, &input, &mut asks, &["\x1b"]), None);
        assert_eq!((titles(&asks), asks.cursor()), (vec!["◆  Storage  32 GB".to_owned()], None));
        assert_eq!(types(&ui, &input, &mut asks, &["q"]), None);
        assert_eq!(titles(&asks), ["◆  Leave without resizing?"]);
        assert_eq!(types(&ui, &input, &mut asks, &["\r", "m", "q", DOWN, "\r"]), Some(None));
        assert_eq!(written.shows().iter().rev().take(3).rev().collect::<Vec<_>>(), ["■  Storage", "│", ""]);
        // What may go already is not asked about: the size is.
        let mut asks = StorageAsk::new(&disk, None, |_| true, false);
        let marked = types(&ui, &input, &mut asks, &["m", "\r", "\r"]).flatten().expect("resized");
        assert_eq!(marked.size.bytes, disk.least(false));
        assert_eq!(written.shows().iter().rev().take(4).rev().collect::<Vec<_>>(), ["◇  Storage", format!("│  {}", disk.change(disk.least(false))).as_str(), "│", ""]);
        // Nothing changes: nothing is asked. And a terminal that went away
        // leaves, without a question nobody answers.
        let full = Storage { parts: vec![], ..disk.clone() };
        assert!(types(&ui, &input, &mut StorageAsk::new(&full, None, |_| false, false), &["\r"]).flatten().is_some());
        input.end();
        assert_eq!(ui.storage(&disk, None, |_| false), None);
    }

    #[test]
    fn a_place_asks_before_it_installs() {
        let (ui, written, input) = asked();
        let place = Place { total: 64, os: "iOS".into(), now: 32, name: "Fedora Remix".into(), bytes: 21 * split_bar::GB, boot_new: false, others: vec![("omarchy-a".into(), 21, true)], free: 0, resizable: true, erasable: true };
        let ask = |keys: &[&str]| types(&ui, &input, &mut PlaceAsk::new(&place, false), keys);
        assert_eq!(ask(&["\r", "erase", "\r"]), Some(Placed::Install));
        assert_eq!(written.shows(), ["◇  Storage", "│  Fedora Remix 21 GB, iOS stays 32 GB", "│", "◇  This erases omarchy-a (21 GB)", "│  erase", "│", ""]);
        assert_eq!(ask(&["\r", "\x1b", "r"]), Some(Placed::Resize));
        assert_eq!(written.shows()[6..], ["◇  Storage", "│  Resize iOS", "│", ""]);
        assert_eq!(ask(&["x", "e"]), Some(Placed::Erase));
        assert_eq!(ask(&["\x1b", "\r", "\x1b", DOWN, "\r"]), Some(Placed::Leave));
        assert_eq!(written.shows().iter().rev().take(3).rev().collect::<Vec<_>>(), ["■  Storage", "│", ""]);
        // Nothing is erased: one of two.
        let free = Place { others: vec![], erasable: false, ..place.clone() };
        assert_eq!(types(&ui, &input, &mut PlaceAsk::new(&free, false), &["e", "\r", DOWN, "\r", "\r", "\r"]), Some(Placed::Install));
        input.end();
        assert_eq!(ui.ask(&mut PlaceAsk::new(&place, false), &mut idle), Some(Placed::Leave));
    }

    #[test]
    fn the_account_is_one_question_and_says_what_the_device_needs() {
        use super::super::account_step::{Ends, Form, Known};
        let (ui, written, input) = asked();
        let mut form = Form::new(Known { user: "tablet".into(), ..Default::default() });
        let mut keys = ["12345678\r", "12345678\r", "\r"].iter();
        let ends = ui.ask(&mut form, &mut |form: &mut Form| {
            if !input.read() {
                return Pump::Idle;
            }
            // Said while the second row is typed: it stands in the frame's end.
            if keys.len() == 1 {
                let shown = written.shows();
                assert!(shown[..2] == ["◆  Password for the tablet user", "│  Password  ••••••••"] && shown[3..] == ["└  Unplug the cable", ""], "{shown:#?}");
            }
            input.give(keys.next().expect("answered by now").as_bytes());
            match form.needs((keys.len() == 1).then(|| "Unplug the cable".to_owned())) {
                true => Pump::Redraw,
                false => Pump::Idle,
            }
        });
        assert_eq!(ends, Some(Ends::Done));
        assert_eq!(written.shows()[..4], ["◇  Password for the tablet user", "│  Set", "│", "◇  SSH"]);
        // Left at its first question: whether to leave is asked by the caller.
        assert_eq!(types(&ui, &input, &mut Form::new(Known { user: "tablet".into(), ..Default::default() }), &["\x1b"]), Some(Ends::Left));
    }

    #[test]
    fn steps_wait_for_enter_or_for_their_end() {
        let (ui, written, input) = asked();
        let steps = ["Hold **Home** and **Power**".to_owned(), "Let go of **Power**".to_owned()];
        let mut asks = Steps::new("DFU mode", |room| numbered(&steps, room));
        assert_eq!(types(&ui, &input, &mut asks, &["x", "\r"]), Some(true));
        assert_eq!(written.shows(), ["◇  DFU mode", "│  Ready", "│", ""]);
        // Rows that only wait, and change as the step goes on.
        let mut asks = Steps::new("DFU mode", |room| numbered(&steps, room));
        asks.enter = false;
        let mut looks = 0;
        let ends = ui.ask(&mut asks, &mut |asks: &mut Steps| {
            looks += 1;
            match looks {
                1 => input.give(b"\r"),
                2 => {
                    assert_eq!(written.shows()[3..], ["◆  DFU mode", "│  1  Hold Home and Power", "│  2  Let go of Power", "└", ""]);
                    asks.set(|_| vec!["Keep holding".to_owned()]);
                    return Pump::Redraw;
                }
                3 => {
                    assert_eq!(written.shows()[3..], ["◆  DFU mode", "│  Keep holding", "└", ""]);
                    input.give(b"\x1b");
                }
                _ => {}
            }
            Pump::Idle
        });
        assert_eq!(ends, Some(false));
        assert_eq!(written.shows()[3..], ["■  DFU mode", "│", ""]);
    }

    #[test]
    fn a_moot_question_ends_and_leaves_its_title() {
        let (ui, written, input) = asked();
        let rows = [("Stable".to_owned(), String::new(), None), ("Edge".to_owned(), String::new(), None)];
        assert_eq!(types(&ui, &input, &mut List::new("Version", &rows).unwrap(), &[DOWN]), None);
        assert_eq!(written.shows(), ["■  Version", "│", ""]);
        // One that leaves nothing behind gives way to what comes next.
        assert_eq!(types(&ui, &input, &mut Pick::new(&[], "Leave?", &[], &["Go back", "Leave"]), &[]), None);
        ui.answered("Device", "iPad Air 2");
        assert_eq!(written.shows()[2..], ["◇  Device", "│  iPad Air 2", "│", ""]);
    }

    #[test]
    fn keys_typed_for_a_question_that_went_away_are_dropped() {
        let (ui, written, input) = asked();
        let rows = [("Stable".to_owned(), String::new(), None), ("Edge".to_owned(), String::new(), None)];
        // Enter is on its way when what was asked about goes away.
        let moot = ui.ask(&mut List::new("Version", &rows).unwrap(), &mut |_| {
            input.give(b"\r\r");
            Pump::Moot
        });
        assert!(moot.is_none() && input.read());
        // And one typed before the next question shows is no answer to it.
        input.give(b"\r");
        assert_eq!(types(&ui, &input, &mut List::new("System", &rows).unwrap(), &[DOWN, "\r"]), Some(Some(1)));
        assert_eq!(written.shows()[2..], ["◇  System", "│  Edge", "│", ""]);
    }

    #[test]
    fn what_is_said_while_a_question_is_asked_goes_above_it() {
        let (ui, written, input) = asked();
        let rows = [("Stable".to_owned(), String::new(), None), ("Edge".to_owned(), String::new(), None)];
        let mut looks = 0;
        let chosen = ui.ask(&mut List::new("Version", &rows).unwrap(), &mut |_| {
            looks += 1;
            match looks {
                // As another thread says it: the terminal is free between keys.
                1 => {
                    ui.warn("Brave Browser is using your iPad.");
                    ui.now("Downloading");
                    lock(ui.screen.as_ref().unwrap()).tick();
                }
                2 => {
                    assert_eq!(written.shows(), ["▲  Brave Browser is using your iPad.", "│", "◆  Version", "│  ● Stable", "│  ○ Edge", "└", ""]);
                    input.give(b"\x1b[B\r");
                }
                _ => {}
            }
            Pump::Idle
        });
        assert_eq!(chosen, Some(Some(1)));
        assert_eq!(written.shows(), ["▲  Brave Browser is using your iPad.", "│", "◇  Version", "│  Edge", "│", ""]);
    }

    /// Runs the test `name` again in a process of its own, where the colours,
    /// the run log and stderr are its alone; true in that process.
    fn alone(name: &str) -> bool {
        if std::env::var_os(ALONE).is_some() {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", &format!("commands::prompts::tests::{name}"), "--nocapture", "--test-threads=1"]).env(ALONE, "1").output().unwrap();
        assert!(out.status.success(), "{}\n{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        false
    }

    const ALONE: &str = "ORCHARD_PROMPTS_ALONE";

    /// The bytes cliclack's own list and password wrote in the approved
    /// build (0.5.8, read from its terminal row by row): what takes their
    /// place writes the same, colours included.
    #[test]
    fn a_choice_and_a_password_are_drawn_as_the_library_drew_them() {
        if !alone("a_choice_and_a_password_are_drawn_as_the_library_drew_them") {
            return;
        }
        console::set_colors_enabled(true);
        console::set_true_colors_enabled(true);
        const BLUE: &str = "\x1b[38;2;122;162;247m";
        const TRACK: &str = "\x1b[38;2;59;66;97m";
        const TITLE: &str = "\x1b[38;2;230;233;250m";
        let version = |mark: &str| format!("{mark}\x1b[0m  {TITLE}\x1b[1mVersion\x1b[0m");
        let mut list = Select::new("Version", &[("Edge".into(), String::new()), ("Stable".into(), String::new())]).unwrap();
        assert_eq!(list.rows(80), [
            version(&format!("{BLUE}◆")),
            format!("{BLUE}│\x1b[0m  {BLUE}●\x1b[0m {TITLE}Edge  \x1b[0m   \x1b[38;2;86;95;137m\x1b[0m"),
            format!("{BLUE}│\x1b[0m  \x1b[38;2;86;95;137m○\x1b[0m \x1b[38;2;169;177;214mStable\x1b[0m   \x1b[38;2;86;95;137m\x1b[0m"),
            format!("{BLUE}└\x1b[0m"),
        ]);
        assert_eq!(list.press(Key::Down), None);
        assert_eq!(list.rows(80)[2], format!("{BLUE}│\x1b[0m  {BLUE}●\x1b[0m {TITLE}Stable\x1b[0m   \x1b[38;2;86;95;137m\x1b[0m"));
        assert_eq!(list.closed(Some(&Some(1)), 80), [version("\x1b[38;2;158;206;106m◇"), format!("{TRACK}│\x1b[0m  \x1b[38;2;169;177;214mStable\x1b[0m"), format!("{TRACK}│\x1b[0m")]);
        assert_eq!(list.closed(Some(&None), 80), [version("\x1b[38;2;247;118;142m■"), format!("{TRACK}│\x1b[0m")]);
        // The recommended row loses its mark as the answer, and a hint has
        // its column.
        let ways = Select::new("How to enter DFU mode", &[("Through recovery (recommended)".into(), "the Mac does the first step".into()), ("Buttons only".into(), String::new())]).unwrap();
        assert!(ways.rows(80)[1].ends_with(&format!("{TITLE}Through recovery (recommended)\x1b[0m   \x1b[38;2;86;95;137mthe Mac does the first step\x1b[0m")));
        assert_eq!(ways.closed(Some(&Some(0)), 80)[1], format!("{TRACK}│\x1b[0m  \x1b[38;2;169;177;214mThrough recovery\x1b[0m"));

        let password = |mark: &str| format!("{mark}\x1b[0m  {TITLE}\x1b[1mRoot password of iOS\x1b[0m");
        let mut line = Line::secret("Root password of iOS", |_| Ok(()));
        assert_eq!(line.rows(80), [password(&format!("{BLUE}◆")), format!("{BLUE}│\x1b[0m  \x1b[7m \x1b[0m"), format!("{BLUE}└\x1b[0m")]);
        assert_eq!(line.press(Key::Enter), None);
        const YELLOW: &str = "\x1b[38;2;224;175;104m";
        assert_eq!(line.rows(80), [password(&format!("{YELLOW}▲")), format!("{YELLOW}│\x1b[0m  \x1b[7m \x1b[0m"), format!("{YELLOW}└  Input required\x1b[0m")]);
        for key in [Key::Char('a'), Key::Char('b')] {
            assert_eq!(line.press(key), None);
        }
        assert_eq!(line.rows(80), [password(&format!("{BLUE}◆")), format!("{BLUE}│\x1b[0m  ••\x1b[7m \x1b[0m"), format!("{BLUE}└\x1b[0m")]);
        assert_eq!(line.press(Key::Left), None);
        assert_eq!(line.rows(80)[1], format!("{BLUE}│\x1b[0m  •\x1b[7m•\x1b[0m"));
        const RED: &str = "\x1b[38;2;247;118;142m";
        assert_eq!(line.closed(Some(&None), 80), [password(&format!("{RED}■")), format!("{RED}│\x1b[0m  \x1b[2m\x1b[9m••\x1b[0m"), format!("{TRACK}│\x1b[0m")]);
        assert_eq!(line.press(Key::Enter), Some(Some("ab".into())));
        assert_eq!(line.closed(Some(&Some("ab".into())), 80), [password("\x1b[38;2;158;206;106m◇"), format!("{TRACK}│\x1b[0m  \x1b[2m••\x1b[0m"), format!("{TRACK}│\x1b[0m")]);
    }

    #[test]
    fn a_choice_takes_the_keys_the_library_took() {
        let (ui, written, input) = asked();
        let rows = [("Edge".to_owned(), "newest".to_owned()), ("Stable".to_owned(), String::new()), ("Old".to_owned(), String::new())];
        let ask = |keys: &[&str]| types(&ui, &input, &mut Select::new("Version", &rows).unwrap(), keys);
        // Tab is no key of it, the ends don't wrap, and Ctrl-C leaves it.
        assert_eq!(ask(&["\t", UP, DOWN, "j", "l", "\x1b[C", "\r"]), Some(Some(2)));
        assert_eq!(written.shows(), ["◇  Version", "│  Old", "│", ""]);
        assert_eq!(ask(&[DOWN, "k", "h", "\x1b[D", "\r"]), Some(Some(0)));
        assert_eq!(ask(&["\x03"]), Some(None));
        assert_eq!(written.shows()[6..], ["■  Version", "│", ""]);
        assert!(Select::new("Version", &rows).unwrap().takes_ctrl_c() && Select::new("Version", &[]).is_none());
        assert_eq!(ui.choose("Version", &[]), None);
    }

    #[test]
    fn a_line_is_typed_and_changed_until_it_is_right() {
        let (ui, written, input) = asked();
        let mut line = Line::new("Apple ID", |typed| if typed.contains('@') { Ok(()) } else { Err("An Apple ID is an email address".to_owned()) });
        assert_eq!(types(&ui, &input, &mut line, &["meexample.com", "\r"]), None);
        assert_eq!(line.rows(60).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect::<Vec<_>>(), ["▲  Apple ID", "│  meexample.com", "└  An Apple ID is an email address"]);
        // What was typed stays, and is changed where the mark stands.
        let home_right = ["\x1b[H", "\x1b[C", "\x1b[C", "@", "x", "\x7f", "\x1b[F", "\r"];
        assert_eq!(types(&ui, &input, &mut line, &home_right), Some(Some("me@example.com".into())));
        assert_eq!(written.shows()[3..], ["◇  Apple ID", "│  me@example.com", "│", ""]);
        assert_eq!(types(&ui, &input, &mut Line::new("Apple ID", |_| Ok(())), &["me", "\x1b"]), Some(None));
        assert_eq!(written.shows()[6..], ["■  Apple ID", "│  me", "│", ""]);
    }

    /// In a process of its own (the log is the process's): a password is
    /// hidden from the log before anything is done with it, a wrong one too.
    #[test]
    fn a_password_never_reaches_the_log() {
        if !alone("a_password_never_reaches_the_log") {
            return;
        }
        let path = std::env::temp_dir().join(format!("orchard-prompts-secret-{}.log", std::process::id()));
        orchard_cache::runlog::start_at(&path, "test").expect("started");
        let (ui, written, input) = asked();
        let check = |typed: &str| {
            orchard_cache::note!("unlocking with {typed}");
            if typed.ends_with('!') { Ok(()) } else { Err("That password is wrong".to_owned()) }
        };
        let mut line = Line::secret("Root password of iOS", check);
        assert_eq!(types(&ui, &input, &mut line, &["hunter2-secret", "\r"]), None);
        // Not taken: it starts empty, and what is typed next is the whole of it.
        assert_eq!(line.rows(60).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect::<Vec<_>>(), ["▲  Root password of iOS", "│", "└  That password is wrong"]);
        assert_eq!(types(&ui, &input, &mut line, &["hunter2-secret!", "\r"]), Some(Some("hunter2-secret!".into())));
        let shown = written.shows();
        assert_eq!(shown[shown.len() - 4..], ["◇  Root password of iOS", "│  •••••••••••••••", "│", ""]);
        let log = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(!log.contains("hunter2") && log.matches("unlocking with (hidden)").count() == 2 && log.contains("Root password of iOS: (hidden)"), "{log}");
    }

    /// In a process of its own, on a terminal of its own (a pty): lines as
    /// the driver's threads write them to stderr, and notes for the log,
    /// come the whole time the Ui lives and after it ended, while questions
    /// are asked and answered. None of them is on the terminal; all of them
    /// are in the log.
    #[test]
    fn no_log_line_reaches_the_terminal() {
        const NAME: &str = "commands::prompts::tests::no_log_line_reaches_the_terminal";
        if let Some(log) = std::env::var_os(ALONE) {
            let ui = Ui::on(Term::new(Some(std::path::Path::new(&log))), "orchard install");
            // Started once the Ui is there, as the driver has to be.
            let (ui, stop, asked) = (Arc::new(ui), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let noisy = {
                let (ui, stop, asked) = (Arc::downgrade(&ui), stop.clone(), asked.clone());
                std::thread::spawn(move || {
                    let mut warned = None;
                    for n in 0.. {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        eprintln!("[{:05.1}] [driver] effect: Fetch {n}", n as f32 / 10.);
                        orchard_cache::note!("a note for the log {n}");
                        // What the person has to know is said while the first
                        // question is open: above it.
                        if asked.load(Ordering::SeqCst) && *warned.get_or_insert(n) + 25 == n {
                            if let Some(ui) = ui.upgrade() {
                                ui.warn("Brave Browser is using your iPad.");
                            }
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                })
            };
            ui.now("Reading the list of systems");
            std::thread::sleep(Duration::from_millis(100));
            let row = |name: &str| (name.to_owned(), String::new());
            asked.store(true, Ordering::SeqCst);
            assert_eq!(ui.choose("Version", &[row("Edge"), row("Stable")]), Some(1));
            assert_eq!(ui.choose("How to enter DFU mode", &[row("Through recovery"), row("Buttons only")]), None);
            assert_eq!(ui.password("Root password of iOS", |_| Ok(())).as_deref(), Some("alpine"));
            assert!(ui.erases(&["Debian (31 GB)".to_owned()]));
            ui.end("Nothing was changed");
            drop(Arc::try_unwrap(ui).ok().expect("the thread holds no Ui"));
            // The driver's threads may outlive the Ui for a moment.
            std::thread::sleep(Duration::from_millis(150));
            stop.store(true, Ordering::SeqCst);
            noisy.join().unwrap();
            return;
        }
        use std::os::fd::{FromRawFd, OwnedFd};
        let log = std::env::temp_dir().join(format!("orchard-prompts-pty-{}.log", std::process::id()));
        let (mut terminal, mut its) = (0, 0);
        let mut size = libc::winsize { ws_row: 40, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: a new pty; both ends are owned below.
        assert_eq!(unsafe { libc::openpty(&mut terminal, &mut its, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) }, 0);
        let (terminal, its) = unsafe { (OwnedFd::from_raw_fd(terminal), OwnedFd::from_raw_fd(its)) };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(ALONE, &log)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .stdin(its.try_clone().unwrap())
            .stderr(its)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Each question is answered once it is on the screen, the first one
        // once the warning stands above it.
        let steps: [(&str, &[u8]); 5] = [("Brave Browser is using", b"\x1b[B\r"), ("◆  How to enter DFU mode", b"\x03"), ("◆  Root password of iOS", b"alpine\r"), ("Type erase to continue", b"erase\r"), ("Nothing was changed", b"")];
        let (mut bytes, mut step, since) = (Vec::new(), 0, Instant::now());
        let mut status = None;
        while status.is_none() && since.elapsed() < Duration::from_secs(20) {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd { fd: terminal.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let mut read = [0u8; 4096];
            // SAFETY: poll and read on the pty this test owns.
            let n = unsafe {
                match libc::poll(&mut fd, 1, 20) {
                    1.. => libc::read(terminal.as_raw_fd(), read.as_mut_ptr().cast(), read.len()),
                    _ => 0,
                }
            };
            bytes.extend_from_slice(&read[..n.max(0) as usize]);
            if step < steps.len() && shows(&bytes).iter().any(|row| row.contains(steps[step].0)) {
                let keys = steps[step].1;
                // SAFETY: writes the keys to the pty.
                assert_eq!(unsafe { libc::write(terminal.as_raw_fd(), keys.as_ptr().cast(), keys.len()) }, keys.len() as isize);
                step += 1;
            }
            if n <= 0 {
                status = child.try_wait().unwrap();
            }
        }
        let _ = child.kill();
        let written = String::from_utf8_lossy(&bytes).into_owned();
        let logged = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        let shown = shows(&bytes);
        assert!(status.is_some_and(|status| status.success()), "{status:?} at step {step}\n{shown:#?}\n{logged}");
        for line in ["[driver]", "effect:", "a note for the log", "] ["] {
            assert!(!written.contains(line), "{line} is on the terminal:\n{shown:#?}");
        }
        // They came the whole time, and are in the log.
        assert!(logged.contains("effect: Fetch 0") && logged.matches("[driver]").count() > 100 && logged.contains("a note for the log 100"), "{logged}");
        assert_eq!(shown, [
            "┌  orchard install",
            "│",
            "▲  Brave Browser is using your iPad.",
            "│",
            "◇  Version",
            "│  Stable",
            "│",
            "■  How to enter DFU mode",
            "│",
            "◇  Root password of iOS",
            "│  ••••••",
            "│",
            "◇  This erases Debian (31 GB)",
            "│  erase",
            "│",
            "└  Nothing was changed",
            "",
        ]);
    }

    /// A screen that writes into what is returned with it, 60 columns wide.
    fn screen() -> (Screen, Written) {
        let written = Written::default();
        (Screen { term: Term::wide(Box::new(written.clone()), Some(60)), live: None, since: Instant::now(), drawn: 0, open: None, asking: false, pointed: None }, written)
    }

    #[test]
    fn a_warning_goes_above_an_open_step_and_the_step_stays() {
        let (mut screen, written) = screen();
        screen.settle(&answer_rows("Device", "iPad Air"));
        let step = open("◆", BLUE, "DFU mode", ["  1  Hold Home and Power".to_owned()]);
        screen.block(&step);
        screen.warn("Brave Browser is using your iPad.");
        assert_eq!(written.shows(), ["◇  Device", "│  iPad Air", "│", "▲  Brave Browser is using your iPad.", "│", "◆  DFU mode", "│  1  Hold Home and Power", "└", ""]);
        // The step is still the block: its next state is drawn over it, not
        // over the warning.
        screen.block(&open("◆", BLUE, "DFU mode", ["  2  Let go of Power".to_owned()]));
        screen.tell("It takes a moment.");
        assert_eq!(written.shows()[3..], ["▲  Brave Browser is using your iPad.", "│", "│  It takes a moment.", "│", "◆  DFU mode", "│  2  Let go of Power", "└", ""]);
        screen.answered("DFU mode", "Ready");
        assert_eq!(written.shows()[7..], ["◇  DFU mode", "│  Ready", "│", ""]);
    }

    #[test]
    fn a_warning_over_the_account_form_leaves_the_form_drawn() {
        let (mut screen, written) = screen();
        let form = super::super::account_step::Form::new(super::super::account_step::Known { user: "tablet".into(), ..Default::default() });
        screen.block(&form.rows(60, None));
        let before = written.shows();
        screen.warn("If your Mac asks to connect your iPad, click **Allow** each time.");
        screen.warn("Unplug the cable at your iPad and plug it back in.");
        let after = written.shows();
        assert_eq!(before, ["◆  Password for the tablet user", "│  Password", "└", ""]);
        assert!(after.ends_with(&before) && after.len() == before.len() + 5 && after[0].starts_with("▲  If your Mac asks"), "{after:#?}");
    }

    #[test]
    fn a_warning_goes_above_the_live_line_which_turns_on() {
        let (mut screen, written) = screen();
        screen.live = Some(Live::Turning("Downloading".into(), String::new()));
        screen.tick();
        screen.warn("Brave Browser is using your iPad.");
        let shown = written.shows();
        assert!(shown[0] == "▲  Brave Browser is using your iPad." && shown[2].ends_with("  Downloading") && shown.len() == 4, "{shown:#?}");
    }

    #[test]
    fn a_failed_try_is_a_step_of_its_own() {
        let plain = |over, room| failed_rows("Your iPad started iPadOS again.", over, room).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect::<Vec<_>>();
        assert_eq!(plain(false, 60), ["▲  That didn't work", "│  Your iPad started iPadOS again.", "│", "│  Enter try again · Esc cancel", "└"]);
        assert_eq!(plain(true, 60), ["▲  That didn't work", "│  Your iPad started iPadOS again.", "│"]);
        assert!(plain(false, 24).iter().all(|row| term::text_width(row) <= 24));
    }

    #[test]
    fn what_is_good_to_know_stands_below_the_closed_frame() {
        let plain = |says: &str, commands: &[(&str, String)], note: &str| closing(says, commands, note, 60).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect::<Vec<_>>();
        let commands = [("Sign in", "ssh ipad".to_owned()), ("After a restart", "orchard launch".to_owned())];
        assert_eq!(plain("Omarchy A is running.", &commands, ""), ["└", "", "   Omarchy A is running.", "", "   Sign in           ssh ipad", "   After a restart   orchard launch", ""]);
        assert_eq!(plain("", &[], "It starts by itself."), ["└", "", "   It starts by itself.", ""]);
    }

    /// The terminal installer's screens as proposed, for a picture:
    /// `cargo test -p orchard-cli --lib the_install_proposal -- --ignored --nocapture`.
    #[test]
    #[ignore = "a design to look at"]
    fn the_install_proposal() {
        for set in [console::set_colors_enabled, console::set_true_colors_enabled] {
            set(true);
        }
        let intro = || Look.format_intro(&strong(TITLE, "Install Fedora Remix")).lines().map(str::to_owned).collect::<Vec<_>>();
        let warn = |text: &str| vec![format!("{}  {}", ink(YELLOW, "▲"), rich(text, YELLOW, 80).concat()), side(TRACK)];
        let live = |text: &str, percent: usize| vec![format!("{}  {}  {}  {percent:>3}%", ink(VIOLET, "◒"), strong(TITLE, text), cells(BAR * percent / 100, BAR))];
        let step = |title: &str, rows: Vec<String>| open("◆", BLUE, &strong(TITLE, title), rows.into_iter().map(|row| format!("  {row}")));
        let show = |name: &str, parts: Vec<Vec<String>>| println!("@@{name}\n{}", parts.concat().join("\n"));
        let device = || answer_rows("Device", "iPhone 6s, iOS 15.3.1");
        let browser = || warn("Brave Browser is using your iPhone.");
        let dfu = || answer_rows("DFU mode", "Ready, let go of the buttons");
        let account = || answer_rows("Account", "tablet, SSH from this Mac");
        show("1  DFU mode", vec![intro(), device(), browser(), step("DFU mode", super::super::dfu_steps::half_way(76))]);
        let form = super::super::account_step::Form::new(super::super::account_step::Known { user: "tablet".into(), ..Default::default() });
        show("2  Account, while the iPhone starts", vec![intro(), device(), browser(), dfu(), form.rows(80, None)]);
        let disk = Storage { total: 32 * split_bar::GB, os: "iOS".into(), now: 27 * split_bar::GB, used: 14 * split_bar::GB, floor: 14 * split_bar::GB, parts: vec![("Fedora Remix".into(), 5)], ..Default::default() };
        let rows: Vec<String> = storage::screen(&disk, &disk.start(), 88)
            .into_iter()
            .map(|line| line.painted)
            .filter(|row| !console::strip_ansi_codes(row).contains("free"))
            .map(|row| row.replace(&ink(RED, "will be erased"), &ink(GREEN, "new")).replace("38;2;247;118;142mwill be erased", "38;2;158;206;106mnew"))
            .map(|row| if console::strip_ansi_codes(&row).contains("Enter apply") { format!("  {}", ink(MUTED, "← → size · m smallest · Enter install · Esc cancel")) } else { row })
            .collect();
        show("3  Storage: the whole disk, nothing happens before Enter", vec![intro(), device(), browser(), dfu(), account(), open("◆", BLUE, &format!("{}  {}", strong(TITLE, "Storage"), ink(MUTED, "32 GB")), rows)]);
        let storage = || answer_rows("Storage", "Fedora Remix 5 GB, iOS stays 27 GB");
        show("4  Only if something is still downloading", vec![intro(), device(), browser(), dfu(), account(), storage(), live("Downloading iPhone firmware", 45)]);
        show("5  Installing", vec![intro(), device(), browser(), dfu(), account(), storage(), live("Installing Fedora Remix", 62)]);
        show("6  The whole run, at its end", vec![intro(), device(), browser(), dfu(), account(), storage(),
            vec![format!("{}  {}", ink(GREEN, "◇"), strong(GREEN, "Installed Fedora Remix in 17 seconds")), side(TRACK)],
            answer_rows("Sign in", "ssh iphone-2"),
            vec![format!("{}  {} {}", ink(TRACK, "└"), ink(FG, "After a restart, start it with"), ink(BLUE, "orchard launch"))]]);
    }
}
