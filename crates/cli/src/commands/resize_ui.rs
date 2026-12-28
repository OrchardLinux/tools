//! What `orchard resize` shows. With a person at the terminal, one step at
//! a time: a question under its title, or what goes on now on a live line;
//! every detail goes into the run log only. In a script, one plain line per
//! step.
use super::split_bar::{self, View};
use super::term::{self, s, Span, Term, FG, GREEN, MUTED, RED, SUB, TITLE, YELLOW};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The keys under a list.
const KEYS: &str = "↑ ↓ choose · Enter go on · Esc leave";
/// How a run ends that the person left at a question.
pub const LEFT: &str = "nothing was changed";
/// The progress bar's cells, where the terminal has the room.
const BAR: usize = 40;

pub struct Ui {
    /// None in a script.
    term: Option<Arc<Mutex<Term>>>,
    json: bool,
    ended: Arc<AtomicBool>,
}

impl Ui {
    /// Takes the terminal over where a person is at it.
    pub fn start(json: bool) -> Ui {
        match !json && term::interactive() {
            true => Ui::on(Term::new(orchard_cache::runlog::default_path("resize").as_deref()), json),
            false => Ui { term: None, json, ended: Default::default() },
        }
    }

    fn on(term: Term, json: bool) -> Ui {
        let ui = Ui { term: Some(Arc::new(Mutex::new(term))), json, ended: Default::default() };
        // The live line turns while a step runs. A question holds the
        // terminal, so nothing is drawn into it.
        let (term, ended) = (ui.term.clone().expect("just set"), ui.ended.clone());
        std::thread::spawn(move || {
            while !ended.load(Ordering::SeqCst) {
                lock(&term).tick();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        ui
    }

    /// Whether a person answers questions here.
    pub fn asks(&self) -> bool {
        self.term.is_some()
    }

    fn term(&self) -> Option<MutexGuard<'_, Term>> {
        self.term.as_ref().map(|term| lock(term))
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
            true => orchard_cache::runlog::line("resize", text),
            false => self.plain(text),
        }
    }

    /// What goes on now, until the next step or line.
    pub fn now(&self, text: &str) {
        match self.term() {
            Some(mut term) => {
                orchard_cache::runlog::line("resize", text);
                term.live_restart(vec![s(text, FG)]);
            }
            None => self.plain(text),
        }
    }

    /// How far the step on the live line is.
    pub fn percent(&self, text: &str, percent: u32) {
        let Some(mut term) = self.term() else { return };
        let percent = percent.min(100);
        let room = term.live_room().unwrap_or(BAR + 40);
        let width = BAR.min(room.saturating_sub(term::text_width(text) + 8));
        let mut line = vec![s(format!("{text}  "), FG)];
        line.extend(term::bar(width * percent as usize / 100, width));
        line.push(s(format!("  {percent}%"), FG));
        term.live(Some(line));
    }

    fn line(&self, mark: &str, color: u32, text: &str) {
        match self.term() {
            Some(mut term) => {
                term.live(None);
                term.line(vec![s(mark, color), s(text, if color == GREEN { FG } else { color })]);
            }
            None => self.plain(text),
        }
    }

    /// What this run is about: a name, and a word on it.
    pub fn title(&self, name: &str, note: &str) {
        match self.term() {
            Some(mut term) => {
                term.live(None);
                term.line(vec![s(name, TITLE), s(format!("   {note}"), MUTED)]);
            }
            None => self.plain(&format!("{name}, {note}")),
        }
    }

    /// Something is finished.
    pub fn done(&self, text: &str) {
        self.line("✓ ", GREEN, text);
    }

    /// Something is not as it should be, and what to do.
    pub fn warn(&self, text: &str) {
        self.line("! ", YELLOW, text);
    }

    /// More on the line above it.
    pub fn note(&self, text: &str) {
        self.line("  ", SUB, text);
    }

    /// The run ends with this error. On the terminal it is said here (stderr
    /// goes into the log there); a script gets it from `output::finish`.
    pub fn failed(&self, error: &orchard_cache::Error) {
        let Some(mut term) = self.term() else { return };
        term.live(None);
        // Left by the person: nothing failed.
        if error.message == LEFT {
            term.line(vec![s("  Nothing was changed", MUTED)]);
            return;
        }
        term.line(vec![s("✕ ", RED), s(error.message.clone(), RED)]);
        if let Some(hint) = &error.hint {
            term.line(vec![s(format!("  {hint}"), SUB)]);
        }
        if let Some(log) = orchard_cache::runlog::path() {
            term.line(vec![s(format!("  Log: {}", log.display()), MUTED)]);
        }
    }

    /// One of `rows` (a name, and a hint in its own column); None where the
    /// person leaves.
    pub fn choose(&self, title: &str, rows: &[(String, String)]) -> Option<usize> {
        let mut term = self.term()?;
        term.live(None);
        term.blank();
        term.line(vec![s(title, TITLE)]);
        term.pick(&columns(rows), 0, KEYS)
    }

    /// A question with yes or no; Enter alone is no.
    pub fn agrees(&self, title: &str, text: &str, yes: &str) -> bool {
        let Some(mut term) = self.term() else { return false };
        term.live(None);
        term.blank();
        term.line(vec![s(title, TITLE)]);
        if !text.is_empty() {
            term.line(vec![s(format!("  {text}"), YELLOW)]);
        }
        term.pick(&[vec![s("No, leave everything as it is", FG)], vec![s(yes, FG)]], 0, KEYS) == Some(1)
    }

    /// The GB for Linux, chosen on the bar; None where the person leaves.
    pub fn space(&self, view: &View, start: u32) -> Option<u32> {
        let mut term = self.term()?;
        term.live(None);
        term.blank();
        term.line(vec![s("Space for Linux", TITLE)]);
        if term.can_choose() {
            return term.choose_split(view, start);
        }
        // No colours to draw the bar with: asked in words.
        let room = term.room().unwrap_or(79);
        term.drawn(&split_bar::there(view, room));
        term.ask(vec![s(format!("GB, {} to {}: ", view.least, view.most), FG)], false)?.trim().parse().ok()
    }

    /// The terminal lent to `with`, such as the guided way into DFU mode.
    pub fn lend<T>(&self, with: impl FnOnce(Term) -> (T, Term)) -> Option<T> {
        let mut term = self.term()?;
        term.live(None);
        let (result, back) = with(std::mem::replace(&mut *term, Term::beside()));
        *term = back;
        Some(result)
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // The ticker may hold the terminal a moment longer than this.
        if let Some(mut term) = self.term() {
            term.live(None);
            term.leave();
        }
    }
}

fn lock(term: &Mutex<Term>) -> MutexGuard<'_, Term> {
    term.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rows with their hints in one column.
fn columns(rows: &[(String, String)]) -> Vec<Vec<Span>> {
    let width = rows.iter().map(|(name, _)| term::text_width(name)).max().unwrap_or(0);
    rows.iter()
        .map(|(name, hint)| match hint.is_empty() {
            true => vec![s(name.clone(), FG)],
            false => vec![s(name.clone(), FG), s(format!("{}   {hint}", " ".repeat(width - term::text_width(name))), MUTED)],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hints_stand_in_one_column() {
        let rows = columns(&[("Ramdisk (recommended)".into(), "DFU".into()), ("Dopamine".into(), "Apple ID, app".into()), ("palera1n".into(), String::new())]);
        let texts: Vec<String> = rows.iter().map(|r| r.iter().map(|(t, _)| t.as_str()).collect()).collect();
        assert_eq!(texts, ["Ramdisk (recommended)   DFU", "Dopamine                Apple ID, app", "palera1n"]);
    }

    /// The screens as they are drawn, to look at in a terminal: `cargo test
    /// -p orchard-cli the_screens -- --ignored --nocapture`.
    #[test]
    #[ignore = "draws on the terminal and waits for keys"]
    fn the_screens() {
        let ui = Ui::on(Term::beside(), false);
        let row = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        ui.choose("Which device?", &[row("iPhone 6s", "iOS 15.3.1"), row("iPad Air 2", "Linux")]);
        ui.choose("Access method", &[row("Ramdisk (recommended)", "DFU"), row("palera1n", "DFU"), row("Dopamine", "Apple ID, app")]);
        for percent in 0..20 {
            ui.percent("Downloading", percent * 5);
            std::thread::sleep(Duration::from_millis(50));
        }
        ui.now("Starting");
        std::thread::sleep(Duration::from_millis(800));
        let view = View { total: 32, os: "iOS".into(), os_now: 28, os_used: 22, name: "Linux".into(), least: 1, most: 9, after: vec![("omarchy-a".into(), 4, "ext4".into())], titled: true };
        ui.space(&view, 4);
        ui.agrees("Erase the installed Linux?", "omarchy-a (4 GB)", "Erase it");
        for percent in 0..=60 {
            ui.percent("Resizing iOS", percent);
            std::thread::sleep(Duration::from_millis(30));
        }
        std::thread::sleep(Duration::from_millis(1500));
        ui.done("iOS 23 GB · Linux 9 GB");
    }

    #[test]
    fn a_script_is_asked_nothing() {
        let ui = Ui { term: None, json: true, ended: Default::default() };
        assert!(!ui.asks() && ui.choose("Which device?", &[("iPhone".into(), String::new())]).is_none() && !ui.agrees("Erase?", "", "Yes"));
    }
}
