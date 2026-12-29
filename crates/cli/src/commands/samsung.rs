//! A Galaxy without its loader yet (lk2nd, or U-Boot on Samsung's own
//! chips): the first start puts it on the phone in Samsung's download mode
//! (`orchard_runtime::lk2nd::put`), with the person's approval, and goes on
//! from the loader's fastboot. For `run`, `launch --disk` and `install`.
use crate::args::Global;
use orchard_boards::catalog::{Board, Catalog};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use orchard_device::select::{Choice, Selector};
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_flow::recovery::{self, Part};
use orchard_runtime::lk2nd::{self, Loader};
use orchard_usb::fastboot::Fastboot;
use orchard_usb::{Device, Host, Mode};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long the loader may take to show up in fastboot once the phone
/// restarts.
const LOADER_SECONDS: u64 = 120;

/// How long a phone sent from U-Boot into download mode may take there.
const DOWNLOAD_SECONDS: u64 = 30;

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
/// the one named, or the one Samsung board of the data a loader is put on.
pub(crate) fn board_for(catalog: &Catalog, named: Option<&str>) -> Result<Board> {
    if let Some(name) = named {
        let board = catalog.board(name)?;
        if lk2nd::samsung_loader(catalog, &board).is_none() {
            return Err(Error::new(
                Code::Unsupported,
                format!(
                    "{} is no Samsung phone orchard puts a loader on",
                    board.display_name
                ),
            ));
        }
        return Ok(board);
    }
    let boards = lk2nd::samsung_boards(catalog);
    match boards.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Error::new(
            Code::Unsupported,
            "the data has no Samsung phone orchard puts a loader on",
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

/// The loader of `board`, one [`board_for`] gave.
pub(crate) fn loader(catalog: &Catalog, board: &Board) -> Result<Loader> {
    lk2nd::samsung_loader(catalog, board).ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("orchard has no loader for {}", board.display_name),
        )
    })
}

/// What putting the loader on the phone changes, as the approval shows it.
pub(crate) fn changes(loader: Loader, board: &Board) -> (String, String) {
    let name = loader.name();
    (
        format!("Before putting {name} on your {}", board.display_name),
        format!(
            "{name} goes into {} in place of Android's kernel: Android no longer starts, its data and every other partition stay as they are.",
            lk2nd::SAMSUNG_BOOT
        ),
    )
}

/// The loader's image for `board`: lk2nd's pinned release, or U-Boot built
/// from the tree `uboot`.
pub(crate) fn image(
    global: &Global,
    catalog: &Catalog,
    store: &Store,
    board: &Board,
    uboot: Option<&Path>,
    say: &dyn Fn(&str),
) -> Result<Vec<u8>> {
    match (loader(catalog, board)?, uboot) {
        (Loader::Lk2nd, None) => lk2nd::pinned_image(catalog, store, board, &mut |s| say(s)),
        (Loader::Lk2nd, Some(_)) => Err(Error::new(
            Code::InvalidInput,
            format!("{} takes lk2nd, not U-Boot", board.display_name),
        )),
        (Loader::UBoot, Some(tree)) => {
            say(&format!("Building U-Boot from {}", tree.display()));
            super::build::uboot(global, board, tree)
        }
        (Loader::UBoot, None) => Err(Error::new(
            Code::NotFound,
            format!("orchard publishes no U-Boot for {} yet", board.display_name),
        )
        .hint("build one from a U-Boot tree: orchard run --bare --u-boot DIR")),
    }
}

/// The approval for `run` and `launch --disk`: --yes, else "yes" typed at
/// a terminal; without either nothing is written.
pub(crate) fn approved(yes: bool, loader: Loader, board: &Board, say: &dyn Fn(&str)) -> Result<()> {
    let (title, body) = changes(loader, board);
    say(&title);
    say(&body);
    if yes {
        say("Approved with --yes.");
        return Ok(());
    }
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(Error::new(
            Code::NeedsInput,
            format!("putting {} on the phone needs approval", loader.name()),
        )
        .hint("run again with --yes"));
    }
    super::term::forget_typed();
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

/// Puts `loader` on `phone`, which is in download mode, and waits for it in
/// fastboot: the phone the loader's route then starts from.
pub(crate) fn put(
    loader: Loader,
    image: &[u8],
    phone: &Device,
    say: &dyn Fn(&str),
) -> Result<Device> {
    let selector = Selector { ecid: None, location: Some(phone.location.clone()), mode: Some(Mode::SamsungDownload), ..Default::default() };
    let mut session = Session::start(Host, &selector, None)?;
    lk2nd::put(loader, image, &mut session, &mut |s| say(s))?;
    say(match loader {
        Loader::Lk2nd => "The phone restarts into lk2nd's fastboot; if it doesn't, hold Volume Down as it starts",
        Loader::UBoot => "The phone restarts into U-Boot's fastboot",
    });
    let device = session
        .wait_for(Mode::Fastboot, Duration::from_secs(LOADER_SECONDS))?
        .clone();
    say(&format!("{} is on the phone, in fastboot", loader.name()));
    Ok(device)
}

/// The phone of a board that needs `loader` and has nothing connected yet:
/// the steps into download mode are shown, then up to `wait` for the
/// phone in the loader's fastboot or in download mode.
pub(crate) fn wait_for_phone(
    global: &Global,
    loader: Loader,
    wait: Duration,
    say: &dyn Fn(&str),
) -> Result<Option<Device>> {
    if wait.is_zero() {
        return Err(Error::new(
            Code::NeedsInput,
            format!("no phone in {}'s fastboot or Samsung's download mode", loader.name()),
        )
        .hint(format!(
            "put it in download mode: {}; or give --wait SECONDS",
            steps().join("; ")
        )));
    }
    say(&format!("Put your Galaxy in download mode; {} goes onto it from there:", loader.name()));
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

/// `run --u-boot DIR`: that U-Boot on the phone in place of what is there. It
/// is built before the phone is asked for anything. A phone in U-Boot's
/// fastboot already goes back into download mode by itself.
pub(crate) fn replace_uboot(
    global: &Global,
    catalog: &Catalog,
    store: &Store,
    named: Option<&str>,
    tree: &Path,
    yes: bool,
    wait: Duration,
    say: &dyn Fn(&str),
) -> Result<Device> {
    let board = board_for(catalog, named)?;
    let loader = loader(catalog, &board)?;
    let image = image(global, catalog, store, &board, Some(tree), say)?;
    let found = match super::run::fastboot_phone(global)? {
        Some(phone) => Some(phone),
        None => download_phone(global)?,
    };
    let phone = match found {
        Some(phone) => phone,
        None => wait_for_phone(global, loader, wait, say)?.ok_or_else(|| {
            Error::new(
                Code::NeedsInput,
                "the phone didn't show up in download mode in time",
            )
        })?,
    };
    if phone.mode == Mode::Fastboot {
        let unit = lk2nd::unit(&phone);
        if !unit.is_some_and(|u| u.loader == Loader::UBoot && board.dt_compatible.contains(&u.compatible)) {
            return Err(Error::new(
                Code::Unsupported,
                format!("the phone in fastboot is no {} with U-Boot", board.display_name),
            ));
        }
    }
    say(&format!("{} at {}", board.display_name, phone.location));
    approved(yes, loader, &board, say)?;
    let phone = match phone.mode {
        Mode::Fastboot => {
            say("Restarting the phone from U-Boot into Samsung's download mode");
            let selector = Selector { ecid: None, location: Some(phone.location.clone()), mode: Some(Mode::Fastboot), ..Default::default() };
            let mut session = Session::start(Host, &selector, None)?;
            Fastboot::open(&phone)
                .and_then(|mut fastboot| fastboot.reboot_bootloader(Duration::from_secs(5)))
                .map_err(usb::error)?;
            session
                .wait_for(Mode::SamsungDownload, Duration::from_secs(DOWNLOAD_SECONDS))?
                .clone()
        }
        _ => phone,
    };
    put(loader, &image, &phone, say)
}

/// For `run` and `launch --disk`: the phone in its loader's fastboot to start
/// from, after the loader was put on one in download mode (approved), or
/// after waiting for one where the board named needs it. None: no phone of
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
        None => match named_board.and_then(|board| lk2nd::samsung_loader(catalog, &board)) {
            Some(loader) => {
                match wait_for_phone(global, loader, wait, say)? {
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
            None => return Ok(None),
        },
    };
    let board = board_for(catalog, named)?;
    let loader = loader(catalog, &board)?;
    let image = image(global, catalog, store, &board, None, say)?;
    say(&format!(
        "{} at {}, in Samsung's download mode",
        board.display_name, phone.location
    ));
    approved(yes, loader, &board, say)?;
    put(loader, &image, &phone, say).map(Some)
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
