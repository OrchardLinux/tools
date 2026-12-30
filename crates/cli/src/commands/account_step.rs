//! The account of the new system as one step: every field in the same rows
//! from the start, typed while the device starts. Plain functions of the
//! keys and a width; [`super::install_steps`] draws them.
use super::prompts::{ink, strong, Key};
use super::term::{self, BLUE, FG, MUTED, SUB, TITLE, YELLOW};
use orchard_flow::Account;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Password,
    PasswordAgain,
    Pin,
    PinAgain,
    Ssh,
}

/// What is known before anything is typed: a file or a flag answered it.
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub user: String,
    pub password: Option<String>,
    /// The system has a lock screen PIN.
    pub wants_pin: bool,
    pub pin: Option<String>,
    pub ssh: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Done,
    Left,
}

pub struct Form {
    known: Known,
    fields: Vec<Field>,
    at: usize,
    password: [String; 2],
    pin: [String; 2],
    ssh: bool,
    /// What was wrong with the last answer.
    note: Option<&'static str>,
}

/// The columns of the names.
const NAMES: usize = 15;

impl Form {
    pub fn new(known: Known) -> Form {
        let mut fields = Vec::new();
        if known.password.is_none() {
            fields.extend([Field::Password, Field::PasswordAgain]);
        }
        if known.wants_pin && known.pin.is_none() {
            fields.extend([Field::Pin, Field::PinAgain]);
        }
        if known.ssh.is_none() {
            fields.push(Field::Ssh);
        }
        Form { fields, at: 0, password: Default::default(), pin: Default::default(), ssh: known.ssh.unwrap_or(true), known, note: None }
    }

    /// Nothing is left to ask.
    pub fn answered(&self) -> bool {
        self.fields.is_empty()
    }

    /// Whether something was typed that leaving throws away.
    pub fn begun(&self) -> bool {
        self.at > 0 || !self.password[0].is_empty() || !self.pin[0].is_empty()
    }

    fn typed(&mut self) -> Option<&mut String> {
        match self.fields.get(self.at)? {
            Field::Password => Some(&mut self.password[0]),
            Field::PasswordAgain => Some(&mut self.password[1]),
            Field::Pin => Some(&mut self.pin[0]),
            Field::PinAgain => Some(&mut self.pin[1]),
            Field::Ssh => None,
        }
    }

    /// What keeps the field the person is on from being taken.
    fn wrong(&mut self) -> Option<&'static str> {
        match self.fields.get(self.at)? {
            Field::Password if self.password[0].chars().count() < 8 => Some("The password needs 8 or more characters"),
            Field::PasswordAgain if self.password[0] != self.password[1] => {
                self.password[1].clear();
                Some("The passwords don't match, repeat it")
            }
            Field::Pin if self.pin[0].len() != 6 => Some("The PIN needs 6 digits"),
            Field::PinAgain if self.pin[0] != self.pin[1] => {
                self.pin[1].clear();
                Some("The PINs don't match, repeat it")
            }
            _ => None,
        }
    }

    pub fn press(&mut self, key: Key) -> Option<Ends> {
        if key != Key::Nothing {
            self.note = None;
        }
        let here = self.fields.get(self.at).copied();
        match key {
            Key::Leave => return Some(Ends::Left),
            Key::Enter | Key::Down => {
                self.note = self.wrong();
                if self.note.is_none() {
                    if self.at + 1 < self.fields.len() {
                        self.at += 1;
                    } else if key == Key::Enter {
                        return Some(Ends::Done);
                    }
                }
            }
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Left | Key::Right | Key::Char(' ') if here == Some(Field::Ssh) => self.ssh = !self.ssh,
            Key::Back => {
                let first = matches!(here, Some(Field::Password | Field::Pin));
                if let Some(text) = self.typed() {
                    text.pop();
                }
                self.unrepeat(first);
            }
            Key::Char(c) => {
                let digits = matches!(here, Some(Field::Pin | Field::PinAgain));
                if digits && !c.is_ascii_digit() {
                    self.note = Some("The PIN takes digits only");
                } else if let Some(text) = self.typed().filter(|text| !digits || text.len() < 6) {
                    text.push(c);
                    self.unrepeat(matches!(here, Some(Field::Password | Field::Pin)));
                }
            }
            _ => {}
        }
        None
    }

    /// A changed password is repeated anew.
    fn unrepeat(&mut self, changed: bool) {
        match self.fields.get(self.at) {
            Some(Field::Password) if changed => self.password[1].clear(),
            Some(Field::Pin) if changed => self.pin[1].clear(),
            _ => {}
        }
    }

    /// The step's rows, always as many. `below`: what goes on meanwhile, and
    /// whether it needs the person.
    pub fn rows(&self, room: usize, below: (&str, bool)) -> Vec<String> {
        let row = |name: &str, value: String| format!("{}  {value}", ink(SUB, &format!("{name:<NAMES$}")));
        let left = room.saturating_sub(NAMES + 5);
        let mut rows = vec![row("Username", ink(FG, &term::cut_end(&self.known.user, left)))];
        for (i, field) in self.fields.iter().enumerate() {
            let on = i == self.at;
            let hidden = |text: &str| {
                // A long one shows its end: the dots never leave the row.
                let dots = "•".repeat(text.chars().count().min(left));
                format!("{}{}", ink(BLUE, &dots), if on { ink(TITLE, "▏") } else { String::new() })
            };
            rows.push(match field {
                Field::Password => row("Password", hidden(&self.password[0])),
                Field::PasswordAgain => row("Repeat password", hidden(&self.password[1])),
                Field::Pin => row("Lock screen PIN", hidden(&self.pin[0])),
                Field::PinAgain => row("Repeat PIN", hidden(&self.pin[1])),
                Field::Ssh => {
                    let choice = |name: &str, chosen: bool| {
                        let mark = if chosen { ink(BLUE, "●") } else { ink(MUTED, "○") };
                        let text = if chosen && on { strong(TITLE, name) } else { ink(if chosen { FG } else { MUTED }, name) };
                        format!("{mark} {text}")
                    };
                    row("SSH", format!("{}   {}", choice(HERE, self.ssh), choice("Off", !self.ssh)))
                }
            });
        }
        rows.push(String::new());
        let last = self.at + 1 == self.fields.len();
        let keys = match self.fields.get(self.at) {
            Some(Field::Ssh) => "← → choose · Enter done · Esc cancel",
            _ if last => "Enter done · Esc cancel",
            _ => "Enter next · Esc cancel",
        };
        let cut = |text: &str| term::cut_end(text, room);
        rows.push(match self.note {
            Some(note) => ink(YELLOW, &cut(note)),
            None => ink(MUTED, &cut(keys)),
        });
        rows.push(ink(if below.1 { YELLOW } else { MUTED }, &cut(below.0)));
        rows
    }

    /// The step's answer: "tablet, SSH from this Mac".
    pub fn answer(&self) -> String {
        match self.ssh {
            true => format!("{}, SSH from this {}", self.known.user, computer()),
            false => format!("{}, no SSH", self.known.user),
        }
    }

    pub fn account(&self) -> Account {
        let password = self.known.password.clone().unwrap_or_else(|| self.password[0].clone());
        let pin = self.known.pin.clone().filter(|_| self.known.wants_pin).unwrap_or_else(|| self.pin[0].clone());
        for secret in [&password, &pin] {
            orchard_cache::runlog::secret(secret);
        }
        Account { username: self.known.user.clone(), password_again: password.clone(), password, pin_again: pin.clone(), pin, ssh: self.ssh, pin_asked: self.known.wants_pin }
    }
}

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
        form.rows(room, ("Starting your iPad", false)).iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect()
    }

    #[test]
    fn the_account_is_typed_in_one_go() {
        let mut f = form(true);
        assert_eq!(write(&mut f, "correct horse\ncorrect horse\n123456\n123456\n"), None);
        assert_eq!(f.press(Key::Enter), Some(Ends::Done));
        let account = f.account();
        assert!(account.valid() && account.ssh && account.pin == "123456" && account.password == "correct horse");
        assert!(f.answer().starts_with("tablet, SSH from this "));
    }

    #[test]
    fn a_wrong_answer_is_said_and_asked_again() {
        let mut f = form(false);
        write(&mut f, "short\n");
        assert!(plain(&f, 60).contains(&"The password needs 8 or more characters".to_owned()));
        write(&mut f, "er one\nshorter two\n");
        assert_eq!((f.at, f.password[1].as_str()), (1, ""));
        assert_eq!(f.note, Some("The passwords don't match, repeat it"));
        write(&mut f, "shorter one\n");
        assert_eq!(f.at, 2);
        // Changed afterwards: repeated again.
        f.press(Key::Up);
        f.press(Key::Up);
        f.press(Key::Back);
        assert!(f.password[1].is_empty());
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
        let rows = plain(&f, 60).len();
        write(&mut f, "a very long password that is wider than the row it is typed in\n");
        for room in [47, 60, 89] {
            let shown = plain(&f, room);
            assert_eq!(shown.len(), rows);
            assert!(shown.iter().all(|row| term::text_width(row) <= room && !row.contains("wider")), "{room}: {shown:#?}");
        }
    }

    #[test]
    fn a_pin_is_six_digits() {
        let mut f = form(true);
        write(&mut f, "12345678\n12345678\n12a34567");
        assert_eq!(f.pin[0], "123456");
    }
}
