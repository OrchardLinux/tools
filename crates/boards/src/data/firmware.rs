//! Files from a firmware archive (IPSW): its own members, or files inside
//! the filesystem of one of its disk images.
use super::apfs::Container;
use super::archive::Archive;
use super::disk_image::DiskImage;
use crate::catalog::{Board, Catalog, Input, Ipsw, Kind, Location, Recipe};
use crate::firmware_build::DeviceFiles;
use orchard_cache::http::Http;
use orchard_cache::source::{FileSource, Slice, Source};
use orchard_cache::store::{sha256, Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::apfs::DirEntry;
use orchard_formats::build_manifest::{Identity, Manifest};
use orchard_formats::kernelcache;
use orchard_formats::udif;
use sha2::{Digest, Sha256};
use std::collections::hash_map::{Entry, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long to wait for the server before giving up on a request.
const TIMEOUT: Duration = Duration::from_secs(30);
const MANIFEST: &str = "BuildManifest.plist";
const MAX_MANIFEST: u64 = 16 << 20;
/// The largest whole system file a range is cut from (the dyld cache).
const MAX_WHOLE: u64 = crate::firmware_build::MAX_DEVICE_FILE;
/// A version 2 encrypted disk image (FileVault, VFDecrypt) starts so.
const ENCRYPTED_IMAGE: &[u8] = b"encrcdsa";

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

/// A board's recipe inputs, taken from the cache where possible. Next, an
/// input with a device path comes from the device, when one is given; a
/// range of a system file comes from that whole file when another input
/// brings it. A firmware (the recipe's, or another restore image an input
/// names) is opened only when an input is still missing, and then only once.
pub struct Inputs<'a> {
    store: &'a Store,
    board: &'a Board,
    recipe: &'a Recipe,
    /// Opened firmwares by URL.
    firmware: HashMap<String, Firmware>,
    /// The device's own iOS, for inputs with a device path.
    device: Option<&'a mut dyn DeviceFiles>,
}

/// An input's bytes, and whether they came from the cache.
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub cached: bool,
}

/// One input [`Inputs::copy_from_device`] looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCopy {
    pub name: String,
    /// Its path on the device.
    pub path: String,
    pub copied: Copied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    /// The cache had it already; the device was not asked.
    Cached,
    /// Copied now, this many bytes, and its hash checked.
    Now(u64),
    /// The device couldn't give it (why): the IPSW is tried when it's built.
    Failed(String),
}

/// What asking the device for an input gave.
enum FromDevice {
    Got(Vec<u8>),
    /// No device, no device path, or no hash to check it against.
    NotAsked,
    /// Not readable there.
    Failed(Error),
}

impl<'a> Inputs<'a> {
    pub fn new(store: &'a Store, board: &'a Board, recipe: &'a Recipe) -> Inputs<'a> {
        Inputs {
            store,
            board,
            recipe,
            firmware: HashMap::new(),
            device: None,
        }
    }

    /// Takes inputs with a device path from `device` before the IPSW.
    pub fn with_device(mut self, device: &'a mut dyn DeviceFiles) -> Inputs<'a> {
        self.device = Some(device);
        self
    }

    pub fn get(&mut self, name: &str, limit: u64) -> Result<Fetched> {
        let recipe = self.recipe;
        let input = recipe.inputs.get(name).ok_or_else(|| {
            Error::new(Code::NotFound, "not in the recipe").context(format!("input {name}"))
        })?;
        let ipsw = match &input.location {
            Location::Kernelcache {
                restore: Some(restore),
                ..
            }
            | Location::SystemRange {
                restore: Some(restore),
                ..
            }
            | Location::MemberOf { restore, .. } => restore,
            _ => &recipe.ipsw,
        };
        let key = match &input.sha256 {
            Some(hex) => Key::Sha256(hex.clone()),
            // Without a recorded hash, the file is known by the IPSW it comes
            // from and its place in it.
            None => Key::Origin(format!("ipsw {}, {}", ipsw.sha256, input.location)),
        };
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
        let fresh = |store: &Store, bytes: Vec<u8>| -> Result<Fetched> {
            store.put(&key, &bytes)?;
            Ok(Fetched {
                bytes,
                cached: false,
            })
        };
        if let Some(bytes) = self.range_of_whole(name, input, limit)? {
            return fresh(self.store, bytes);
        }
        let device_failed = match self.ask_device(name, input, limit)? {
            FromDevice::Got(bytes) => return fresh(self.store, bytes),
            FromDevice::NotAsked => None,
            FromDevice::Failed(why) => Some(why),
        };
        let from_ipsw = match self.firmware.entry(ipsw.url.clone()) {
            Entry::Occupied(f) => Ok(f.into_mut()),
            Entry::Vacant(slot) => Firmware::open_ipsw(ipsw).map(|mut firmware| {
                firmware.use_cache(self.store.dir());
                slot.insert(firmware)
            }),
        }
        .and_then(|firmware| firmware.input(name, input, self.board, limit));
        match (from_ipsw, device_failed, self.on_device(input)) {
            (Ok(bytes), _, _) => fresh(self.store, bytes),
            (Err(e), Some(why), _) => Err(e.hint(format!("copying it from the device failed too: {why}"))),
            (Err(e), None, Some(path)) if self.device.is_none() => Err(e.hint(format!(
                "{path} is on the device's own iOS: an install started from the jailbroken iOS copies it from there"
            ))),
            (Err(e), _, _) => Err(e),
        }
    }

    /// Where the device has an input: its own device path, or for a range,
    /// that of the whole file it is cut from.
    fn on_device<'r>(&self, input: &'r Input) -> Option<&'r str>
    where
        'a: 'r,
    {
        if let Some(path) = &input.device {
            return Some(path);
        }
        let Location::SystemRange {
            path,
            restore: None,
            ..
        } = &input.location
        else {
            return None;
        };
        let recipe: &'a Recipe = self.recipe;
        recipe
            .inputs
            .values()
            .find(|other| matches!(&other.location, Location::System(p) if p == path))
            .and_then(|whole| whole.device.as_deref())
    }

    /// Copies every input with a device path and a hash that the cache
    /// lacks from the device into the cache (see [`Copied`]). A file whose
    /// hash is wrong ends it with an error naming the file.
    pub fn copy_from_device(&mut self, limit: u64) -> Result<Vec<DeviceCopy>> {
        let recipe = self.recipe;
        let mut done = Vec::new();
        for (name, input) in &recipe.inputs {
            let (Some(path), Some(hex)) = (&input.device, &input.sha256) else {
                continue;
            };
            let copied = if self.store.get(&Key::Sha256(hex.clone()))?.is_some() {
                Copied::Cached
            } else {
                match self.ask_device(name, input, limit)? {
                    FromDevice::Got(bytes) => {
                        self.store.put(&Key::Sha256(hex.clone()), &bytes)?;
                        Copied::Now(bytes.len() as u64)
                    }
                    FromDevice::Failed(why) => Copied::Failed(why.to_string()),
                    FromDevice::NotAsked => Copied::Failed("no device to copy it from".into()),
                }
            };
            done.push(DeviceCopy {
                name: name.clone(),
                path: path.clone(),
                copied,
            });
        }
        Ok(done)
    }

    /// The inputs with a device path and a hash that the cache lacks.
    pub fn missing_from_device(&self) -> Result<Vec<String>> {
        let mut missing = Vec::new();
        for (name, input) in &self.recipe.inputs {
            if let (Some(_), Some(hex)) = (&input.device, &input.sha256) {
                if self.store.get(&Key::Sha256(hex.clone()))?.is_none() {
                    missing.push(name.clone());
                }
            }
        }
        Ok(missing)
    }

    /// The input from the device, checked against its hash. A wrong file is
    /// an error; one the device can't give is [`FromDevice::Failed`].
    fn ask_device(&mut self, name: &str, input: &Input, limit: u64) -> Result<FromDevice> {
        let (Some(path), Some(expected), Some(device)) =
            (&input.device, &input.sha256, self.device.as_deref_mut())
        else {
            return Ok(FromDevice::NotAsked);
        };
        let bytes = match device.read(path, limit) {
            Ok(bytes) => bytes,
            Err(e) => {
                return Ok(FromDevice::Failed(
                    e.context(format!("{path} on the device")),
                ))
            }
        };
        let actual = sha256(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::new(
                Code::Format,
                format!("{path} on the device has SHA-256 {actual}, the recipe expects {expected}"),
            )
            .context(format!("input {name}"))
            .hint("the device's iOS is not the version the recipe was made from, or the file was changed there"));
        }
        Ok(FromDevice::Got(bytes))
    }

    /// A hash-pinned range of a system file, cut from that whole file where
    /// another input of the same image brings it (cached, or from the
    /// device): the image itself is never opened for it.
    fn range_of_whole(&mut self, name: &str, input: &Input, limit: u64) -> Result<Option<Vec<u8>>> {
        let Location::SystemRange {
            path,
            offset,
            bytes,
            restore: None,
        } = &input.location
        else {
            return Ok(None);
        };
        let (Some(expected), true) = (&input.sha256, *bytes <= limit) else {
            return Ok(None);
        };
        let recipe = self.recipe;
        let Some((whole_name, whole)) = recipe.inputs.iter().find(|(_, other)| {
            other.sha256.is_some() && matches!(&other.location, Location::System(p) if p == path)
        }) else {
            return Ok(None);
        };
        let whole_key = Key::Sha256(whole.sha256.clone().unwrap_or_default());
        let file = match self.store.get(&whole_key)? {
            Some(file) => file,
            None => match self.ask_device(whole_name, whole, MAX_WHOLE)? {
                FromDevice::Got(file) => {
                    self.store.put(&whole_key, &file)?;
                    file
                }
                FromDevice::NotAsked | FromDevice::Failed(_) => return Ok(None),
            },
        };
        let end = offset.saturating_add(*bytes);
        let Some(range) = usize::try_from(*offset)
            .ok()
            .zip(usize::try_from(end).ok())
            .and_then(|(start, end)| file.get(start..end))
        else {
            return Err(
                Error::new(Code::Format, format!("range ends past {whole_name}"))
                    .context(format!("input {name}")),
            );
        };
        let actual = sha256(range);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::new(
                Code::Format,
                format!("SHA-256 of its range of {whole_name} is {actual}, the recipe expects {expected}"),
            )
            .context(format!("input {name}")));
        }
        Ok(Some(range.to_vec()))
    }
}

type Filesystem<'a> = Container<Slice<DiskImage<Box<dyn Source + 'a>>>>;

pub struct Firmware {
    archive: Archive<Box<dyn Source>>,
    manifest: Manifest,
    /// The cache a compressed disk image is inflated into; the default
    /// cache when not set.
    cache: Option<PathBuf>,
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
            cache: None,
        })
    }

    /// Inflates compressed disk images into the cache at `dir` (the directory
    /// a [`Store`] opens) in place of the default one.
    pub fn use_cache(&mut self, dir: &Path) {
        self.cache = Some(dir.to_owned());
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
                let im4p = self.member(&member, limit)?;
                kernelcache::decode(&im4p).map_err(|e| Error::from(e).context(&member))?
            }
        };
        if let Some(expected) = &input.sha256 {
            let actual: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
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
        // An encrypted image (the root filesystem of iOS 8 and older) can't
        // be read without its key: said before anything is inflated or
        // downloaded, since a compressed one would be inflated whole.
        if self.archive.head(&name, ENCRYPTED_IMAGE.len())? == ENCRYPTED_IMAGE {
            return Err(Error::new(
                Code::Unsupported,
                format!("{name} is an encrypted disk image (encrcdsa): its files can't be read from the IPSW"),
            ));
        }
        // A disk image member that is compressed (as in old IPSWs) is
        // inflated once into the cache, with the other cached files.
        let files = Store::open(self.cache.as_deref())?.dir().join("files");
        let member = self.archive.random_access(&name, &files)?;
        let image = DiskImage::open(member).context(&name)?;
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

fn only_volume<'a, S: Source>(fs: &'a mut Container<S>) -> Result<super::apfs::Volume<'a, S>> {
    match fs.volume_count() {
        1 => fs.volume(0),
        n => Err(
            Error::new(Code::InvalidInput, format!("disk image has {n} volumes"))
                .hint("choose one with --volume"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Ipsw;
    use std::collections::BTreeMap;

    /// A device that serves files from a map, counting what it was asked.
    #[derive(Default)]
    struct FakeDevice {
        files: BTreeMap<String, Vec<u8>>,
        asked: Vec<String>,
    }

    impl DeviceFiles for FakeDevice {
        fn read(&mut self, path: &str, limit: u64) -> Result<Vec<u8>> {
            self.asked.push(path.to_owned());
            match self.files.get(path) {
                Some(bytes) if bytes.len() as u64 > limit => {
                    Err(Error::new(Code::TooLarge, "too large"))
                }
                Some(bytes) => Ok(bytes.clone()),
                None => Err(Error::new(Code::NotFound, "No such file or directory")),
            }
        }
    }

    fn device(files: &[(&str, &[u8])]) -> FakeDevice {
        FakeDevice {
            files: files
                .iter()
                .map(|(p, b)| (p.to_string(), b.to_vec()))
                .collect(),
            asked: Vec::new(),
        }
    }

    /// A board from a throwaway catalog; only its numbers matter here.
    fn board(dir: &Path) -> Board {
        let devices = dir.join("devices/x1");
        std::fs::create_dir_all(&devices).unwrap();
        std::fs::write(
            devices.join("device.toml"),
            "[device]\nname = \"X1\"\n[match.dfu]\nchip = 1\nboard = 2\n",
        )
        .unwrap();
        Catalog::open(dir).unwrap().board("x1").unwrap()
    }

    /// A recipe whose IPSW can't be reached: what the device doesn't give
    /// fails at once instead of downloading.
    fn recipe(inputs: Vec<(&str, Input)>) -> Recipe {
        Recipe {
            ipsw: Ipsw {
                version: "8.4.1".into(),
                build: "12H321".into(),
                url: "https://127.0.0.1:9/x.ipsw".into(),
                size: 1 << 20,
                sha256: "00".into(),
            },
            inputs: inputs.into_iter().map(|(n, i)| (n.to_owned(), i)).collect(),
            outputs: Vec::new(),
        }
    }

    fn system(path: &str, bytes: &[u8], device: Option<&str>) -> Input {
        Input {
            location: Location::System(path.into()),
            sha256: Some(sha256(bytes)),
            device: device.map(Into::into),
        }
    }

    #[test]
    fn a_device_input_is_copied_checked_and_cached() {
        let dir = tempfile::tempdir().unwrap();
        let (board, store) = (
            board(dir.path()),
            Store::open(Some(&dir.path().join("cache"))).unwrap(),
        );
        let recipe = recipe(vec![("fw", system("usr/fw", b"firmware", Some("/usr/fw")))]);
        let mut dev = device(&[("/usr/fw", b"firmware")]);
        let got = Inputs::new(&store, &board, &recipe)
            .with_device(&mut dev)
            .get("fw", 1 << 20)
            .unwrap();
        assert_eq!(
            (got.bytes.as_slice(), got.cached),
            (&b"firmware"[..], false)
        );
        assert_eq!(dev.asked, ["/usr/fw"]);
        // Next time from the cache, without a device.
        let again = Inputs::new(&store, &board, &recipe)
            .get("fw", 1 << 20)
            .unwrap();
        assert_eq!(
            (again.bytes.as_slice(), again.cached),
            (&b"firmware"[..], true)
        );
        assert!(Inputs::new(&store, &board, &recipe)
            .missing_from_device()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_wrong_file_on_the_device_is_an_error_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let (board, store) = (
            board(dir.path()),
            Store::open(Some(&dir.path().join("cache"))).unwrap(),
        );
        let recipe = recipe(vec![("fw", system("usr/fw", b"firmware", Some("/usr/fw")))]);
        let mut dev = device(&[("/usr/fw", b"changed!")]);
        let e = Inputs::new(&store, &board, &recipe)
            .with_device(&mut dev)
            .get("fw", 1 << 20)
            .err()
            .unwrap();
        assert_eq!(e.code, Code::Format);
        assert!(
            e.message.contains("input fw") && e.message.contains("/usr/fw on the device"),
            "{e}"
        );
        assert!(e.message.contains(&sha256(b"firmware")), "{e}");
        assert_eq!(
            Inputs::new(&store, &board, &recipe)
                .missing_from_device()
                .unwrap(),
            ["fw"]
        );
        // copy_from_device ends with the same error.
        let e = Inputs::new(&store, &board, &recipe)
            .with_device(&mut dev)
            .copy_from_device(1 << 20)
            .err()
            .unwrap();
        assert!(e.message.contains("/usr/fw on the device"), "{e}");
    }

    #[test]
    fn only_hash_pinned_inputs_with_a_device_path_are_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let (board, store) = (
            board(dir.path()),
            Store::open(Some(&dir.path().join("cache"))).unwrap(),
        );
        let unpinned = Input {
            sha256: None,
            ..system("usr/b", b"b", Some("/usr/b"))
        };
        let recipe = recipe(vec![
            ("cached", system("usr/c", b"cached", Some("/usr/c"))),
            ("there", system("usr/t", b"there", Some("/usr/t"))),
            ("gone", system("usr/g", b"gone", Some("/usr/g"))),
            ("ipsw-only", system("usr/i", b"ipsw", None)),
            ("unpinned", unpinned),
        ]);
        store
            .put(&Key::Sha256(sha256(b"cached")), b"cached")
            .unwrap();
        let mut dev = device(&[
            ("/usr/c", b"cached"),
            ("/usr/t", b"there"),
            ("/usr/b", b"b"),
        ]);
        let mut missing = Inputs::new(&store, &board, &recipe)
            .missing_from_device()
            .unwrap();
        missing.sort();
        assert_eq!(missing, ["gone", "there"]);
        let copies = Inputs::new(&store, &board, &recipe)
            .with_device(&mut dev)
            .copy_from_device(1 << 20)
            .unwrap();
        let by_name: BTreeMap<_, _> = copies
            .iter()
            .map(|c| (c.name.as_str(), &c.copied))
            .collect();
        assert_eq!(by_name.len(), 3);
        assert_eq!(by_name["cached"], &Copied::Cached);
        assert_eq!(by_name["there"], &Copied::Now(5));
        assert!(
            matches!(by_name["gone"], Copied::Failed(why) if why.contains("/usr/g on the device"))
        );
        // Only what the cache lacked was asked for.
        let mut asked = dev.asked.clone();
        asked.sort();
        assert_eq!(asked, ["/usr/g", "/usr/t"]);
        assert_eq!(
            Inputs::new(&store, &board, &recipe)
                .missing_from_device()
                .unwrap(),
            ["gone"]
        );
    }

    #[test]
    fn a_missing_device_file_falls_back_to_the_ipsw_and_both_reasons_are_given() {
        let dir = tempfile::tempdir().unwrap();
        let (board, store) = (
            board(dir.path()),
            Store::open(Some(&dir.path().join("cache"))).unwrap(),
        );
        let recipe = recipe(vec![("fw", system("usr/fw", b"firmware", Some("/usr/fw")))]);
        let mut dev = device(&[]);
        let e = Inputs::new(&store, &board, &recipe)
            .with_device(&mut dev)
            .get("fw", 1 << 20)
            .err()
            .unwrap();
        assert_eq!(dev.asked, ["/usr/fw"]);
        assert!(
            e.hint
                .as_deref()
                .is_some_and(|h| h.contains("copying it from the device failed too")),
            "{e}"
        );
        // Without a device, the error says where else the file is.
        let e = Inputs::new(&store, &board, &recipe)
            .get("fw", 1 << 20)
            .err()
            .unwrap();
        assert!(
            e.hint.as_deref().is_some_and(|h| h.contains("/usr/fw")),
            "{e}"
        );
        // A range of it says where its whole file is.
        let piece = Input {
            location: Location::SystemRange {
                path: "usr/fw".into(),
                offset: 0,
                bytes: 4,
                restore: None,
            },
            sha256: Some(sha256(b"firm")),
            device: None,
        };
        let recipe = super::tests::recipe(vec![
            ("fw", system("usr/fw", b"firmware", Some("/usr/fw"))),
            ("piece", piece),
        ]);
        let e = Inputs::new(&store, &board, &recipe)
            .get("piece", 64)
            .err()
            .unwrap();
        assert!(
            e.hint
                .as_deref()
                .is_some_and(|h| h.contains("/usr/fw is on the device")),
            "{e}"
        );
    }

    #[test]
    fn a_range_is_cut_from_the_whole_file_another_input_brings() {
        let dir = tempfile::tempdir().unwrap();
        let (board, store) = (
            board(dir.path()),
            Store::open(Some(&dir.path().join("cache"))).unwrap(),
        );
        let whole = b"0123456789abcdef".to_vec();
        let range = |offset, bytes, hash: &[u8]| Input {
            location: Location::SystemRange {
                path: "sys/cache".into(),
                offset,
                bytes,
                restore: None,
            },
            sha256: Some(sha256(hash)),
            device: None,
        };
        let recipe = recipe(vec![
            ("cache", system("sys/cache", &whole, Some("/sys/cache"))),
            ("piece", range(3, 4, b"3456")),
            ("wrong", range(3, 4, b"nope")),
            ("past", range(14, 4, b"efgh")),
        ]);
        // From the device: the whole file is cached too, the device asked once.
        let mut dev = device(&[("/sys/cache", &whole)]);
        let mut inputs = Inputs::new(&store, &board, &recipe).with_device(&mut dev);
        assert_eq!(inputs.get("piece", 64).unwrap().bytes, b"3456");
        assert!(inputs
            .get("wrong", 64)
            .err()
            .unwrap()
            .message
            .contains("range of cache"));
        assert!(inputs
            .get("past", 64)
            .err()
            .unwrap()
            .message
            .contains("past cache"));
        drop(inputs);
        assert_eq!(dev.asked, ["/sys/cache"]);
        assert!(store.get(&Key::Sha256(sha256(&whole))).unwrap().is_some());
        // From the cache alone, as at install time.
        store.put(&Key::Sha256(sha256(&whole)), &whole).unwrap();
        let fresh = tempfile::tempdir().unwrap();
        let other = Store::open(Some(fresh.path())).unwrap();
        other.put(&Key::Sha256(sha256(&whole)), &whole).unwrap();
        let got = Inputs::new(&other, &board, &recipe)
            .get("piece", 64)
            .unwrap();
        assert_eq!((got.bytes.as_slice(), got.cached), (&b"3456"[..], false));
    }

    #[test]
    fn an_encrypted_disk_image_is_refused_before_it_is_inflated() {
        let manifest = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
             <key>ProductVersion</key><string>8.4.1</string><key>ProductBuildVersion</key><string>12H321</string>\
             <key>BuildIdentities</key><array><dict><key>ApChipID</key><string>0x8950</string>\
             <key>ApBoardID</key><string>0x02</string><key>Info</key><dict><key>DeviceClass</key><string>n42ap</string>\
             <key>RestoreBehavior</key><string>Erase</string></dict><key>Manifest</key><dict><key>OS</key><dict>\
             <key>Info</key><dict><key>Path</key><string>root.dmg</string></dict></dict></dict></dict></array></dict></plist>";
        let mut image = b"encrcdsa\0\0\0\x02".to_vec();
        image.extend(
            (0..200_000u32).flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 5).to_le_bytes()),
        );
        let ipsw = super::super::archive::tests::zip(&[
            ("BuildManifest.plist", manifest.as_bytes(), true),
            ("root.dmg", &image, true),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let mut firmware = Firmware::from_source(Box::new(ipsw)).unwrap();
        firmware.use_cache(cache.path());
        let at = ImagePath {
            board: Some("n42ap"),
            component: "OS",
            volume: None,
            path: "/usr/fw",
        };
        let e = firmware.read(&at, 1 << 20).err().unwrap();
        assert_eq!(e.code, Code::Unsupported);
        assert!(
            e.message.contains("root.dmg is an encrypted disk image"),
            "{e}"
        );
        // Nothing was inflated.
        let files = cache.path().join("files");
        assert_eq!(std::fs::read_dir(&files).map(|d| d.count()).unwrap_or(0), 0);
    }
}
