//! A phone's own firmware files: the ones no restore image has and no recipe
//! can pin by hash, because they are made for one unit (the iPhone SE's
//! baseband ticket, its modem's version-matched images, its calibration).
//! A recipe lists them in its `unit` section (orchard's
//! `docs/firmware-recipes.md`). The installer copies them from the phone's
//! own iOS volumes while iOS is still there, before a whole-disk install
//! erases it, and installs them with the board's firmware. They are never
//! built without the phone, never cached and never published.
use crate::data::apfs::{Container, DirEntry, EntryKind};
use orchard_cache::source::Source;
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::{der, im4p};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path};

/// A unit file larger than this is refused (the modem's largest image is a
/// few tens of MB).
pub const MAX_FILE: u64 = 64 << 20;
/// The `active` file of a volume names one directory; it is a short line.
const MAX_ACTIVE: u64 = 4096;

/// A recipe's `unit` section, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub inputs: BTreeMap<String, UnitInput>,
    pub outputs: Vec<UnitOutput>,
}

/// Where one of the phone's files is in its iOS volumes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitInput {
    /// The APFS volume by name, such as `Preboot` or `Hardware`.
    pub volume: String,
    /// The path is below the directory the volume's `active` file names
    /// (Preboot keeps one directory per installed iOS; `active` is the one
    /// that boots).
    #[serde(default)]
    pub active: bool,
    /// Relative to the volume's root (or the active directory). Its last
    /// part may hold one `*`, which must match exactly one file: a name
    /// that carries a per-unit suffix.
    pub path: String,
}

/// One file the unit section installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitOutput {
    /// Below the root, under `lib/firmware/`.
    pub destination: String,
    /// The input the first step reads.
    pub input: String,
    pub steps: Vec<Step>,
}

/// The unit section's steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The file as it is.
    Copy,
    /// The payload of an IM4P of this four-letter type, bare or inside an
    /// IMG4 (whose manifest is dropped).
    Img4Payload { kind: [u8; 4] },
    /// The data behind the 40-byte header the Mav10 modem's loader expects:
    /// ten little-endian words, `magic, 3, 0, load, size, size, 0, 0, 0, 0`.
    Mav10Image { magic: u32, load: u32 },
    /// The light sensor's calibration as the AOP takes it, from the payload
    /// of the factory's `HmCl` file.
    AopAlsCalibration,
}

#[derive(Deserialize)]
struct RecipeFile {
    #[serde(default)]
    unit: Option<UnitFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnitFile {
    inputs: BTreeMap<String, UnitInput>,
    outputs: Vec<OutputFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputFile {
    destination: String,
    steps: Vec<serde_json::Map<String, serde_json::Value>>,
}

impl Unit {
    /// The outputs by the directory they go into, each with the inputs it
    /// reads. The files of one directory are of use only together (a modem's
    /// loader reads them all); another directory's do without them.
    pub fn groups(&self) -> Vec<(String, Unit)> {
        let mut groups: BTreeMap<String, Unit> = BTreeMap::new();
        for output in &self.outputs {
            let (dir, _) = split(&output.destination);
            let group = groups
                .entry(dir.to_owned())
                .or_insert_with(|| Unit { inputs: BTreeMap::new(), outputs: Vec::new() });
            if let Some(input) = self.inputs.get(&output.input) {
                group.inputs.insert(output.input.clone(), input.clone());
            }
            group.outputs.push(output.clone());
        }
        groups.into_iter().collect()
    }
}

/// The `unit` section of a peripheral recipe's text, if it has one.
pub fn parse(text: &str) -> Result<Option<Unit>> {
    let file: RecipeFile =
        serde_json::from_str(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let Some(unit) = file.unit else { return Ok(None) };
    for (name, input) in &unit.inputs {
        check_input(input).context(format!("unit input {name}"))?;
    }
    let mut seen = std::collections::HashSet::new();
    let mut outputs = Vec::new();
    for output in unit.outputs {
        let dest = output.destination.clone();
        if !firmware_path(&dest) || !seen.insert(dest.clone()) {
            return Err(Error::new(
                Code::Format,
                "a unit output's destination is repeated or not a plain path under lib/firmware/",
            )
            .context(&dest));
        }
        outputs.push(output_steps(output, &unit.inputs).context(&dest)?);
    }
    if outputs.is_empty() {
        return Err(Error::new(Code::Format, "the unit section installs nothing"));
    }
    Ok(Some(Unit {
        inputs: unit.inputs,
        outputs,
    }))
}

fn check_input(input: &UnitInput) -> Result<()> {
    if input.volume.is_empty() || input.volume.contains('/') {
        return Err(Error::new(Code::Format, "needs a volume name"));
    }
    let path = Path::new(&input.path);
    let plain = !input.path.is_empty()
        && !input.path.starts_with('/')
        && path.components().all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return Err(Error::new(Code::Format, "the path is not a plain relative path"));
    }
    let (dir, last) = split(&input.path);
    if dir.contains('*') || last.matches('*').count() > 1 || last == "*" {
        return Err(Error::new(
            Code::Format,
            "only the path's last part may hold a `*`, once, beside a fixed part",
        ));
    }
    Ok(())
}

fn output_steps(output: OutputFile, inputs: &BTreeMap<String, UnitInput>) -> Result<UnitOutput> {
    let mut input = None;
    let mut steps = Vec::new();
    for (i, mut params) in output.steps.into_iter().enumerate() {
        let name = match params.remove("step") {
            Some(serde_json::Value::String(name)) => name,
            _ => return Err(Error::new(Code::Format, "a step has no name")),
        };
        match (i, params.remove("input")) {
            (0, Some(serde_json::Value::String(name))) => {
                if !inputs.contains_key(&name) {
                    return Err(Error::new(Code::Format, format!("reads unknown input {name}")));
                }
                input = Some(name);
            }
            (0, _) => return Err(Error::new(Code::Format, "the first step names no input")),
            (_, None) => {}
            (_, Some(_)) => {
                return Err(Error::new(Code::Format, "only the first step reads an input"))
            }
        }
        let text = |key: &str| -> Result<String> {
            params
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .ok_or_else(|| Error::new(Code::Format, format!("step {name} needs a text parameter {key}")))
        };
        let word = |key: &str| -> Result<u32> {
            let value = text(key)?;
            if value.len() != 8 {
                return Err(Error::new(Code::Format, format!("{key} is not 8 hex digits")));
            }
            u32::from_str_radix(&value, 16)
                .map_err(|_| Error::new(Code::Format, format!("{key} is not 8 hex digits")))
        };
        let (step, expected): (Step, &[&str]) = match name.as_str() {
            "copy@1" => (Step::Copy, &[]),
            "img4-payload@1" => {
                let kind: [u8; 4] = text("kind")?
                    .into_bytes()
                    .try_into()
                    .map_err(|_| Error::new(Code::Format, "kind is not four letters"))?;
                (Step::Img4Payload { kind }, &["kind"])
            }
            "mav10-image@1" => (
                Step::Mav10Image {
                    magic: word("magic")?,
                    load: word("load")?,
                },
                &["magic", "load"],
            ),
            "aop-als-calibration@1" => (Step::AopAlsCalibration, &[]),
            _ => {
                return Err(Error::new(
                    Code::Unsupported,
                    format!("this version has no unit step {name}"),
                ))
            }
        };
        if let Some(extra) = params.keys().find(|k| !expected.contains(&k.as_str())) {
            return Err(Error::new(Code::Format, format!("step {name} has no parameter {extra}")));
        }
        steps.push(step);
    }
    Ok(UnitOutput {
        destination: output.destination,
        input: input.ok_or_else(|| Error::new(Code::Format, "has no steps"))?,
        steps,
    })
}

fn firmware_path(dest: &str) -> bool {
    dest.starts_with("lib/firmware/")
        && !dest.contains('\\')
        && dest.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

/// (directory, last part) of a relative path.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The phone's iOS volumes, as the unit inputs read them.
pub trait Volumes {
    /// A directory's entries; `path` starts at the volume's root.
    fn list(&mut self, volume: &str, path: &str) -> Result<Vec<DirEntry>>;
    /// A regular file, refused above `limit` bytes.
    fn read(&mut self, volume: &str, path: &str, limit: u64) -> Result<Vec<u8>>;
}

impl<S: Source> Volumes for Container<S> {
    fn list(&mut self, volume: &str, path: &str) -> Result<Vec<DirEntry>> {
        self.volume_named(volume)?.list(path)
    }

    fn read(&mut self, volume: &str, path: &str, limit: u64) -> Result<Vec<u8>> {
        self.volume_named(volume)?.read(path, limit)
    }
}

/// Every unit input, read from the phone's volumes: all of them or an error
/// (a partial set is of no use to the loader that reads them; see
/// `Unit::groups`).
pub fn read_inputs(unit: &Unit, volumes: &mut dyn Volumes) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut active = BTreeMap::new();
    let mut out = BTreeMap::new();
    for (name, input) in &unit.inputs {
        let base = if input.active {
            if !active.contains_key(&input.volume) {
                let dir = active_dir(volumes, &input.volume)?;
                active.insert(input.volume.clone(), dir);
            }
            format!("/{}", active[&input.volume])
        } else {
            String::new()
        };
        let (dir, last) = split(&input.path);
        let dir = if dir.is_empty() { base } else { format!("{base}/{dir}") };
        let file = match last.split_once('*') {
            None => last.to_owned(),
            Some((before, after)) => {
                let listed = volumes
                    .list(&input.volume, if dir.is_empty() { "/" } else { &dir })
                    .context(format!("{} in {}", input.path, input.volume))?;
                let found: Vec<&DirEntry> = listed
                    .iter()
                    .filter(|e| {
                        e.kind == EntryKind::File
                            && e.name.len() >= before.len() + after.len()
                            && e.name.starts_with(before)
                            && e.name.ends_with(after)
                    })
                    .collect();
                match found.as_slice() {
                    [one] => one.name.clone(),
                    others => {
                        return Err(Error::new(
                            Code::NotFound,
                            format!("{} files match {} in {}, not one", others.len(), input.path, input.volume),
                        ))
                    }
                }
            }
        };
        let data = volumes
            .read(&input.volume, &format!("{dir}/{file}"), MAX_FILE)
            .context(format!("{} in {}", input.path, input.volume))?;
        out.insert(name.clone(), data);
    }
    Ok(out)
}

/// The directory a volume's `active` file names.
fn active_dir(volumes: &mut dyn Volumes, volume: &str) -> Result<String> {
    let text = volumes.read(volume, "/active", MAX_ACTIVE).context(format!("active in {volume}"))?;
    let end = text
        .iter()
        .position(|&b| b == 0 || b.is_ascii_whitespace())
        .unwrap_or(text.len());
    let name = std::str::from_utf8(&text[..end]).unwrap_or_default();
    let plain = !name.is_empty() && name != "." && name != ".." && !name.contains('/');
    if !plain {
        return Err(Error::new(Code::Format, format!("{volume}'s active file names no directory")));
    }
    Ok(name.to_owned())
}

/// Every unit output as (destination, bytes), made from the inputs
/// `read_inputs` returned.
pub fn build(unit: &Unit, inputs: &BTreeMap<String, Vec<u8>>) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    for output in &unit.outputs {
        let mut data = inputs
            .get(&output.input)
            .ok_or_else(|| Error::new(Code::NotFound, format!("input {} was not read", output.input)))?
            .clone();
        for step in &output.steps {
            data = run(step, &data).context(&output.destination)?;
        }
        out.push((output.destination.clone(), data));
    }
    Ok(out)
}

fn run(step: &Step, data: &[u8]) -> Result<Vec<u8>> {
    Ok(match step {
        Step::Copy => data.to_vec(),
        Step::Img4Payload { kind } => {
            let container = inner_im4p(data)?;
            if &im4p::kind(container)? != kind {
                return Err(Error::new(
                    Code::Format,
                    format!("the IM4P is not of type {}", String::from_utf8_lossy(kind)),
                ));
            }
            im4p::payload(container)?.to_vec()
        }
        Step::Mav10Image { magic, load } => {
            let size = u32::try_from(data.len())
                .map_err(|_| Error::new(Code::TooLarge, "too large for a Mav10 image"))?;
            let mut image = Vec::with_capacity(40 + data.len());
            for word in [*magic, 3, 0, *load, size, size, 0, 0, 0, 0] {
                image.extend_from_slice(&word.to_le_bytes());
            }
            image.extend_from_slice(data);
            image
        }
        Step::AopAlsCalibration => aop_als_calibration(data)?,
    })
}

/// The 145 bytes iOS gives the AOP for a light sensor of four channels (such
/// as the CT709), as its ColourSensorFilterPlugin makes them from `HmCl`: a
/// header of 0x4c bytes, then two records, of which the header names the one
/// in use (from 1). All numbers are little endian in both. iOS also compares
/// the header's chip id with the sensor's; nothing here knows the sensor's.
fn aop_als_calibration(hmcl: &[u8]) -> Result<Vec<u8>> {
    const HEADER: usize = 0x4c;
    const RECORD: usize = 0x13d8;
    const LEN: usize = 0x91;
    const CHANNELS: usize = 4;
    const MAX_GAINS: usize = 9;
    let bad = |why: &str| Error::new(Code::Format, format!("the light sensor's calibration {why}"));

    if hmcl.len() < HEADER || &hmcl[..4] != b"lCmH" {
        return Err(bad("has no HmCl header"));
    }
    if !matches!(hmcl[16], 0x23 | 0x3a) {
        return Err(bad(&format!("is for a sensor of type {:#04x}, not one of four channels", hmcl[16])));
    }
    let record = usize::from(hmcl[10])
        .checked_sub(1)
        .and_then(|i| hmcl.get(HEADER + i * RECORD..HEADER + (i + 1) * RECORD))
        .ok_or_else(|| bad("names a record it does not have"))?;
    let gains = usize::from(record[5]);
    if usize::from(record[4]) != CHANNELS || !(1..=MAX_GAINS).contains(&gains) {
        return Err(bad("has another number of channels or gains"));
    }

    let mut out = vec![0; LEN];
    let mut put = |at: usize, from: std::ops::Range<usize>| {
        out[at..at + from.len()].copy_from_slice(&record[from]);
    };
    put(12, 18..20);
    put(14, 6..12);
    put(20, 14..17);
    put(23, 4..6);
    // Each channel's share of the lux value, times 65536.
    put(25, 164..180);
    put(41, 188..196);
    for i in 0..CHANNELS {
        let at = 49 + 24 * i;
        put(at, 152 + i..153 + i);
        put(at + 1, 140 + 2 * i..142 + 2 * i);
        put(at + 3, 128 + 2 * i..130 + 2 * i);
        put(at + 5, 158 + i..159 + i);
        put(at + 6, 20 + 18 * i..20 + 18 * i + 2 * gains);
    }
    if out[25..41].iter().all(|&b| b == 0) {
        return Err(bad("is empty"));
    }
    out[0] = 1;
    out[1..5].copy_from_slice(&2u32.to_le_bytes());
    out[9] = 1;
    out[10..12].copy_from_slice(&(LEN as u16).to_le_bytes());
    Ok(out)
}

/// The IM4P itself, or the one inside an IMG4.
fn inner_im4p(data: &[u8]) -> Result<&[u8]> {
    let outer = der::read(data)?;
    if outer.tag == der::SEQUENCE {
        if let [magic, inner, ..] = der::items(outer.body)?.as_slice() {
            if magic.tag == der::IA5_STRING && magic.body == b"IMG4" && inner.tag == der::SEQUENCE {
                return Ok(inner.encoded);
            }
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests;
