//! A device's storage as `orchard resize` shows it: the whole disk first,
//! and the changes marked on it before any of them is made. The bar with its
//! handle and the keys are the installer's ([`super::split_bar`]); here the
//! size is the device's own system's, up to the whole disk.
//!
//! Plain functions of the storage and a width; the terminal's side is
//! [`super::prompts::Ui::storage`].
use super::split_bar::{in_gb, self, bar_width, handle_at, handle_row, GB, Chosen, Ends, Line, Pen, Range, Rgb, EMPTY, FG, FROM, HANDLE, INDENT, MUTED, SPARE, TO};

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
        orchard_flow::smallest_ipados(needs).min(self.now)
    }

    fn range(&self, removing: bool) -> Range {
        let least = self.least(removing);
        Range { least, most: self.total, under: Some(format!("{} can't go below {} GB.", self.os, in_gb(least))), over: None, grows_left: false }
    }

    /// The size as it goes from `now` to `bytes`: "iOS 28 GB → 23 GB".
    pub fn change(&self, bytes: u64) -> String {
        match bytes == self.now {
            true => format!("{} {} GB, as now", self.os, in_gb(bytes)),
            false => format!("{} {} GB → {} GB", self.os, in_gb(self.now), in_gb(bytes)),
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

    /// As it is, with nothing marked but what every resize erases.
    pub fn start(&self) -> Marked {
        Marked { size: Chosen { bytes: self.now, ..Default::default() }, removing: false }
    }
}

/// The columns of the bar in a terminal with `room` columns.
fn width(d: &Storage, room: usize) -> usize {
    bar_width(room.saturating_sub(if d.stays.is_empty() { 0 } else { TAIL }).min(WIDEST))
}

/// What a key makes of what is marked. `first` is its first byte, `next`
/// gives the rest of an arrow key's sequence.
pub fn press(d: &Storage, at: &Marked, first: u8, next: &mut dyn FnMut() -> Option<u8>) -> (Marked, Option<Ends>) {
    match first {
        b's' | b'S' if d.snapshot && d.removable => {
            let removing = !at.removing;
            // Kept again: the size goes back up to what the snapshot needs.
            let bytes = at.size.bytes.max(d.least(removing));
            (Marked { size: Chosen { bytes, ..Default::default() }, removing }, None)
        }
        b'm' | b'M' => (Marked { size: Chosen { bytes: d.least(at.removing), ..Default::default() }, ..at.clone() }, None),
        _ => {
            let key = split_bar::press(first, next);
            let (size, ends) = split_bar::turn(&d.range(at.removing), &at.size, key);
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
        let left = room.saturating_sub(columns(INDENT) + 2 + widest + 2 + 4 + 5);
        let row = Pen::default()
            .text(INDENT, FG)
            .text("■ ", mark)
            .text(&format!("{name}{}  ", " ".repeat(widest - columns(&name).min(widest))), FG)
            .text(&format!("{size:>4}"), tint)
            .text(" GB", FG);
        // No room for a word of the note: none of it.
        if note.is_empty() || left < 4 {
            return row.done();
        }
        row.text("  ", FG)
            .text(&super::term::cut_end(note, left), says)
            .done()
    };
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
    for (name, gb) in &d.parts {
        lines.push(row(OTHER, name, &gb.to_string(), FG, "will be erased", RED));
    }
    lines.push(row(SPARE, "free", &in_gb(d.total.saturating_sub(os)), FG, "", MUTED));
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
