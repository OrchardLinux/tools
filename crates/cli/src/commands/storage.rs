//! A device's storage as `orchard resize` shows it: the whole disk first,
//! and the changes marked on it before any of them is made. The bar with its
//! handle and the keys are the installer's ([`super::split_bar`]); here the
//! size is the device's own system's, up to the whole disk.
//!
//! Plain functions of the storage and a width; the terminal's side is
//! [`super::prompts::Ui::storage`].
use super::split_bar::{self, bar_width, handle_at, handle_row, step_of, Chosen, Ends, Line, Pen, Range, Rgb, EMPTY, FG, FROM, HANDLE, INDENT, MUTED, SPARE, TO, YELLOW};

/// Other partitions, the snapshot, what is taken away, and Apple's own.
const OTHER: Rgb = (84, 158, 152);
const HELD: Rgb = (190, 142, 84);
const RED: Rgb = (247, 118, 142);
const APPLE: Rgb = (92, 99, 150);
/// The columns the block at the disk's end takes.
const TAIL: usize = 3;
/// A bar longer than this says no more.
const WIDEST: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Storage {
    /// What the system and the space after it share, in GB.
    pub total: u32,
    /// The device's own system: its name, its size and what it uses without
    /// its snapshot.
    pub os: String,
    pub now: u32,
    pub used: u32,
    /// What it can't go below now.
    pub floor: u32,
    /// Its system snapshot, where there is one, and the GB only it holds
    /// (None: less than one, or not known).
    pub snapshot: bool,
    pub held: Option<u32>,
    pub removable: bool,
    /// The partitions after it, all of which a resize erases.
    pub parts: Vec<(String, u32)>,
    /// What stays at the end of the disk (tvOS's recovery): name and size.
    pub stays: Vec<(String, String)>,
}

/// What is marked on the storage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marked {
    pub size: Chosen,
    /// The snapshot goes.
    pub removing: bool,
    /// The key pressed once that takes a second press.
    pub once: Option<Once>,
}

/// What a second press of the same key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Once {
    Leave,
    Apply,
}

impl Storage {
    fn held(&self, removing: bool) -> u32 {
        if removing { 0 } else { self.held.unwrap_or(0) }
    }

    /// The smallest size: what it needs and room to run in; the size it has
    /// always fits.
    pub fn least(&self, removing: bool) -> u32 {
        let needs = if removing { self.floor.saturating_sub(self.held.unwrap_or(0)) } else { self.floor };
        (needs + orchard_flow::HEADROOM_GB).min(self.now)
    }

    /// What the first Esc says: leaving gives up the whole way into the
    /// ramdisk, so it takes a second one.
    fn leaving(&self) -> String {
        format!("Press Esc again to leave. Your {} then restarts into {}.", orchard_flow::device_word(), self.os)
    }

    /// What the first Enter says where no other question follows: what a
    /// resize erases is asked for after this screen.
    fn applying(&self, gb: u32, removing: bool) -> Option<String> {
        (gb != self.now && self.erased(removing).is_empty()).then(|| format!("Press Enter again to resize {} from {} GB to {gb} GB.", self.os, self.now))
    }

    fn range(&self, removing: bool) -> Range {
        let least = self.least(removing);
        Range { least, most: self.total, under: Some(format!("{} can't go below {least} GB.", self.os)), over: None, grows_left: false }
    }

    /// The size as it goes from `now` to `gb`: "iOS 28 GB → 23 GB".
    pub fn change(&self, gb: u32) -> String {
        match gb == self.now {
            true => format!("{} {gb} GB, as now", self.os),
            false => format!("{} {} GB → {gb} GB", self.os, self.now),
        }
    }

    /// Everything a resize takes away, as its confirmation names it.
    pub fn erased(&self, removing: bool) -> Vec<String> {
        let snapshot = removing.then(|| match self.held {
            Some(gb) => format!("the system snapshot ({gb} GB)"),
            None => "the system snapshot".to_owned(),
        });
        snapshot.into_iter().chain(self.parts.iter().map(|(name, gb)| format!("{name} ({gb} GB)"))).collect()
    }

    /// As it is, with nothing marked but what every resize erases.
    pub fn start(&self) -> Marked {
        Marked { size: Chosen { gb: self.now, ..Default::default() }, ..Default::default() }
    }
}

/// The columns of the bar in a terminal with `room` columns.
fn width(d: &Storage, room: usize) -> usize {
    bar_width(room.saturating_sub(if d.stays.is_empty() { 0 } else { TAIL }).min(WIDEST))
}

/// What a key makes of what is marked. `first` is its first byte, `next`
/// gives the rest of an arrow key's sequence.
pub fn press(d: &Storage, at: &Marked, first: u8, next: &mut dyn FnMut() -> Option<u8>, room: usize) -> (Marked, Option<Ends>) {
    let once = at.once;
    let at = &Marked { once: None, ..at.clone() };
    match first {
        b's' | b'S' if d.snapshot && d.removable => {
            let removing = !at.removing;
            // Kept again: the size goes back up to what the snapshot needs.
            let gb = at.size.gb.max(d.least(removing));
            (Marked { size: Chosen { gb, ..Default::default() }, removing, once: None }, None)
        }
        b'm' | b'M' => (Marked { size: Chosen { gb: d.least(at.removing), ..Default::default() }, ..at.clone() }, None),
        _ => {
            let key = split_bar::press(first, next);
            let (size, ends) = split_bar::turn(&d.range(at.removing), &at.size, key, step_of(d.total, width(d, room)));
            let (which, note) = match ends {
                // The terminal is gone (or Ctrl-D): nobody presses again.
                Some(Ends::Left) if first != 4 => (Once::Leave, Some(d.leaving())),
                Some(Ends::Taken(gb)) => (Once::Apply, d.applying(gb, at.removing)),
                _ => return (Marked { size, ..at.clone() }, ends),
            };
            match note {
                Some(note) if once != Some(which) => {
                    // A typed size counts from here on.
                    let gb = if let Some(Ends::Taken(gb)) = ends { gb } else { size.gb };
                    (Marked { size: Chosen { gb, note: Some(note), ..Default::default() }, once: Some(which), ..at.clone() }, None)
                }
                _ => (Marked { size, ..at.clone() }, ends),
            }
        }
    }
}

/// The disk with what is marked on it: always the same number of lines.
pub fn screen(d: &Storage, at: &Marked, room: usize) -> Vec<Line> {
    let (width, os) = (width(d, room), at.size.gb);
    let cell = |gb: u32| ((f64::from(gb) / f64::from(d.total.max(1))) * width as f64).round() as usize;
    let (used, held) = (cell(d.used), cell(d.used + d.held(at.removing)));
    let handle = handle_at(d.total, os, width);
    let (start, shifted) = (handle / 2, handle % 2 == 1);
    // What lies after the system now stays where it is on the bar.
    let others = cell(d.now)..cell(d.now + d.parts.iter().map(|p| p.1).sum::<u32>());
    let behind = |i: usize| if others.contains(&i) { OTHER } else { EMPTY };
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
            bar.cell(' ', behind(i), Some(behind(i)), if others.contains(&i) { '█' } else { '░' })
        };
    }
    if !d.stays.is_empty() {
        bar = bar.text(" ", FG).cell(' ', APPLE, Some(APPLE), '█').cell(' ', APPLE, Some(APPLE), '█');
    }
    let columns = |text: &str| super::term::text_width(text);
    let names = d.parts.iter().map(|p| p.0.as_str()).chain(d.stays.iter().map(|p| p.0.as_str())).chain([d.os.as_str(), "snapshot"]);
    // A long name is cut, so the sizes keep their column.
    let widest = names.map(columns).max().unwrap_or(8).min(24);
    let row = |mark: Rgb, name: &str, size: &str, tint: Rgb, note: &str, says: Rgb| {
        let name = super::term::cut_end(name, widest);
        let left = room.saturating_sub(columns(INDENT) + 2 + widest + 2 + 3 + 5);
        Pen::default()
            .text(INDENT, FG)
            .text("■ ", mark)
            .text(&format!("{name}{}  ", " ".repeat(widest - columns(&name).min(widest))), FG)
            .text(&format!("{size:>3}"), tint)
            .text(" GB  ", FG)
            .text(&super::term::cut_end(note, left), says)
            .done()
    };
    let change = match os.cmp(&d.now) {
        std::cmp::Ordering::Greater => format!("+{} GB", os - d.now),
        std::cmp::Ordering::Less => format!("−{} GB", d.now - os),
        std::cmp::Ordering::Equal => "as now".to_owned(),
    };
    let mut lines = vec![handle_row(d.total, os, width, true), bar.done(), handle_row(d.total, os, width, false)];
    // A size being typed stands in the size's own place.
    let (size, tint) = if at.size.typed.is_empty() { (os.to_string(), FG) } else { (at.size.typed.clone(), FROM) };
    lines.push(row(split_bar::mix(FROM, TO, 0.3), &d.os, &size, tint, &format!("{change:<8} {} GB used", d.used), MUTED));
    if d.snapshot {
        let (note, says) = if at.removing { ("will be removed", RED) } else { ("inside it, a system snapshot", MUTED) };
        lines.push(row(HELD, "snapshot", &d.held.map_or("<1".to_owned(), |gb| gb.to_string()), FG, note, says));
    }
    for (name, gb) in &d.parts {
        lines.push(row(OTHER, name, &gb.to_string(), FG, "will be erased", RED));
    }
    lines.push(row(SPARE, "free", &d.total.saturating_sub(os).to_string(), FG, "", MUTED));
    for (name, size) in &d.stays {
        lines.push(row(APPLE, name, size, FG, "Apple's, stays", MUTED));
    }
    let fitted = |text: &str| super::term::cut_end(text, room.saturating_sub(columns(INDENT)));
    lines.push(Pen::default().text(INDENT, FG).text(&fitted(at.size.note.as_deref().unwrap_or_default()), YELLOW).done());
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
        Storage { total: 32, os: "iOS".into(), now: 28, used: 21, floor: 21, parts: vec![("omarchy-a".into(), 4)], ..Default::default() }
    }

    fn tablet() -> Storage {
        Storage { total: 32, os: "iOS".into(), now: 32, used: 14, floor: 20, snapshot: true, held: Some(6), removable: true, ..Default::default() }
    }

    fn key(d: &Storage, at: &Marked, bytes: &[u8]) -> (Marked, Option<Ends>) {
        let mut rest = bytes[1..].iter().copied();
        press(d, at, bytes[0], &mut || rest.next(), 80)
    }

    fn plain(d: &Storage, at: &Marked, room: usize) -> Vec<String> {
        screen(d, at, room).into_iter().map(|line| line.plain.trim_end().to_owned()).collect()
    }

    #[test]
    fn the_whole_disk_shows_before_anything_is_changed() {
        let d = phone();
        let rows = plain(&d, &d.start(), 80);
        assert_eq!(rows[3..], ["  ■ iOS         28 GB  as now   21 GB used", "  ■ omarchy-a    4 GB  will be erased", "  ■ free         4 GB", "", "  ← → size · m smallest · Enter apply · Esc cancel"]);
        assert!(rows[1].contains('▓') && rows[1].contains('▒') && rows[1].ends_with('█'), "{}", rows[1]);
    }

    #[test]
    fn enter_applies_whatever_the_size() {
        let d = phone();
        assert_eq!(key(&d, &d.start(), b"\r").1, Some(Ends::Taken(28)));
        assert_eq!(d.change(28), "iOS 28 GB, as now");
        assert_eq!(d.change(23), "iOS 28 GB → 23 GB");
        assert_eq!(d.erased(false), ["omarchy-a (4 GB)"]);
    }

    #[test]
    fn the_size_goes_from_what_it_needs_to_the_whole_disk() {
        let d = phone();
        let at = key(&d, &d.start(), b"\x1b[C").0;
        assert_eq!(at.size.gb, 29);
        assert_eq!(key(&d, &d.start(), b"\x1b[D").0.size.gb, 27);
        assert_eq!(key(&d, &d.start(), b"\x1b[F").0.size.gb, 32);
        let small = key(&d, &at, b"m").0;
        assert_eq!((small.size.gb, small.size.note.clone()), (23, None));
        let under = key(&d, &small, b"\x1b[D").0;
        assert_eq!((under.size.gb, under.size.note.as_deref()), (23, Some("iOS can't go below 23 GB.")));
        // A typed size is the system's own.
        let typed = key(&d, &key(&d, &d.start(), b"2").0, b"5").0;
        assert_eq!((typed.size.gb, key(&d, &typed, b"\r").1), (25, Some(Ends::Taken(25))));
        let wrong = key(&d, &d.start(), b"9").0;
        assert_eq!(key(&d, &wrong, b"\r"), (Marked { size: Chosen { note: Some("Between 23 and 32 GB.".into()), ..wrong.size.clone() }, ..Default::default() }, None));
    }

    #[test]
    fn one_key_neither_leaves_nor_resizes() {
        let d = phone();
        let small = key(&d, &d.start(), b"m").0;
        let (once, ends) = key(&d, &small, b"\x1b");
        assert_eq!((once.size.gb, ends), (23, None));
        assert!(once.size.note.as_deref().unwrap().starts_with("Press Esc again to leave."));
        assert_eq!(key(&d, &once, b"\x1b").1, Some(Ends::Left));
        // Any other key goes on, and Esc asks again after it.
        let on = key(&d, &once, b"\x1b[C").0;
        assert_eq!((on.size.gb, on.size.note.clone(), key(&d, &on, b"\x1b").1), (24, None, None));
        assert_eq!(key(&d, &once, b"\r").1, Some(Ends::Taken(23)));
        // One Enter is no approval of a leave, nor the other way round.
        let bare = Storage { parts: vec![], ..phone() };
        let small = key(&bare, &bare.start(), b"m").0;
        let (sure, ends) = key(&bare, &small, b"\r");
        assert_eq!((sure.size.note.as_deref(), ends), (Some("Press Enter again to resize iOS from 28 GB to 23 GB."), None));
        assert_eq!(key(&bare, &sure, b"\r").1, Some(Ends::Taken(23)));
        assert_eq!(key(&bare, &sure, b"\x1b").1, None);
        assert_eq!(key(&bare, &sure, b"\x1b[C").0.once, None);
        let typed = key(&bare, &key(&bare, &bare.start(), b"2").0, b"5").0;
        let sure = key(&bare, &typed, b"\r").0;
        assert_eq!((sure.size.gb, key(&bare, &sure, b"\r").1), (25, Some(Ends::Taken(25))));
        // The size it has: nothing to approve.
        assert_eq!(key(&bare, &bare.start(), b"\r").1, Some(Ends::Taken(28)));
        // Without a terminal nobody can press it again.
        assert_eq!(key(&bare, &small, &[4]).1, Some(Ends::Left));
    }

    #[test]
    fn a_full_system_can_stay_as_it_is() {
        let d = Storage { now: 22, ..phone() };
        assert_eq!(d.least(false), 22);
        assert_eq!(key(&d, &d.start(), b"\r").1, Some(Ends::Taken(22)));
    }

    #[test]
    fn the_snapshot_is_marked_on_the_same_screen() {
        let d = tablet();
        let kept = key(&d, &d.start(), b"m").0;
        assert_eq!(key(&d, &kept, b"\x1b[D").0.size.note.as_deref(), Some("iOS can't go below 22 GB."));
        let gone = key(&d, &kept, b"s").0;
        assert!(gone.removing && plain(&d, &gone, 80)[4].ends_with("snapshot    6 GB  will be removed"));
        assert!(plain(&d, &gone, 80).last().unwrap().contains("s keep snapshot"));
        let small = key(&d, &gone, b"m").0;
        assert_eq!(small.size.gb, 16);
        // Kept again, the size is one that fits with it.
        assert_eq!(key(&d, &small, b"s").0.size.gb, 22);
        assert_eq!(d.erased(true), ["the system snapshot (6 GB)"]);
        // One nothing can remove is shown, without the key.
        let fixed = Storage { removable: false, ..tablet() };
        assert!(!key(&fixed, &fixed.start(), b"s").0.removing && !plain(&fixed, &fixed.start(), 80).last().unwrap().contains("snapshot"));
    }

    #[test]
    fn what_apple_keeps_at_the_end_stays() {
        let d = Storage { total: 32, os: "tvOS".into(), now: 32, used: 9, floor: 9, stays: vec![("recovery".into(), "0.3".into())], ..Default::default() };
        let rows = plain(&d, &d.start(), 80);
        assert!(rows[1].ends_with(" ██") && rows[5] == "  ■ recovery  0.3 GB  Apple's, stays", "{rows:?}");
    }

    #[test]
    fn nothing_moves_and_nothing_wraps() {
        for d in [phone(), tablet(), Storage { stays: vec![("recovery".into(), "0.3".into())], ..phone() }] {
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
