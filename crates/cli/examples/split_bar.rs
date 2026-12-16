//! A test piece, not part of the installer: the split's size chosen on a
//! bar with the arrow keys, to tune how that should feel before it goes in.
//! Only the standard library (the terminal is set with stty), so it builds
//! on its own, whatever state the workspace is in:
//!
//!   rustc -O crates/cli/examples/split_bar.rs -o /tmp/split-bar && /tmp/split-bar
//!   /tmp/split-bar TOTAL IOS_NOW IOS_USED IOS_MINIMUM [NAME] [PARTITION:GB:FILESYSTEM ...]
//!
//! First what is there: the storage as one bar across the terminal and a
//! line for each part of it. Then the new split, on a second bar whose
//! boundary moves with the keys.
//!
//! Two rules it keeps:
//! - Every key press moves the boundary visibly. It is drawn to an eighth of
//!   a cell (the block characters ▏▎▍▌▋▊▉), and where even that is coarser
//!   than a GB (a large disk in a narrow window) a press moves by as many GB
//!   as one eighth is.
//! - Nothing else moves when it does: every number has its own column of a
//!   fixed width, the message has a line of its own that is there whether it
//!   says something or not, and the parts of the bar that don't change are
//!   placed once, not rounded again against the part that does.
//!
//! Keys: ← → one GB, ↓ ↑ (or shift ← →) ten the same way, Home/End the limits, digits
//! type a size, Enter takes it, Esc or q leaves.
use std::io::{Read, Write};
use std::process::{Command, Stdio};

type Rgb = (u8, u8, u8);
const FG: Rgb = (192, 202, 245);
const SUB: Rgb = (169, 177, 214);
const MUTED: Rgb = (120, 124, 153);
const YELLOW: Rgb = (224, 175, 104);
const GREEN: Rgb = (158, 206, 106);
/// iPadOS: what it uses, and the rest of its share.
const USED: Rgb = (130, 136, 170);
const SPARE: Rgb = (65, 72, 104);
/// What is there after iPadOS now, one shade a partition; then free space.
const THERE: [Rgb; 3] = [(92, 99, 150), (112, 104, 168), (78, 86, 128)];
const EMPTY: Rgb = (32, 35, 52);
/// The new system's share.
const FROM: Rgb = (122, 162, 247);
const TO: Rgb = (187, 154, 247);

/// Every line starts here.
const INDENT: &str = "  ";

/// The least the system gets, whatever the storage.
const LEAST: u32 = 3;

fn fg(c: Rgb) -> String {
    format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2)
}
fn bg(c: Rgb) -> String {
    format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2)
}
const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty").args(args).stdin(Stdio::inherit()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The terminal's columns, asked each time: a resized window is followed.
fn columns() -> usize {
    stty(&["size"]).and_then(|s| s.split_whitespace().nth(1)?.parse().ok()).filter(|&c| c >= 24).unwrap_or(80)
}

struct Partition {
    name: String,
    gb: u32,
    filesystem: String,
}

struct Storage {
    total: u32,
    ios_now: u32,
    ios_used: u32,
    /// What iPadOS can't shrink below.
    ios_minimum: u32,
    /// The system being installed.
    name: String,
    /// What is after iPadOS now, in disk order.
    after: Vec<Partition>,
}

impl Storage {
    fn most(&self) -> u32 {
        self.total.saturating_sub(self.ios_minimum)
    }
    fn unallocated(&self) -> u32 {
        self.total.saturating_sub(self.ios_now + self.after.iter().map(|p| p.gb).sum::<u32>())
    }
}

/// A bar of `width` cells from parts of (GB, colour), each at least one cell
/// where it is more than nothing, the whole exactly `width`.
fn cells(parts: &[(u32, Rgb)], total: u32, width: usize) -> Vec<Rgb> {
    let mut sizes: Vec<usize> = parts.iter().map(|(gb, _)| if *gb == 0 { 0 } else { ((f64::from(*gb) / f64::from(total)) * width as f64).round().max(1.0) as usize }).collect();
    // The rounding's remainder goes to (or comes off) the largest part.
    let sum: usize = sizes.iter().sum();
    if let Some(largest) = (0..sizes.len()).max_by_key(|&i| sizes[i]) {
        sizes[largest] = (sizes[largest] + width).saturating_sub(sum);
    }
    let mut out = Vec::with_capacity(width);
    for (size, (_, colour)) in sizes.iter().zip(parts) {
        out.extend(std::iter::repeat_n(*colour, *size));
    }
    out.resize(width, EMPTY);
    out
}

fn paint(cells: &[Rgb]) -> String {
    let mut out = String::new();
    for c in cells {
        out += &format!("{} ", bg(*c));
    }
    out + RESET
}

/// How many GB one key press moves: one, or as many as an eighth of a cell
/// stands for where that is more, so that every press shows.
fn step_of(total: u32, width: usize) -> u32 {
    (f64::from(total) / (width * 8) as f64).ceil().max(1.0) as u32
}

/// The handle: one cell wide (the least a band can be and still start at
/// any eighth) and three rows tall, so that it sticks out above and below
/// the bar. HANDLE=N in the environment tries another width in cells; 0 is
/// none, the boundary alone.
const HANDLE: Rgb = (255, 255, 255);
fn handle_cells() -> usize {
    std::env::var("HANDLE").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
}

/// Where the handle is, in eighths of a cell: centred on the boundary and
/// kept inside the bar.
fn handle_span(s: &Storage, ios: u32, width: usize) -> (usize, usize) {
    let units = width * 8;
    let boundary = ((f64::from(ios) / f64::from(s.total)) * units as f64).round() as usize;
    let band = handle_cells() * 8;
    let from = boundary.saturating_sub(band / 2).min(units.saturating_sub(band));
    (from, from + band)
}

/// The row above and the row below the bar: nothing but the handle's ends,
/// half a row tall, so that it stands out of the bar by half a cell each
/// way. CAPS=full in the environment makes them a whole row.
///
/// A cell can be half as tall or cut at an eighth of its width, not both:
/// the characters for half a row come whole or as quarters (▄ ▗ ▖ above,
/// ▀ ▝ ▘ below). So the ends go to the nearest half cell, while the handle
/// on the bar itself goes to the eighth: they can sit a quarter cell apart.
fn handle_row(s: &Storage, ios: u32, width: usize, above: bool) -> String {
    const EIGHTHS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let (from, to) = handle_span(s, ios, width);
    let full = std::env::var("CAPS").is_ok_and(|v| v == "full");
    let mut out = String::new();
    if !full && to > from {
        // To the nearest half cell, a cell wide.
        let halves = ((from + 2) / 4).min(width * 2 - 2);
        let (cell, shifted) = (halves / 2, halves % 2 == 1);
        for i in 0..width {
            let piece = match (i == cell, i == cell + 1, shifted) {
                (true, _, false) => Some(if above { '▄' } else { '▀' }),
                (true, _, true) => Some(if above { '▗' } else { '▝' }),
                (_, true, true) => Some(if above { '▖' } else { '▘' }),
                _ => None,
            };
            match piece {
                Some(c) => out += &format!("{}{c}{RESET}", fg(HANDLE)),
                None => out.push(' '),
            }
        }
        return out;
    }
    for i in 0..width {
        let (start, end) = (i * 8, i * 8 + 8);
        if to <= start || from >= end {
            out.push(' ');
        } else if from <= start && to >= end {
            out += &format!("{} {RESET}", bg(HANDLE));
        } else if from > start {
            // Empty up to the handle's left edge: the character's part is
            // the empty one, so it is drawn reversed.
            out += &format!("\x1b[7m{}{}{RESET}", fg(HANDLE), EIGHTHS[from - start]);
        } else {
            out += &format!("{}{}{RESET}", fg(HANDLE), EIGHTHS[to - start]);
        }
    }
    out
}

/// The new split's bar: iPadOS up to `ios` GB, then the system, and a
/// handle on the boundary between them. What iPadOS uses and where the
/// system's colours start are placed once, by the cell; the boundary and
/// the handle to an eighth of a cell.
///
/// A cell shows two colours at most, split at an eighth: the part on the
/// left in the character's colour (▏▎▍▌▋▊▉), the rest in the background's.
/// The handle is a band of whole cells' width that starts anywhere: its
/// first cell is "iPadOS, then handle", its last "handle, then the system".
fn split_bar(s: &Storage, ios: u32, width: usize) -> String {
    const EIGHTHS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let cell = |gb: u32| ((f64::from(gb) / f64::from(s.total)) * width as f64).round() as usize;
    let used_end = cell(s.ios_used).max(1);
    let units = width * 8;
    let boundary = ((f64::from(ios) / f64::from(s.total)) * units as f64).round() as usize;
    let first = cell(s.ios_minimum).min(width);
    let (from, to) = handle_span(s, ios, width);
    let band = to - from;
    // What is at an eighth: iPadOS, the handle or the system.
    let colour_at = |unit: usize| -> Rgb {
        let i = unit / 8;
        if band > 0 && (from..to).contains(&unit) {
            HANDLE
        } else if unit < boundary {
            if i < used_end { USED } else { SPARE }
        } else {
            // The gradient starts where iPadOS can end at the earliest, so
            // its colours stay where they are while the boundary moves.
            mix(FROM, TO, i.saturating_sub(first) as f64 / (width - first).max(1) as f64)
        }
    };
    let mut out = String::new();
    for i in 0..width {
        let (left, right) = (colour_at(i * 8), colour_at(i * 8 + 7));
        // Where the cell changes colour, if it does (once at most: the
        // handle is a cell wide or more, or there is none).
        let change = (1..8).find(|k| colour_at(i * 8 + k) != left);
        // EDGE=reverse in the environment draws a cell whose right part is
        // the handle the other way round (the same picture, asked for
        // differently): a terminal that leaves a dark fringe where a dark
        // character meets a white background may not do so then.
        let reverse = right == HANDLE && std::env::var("EDGE").is_ok_and(|v| v == "reverse");
        match change {
            Some(k) if reverse => out += &format!("\x1b[7m{}{}{}\x1b[27m", fg(right), bg(left), EIGHTHS[k]),
            Some(k) => out += &format!("{}{}{}", bg(right), fg(left), EIGHTHS[k]),
            None => out += &format!("{} ", bg(left)),
        }
    }
    out + RESET
}

/// A line of the breakdown: a swatch in the bar's colour, the name, its
/// size, and what there is to say about it. Each in a column of its own.
fn part(colour: Rgb, name: &str, name_width: usize, size: &str, note: &str, strong: bool) -> String {
    let tone = if strong { FG } else { SUB };
    // What the note has room for: the line never reaches the terminal's edge,
    // which would wrap it and move everything under it.
    let room = (columns() - 1).saturating_sub(INDENT.len() + 2 + name_width + 2 + 6 + 2);
    let note: String = if note.chars().count() > room { note.chars().take(room.saturating_sub(1)).collect::<String>().trim_end().to_owned() + "…" } else { note.to_owned() };
    format!("{INDENT}{}■{} {}{:<name_width$}{}  {}{:>3} GB{}  {}{}{}", fg(colour), RESET, fg(tone), name, RESET, fg(tone), size, RESET, fg(MUTED), note, RESET)
}

fn there(s: &Storage, width: usize) -> Vec<String> {
    let name_width = s.after.iter().map(|p| p.name.chars().count()).chain([6, s.name.chars().count()]).max().unwrap_or(6);
    let mut parts = vec![(s.ios_used, USED), (s.ios_now.saturating_sub(s.ios_used), SPARE)];
    parts.extend(s.after.iter().enumerate().map(|(i, p)| (p.gb, THERE[i % THERE.len()])));
    parts.push((s.unallocated(), EMPTY));
    let mut lines = vec![format!("{INDENT}{BOLD}{}Storage{RESET}  {}{} GB{}", fg(FG), fg(MUTED), s.total, RESET), format!("{INDENT}{}", paint(&cells(&parts, s.total, width)))];
    let spare = s.ios_now.saturating_sub(s.ios_used);
    lines.push(part(USED, "iPadOS", name_width, &s.ios_now.to_string(), &format!("{} GB used · {} GB free", s.ios_used, spare), false));
    for (i, p) in s.after.iter().enumerate() {
        lines.push(part(THERE[i % THERE.len()], &p.name, name_width, &p.gb.to_string(), &p.filesystem, false));
    }
    if s.unallocated() > 0 {
        lines.push(part(EMPTY, "free", name_width, &s.unallocated().to_string(), "not in use", false));
    }
    lines
}

fn split(s: &Storage, linux: u32, typed: &str, note: Option<&str>, width: usize) -> Vec<String> {
    let name_width = s.after.iter().map(|p| p.name.chars().count()).chain([6, s.name.chars().count()]).max().unwrap_or(6);
    let ios = s.total - linux;
    let mut lines = vec![
        format!("{INDENT}{BOLD}{}New split{RESET}", fg(FG)),
        format!("{INDENT}{}", handle_row(s, ios, width, true)),
        format!("{INDENT}{}", split_bar(s, ios, width)),
        format!("{INDENT}{}", handle_row(s, ios, width, false)),
    ];
    // The change against now, in a column as wide as its widest value.
    let change = |now: u32, then: u32| match then.cmp(&now) {
        std::cmp::Ordering::Greater => format!("{:>7}", format!("+{} GB", then - now)),
        std::cmp::Ordering::Less => format!("{:>7}", format!("−{} GB", now - then)),
        std::cmp::Ordering::Equal => format!("{:>7}", "as now"),
    };
    lines.push(part(USED, "iPadOS", name_width, &ios.to_string(), &format!("{}  {} GB free", change(s.ios_now, ios), ios.saturating_sub(s.ios_used)), true));
    let before: u32 = s.after.iter().map(|p| p.gb).sum();
    let replaces = match s.after.as_slice() {
        [] => String::new(),
        [one] => format!("  replaces {}", one.name),
        many => format!("  replaces {} and {}", many[..many.len() - 1].iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "), many[many.len() - 1].name),
    };
    // What is being typed stands where the size is, in its column.
    let size = if typed.is_empty() { linux.to_string() } else { format!("{}{typed}{}{}", fg(FROM), RESET, fg(FG)) };
    let size = if typed.is_empty() { size } else { format!("{}{size}", " ".repeat(3usize.saturating_sub(typed.chars().count()))) };
    lines.push(part(mix(FROM, TO, 0.5), &s.name, name_width, &size, &format!("{}{replaces}", if before > 0 { change(before, linux) } else { format!("{:>7}", "new") }), true));
    // The message's own line: there whether it says something or not.
    lines.push(format!("{INDENT}{}{}{}", fg(YELLOW), note.unwrap_or_default(), RESET));
    // The keys, as many as fit.
    let step = step_of(s.total, width);
    let keys = [format!("← → {step} GB"), format!("↑ ↓ {} GB", step * 10), "type a size".to_owned(), "Enter takes it".to_owned(), "Esc leaves".to_owned()];
    let mut line = String::new();
    for k in &keys {
        if line.chars().count() + k.chars().count() + 3 > width {
            break;
        }
        line += if line.is_empty() { "" } else { " · " };
        line += k;
    }
    lines.push(format!("{INDENT}{}{}{}", fg(MUTED), line, RESET));
    lines
}

thread_local! {
    static LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bars' width: the terminal's, less the indent on both sides.
fn bar_width() -> usize {
    (columns() - 1).saturating_sub(2 * INDENT.len()).max(16)
}

/// Draws both parts; again in place from the second time on.
fn draw(s: &Storage, linux: u32, typed: &str, note: Option<&str>) {
    let width = bar_width();
    let mut lines = there(s, width);
    lines.push(String::new());
    lines.extend(split(s, linux, typed, note, width));
    let before = LAST.with(|l| l.replace(lines.len()));
    let mut out = String::new();
    if before > 0 {
        out += &format!("\x1b[{before}A");
    }
    for line in &lines {
        out += &format!("\r\x1b[2K{line}\n");
    }
    for _ in lines.len()..before {
        out += "\r\x1b[2K\n";
    }
    if before > lines.len() {
        out += &format!("\x1b[{}A", before - lines.len());
    }
    print!("{out}");
    std::io::stdout().flush().ok();
}

enum Key {
    Left,
    Right,
    /// Ten times as far, towards more for the system (left) or less.
    FarLeft,
    FarRight,
    Home,
    End,
    Digit(char),
    Backspace,
    Enter,
    Quit,
    Other,
}

fn key(input: &mut impl Read) -> Key {
    let mut b = [0u8; 1];
    if input.read(&mut b).unwrap_or(0) == 0 {
        return Key::Quit;
    }
    match b[0] {
        b'\r' | b'\n' => Key::Enter,
        b'q' | 3 => Key::Quit,
        0x7f | 8 => Key::Backspace,
        b'h' => Key::Left,
        b'l' => Key::Right,
        b'k' => Key::FarRight,
        b'j' => Key::FarLeft,
        c @ b'0'..=b'9' => Key::Digit(c as char),
        0x1b => {
            // An escape sequence, or Esc alone (nothing follows within min 0 time 1).
            let mut seq = Vec::new();
            while seq.len() < 6 && input.read(&mut b).unwrap_or(0) == 1 {
                seq.push(b[0]);
                if b[0].is_ascii_alphabetic() || b[0] == b'~' {
                    break;
                }
            }
            match seq.as_slice() {
                [] => Key::Quit,
                [b'[', b'D'] | [b'O', b'D'] => Key::Left,
                [b'[', b'C'] | [b'O', b'C'] => Key::Right,
                // Up is more for iPadOS, as right is; down more for the system.
                [b'[', b'A'] | [b'O', b'A'] => Key::FarRight,
                [b'[', b'B'] | [b'O', b'B'] => Key::FarLeft,
                // Shift with left and right: ten at a time, the same way.
                [b'[', b'1', b';', b'2', b'D'] => Key::FarLeft,
                [b'[', b'1', b';', b'2', b'C'] => Key::FarRight,
                [b'[', b'H'] | [b'O', b'H'] | [b'[', b'1', b'~'] => Key::Home,
                [b'[', b'F'] | [b'O', b'F'] | [b'[', b'4', b'~'] => Key::End,
                _ => Key::Other,
            }
        }
        _ => Key::Other,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, otherwise: u32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(otherwise);
    let mut after: Vec<Partition> = args
        .iter()
        .skip(5)
        .filter_map(|a| {
            let mut f = a.split(':');
            Some(Partition { name: f.next()?.to_owned(), gb: f.next()?.parse().ok()?, filesystem: f.next().unwrap_or_default().to_owned() })
        })
        .collect();
    if args.len() <= 5 {
        after = vec![Partition { name: "boot".into(), gb: 1, filesystem: "ext4".into() }, Partition { name: "debian".into(), gb: 67, filesystem: "ext4".into() }];
    }
    let s = Storage { total: number(0, 128), ios_now: number(1, 60), ios_used: number(2, 54), ios_minimum: number(3, 56), name: args.get(4).cloned().unwrap_or_else(|| "Debian".into()), after };
    if s.most() < LEAST {
        eprintln!("iPadOS can spare {} GB; {} needs at least {LEAST}", s.most(), s.name);
        std::process::exit(1);
    }
    let Some(saved) = stty(&["-g"]) else {
        eprintln!("this needs a terminal");
        std::process::exit(1);
    };
    // Keys one at a time, unechoed; a read gives up after 0.1 s, which tells
    // Esc alone from the start of an arrow key.
    stty(&["-icanon", "-echo", "-isig", "min", "0", "time", "1"]);
    print!("\x1b[?25l");
    let mut linux = (s.total - s.ios_now).clamp(LEAST, s.most());
    let (mut typed, mut note): (String, Option<String>) = (String::new(), None);
    let mut input = std::io::stdin();
    let taken = loop {
        draw(&s, linux, &typed, note.as_deref());
        // Wait for a key, redrawing as the window changes size.
        let mut width = columns();
        let pressed = loop {
            let mut b = [0u8; 1];
            match input.read(&mut b) {
                Ok(1) => break b[0],
                _ => {
                    let now = columns();
                    if now != width {
                        width = now;
                        draw(&s, linux, &typed, note.as_deref());
                    }
                }
            }
        };
        let pressed = key(&mut std::io::Cursor::new([pressed]).chain(&mut input));
        note = None;
        let by = i64::from(step_of(s.total, bar_width()));
        let mut step = |by: i64, typed: &mut String| {
            typed.clear();
            let wanted = i64::from(linux) + by;
            let (least, most) = (i64::from(LEAST), i64::from(s.most()));
            if wanted > most {
                note = Some(format!("iPadOS can't go below {} GB: it uses {} GB.", s.ios_minimum, s.ios_used));
            } else if wanted < least {
                note = Some(format!("{} needs at least {LEAST} GB.", s.name));
            }
            linux = wanted.clamp(least, most) as u32;
        };
        match pressed {
            // The handle moves the way the arrow points: left gives the system more.
            Key::Left => step(by, &mut typed),
            Key::Right => step(-by, &mut typed),
            Key::FarLeft => step(10 * by, &mut typed),
            Key::FarRight => step(-10 * by, &mut typed),
            Key::Home => step(i64::from(s.total), &mut typed),
            Key::End => step(-i64::from(s.total), &mut typed),
            Key::Digit(c) if typed.len() < 4 => {
                typed.push(c);
                // The bar follows what is typed as far as it is a size that fits.
                match typed.parse::<u32>() {
                    Ok(gb) if (LEAST..=s.most()).contains(&gb) => linux = gb,
                    _ => note = Some(format!("Between {LEAST} and {} GB.", s.most())),
                }
            }
            Key::Backspace => {
                typed.pop();
            }
            Key::Enter => match typed.parse::<u32>() {
                Ok(gb) if !(LEAST..=s.most()).contains(&gb) => note = Some(format!("Between {LEAST} and {} GB.", s.most())),
                _ => break Some(linux),
            },
            Key::Quit => break None,
            _ => {}
        }
    };
    print!("\x1b[?25h");
    std::io::stdout().flush().ok();
    stty(&[&saved]);
    match taken {
        Some(gb) => println!("{INDENT}{}✓{} iPadOS {} GB · {} {} GB", fg(GREEN), RESET, s.total - gb, s.name, gb),
        None => println!("{INDENT}{}Nothing chosen.{}", fg(MUTED), RESET),
    }
}
