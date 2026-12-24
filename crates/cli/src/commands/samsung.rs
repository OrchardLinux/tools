//! A Galaxy without lk2nd yet: the lk2nd route's first start puts it on the
//! phone in Samsung's download mode (`orchard_runtime::lk2nd::put`), with the
//! person's approval, and goes on from lk2nd's fastboot. For `run`,
//! `launch --disk` and `install`.
use crate::args::Global;
use orchard_boards::catalog::{Board, Catalog};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use orchard_device::select::{Choice, Selector};
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_flow::recovery::{self, Part};
use orchard_usb::{Device, Host, Mode};
use std::io::{BufRead, IsTerminal, Write};
use std::time::{Duration, Instant};

/// How long lk2nd may take to show up in fastboot once the phone restarts.
const LK2ND_SECONDS: u64 = 120;

/// The one phone in Samsung's download mode (of those the device flags
/// leave; the person's choice of several). Download mode names no board:
/// the board flag is for [`board_for`].
pub(crate) fn download_phone(global: &Global) -> Result<Option<Device>> {
    one(global, Mode::SamsungDownload, "in Samsung's download mode")
}

fn one(global: &Global, mode: Mode, what: &str) -> Result<Option<Device>> {
    let devices = orchard_usb::list().map_err(usb::error)?;
    let selector = Selector { board: None, ..global.selector(None) };
    let found: Vec<&Device> = devices.iter().filter(|d| d.mode == mode && selector.matches(d)).collect();
    match selector.choose(&found)? {
        Choice::One(i) => Ok(Some(found[i].clone())),
        Choice::Nothing => Ok(None),
        Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} phones are {what}")).hint(orchard_device::select::NAME_ONE)),
    }
}

/// The board of a phone in download mode, which doesn't say which it is:
/// the one named, or the one Samsung board of the data lk2nd is put on.
pub(crate) fn board_for(catalog: &Catalog, named: Option<&str>) -> Result<Board> {
    if let Some(name) = named {
        let board = catalog.board(name)?;
        if !orchard_runtime::lk2nd::needs_samsung_lk2nd(catalog, &board) {
            return Err(Error::new(
                Code::Unsupported,
                format!(
                    "{} is no Samsung phone orchard puts lk2nd on",
                    board.display_name
                ),
            ));
        }
        return Ok(board);
    }
    let boards = orchard_runtime::lk2nd::samsung_boards(catalog);
    match boards.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Error::new(
            Code::Unsupported,
            "the data has no Samsung phone orchard puts lk2nd on",
        )),
        several => Err(Error::new(
            Code::Ambiguous,
            format!(
                "a phone in Samsung's download mode doesn't say which it is: {}",
                several
                    .iter()
                    .map(|b| b.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .hint("name its board with --device")),
    }
}

/// The steps into download mode, as plain lines: the window's last row
/// ("Wait until this window changes") has no place in a printed list.
pub(crate) fn steps() -> Vec<String> {
    let rows = recovery::download_mode_rows();
    rows[..rows.len() - 1]
        .iter()
        .map(|(parts, duration)| {
            let words: String = parts
                .iter()
                .map(|p| match *p {
                    Part::Text(t) => orchard_flow::for_model(orchard_flow::Model::Galaxy, t),
                    Part::Button(b) => b.to_owned(),
                    Part::Start => String::new(),
                })
                .collect::<String>();
            match duration {
                Some(d) => format!("{words} ({d})"),
                None => words,
            }
        })
        .collect()
}

/// What putting lk2nd on the phone changes, as the approval shows it.
pub(crate) fn changes(board: &Board) -> (String, String) {
    (
        format!("Before putting lk2nd on your {}", board.display_name),
        format!(
            "lk2nd goes into {} in place of Android's kernel: Android no longer starts, its data and every other partition stay as they are.",
            orchard_runtime::lk2nd::SAMSUNG_BOOT
        ),
    )
}

/// The approval for `run` and `launch --disk`: --yes, else "yes" typed at
/// a terminal; without either nothing is written.
pub(crate) fn approved(yes: bool, board: &Board, say: &dyn Fn(&str)) -> Result<()> {
    let (title, body) = changes(board);
    say(&title);
    say(&body);
    if yes {
        say("Approved with --yes.");
        return Ok(());
    }
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(Error::new(
            Code::NeedsInput,
            "putting lk2nd on the phone needs approval",
        )
        .hint("run again with --yes"));
    }
    eprint!("  Type yes to approve: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    match line.trim() {
        "yes" => Ok(()),
        _ => Err(Error::new(
            Code::NeedsInput,
            "not approved; nothing was changed",
        )),
    }
}

/// Puts lk2nd on `phone`, a `board` in download mode, and waits for it in
/// fastboot: the phone the lk2nd route then starts from.
pub(crate) fn put(
    catalog: &Catalog,
    store: &Store,
    board: &Board,
    phone: &Device,
    say: &dyn Fn(&str),
) -> Result<Device> {
    let selector = Selector { ecid: None, location: Some(phone.location.clone()), mode: Some(Mode::SamsungDownload), ..Default::default() };
    let mut session = Session::start(Host, &selector, None)?;
    orchard_runtime::lk2nd::put(catalog, store, board, &mut session, &mut |s| say(s))?;
    say("The phone restarts into lk2nd's fastboot; if it doesn't, hold Volume Down as it starts");
    let device = session
        .wait_for(Mode::Fastboot, Duration::from_secs(LK2ND_SECONDS))?
        .clone();
    say("lk2nd is on the phone, in fastboot");
    Ok(device)
}

/// The phone of a board that needs lk2nd and has nothing connected yet:
/// the steps into download mode are shown, then up to `wait` for the
/// phone in lk2nd's fastboot or in download mode.
pub(crate) fn wait_for_phone(
    global: &Global,
    wait: Duration,
    say: &dyn Fn(&str),
) -> Result<Option<Device>> {
    if wait.is_zero() {
        return Err(Error::new(
            Code::NeedsInput,
            "no phone in lk2nd's fastboot or Samsung's download mode",
        )
        .hint(format!(
            "put it in download mode: {}; or give --wait SECONDS",
            steps().join("; ")
        )));
    }
    say("Put your Galaxy in download mode; lk2nd goes onto it from there:");
    for (n, step) in steps().iter().enumerate() {
        say(&format!("  {}. {step}", n + 1));
    }
    let until = Instant::now().checked_add(wait);
    loop {
        if let Some(phone) = super::run::fastboot_phone(global)? {
            return Ok(Some(phone));
        }
        if let Some(phone) = download_phone(global)? {
            return Ok(Some(phone));
        }
        if until.is_some_and(|u| Instant::now() >= u) {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// For `run` and `launch --disk`: the phone in lk2nd's fastboot to start
/// from, after lk2nd was put on one in download mode (approved), or after
/// waiting for one where the board named needs lk2nd. None: no phone of
/// this kind is involved.
pub(crate) fn fastboot_or_put(
    global: &Global,
    catalog: &Catalog,
    store: &Store,
    named: Option<&str>,
    yes: bool,
    wait: Duration,
    say: &dyn Fn(&str),
) -> Result<Option<Device>> {
    if let Some(phone) = super::run::fastboot_phone(global)? {
        return Ok(Some(phone));
    }
    let named_board = named.and_then(|n| catalog.board(n).ok());
    let phone = match download_phone(global)? {
        Some(phone) => phone,
        None => match named_board {
            Some(board) if orchard_runtime::lk2nd::needs_samsung_lk2nd(catalog, &board) => {
                match wait_for_phone(global, wait, say)? {
                    Some(phone) if phone.mode == Mode::Fastboot => return Ok(Some(phone)),
                    Some(phone) => phone,
                    None => {
                        return Err(Error::new(
                            Code::NeedsInput,
                            "the phone didn't show up in download mode in time",
                        ))
                    }
                }
            }
            _ => return Ok(None),
        },
    };
    let board = board_for(catalog, named)?;
    say(&format!(
        "{} at {}, in Samsung's download mode",
        board.display_name, phone.location
    ));
    approved(yes, &board, say)?;
    put(catalog, store, &board, &phone, say).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_printed_steps_name_the_galaxy_and_its_buttons() {
        let steps = steps();
        assert_eq!(
            steps,
            [
                "Connect your Galaxy to this computer and turn it off",
                "Hold Volume Down, Home and Power together (~5 s)",
                "Let go when the warning shows, then press Volume Up",
            ]
        );
    }
}
