use crate::args::{DataCommand, Global};
use crate::output::{stderr_line, Output, Report};
use orchard_boards::data::{board_data, loaders};
use orchard_cache::store::Store;
use orchard_cache::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
struct Data {
    dir: String,
    /// `main` for the copy of orchard's main branch, `local` for `--data`.
    source: &'static str,
    commit: Option<String>,
    /// When the copy was last fetched or confirmed unchanged, in Unix seconds.
    checked: Option<u64>,
    /// Which m1n1 and Pongo are current, once that has been read.
    loaders: Option<loaders::Record>,
}

impl Report for Data {
    fn human(&self) -> Vec<u8> {
        let text = match (self.source, &self.commit) {
            ("main", Some(commit)) => format!("orchard main at {commit}\n{}\n", self.dir),
            ("main", None) => format!("orchard main\n{}\n", self.dir),
            _ => format!("local data\n{}\n", self.dir),
        };
        let mut text = text;
        if let Some(record) = &self.loaders {
            text.push_str(&format!("loaders of {}\n", record.release));
            for (name, loader) in &record.loaders {
                text.push_str(&format!("  {name} {}\n", loader.key));
            }
        }
        text.into_bytes()
    }
}

/// The board data to use now; main is asked for a newer copy, for the next
/// command, by a process of its own: most commands end long before the
/// answer is in.
pub fn resolve(explicit: Option<&Path>, store: &Store) -> Result<board_data::Data> {
    let data = board_data::resolve(explicit, store)?;
    if data.due() && !cfg!(test) {
        if let Ok(program) = std::env::current_exe() {
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            // A failure changes nothing: a later command asks again.
            let _ = Command::new(program)
                .arg("--cache")
                .arg(store.dir())
                .args(["data", "fetch-next"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
        }
    }
    Ok(data)
}

pub fn run(global: &Global, command: Option<&DataCommand>) -> Result<Output> {
    let store = Store::open(global.cache.as_deref())?;
    // An update refreshes the loaders' record with the board data; a look
    // shows the record that is there.
    let (data, loaders) = match command {
        Some(DataCommand::Update) => {
            // The recipes `build` runs are a copy of their own, of the
            // newest dev build; it follows once a build has fetched one.
            if orchard_build::snapshot::existing(&store).is_some() {
                orchard_build::snapshot::update(&store, &stderr_line)?;
            }
            // What the next start of a device uses.
            let (events, _) = std::sync::mpsc::channel();
            orchard_runtime::exec::Executor::new(None, store.dir(), events).update_tools()?;
            (board_data::update(&store)?, Some(loaders::update(&store)?))
        }
        Some(DataCommand::FetchNext) => {
            board_data::stage(&store)?;
            return Ok(Data { dir: store.dir().display().to_string(), source: "main", commit: None, checked: None, loaders: None }.into());
        }
        None => (
            resolve(global.data.as_deref(), &store)?,
            loaders::existing(&store),
        ),
    };
    let copy = data.copy.as_ref();
    Ok(Data {
        dir: data.dir.display().to_string(),
        source: if copy.is_some() { "main" } else { "local" },
        commit: copy.and_then(|c| c.commit.clone()),
        checked: copy.map(|c| c.checked),
        loaders,
    }
    .into())
}
