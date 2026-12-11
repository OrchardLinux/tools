//! Files from a firmware archive (IPSW): its own members, or files inside
//! the filesystem of one of its disk images.
use super::apfs::{Container, OpenFile};
use super::archive::Archive;
use super::disk_image::DiskImage;
use crate::catalog::{Board, Catalog, Input, Ipsw, Kind, Location, Recipe};
use orchard_cache::http::Http;
use orchard_cache::source::{FileSource, Paged, Slice, Source};
use orchard_cache::store::{sha256, Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::apfs::DirEntry;
use orchard_formats::build_manifest::{Identity, Manifest};
use orchard_formats::{img3, kernelcache, udif};
use std::collections::hash_map::{Entry, HashMap};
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
            Target::Board { recipe, .. } => Firmware::open_recipe(recipe),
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
}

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
        }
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
        let ipsw = &self.recipe.ipsw;
        let firmware = match self.firmware.entry(ipsw.url.clone()) {
            Entry::Occupied(f) => f.into_mut(),
            Entry::Vacant(slot) => slot.insert(Firmware::open_ipsw(ipsw)?),
        };
        let class = firmware
            .manifest
            .identity_for(self.board.chip, self.board.board)?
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
        let firmware = match self.firmware.entry(ipsw.url.clone()) {
            Entry::Occupied(f) => f.into_mut(),
            Entry::Vacant(slot) => slot.insert(Firmware::open_ipsw(ipsw)?),
        };
        let bytes = firmware.input(name, input, self.board, limit)?;
        self.store.put(&key, &bytes)?;
        Ok(Fetched {
            bytes,
            cached: false,
        })
    }
}

type Filesystem<'a> = Container<Slice<DiskImage<Slice<&'a mut Box<dyn Source>>>>>;

/// A system file read in parts: see [`Firmware::open_files`].
pub type SystemFile<'a> = OpenFile<Slice<DiskImage<Slice<&'a mut Box<dyn Source>>>>>;

pub struct Firmware {
    archive: Archive<Box<dyn Source>>,
    manifest: Manifest,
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
        Ok(Firmware { archive, manifest })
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
                decode_kernelcache(&image, &member, board, limit).context(&member)?
            }
        };
        if let Some(expected) = &input.sha256 {
            let actual = sha256(&bytes);
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(Error::new(
                    Code::Format,
                    format!("SHA-256 is {actual}, the recipe expects {expected}"),
                )
                .context(format!("input {name}")));
            }
        }
        Ok(bytes)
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

    /// A file inside a disk image, refusing files larger than `limit`.
    pub fn read(&mut self, at: &ImagePath, limit: u64) -> Result<Vec<u8>> {
        let mut fs = self.filesystem(at)?;
        let mut volume = match at.volume {
            Some(name) => fs.volume_named(name)?,
            None => only_volume(&mut fs)?,
        };
        volume.read(at.path, limit)
    }

    /// Part of a file inside a disk image: only what holds it is fetched.
    pub fn read_range(&mut self, at: &ImagePath, offset: u64, bytes: u64) -> Result<Vec<u8>> {
        let mut fs = self.filesystem(at)?;
        let mut volume = match at.volume {
            Some(name) => fs.volume_named(name)?,
            None => only_volume(&mut fs)?,
        };
        volume.read_range(at.path, offset, bytes)
    }

    /// Files inside one disk image's volume, each a source that fetches
    /// only the image chunks holding what is read from it. `at` names the
    /// image and volume; its path is not used.
    pub fn open_files(&mut self, at: &ImagePath, paths: &[&str]) -> Result<Vec<SystemFile<'_>>> {
        let volume = at.volume;
        self.filesystem(at)?.open_files(volume, paths)
    }

    /// A directory inside a disk image.
    pub fn list(&mut self, at: &ImagePath) -> Result<Vec<DirEntry>> {
        let mut fs = self.filesystem(at)?;
        let mut volume = match at.volume {
            Some(name) => fs.volume_named(name)?,
            None => only_volume(&mut fs)?,
        };
        volume.list(at.path)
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
        let image = DiskImage::open(self.archive.stored(&name)?).context(&name)?;
        let apfs: Vec<_> = image
            .partitions()
            .iter()
            .filter(|p| p.name.contains("Apple_APFS"))
            .cloned()
            .collect();
        let [partition] = apfs.as_slice() else {
            return Err(Error::new(
                Code::Format,
                format!("{name} does not have exactly one APFS partition"),
            ));
        };
        let start = partition.first_sector * udif::SECTOR;
        Container::open(Slice::new(image, start, partition.sectors * udif::SECTOR)?).context(&name)
    }
}

/// A public IMG3 key belongs to a particular restore member. Match the
/// ciphertext digest too, including when reading a local IPSW.
fn decode_kernelcache(bytes: &[u8], member: &str, board: &Board, limit: u64) -> Result<Vec<u8>> {
    if !bytes.starts_with(b"3gmI") {
        return Ok(kernelcache::decode(bytes)?);
    }

    let image = img3::Image::parse(bytes)?;
    let key = if image.encrypted {
        let digest = sha256(bytes);
        let location = Location::Member(member.to_owned());
        let data = board.boot_data()?;
        let public = data
            .firmware
            .values()
            .find_map(|firmware| {
                let input = firmware.inputs.get("KernelCache")?;
                if input.location == location && input.sha256.as_ref() == Some(&digest) {
                    firmware.keys.get(member)
                } else {
                    None
                }
            })
            .ok_or_else(|| Error::new(Code::NotFound, "no public IMG3 key for this kernelcache"))?;
        Some(public.decode("img3")?)
    } else {
        None
    };
    Ok(kernelcache::decode_img3(&image, key.as_ref(), limit)?)
}

fn only_volume<'a, S: Source>(fs: &'a mut Container<S>) -> Result<super::apfs::Volume<'a, S>> {
    match fs.volume_count() {
        1 => fs.volume(0),
        n => Err(
            Error::new(Code::InvalidInput, format!("disk image has {n} volumes"))
                .hint("choose one with --volume"),
        ),
    }
}
