//! The terminal as the T mockups draw it (installer-app.pen, section T):
//! Tokyo Night colors, whole warning and error rows in their color, a live
//! line with a spinner while something runs, and the progress gradient. The
//! runtime's own messages go to the log file, not between these lines.
//! Without a terminal (an agent, a pipe) lines are plain and nothing is live.
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A question is waiting for its line (Ctrl-C then quits at once).
pub static ASKING: AtomicBool = AtomicBool::new(false);
/// The terminal's fd, for the Ctrl-C handler.
pub static TTY_FD: AtomicI32 = AtomicI32::new(2);
static mut ORIGINAL: Option<libc::termios> = None;
/// The cursor is hidden: it shows only where something is typed.
static HIDDEN: AtomicBool = AtomicBool::new(false);
const HIDE: &str = "\x1b[?25l";
const SHOW: &str = "\x1b[?25h";

/// A signal that ends orchard while no command handles it itself: the
/// terminal is put back first.
extern "C" fn end_by_signal(signal: libc::c_int) {
    restore_on_signal();
    // SAFETY: signal and raise are async-signal-safe.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// Puts [`end_by_signal`] where a signal would end orchard at once.
fn show_after_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: reads the signal's handler, and replaces only the default.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_DFL {
                libc::signal(signal, end_by_signal as *const () as libc::sighandler_t);
            }
        }
    }
}

/// What is drawn goes to the terminal in one write, once it is whole: a
/// screen never shows a row that is half there.
fn whole(out: impl Write + Send + 'static) -> Box<dyn Write + Send> {
    Box::new(std::io::BufWriter::with_capacity(1 << 16, out))
}

/// Puts the terminal back as it was at the start (from the signal handler).
pub fn restore_on_signal() {
    // SAFETY: ORIGINAL is written once in Term::new before the handler is
    // installed; tcsetattr and write are async-signal-safe.
    unsafe {
        if HIDDEN.swap(false, Ordering::SeqCst) {
            libc::write(TTY_FD.load(Ordering::SeqCst), SHOW.as_ptr().cast(), SHOW.len());
        }
        if let Some(t) = *std::ptr::addr_of!(ORIGINAL) {
            libc::tcsetattr(0, libc::TCSANOW, &t);
        }
    }
}

pub const FG: u32 = 0xc0caf5;
pub const TITLE: u32 = 0xe6e9fa;
pub const SUB: u32 = 0xa9b1d6;
pub const MUTED: u32 = 0x565f89;
pub const BLUE: u32 = 0x7aa2f7;
pub const GREEN: u32 = 0x9ece6a;
pub const YELLOW: u32 = 0xe0af68;
pub const RED: u32 = 0xf7768e;
pub const VIOLET: u32 = 0xbb9af7;
pub const TRACK: u32 = 0x3b4261;

/// A piece of a line in one color.
pub type Span = (String, u32);

pub fn s(text: impl Into<String>, color: u32) -> Span {
    (text.into(), color)
}

/// TEXT in the progress bar's blue-to-violet gradient, one shade per character.
pub fn gradient(text: &str) -> Vec<Span> {
    let n = text.chars().count().max(2) - 1;
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let mix = |a: u32, b: u32| (a as f32 + (b as f32 - a as f32) * i as f32 / n as f32).round() as u32;
            (ch.to_string(), (mix(0x7a, 0xbb) << 16) | (mix(0xa2, 0x9a) << 8) | 0xf7)
        })
        .collect()
}

/// A bar of WIDTH cells, FILLED of them in the gradient.
pub fn bar(filled: usize, width: usize) -> Vec<Span> {
    let mut out = gradient(&"█".repeat(filled.max(1)));
    out.truncate(filled);
    out.push(s("░".repeat(width - filled.min(width)), TRACK));
    out
}

/// The columns TEXT takes on a terminal (not its bytes or characters).
pub fn text_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// The columns a line of spans takes.
pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|(text, _)| text_width(text)).sum()
}

/// Where a line's next rows start when it is wrapped: under its own indent,
/// and after its mark where it starts with one ("✓ ", "! ", "  1  ": a
/// first span of at most two characters besides its spaces).
pub fn hang_of(spans: &[Span]) -> usize {
    let Some((first, _)) = spans.first() else { return 0 };
    if spans.len() > 1 && first.trim().chars().count() <= 2 {
        return text_width(first);
    }
    first.chars().take_while(|c| *c == ' ').count()
}

/// SPANS in rows of at most ROOM columns: broken at a space (after a `/`
/// where a word alone is longer than a row, else anywhere), the next rows
/// HANG columns in. The spaces a row is broken at go; the line's own indent
/// and what it ends with stay. A line that fits is returned as it is.
pub fn wrap_spans(spans: &[Span], room: usize, hang: usize) -> Vec<Vec<Span>> {
    if spans_width(spans) <= room {
        return vec![spans.to_vec()];
    }
    let room = room.max(1);
    // An indent that would leave less than half the row is no indent.
    let hang = if hang * 2 > room { 0 } else { hang };
    let cells: Vec<(char, u32)> = spans.iter().flat_map(|(text, color)| text.chars().map(move |ch| (ch, *color))).collect();
    let wide = |ch: char| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
    let row = |cells: &[(char, u32)], indent: usize| {
        let mut out: Vec<Span> = Vec::new();
        if indent > 0 {
            out.push((" ".repeat(indent), cells.first().map_or(FG, |c| c.1)));
        }
        for (ch, color) in cells {
            match out.last_mut() {
                Some((text, last)) if last == color => text.push(*ch),
                _ => out.push((ch.to_string(), *color)),
            }
        }
        out
    };
    let mut rows = Vec::new();
    let mut at = 0;
    while at < cells.len() {
        let indent = if rows.is_empty() { 0 } else { hang };
        let avail = room.saturating_sub(indent).max(1);
        // As far as the row goes.
        let (mut end, mut used) = (at, 0);
        while end < cells.len() && used + wide(cells[end].0) <= avail {
            used += wide(cells[end].0);
            end += 1;
        }
        if end == cells.len() {
            rows.push(row(&cells[at..], indent));
            break;
        }
        // The row's words start after its own indent: no break inside it.
        let words = at + cells[at..end].iter().take_while(|c| c.0 == ' ').count();
        let space = (words + 1..=end).rev().find(|&i| cells[i].0 == ' ');
        let slash = (words + 1..end).rev().find(|&i| cells[i - 1].0 == '/');
        let cut = space.or(slash).unwrap_or(end).max(at + 1);
        let mut kept = cut;
        while kept > at && cells[kept - 1].0 == ' ' {
            kept -= 1;
        }
        rows.push(row(&cells[at..kept], indent));
        at = cut;
        while at < cells.len() && cells[at].0 == ' ' {
            at += 1;
        }
        // Only spaces were left: they are the line's end (a question's).
        if at == cells.len() {
            if let Some((text, _)) = rows.last_mut().and_then(|row: &mut Vec<Span>| row.last_mut()) {
                text.push(' ');
            }
            break;
        }
    }
    rows
}

/// A line as it goes on a terminal with ROOM columns: wrapped under its own
/// indent ([`hang_of`]); as it is where the width isn't known.
pub fn fit_line(spans: &[Span], room: Option<usize>) -> Vec<Vec<Span>> {
    match room {
        Some(room) => wrap_spans(spans, room, hang_of(spans)),
        None => vec![spans.to_vec()],
    }
}

/// The live line in ROOM columns: it is drawn again in place, so it never
/// wraps. What doesn't fit goes from its end (the notes after its words),
/// then its words are cut with "…"; ELAPSED (the time after it) stays until
/// there is no room for anything else.
pub fn fit_live(mut spans: Vec<Span>, elapsed: Option<Span>, room: Option<usize>) -> Vec<Span> {
    let Some(room) = room else {
        spans.extend(elapsed);
        return spans;
    };
    let time = elapsed.as_ref().map_or(0, |(text, _)| text_width(text));
    let (avail, elapsed) = if room >= time + 12 { (room - time, elapsed) } else { (room, None) };
    while spans.len() > 1 && spans_width(&spans) > avail {
        spans.pop();
    }
    // What is left may end in the spaces before what went.
    if let Some((text, _)) = spans.last_mut() {
        let trimmed = text.trim_end().len();
        text.truncate(trimmed);
    }
    if spans_width(&spans) > avail {
        if let Some((text, _)) = spans.first_mut() {
            *text = cut_end(text, avail);
        }
    }
    spans.extend(elapsed);
    spans
}

/// `text` in at most `max` columns, cut at the end with "…".
pub fn cut_end(text: &str, max: usize) -> String {
    if text_width(text) <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 1;
    for ch in text.chars() {
        used += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used > max {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// A row of a list of choices, the mark before it, in ROOM columns: a row
/// of two columns that doesn't fit puts the second under the first.
pub fn pick_rows(row: &[Span], marked: bool, room: Option<usize>) -> Vec<Vec<Span>> {
    let mark = match marked {
        true => s("  ❯ ", BLUE),
        false => s("    ", MUTED),
    };
    // The row under the mark reads as the title does.
    let shade = |(text, color): &Span| match (marked, *color) {
        (true, FG) => (text.clone(), TITLE),
        (false, FG) => (text.clone(), SUB),
        _ => (text.clone(), *color),
    };
    let mut all = vec![mark.clone()];
    all.extend(row.iter().map(shade));
    let Some(room) = room else { return vec![all] };
    if spans_width(&all) <= room || row.len() < 2 {
        return wrap_spans(&all, room, 4);
    }
    let (first, color) = shade(&row[0]);
    let mut rows = wrap_spans(&[mark, (first.trim_end().to_owned(), color)], room, 4);
    let mut second = vec![s("      ", MUTED)];
    second.extend(row[1..].iter().map(shade));
    rows.extend(wrap_spans(&second, room, 6));
    rows
}

/// The fewest columns anything is laid out for: a narrower terminal wraps.
const NARROWEST: usize = 20;

/// The columns left free for what is typed after a question.
const ANSWER_ROOM: usize = 6;

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Whether a person is at the run: stdin and stderr are a terminal (what
/// `Term::new` takes as its `tty`).
pub fn interactive() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stderr()) && std::io::IsTerminal::is_terminal(&std::io::stdin())
}

pub struct Term {
    /// The terminal, kept aside before stderr went to the log.
    out: Box<dyn Write + Send>,
    /// Its fd, for its size.
    fd: i32,
    /// A width given instead of the terminal's own (tests): None is unknown.
    fixed: Option<Option<usize>>,
    pub tty: bool,
    color: bool,
    live: Option<(Vec<Span>, Instant)>,
    /// This terminal's cursor is hidden ([`HIDDEN`]).
    hidden: bool,
    /// What is shown also goes into the run log.
    log: bool,
    /// Where the log goes (--log, else the cache's logs/<date>-<time>-cli.log).
    pub log_path: Option<std::path::PathBuf>,
    raw: Option<libc::termios>,
    /// Rows of the block being printed (see `begin_block`).
    counting: Option<usize>,
    /// Rows of the last block, while nothing was printed after it.
    block: Option<usize>,
    /// What prints now goes over a block taken back ([`Term::take_block`]).
    over: bool,
    /// The question being typed into while the run goes on (see
    /// `open_prompt`): lines print above it, and it is drawn again below.
    prompt: Option<Prompt>,
    /// The question asked is answered with a secret shown as typed.
    private: bool,
    /// The columns each row of the last draw takes ([`Term::high`]).
    widths: Vec<usize>,
    input: Input,
}

/// Where the keys come from: the terminal, or bytes that are given (tests).
/// A copy reads the same keys, so they are waited for without the terminal
/// being held.
#[derive(Clone, Default)]
pub struct Input(Option<Arc<Mutex<Given>>>);

#[derive(Default)]
struct Given {
    bytes: std::collections::VecDeque<u8>,
    gone: bool,
}

impl Input {
    /// Keys that are given with [`Input::give`].
    #[cfg(test)]
    pub fn given() -> Input {
        Input(Some(Default::default()))
    }

    #[cfg(test)]
    pub fn give(&self, bytes: &[u8]) {
        self.0.as_ref().expect("given").lock().unwrap().bytes.extend(bytes);
    }

    /// The terminal goes away once what was given is read.
    #[cfg(test)]
    pub fn end(&self) {
        self.0.as_ref().expect("given").lock().unwrap().gone = true;
    }

    /// Whether nothing that was given is left to read.
    #[cfg(test)]
    pub fn read(&self) -> bool {
        self.0.as_ref().expect("given").lock().unwrap().bytes.is_empty()
    }

    /// Forgets what was typed and not read yet ([`forget_typed`]).
    pub fn forget(&self) {
        match &self.0 {
            Some(given) => given.lock().unwrap_or_else(|e| e.into_inner()).bytes.clear(),
            None => forget_typed(),
        }
    }

    /// A byte typed within WAIT, in key mode ([`Term::keys`]).
    pub fn typed(&self, wait: Duration) -> Typed {
        if let Some(given) = &self.0 {
            let mut given = given.lock().unwrap_or_else(|e| e.into_inner());
            return match given.bytes.pop_front() {
                Some(byte) => Typed::Byte(byte),
                None if given.gone => Typed::Gone,
                None => {
                    drop(given);
                    std::thread::sleep(wait.min(Duration::from_millis(1)));
                    Typed::Nothing
                }
            };
        }
        let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: poll on stdin with one descriptor.
        match unsafe { libc::poll(&mut fd, 1, wait.as_millis().min(i32::MAX as u128) as i32) } {
            1.. => terminal_byte().map_or(Typed::Gone, Typed::Byte),
            _ => Typed::Nothing,
        }
    }
}

impl Term {
    /// Takes over stderr: the runtime's messages go to LOG (or are dropped),
    /// this writes to the terminal it had.
    pub fn new(log: Option<&std::path::Path>) -> Term {
        let tty = interactive();
        let color = tty && std::env::var_os("NO_COLOR").is_none();
        // SAFETY: duplicates fd 2 for our own use, then points fd 2 at the log.
        let out = unsafe { File::from_raw_fd(libc::dup(2)) };
        // Without --log, as the app: the cache's logs/<date>-<time>-cli.log.
        let log_path = log.map(|p| p.to_owned()).or_else(|| orchard_cache::runlog::default_path("cli"));
        // The file is the run log: stderr goes into it as orchard's lines,
        // next to the tools' output. Without one, stderr is dropped.
        let log_path = log_path.and_then(|p| orchard_cache::runlog::start_at(&p, &super::run_title()).map(|p| p.to_owned()));
        if log_path.is_some() {
            orchard_runtime::session_log::computer();
        }
        if !orchard_cache::runlog::capture_stderr(false) {
            if let Ok(null) = File::options().write(true).open("/dev/null") {
                use std::os::fd::AsRawFd;
                unsafe {
                    libc::dup2(null.as_raw_fd(), 2);
                }
            }
        }
        let log_file = log_path.is_some();
        let fd = {
            use std::os::fd::AsRawFd;
            out.as_raw_fd()
        };
        TTY_FD.store(fd, Ordering::SeqCst);
        if tty {
            // SAFETY: once, before any signal handler reads it.
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut t) == 0 {
                    *std::ptr::addr_of_mut!(ORIGINAL) = Some(t);
                }
            }
        }
        Term { hidden: false, out: whole(out), fd, fixed: None, tty, color, live: None, log: log_file, log_path, raw: None, counting: None, block: None, over: false, prompt: None, private: false, widths: Vec::new(), input: Input::default() }
    }

    /// The terminal as it is, for a command that prints its own lines and
    /// only needs a chooser drawn: stderr stays where it is, nothing is logged.
    pub fn beside() -> Term {
        let tty = interactive();
        let color = tty && std::env::var_os("NO_COLOR").is_none();
        Term { hidden: false, out: whole(std::io::stderr()), fd: 2, fixed: None, tty, color, live: None, log: false, log_path: None, raw: None, counting: None, block: None, over: false, prompt: None, private: false, widths: Vec::new(), input: Input::default() }
    }

    /// A terminal that writes to OUT, plain, as a terminal (tests). Its
    /// width is unknown: nothing is wrapped or cut.
    #[cfg(test)]
    pub fn to(out: Box<dyn Write + Send>) -> Term {
        Term::wide(out, None)
    }

    /// As [`Term::to`], COLUMNS wide.
    #[cfg(test)]
    pub fn wide(out: Box<dyn Write + Send>, columns: Option<usize>) -> Term {
        Term { hidden: false, out, fd: -1, fixed: Some(columns), tty: true, color: false, live: None, log: false, log_path: None, raw: None, counting: None, block: None, over: false, prompt: None, private: false, widths: Vec::new(), input: Input::default() }
    }

    fn paint(&self, spans: &[Span]) -> String {
        let mut line = String::new();
        for (text, rgb) in spans {
            if self.color {
                line.push_str(&format!("\x1b[38;2;{};{};{}m{text}", rgb >> 16, (rgb >> 8) & 0xff, rgb & 0xff));
            } else {
                line.push_str(text);
            }
        }
        if self.color {
            line.push_str("\x1b[0m");
        }
        line
    }

    /// Hides the cursor, or shows it where something is typed.
    fn cursor(&mut self, show: bool) {
        if !self.tty || self.fd < 0 || self.hidden != show {
            return;
        }
        if !show {
            show_after_signals();
        }
        self.hidden = !show;
        HIDDEN.store(!show, Ordering::SeqCst);
        let _ = write!(self.out, "{}", if show { SHOW } else { HIDE });
    }

    /// The rows the last ROWS drawn stand on now: a window made narrower
    /// since breaks each one that no longer fits, so it takes more. (xterm
    /// cuts them off instead.)
    fn high(&self, rows: usize) -> usize {
        let Some(columns) = self.columns().filter(|&columns| columns > 0 && std::env::var_os("XTERM_VERSION").is_none()) else { return rows };
        let last = &self.widths[self.widths.len().saturating_sub(rows)..];
        rows - last.len() + last.iter().map(|width| width.div_ceil(columns).max(1)).sum::<usize>()
    }

    /// Draws ROWS over the last DRAWN ones, each in its place: nothing is
    /// cleared before the new text is there, so nothing flickers.
    fn redraw(&mut self, drawn: usize, rows: &[String]) {
        let up = self.high(drawn);
        if up > 0 {
            let _ = write!(self.out, "\x1b[{up}A");
        }
        self.widths = rows.iter().map(|row| console::measure_text_width(row)).collect();
        for row in rows {
            let _ = writeln!(self.out, "\r{row}\x1b[K");
        }
        let _ = write!(self.out, "\x1b[J");
        let _ = self.out.flush();
    }

    /// Draws ROWS over the last DRAWN ones ([`super::prompts`]), without a cursor.
    pub fn draw(&mut self, drawn: usize, rows: &[String]) {
        self.cursor(false);
        self.redraw(drawn, rows);
    }

    /// Where this terminal's keys come from.
    pub fn input(&self) -> Input {
        self.input.clone()
    }

    /// As [`Term::wide`], with the keys that are given to what is returned
    /// with it.
    #[cfg(test)]
    pub fn given(out: Box<dyn Write + Send>, columns: Option<usize>) -> (Term, Input) {
        let (mut term, input) = (Term::wide(out, columns), Input::given());
        term.input = input.clone();
        (term, input)
    }

    /// Shows the terminal's own cursor in COLUMN (from 1), UP rows above the
    /// line under what was drawn, where it stays until [`Term::unpoint`].
    pub fn point(&mut self, up: usize, column: usize) {
        let _ = write!(self.out, "\x1b[{up}A\x1b[{column}G");
        self.cursor(true);
        let _ = self.out.flush();
    }

    /// Hides the cursor again, back on the line under what was drawn.
    pub fn unpoint(&mut self, up: usize) {
        self.cursor(false);
        let up = self.high(up);
        let _ = write!(self.out, "\x1b[{up}B\r");
        let _ = self.out.flush();
    }

    /// Whether Ctrl-C ends the run by its signal (as ever), or is a key of
    /// the question that is open.
    pub fn signals(&mut self, on: bool) {
        if !self.tty || self.raw.is_none() {
            return;
        }
        // SAFETY: termios on stdin; `keys(false)` puts back what was there.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) == 0 {
                match on {
                    true => t.c_lflag |= libc::ISIG,
                    false => t.c_lflag &= !libc::ISIG,
                }
                libc::tcsetattr(0, libc::TCSANOW, &t);
            }
        }
    }

    /// Whether this terminal shows colours.
    pub fn coloured(&self) -> bool {
        self.color
    }

    fn clear_live(&mut self) {
        if self.tty && self.live.is_some() && self.prompt.is_none() {
            let _ = write!(self.out, "\r\x1b[2K");
        }
    }

    /// A permanent line. On a terminal it is wrapped here, under its own
    /// indent, so the terminal never breaks it mid-word ([`fit_line`]).
    pub fn line(&mut self, spans: Vec<Span>) {
        let rows = fit_line(&spans, self.room());
        match self.counting {
            Some(counted) => self.counting = Some(counted + rows.len()),
            None => self.block = None,
        }
        self.clear_live();
        for row in &rows {
            let text = self.paint(row);
            match &self.prompt {
                // Above the question, which is drawn again below it as it was.
                Some(prompt) if self.tty => prompt.above(&mut self.out, &text),
                // Over the block that was there: what was longer goes.
                _ if self.over => {
                    let _ = writeln!(self.out, "\r{text}\x1b[K");
                }
                _ => {
                    let _ = writeln!(self.out, "{text}");
                }
            }
        }
        if self.log {
            let plain: String = spans.iter().map(|(t, _)| t.as_str()).collect();
            orchard_cache::runlog::line("shown", &plain);
        }
        self.draw_live();
        // A block goes out whole, at its end.
        if self.counting.is_none() {
            let _ = self.out.flush();
        }
    }

    /// Takes the last block back when it is still the last thing printed,
    /// so the next one, printed right after, is drawn over it (true).
    pub fn take_block(&mut self) -> bool {
        match self.block.take() {
            Some(rows) if self.tty && rows > 0 => {
                self.clear_live();
                let _ = write!(self.out, "\x1b[{rows}A\r");
                self.over = true;
                true
            }
            _ => false,
        }
    }

    /// Starts a block; whatever prints after `end_block` leaves it standing.
    pub fn begin_block(&mut self) {
        self.cursor(false);
        self.counting = Some(0);
    }

    pub fn end_block(&mut self) {
        self.block = self.counting.take();
        if std::mem::take(&mut self.over) {
            self.clear_live();
            let _ = write!(self.out, "\x1b[J");
            self.draw_live();
        }
        let _ = self.out.flush();
    }

    /// The terminal's width now (asked each time, so a resized window is
    /// followed): COLUMNS where the person set it, else the terminal's own.
    /// None without a terminal or where neither says.
    fn columns(&self) -> Option<usize> {
        if !self.tty {
            return None;
        }
        if let Some(fixed) = self.fixed {
            return fixed;
        }
        if let Some(columns) = std::env::var("COLUMNS").ok().and_then(|c| c.trim().parse::<usize>().ok()).filter(|&c| c > 0) {
            return Some(columns);
        }
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: asks the terminal for its size into a struct this owns.
        match unsafe { libc::ioctl(self.fd, libc::TIOCGWINSZ, &mut size) } {
            0 if size.ws_col > 0 => Some(usize::from(size.ws_col)),
            _ => None,
        }
    }

    /// The columns a line may take: the terminal's width without its last
    /// column (some terminals wrap on it). None where the width isn't
    /// known (no terminal, a pipe): nothing is wrapped or cut then.
    pub fn room(&self) -> Option<usize> {
        self.columns().map(|columns| columns.saturating_sub(1).max(NARROWEST))
    }

    /// The columns the live line's own words may take: [`Term::room`]
    /// without the spinner before them and the time after them.
    pub fn live_room(&self) -> Option<usize> {
        self.room().map(|room| room.saturating_sub(SPINNER + ELAPSED))
    }

    /// A question as it is asked in the terminal's width: the rows that go
    /// above (permanent), and the row what is typed follows.
    fn question(&self, prompt: &[Span]) -> (Vec<Vec<Span>>, Vec<Span>) {
        let mut rows = match self.room() {
            Some(room) => wrap_spans(prompt, room.saturating_sub(ANSWER_ROOM).max(NARROWEST), hang_of(prompt)),
            None => vec![prompt.to_vec()],
        };
        let last = rows.pop().unwrap_or_default();
        (rows, last)
    }

    pub fn blank(&mut self) {
        self.line(vec![]);
    }

    /// The live line (a spinner turns in front of it); None ends it.
    pub fn live(&mut self, spans: Option<Vec<Span>>) {
        if spans.is_none() {
            self.clear_live();
        }
        let started = self.live.as_ref().map(|(_, t)| *t).unwrap_or_else(Instant::now);
        self.live = spans.map(|sp| (sp, started));
        self.draw_live();
        let _ = self.out.flush();
    }

    pub fn live_restart(&mut self, spans: Vec<Span>) {
        self.live = Some((spans, Instant::now()));
        self.draw_live();
    }

    /// Seconds the live line has been showing.
    pub fn live_secs(&self) -> u64 {
        self.live.as_ref().map(|(_, t)| t.elapsed().as_secs()).unwrap_or(0)
    }

    pub fn tick(&mut self) {
        self.draw_live();
    }

    fn draw_live(&mut self) {
        if !self.tty || self.prompt.is_some() {
            return;
        }
        if let Some((spans, started)) = &self.live {
            let frame = FRAMES[(started.elapsed().as_millis() / 100) as usize % FRAMES.len()];
            let mut all = vec![s(format!("{frame} "), VIOLET)];
            let secs = started.elapsed().as_secs();
            let elapsed = (secs >= 3).then(|| s(format!("  {}:{:02}", secs / 60, secs % 60), MUTED));
            // Drawn again in place: a wrapped one would stay behind.
            all.extend(fit_live(spans.clone(), elapsed, self.room().map(|room| room.saturating_sub(SPINNER))));
            let text = self.paint(&all);
            self.cursor(false);
            // Over the one that is there.
            let _ = write!(self.out, "\r{text}\x1b[K");
            if self.counting.is_none() {
                let _ = self.out.flush();
            }
        }
    }

    /// Asks for a line, read key by key as the account's questions are:
    /// Backspace and Ctrl-U edit it, and the Esc key, arrow keys and other
    /// control keys are never part of it (a plain line read kept them, so a
    /// stray Esc made "yes" not "yes"). None without a terminal.
    pub fn ask(&mut self, prompt: Vec<Span>, secret: bool) -> Option<String> {
        if !self.tty {
            return None;
        }
        // Key mode off first: the reader puts back the mode it found.
        self.keys(false);
        forget_typed();
        let Some(keys) = KeyReader::start() else {
            return self.ask_line(prompt);
        };
        self.open_prompt(prompt, secret);
        loop {
            match keys.next(std::time::Duration::from_millis(100)) {
                Typed::Byte(byte) if self.prompt_key(byte) => break,
                Typed::Byte(_) => {}
                Typed::Nothing => self.prompt_pause(),
                // The terminal gone: what was typed, as a line read to its end.
                Typed::Gone => break,
            }
        }
        let typed = self.close_prompt(true);
        drop(keys);
        Some(typed)
    }

    /// As [`Term::ask`], shown as it is typed, for an answer that is a
    /// secret all the same (an Apple ID, a code): the run log never has it.
    pub fn ask_private(&mut self, prompt: Vec<Span>) -> Option<String> {
        self.private = true;
        let typed = self.ask(prompt, false);
        self.private = false;
        if let Some(typed) = &typed {
            orchard_cache::runlog::secret(typed);
        }
        typed
    }

    /// A plain line, where the terminal can't give single keys.
    fn ask_line(&mut self, prompt: Vec<Span>) -> Option<String> {
        self.clear_live();
        self.block = None;
        let (above, last) = self.question(&prompt);
        for row in &above {
            let text = self.paint(row);
            let _ = writeln!(self.out, "{text}");
        }
        let text = self.paint(&last);
        self.cursor(true);
        let _ = write!(self.out, "{text}");
        let _ = self.out.flush();
        let mut line = String::new();
        ASKING.store(true, Ordering::SeqCst);
        let read = std::io::stdin().read_line(&mut line);
        ASKING.store(false, Ordering::SeqCst);
        read.ok()?;
        Some(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    /// Opens a question that is typed into key by key (`prompt_key`) while
    /// the run goes on: what prints meanwhile goes above it. SECRET shows a
    /// dot per character.
    pub fn open_prompt(&mut self, prompt: Vec<Span>, secret: bool) {
        self.keys(false);
        self.clear_live();
        self.block = None;
        let live = self.live.take();
        // A long question's first rows stand above the one typed into.
        let (above, last) = self.question(&prompt);
        for row in &above {
            let text = self.paint(row);
            let _ = writeln!(self.out, "{text}");
        }
        let open = Prompt::new(self.paint(&last), prompt.iter().map(|(t, _)| t.as_str()).collect(), secret, self.paint(&[s("•", BLUE)]), live);
        self.cursor(true);
        open.draw(&mut self.out);
        self.prompt = Some(open);
        ASKING.store(true, Ordering::SeqCst);
    }

    /// A key typed into the open question; true when it is answered (Enter).
    pub fn prompt_key(&mut self, byte: u8) -> bool {
        match &mut self.prompt {
            Some(prompt) => prompt.key(byte, &mut self.out),
            None => false,
        }
    }

    /// No key came for a moment: an Esc read last was the Esc key itself,
    /// not the start of an arrow key's sequence.
    pub fn prompt_pause(&mut self) {
        if let Some(prompt) = &mut self.prompt {
            prompt.pause();
        }
    }

    /// Closes the open question: ANSWERED leaves it standing, otherwise it
    /// goes. What was typed.
    pub fn close_prompt(&mut self, answered: bool) -> String {
        ASKING.store(false, Ordering::SeqCst);
        let Some(prompt) = self.prompt.take() else {
            return String::new();
        };
        let _ = if answered { writeln!(self.out) } else { write!(self.out, "\r\x1b[2K") };
        let _ = self.out.flush();
        // A password's, an Apple ID's or a code's answer is hidden in the
        // run log from now on, wherever it shows up again.
        if answered && (prompt.secret || self.private) {
            orchard_cache::runlog::secret(&prompt.typed());
        }
        if self.log && answered {
            orchard_cache::runlog::line("shown", &format!("{}{}", prompt.plain, if prompt.secret { "(hidden)".into() } else { prompt.typed() }));
        }
        // A live line set meanwhile is the newer one.
        if self.live.is_none() {
            self.live = prompt.live.clone();
        }
        self.draw_live();
        prompt.typed()
    }

    /// The terminal bell, once.
    pub fn bell(&mut self) {
        if self.tty {
            let _ = write!(self.out, "\x07");
            let _ = self.out.flush();
        }
    }

    /// Lets the person choose one of ROWS with the arrow keys (or j and k, or
    /// its number) and Enter, starting at SELECTED; None when they leave
    /// (Esc, q) or without a terminal. The rows stay, the chosen one marked.
    pub fn pick(&mut self, rows: &[Vec<Span>], selected: usize, hint: &str) -> Option<usize> {
        self.pick_among(rows, selected, hint, |_| None)
    }

    /// As [`Term::pick`], where a row `why_not` gives a reason for can't be
    /// taken: Enter on it does nothing, and while the mark is on it its
    /// reason stands in the hint's place, on one line.
    pub fn pick_among(&mut self, rows: &[Vec<Span>], selected: usize, hint: &str, why_not: impl Fn(usize) -> Option<String>) -> Option<usize> {
        if !self.tty || rows.is_empty() {
            return None;
        }
        self.keys(false);
        self.clear_live();
        self.block = None;
        let live = self.live.take();
        let saved = cbreak()?;
        forget_typed();
        let mut at = selected.min(rows.len() - 1);
        // The rows on the terminal, the hint's with them: a row that doesn't
        // fit the width takes more than one.
        let mut drawn = 0;
        ASKING.store(true, Ordering::SeqCst);
        self.cursor(false);
        let chosen = loop {
            let room = self.room();
            let mut screen: Vec<String> = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                screen.extend(pick_rows(row, i == at, room).iter().map(|shown| self.paint(shown)));
            }
            let under = why_not(at).map_or_else(|| format!("  {hint}"), |why| format!("  {why}"));
            let under = room.map_or(under.clone(), |room| one_line(&under, room + 1));
            screen.push(self.paint(&[s(under, MUTED)]));
            self.redraw(drawn, &screen);
            drawn = screen.len();
            // Read from the terminal itself: Rust's stdin keeps what follows a
            // byte to itself, and an arrow key is Esc, [ and a letter at once.
            let key = match terminal_byte() {
                None => break None,
                Some(0x1b) if !waiting_byte() => Key::Leave,
                Some(0x1b) => sequence(&mut terminal_byte),
                Some(byte) => key_of(byte),
            };
            match moved(at, rows.len(), key) {
                Move::To(next) => at = next,
                Move::Take(index) if why_not(index).is_none() => break Some(index),
                Move::Take(_) => {}
                Move::Leave => break None,
            }
        };
        ASKING.store(false, Ordering::SeqCst);
        restore(saved);
        // The hint goes; the list stays as it was left.
        let _ = write!(self.out, "\x1b[1A\r\x1b[2K");
        let _ = self.out.flush();
        if self.log {
            for (i, row) in rows.iter().enumerate() {
                let plain: String = row.iter().map(|(t, _)| t.as_str()).collect();
                let mark = if chosen == Some(i) { ">" } else { " " };
                orchard_cache::runlog::line("shown", &format!("  {mark} {plain}"));
            }
        }
        self.live = live;
        chosen
    }

    /// Whether [`Term::choose_split`] can draw here: a terminal with colours.
    pub fn can_choose(&self) -> bool {
        self.tty && self.color
    }

    /// The split's size on a bar, moved with the arrow keys
    /// ([`super::split_bar`]): draws the chooser under what is printed,
    /// again in place after every key, and leaves it as it was taken. The
    /// GB for the system, or None when the person left (or this is no
    /// terminal with colours to draw it on: the caller asks in words then).
    pub fn choose_split(&mut self, view: &super::split_bar::View, start: u32) -> Option<u32> {
        use super::split_bar::{apply, chooser, press, Chosen, Ends, GB};
        if !self.tty || !self.color {
            return None;
        }
        self.keys(false);
        self.clear_live();
        self.block = None;
        let live = self.live.take();
        let saved = cbreak()?;
        forget_typed();
        let mut at = Chosen { bytes: u64::from(start.clamp(view.least, view.most)) * GB, ..Default::default() };
        let mut drawn = 0;
        ASKING.store(true, Ordering::SeqCst);
        self.cursor(false);
        let ended = loop {
            let room = self.room().unwrap_or(79);
            let lines = chooser(view, at.gb(), &at.typed, at.note.as_deref(), room);
            let screen: Vec<String> = lines.into_iter().map(|line| line.painted).collect();
            self.redraw(drawn, &screen);
            drawn = screen.len();
            let Some(first) = terminal_byte() else { break Ends::Left };
            let key = press(first, &mut || if waiting_byte() { terminal_byte() } else { None });
            let (next, ends) = apply(view, &at, key);
            at = next;
            if let Some(ends) = ends {
                break ends;
            }
        };
        // What was chosen stays; the message's line and the keys go.
        let room = self.room().unwrap_or(79);
        let last = chooser(view, at.gb(), "", None, room);
        let keep = last.len() - 2;
        let screen: Vec<String> = last[..keep].iter().map(|line| line.painted.clone()).collect();
        self.redraw(drawn, &screen);
        ASKING.store(false, Ordering::SeqCst);
        restore(saved);
        if self.log {
            for line in &last[..keep] {
                orchard_cache::runlog::line("shown", &line.plain);
            }
        }
        self.live = live;
        match ended {
            Ends::Taken(_) => Some(at.gb()),
            Ends::Left => None,
        }
    }

    /// Lines drawn elsewhere (the storage's bar and its parts), printed as
    /// they are: on a terminal without colours, and in the log, their plain text.
    pub fn drawn(&mut self, lines: &[super::split_bar::Line]) {
        self.clear_live();
        self.block = None;
        for line in lines {
            let _ = writeln!(self.out, "{}", if self.color { &line.painted } else { &line.plain });
            if self.log {
                orchard_cache::runlog::line("shown", &line.plain);
            }
        }
        self.draw_live();
        let _ = self.out.flush();
    }

    /// Single keys without Enter (while waiting for DFU mode), or back to lines.
    pub fn keys(&mut self, on: bool) {
        if !self.tty {
            return;
        }
        match (on, self.raw.is_some()) {
            (true, false) => {
                // SAFETY: termios on stdin, restored by keys(false) or drop.
                unsafe {
                    let mut t: libc::termios = std::mem::zeroed();
                    if libc::tcgetattr(0, &mut t) == 0 {
                        let saved = t;
                        t.c_lflag &= !(libc::ICANON | libc::ECHO);
                        t.c_cc[libc::VMIN] = 0;
                        t.c_cc[libc::VTIME] = 0;
                        // What was typed before it is no answer to it.
                        libc::tcsetattr(0, libc::TCSAFLUSH, &t);
                        self.raw = Some(saved);
                    }
                }
            }
            (false, true) => restore(self.raw.take().unwrap()),
            _ => {}
        }
    }

    /// A key pressed since the last call, in key mode.
    pub fn key(&mut self) -> Option<char> {
        self.raw?;
        // From the terminal itself: Rust's stdin would keep the keys after
        // this one to itself, out of forget_typed's reach.
        terminal_byte().map(char::from)
    }
}

/// A key of the list of choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Enter,
    /// The row with this number, from 1.
    Number(usize),
    Leave,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
enum Move {
    To(usize),
    Take(usize),
    Leave,
}

fn key_of(byte: u8) -> Key {
    match byte {
        b'\r' | b'\n' => Key::Enter,
        b'k' | b'K' | 0x10 => Key::Up,
        b'j' | b'J' | 0x0e => Key::Down,
        b'1'..=b'9' => Key::Number(usize::from(byte - b'0')),
        b'q' | b'Q' | 0x04 => Key::Leave,
        _ => Key::Other,
    }
}

/// The key of a sequence after its Esc, read to its end: a key with a
/// modifier or a number in it (Shift and an arrow, Page Up) is more bytes,
/// and a digit of it is not the number of a row.
fn sequence(next: &mut dyn FnMut() -> Option<u8>) -> Key {
    let last = match next() {
        Some(b'O') => next(),
        Some(b'[') => {
            let first = next();
            let mut byte = first;
            while !matches!(byte, Some(0x40..=0x7e) | None) {
                byte = next();
            }
            first
        }
        _ => None,
    };
    match last {
        Some(b'A') => Key::Up,
        Some(b'B') => Key::Down,
        _ => Key::Other,
    }
}

/// Where a key takes the mark from row AT of COUNT; the ends don't wrap.
fn moved(at: usize, count: usize, key: Key) -> Move {
    match key {
        Key::Up => Move::To(at.saturating_sub(1)),
        Key::Down => Move::To((at + 1).min(count - 1)),
        Key::Enter => Move::Take(at),
        Key::Number(n) if n <= count => Move::Take(n - 1),
        Key::Number(_) | Key::Other => Move::To(at),
        Key::Leave => Move::Leave,
    }
}

/// Forgets what was typed before a question showed: a key pressed earlier
/// must never answer it (an Enter too many in recovery mode chose a split
/// three minutes later). Nothing without a terminal: a pipe keeps its lines.
pub fn forget_typed() {
    forget_typed_at(0);
}

fn forget_typed_at(terminal: i32) {
    // SAFETY: drops the input waiting there; fails harmlessly on a pipe.
    unsafe {
        libc::tcflush(terminal, libc::TCIFLUSH);
    }
}

/// The next byte typed, waited for; None when the terminal is gone.
fn terminal_byte() -> Option<u8> {
    let mut byte = 0u8;
    loop {
        // SAFETY: reads one byte from stdin into a byte this function owns.
        match unsafe { libc::read(0, std::ptr::addr_of_mut!(byte).cast(), 1) } {
            1 => return Some(byte),
            0 => return None,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
}

/// Whether more input follows at once: the rest of a key's sequence.
fn waiting_byte() -> bool {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: poll on stdin with one descriptor.
    unsafe { libc::poll(&mut fd, 1, 50) > 0 }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Term {
    /// Leaves the terminal as it was found: no question, no live line, and
    /// its cursor. What is drawn after it takes it over again.
    pub fn leave(&mut self) {
        self.close_prompt(false);
        self.keys(false);
        self.clear_live();
        self.cursor(true);
        let _ = self.out.flush();
    }
}

/// Keys one at a time without echo (signals still on); the old settings back.
fn cbreak() -> Option<libc::termios> {
    // SAFETY: termios on stdin.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut t) != 0 {
            return None;
        }
        let saved = t;
        t.c_lflag &= !(libc::ICANON | libc::ECHO);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        libc::tcsetattr(0, libc::TCSANOW, &t);
        Some(saved)
    }
}

fn restore(t: libc::termios) {
    // SAFETY: puts back what tcgetattr gave.
    unsafe {
        libc::tcsetattr(0, libc::TCSANOW, &t);
    }
}

/// The columns the live line's spinner takes, and those kept for the time
/// after it ("  12:34").
const SPINNER: usize = 2;
const ELAPSED: usize = 8;

/// `text` on one line of a terminal `columns` wide: cut with … where it
/// would wrap.
fn one_line(text: &str, columns: usize) -> String {
    // The last column stays free: some terminals wrap on it.
    cut_end(text, columns.saturating_sub(1).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_typed_before_a_question_never_answer_it() {
        let (mut master, mut slave) = (0, 0);
        // SAFETY: a terminal of the test's own; both ends are closed below.
        unsafe {
            assert_eq!(libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            let type_in = |keys: &str| assert_eq!(libc::write(master, keys.as_ptr().cast(), keys.len()), keys.len() as isize);
            let waiting = |ms| libc::poll(&mut libc::pollfd { fd: slave, events: libc::POLLIN, revents: 0 }, 1, ms) == 1;
            type_in("\n\n9\n");
            assert!(waiting(2000), "the early keys are there");
            forget_typed_at(slave);
            assert!(!waiting(100), "and are forgotten");
            type_in("3\n");
            assert!(waiting(2000));
            let mut line = [0u8; 16];
            assert_eq!(libc::read(slave, line.as_mut_ptr().cast(), line.len()), 2);
            assert_eq!(&line[..2], b"3\n", "only what is typed after the question counts");
            libc::close(master);
            libc::close(slave);
        }
    }

    /// A window made narrower while a question stands breaks its long rows:
    /// the next draw starts at its first row, with nothing of it left above.
    #[test]
    fn a_narrower_window_leaves_nothing_of_the_last_draw() {
        #[derive(Clone, Default)]
        struct Screen(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Screen {
            fn take(&self) -> String {
                String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
            }
        }
        impl Write for Screen {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let screen = Screen::default();
        let mut term = Term::wide(Box::new(screen.clone()), Some(100));
        let bar = format!("\x1b[38;2;1;2;3m{}\x1b[0m", "x".repeat(96));
        let rows = ["◆  Storage".to_owned(), bar.clone(), bar.clone(), bar, "│".to_owned(), String::new()];
        term.draw(0, &rows);
        screen.take();
        term.draw(rows.len(), &rows);
        assert!(screen.take().starts_with("\x1b[6A"), "as wide as it was");
        term.fixed = Some(Some(78));
        assert_eq!((term.high(6), term.high(3), term.high(0)), (9, 4, 0), "only the last rows, where only they are drawn again");
        term.draw(rows.len(), &["◆  Storage".to_owned()]);
        assert!(screen.take().starts_with("\x1b[9A"), "three rows were broken in two");
        term.draw(1, &rows[..1]);
        assert!(screen.take().starts_with("\x1b[1A"));
    }

    #[test]
    fn a_list_is_drawn_over_itself_in_one_write() {
        #[derive(Clone, Default)]
        struct Writes(Arc<std::sync::Mutex<Vec<String>>>);
        impl Write for Writes {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().push(String::from_utf8_lossy(bytes).into_owned());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let writes = Writes::default();
        let mut term = Term::to(whole(writes.clone()));
        term.redraw(0, &["one".into(), "two".into()]);
        term.redraw(2, &["1".into()]);
        term.live(Some(vec![s("Starting", FG)]));
        term.tick();
        let seen = writes.0.lock().unwrap().clone();
        assert_eq!(seen[..2], ["\rone\x1b[K\n\rtwo\x1b[K\n\x1b[J", "\x1b[2A\r1\x1b[K\n\x1b[J"]);
        // The live line too: never cleared before the next one is there.
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen[2..].iter().all(|line| line.starts_with('\r') && line.ends_with("Starting\x1b[K")), "{seen:?}");
    }

    #[test]
    fn a_reason_stays_on_one_line() {
        assert_eq!(one_line("  Fedora has no 32-bit ARM version.", 80), "  Fedora has no 32-bit ARM version.");
        assert_eq!(one_line("  Fedora has no 32-bit ARM version.", 20), "  Fedora has no 32…");
        assert_eq!(one_line("  Fedora has no 32-bit ARM version.", 20).chars().count(), 19);
    }

    fn texts(rows: &[Vec<Span>]) -> Vec<String> {
        rows.iter().map(|row| row.iter().map(|(text, _)| text.as_str()).collect()).collect()
    }

    #[test]
    fn a_line_wraps_at_spaces_by_its_width_on_the_terminal() {
        // Spans in their colours: broken between words, the colours kept.
        let line = vec![s("✓ ", GREEN), s("The storage is split", FG), s("  iPadOS 65 GB · Debian 63 GB", MUTED)];
        assert_eq!(hang_of(&line), 2);
        assert_eq!(fit_line(&line, None), vec![line.clone()]);
        assert_eq!(fit_line(&line, Some(79)), vec![line.clone()]);
        let rows = fit_line(&line, Some(30));
        assert_eq!(texts(&rows), ["✓ The storage is split  iPadOS", "  65 GB · Debian 63 GB"]);
        assert_eq!(rows[0], vec![s("✓ ", GREEN), s("The storage is split", FG), s("  iPadOS", MUTED)]);
        assert_eq!(rows[1], vec![s("  65 GB · Debian 63 GB", MUTED)]);
        // By columns, not bytes or characters: "·", "✓" and the bars' cells
        // take one each, a wide character two.
        assert_eq!(text_width("✓ · ❯ ✕ ░▒▓█ …"), 14);
        assert_eq!("✓ · ❯ ✕ ░▒▓█ …".len(), 31);
        assert_eq!(text_width("日本語"), 6);
        assert_eq!(texts(&wrap_spans(&[s("  · · · · · · · ·", FG)], 9, 2)), ["  · · · ·", "  · · · ·"]);
        assert_eq!(texts(&wrap_spans(&[s("日本語 日本語", FG)], 7, 0)), ["日本語", "日本語"]);
        // The indent of a line is its own; a mark's is after the mark.
        assert_eq!(hang_of(&[s("  Quit it if starting doesn't work", SUB)]), 2);
        assert_eq!(hang_of(&[s("  1  ", MUTED), s("Connect it", FG)]), 5);
        assert_eq!(hang_of(&[s("A disk file is there already", TITLE)]), 0);
        assert_eq!(hang_of(&[s("  I have a backup. Type ", FG), s("yes", BLUE)]), 2);
        // A word longer than the row: after a `/`, else where the row ends.
        assert_eq!(texts(&wrap_spans(&[s("  see https://example.org/a/long/path", FG)], 20, 2)), ["  see", "  https://", "  example.org/a/", "  long/path"]);
        assert_eq!(texts(&wrap_spans(&[s("abcdefghij", FG)], 4, 0)), ["abcd", "efgh", "ij"]);
        // What a question ends with stays, also where the break falls on it.
        assert_eq!(texts(&wrap_spans(&[s("  Type yes to go on: ", FG)], 12, 2)), ["  Type yes", "  to go on: "]);
        assert_eq!(texts(&wrap_spans(&[s("  Type yes: ", FG)], 11, 2)), ["  Type yes: "]);
        for room in 1..40 {
            for row in wrap_spans(&line, room, hang_of(&line)) {
                assert!(spans_width(&row) <= room.max(2), "{room}: {row:?}");
            }
        }
    }

    #[test]
    fn the_width_is_unknown_without_a_terminal() {
        let mut plain = Term::wide(Box::new(Vec::new()), Some(80));
        assert_eq!((plain.room(), plain.live_room()), (Some(79), Some(69)));
        // A window narrower than anything is laid out for.
        assert_eq!(Term::wide(Box::new(Vec::new()), Some(8)).room(), Some(NARROWEST));
        assert_eq!(Term::to(Box::new(Vec::new())).room(), None);
        // A pipe, an agent: nothing is wrapped, whatever COLUMNS says.
        plain.tty = false;
        assert_eq!((plain.room(), plain.live_room()), (None, None));
    }

    #[test]
    fn the_mark_moves_within_the_list_and_keys_choose() {
        assert_eq!(moved(0, 3, Key::Up), Move::To(0));
        assert_eq!(moved(0, 3, Key::Down), Move::To(1));
        assert_eq!(moved(2, 3, Key::Down), Move::To(2));
        assert_eq!(moved(1, 3, Key::Enter), Move::Take(1));
        assert_eq!(moved(0, 3, key_of(b'3')), Move::Take(2));
        assert_eq!(moved(1, 3, key_of(b'4')), Move::To(1));
        assert_eq!(moved(1, 3, key_of(b'x')), Move::To(1));
        assert_eq!(moved(1, 3, key_of(b'q')), Move::Leave);
        let key = |bytes: &'static [u8]| {
            let mut bytes = bytes.iter().copied();
            let key = sequence(&mut || bytes.next());
            (key, bytes.len())
        };
        assert_eq!(key(b"[A"), (Key::Up, 0));
        assert_eq!(key(b"OB"), (Key::Down, 0));
        // Shift and Up, Page Up: read to the end, and no row 2 or 5.
        assert_eq!(key(b"[1;2A"), (Key::Other, 0));
        assert_eq!(key(b"[5~"), (Key::Other, 0));
        assert_eq!((key_of(b'j'), key_of(b'k'), key_of(b'\r')), (Key::Down, Key::Up, Key::Enter));
    }
}

/// Where a secret line is within a terminal escape sequence.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Escape {
    None,
    /// ESC read.
    Start,
    /// ESC [: parameters until a final byte (0x40-0x7e).
    Csi,
    /// ESC O: one more byte.
    Ss3,
}

impl Escape {
    /// Whether `b` belongs to an escape sequence under way, moving on in it.
    fn consumes(&mut self, b: u8) -> bool {
        let (next, consumed) = match (*self, b) {
            (Escape::None, _) => return false,
            (Escape::Start, b'[') => (Escape::Csi, true),
            (Escape::Start, b'O') => (Escape::Ss3, true),
            (Escape::Csi, 0x40..=0x7e) | (Escape::Ss3, _) | (Escape::Start, _) => (Escape::None, true),
            (Escape::Csi, _) => (Escape::Csi, true),
        };
        *self = next;
        consumed
    }
}

/// A question typed into key by key, which the terminal holds: its line
/// can be drawn again below what prints while it is open, with what was
/// typed (dots for a secret).
pub struct Prompt {
    /// The question, painted and plain (the log).
    text: String,
    plain: String,
    secret: bool,
    dot: String,
    bytes: Vec<u8>,
    escape: Escape,
    /// The live line it took the place of.
    live: Option<(Vec<Span>, Instant)>,
}

impl Prompt {
    fn new(text: String, plain: String, secret: bool, dot: String, live: Option<(Vec<Span>, Instant)>) -> Prompt {
        Prompt { text, plain, secret, dot, bytes: Vec::new(), escape: Escape::None, live }
    }

    /// What was typed so far.
    pub fn typed(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// What its line shows of it.
    fn shown(&self) -> String {
        let typed = self.typed();
        if self.secret {
            self.dot.repeat(typed.chars().count())
        } else {
            typed
        }
    }

    fn draw(&self, out: &mut dyn Write) {
        let _ = write!(out, "{}{}", self.text, self.shown());
        let _ = out.flush();
    }

    /// A pause after the keys so far: an Esc waiting for the rest of a
    /// sequence was pressed alone, and what follows is typed again.
    fn pause(&mut self) {
        if self.escape == Escape::Start {
            self.escape = Escape::None;
        }
    }

    /// LINE above the question: its line cleared, LINE, the question again.
    fn above(&self, out: &mut dyn Write, line: &str) {
        let _ = writeln!(out, "\r\x1b[2K{line}");
        self.draw(out);
    }

    /// A key: Backspace takes a character back, Ctrl-U all; an escape
    /// sequence (arrow keys, Delete) is never part of it. True on Enter.
    fn key(&mut self, b: u8, out: &mut dyn Write) -> bool {
        if self.escape.consumes(b) {
            return false;
        }
        match b {
            b'\r' | b'\n' => return true,
            0x7f | 0x08 => {
                if let Some(ch) = self.typed().chars().last() {
                    self.bytes.truncate(self.bytes.len().saturating_sub(ch.len_utf8()));
                    let _ = write!(out, "\x08 \x08");
                }
            }
            0x15 => {
                let _ = write!(out, "{}", "\x08 \x08".repeat(self.typed().chars().count()));
                self.bytes.clear();
            }
            0x1b => self.escape = Escape::Start,
            c if c < 0x20 => {}
            c => {
                self.bytes.push(c);
                // Shown when a character is complete (UTF-8 lead or ASCII).
                if let Ok(text) = std::str::from_utf8(&self.bytes) {
                    let shown = if self.secret { self.dot.clone() } else { text.chars().last().map(String::from).unwrap_or_default() };
                    let _ = write!(out, "{shown}");
                }
            }
        }
        let _ = out.flush();
        false
    }
}

/// What the key reader gives.
pub enum Typed {
    Byte(u8),
    /// Nothing within the wait.
    Nothing,
    /// The terminal is gone.
    Gone,
}

/// The terminal's keys one at a time, without echo, read on a thread of
/// their own so the run goes on meanwhile. The thread reads a key only when
/// one is asked for (`next`): what is typed after Enter stays in the
/// terminal for the next question instead of going with this reader.
/// Dropping it stops the thread and puts the terminal back as it was
/// (Ctrl-C: the signal handler does).
pub struct KeyReader {
    want: mpsc::Sender<()>,
    keys: Receiver<Option<u8>>,
    /// A key is asked for and not received yet.
    asked: std::cell::Cell<bool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    saved: Option<libc::termios>,
}

impl KeyReader {
    pub fn start() -> Option<KeyReader> {
        let saved = cbreak()?;
        // SAFETY: poll on stdin with one descriptor.
        let ready = || {
            let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            match unsafe { libc::poll(&mut fd, 1, 50) } {
                0 => Some(false),
                n if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => Some(false),
                n if n < 0 => None,
                _ => Some(true),
            }
        };
        Some(KeyReader::from(ready, terminal_byte, Some(saved)))
    }

    /// A reader of READ's bytes, each once READY says one is there (None:
    /// the input is gone); SAVED is put back when it is dropped.
    fn from(mut ready: impl FnMut() -> Option<bool> + Send + 'static, mut read: impl FnMut() -> Option<u8> + Send + 'static, saved: Option<libc::termios>) -> KeyReader {
        let (want, wanted) = mpsc::channel::<()>();
        let (send, keys) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        // It looks for the stop every 50 ms, so it is never left waiting in
        // a read that takes the next question's first key.
        let thread = std::thread::spawn(move || loop {
            match wanted.recv_timeout(Duration::from_millis(50)) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) if !stopped.load(Ordering::SeqCst) => continue,
                Err(_) => return,
            }
            let byte = loop {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                match ready() {
                    Some(true) => break read(),
                    Some(false) => {}
                    None => break None,
                }
            };
            if send.send(byte).is_err() || byte.is_none() {
                return;
            }
        });
        KeyReader { want, keys, asked: std::cell::Cell::new(false), stop, thread: Some(thread), saved }
    }

    /// The next key, waited for up to WAIT.
    pub fn next(&self, wait: Duration) -> Typed {
        if !self.asked.replace(true) && self.want.send(()).is_err() {
            return Typed::Gone;
        }
        match self.keys.recv_timeout(wait) {
            Ok(byte) => {
                self.asked.set(false);
                byte.map_or(Typed::Gone, Typed::Byte)
            }
            Err(RecvTimeoutError::Disconnected) => Typed::Gone,
            Err(RecvTimeoutError::Timeout) => Typed::Nothing,
        }
    }
}

impl Drop for KeyReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(saved) = self.saved {
            restore(saved);
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    /// The question "Password: ", secret (dots as *), with BYTES typed.
    fn typed(secret: bool, bytes: &[u8]) -> (Prompt, String) {
        let mut prompt = Prompt::new("Password: ".into(), "Password: ".into(), secret, "*".into(), None);
        let mut out = Vec::new();
        for &b in bytes {
            assert!(!prompt.key(b, &mut out));
        }
        (prompt, String::from_utf8(out).unwrap())
    }

    #[test]
    fn typing_keeps_the_buffer_and_shows_dots_for_a_secret() {
        let (prompt, shown) = typed(true, b"pa\x1b[Dss\x7fs");
        assert_eq!(prompt.typed(), "pass");
        assert_eq!(shown, "****\x08 \x08*");
        let (prompt, _) = typed(true, b"abc\x15xy");
        assert_eq!(prompt.typed(), "xy");
        let (mut prompt, shown) = typed(false, "yé".as_bytes());
        assert_eq!((prompt.typed().as_str(), shown.as_str()), ("yé", "yé"));
        assert!(prompt.key(b'\r', &mut Vec::new()));
    }

    /// The erase consent on a real install (log of 2026-12-03): an Esc
    /// typed while nothing was asked waited in the terminal, and the line
    /// read was "\x1byes", not "yes". Read key by key, the Esc pressed alone
    /// (a pause follows it) is no part of the answer.
    #[test]
    fn an_esc_pressed_alone_before_yes_is_no_part_of_the_answer() {
        let mut prompt = Prompt::new("Type yes: ".into(), "Type yes: ".into(), false, "*".into(), None);
        let mut out = Vec::new();
        assert!(!prompt.key(0x1b, &mut out));
        prompt.pause();
        for &b in b"yes" {
            assert!(!prompt.key(b, &mut out));
        }
        assert!(prompt.key(b'\r', &mut out));
        assert_eq!(prompt.typed(), "yes");
        // An arrow key's sequence comes at once: still no part of it.
        let (prompt, _) = typed(false, b"y\x1b[Ces");
        assert_eq!(prompt.typed(), "yes");
    }

    /// Keys typed ahead (both passwords at once) go to their own questions:
    /// the reader of the first takes nothing after its Enter.
    #[test]
    fn keys_after_enter_stay_for_the_next_question() {
        let input = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(b"ab\rcd\r".to_vec())));
        let read = |input: &Arc<std::sync::Mutex<std::collections::VecDeque<u8>>>| {
            let (ready, take) = (input.clone(), input.clone());
            KeyReader::from(
                move || {
                    let there = !ready.lock().unwrap().is_empty();
                    if !there {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Some(there)
                },
                move || take.lock().unwrap().pop_front(),
                None,
            )
        };
        let line = |keys: &KeyReader| {
            let mut prompt = Prompt::new(String::new(), String::new(), true, "*".into(), None);
            loop {
                match keys.next(Duration::from_secs(2)) {
                    Typed::Byte(b) if prompt.key(b, &mut Vec::new()) => return prompt.typed(),
                    Typed::Byte(_) => {}
                    _ => panic!("no Enter"),
                }
            }
        };
        let first = read(&input);
        assert_eq!(line(&first), "ab");
        std::thread::sleep(Duration::from_millis(120));
        drop(first);
        assert_eq!(input.lock().unwrap().len(), 3);
        assert_eq!(line(&read(&input)), "cd");
    }

    #[test]
    fn a_line_goes_above_the_question_which_is_drawn_again_as_it_was() {
        let (prompt, _) = typed(true, b"secret");
        let mut out = Vec::new();
        prompt.above(&mut out, "! Reconnect");
        assert_eq!(String::from_utf8(out).unwrap(), "\r\x1b[2K! Reconnect\nPassword: ******");
        assert_eq!(prompt.typed(), "secret");
    }
}

#[cfg(test)]
mod escape_tests {
    use super::Escape;

    /// The secret a line of key bytes gives, as read_secret keeps it.
    fn secret(input: &[u8]) -> String {
        let mut escape = Escape::None;
        let mut out = Vec::new();
        for &b in input {
            if escape.consumes(b) {
                continue;
            }
            match b {
                0x1b => escape = Escape::Start,
                c if c < 0x20 => {}
                c => out.push(c),
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn arrow_and_delete_keys_are_not_part_of_a_password() {
        // pass, ←, word; Delete (ESC [ 3 ~); Home in application mode (ESC O H).
        assert_eq!(secret(b"pass\x1b[Dword"), "password");
        assert_eq!(secret(b"ab\x1b[3~cd\x1bOHef"), "abcdef");
        assert_eq!(secret(b"x\x1b[1;5Cy"), "xy");
    }
}
