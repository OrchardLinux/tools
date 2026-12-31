//! The release the installer installs: always the current one, from the
//! index URL the window or `orchard install` is given. The index pins the release manifest by
//! hash; the manifest pins every file by hash. An installer that cannot read a
//! newer format says it is out of date.
use orchard_cache::{Code, Error, Result};

/// The manifest formats this installer reads.
const SCHEMA: i64 = 2;
/// The format of a release that says what installers before 0.5 don't know
/// (its boards, its own kernel, no account, its own way in): they read
/// [`SCHEMA`] only and end at this one as out of date, where they would
/// install such a root on any board, as a Linux distribution's.
const SCHEMA_NEWER: i64 = 3;

/// A file pinned by size and SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
    /// The unpacked size, for archives and images that state it.
    pub expanded_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub name: String,
    pub boards: Vec<String>,
    pub layer: Receipt,
}

/// The parts of a release manifest the installer uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub name: String,
    pub version: String,
    /// The account user the release creates; the installer asks for its
    /// password and PIN.
    pub account_user: Option<String>,
    /// Whether the release asks for a lock screen PIN (`pin` under
    /// `[install.account]`); without that table, as it always was.
    pub account_pin: bool,
    /// `[install.account]` as the release states it, for the install plan.
    pub account: Option<serde_json::Value>,
    /// The system has no account for the installer to set (`account = false`
    /// under `[install]`): it asks its owner itself, as Android does.
    pub no_account: bool,
    /// What "allow this computer in" means for the system (`access` under
    /// `[install]`).
    pub access: Access,
    /// A file the started system makes once it is ready (`ready` under
    /// `[install]`, below /run): Omarchy A's PIN screen record. The
    /// installer shows "is ready" when the system says so.
    pub ready: Option<String>,
    /// The boot entry's kernel command line, when the release sets one.
    pub cmdline: Option<String>,
    /// The root's package manager (`pacman`, `apk`, `dpkg` or `rpm`), for its kernel package.
    pub base: String,
    /// The least space the system installs in, its root partition (`minimum_bytes`
    /// under `[install]`); the installer adds the boot partition. None: the
    /// release declares none, and needs 10 GB in all (orchard
    /// docs/distribution-contract.md, Space a system needs).
    pub minimum_bytes: Option<u64>,
    /// The space recommended for the system in all (`recommended_bytes`);
    /// below it the installer asks before it goes on.
    pub recommended_bytes: Option<u64>,
    pub root: Receipt,
    pub root_map: Receipt,
    /// The loaders the release was built with, where it names them. An
    /// older 32-bit release's `[cascadia]` table (Project Cascadia's loader
    /// per board) is left out: no route starts it any more.
    pub pongo: Option<Receipt>,
    pub m1n1: Option<Receipt>,
    /// A 32-bit board's m1n1 Mach-O, by board.
    pub m1n1_armv7: std::collections::BTreeMap<String, Receipt>,
    /// The install tools, where the release still carries them; the
    /// installer takes them from the chosen Orchard's build.
    pub install_tools: Option<Receipt>,
    /// The boot logo m1n1 shows, when the release has one.
    pub logo: Option<Receipt>,
    /// The board data the release was built with (orchard's `devices/`,
    /// `chips/`, `platforms/` …), when the release ships it.
    pub board_data: Option<Receipt>,
    pub platforms: Vec<Platform>,
    /// The root's architecture (`aarch64`, `armv7`), where the manifest
    /// names it.
    pub architecture: Option<String>,
    /// The boards the root is for (`boards`), where it isn't for every board
    /// of its architecture: an image with one device's own kernel and
    /// drivers. Empty: every board.
    pub boards: Vec<String>,
}

/// What the installer's "allow this computer in" gives a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Access {
    /// This computer's SSH keys, for the account.
    #[default]
    Ssh,
    /// Android's USB debugging, with this computer's adb key.
    Adb,
}

impl Release {
    /// Whether the system finishes its own install (`[install] base =
    /// "none"`, orchard's docs/distribution-contract.md): no Linux with a
    /// package manager (Android). It brings its own kernel and finishing
    /// program, and is not started by the install: the device restarts.
    pub fn finishes_itself(&self) -> bool {
        self.base == "none"
    }

    /// Whether the root is for `board`, as far as `boards` says.
    pub fn has_board(&self, board: &str) -> bool {
        self.boards.is_empty() || self.boards.iter().any(|b| b == board)
    }

    /// The least root partition: the declared minimum, or 10 GB in all.
    pub fn root_floor(&self) -> u64 {
        crate::install_plan::root_floor(self.minimum_bytes)
    }

    /// Whether the release's root is a 32-bit one: the architecture it
    /// names, else a platform board `arm_board` calls 32-bit. One that names none of these is a 64-bit release.
    pub fn is_armv7(&self, arm_board: impl Fn(&str) -> bool) -> bool {
        match self.architecture.as_deref() {
            Some(architecture) => architecture == "armv7",
            None => self.platforms.iter().flat_map(|p| &p.boards).any(|b| arm_board(b)),
        }
    }

    /// The install tools to boot with.
    pub fn install_tools(&self) -> Result<&Receipt> {
        self.install_tools.as_ref().ok_or_else(|| Error::new(Code::NotFound, format!("{} {} names no install tools", self.name, self.version)))
    }

    /// The platform that covers a board.
    pub fn platform_for(&self, board: &str) -> Option<&Platform> {
        self.platforms.iter().find(|p| p.boards.iter().any(|b| b == board))
    }

    /// The board-specific 32-bit m1n1 this release was built with.
    pub fn m1n1_armv7_for(&self, board: &str) -> Option<&Receipt> {
        self.m1n1_armv7.get(board)
    }

    /// Takes `platform` as it is given in place of the release's own of
    /// that name, or beside the others when the release has none: a layer
    /// built on this computer, for the boards it was built for. A board it
    /// names is no longer another platform's.
    pub fn set_platform(&mut self, platform: Platform) {
        self.platforms.retain(|p| p.name != platform.name);
        for other in &mut self.platforms {
            other.boards.retain(|board| !platform.boards.contains(board));
        }
        self.platforms.push(platform);
    }
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

fn table<'a>(doc: &'a toml::Table, key: &str) -> Result<&'a toml::Table> {
    doc.get(key).and_then(toml::Value::as_table).ok_or_else(|| format_error(format!("no [{key}]")))
}

fn string(doc: &toml::Table, key: &str) -> Result<String> {
    doc.get(key)
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format_error(format!("no {key}")))
}

/// Where a manifest's `file` names resolve: the directory the manifest came
/// from, as a URL (`https://…/download/` or `file:///…/`).
pub fn base_of(url: &str) -> &str {
    &url[..url.rfind('/').map_or(0, |i| i + 1)]
}

/// The location of an entry: its `url`, or its `file` name next to the
/// manifest. A name is a plain file name, never a path.
fn location(doc: &toml::Table, base: &str) -> Result<String> {
    if let Some(url) = doc.get("url").and_then(toml::Value::as_str) {
        return Ok(url.to_owned());
    }
    let file = string(doc, "file").map_err(|_| format_error("an entry has neither url nor file"))?;
    let plain = !file.is_empty() && !file.starts_with('.') && !file.contains(['/', '\\']);
    if !plain {
        return Err(format_error(format!("not a plain file name: {file}")));
    }
    Ok(format!("{base}{file}"))
}

/// A file entry (`file` below `base`, or `url`, with `bytes` and `sha256`)
/// of another orchard document, such as its platform index.
pub fn receipt_in(doc: &toml::Table, base: &str) -> Result<Receipt> {
    receipt(doc, base)
}

fn receipt(doc: &toml::Table, base: &str) -> Result<Receipt> {
    let bytes = doc.get("bytes").and_then(toml::Value::as_integer).ok_or_else(|| format_error("no bytes"))?;
    let sha256 = string(doc, "sha256")?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format_error("sha256 is not 64 hex digits"));
    }
    let expanded_bytes = doc.get("expanded_bytes").and_then(toml::Value::as_integer).map(|n| n as u64);
    Ok(Receipt { url: location(doc, base)?, bytes: bytes as u64, sha256: sha256.to_ascii_lowercase(), expanded_bytes })
}

fn parse(text: &str, kind: &str) -> Result<toml::Table> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| format_error(e.message().to_owned()))?;
    let schema = doc.get("schema").and_then(toml::Value::as_integer);
    if schema != Some(SCHEMA) && !(kind == "orchard.install" && schema == Some(SCHEMA_NEWER)) {
        return Err(format_error("this installer is out of date: download the current one"));
    }
    if doc.get("kind").and_then(toml::Value::as_str) != Some(kind) {
        return Err(format_error(format!("expected a {kind} document")));
    }
    Ok(doc)
}

/// Whether a document is a release's own manifest, which can be given in
/// place of the index that pins one.
pub fn is_release(text: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .is_ok_and(|doc| doc.get("kind").and_then(toml::Value::as_str) == Some("orchard.install"))
}

/// The release manifest the index pins; `base` is where the index came from.
pub fn parse_index(text: &str, base: &str) -> Result<Receipt> {
    receipt(table(&parse(text, "orchard.index")?, "release")?, base)
}

/// What the installer says when a release has no root for the 32-bit boards.
pub const NO_ARMV7: &str = "this release has no system for the 32-bit boards";

/// The error for a release without a root for the 32-bit boards.
pub fn no_armv7() -> Error {
    format_error(NO_ARMV7)
}

/// The manifest an index pins for the 32-bit boards, as orchard's reader
/// picks it: `[releases.armv7]`, or without one `[release]`, which in an
/// index of one release is that release whatever its architecture. The
/// flag says the manifest came from `[release]`: the caller takes it only
/// when the manifest is a 32-bit one ([`Release::is_armv7`]).
pub fn parse_index_arm(text: &str, base: &str) -> Result<(Receipt, bool)> {
    let doc = parse(text, "orchard.index")?;
    match doc.get("releases").and_then(|r| r.get("armv7")).and_then(toml::Value::as_table) {
        Some(row) => Ok((receipt(row, base)?, false)),
        None => Ok((receipt(table(&doc, "release")?, base)?, true)),
    }
}

pub fn parse_release(text: &str, base: &str) -> Result<Release> {
    let doc = parse(text, "orchard.install")?;
    let receipt = |doc: &toml::Table| receipt(doc, base);
    let root = table(&doc, "root")?;
    let mut platforms = Vec::new();
    // A release from before the installer took them from the chosen
    // Orchard still names its platforms; one that doesn't is just its root.
    let no_platforms = toml::Table::new();
    let rows = doc.get("platforms").and_then(toml::Value::as_table).unwrap_or(&no_platforms);
    for (name, row) in rows {
        let row = row.as_table().ok_or_else(|| format_error("a platform is not a table"))?;
        let boards = row
            .get("boards")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        platforms.push(Platform { name: name.clone(), boards, layer: receipt(table(row, "layer")?)? });
    }
    let account_user = doc
        .get("install")
        .and_then(|i| i.get("account"))
        .and_then(|a| a.get("user"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let account = doc
        .get("install")
        .and_then(|i| i.get("account"))
        .and_then(|a| serde_json::to_value(a).ok());
    let account_pin = account.as_ref().and_then(|a| a.get("pin")).and_then(serde_json::Value::as_bool).unwrap_or(true);
    let cmdline = doc.get("cmdline").and_then(toml::Value::as_str).map(str::to_owned);
    let boards = match doc.get("boards") {
        None => Vec::new(),
        Some(value) => {
            let named: Option<Vec<String>> = value.as_array().map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_owned)).collect());
            match named {
                Some(named) if !named.is_empty() && named.len() == value.as_array().map_or(0, Vec::len) => named,
                _ => return Err(Error::new(Code::Format, "boards must be a list of board names")),
            }
        }
    };
    let ready = match doc.get("install").and_then(|i| i.get("ready")) {
        None => None,
        Some(value) => {
            let path = value.as_str().unwrap_or_default();
            let plain = path.strip_prefix("/run/").is_some_and(|rest| {
                !rest.is_empty() && rest.len() <= 128 && rest.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
                    && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
            });
            if !plain {
                return Err(Error::new(Code::Format, "[install] ready must be a plain path below /run"));
            }
            Some(path.to_owned())
        }
    };
    // Whole bytes; anything else is a release this installer can't trust to say it.
    let bytes = |key: &str| -> Result<Option<u64>> {
        match doc.get("install").and_then(|i| i.get(key)) {
            None => Ok(None),
            Some(value) => match value.as_integer() {
                Some(n) if n > 0 => Ok(Some(n as u64)),
                _ => Err(Error::new(Code::Format, format!("[install] {key} must be a positive number of bytes"))),
            },
        }
    };
    let (minimum_bytes, recommended_bytes) = (bytes("minimum_bytes")?, bytes("recommended_bytes")?);
    let base = doc
        .get("install")
        .and_then(|i| i.get("base"))
        .and_then(toml::Value::as_str)
        .unwrap_or("pacman")
        .to_owned();
    let no_account = doc.get("install").and_then(|i| i.get("account")).and_then(toml::Value::as_bool) == Some(false);
    let (account, account_user) = if no_account { (None, None) } else { (account, account_user) };
    let account_pin = account_pin && !no_account;
    let access = match doc.get("install").and_then(|i| i.get("access")).map(|a| a.as_str()) {
        None | Some(Some("ssh")) => Access::Ssh,
        Some(Some("adb")) => Access::Adb,
        Some(_) => return Err(Error::new(Code::Format, "[install] access must be \"ssh\" or \"adb\"")),
    };
    // What an older installer would pass over is said under the newer
    // schema only, which ends it.
    let said: Vec<&str> = [
        (doc.contains_key("boards"), "boards"),
        (base == "none", "base = \"none\""),
        (no_account, "account = false"),
        (doc.get("install").is_some_and(|i| i.get("access").is_some()), "access"),
    ]
    .into_iter()
    .filter_map(|(said, what)| said.then_some(what))
    .collect();
    if !said.is_empty() && doc.get("schema").and_then(toml::Value::as_integer) != Some(SCHEMA_NEWER) {
        return Err(Error::new(Code::Format, format!("a release with {} says schema = 3", said.join(", "))));
    }
    Ok(Release {
        base,
        minimum_bytes,
        recommended_bytes,
        account,
        no_account,
        access,
        cmdline,
        ready,
        name: string(&doc, "name")?,
        version: string(&doc, "version")?,
        account_user,
        account_pin,
        root: receipt(root)?,
        root_map: receipt(table(root, "map")?)?,
        pongo: doc.get("pongo").and_then(toml::Value::as_table).map(receipt).transpose()?,
        m1n1: doc.get("m1n1").and_then(toml::Value::as_table).map(receipt).transpose()?,
        m1n1_armv7: doc
            .get("m1n1_armv7")
            .and_then(toml::Value::as_table)
            .map(|boards| {
                boards
                    .iter()
                    .filter_map(|(board, row)| row.as_table().map(|row| receipt(row).map(|r| (board.clone(), r))))
                    .collect::<Result<_>>()
            })
            .transpose()?
            .unwrap_or_default(),
        install_tools: doc.get("install_tools").and_then(toml::Value::as_table).map(receipt).transpose()?,
        logo: doc.get("logo").and_then(toml::Value::as_table).map(receipt).transpose()?,
        board_data: doc.get("board_data").and_then(toml::Value::as_table).map(receipt).transpose()?,
        platforms,
        architecture: doc.get("architecture").and_then(toml::Value::as_str).map(str::to_owned),
        boards,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "2e5e307cf71da8ac6222507d7f61a044cfe2e04ff6d31bb998b44a9c19a16f51";

    fn r(name: &str) -> String {
        format!("\"url\" = \"https://example/{name}\"\n\"bytes\" = 10\n\"sha256\" = \"{H}\"\n")
    }

    fn release() -> String {
        format!(
            "\"schema\" = 2\n\"kind\" = \"orchard.install\"\n\"name\" = \"Omarchy A\"\n\"version\" = \"0.3.2\"\n\
             [install.account]\n\"user\" = \"tablet\"\n\
             [root]\n{}[root.map]\n{}[pongo]\n{}[m1n1]\n{}[install_tools]\n{}\
             [platforms.\"apple-16k\"]\n\"boards\" = [\"j71b\", \"j72b\"]\n[platforms.\"apple-16k\".layer]\n{}",
            r("root.blocks.zst"),
            r("root.map.json"),
            r("pongo.bin"),
            r("m1n1.bin"),
            r("install-tools.tar.gz"),
            r("platform-apple-16k.tar.gz")
        )
    }

    /// A release that is only its root: the installer takes the rest from
    /// the chosen Orchard.
    #[test]
    fn a_system_may_finish_itself_have_no_account_take_usb_debugging_and_be_for_some_boards() {
        // Each on its own.
        let release = || release().replace("\"schema\" = 2", "\"schema\" = 3");
        let own = release().replacen("[install.account]", "\"boards\" = [\"n41\"]\n[install]\n\"base\" = \"none\"\n[install.account]", 1);
        let rel = parse_release(&own, "https://x/").unwrap();
        assert!(rel.finishes_itself() && !rel.no_account && rel.account.is_some() && rel.access == Access::Ssh);
        assert!(rel.has_board("n41") && !rel.has_board("n42"));
        let android = release().replacen("[install.account]\n\"user\" = \"tablet\"\n", "[install]\n\"base\" = \"none\"\n\"account\" = false\n\"access\" = \"adb\"\n", 1);
        let rel = parse_release(&android, "https://x/").unwrap();
        assert!(rel.finishes_itself() && rel.no_account && rel.access == Access::Adb);
        assert!(rel.account.is_none() && rel.account_user.is_none() && !rel.account_pin);
        let every = parse_release(&release(), "https://x/").unwrap();
        assert!(!every.finishes_itself() && !every.no_account && every.has_board("n42") && every.account.is_some());
        let telnet = release().replacen("[install.account]", "[install]\n\"access\" = \"telnet\"\n[install.account]", 1);
        assert!(parse_release(&telnet, "https://x/").is_err());
        for bad in ["\"boards\" = []", "\"boards\" = \"n41\"", "\"boards\" = [\"n41\", 5]"] {
            let text = release().replacen("[install.account]", &format!("{bad}\n[install.account]"), 1);
            assert!(parse_release(&text, "https://x/").is_err(), "{bad}");
        }
    }

    /// An installer from before these keys reads schema 2 alone and would
    /// pass them over: they are said under schema 3, which ends it, and
    /// refused under schema 2. A release without them is read under both.
    #[test]
    fn what_older_installers_dont_know_is_said_under_schema_3_only() {
        let third = |text: &str| text.replace("\"schema\" = 2", "\"schema\" = 3");
        assert!(parse_release(&third(&release()), "https://x/").is_ok());
        for (said, text) in [
            ("boards", release().replacen("[install.account]", "\"boards\" = [\"n41\"]\n[install.account]", 1)),
            ("base = \"none\"", release().replacen("[install.account]", "[install]\n\"base\" = \"none\"\n[install.account]", 1)),
            ("account = false", release().replacen("[install.account]\n\"user\" = \"tablet\"\n", "[install]\n\"account\" = false\n", 1)),
            ("access", release().replacen("[install.account]", "[install]\n\"access\" = \"ssh\"\n[install.account]", 1)),
        ] {
            assert_eq!(parse_release(&text, "https://x/").unwrap_err().to_string(), format!("a release with {said} says schema = 3"), "{said}");
            assert!(parse_release(&third(&text), "https://x/").is_ok(), "{said}");
        }
        // An index has no newer format.
        let index = format!("\"schema\" = 3\n\"kind\" = \"orchard.index\"\n[release]\n{}", r("release.toml"));
        assert!(parse_index(&index, "https://x/").unwrap_err().to_string().contains("out of date"));
    }

    #[test]
    fn a_release_may_be_just_its_root() {
        let text = format!(
            "\"schema\" = 2\n\"kind\" = \"orchard.install\"\n\"name\" = \"Omarchy A\"\n\"version\" = \"0.5.0\"\n[root]\n{}[root.map]\n{}",
            r("root.blocks.zst"),
            r("root.map.json")
        );
        let rel = parse_release(&text, "https://x/").unwrap();
        assert!(rel.platforms.is_empty() && rel.install_tools.is_none() && rel.pongo.is_none());
        assert!(rel.install_tools().is_err());
        assert!(parse_release(&release(), "https://x/").unwrap().install_tools().is_ok());
    }

    /// The space the system needs, as `[install]` states it; a release
    /// without it needs 10 GB in all.
    #[test]
    fn a_release_states_the_space_it_needs() {
        let rel = parse_release(&release(), "https://x/").unwrap();
        assert_eq!((rel.minimum_bytes, rel.recommended_bytes), (None, None));
        assert_eq!(rel.root_floor() + crate::install_plan::BOOT_BYTES, 10_000_000_000);
        let sized = release().replace("[install.account]", "[install]\n\"minimum_bytes\" = 6000000000\n\"recommended_bytes\" = 16000000000\n[install.account]");
        let rel = parse_release(&sized, "https://x/").unwrap();
        assert_eq!((rel.minimum_bytes, rel.recommended_bytes, rel.root_floor()), (Some(6_000_000_000), Some(16_000_000_000), 6_000_000_000));
        for bad in ["0", "-1", "\"6 GB\"", "6.5"] {
            let text = release().replace("[install.account]", &format!("[install]\n\"minimum_bytes\" = {bad}\n[install.account]"));
            assert!(parse_release(&text, "https://x/").is_err(), "{bad}");
        }
    }

    #[test]
    fn index_pins_the_release_manifest() {
        let text = format!("\"schema\" = 2\n\"kind\" = \"orchard.index\"\n[release]\n{}", r("release.toml"));
        assert_eq!(parse_index(&text, "https://x/").unwrap().url, "https://example/release.toml");
        assert!(!is_release(&text) && is_release(&release()) && !is_release("not toml ["));
    }

    /// A 32-bit board takes `[releases.armv7]` of an index with two roots,
    /// and `[release]` of an index of one, to be checked against its
    /// manifest.
    #[test]
    fn a_32_bit_board_takes_the_armv7_entry_or_the_one_release() {
        let head = "\"schema\" = 2\n\"kind\" = \"orchard.index\"\n";
        let dual = format!("{head}[release]\n{}[releases.armv7]\n{}", r("release.toml"), r("release-armv7.toml"));
        assert_eq!(parse_index(&dual, "https://x/").unwrap().url, "https://example/release.toml");
        let (arm, check) = parse_index_arm(&dual, "https://x/").unwrap();
        assert_eq!((arm.url.as_str(), check), ("https://example/release-armv7.toml", false));
        let single = format!("{head}[release]\n{}", r("release.toml"));
        let (one, check) = parse_index_arm(&single, "https://x/").unwrap();
        assert_eq!((one.url.as_str(), check), ("https://example/release.toml", true));
    }

    #[test]
    fn a_release_is_32_bit_by_its_architecture_or_boards() {
        let mut rel = parse_release(&release(), "https://x/").unwrap();
        assert!(rel.architecture.is_none() && !rel.is_armv7(|_| false));
        assert!(rel.is_armv7(|board| board == "j72b"));
        rel.architecture = Some("aarch64".into());
        assert!(!rel.is_armv7(|_| true));
        let named = release().replacen("[install.account]", "\"architecture\" = \"armv7\"\n[install.account]", 1);
        let rel = parse_release(&named, "https://x/").unwrap();
        assert_eq!(rel.architecture.as_deref(), Some("armv7"));
        assert!(rel.is_armv7(|_| false));
        // An older 32-bit release's Cascadia loaders still read, and leave
        // the boards to say it.
        let loaders = format!("{}[cascadia.n94]\n{}", release(), r("cascadia-n94.bin"));
        let old = parse_release(&loaders, "https://x/").unwrap();
        assert!(!old.is_armv7(|_| false) && old.is_armv7(|board| board == "j72b"));
    }

    #[test]
    fn release_lists_every_file_and_the_boards_platform() {
        let rel = parse_release(&release(), "https://x/").unwrap();
        assert_eq!((rel.name.as_str(), rel.version.as_str()), ("Omarchy A", "0.3.2"));
        assert_eq!(rel.account_user.as_deref(), Some("tablet"));
        assert!(rel.account_pin);
        let no_pin = release().replace("\"user\" = \"tablet\"\n", "\"user\" = \"tablet\"\n\"pin\" = false\n");
        assert!(!parse_release(&no_pin, "https://x/").unwrap().account_pin);
        assert_eq!(rel.ready, None);
        let ready = release().replace("[install.account]", "[install]\n\"ready\" = \"/run/omarchy-session/ready.json\"\n[install.account]");
        assert_eq!(parse_release(&ready, "https://x/").unwrap().ready.as_deref(), Some("/run/omarchy-session/ready.json"));
        assert!(parse_release(&ready.replace("/run/omarchy-session", "/etc"), "https://x/").is_err());
        assert_eq!(rel.platform_for("j71b").unwrap().layer.url, "https://example/platform-apple-16k.tar.gz");
        assert!(rel.platform_for("j71").is_none());
        let arm = release().replace("[install_tools]", &format!("[m1n1_armv7.n42]\n{}[install_tools]", r("m1n1-armv7-n42.macho")));
        let arm = parse_release(&arm, "https://x/").unwrap();
        assert_eq!(arm.m1n1_armv7_for("n42").map(|r| r.url.as_str()), Some("https://example/m1n1-armv7-n42.macho"));
        assert!(arm.m1n1_armv7_for("p105").is_none());
    }

    fn local(name: &str, boards: &[&str]) -> Platform {
        Platform {
            name: name.into(),
            boards: boards.iter().map(|b| (*b).to_owned()).collect(),
            layer: Receipt { url: format!("file:///cache/platform-{name}.tar.gz"), bytes: 7, sha256: H.into(), expanded_bytes: Some(70) },
        }
    }

    #[test]
    fn a_local_layer_takes_the_place_of_the_platforms_own() {
        let mut rel = parse_release(&release(), "https://x/").unwrap();
        // The board data knows a board the release does not list yet.
        let mine = local("apple-16k", &["j71b", "j72b", "j171"]);
        rel.set_platform(mine.clone());
        assert_eq!(rel.platforms, [mine.clone()]);
        for board in ["j71b", "j171"] {
            assert_eq!(rel.platform_for(board), Some(&mine), "{board}");
        }
        assert_eq!(rel.platform_for("j171").unwrap().layer.url, "file:///cache/platform-apple-16k.tar.gz");
        assert!(rel.platform_for("n841").is_none());
    }

    #[test]
    fn a_local_layer_of_a_platform_the_release_lacks_is_added() {
        let mut rel = parse_release(&release(), "https://x/").unwrap();
        // One of its boards was the published platform's before.
        let mine = local("apple-a12", &["n841", "j72b"]);
        rel.set_platform(mine.clone());
        assert_eq!(rel.platforms.len(), 2);
        assert_eq!(rel.platform_for("n841"), Some(&mine));
        assert_eq!(rel.platform_for("j72b"), Some(&mine));
        assert_eq!(rel.platform_for("j71b").unwrap().layer.url, "https://example/platform-apple-16k.tar.gz");
    }

    #[test]
    fn a_newer_format_says_the_installer_is_out_of_date() {
        let text = release().replace("\"schema\" = 2", "\"schema\" = 4");
        assert!(parse_release(&text, "https://x/").unwrap_err().to_string().contains("out of date"));
    }

    #[test]
    fn file_names_resolve_next_to_the_manifest() {
        let text = release().replace("\"url\" = \"https://example/pongo.bin\"", "\"file\" = \"pongo.bin\"");
        let rel = parse_release(&text, "file:///builds/dev/").unwrap();
        assert_eq!(rel.pongo.unwrap().url, "file:///builds/dev/pongo.bin");
        let bad = release().replace("\"url\" = \"https://example/pongo.bin\"", "\"file\" = \"../pongo.bin\"");
        assert!(parse_release(&bad, "file:///builds/dev/").is_err());
        assert_eq!(base_of("https://h/a/b/index.toml"), "https://h/a/b/");
    }

    #[test]
    fn board_data_is_optional_and_pinned_like_the_rest() {
        assert!(parse_release(&release(), "https://x/").unwrap().board_data.is_none());
        let with = format!("{}[board_data]\n{}", release(), r("board-data.tar.gz"));
        let rel = parse_release(&with, "https://x/").unwrap();
        assert_eq!(rel.board_data.unwrap().url, "https://example/board-data.tar.gz");
    }

    #[test]
    fn a_broken_hash_is_refused() {
        assert!(parse_release(&release().replacen(H, "abc", 1), "https://x/").is_err());
    }
}
