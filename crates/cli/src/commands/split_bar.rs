//! The split's size chosen on a bar: what is on the storage first, a bar
//! across the terminal with a line for each part, then the new split on a
//! second bar with a handle the arrow keys move (the design tuned in
//! examples/split_bar.rs).
//!
//! Two rules it keeps:
//! - Every key press moves the handle. It sits at whole and half cells, and
//!   where half a cell is more than a GB (a large disk, a narrow window) a
//!   press moves by as many GB as half a cell is.
//! - Nothing else moves when it does: every number has a column of its own
//!   of a fixed width, the message has a line of its own that is there
//!   whether it says something or not, and the parts of the bar that don't
//!   change are placed once.
//!
//! The drawing is plain functions of the view and a width, so that the
//! rules are tests; the terminal's side is [`super::term::Term::choose_split`].

/// What the chooser shows and what it may give the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The storage, in GB.
    pub total: u32,
    /// iPadOS (or iOS, tvOS): its name on this device, its share now, and
    /// what it uses.
    pub os: String,
    pub os_now: u32,
    pub os_used: u32,
    /// The system being installed.
    pub name: String,
    /// The least and the most the system can get.
    pub least: u32,
    pub most: u32,
    /// What is after iPadOS now, in disk order: name, GB, file system.
    pub after: Vec<(String, u32, String)>,
}

impl View {
    fn unallocated(&self) -> u32 {
        self.total.saturating_sub(self.os_now + self.after.iter().map(|p| p.1).sum::<u32>())
    }
    /// What iPadOS can't go below.
    fn os_floor(&self) -> u32 {
        self.total.saturating_sub(self.most)
    }
    fn name_width(&self) -> usize {
        self.after.iter().map(|p| p.0.chars().count()).chain([self.os.chars().count(), self.name.chars().count(), 4]).max().unwrap_or(6)
    }
}

pub type Rgb = (u8, u8, u8);
pub const FG: Rgb = (192, 202, 245);
const SUB: Rgb = (169, 177, 214);
pub const MUTED: Rgb = (86, 95, 137);
pub const YELLOW: Rgb = (224, 175, 104);
/// iPadOS: what it uses, and the rest of its share.
const USED: Rgb = (130, 136, 170);
pub const SPARE: Rgb = (65, 72, 104);
/// What is there after iPadOS now, one shade a partition; then free space.
const THERE: [Rgb; 3] = [(92, 99, 150), (112, 104, 168), (78, 86, 128)];
pub const EMPTY: Rgb = (32, 35, 52);
/// The new system's share, and the handle.
pub const FROM: Rgb = (122, 162, 247);
pub const TO: Rgb = (187, 154, 247);
pub const HANDLE: Rgb = (255, 255, 255);
pub const INDENT: &str = "  ";

/// A line: as the terminal takes it, and as plain text (the run log, and
/// a terminal without colours).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub painted: String,
    pub plain: String,
}

/// Builds a line from pieces of text with a colour and maybe a background.
#[derive(Default)]
pub struct Pen {
    painted: String,
    plain: String,
}

impl Pen {
    pub fn text(mut self, text: &str, colour: Rgb) -> Pen {
        self.painted += &format!("\x1b[38;2;{};{};{}m{text}\x1b[0m", colour.0, colour.1, colour.2);
        self.plain += text;
        self
    }
    fn bold(mut self, text: &str, colour: Rgb) -> Pen {
        self.painted += &format!("\x1b[1;38;2;{};{};{}m{text}\x1b[0m", colour.0, colour.1, colour.2);
        self.plain += text;
        self
    }
    /// A cell of a bar: `ch` in `ink` on `paper`; in plain text `stands`.
    pub fn cell(mut self, ch: char, ink: Rgb, paper: Option<Rgb>, stands: char) -> Pen {
        if let Some(p) = paper {
            self.painted += &format!("\x1b[48;2;{};{};{}m", p.0, p.1, p.2);
        }
        self.painted += &format!("\x1b[38;2;{};{};{}m{ch}\x1b[0m", ink.0, ink.1, ink.2);
        self.plain.push(stands);
        self
    }
    pub fn done(self) -> Line {
        Line { painted: self.painted, plain: self.plain }
    }
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// The bars' cells for a terminal with `room` columns to print in.
pub fn bar_width(room: usize) -> usize {
    room.saturating_sub(2 * INDENT.len()).clamp(16, 160)
}

/// The bytes of a GB, as every size here is said.
pub const GB: u64 = 1_000_000_000;
/// This close to a whole GB a size is that many GB: a disk or a partition
/// is never exactly whole.
pub const NEAR: u64 = GB / 20;

/// The whole GB `bytes` is, where it is that.
fn whole(bytes: u64) -> Option<u64> {
    let gb = (bytes + GB / 2) / GB;
    (gb * GB).abs_diff(bytes).le(&NEAR).then_some(gb)
}

/// A size in GB: "16", "5.3".
pub fn in_gb(bytes: u64) -> String {
    whole(bytes).map_or_else(|| format!("{:.1}", bytes as f64 / GB as f64), |gb| gb.to_string())
}

/// Where the handle starts, in half cells: centred on the boundary between
/// the two systems and kept inside the bar.
pub fn handle_at(total: u64, os: u64, width: usize) -> usize {
    let boundary = ((os as f64 / total.max(1) as f64) * (width * 2) as f64).round() as usize;
    boundary.saturating_sub(1).min(width * 2 - 2)
}

/// A line of the breakdown: a mark in the bar's colour, the name, its size,
/// and what there is to say about it, each in a column of its own. The note
/// is cut before the terminal's edge: a wrapped line would move the rest.
fn part(v: &View, mark: (Rgb, char), name: &str, size: &str, typing: bool, note: &str, strong: bool, room: usize) -> Line {
    let tone = if strong { FG } else { SUB };
    let name_width = v.name_width();
    let left = room.saturating_sub(INDENT.len() + 2 + name_width + 2 + 6 + 2);
    let note: String = if note.chars().count() > left { note.chars().take(left.saturating_sub(1)).collect::<String>().trim_end().to_owned() + "…" } else { note.to_owned() };
    Pen::default()
        .text(INDENT, tone)
        .text(&format!("{} ", mark.1), mark.0)
        .text(&format!("{name:<name_width$}  "), tone)
        .text(&format!("{size:>3}"), if typing { FROM } else { tone })
        .text(" GB  ", tone)
        .text(&note, MUTED)
        .done()
}

/// What is there: the storage as one bar and a line for each part of it.
pub fn there(v: &View, room: usize) -> Vec<Line> {
    let width = bar_width(room);
    // Each part at least a cell where it is more than nothing; the
    // rounding's remainder goes to the largest.
    let mut parts: Vec<(u32, Rgb, char)> = vec![(v.os_used.min(v.os_now), USED, '▓'), (v.os_now.saturating_sub(v.os_used), SPARE, '▒')];
    parts.extend(v.after.iter().enumerate().map(|(i, p)| (p.1, THERE[i % THERE.len()], ['█', '▚', '▞'][i % 3])));
    parts.push((v.unallocated(), EMPTY, '░'));
    let mut sizes: Vec<usize> = parts.iter().map(|p| if p.0 == 0 { 0 } else { ((f64::from(p.0) / f64::from(v.total.max(1))) * width as f64).round().max(1.0) as usize }).collect();
    let sum: usize = sizes.iter().sum();
    if let Some(largest) = (0..sizes.len()).max_by_key(|&i| sizes[i]) {
        sizes[largest] = (sizes[largest] + width).saturating_sub(sum);
    }
    let mut bar = Pen::default().text(INDENT, FG);
    let mut drawn = 0;
    for (size, (_, colour, stands)) in sizes.iter().zip(&parts) {
        for _ in 0..(*size).min(width - drawn) {
            bar = bar.cell(' ', *colour, Some(*colour), *stands);
        }
        drawn = (drawn + size).min(width);
    }
    let mut lines = vec![bar.done()];
    let spare = v.os_now.saturating_sub(v.os_used);
    lines.push(part(v, (USED, '■'), &v.os, &v.os_now.to_string(), false, &format!("{} GB used · {spare} GB free", v.os_used), false, room));
    for (i, (name, gb, filesystem)) in v.after.iter().enumerate() {
        lines.push(part(v, (THERE[i % THERE.len()], '■'), name, &gb.to_string(), false, filesystem, false, room));
    }
    if v.unallocated() > 0 {
        lines.push(part(v, (EMPTY, '■'), "free", &v.unallocated().to_string(), false, "not in use", false, room));
    }
    lines
}

/// The row above (or below) the bar: the handle's end, half a row tall.
pub fn handle_row(total: u64, os: u64, width: usize, above: bool) -> Line {
    let at = handle_at(total, os, width);
    let (cell, shifted) = (at / 2, at % 2 == 1);
    let mut pen = Pen::default().text(INDENT, FG);
    for i in 0..width {
        let piece = match (i == cell, i == cell + 1, shifted) {
            (true, _, false) => Some(if above { '▄' } else { '▀' }),
            (true, _, true) => Some(if above { '▗' } else { '▝' }),
            (_, true, true) => Some(if above { '▖' } else { '▘' }),
            _ => None,
        };
        pen = match piece {
            Some(c) => pen.cell(c, HANDLE, None, c),
            None => pen.text(" ", FG),
        };
    }
    pen.done()
}

/// The new split's bar: iPadOS, the handle, the system. What iPadOS uses
/// and where the system's colours start are placed once, by the cell. The
/// handle is white as the character (▐ then ▌) or a whole white cell, never
/// the background of a darker character: not every terminal draws that
/// edge cleanly.
fn split_bar(v: &View, os: u32, width: usize) -> Line {
    let cell = |gb: u32| ((f64::from(gb) / f64::from(v.total.max(1))) * width as f64).round() as usize;
    let used_end = cell(v.os_used).max(1);
    let first = cell(v.os_floor()).min(width);
    let at = handle_at(v.total.into(), os.into(), width);
    let (start, shifted) = (at / 2, at % 2 == 1);
    let mut pen = Pen::default().text(INDENT, FG);
    for i in 0..width {
        let (os_colour, os_stands) = if i < used_end { (USED, '▓') } else { (SPARE, '▒') };
        // The gradient starts where iPadOS can end at the earliest, so its
        // colours stay where they are while the handle moves.
        let system = mix(FROM, TO, i.saturating_sub(first) as f64 / (width - first).max(1) as f64);
        pen = if i < start {
            pen.cell(' ', os_colour, Some(os_colour), os_stands)
        } else if i == start && !shifted {
            pen.cell(' ', HANDLE, Some(HANDLE), '┃')
        } else if i == start {
            pen.cell('▐', HANDLE, Some(os_colour), '▐')
        } else if i == start + 1 && shifted {
            pen.cell('▌', HANDLE, Some(system), '▌')
        } else {
            pen.cell(' ', system, Some(system), '█')
        };
    }
    pen.done()
}

/// The new split with `gb` for the system: the bar with its handle, the two
/// systems with what changes, the message's line and the keys. `typed` is a
/// size being typed. Always the same number of lines.
pub fn chooser(v: &View, gb: u32, typed: &str, note: Option<&str>, room: usize) -> Vec<Line> {
    let width = bar_width(room);
    let os = v.total.saturating_sub(gb);
    let mut lines = vec![Pen::default().text(INDENT, FG).bold("New split", FG).done()];
    let (total, handle) = (v.total.into(), os.into());
    lines.extend([handle_row(total, handle, width, true), split_bar(v, os, width), handle_row(total, handle, width, false)]);
    // The change against now, in a column as wide as its widest value.
    let change = |now: u32, then: u32| match then.cmp(&now) {
        std::cmp::Ordering::Greater => format!("{:>7}", format!("+{} GB", then - now)),
        std::cmp::Ordering::Less => format!("{:>7}", format!("−{} GB", now - then)),
        std::cmp::Ordering::Equal => format!("{:>7}", "as now"),
    };
    lines.push(part(v, (USED, '■'), &v.os, &os.to_string(), false, &format!("{}  {} GB free", change(v.os_now, os), os.saturating_sub(v.os_used)), true, room));
    let before: u32 = v.after.iter().map(|p| p.1).sum();
    let replaces = match v.after.as_slice() {
        [] => String::new(),
        [one] => format!("  replaces {}", one.0),
        many => format!("  replaces {} and {}", many[..many.len() - 1].iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "), many[many.len() - 1].0),
    };
    // What is being typed stands where the size is, in its column.
    let size = if typed.is_empty() { gb.to_string() } else { typed.to_owned() };
    let said = if before > 0 { change(before, gb) } else { format!("{:>7}", "new") };
    lines.push(part(v, (mix(FROM, TO, 0.5), '■'), &v.name, &size, !typed.is_empty(), &format!("{said}{replaces}"), true, room));
    // The message's own line: there whether it says something or not.
    lines.push(Pen::default().text(INDENT, FG).text(note.unwrap_or_default(), YELLOW).done());
    // The keys, as many as fit.
    let keys = ["← → 1 GB".to_owned(), "↑ ↓ 10 GB".to_owned(), "type a size".to_owned(), "Enter takes it".to_owned(), "Esc leaves".to_owned()];
    let mut hint = String::new();
    for key in &keys {
        if hint.chars().count() + key.chars().count() + 3 > width {
            break;
        }
        hint += if hint.is_empty() { "" } else { " · " };
        hint += key;
    }
    lines.push(Pen::default().text(INDENT, FG).text(&hint, MUTED).done());
    lines
}

/// A key the chooser knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// One step: left gives the system more (the handle moves left).
    Left,
    Right,
    /// Ten steps, the same way.
    FarLeft,
    FarRight,
    /// The limits: all the system can get, and the least.
    Most,
    Least,
    Digit(char),
    Backspace,
    Enter,
    Leave,
    Other,
}

/// The key of bytes from the terminal: `first`, and for an escape sequence
/// what `next` gives (None once nothing follows at once).
pub fn press(first: u8, next: &mut dyn FnMut() -> Option<u8>) -> Press {
    match first {
        b'\r' | b'\n' => Press::Enter,
        b'q' | b'Q' | 3 | 4 => Press::Leave,
        0x7f | 8 => Press::Backspace,
        b'h' => Press::Left,
        b'l' => Press::Right,
        b'j' => Press::FarLeft,
        b'k' => Press::FarRight,
        c @ b'0'..=b'9' => Press::Digit(c as char),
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
                [] => Press::Leave,
                [b'[', b'D'] | [b'O', b'D'] => Press::Left,
                [b'[', b'C'] | [b'O', b'C'] => Press::Right,
                // Up is more for iPadOS, as right is; down more for the system.
                [b'[', b'A'] | [b'O', b'A'] => Press::FarRight,
                [b'[', b'B'] | [b'O', b'B'] => Press::FarLeft,
                // Shift with left and right: ten at a time, the same way.
                [b'[', b'1', b';', _, b'D'] => Press::FarLeft,
                [b'[', b'1', b';', _, b'C'] => Press::FarRight,
                [b'[', b'H'] | [b'O', b'H'] | [b'[', b'1', b'~'] => Press::Most,
                [b'[', b'F'] | [b'O', b'F'] | [b'[', b'4', b'~'] => Press::Least,
                _ => Press::Other,
            }
        }
        _ => Press::Other,
    }
}

/// The chooser's state between keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub bytes: u64,
    /// A size being typed.
    pub typed: String,
    /// Why the last key did not do what it asked.
    pub note: Option<String>,
}

impl Chosen {
    /// The size in whole GB, where only those are chosen.
    pub fn gb(&self) -> u32 {
        ((self.bytes + GB / 2) / GB) as u32
    }
}

/// What a key ends the choosing with: the bytes taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Taken(u64),
    Left,
}

/// The sizes a bar's handle moves between, in bytes, and what is said at
/// their ends. The handle stops at whole GB between them and at both ends
/// exactly: the smallest size, and the disk to its last block.
pub struct Range {
    pub least: u64,
    pub most: u64,
    /// Said where a key asks for less, and for more.
    pub under: Option<String>,
    pub over: Option<String>,
    /// Left makes the size larger: it is the part right of the handle.
    pub grows_left: bool,
}

/// What `key` makes of a size in `range`: a GB a press, ten with up and down.
pub fn turn(range: &Range, at: &Chosen, key: Press) -> (Chosen, Option<Ends>) {
    let mut now = Chosen { bytes: at.bytes, typed: at.typed.clone(), note: None };
    let left: i64 = if range.grows_left { 1 } else { -1 };
    // A whole GB as the size it stands for: an end where that is one.
    let stop = |gb: u64| match gb * GB {
        bytes if bytes <= range.least + NEAR => range.least,
        bytes if bytes + NEAR >= range.most => range.most,
        bytes => bytes,
    };
    let fits = |gb: u64| gb * GB + NEAR >= range.least && gb * GB <= range.most + NEAR;
    let between = format!("Between {} and {} GB.", in_gb(range.least), in_gb(range.most));
    let to = |bytes: u64, larger: bool, now: &mut Chosen| {
        now.typed.clear();
        if bytes == now.bytes {
            now.note = if larger { range.over.clone() } else { range.under.clone() };
        }
        now.bytes = bytes;
    };
    let moved = |by: i64, now: &mut Chosen| {
        // From between two whole GB: to the next of them on that side.
        let from = whole(now.bytes).unwrap_or(if by < 0 { now.bytes.div_ceil(GB) } else { now.bytes / GB });
        to(stop(from.saturating_add_signed(by)), by > 0, now);
    };
    let end = |larger: bool, now: &mut Chosen| to(if larger { range.most } else { range.least }, larger, now);
    match key {
        Press::Left => moved(left, &mut now),
        Press::Right => moved(-left, &mut now),
        Press::FarLeft => moved(10 * left, &mut now),
        Press::FarRight => moved(-10 * left, &mut now),
        Press::Most => end(left > 0, &mut now),
        Press::Least => end(left < 0, &mut now),
        Press::Digit(c) if now.typed.len() < 4 => {
            now.typed.push(c);
            // The bar follows what is typed as far as it is a size that fits.
            match now.typed.parse::<u64>() {
                Ok(gb) if fits(gb) => now.bytes = stop(gb),
                _ => now.note = Some(between),
            }
        }
        Press::Digit(_) | Press::Other => now.note = at.note.clone(),
        Press::Backspace => {
            now.typed.pop();
        }
        Press::Enter => match now.typed.parse::<u64>() {
            Ok(gb) if !fits(gb) => now.note = Some(between),
            _ => return (now.clone(), Some(Ends::Taken(now.bytes))),
        },
        Press::Leave => return (now, Some(Ends::Left)),
    }
    (now, None)
}

/// What `key` makes of the state.
pub fn apply(v: &View, at: &Chosen, key: Press) -> (Chosen, Option<Ends>) {
    let range = Range {
        least: u64::from(v.least) * GB,
        most: u64::from(v.most) * GB,
        under: Some(format!("{} needs at least {} GB.", v.name, v.least)),
        over: Some(format!("{} can't go below {} GB: it uses {} GB.", v.os, v.os_floor(), v.os_used)),
        grows_left: true,
    };
    turn(&range, at, key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn ipad() -> View {
        View { total: 128, os: "iPadOS".into(), os_now: 60, os_used: 54, name: "Debian".into(), least: 3, most: 72, after: vec![("boot".into(), 1, "ext4".into()), ("debian".into(), 67, "ext4".into())] }
    }

    fn widths(lines: &[Line]) -> Vec<usize> {
        lines.iter().map(|l| l.plain.width()).collect()
    }

    #[test]
    fn a_press_is_one_gb_at_any_width_and_size() {
        for total in [16u32, 64, 128, 512, 2048] {
            for room in [24usize, 40, 80, 132, 200] {
                let v = View { total, os_now: total / 2, os_used: total / 4, least: 1, most: total - total / 4 - 1, after: vec![], ..ipad() };
                let mut at = Chosen { bytes: u64::from(v.total - v.os_now) * GB, ..Default::default() };
                for key in [Press::Left, Press::Left, Press::Left, Press::Right, Press::Right] {
                    let (next, _) = apply(&v, &at, key);
                    assert!(next.gb().abs_diff(at.gb()) == 1 || next.note.is_some(), "{total} GB at {room} columns: {} -> {} GB", at.gb(), next.gb());
                    if next != at {
                        let after = chooser(&v, next.gb(), "", None, room);
                        // The handle's three rows are in the same columns.
                        let column = |l: &Line| l.plain.chars().position(|c| "▄▀▗▝▐┃".contains(c));
                        assert_eq!(column(&after[1]), column(&after[3]));
                        assert_eq!(column(&after[1]), column(&after[2]), "{}\n{}", after[1].plain, after[2].plain);
                    }
                    at = next;
                }
            }
        }
    }

    #[test]
    fn nothing_else_moves_with_the_handle() {
        let v = ipad();
        let first = chooser(&v, 68, "", None, 100);
        for (gb, typed, note) in [(72, "", Some("iPadOS can't go below 56 GB: it uses 54 GB.")), (3, "", None), (9, "9", None), (70, "", None)] {
            let lines = chooser(&v, gb, typed, note, 100);
            assert_eq!(lines.len(), first.len(), "the same number of lines");
            assert_eq!(widths(&lines[..4]), widths(&first[..4]), "the bar's rows keep their width");
            for row in [4, 5] {
                assert_eq!(lines[row].plain.find(" GB  "), first[row].plain.find(" GB  "), "{}", lines[row].plain);
            }
            // "N GB free" and "replaces" start in the same column.
            let at = lines[5].plain.chars().collect::<Vec<_>>().windows(8).position(|w| w.iter().collect::<String>() == "replaces").unwrap();
            let free: Vec<char> = lines[4].plain.chars().collect();
            assert!(free[at - 1] == ' ' && free[at].is_ascii_digit(), "{}\n{}", lines[4].plain, lines[5].plain);
            // The keys stay on the last line, whatever the message says.
            assert!(lines[7].plain.contains("← → 1 GB"), "{}", lines[7].plain);
        }
    }

    #[test]
    fn no_line_reaches_the_terminals_edge() {
        let v = ipad();
        for room in [24usize, 39, 43, 60, 79, 131] {
            for line in there(&v, room).iter().chain(&chooser(&v, 72, "", Some("iPadOS can't go below 56 GB: it uses 54 GB."), room)) {
                // The message's line is the caller's to fit (it is one sentence).
                if line.plain.contains("can't go below") {
                    continue;
                }
                assert!(line.plain.width() <= room.max(2 * INDENT.len() + 16), "{room}: {:?} is {} wide", line.plain, line.plain.width());
            }
        }
    }

    #[test]
    fn the_keys_choose_within_the_limits() {
        let v = ipad();
        let start = Chosen { bytes: 68 * GB, ..Default::default() };
        let go = |at: &Chosen, key| apply(&v, at, key).0;
        // Left gives the system more; up goes the way right does.
        assert_eq!(go(&start, Press::Left).gb(), 69);
        assert_eq!(go(&start, Press::Right).gb(), 67);
        assert_eq!(go(&start, Press::FarRight).gb(), 58);
        assert_eq!(go(&start, Press::FarLeft).gb(), 72);
        // The end says so only once a key can't go on.
        let end = go(&start, Press::FarLeft);
        assert!(end.note.is_none() && go(&end, Press::Left).note.unwrap().contains("can't go below 56 GB"));
        assert_eq!(go(&start, Press::Least).gb(), 3);
        // A typed size moves the bar while it fits, and Enter takes it.
        let typed = go(&go(&start, Press::Digit('4')), Press::Digit('0'));
        assert_eq!((typed.gb(), typed.typed.as_str()), (40, "40"));
        assert_eq!(apply(&v, &typed, Press::Enter).1, Some(Ends::Taken(40 * GB)));
        // One that doesn't fit is not taken.
        let over = go(&go(&start, Press::Digit('9')), Press::Digit('9'));
        assert_eq!(over.gb(), 9);
        assert_eq!(apply(&v, &over, Press::Enter), (Chosen { note: Some("Between 3 and 72 GB.".into()), ..over.clone() }, None));
        assert_eq!(apply(&v, &start, Press::Leave).1, Some(Ends::Left));
    }

    #[test]
    fn keys_read_from_their_bytes() {
        let key = |bytes: &[u8]| {
            let mut rest = bytes[1..].iter().copied();
            press(bytes[0], &mut || rest.next())
        };
        assert_eq!(key(b"\x1b[D"), Press::Left);
        assert_eq!(key(b"\x1b[C"), Press::Right);
        assert_eq!(key(b"\x1b[A"), Press::FarRight);
        assert_eq!(key(b"\x1b[B"), Press::FarLeft);
        assert_eq!(key(b"\x1b[1;2D"), Press::FarLeft);
        assert_eq!(key(b"\x1b[H"), Press::Most);
        assert_eq!(key(b"\x1b[4~"), Press::Least);
        assert_eq!(key(b"\x1b"), Press::Leave);
        assert_eq!(key(b"7"), Press::Digit('7'));
        assert_eq!(key(b"\r"), Press::Enter);
    }

    #[test]
    fn what_is_there_has_a_line_for_each_part() {
        let lines = there(&ipad(), 100);
        let plain: Vec<&str> = lines.iter().map(|l| l.plain.as_str()).collect();
        assert_eq!(plain[0].width(), 2 + 96);
        assert!(plain[1].contains("iPadOS") && plain[1].contains("60 GB") && plain[1].contains("54 GB used · 6 GB free"), "{}", plain[1]);
        assert!(plain[2].contains("boot") && plain[2].contains("  1 GB  ext4"), "{}", plain[2]);
        assert!(plain[3].contains("debian") && plain[3].contains(" 67 GB  ext4"), "{}", plain[3]);
        assert_eq!(plain.len(), 4, "nothing is free");
    }
}
