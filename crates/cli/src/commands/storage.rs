//! A device's storage as `orchard resize` shows it: the whole disk first,
//! and the changes marked on it before any of them is made. The bar with its
//! handle and the keys are the installer's ([`super::split_bar`]); here the
//! size is the device's own system's, up to the whole disk. An install shows
//! the same storage with what it adds ([`Adds`]), and where the size stays as
//! it is, where the new system goes and what stays ([`Place`]).
//!
//! Plain functions of the storage and a width; the terminal's side is
//! [`super::prompts::Ui::storage`].
use super::prompts::Key;
use super::split_bar::{self, bar_width, handle_at, handle_row, in_gb, Chosen, Ends, Line, Pen, Range, Rgb, EMPTY, FG, FROM, GB, HANDLE, INDENT, MUTED, NEAR, SPARE, TO, YELLOW};

/// Other partitions, the snapshot, what is taken away, and Apple's own.
const OTHER: Rgb = (84, 158, 152);
const HELD: Rgb = (190, 142, 84);
const RED: Rgb = (247, 118, 142);
/// A key that can't be taken: the lists' colour for a row that is off.
const OFF: Rgb = (59, 66, 97);
const APPLE: Rgb = (92, 99, 150);
/// What an install adds.
const NEW: Rgb = (158, 206, 106);
/// The boot partition an install makes, in GB as it is shown.
const BOOT: &str = "0.5";
/// The columns the block at the disk's end takes.
const TAIL: usize = 3;
/// A bar longer than this says no more.
const WIDEST: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Storage {
    /// What the system and the space after it share, in bytes, as every
    /// size here but the others' whole GB.
    pub total: u64,
    /// The device's own system: its name, its size and what it uses without
    /// its snapshot.
    pub os: String,
    pub now: u64,
    pub used: u64,
    /// What it can't go below now.
    pub floor: u64,
    /// Its system snapshot, where there is one, and the GB only it holds
    /// (None: less than one, or not known).
    pub snapshot: bool,
    pub held: Option<u32>,
    pub removable: bool,
    /// The partitions after it, all of which a resize erases.
    pub parts: Vec<(String, u32)>,
    /// What stays at the end of the disk (tvOS's recovery): name and size.
    pub stays: Vec<(String, String)>,
    /// The system that is installed into the space after it.
    pub adds: Option<Adds>,
    /// Only whole GB can be freed: an app on the device is told so many.
    pub whole: bool,
}

/// A system an install puts after the device's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Adds {
    pub name: String,
    /// The GB it needs and those it recommends, with its boot partition.
    pub needs: u32,
    pub recommends: u32,
    /// The GB it is given to begin with.
    pub gets: u32,
}

/// What is marked on the storage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marked {
    pub size: Chosen,
    /// The snapshot goes.
    pub removing: bool,
}

impl Storage {
    fn held(&self, removing: bool) -> u64 {
        if removing { 0 } else { u64::from(self.held.unwrap_or(0)) * GB }
    }

    /// The smallest size: what it needs and room to run in; the size it has
    /// always fits.
    pub fn least(&self, removing: bool) -> u64 {
        // With a snapshot there, the floor is APFS's own: where the
        // snapshot's blocks lie, near the end on iOS 12 to 14, however
        // little is used. It says nothing about the size without it; what
        // is used does, and the device is asked again once it is gone.
        let needs = if removing { self.used } else { self.floor };
        let least = orchard_flow::smallest_ipados(needs);
        // The disk's own size is a few blocks short of whole GB.
        let least = if self.whole { self.total.saturating_sub((self.total + NEAR).saturating_sub(least) / GB * GB) } else { least };
        least.min(self.now)
    }

    fn range(&self, removing: bool) -> Range {
        let least = self.least(removing);
        let over = self.adds.as_ref().map(|new| format!("{} needs {} GB.", new.name, new.needs));
        Range { least, most: self.most(), under: Some(format!("{} can't go below {} GB.", self.os, in_gb(least))), over, grows_left: false }
    }

    /// The largest size: what a new system needs stays free for it.
    pub fn most(&self) -> u64 {
        self.total.saturating_sub(self.adds.as_ref().map_or(0, |new| u64::from(new.needs) * GB))
    }

    /// Whether what is installed has room at all.
    pub fn has_room(&self) -> bool {
        self.least(self.snapshot && self.removable) <= self.most()
    }

    /// The size as it goes from `now` to `bytes`: "iOS 28 GB → 23 GB".
    pub fn change(&self, bytes: u64) -> String {
        let own = match bytes == self.now {
            true => format!("{} {} GB, as now", self.os, in_gb(bytes)),
            false => format!("{} {} GB → {} GB", self.os, in_gb(self.now), in_gb(bytes)),
        };
        match &self.adds {
            Some(new) => format!("{own}, {} {} GB", new.name, self.new_gb(bytes)),
            None => own,
        }
    }

    /// The last question before it: "Resize iOS to 5.3 GB?".
    pub fn question(&self, bytes: u64) -> String {
        format!("Resize {} to {} GB?", self.os, in_gb(bytes))
    }

    /// Everything a resize takes away, as its confirmation names it.
    pub fn erased(&self, removing: bool) -> Vec<String> {
        let snapshot = removing.then(|| match self.held {
            Some(gb) => format!("the system snapshot ({gb} GB)"),
            None => "the system snapshot".to_owned(),
        });
        snapshot.into_iter().chain(self.parts.iter().map(|(name, gb)| format!("{name} ({gb} GB)"))).collect()
    }

    /// The new system's own GB beside its boot partition, for this size.
    fn new_gb(&self, bytes: u64) -> String {
        in_gb(self.total.saturating_sub(bytes).saturating_sub(orchard_flow::BOOT_BYTES))
    }

    /// The whole GB after this size, as an app on the device is told them.
    pub fn new_whole(&self, bytes: u64) -> u32 {
        ((self.total.saturating_sub(bytes) + GB / 2) / GB) as u32
    }

    /// As it is, with nothing marked but what every resize erases; with a
    /// new system, the size that makes its room.
    pub fn start(&self) -> Marked {
        let Some(new) = &self.adds else {
            return Marked { size: Chosen { bytes: self.now, ..Default::default() }, removing: false };
        };
        // The snapshot is marked only where there is no room beside it.
        let removing = self.least(false) > self.most() && self.snapshot && self.removable;
        let bytes = self.total.saturating_sub(u64::from(new.gets) * GB).min(self.most()).max(self.least(removing));
        // The split that is there is kept, not moved by a part of a GB.
        let bytes = if bytes.abs_diff(self.now) < GB && self.now <= self.most() { self.now } else { bytes };
        Marked { size: Chosen { bytes, ..Default::default() }, removing }
    }
}

/// A row of the list: its colour, name, size and note. `widest`: the names'
/// column; `digits`: the sizes'.
struct Rows {
    room: usize,
    widest: usize,
    digits: usize,
}

impl Rows {
    fn of<'a>(room: usize, digits: usize, names: impl Iterator<Item = &'a str>) -> Rows {
        // A long name is cut, so the sizes keep their column, and the row its width.
        let left = room.saturating_sub(super::term::text_width(INDENT) + 2 + 2 + digits + 5 + 1);
        Rows { room, digits, widest: names.map(super::term::text_width).max().unwrap_or(8).min(24).min(left) }
    }

    fn row(&self, mark: Rgb, name: &str, size: &str, tint: Rgb, note: &str, says: Rgb) -> Line {
        let columns = super::term::text_width;
        let name = super::term::cut_end(name, self.widest);
        let left = self.room.saturating_sub(columns(INDENT) + 2 + self.widest + 2 + self.digits + 5);
        let row = Pen::default()
            .text(INDENT, FG)
            .text("■ ", mark)
            .text(&format!("{name}{}  ", " ".repeat(self.widest - columns(&name).min(self.widest))), FG)
            .text(&format!("{size:>digits$}", digits = self.digits), tint)
            .text(" GB", FG);
        // No room for a word of the note: none of it.
        if note.is_empty() || left < 4 {
            return row.done();
        }
        row.text("  ", FG).text(&super::term::cut_end(note, left), says).done()
    }
}

/// Where a system goes with everything else as it is: what the install
/// makes, what it erases and what stays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub total: u32,
    pub os: String,
    /// The device's own system, which stays.
    pub now: u32,
    /// The new system and the bytes of its partition.
    pub name: String,
    pub bytes: u64,
    /// A new boot partition is made; else the one there is used on.
    pub boot_new: bool,
    /// The other partitions, and whether each is erased.
    pub others: Vec<(String, u32, bool)>,
    /// The bytes that stay free.
    pub free: u64,
    /// Its own system can be resized from here.
    pub resizable: bool,
    /// Its own system can be erased for the new one.
    pub erasable: bool,
    /// The system can go into a disk file on this computer instead.
    pub disk: bool,
}

/// What erasing the device's own system takes, as its question names it:
/// "iOS (28 GB), your apps and data", then every other partition.
pub fn all_of(layout: &orchard_flow::Layout, os: &str) -> Vec<String> {
    let own = format!("{os} ({} GB), your apps and data", layout.ipados_gb);
    std::iter::once(own).chain(layout.outside.iter().map(|p| format!("{} ({} GB)", p.name, p.gb))).collect()
}

impl Place {
    /// `layout`, as the install system read it, for the system `name`; None
    /// where nothing says where it goes.
    pub fn of(layout: &orchard_flow::Layout, os: &str, name: &str) -> Option<Place> {
        let goes = layout.goes?;
        let others: Vec<(String, u32, bool)> =
            layout.outside.iter().enumerate().filter(|(i, _)| goes.boot != Some(*i)).map(|(i, p)| (p.name.clone(), p.gb, goes.replaces == Some(i))).collect();
        let stay: u64 = others.iter().filter(|(.., erased)| !erased).map(|(_, gb, _)| u64::from(*gb) * GB).sum();
        let free = layout.outside_bytes.saturating_sub(goes.bytes + orchard_flow::BOOT_BYTES + stay);
        Some(Place { total: layout.total_gb, os: os.to_owned(), now: layout.ipados_gb, name: name.to_owned(), bytes: goes.bytes, boot_new: goes.boot.is_none(), others, free, resizable: true, erasable: false, disk: false })
    }

    /// What the install erases, as its question names it.
    pub fn erased(&self) -> Vec<String> {
        self.others.iter().filter(|(.., erased)| *erased).map(|(name, gb, _)| format!("{name} ({gb} GB)")).collect()
    }

    /// The step's answer: "Fedora Remix 5 GB, iOS stays 27 GB".
    pub fn answer(&self) -> String {
        if self.now == 0 {
            return format!("{} {} GB", self.name, in_gb(self.bytes));
        }
        format!("{} {} GB, {} stays {} GB", self.name, in_gb(self.bytes), self.os, self.now)
    }

    /// The disk as the install leaves it.
    pub fn screen(&self, room: usize) -> Vec<Line> {
        let width = bar_width(room.min(WIDEST));
        let cells = |bytes: u64| ((bytes as f64 / (f64::from(self.total.max(1)) * GB as f64)) * width as f64).round() as usize;
        let own = cells(u64::from(self.now) * GB).min(width);
        // The new system always shows, however small its part is.
        let new = own + cells(self.bytes + orchard_flow::BOOT_BYTES).max(1);
        let kept = new + cells(self.others.iter().filter(|(.., erased)| !erased).map(|(_, gb, _)| u64::from(*gb) * GB).sum());
        let mut bar = Pen::default().text(INDENT, FG);
        for i in 0..width {
            let (paper, stands) = match i {
                i if i < own => (split_bar::mix(EMPTY, split_bar::mix(FROM, TO, i as f64 / width as f64), 0.7), '▒'),
                i if i < new => (NEW, '▓'),
                i if i < kept => (OTHER, '█'),
                _ => (EMPTY, '░'),
            };
            bar = bar.cell(' ', paper, Some(paper), stands);
        }
        let names = self.others.iter().map(|(name, ..)| name.as_str()).chain([self.os.as_str(), self.name.as_str(), "boot"]);
        let rows = Rows::of(room, 5, names);
        let mut lines = vec![bar.done(), Pen::default().done()];
        if self.now > 0 {
            lines.push(rows.row(split_bar::mix(FROM, TO, 0.3), &self.os, &self.now.to_string(), FG, "stays", MUTED));
        }
        lines.push(rows.row(NEW, "boot", BOOT, FG, if self.boot_new { "new" } else { "stays" }, if self.boot_new { NEW } else { MUTED }));
        lines.push(rows.row(NEW, &self.name, &in_gb(self.bytes), FG, "new", NEW));
        for (name, gb, erased) in &self.others {
            let (note, says) = if *erased { ("will be erased", RED) } else { ("stays", MUTED) };
            lines.push(rows.row(if *erased { RED } else { OTHER }, name, &gb.to_string(), FG, note, says));
        }
        if self.free >= GB {
            lines.push(rows.row(SPARE, "free", &in_gb(self.free), FG, "", MUTED));
        }
        lines.push(Pen::default().done());
        let left = room.saturating_sub(INDENT.len());
        // The same keys in the same order wherever the screen is shown; one
        // that can't be taken here is off. Named in full where there is
        // room for it.
        let keys = |os: &str| {
            vec![
                ("Enter install".to_owned(), true),
                (format!("r resize{os}"), self.can_resize()),
                (format!("e erase{os}"), self.can_erase()),
                ("d disk file".to_owned(), self.disk),
                ("Esc cancel".to_owned(), true),
            ]
        };
        let wide = |keys: &[(String, bool)]| keys.iter().map(|(key, _)| super::term::text_width(key)).sum::<usize>() + 3 * (keys.len() - 1);
        let full = keys(&format!(" {}", self.os));
        let keys = if wide(&full) <= left { full } else { keys("") };
        let mut line = Pen::default().text(INDENT, FG);
        let mut room = left;
        for (at, (key, on)) in keys.iter().enumerate() {
            if room == 0 {
                break;
            }
            let text = if at == 0 { key.clone() } else { format!(" · {key}") };
            let text = super::term::cut_end(&text, room);
            room = room.saturating_sub(super::term::text_width(&text));
            // The separator before a key is the line's own.
            match (text.strip_prefix(" · "), on) {
                (Some(rest), false) => line = line.text(" · ", MUTED).text(rest, OFF),
                (_, false) => line = line.text(&text, OFF),
                (_, true) => line = line.text(&text, MUTED),
            }
        }
        lines.push(line.done());
        lines
    }

    /// Its own system is there to resize, and can be from here.
    pub fn can_resize(&self) -> bool {
        self.now > 0 && self.resizable
    }

    /// Its own system is there to erase, and can be from here.
    pub fn can_erase(&self) -> bool {
        self.now > 0 && self.erasable
    }
}

/// The columns of the bar in a terminal with `room` columns.
fn width(d: &Storage, room: usize) -> usize {
    bar_width(room.saturating_sub(if d.stays.is_empty() { 0 } else { TAIL }).min(WIDEST))
}

/// What a key makes of what is marked. `first` is its first byte, `next`
/// gives the rest of an arrow key's sequence.
#[cfg(test)]
pub fn press(d: &Storage, at: &Marked, first: u8, next: &mut dyn FnMut() -> Option<u8>) -> (Marked, Option<Ends>) {
    pressed(d, at, super::prompts::key_of(first, next))
}

/// What a key makes of what is marked.
pub fn pressed(d: &Storage, at: &Marked, key: Key) -> (Marked, Option<Ends>) {
    match key {
        Key::Char('s' | 'S') if d.snapshot && d.removable => {
            let removing = !at.removing;
            // Kept again: the size goes back up to what the snapshot needs.
            let bytes = at.size.bytes.max(d.least(removing));
            if bytes > d.most() {
                return (Marked { size: Chosen { note: Some("There is no room beside the snapshot.".into()), ..at.size.clone() }, ..at.clone() }, None);
            }
            (Marked { size: Chosen { bytes, ..Default::default() }, removing }, None)
        }
        Key::Char('m' | 'M') => (Marked { size: Chosen { bytes: d.least(at.removing), ..Default::default() }, ..at.clone() }, None),
        _ => {
            let (size, ends) = split_bar::turn(&d.range(at.removing), &at.size, split_bar::of(key));
            (Marked { size, removing: at.removing }, ends)
        }
    }
}

/// The disk with what is marked on it: always the same number of lines.
pub fn screen(d: &Storage, at: &Marked, room: usize) -> Vec<Line> {
    let (width, os) = (width(d, room), at.size.bytes);
    let cell = |bytes: u64| ((bytes as f64 / d.total.max(1) as f64) * width as f64).round() as usize;
    let (used, held) = (cell(d.used), cell(d.used + d.held(at.removing)));
    let handle = handle_at(d.total, os, width);
    let (start, shifted) = (handle / 2, handle % 2 == 1);
    // What lies after the system now stays where it is on the bar.
    let others = cell(d.now)..cell(d.now + d.parts.iter().map(|p| u64::from(p.1) * GB).sum::<u64>());
    let behind = |i: usize| match others.contains(&i) {
        _ if d.adds.is_some() => NEW,
        true => OTHER,
        false => EMPTY,
    };
    let mut bar = Pen::default().text(INDENT, FG);
    for i in 0..width {
        let tone = split_bar::mix(FROM, TO, i as f64 / width as f64);
        let (inside, stands) = if i < used {
            (tone, '▓')
        } else if i < held {
            (HELD, '▚')
        } else {
            (split_bar::mix(EMPTY, tone, 0.45), '▒')
        };
        bar = if i < start {
            bar.cell(' ', inside, Some(inside), stands)
        } else if i == start && !shifted {
            bar.cell(' ', HANDLE, Some(HANDLE), '┃')
        } else if i == start {
            bar.cell('▐', HANDLE, Some(inside), '▐')
        } else if i == start + 1 && shifted {
            bar.cell('▌', HANDLE, Some(behind(i)), '▌')
        } else {
            bar.cell(' ', behind(i), Some(behind(i)), if behind(i) == EMPTY { '░' } else { '█' })
        };
    }
    if !d.stays.is_empty() {
        bar = bar.text(" ", FG).cell(' ', APPLE, Some(APPLE), '█').cell(' ', APPLE, Some(APPLE), '█');
    }
    let columns = |text: &str| super::term::text_width(text);
    let names = d.parts.iter().map(|p| p.0.as_str()).chain(d.stays.iter().map(|p| p.0.as_str())).chain(d.adds.iter().map(|new| new.name.as_str())).chain([d.os.as_str(), "snapshot"]);
    let rows = Rows::of(room, if d.adds.is_some() { 5 } else { 4 }, names);
    let row = |mark, name: &str, size: &str, tint, note: &str, says| rows.row(mark, name, size, tint, note, says);
    let change = match os.cmp(&d.now) {
        std::cmp::Ordering::Greater => format!("+{} GB", in_gb(os - d.now)),
        std::cmp::Ordering::Less => format!("−{} GB", in_gb(d.now - os)),
        std::cmp::Ordering::Equal => "as now".to_owned(),
    };
    let mut lines = vec![handle_row(d.total, os, width, true), bar.done(), handle_row(d.total, os, width, false)];
    // A size being typed stands in the size's own place.
    let (size, tint) = if at.size.typed.is_empty() { (in_gb(os), FG) } else { (at.size.typed.clone(), FROM) };
    lines.push(row(split_bar::mix(FROM, TO, 0.3), &d.os, &size, tint, &format!("{change:<9} {} GB used", in_gb(d.used)), MUTED));
    if d.snapshot {
        let (note, says) = if at.removing { ("will be removed", RED) } else { ("inside it, a system snapshot", MUTED) };
        lines.push(row(HELD, "snapshot", &d.held.map_or("<1".to_owned(), |gb| gb.to_string()), FG, note, says));
    }
    if let Some(new) = &d.adds {
        lines.push(row(NEW, "boot", BOOT, FG, "new", NEW));
        let (note, says) = match d.total.saturating_sub(os) + NEAR < u64::from(new.recommends) * GB {
            true => (format!("new, {} GB recommended", new.recommends), YELLOW),
            false => ("new".to_owned(), NEW),
        };
        lines.push(row(NEW, &new.name, &d.new_gb(os), FG, &note, says));
    }
    for (name, gb) in &d.parts {
        lines.push(row(OTHER, name, &gb.to_string(), FG, "will be erased", RED));
    }
    if d.adds.is_none() {
        lines.push(row(SPARE, "free", &in_gb(d.total.saturating_sub(os)), FG, "", MUTED));
    }
    for (name, size) in &d.stays {
        lines.push(row(APPLE, name, size, FG, "Apple's, stays", MUTED));
    }
    let fitted = |text: &str| super::term::cut_end(text, room.saturating_sub(columns(INDENT)));
    // What the last key couldn't do stands in the title.
    lines.push(Pen::default().done());
    let snapshot = match (d.snapshot && d.removable, at.removing) {
        (false, _) => "",
        (true, true) => "s keep snapshot · ",
        (true, false) => "s remove snapshot · ",
    };
    lines.push(Pen::default().text(INDENT, FG).text(&fitted(&format!("← → size · m smallest · {snapshot}Enter apply · Esc cancel")), MUTED).done());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone() -> Storage {
        Storage { total: 32 * GB, os: "iOS".into(), now: 28 * GB, used: 21 * GB, floor: 21 * GB, parts: vec![("omarchy-a".into(), 4)], ..Default::default() }
    }

    fn tablet() -> Storage {
        Storage { total: 32 * GB, os: "iOS".into(), now: 32 * GB, used: 14 * GB, floor: 20 * GB, snapshot: true, held: Some(6), removable: true, ..Default::default() }
    }

    fn key(d: &Storage, at: &Marked, bytes: &[u8]) -> (Marked, Option<Ends>) {
        let mut rest = bytes[1..].iter().copied();
        press(d, at, bytes[0], &mut || rest.next())
    }

    fn plain(d: &Storage, at: &Marked, room: usize) -> Vec<String> {
        screen(d, at, room).into_iter().map(|line| line.plain.trim_end().to_owned()).collect()
    }

    #[test]
    fn the_whole_disk_shows_before_anything_is_changed() {
        let d = phone();
        let rows = plain(&d, &d.start(), 80);
        assert_eq!(rows[3..], ["  ■ iOS          28 GB  as now    21 GB used", "  ■ omarchy-a     4 GB  will be erased", "  ■ free          4 GB", "", "  ← → size · m smallest · Enter apply · Esc cancel"]);
        assert!(rows[1].contains('▓') && rows[1].contains('▒') && rows[1].ends_with('█'), "{}", rows[1]);
    }

    #[test]
    fn enter_applies_whatever_the_size() {
        let d = phone();
        assert_eq!(key(&d, &d.start(), b"\r").1, Some(Ends::Taken(28 * GB)));
        assert_eq!(d.change(28 * GB), "iOS 28 GB, as now");
        assert_eq!(d.change(23 * GB), "iOS 28 GB → 23 GB");
        assert_eq!(d.change(5_300_000_000), "iOS 28 GB → 5.3 GB");
        assert_eq!(d.question(5_300_000_000), "Resize iOS to 5.3 GB?");
        assert_eq!(d.erased(false), ["omarchy-a (4 GB)"]);
    }

    #[test]
    fn the_size_goes_from_what_it_needs_to_the_whole_disk() {
        let d = phone();
        let at = key(&d, &d.start(), b"\x1b[C").0;
        assert_eq!(at.size.bytes, 29 * GB);
        assert_eq!(key(&d, &d.start(), b"\x1b[D").0.size.bytes, 27 * GB);
        assert_eq!(key(&d, &d.start(), b"\x1b[F").0.size.bytes, 32 * GB);
        let small = key(&d, &at, b"m").0;
        assert_eq!((small.size.bytes, small.size.note.clone()), (21_500_000_000, None));
        let under = key(&d, &small, b"\x1b[D").0;
        assert_eq!((under.size.bytes, under.size.note.as_deref()), (21_500_000_000, Some("iOS can't go below 21.5 GB.")));
        // A typed size is the system's own.
        let typed = key(&d, &key(&d, &d.start(), b"2").0, b"5").0;
        assert_eq!((typed.size.bytes, key(&d, &typed, b"\r").1), (25 * GB, Some(Ends::Taken(25 * GB))));
        let wrong = key(&d, &d.start(), b"9").0;
        assert_eq!(key(&d, &wrong, b"\r"), (Marked { size: Chosen { note: Some("Between 21.5 and 32 GB.".into()), ..wrong.size.clone() }, removing: false }, None));
        assert_eq!(key(&d, &d.start(), b"\x1b").1, Some(Ends::Left));
    }

    #[test]
    fn a_full_system_can_stay_as_it_is() {
        let d = Storage { now: 21_200_000_000, ..phone() };
        assert_eq!(d.least(false), d.now);
        assert_eq!(key(&d, &d.start(), b"\r").1, Some(Ends::Taken(d.now)));
    }

    #[test]
    fn the_snapshot_is_marked_on_the_same_screen() {
        let d = tablet();
        let kept = key(&d, &d.start(), b"m").0;
        assert_eq!(key(&d, &kept, b"\x1b[D").0.size.note.as_deref(), Some("iOS can't go below 20.5 GB."));
        let gone = key(&d, &kept, b"s").0;
        assert!(gone.removing && plain(&d, &gone, 80)[4].ends_with("snapshot     6 GB  will be removed"));
        assert!(plain(&d, &gone, 80).last().unwrap().contains("s keep snapshot"));
        let small = key(&d, &gone, b"m").0;
        assert_eq!(small.size.bytes, 14_500_000_000);
        // Kept again, the size is one that fits with it.
        assert_eq!(key(&d, &small, b"s").0.size.bytes, 20_500_000_000);
        assert_eq!(d.erased(true), ["the system snapshot (6 GB)"]);
        // One nothing can remove is shown, without the key.
        let fixed = Storage { removable: false, ..tablet() };
        assert!(!key(&fixed, &fixed.start(), b"s").0.removing && !plain(&fixed, &fixed.start(), 80).last().unwrap().contains("snapshot"));
    }

    fn with_new() -> Storage {
        Storage { adds: Some(Adds { name: "Fedora Remix".into(), needs: 7, recommends: 12, gets: 12 }), ..phone() }
    }

    #[test]
    fn an_install_shows_what_it_adds_and_keeps_its_room() {
        // iOS needs 23 of the 32 GB: the new system gets what is left.
        let d = with_new();
        assert_eq!((d.start().size.bytes, d.most(), d.has_room()), (21_500_000_000, 25 * GB, true));
        let rows = plain(&d, &d.start(), 80);
        assert_eq!(rows[3..8], ["  ■ iOS            21.5 GB  −6.5 GB   21 GB used", "  ■ boot            0.5 GB  new", "  ■ Fedora Remix     10 GB  new, 12 GB recommended", "  ■ omarchy-a         4 GB  will be erased", ""]);
        assert_eq!(d.change(23 * GB), "iOS 28 GB → 23 GB, Fedora Remix 8.5 GB");
        let end = key(&d, &d.start(), b"\x1b[F").0;
        assert_eq!(end.size.bytes, 25 * GB);
        assert_eq!(key(&d, &end, b"\x1b[C").0.size.note.as_deref(), Some("Fedora Remix needs 7 GB."));
        assert!(!Storage { used: 30 * GB, floor: 30 * GB, now: 32 * GB, ..with_new() }.has_room());
    }

    /// Room only without the snapshot: it is marked, and can't be kept.
    #[test]
    fn a_snapshot_in_the_way_of_an_install_is_marked() {
        let d = Storage { adds: Some(Adds { name: "Debian".into(), needs: 12, recommends: 12, gets: 12 }), ..tablet() };
        let at = d.start();
        assert!(at.removing && d.has_room() && at.size.bytes == 20 * GB);
        let kept = key(&d, &at, b"s").0;
        assert!(kept.removing && kept.size.note.is_some());
    }

    fn place(outside: &[(&str, u32)], goes: orchard_flow::Goes, ios: u32) -> Place {
        let outside = outside.iter().map(|(name, gb)| orchard_flow::Partition { name: (*name).into(), filesystem: "ext4".into(), gb: *gb }).collect();
        let layout = orchard_flow::Layout { total_gb: 64, ipados_gb: ios, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside, goes: Some(goes), outside_bytes: u64::from(64 - ios) * GB, stays: vec![] };
        Place::of(&layout, "iOS", "Fedora Remix").unwrap()
    }

    #[test]
    fn only_what_an_install_replaces_is_erased() {
        let two = place(&[("BOOT", 1), ("Debian", 10), ("omarchy-a", 21)], orchard_flow::Goes { bytes: 21 * GB, replaces: Some(2), boot: Some(0) }, 32);
        assert_eq!(two.erased(), ["omarchy-a (21 GB)"]);
        let rows: Vec<String> = two.screen(80).into_iter().map(|l| l.plain.trim_end().to_owned()).collect();
        assert_eq!(rows[2..7], ["  ■ iOS              32 GB  stays", "  ■ boot            0.5 GB  stays", "  ■ Fedora Remix     21 GB  new", "  ■ Debian           10 GB  stays", "  ■ omarchy-a        21 GB  will be erased"]);
        assert_eq!(two.answer(), "Fedora Remix 21 GB, iOS stays 32 GB");
        // Into free space beside a system: nothing is erased.
        let beside = place(&[("BOOT", 1), ("Debian", 10)], orchard_flow::Goes { bytes: 21 * GB, replaces: None, boot: Some(0) }, 32);
        assert!(beside.erased().is_empty() && beside.free < GB);
        // Erasing its own system is a key where it is possible.
        let keys = |place: &Place, room| place.screen(room).pop().unwrap().plain;
        // The same keys in the same order, whatever can be taken: one that
        // can't is off (in the lists' colour for it), and stays where it is.
        let all = "  Enter install · r resize iOS · e erase iOS · d disk file · Esc cancel";
        assert_eq!(keys(&two, 79), all);
        let erasable = Place { erasable: true, disk: true, ..two.clone() };
        assert_eq!(keys(&erasable, 79), all);
        assert_eq!(keys(&erasable, 66), "  Enter install · r resize · e erase · d disk file · Esc cancel");
        let off = |place: &Place| {
            let painted = place.screen(79).pop().unwrap().painted;
            ["r resize iOS", "e erase iOS", "d disk file"].map(|key| painted.contains(&format!("38;2;59;66;97m{key}")))
        };
        assert_eq!(off(&two), [false, true, true]);
        assert_eq!(off(&erasable), [false, false, false]);
        // Erased: nothing of it is left to show, or to resize.
        let gone = place(&[], orchard_flow::Goes { bytes: 63 * GB, replaces: None, boot: None }, 0);
        assert_eq!((gone.answer().as_str(), keys(&gone, 79).as_str()), ("Fedora Remix 63 GB", all));
        assert_eq!(off(&gone), [true, true, true]);
        let rows = gone.screen(79);
        assert!(!rows[..rows.len() - 1].iter().any(|l| l.plain.contains("iOS")), "only its keys, which are off, still name it");
        for room in [24usize, 40, 60, 79, 200] {
            assert!(two.screen(room).iter().all(|l| super::super::term::text_width(&l.plain) <= room));
        }
    }

    #[test]
    fn erasing_its_own_system_names_everything_on_the_disk() {
        let outside = vec![orchard_flow::Partition { name: "Debian".into(), filesystem: "ext4".into(), gb: 31 }];
        let layout = orchard_flow::Layout { total_gb: 64, ipados_gb: 33, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside, goes: None, outside_bytes: 0, stays: vec![] };
        assert_eq!(all_of(&layout, "iOS"), ["iOS (33 GB), your apps and data", "Debian (31 GB)"]);
    }

    /// An app on the device is told the new system's whole GB: every size
    /// offered is one it can make, and the smallest is what the disk has
    /// beside whole GB.
    #[test]
    fn an_app_is_offered_only_sizes_it_can_make() {
        let d = Storage { floor: 4_800_000_000, snapshot: false, removable: false, whole: true, adds: Some(Adds { name: "Debian".into(), needs: 10, recommends: 10, gets: 10 }), ..air() };
        assert_eq!((d.least(false), d.most(), d.has_room()), (5_999_946_752, 5_999_946_752, true));
        assert_eq!((d.start().size.bytes, d.new_whole(d.start().size.bytes)), (5_999_946_752, 10));
        assert!(plain(&d, &d.start(), 80).iter().any(|row| row.ends_with("9.5 GB  new")));
        assert!(!Storage { floor: 5_600_000_000, ..d }.has_room());
    }

    /// The split of an earlier install stays as it is, whatever its odd size.
    #[test]
    fn a_split_that_is_there_starts_as_now() {
        let d = Storage { now: 24_700_000_000, adds: Some(Adds { name: "Debian".into(), needs: 5, recommends: 5, gets: 7 }), ..phone() };
        assert_eq!((d.start().size.bytes, d.new_whole(d.now)), (d.now, 7));
    }

    /// An iPad Air on iPadOS 12.5.5 (2026-12-29): 4.6 of 16 GB used, and
    /// APFS's minimum with the restore's snapshot is 15.85 GB. Nothing tells
    /// what the snapshot holds. The size must be free once it is marked.
    #[test]
    fn a_snapshot_at_the_disks_end_holds_no_size_once_it_goes() {
        let d = air();
        assert_eq!(d.least(false), d.now);
        let gone = key(&d, &d.start(), b"s").0;
        assert!(gone.removing);
        let small = key(&d, &gone, b"m").0;
        assert_eq!((in_gb(small.size.bytes).as_str(), small.size.note.clone()), ("5.1", None));
        let typed = key(&d, &gone, b"8").0;
        assert_eq!(key(&d, &typed, b"\r").1, Some(Ends::Taken(8 * GB)));
    }

    fn air() -> Storage {
        Storage { total: 15_999_946_752, os: "iPadOS".into(), now: 15_999_926_272, used: 4_613_324_800, floor: 15_846_080_512, snapshot: true, held: None, removable: true, ..Default::default() }
    }

    /// The same iPad with the snapshot gone: whole GB between the smallest
    /// size and the disk's last block, both exact.
    #[test]
    fn both_ends_are_exact_and_whole_gb_lie_between() {
        let d = Storage { floor: 4_800_000_000, snapshot: false, removable: false, ..air() };
        let go = |at: &Marked, bytes: &[u8]| key(&d, at, bytes).0;
        let (left, right, up, down) = (&b"\x1b[D"[..], &b"\x1b[C"[..], &b"\x1b[A"[..], &b"\x1b[B"[..]);
        let mut at = d.start();
        let mut seen = vec![in_gb(at.size.bytes)];
        for _ in 0..11 {
            at = go(&at, left);
            seen.push(in_gb(at.size.bytes));
        }
        assert_eq!(seen, ["16", "15", "14", "13", "12", "11", "10", "9", "8", "7", "6", "5.3"]);
        assert_eq!((at.size.bytes, at.size.note.clone()), (5_300_000_000, None));
        let rows = plain(&d, &at, 80);
        assert_eq!(rows[3..5], ["  ■ iPadOS     5.3 GB  −10.7 GB  4.6 GB used", "  ■ free      10.7 GB"]);
        let still = go(&at, left);
        assert_eq!((still.size.bytes, still.size.note.as_deref()), (at.size.bytes, Some("iPadOS can't go below 5.3 GB.")));
        assert_eq!(go(&at, right).size.bytes, 6 * GB);
        let far = go(&at, up);
        assert_eq!(far.size.bytes, 15 * GB);
        // The whole disk, nothing left over; the other way from there.
        for end in [go(&far, up), go(&far, right), go(&at, b"\x1b[F"), go(&go(&at, b"1"), b"6")] {
            assert_eq!(end.size.bytes, d.total);
            assert!(plain(&d, &end, 80)[4].ends_with("    0 GB"));
            assert_eq!((go(&end, left).size.bytes, go(&end, down).size.bytes), (15 * GB, 6 * GB));
        }
        assert_eq!(go(&at, b"5").size.note.as_deref(), Some("Between 5.3 and 16 GB."));
        // The columns stay where they are at every stop.
        let column = |at: &Marked| plain(&d, at, 80)[3].find(" GB  ");
        assert_eq!(column(&at), column(&far));
        // A size off the whole GB (split elsewhere): to the next on each side.
        let odd = Storage { now: 9_400_000_000, ..d.clone() };
        assert_eq!([left, right].map(|k| key(&odd, &odd.start(), k).0.size.bytes), [9 * GB, 10 * GB]);
        // A disk a little over whole GB: no press that changes nothing.
        let over = Storage { total: 16_020_000_000, now: 16_020_000_000, ..d.clone() };
        assert_eq!(key(&over, &over.start(), left).0.size.bytes, 15 * GB);
    }

    #[test]
    fn what_apple_keeps_at_the_end_stays() {
        let d = Storage { total: 32 * GB, os: "tvOS".into(), now: 32 * GB, used: 9 * GB, floor: 9 * GB, stays: vec![("recovery".into(), "0.3".into())], ..Default::default() };
        let rows = plain(&d, &d.start(), 80);
        assert!(rows[1].ends_with(" ██") && rows[5] == "  ■ recovery   0.3 GB  Apple's, stays", "{rows:?}");
    }

    #[test]
    fn nothing_moves_and_nothing_wraps() {
        for d in [phone(), tablet(), with_new(), Storage { stays: vec![("recovery".into(), "0.3".into())], ..phone() }] {
            for room in [24usize, 40, 60, 79, 200] {
                let first = screen(&d, &d.start(), room).len();
                for keys in [&b"m"[..], b"\x1b[D", b"9", b"s", b"\x1b[F"] {
                    let rows = plain(&d, &key(&d, &d.start(), keys).0, room);
                    assert_eq!(rows.len(), first);
                    assert!(rows.iter().all(|row| super::super::term::text_width(row) <= room), "{room}: {rows:#?}");
                }
            }
        }
    }
}
