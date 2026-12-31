//! A Galaxy in Samsung's download mode, before the run's driver starts:
//! the one step of `orchard install` that is not the flow's yet. The flow
//! knows a Galaxy once it waits in fastboot; getting it there (the steps
//! into download mode, the loader written to it) is done here, and the
//! driver then finds the phone as it finds any device.
use super::install::InstallArgs;
use super::prompts::{numbered, Key, Ui, LEFT};
use super::samsung;
use crate::args::Global;
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_usb::Mode;
use std::time::Duration;

/// A phone in Samsung's download mode, of those the flags leave.
fn in_download(global: &Global) -> Option<orchard_usb::Device> {
    let selector = orchard_device::select::Selector { board: None, ..global.selector(None) };
    orchard_usb::list().unwrap_or_default().into_iter().find(|d| d.mode == Mode::SamsungDownload && selector.matches(d))
}

/// Whether anything else that is none of Apple's is there for the flags.
fn elsewhere(global: &Global) -> bool {
    let selector = orchard_device::select::Selector { board: None, ..global.selector(None) };
    orchard_usb::list().unwrap_or_default().iter().any(|d| matches!(d.mode, Mode::Brom | Mode::Preloader | Mode::Fastboot | Mode::SamsungDownload) && selector.matches(d))
}

/// Where the flags name a Galaxy, or one waits in Samsung's download mode:
/// its loader is put on it, as approved, so that it restarts into fastboot.
/// Nothing is done for any other device.
pub fn first(ui: &Ui, global: &Global, args: &InstallArgs) -> Result<()> {
    let named = global.device.board.as_deref();
    let catalog = match named {
        Some(_) => Some(Catalog::open(&global.data_dir()?)?),
        None => None,
    };
    let galaxy = catalog.as_ref().zip(named).and_then(|(catalog, board)| catalog.board(board).ok()).is_some_and(|board| board.maker == "samsung");
    if galaxy && !elsewhere(global) {
        into_download(ui, global)?;
    }
    let Some(_) = in_download(global) else { return Ok(()) };
    let catalog = match catalog {
        Some(catalog) => catalog,
        None => Catalog::open(&global.data_dir()?)?,
    };
    orchard_flow::set_device_model(orchard_flow::Model::Galaxy);
    let phone = samsung::download_phone(global)?.ok_or_else(|| Error::new(Code::NoDevice, "the phone left download mode"))?;
    let board = samsung::board_for(&catalog, named)?;
    let loader = samsung::loader(&catalog, &board)?;
    let (_, body) = samsung::changes(loader, &board);
    if !args.yes && !ui.erases_all(&["Android's kernel".to_owned()], &[body]) {
        return Err(Error::new(Code::Refused, LEFT));
    }
    let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
    let say = |text: &str| ui.say(text);
    ui.now(&format!("Fetching {}", loader.name()));
    let image = samsung::image(global, &catalog, &store, &board, None, &say)?;
    ui.now(&format!("Putting {} on the phone, hold Volume Down if it doesn't restart into fastboot", loader.name()));
    samsung::put(loader, &image, &phone, &say)?;
    ui.done(&format!("{} is on the phone", loader.name()));
    Ok(())
}

/// The steps into Samsung's download mode, until a phone is there.
fn into_download(ui: &Ui, global: &Global) -> Result<()> {
    const TITLE: &str = "Put your Galaxy in download mode";
    let steps = samsung::steps();
    super::term::forget_typed();
    ui.step(TITLE, |room| numbered(&steps, room));
    while !elsewhere(global) {
        if ui.key(Duration::from_millis(250)) == Key::Leave {
            ui.step_over(TITLE, None);
            return Err(Error::new(Code::Refused, LEFT));
        }
    }
    ui.step_over(TITLE, Some("Ready"));
    Ok(())
}
