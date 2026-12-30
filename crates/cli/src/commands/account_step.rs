//! The account of the new system, one question at a time: the password, the
//! lock screen PIN and SSH, answered while the device starts. All of them are
//! one block until the last answer, so Esc goes back to the one before. Plain
//! functions of the keys and a width; [`super::install_steps`] draws them.
use super::prompts::{answer_rows, choice_row, footed, ink, left_rows, strong, Key, Widget};
use super::term::{self, BLUE, SUB, TITLE};
use orchard_flow::Account;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    Password,
    Pin,
    Ssh,
}

/// What is known before anything is typed: a file or a flag answered it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    pub user: String,
    pub password: Option<String>,
    /// The system has a lock screen PIN.
    pub wants_pin: bool,
    pub pin: Option<String>,
    pub ssh: Option<bool>,
    /// What letting this computer in is called ([`access_title`]).
    pub access: &'static str,
    /// The system has no account to set: only letting this computer in is
    /// asked, where the release has a way for it.
    pub none: bool,
}

/// What a release calls "let this computer in": the one place that says
/// so, for the question's title (a release may let it in by other means
/// than SSH).
pub fn access_title(release: Option<&orchard_flow::ReleaseInfo>) -> &'static str {
    match release.map(|release| release.access) {
        Some(orchard_flow::WayIn::Adb) => ADB,
        _ => "SSH",
    }
}

/// The access question's title where the way in is USB debugging.
const ADB: &str = "USB debugging";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Done,
    Left,
}

pub struct Form {
    known: Known,
    questions: Vec<Question>,
    at: usize,
    /// The answer is typed, and repeated on a second row.
    repeating: bool,
    password: [String; 2],
    pin: [String; 2],
    ssh: bool,
    /// What was wrong with the last answer.
    note: Option<&'static str>,
    /// What the device needs from the person meanwhile ([`Form::needs`]).
    needs: Option<String>,
}

/// The columns of the names.
const NAMES: usize = 8;

impl Form {
    pub fn new(known: Known) -> Form {
        let mut questions = Vec::new();
        if known.password.is_none() && !known.none {
            questions.push(Question::Password);
        }
        if known.wants_pin && known.pin.is_none() && !known.none {
            questions.push(Question::Pin);
        }
        if known.ssh.is_none() {
            questions.push(Question::Ssh);
        }
        Form { questions, at: 0, repeating: false, password: Default::default(), pin: Default::default(), ssh: known.ssh.unwrap_or(true), known, note: None, needs: None }
    }

    /// Says what the device needs from the person while the form is asked
    /// ([`super::prompts::Ui::ask`]); true when that changed what it shows.
    // The install's one loop says it from its pump.
    #[allow(dead_code)]
    pub fn needs(&mut self, needs: Option<String>) -> bool {
        let changed = self.needs != needs;
        self.needs = needs;
        changed
    }

    /// Nothing is left to ask.
    pub fn answered(&self) -> bool {
        self.questions.is_empty()
    }

    fn here(&self) -> Option<Question> {
        self.questions.get(self.at).copied()
    }

    /// Both rows of the question the person is on.
    fn typed(&mut self) -> Option<&mut [String; 2]> {
        match self.here()? {
            Question::Password => Some(&mut self.password),
            Question::Pin => Some(&mut self.pin),
            Question::Ssh => None,
        }
    }

    /// What keeps the row the person is on from being taken.
    fn wrong(&self) -> Option<&'static str> {
        match (self.here()?, self.repeating) {
            (Question::Password, false) if self.password[0].chars().count() < 8 => Some("The password needs 8 or more characters"),
            (Question::Password, true) if self.password[0] != self.password[1] => Some("The passwords don't match, type it again"),
            (Question::Pin, false) if self.pin[0].len() != 6 => Some("The PIN needs 6 digits"),
            (Question::Pin, true) if self.pin[0] != self.pin[1] => Some("The PINs don't match, type it again"),
            _ => None,
        }
    }

    pub fn press(&mut self, key: Key) -> Option<Ends> {
        if key != Key::Nothing {
            self.note = None;
        }
        let ssh = self.here() == Some(Question::Ssh);
        let row = usize::from(self.repeating);
        // Tab goes on as the arrow down does.
        let key = if key == Key::Tab { Key::Down } else { key };
        match key {
            // Back to the question before, which is answered anew.
            Key::Leave => {
                if self.at == 0 {
                    return Some(Ends::Left);
                }
                self.clear();
                self.at -= 1;
                self.clear();
            }
            Key::Up | Key::Down if ssh => self.ssh = key == Key::Up,
            Key::Enter | Key::Down => {
                self.note = self.wrong();
                if self.note.is_some() {
                    // Which of the two was mistyped nobody sees: both anew.
                    // So is a password that wasn't taken: its dots say
                    // nothing of what stands there, and more typed behind
                    // them is wrong again. A PIN that is too short is typed on.
                    if row == 1 || self.here() == Some(Question::Password) {
                        self.clear();
                    }
                } else if !ssh && row == 0 {
                    self.repeating = true;
                } else if key == Key::Enter {
                    // Only Enter answers a question.
                    if self.at + 1 == self.questions.len() {
                        return Some(Ends::Done);
                    }
                    (self.at, self.repeating) = (self.at + 1, false);
                }
            }
            Key::Up => {
                self.repeating = false;
                if let Some(typed) = self.typed() {
                    typed[1].clear();
                }
            }
            Key::Back | Key::Delete => {
                if let Some(typed) = self.typed() {
                    typed[row].pop();
                }
            }
            Key::Char(c) => {
                let pin = self.here() == Some(Question::Pin);
                if pin && !c.is_ascii_digit() {
                    self.note = Some("The PIN takes digits only");
                } else if let Some(typed) = self.typed().filter(|typed| !pin || typed[row].len() < 6) {
                    typed[row].push(c);
                }
            }
            _ => {}
        }
        None
    }

    fn clear(&mut self) {
        self.repeating = false;
        if let Some(typed) = self.typed() {
            *typed = Default::default();
        }
    }

    fn title(&self, question: Question) -> String {
        match question {
            Question::Password => format!("{}{}{}", strong(TITLE, "Password for the "), strong(BLUE, &self.known.user), strong(TITLE, " user")),
            Question::Pin => strong(TITLE, "Lock screen PIN"),
            Question::Ssh => strong(TITLE, if self.known.access.is_empty() { access_title(None) } else { self.known.access }),
        }
    }

    /// The questions answered so far, as they stay.
    pub fn over(&self, done: bool) -> Vec<String> {
        let answered = if done { self.questions.len() } else { self.at };
        self.questions[..answered]
            .iter()
            .flat_map(|question| {
                let answer = match question {
                    Question::Ssh if self.ssh => HERE,
                    Question::Ssh => "Off",
                    _ => "Set",
                };
                answer_rows(&self.title(*question), answer)
            })
            .collect()
    }

    /// The whole block. `needs`: what the device needs from the person
    /// meanwhile; it stands in the frame's end, where a wrong answer is said.
    pub fn rows(&self, room: usize, needs: Option<&str>) -> Vec<String> {
        let mut block = self.over(false);
        let Some(question) = self.here() else { return block };
        let left = room.saturating_sub(NAMES + 6);
        let row = |name: &str, i: usize, text: &str| {
            // A long one shows its end: the dots never leave the row.
            let dots = "•".repeat(text.chars().count().min(left));
            let on = usize::from(self.repeating) == i;
            format!("  {}  {}{}", ink(SUB, &format!("{name:<NAMES$}")), ink(BLUE, &dots), if on { caret() } else { String::new() })
        };
        // The second row comes once the first is typed.
        let typed = |name: &str, typed: &[String; 2]| {
            let mut rows = vec![row(name, 0, &typed[0])];
            rows.extend(self.repeating.then(|| row("Repeat", 1, &typed[1])));
            rows
        };
        let rows = match question {
            Question::Password => typed("Password", &self.password),
            Question::Pin => typed("6 digits", &self.pin),
            Question::Ssh => vec![choice_row(self.ssh, HERE, if self.known.access == ADB { ADB_KEY } else { KEY }, room), choice_row(!self.ssh, &format!("{:<width$}", "Off", width = HERE.len()), "", room)],
        };
        let end = self.note.or(needs).map(|text| term::cut_end(text, room.saturating_sub(3)));
        block.extend(footed(&self.title(question), rows, end.as_deref()));
        block
    }

    /// The answer in one line where nothing is asked: "tablet, SSH from this Mac".
    pub fn answer(&self) -> String {
        let access = if self.known.access.is_empty() { access_title(None) } else { self.known.access };
        match (self.known.none, self.ssh) {
            (true, true) => format!("{access} from this {}", computer()),
            (true, false) => format!("No {access}"),
            (false, true) => format!("{}, {access} from this {}", self.known.user, computer()),
            (false, false) => format!("{}, no {access}", self.known.user),
        }
    }

    pub fn account(&self) -> Account {
        if self.known.none {
            return Account { ssh: self.ssh, none: true, ..Account::default() };
        }
        let password = self.known.password.clone().unwrap_or_else(|| self.password[0].clone());
        let pin = self.known.pin.clone().filter(|_| self.known.wants_pin).unwrap_or_else(|| self.pin[0].clone());
        for secret in [&password, &pin] {
            orchard_cache::runlog::secret(secret);
        }
        Account { username: self.known.user.clone(), password_again: password.clone(), password, pin_again: pin.clone(), pin, ssh: self.ssh, pin_asked: self.known.wants_pin, none: false }
    }
}

/// The whole form as one question. Left from its first question, it leaves
/// nothing behind: whether the person really leaves is the caller's to ask.
impl Widget for Form {
    type Answer = Ends;

    fn rows(&self, room: usize) -> Vec<String> {
        self.rows(room, self.needs.as_deref())
    }

    fn press(&mut self, key: Key) -> Option<Ends> {
        self.press(key)
    }

    fn gone(&mut self) -> Ends {
        Ends::Left
    }

    fn closed(&self, answer: Option<&Ends>, _: usize) -> Vec<String> {
        match answer {
            Some(Ends::Done) => {
                orchard_cache::runlog::line("shown", &format!("Account: {}", self.answer()));
                self.over(true)
            }
            Some(Ends::Left) => vec![],
            None => left_rows("Account"),
        }
    }
}

/// Where the next key goes, as cliclack's own prompts show it.
fn caret() -> String {
    console::Style::new().reverse().force_styling(true).apply_to(" ").to_string()
}

/// What SSH from here means.
const KEY: &str = if cfg!(target_os = "macos") { "sign in with this Mac's key" } else { "sign in with this computer's key" };
/// What USB debugging from here means.
const ADB_KEY: &str = if cfg!(target_os = "macos") { "adb with this Mac's key" } else { "adb with this computer's key" };
const HERE: &str = if cfg!(target_os = "macos") { "From this Mac" } else { "From this computer" };

fn computer() -> &'static str {
    if cfg!(target_os = "macos") { "Mac" } else { "computer" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(wants_pin: bool) -> Form {
        Form::new(Known { user: "tablet".into(), wants_pin, ..Default::default() })
    }

    fn write(form: &mut Form, text: &str) -> Option<Ends> {
        text.chars().map(|c| form.press(if c == '\n' { Key::Enter } else { Key::Char(c) })).last().flatten()
    }

    fn plain(form: &Form, room: usize) -> Vec<String> {
        form.rows(room, None).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect()
    }

    #[test]
    fn one_question_after_the_other() {
        let mut f = form(true);
        assert_eq!(plain(&f, 60), ["◆  Password for the tablet user", "│  Password", "└"]);
        write(&mut f, "correct horse\n");
        assert_eq!(plain(&f, 60), ["◆  Password for the tablet user", "│  Password  •••••••••••••", "│  Repeat", "└"]);
        write(&mut f, "correct horse\n");
        assert_eq!(plain(&f, 60), ["◇  Password for the tablet user", "│  Set", "│", "◆  Lock screen PIN", "│  6 digits", "└"]);
        assert_eq!(write(&mut f, "123456\n123456\n"), None);
        let ssh = plain(&f, 60);
        assert!(ssh[6] == "◆  SSH" && ssh[7].starts_with("│  ● From this ") && ssh[8] == "│  ○ Off", "{ssh:#?}");
        assert_eq!(f.press(Key::Enter), Some(Ends::Done));
        let account = f.account();
        assert!(account.valid() && account.ssh && account.pin == "123456" && account.password == "correct horse");
        assert_eq!(f.over(true).len(), 9);
    }

    #[test]
    fn ssh_is_a_list() {
        let mut f = Form::new(Known { user: "tablet".into(), password: Some("12345678".into()), ..Default::default() });
        f.press(Key::Down);
        assert!(!f.account().ssh);
        f.press(Key::Up);
        assert!(f.account().ssh);
    }

    #[test]
    fn a_wrong_answer_is_said_and_two_that_differ_are_typed_anew() {
        let mut f = form(false);
        write(&mut f, "short\n");
        assert_eq!(plain(&f, 60), ["◆  Password for the tablet user", "│  Password", "└  The password needs 8 or more characters"]);
        // It starts empty: what is typed next is the whole of it.
        assert_eq!(f.password[0], "");
        write(&mut f, "shorter one\nshorter two\n");
        assert_eq!((f.repeating, f.password[0].as_str(), f.password[1].as_str()), (false, "", ""));
        assert_eq!(plain(&f, 60), ["◆  Password for the tablet user", "│  Password", "└  The passwords don't match, type it again"]);
        write(&mut f, "shorter one\nshorter");
        f.press(Key::Up);
        f.press(Key::Back);
        assert!(f.password[1].is_empty() && f.password[0] == "shorter on");
    }

    #[test]
    fn esc_goes_back_one_question_and_leaves_from_the_first() {
        let mut f = form(true);
        write(&mut f, "12345678\n12345678\n123456\n1");
        assert_eq!(f.press(Key::Leave), None);
        assert_eq!((f.here(), f.repeating, f.password[0].as_str(), f.pin[0].as_str()), (Some(Question::Password), false, "", ""));
        assert_eq!(f.press(Key::Leave), Some(Ends::Left));
    }

    #[test]
    fn what_a_flag_answered_is_not_asked() {
        let known = Known { user: "tablet".into(), password: Some("12345678".into()), ssh: Some(false), ..Default::default() };
        let f = Form::new(known);
        assert!(f.answered() && f.account().valid() && !f.account().ssh);
        assert_eq!(f.answer(), "tablet, no SSH");
    }

    #[test]
    fn nothing_typed_is_shown_and_nothing_moves() {
        let mut f = form(true);
        write(&mut f, "a very long password that is wider than the row it is typed in\n");
        let rows = plain(&f, 60).len();
        for room in [30, 47, 60, 89] {
            let shown = plain(&f, room);
            assert_eq!(shown.len(), rows);
            assert!(shown.iter().skip(1).all(|row| term::text_width(row) <= room && !row.contains("wider")), "{room}: {shown:#?}");
        }
        // What the device needs stands in the frame's end: no row more.
        assert_eq!(f.rows(60, Some("Unplug the cable")).len(), rows);
    }

    #[test]
    fn a_pin_is_six_digits() {
        let mut f = form(true);
        write(&mut f, "12345678\n12345678\n12a34567");
        assert_eq!(f.pin[0], "123456");
        // Repeated wrong: both are typed again.
        write(&mut f, "\n123457\n");
        assert_eq!(plain(&f, 60)[3..], ["◆  Lock screen PIN", "│  6 digits", "└  The PINs don't match, type it again"]);
        assert_eq!(write(&mut f, "654321\n654321\n"), None);
        assert_eq!((f.here(), f.account().pin.as_str()), (Some(Question::Ssh), "654321"));
    }
}
