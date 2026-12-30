//! Files from a firmware archive (IPSW): its own members, or files inside
//! the filesystem of one of its disk images.
use super::apfs::{self, Container};
use super::archive::Archive;
use super::disk_image::DiskImage;
use super::encrypted_image::Encrypted;
use super::hfs;
use super::samsung::FusFile;
use super::samsung_member::{self, Cached, Place};
use crate::catalog::{Board, Catalog, Input, Ipsw, Kind, Location, PublicKey, Recipe};
use orchard_cache::http::Http;
use orchard_cache::source::{FileSource, Paged, Slice, Source};
use orchard_cache::store::{sha256, Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::apfs::DirEntry;
use orchard_formats::build_manifest::{Identity, Manifest};
use orchard_formats::{encrcdsa, img3, kernelcache, udif};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long to wait for the server before giving up on a request.
const TIMEOUT: Duration = Duration::from_secs(30);
const MANIFEST: &str = "BuildManifest.plist";
const MAX_MANIFEST: u64 = 16 << 20;
/// Pages a system file read in parts is fetched in, and how many bytes of
/// them are kept. Compressed disk image chunks are kept decoded below this.
const PAGE: usize = 64 << 10;
const PAGES: usize = 32 << 20;

/// Where a file lives inside a firmware's disk images.
#[derive(Debug, Clone, Copy)]
pub struct ImagePath<'a> {
    /// The board, such as `n71ap`. May be left out when the firmware covers
    /// only one board.
    pub board: Option<&'a str>,
    /// The manifest component holding the disk image, such as `OS`.
    pub component: &'a str,
    /// The volume name. May be left out when the image has one volume.
    pub volume: Option<&'a str>,
    pub path: &'a str,
}

/// What a user named as a firmware: a URL or file, or a board and its recipe.
pub enum Target {
    Location(String),
    Board { board: Box<Board>, recipe: Recipe },
}

impl Target {
    /// Reads an `https://` URL, a local file, or a board name from the orchard
    /// data (with that board's `kind` recipe). `data` gives the data directory
    /// and is only called for a board name. Opens nothing.
    pub fn resolve(
        spec: &str,
        data: impl FnOnce() -> Result<PathBuf>,
        kind: Kind,
    ) -> Result<Target> {
        if spec.contains(['/', ':', '.']) || Path::new(spec).exists() {
            return Ok(Target::Location(spec.to_owned()));
        }
        let board = Catalog::open(&data()?)?.board(spec)?;
        let recipe = board.recipe(kind)?;
        Ok(Target::Board {
            board: Box::new(board),
            recipe,
        })
    }

    pub fn open(&self) -> Result<Firmware> {
        match self {
            Target::Location(location) => Firmware::open(location),
            Target::Board { board, recipe } => {
                let mut firmware = Firmware::open_recipe(recipe)?;
                firmware.add_keys(public_keys(board, recipe, &recipe.ipsw));
                Ok(firmware)
            }
        }
    }

    pub fn board(&self) -> Option<&Board> {
        match self {
            Target::Board { board, .. } => Some(board),
            Target::Location(_) => None,
        }
    }
}

/// A board's recipe inputs, taken from the cache where possible. A firmware
/// (the recipe's, or another restore image an input names) is opened only
/// when an input from it is missing, and then only once.
pub struct Inputs<'a> {
    store: &'a Store,
    board: &'a Board,
    recipe: &'a Recipe,
    /// Opened firmwares by URL.
    firmware: HashMap<String, Firmware>,
    /// The recipe's Samsung firmware, once opened.
    samsung: Option<Archive<Cached<FusFile>>>,
}

/// A firmware and the system files wanted from it, with their input names.
type SystemInputs<'a> = (&'a Ipsw, Vec<(&'a str, &'a Input)>);

/// An input's bytes, and whether they came from the cache.
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub cached: bool,
}

impl<'a> Inputs<'a> {
    pub fn new(store: &'a Store, board: &'a Board, recipe: &'a Recipe) -> Inputs<'a> {
        Inputs {
            store,
            board,
            recipe,
            firmware: HashMap::new(),
            samsung: None,
        }
    }

    /// An input of a Samsung recipe, read from Samsung's server.
    fn samsung(&mut self, member: &str, place: &Place, limit: u64) -> Result<Vec<u8>> {
        let wanted: u64 = place.ranges.iter().map(|r| r.1).sum();
        if wanted > limit {
            return Err(Error::new(
                Code::TooLarge,
                "the file exceeds the size limit",
            ));
        }
        if self.samsung.is_none() {
            let pin = self.recipe.samsung.as_ref().ok_or_else(|| {
                Error::new(
                    Code::Format,
                    "a Samsung file in a recipe without a Samsung firmware",
                )
            })?;
            let file = FusFile::open(self.store, pin, TIMEOUT)?;
            // Decoding from a place reads its stretch once; a few pages are
            // kept for the next file near it.
            self.samsung = Some(Archive::open(Cached::new(file, 64))?);
        }
        let archive = self.samsung.as_mut().expect("just opened");
        let (entry, start) = archive.member(member)?;
        let mut bytes = Slice::new(archive.source(), start, entry.compressed_size)?;
        samsung_member::read(&mut bytes, place).context(member)
    }

    /// An input's bytes when the cache has them whole, without fetching.
    pub fn cached(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        let input = self.input(name)?;
        let bytes = self.store.get(&self.key(input))?;
        if bytes.as_ref().is_some_and(|b| b.len() as u64 > limit) {
            return Err(
                Error::new(Code::TooLarge, "cached input exceeds size limit").context(name),
            );
        }
        Ok(bytes)
    }

    /// System files of the recipe's firmware, each a source that fetches
    /// only the parts of the disk image holding what is read from it, kept
    /// in pages: for files too large to fetch whole, of which a few MB are
    /// needed. Their SHA-256, if the recipe has one, is not checked; the
    /// outputs made from them are.
    pub fn open_system(&mut self, names: &[&str]) -> Result<Vec<Paged<SystemFile<'_>>>> {
        let mut paths = Vec::new();
        for name in names {
            match &self.input(name)?.location {
                Location::System(path) => paths.push(format!("/{path}")),
                other => {
                    return Err(Error::new(
                        Code::InvalidInput,
                        format!("only system files are read in parts, not {other}"),
                    )
                    .context(format!("input {name}")))
                }
            }
        }
        let (board, recipe) = (self.board, self.recipe);
        let firmware = self.firmware(&recipe.ipsw)?;
        let class = firmware
            .manifest
            .identity_for(board.chip, board.board)?
            .device_class
            .clone();
        let at = ImagePath {
            board: Some(&class),
            component: "OS",
            volume: None,
            path: "/",
        };
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        Ok(firmware
            .open_files(&at, &paths)?
            .into_iter()
            .map(|file| Paged::new(file, PAGE, PAGES))
            .collect())
    }

    /// The opened firmware of `ipsw`, with the keys the recipe and the
    /// board's data publish for it.
    fn firmware(&mut self, ipsw: &Ipsw) -> Result<&mut Firmware> {
        if !self.firmware.contains_key(&ipsw.url) {
            let mut firmware = Firmware::open_ipsw(ipsw)?;
            firmware.use_cache(self.store.dir());
            firmware.add_keys(public_keys(self.board, self.recipe, ipsw));
            self.firmware.insert(ipsw.url.clone(), firmware);
        }
        Ok(self.firmware.get_mut(&ipsw.url).expect("just inserted"))
    }

    fn input(&self, name: &str) -> Result<&'a Input> {
        self.recipe.inputs.get(name).ok_or_else(|| {
            Error::new(Code::NotFound, "not in the recipe").context(format!("input {name}"))
        })
    }

    /// The cache key of an input: its hash, or without one its place.
    fn key(&self, input: &Input) -> Key {
        match &input.sha256 {
            Some(hex) => Key::Sha256(hex.clone()),
            None => Key::Origin(format!(
                "ipsw {}, {}",
                self.ipsw(input).sha256,
                input.location
            )),
        }
    }

    /// The firmware an input comes from.
    fn ipsw(&self, input: &'a Input) -> &'a Ipsw {
        match &input.location {
            Location::Kernelcache {
                restore: Some(restore),
                ..
            }
            | Location::SystemRange {
                restore: Some(restore),
                ..
            }
            | Location::MemberOf { restore, .. } => restore,
            _ => &self.recipe.ipsw,
        }
    }

    pub fn get(&mut self, name: &str, limit: u64) -> Result<Fetched> {
        let input = self.input(name)?;
        let ipsw = self.ipsw(input);
        // Without a recorded hash, the file is known by the IPSW it comes
        // from and its place in it.
        let key = self.key(input);
        if let Some(bytes) = self.store.get(&key)? {
            if bytes.len() as u64 > limit {
                return Err(
                    Error::new(Code::TooLarge, "cached input exceeds size limit").context(name),
                );
            }
            return Ok(Fetched {
                bytes,
                cached: true,
            });
        }
        let board = self.board;
        let bytes = match &input.location {
            Location::Samsung { member, place, .. } => {
                let bytes = self.samsung(member, place, limit).context(name)?;
                let actual = sha256(&bytes);
                if Some(&actual) != input.sha256.as_ref() {
                    return Err(Error::new(
                        Code::Format,
                        format!("SHA-256 is {actual}, the recipe pins {:?}", input.sha256),
                    )
                    .context(name));
                }
                bytes
            }
            _ => self.firmware(ipsw)?.input(name, input, board, limit)?,
        };
        self.store.put(&key, &bytes)?;
        Ok(Fetched {
            bytes,
            cached: false,
        })
    }

    /// Brings the system files among `names` that the cache lacks into it,
    /// all of one firmware's through its image opened once: opening it over
    /// the network and finding the way to a file takes seconds, whatever the
    /// file's size. `heard` is told after each. Other inputs are left to
    /// [`Inputs::get`], which reads what is here from the cache.
    pub fn prefetch(
        &mut self,
        names: &[&str],
        limit: u64,
        heard: &mut dyn FnMut(),
    ) -> Result<()> {
        for (ipsw, inputs) in self.missing_system_files(names)? {
            let (store, board) = (self.store, self.board);
            let keys: HashMap<&str, Key> = inputs
                .iter()
                .map(|(name, input)| (*name, self.key(input)))
                .collect();
            self.firmware(ipsw)?
                .system_inputs(&inputs, board, limit, &mut |name, bytes| {
                    store.put(&keys[name], bytes)?;
                    heard();
                    Ok(())
                })?;
        }
        Ok(())
    }

    /// How many files [`Inputs::prefetch`] would fetch of `names`.
    pub fn to_prefetch(&self, names: &[&str]) -> Result<usize> {
        let missing = self.missing_system_files(names)?;
        Ok(missing.iter().map(|(_, inputs)| inputs.len()).sum())
    }

    /// The system files among `names` that the cache lacks, each content
    /// once, by the firmware they come from.
    fn missing_system_files(&self, names: &[&str]) -> Result<Vec<SystemInputs<'a>>> {
        let mut seen = HashSet::new();
        let mut missing: Vec<SystemInputs<'a>> = Vec::new();
        for name in names {
            let (name, input) = self.recipe.inputs.get_key_value(*name).ok_or_else(|| {
                Error::new(Code::NotFound, "not in the recipe").context(format!("input {name}"))
            })?;
            if !matches!(
                input.location,
                Location::System(_) | Location::SystemRange { .. }
            ) {
                continue;
            }
            let key = self.key(input);
            if self.store.get(&key)?.is_some() || !seen.insert(format!("{key:?}")) {
                continue;
            }
            let ipsw = self.ipsw(input);
            match missing.iter_mut().find(|(known, _)| known.url == ipsw.url) {
                Some((_, inputs)) => inputs.push((name.as_str(), input)),
                None => missing.push((ipsw, vec![(name.as_str(), input)])),
            }
        }
        Ok(missing)
    }
}

/// The keys published for the encrypted members of `ipsw`: the recipe's
/// own, and those the board's boot data has for the same firmware.
fn public_keys(board: &Board, recipe: &Recipe, ipsw: &Ipsw) -> BTreeMap<String, PublicKey> {
    let mut keys = BTreeMap::new();
    if let Ok(data) = board.boot_data() {
        for firmware in data.firmware.values() {
            if firmware.ipsw.sha256 == ipsw.sha256 {
                keys.extend(firmware.keys.clone());
            }
        }
    }
    if recipe.ipsw.sha256 == ipsw.sha256 {
        keys.extend(recipe.keys.clone());
    }
    keys
}

/// A system disk image as the disk it describes, decrypted where the
/// firmware encrypts it.
type Image<'a> = DiskImage<Box<dyn Source + 'a>>;

/// The filesystem of a system image: APFS, or HFS+ in the 32-bit boards'
/// restore images.
enum Filesystem<'a> {
    Apfs(Container<Slice<Image<'a>>>),
    Hfs(hfs::Volume<Image<'a>>),
}

impl Filesystem<'_> {
    /// Runs `apfs` on the volume `name` picks (the only one when `None`),
    /// or `hfs` on the HFS+ volume, which is the only one its image has.
    fn volume<T>(
        &mut self,
        name: Option<&str>,
        apfs: impl FnOnce(&mut apfs::Volume<'_, Slice<Image<'_>>>) -> Result<T>,
        hfs: impl FnOnce(&mut hfs::Volume<Image<'_>>) -> Result<T>,
    ) -> Result<T> {
        match self {
            Filesystem::Apfs(fs) => {
                let mut volume = match name {
                    Some(name) => fs.volume_named(name)?,
                    None => only_volume(fs)?,
                };
                apfs(&mut volume)
            }
            Filesystem::Hfs(volume) => hfs(volume),
        }
    }
}

/// A system file read in parts: see [`Firmware::open_files`].
pub enum SystemFile<'a> {
    Apfs(apfs::OpenFile<Slice<Image<'a>>>),
    Hfs(hfs::OpenFile<Image<'a>>),
}

impl Source for SystemFile<'_> {
    fn size(&self) -> u64 {
        match self {
            SystemFile::Apfs(file) => file.size(),
            SystemFile::Hfs(file) => file.size(),
        }
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        match self {
            SystemFile::Apfs(file) => file.fetch(offset, len),
            SystemFile::Hfs(file) => file.fetch(offset, len),
        }
    }
}

pub struct Firmware {
    archive: Archive<Box<dyn Source>>,
    manifest: Manifest,
    /// Published keys of encrypted members, by member.
    keys: BTreeMap<String, PublicKey>,
    /// The cache a compressed disk image is inflated into; the default
    /// cache when not set, opened only when an inflation is needed.
    cache: Option<PathBuf>,
}

/// Keeps what is written and says how much came.
struct Heard<'a> {
    bytes: Vec<u8>,
    heard: &'a mut dyn FnMut(u64),
}

impl std::io::Write for Heard<'_> {
    fn write(&mut self, piece: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(piece);
        (self.heard)(piece.len() as u64);
        Ok(piece.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Firmware {
    /// Opens a firmware from an `https://` URL or a local file.
    pub fn open(location: &str) -> Result<Firmware> {
        let source: Box<dyn Source> = if location.starts_with("https://") {
            Box::new(Http::probe(location, TIMEOUT)?)
        } else if location.contains("://") {
            return Err(Error::new(
                Code::InvalidInput,
                "firmware must be an https:// URL or a local file",
            ));
        } else {
            Box::new(FileSource::open(Path::new(location))?)
        };
        Firmware::from_source(source)
    }

    /// Opens the firmware a recipe names, at the size the recipe records.
    pub fn open_recipe(recipe: &Recipe) -> Result<Firmware> {
        Firmware::open_ipsw(&recipe.ipsw)
    }

    /// Opens a pinned firmware at the size it records. Only the parts read
    /// are fetched.
    pub fn open_ipsw(ipsw: &Ipsw) -> Result<Firmware> {
        Firmware::from_source(Box::new(Http::new(&ipsw.url, ipsw.size, TIMEOUT)?))
            .context(&ipsw.url)
    }

    fn from_source(source: Box<dyn Source>) -> Result<Firmware> {
        let mut archive = Archive::open(source)?;
        let manifest = Manifest::parse(&archive.read(MANIFEST, MAX_MANIFEST)?).context(MANIFEST)?;
        Ok(Firmware {
            archive,
            manifest,
            keys: BTreeMap::new(),
            cache: None,
        })
    }

    /// Inflates compressed disk images into the cache at `dir` (the directory
    /// a [`Store`] opens) in place of the default one.
    pub fn use_cache(&mut self, dir: &Path) {
        self.cache = Some(dir.to_owned());
    }

    /// Keys published for this firmware's encrypted members, by member:
    /// without one, an encrypted system image or kernel can't be read.
    pub fn add_keys(&mut self, keys: BTreeMap<String, PublicKey>) {
        self.keys.extend(keys);
    }

    /// Reads one recipe input for a board and checks it against the
    /// recipe's SHA-256, where there is one.
    pub fn input(
        &mut self,
        name: &str,
        input: &Input,
        board: &Board,
        limit: u64,
    ) -> Result<Vec<u8>> {
        let bytes = match &input.location {
            Location::Member(member) | Location::MemberOf { member, .. } => {
                self.member(member, limit)?
            }
            Location::Samsung { .. } => {
                return Err(Error::new(
                    Code::InvalidInput,
                    "a Samsung firmware's file is not in a restore image",
                ))
            }
            Location::System(path) | Location::SystemRange { path, .. } => {
                let class = self
                    .manifest
                    .identity_for(board.chip, board.board)?
                    .device_class
                    .clone();
                let at = ImagePath {
                    board: Some(&class),
                    component: "OS",
                    volume: None,
                    path: &format!("/{path}"),
                };
                if let Location::SystemRange { offset, bytes, .. } = &input.location {
                    if *bytes > limit {
                        return Err(Error::new(Code::TooLarge, "file range exceeds size limit"));
                    }
                    self.read_range(&at, *offset, *bytes)?
                } else {
                    self.read(&at, limit)?
                }
            }
            Location::Kernelcache { board: named, .. } => {
                // Another board's kernel by its device class; it need not be
                // the installing board, nor in the recipe's own image.
                let identity = match named {
                    Some(class) => self.manifest.identity(class)?,
                    None => self.manifest.identity_for(board.chip, board.board)?,
                };
                let member = identity
                    .components
                    .get("KernelCache")
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(Code::NotFound, "no component KernelCache")
                            .context(&identity.device_class)
                    })?;
                let image = self.member(&member, limit)?;
                decode_kernelcache(&image, &member, board, self.keys.get(&member), limit)
                    .context(&member)?
            }
        };
        check(name, input, &bytes)?;
        Ok(bytes)
    }

    /// Reads system files for a board like [`Firmware::input`], all through
    /// the system image opened once: what is read of its trees on the way to
    /// one file is there for the next. `each` takes them as they come.
    fn system_inputs(
        &mut self,
        inputs: &[(&str, &Input)],
        board: &Board,
        limit: u64,
        each: &mut dyn FnMut(&str, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let class = self
            .manifest
            .identity_for(board.chip, board.board)?
            .device_class
            .clone();
        let mut image = self.filesystem(&ImagePath {
            board: Some(&class),
            component: "OS",
            volume: None,
            path: "/",
        })?;
        for (name, input) in inputs {
            let (path, range) = match &input.location {
                Location::System(path) => (path, None),
                Location::SystemRange {
                    path,
                    offset,
                    bytes,
                    ..
                } => (path, Some((*offset, *bytes))),
                other => {
                    return Err(Error::new(
                        Code::InvalidInput,
                        format!("not a system file: {other}"),
                    )
                    .context(format!("input {name}")))
                }
            };
            let path = &format!("/{path}");
            let bytes = match range {
                Some((_, bytes)) if bytes > limit => {
                    Err(Error::new(Code::TooLarge, "file range exceeds size limit"))
                }
                Some((offset, bytes)) => image.volume(
                    None,
                    |volume| volume.read_range(path, offset, bytes),
                    |volume| volume.read_range(path, offset, bytes),
                ),
                None => image.volume(
                    None,
                    |volume| volume.read(path, limit),
                    |volume| volume.read(path, limit),
                ),
            }
            .context(format!("input {name}"))?;
            check(name, input, &bytes)?;
            each(name, &bytes)?;
        }
        Ok(())
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Names and sizes of the archive's members.
    pub fn members(&self) -> impl Iterator<Item = (&str, u64)> {
        self.archive.entries().map(|e| (e.name.as_str(), e.size))
    }

    /// A member of the archive, refusing members larger than `limit`.
    pub fn member(&mut self, name: &str, limit: u64) -> Result<Vec<u8>> {
        self.archive.read(name, limit)
    }

    /// The size of an archive member once it is read.
    pub fn member_size(&self, name: &str) -> Result<u64> {
        Ok(self.archive.entry(name)?.size)
    }

    /// As [`Firmware::member`]; `heard` gets the size of each piece as it
    /// is in.
    pub fn member_heard(&mut self, name: &str, limit: u64, heard: &mut dyn FnMut(u64)) -> Result<Vec<u8>> {
        if self.member_size(name)? > limit {
            return self.archive.read(name, limit);
        }
        let mut out = Heard { bytes: Vec::new(), heard };
        self.archive.copy(name, &mut out)?;
        Ok(out.bytes)
    }

    /// A file inside a disk image, refusing files larger than `limit`.
    pub fn read(&mut self, at: &ImagePath, limit: u64) -> Result<Vec<u8>> {
        self.filesystem(at)?.volume(
            at.volume,
            |volume| volume.read(at.path, limit),
            |volume| volume.read(at.path, limit),
        )
    }

    /// Part of a file inside a disk image: only what holds it is fetched.
    pub fn read_range(&mut self, at: &ImagePath, offset: u64, bytes: u64) -> Result<Vec<u8>> {
        self.filesystem(at)?.volume(
            at.volume,
            |volume| volume.read_range(at.path, offset, bytes),
            |volume| volume.read_range(at.path, offset, bytes),
        )
    }

    /// Files inside one disk image's volume, each a source that fetches
    /// only the image chunks holding what is read from it. `at` names the
    /// image and volume; its path is not used.
    pub fn open_files(&mut self, at: &ImagePath, paths: &[&str]) -> Result<Vec<SystemFile<'_>>> {
        Ok(match self.filesystem(at)? {
            Filesystem::Apfs(fs) => fs
                .open_files(at.volume, paths)?
                .into_iter()
                .map(SystemFile::Apfs)
                .collect(),
            Filesystem::Hfs(volume) => volume
                .open_files(paths)?
                .into_iter()
                .map(SystemFile::Hfs)
                .collect(),
        })
    }

    /// A directory inside a disk image.
    pub fn list(&mut self, at: &ImagePath) -> Result<Vec<DirEntry>> {
        self.filesystem(at)?.volume(
            at.volume,
            |volume| volume.list(at.path),
            |volume| volume.list(at.path),
        )
    }

    /// The build identity for a board, or the only one the firmware has.
    pub fn identity(&self, board: Option<&str>) -> Result<&Identity> {
        if let Some(board) = board {
            return Ok(self.manifest.identity(board)?);
        }
        match self.manifest.device_classes().as_slice() {
            [only] => Ok(self.manifest.identity(only)?),
            boards => Err(
                Error::new(Code::InvalidInput, "firmware covers several boards")
                    .hint(format!("choose one with --board: {}", boards.join(", "))),
            ),
        }
    }

    fn filesystem(&mut self, at: &ImagePath) -> Result<Filesystem<'_>> {
        let identity = self.identity(at.board)?;
        let name = identity
            .components
            .get(at.component)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    Code::NotFound,
                    format!(
                        "board {} has no component {}",
                        identity.device_class, at.component
                    ),
                )
            })?;
        // A disk image member whose deflated blocks can't be followed in
        // place is inflated once into the cache, with the other cached files.
        let cache = self.cache.as_deref();
        let mut file = self.archive.random_cached(&name, cache)?;
        let start = file
            .read_at(0, file.size().min(8) as usize)
            .context(&name)?;
        if encrcdsa::is(&start) {
            let key = self
                .keys
                .get(&name)
                .ok_or_else(|| {
                    Error::new(
                        Code::NotFound,
                        "this system image is encrypted, and the board's data has no key for it",
                    )
                })
                .and_then(PublicKey::image_key)
                .context(&name)?;
            // Decrypted chunks are kept: the filesystem's trees are read in
            // many small pieces near each other.
            let image = Encrypted::open(file, key).context(&name)?;
            file = Box::new(Paged::new(image, PAGE, PAGES));
        }
        let image = DiskImage::open(file).context(&name)?;
        let systems: Vec<_> = image
            .partitions()
            .iter()
            .filter(|p| p.name.contains("Apple_APFS") || p.name.contains("Apple_HFS"))
            .cloned()
            .collect();
        let [partition] = systems.as_slice() else {
            return Err(Error::new(
                Code::Format,
                format!("{name} does not have exactly one APFS or HFS+ partition"),
            ));
        };
        let start = partition.first_sector * udif::SECTOR;
        if partition.name.contains("Apple_HFS") {
            return Ok(Filesystem::Hfs(
                hfs::Volume::open(image, start).context(&name)?,
            ));
        }
        let partition = Slice::new(image, start, partition.sectors * udif::SECTOR)?;
        Ok(Filesystem::Apfs(Container::open(partition).context(&name)?))
    }
}

/// Checks an input's bytes against the recipe's SHA-256, where it has one.
fn check(name: &str, input: &Input, bytes: &[u8]) -> Result<()> {
    let Some(expected) = &input.sha256 else {
        return Ok(());
    };
    let actual = sha256(bytes);
    if actual.eq_ignore_ascii_case(expected) {
        return Ok(());
    }
    Err(Error::new(
        Code::Format,
        format!("SHA-256 is {actual}, the recipe expects {expected}"),
    )
    .context(format!("input {name}")))
}

/// A public IMG3 key belongs to a particular restore member. Match the
/// ciphertext digest too, including when reading a local IPSW.
fn decode_kernelcache(
    bytes: &[u8],
    member: &str,
    board: &Board,
    published: Option<&PublicKey>,
    limit: u64,
) -> Result<Vec<u8>> {
    if !bytes.starts_with(b"3gmI") {
        return Ok(kernelcache::decode(bytes)?);
    }

    let image = img3::Image::parse(bytes)?;
    let key = if image.encrypted {
        let digest = sha256(bytes);
        let location = Location::Member(member.to_owned());
        let pinned = board.boot_data().ok().and_then(|data| {
            data.firmware.values().find_map(|firmware| {
                let input = firmware.inputs.get("KernelCache")?;
                if input.location == location && input.sha256.as_ref() == Some(&digest) {
                    firmware.keys.get(member).cloned()
                } else {
                    None
                }
            })
        });
        // Else the key published for this member of the firmware being
        // read: a wrong one doesn't give a kernel, and the caller checks
        // what is made from it.
        let public = pinned
            .as_ref()
            .or(published)
            .ok_or_else(|| Error::new(Code::NotFound, "no public IMG3 key for this kernelcache"))?;
        Some(public.decode("img3")?)
    } else {
        None
    };
    Ok(kernelcache::decode_img3(&image, key.as_ref(), limit)?)
}

fn only_volume<'a, S: Source>(fs: &'a mut Container<S>) -> Result<apfs::Volume<'a, S>> {
    match fs.volume_count() {
        1 => fs.volume(0),
        n => Err(
            Error::new(Code::InvalidInput, format!("disk image has {n} volumes"))
                .hint("choose one with --volume"),
        ),
    }
}
