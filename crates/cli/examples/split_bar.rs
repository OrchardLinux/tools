//! A test piece, not part of the installer: the split's size chosen on a
//! bar with the arrow keys, to tune how that should feel before it goes in.
//! Only the standard library (the terminal is set with stty), so it builds
//! on its own, whatever state the workspace is in:
//!
//!   rustc -O crates/cli/examples/split_bar.rs -o /tmp/split-bar && /tmp/split-bar
//!   /tmp/split-bar TOTAL IOS_NOW IOS_USED IOS_MINIMUM [NAME]     (GB)
//!
//! Keys: ← → one GB, ↑ ↓ (or shift ← →) ten, Home/End the limits, digits
//! type a size, Enter takes it, Esc or q leaves.
use std::io::{Read, Write};
use std::process::{Command, Stdio};

const FG: (u8, u8, u8) = (192, 202, 245);
const SUB: (u8, u8, u8) = (169, 177, 214);
const MUTED: (u8, u8, u8) = (120, 124, 153);
const YELLOW: (u8, u8, u8) = (224, 175, 104);
const USED: (u8, u8, u8) = (120, 124, 153);
const FREE: (u8, u8, u8) = (41, 46, 66);
const KEPT: (u8, u8, u8) = (59, 66, 97);
const FROM: (u8, u8, u8) = (122, 162, 247);
const TO: (u8, u8, u8) = (187, 154, 247);

/// The least Linux gets, whatever the storage: below it nothing installs.
const LEAST_LINUX: u32 = 3;

fn fg(c: (u8, u8, u8)) -> String {
    format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2)
}
fn bg(c: (u8, u8, u8)) -> String {
    format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2)
}
const RESET: &str = "\x1b[0m";

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty").args(args).stdin(Stdio::inherit()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The terminal's columns, asked each time: a resized window is followed.
fn columns() -> usize {
    stty(&["size"]).and_then(|s| s.split_whitespace().nth(1)?.parse().ok()).filter(|&c| c >= 20).unwrap_or(80)
}

struct Storage {
    total: u32,
    ios_now: u32,
    ios_used: u32,
    /// What iOS can't shrink below (APFS's own minimum, or what it uses plus headroom).
    ios_minimum: u32,
    name: String,
}

impl Storage {
    fn most(&self) -> u32 {
        self.total.saturating_sub(self.ios_minimum)
    }
    fn now(&self) -> u32 {
        self.total.saturating_sub(self.ios_now)
    }
}

/// One row: a label, a bar of `width` cells for `linux` GB given to Linux,
/// with the handle where iOS ends.
fn bar(s: &Storage, linux: u32, width: usize, handle: bool) -> String {
    let cell = |gb: u32| ((f64::from(gb) / f64::from(s.total)) * width as f64).round() as usize;
    let ios = s.total - linux;
    let (used_end, floor_end, ios_end) = (cell(s.ios_used).min(width), cell(s.ios_minimum).min(width), cell(ios).min(width));
    let mut out = String::new();
    for i in 0..width {
        let color = if i < used_end {
            USED
        } else if i < floor_end.min(ios_end) {
            // What iOS keeps on top of what it uses: it can't be given away.
            KEPT
        } else if i < ios_end {
            FREE
        } else {
            mix(FROM, TO, (i - ios_end) as f64 / (width - ios_end).max(1) as f64)
        };
        if handle && i + 1 == ios_end.max(1) {
            // The handle: the last cell of iOS, where the two meet.
            out += &format!("{}{}▐", bg(color), fg(FG));
        } else {
            out += &format!("{} ", bg(color));
        }
    }
    out + RESET
}

fn draw(s: &Storage, linux: u32, typed: &str, note: Option<&str>, first: bool) {
    let cols = columns();
    // Label (9) + bar + two spaces; the legend goes under the bar where it
    // doesn't fit beside it.
    let legend = format!("iPadOS {} GB · {} {} GB", s.total - linux, s.name, linux);
    let beside = cols >= 9 + 24 + 2 + legend.chars().count();
    let width = if beside { (cols - 9 - 2 - legend.chars().count()).min(48) } else { cols.saturating_sub(10).clamp(12, 48) };
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("{}Split the storage{}  {}{} GB{}", fg(FG), RESET, fg(MUTED), s.total, RESET));
    lines.push(String::new());
    let now_legend = format!("iPadOS {} GB, {} GB used", s.ios_now, s.ios_used);
    let row = |label: &str, bar: String, legend: &str, strong: bool| {
        let text = format!("{}{}{}", fg(if strong { FG } else { MUTED }), legend, RESET);
        if beside {
            vec![format!("  {}{:<7}{}{}  {}", fg(SUB), label, RESET, bar, text)]
        } else {
            vec![format!("  {}{:<7}{}{}", fg(SUB), label, RESET, bar), format!("         {text}")]
        }
    };
    lines.extend(row("Now", bar(s, s.now(), width, false), &now_legend, false));
    lines.extend(row("After", bar(s, linux, width, true), &legend, true));
    // The scale under the bar: where the limits are.
    let cell = |gb: u32| ((f64::from(gb) / f64::from(s.total)) * width as f64).round() as usize;
    // Under the cell the handle is on at each limit (the last cell of iOS).
    let under = |gb: u32| cell(gb).clamp(1, width) - 1;
    let (low, high) = (under(s.ios_minimum), under(s.total - LEAST_LINUX));
    let mut scale = vec![' '; width];
    scale[low] = '╵';
    scale[high.max(low)] = '╵';
    lines.push(format!("         {}{}{}", fg(MUTED), scale.iter().collect::<String>(), RESET));
    lines.push(String::new());
    let shown = if typed.is_empty() { linux.to_string() } else { format!("{typed}▏") };
    lines.push(format!("  {}Space for {} in GB{}  {}{}{}  {}{}–{}{}", fg(FG), s.name, RESET, fg(FROM), shown, RESET, fg(MUTED), LEAST_LINUX, s.most(), RESET));
    lines.push(match note {
        Some(note) => format!("  {}{}{}", fg(YELLOW), note, RESET),
        None => format!("  {}← → 1 GB   ↑ ↓ 10 GB   Home/End the limits   Enter takes it{}", fg(MUTED), RESET),
    });
    let mut out = String::new();
    if !first {
        // Back to the first line of the last drawing: its height is the same
        // unless the window crossed the width where the legend moves down.
        out += &format!("\x1b[{}A", LAST.with(|l| l.get()));
    }
    for line in &lines {
        out += &format!("\r\x1b[2K{line}\n");
    }
    // Lines of a taller drawing before this one.
    let before = LAST.with(|l| l.replace(lines.len()));
    for _ in lines.len()..before {
        out += "\r\x1b[2K\n";
    }
    if before > lines.len() {
        out += &format!("\x1b[{}A", before - lines.len());
    }
    print!("{out}");
    std::io::stdout().flush().ok();
}

thread_local! {
    static LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

enum Key {
    Left,
    Right,
    Up,
    Down,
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
        b'k' => Key::Up,
        b'j' => Key::Down,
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
                [b'[', b'A'] | [b'O', b'A'] => Key::Up,
                [b'[', b'B'] | [b'O', b'B'] => Key::Down,
                // Shift with left and right: ten at a time, as up and down.
                [b'[', b'1', b';', b'2', b'D'] => Key::Down,
                [b'[', b'1', b';', b'2', b'C'] => Key::Up,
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
    let s = Storage { total: number(0, 128), ios_now: number(1, 61), ios_used: number(2, 54), ios_minimum: number(3, 56), name: args.get(4).cloned().unwrap_or_else(|| "Debian".into()) };
    if s.most() < LEAST_LINUX {
        eprintln!("iPadOS can spare {} GB; {} needs at least {LEAST_LINUX}", s.most(), s.name);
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
    let mut linux = s.now().clamp(LEAST_LINUX, s.most());
    let (mut typed, mut note): (String, Option<String>) = (String::new(), None);
    let mut first = true;
    let mut input = std::io::stdin();
    let taken = loop {
        draw(&s, linux, &typed, note.as_deref(), first);
        first = false;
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
                        draw(&s, linux, &typed, note.as_deref(), false);
                    }
                }
            }
        };
        let pressed = key(&mut std::io::Cursor::new([pressed]).chain(&mut input));
        note = None;
        let mut step = |by: i64, typed: &mut String| {
            typed.clear();
            let wanted = i64::from(linux) + by;
            let (least, most) = (i64::from(LEAST_LINUX), i64::from(s.most()));
            if wanted > most {
                note = Some(format!("iPadOS needs at least {} GB: it uses {} GB.", s.ios_minimum, s.ios_used));
            } else if wanted < least {
                note = Some(format!("{} needs at least {LEAST_LINUX} GB.", s.name));
            }
            linux = wanted.clamp(least, most) as u32;
        };
        match pressed {
            // The handle moves the way the arrow points: left gives Linux more.
            Key::Left => step(1, &mut typed),
            Key::Right => step(-1, &mut typed),
            Key::Up => step(10, &mut typed),
            Key::Down => step(-10, &mut typed),
            Key::Home => step(i64::from(s.total), &mut typed),
            Key::End => step(-i64::from(s.total), &mut typed),
            Key::Digit(c) if typed.len() < 4 => {
                typed.push(c);
                // The bar follows what is typed as far as it is a size that fits.
                if let Ok(gb) = typed.parse::<u32>() {
                    if (LEAST_LINUX..=s.most()).contains(&gb) {
                        linux = gb;
                    } else {
                        note = Some(format!("Between {LEAST_LINUX} and {} GB.", s.most()));
                    }
                }
            }
            Key::Backspace => {
                typed.pop();
            }
            Key::Enter => match typed.parse::<u32>() {
                Ok(gb) if !(LEAST_LINUX..=s.most()).contains(&gb) => note = Some(format!("Between {LEAST_LINUX} and {} GB.", s.most())),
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
        Some(gb) => println!("\n  {}✓{} iPadOS {} GB · {} {} GB", fg((158, 206, 106)), RESET, s.total - gb, s.name, gb),
        None => println!("\n  {}Nothing chosen.{}", fg(MUTED), RESET),
    }
}
