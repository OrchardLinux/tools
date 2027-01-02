//! Peripheral firmware: the files Linux needs on the device (Wi-Fi,
//! Bluetooth, touch, …), made from a board's firmware recipe. Install and
//! RAM boot both use this.
use crate::catalog::{self, Check, Output, Recipe};
use crate::data::archive::Archive;
use crate::data::firmware::Inputs;
use crate::firmware_build::{write, Written};
use orchard_cache::source::Source;
use orchard_cache::store::sha256;
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::kernelcache::{self, Kernelcache};
use orchard_formats::z2fw::{self, Bootloader, Gen1, Profile, N1};
use orchard_formats::{
    aop, bluetool, brcm_nvram, cs42l75, dyld_cache, h4isp, im4p, isp_setfile, sgx, trx, typec_phy,
};
use std::collections::HashMap;
use std::path::{Component, Path};

/// Inputs and results larger than this are refused.
const MAX_FILE: u64 = 256 << 20;
/// The limit for a dyld shared cache file, which is larger: iOS 15's
/// subcaches run to over 500 MB.
const MAX_DYLD_CACHE: u64 = 1 << 30;
/// The Wi-Fi address firmware carries in place of a unit's own. The platform
/// layer replaces it at boot.
const PLACEHOLDER_MAC: &str = "02:00:00:00:00:00";

/// A step this version knows, with its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Copy,
    BluetoolHcd,
    /// A regulatory table at its address in BlueTool.
    BluetoolRegulatory {
        address: u64,
        size: u64,
    },
    /// The SGX543 firmware container, for this kernel build.
    Sgx {
        build: String,
    },
    /// The SGX554 firmware container, for this kernel build.
    Sgx554 {
        build: String,
    },
    TrxAddNvram {
        nvram: String,
    },
    /// A text NVRAM with the placeholder address added when it has none.
    NvramAddMacaddr,
    Im4pPayload,
    /// A gzip file, inflated: the A10 camera ISP's firmware is one in the
    /// system volume.
    Gunzip,
    /// One member of a ZIP archive, checked against its CRC-32: the A9
    /// iPhones' modem images are in the IPSW's `.bbfw` archive.
    ZipMember {
        member: String,
    },
    /// An A9 camera set-file: the array H6ISP's selector pairs with this
    /// module's name, from the dyld cache file with H6ISP's code (the input)
    /// and the one with its data.
    IspSetfile {
        module: String,
        data: String,
    },
    /// Firmware or one module set-file from the armv7s H4ISPServices image.
    H4isp {
        module: Option<String>,
    },
    /// The CS42L75 codec's speaker protection firmware, from the IM4P
    /// payload of `<board>_CallanFirmware.im4p`.
    Cs42l75Clp,
    /// SmartIO firmware from the kext with this bundle id.
    Smartio {
        kext: String,
    },
    /// The USB3 PHY SRAM patch from the Type-C PHY kext with this bundle id.
    TypecPhySram {
        kext: String,
    },
    /// One whole section of a kext, found by bundle id in either kind of
    /// kernelcache.
    KextSection {
        bundle: String,
        segment: String,
        section: String,
    },
    Vxd,
    /// The VXD390 decoder's MTX image, from a decoded ARMv7 kernelcache.
    Vxd390,
    /// The A7 decoder's FSA image, assembled from AppleVXD393.
    Vxd393,
    /// A10/A11 video encoder firmware: the AVE2 image of AppleAVE2 whose hash
    /// is the output's.
    Ave2,
    /// A8/A8X/A9 video encoder firmware: the ARM image of AppleAVEH7 whose
    /// hash is the output's.
    AveH7,
    AgxG9p,
    AgxG9g,
    /// A11 GPU firmware, laid out as the A10's.
    AgxG10p,
    /// A9 GPU firmware, the one C0 image the driver knows.
    AgxG5p,
    /// A8 GPU firmware and its border colour table; the recipe's hash picks
    /// each from the candidates in the kernel.
    AgxG4pLdr,
    AgxG4pBorder,
    AgxG3Ldr,
    AopImage {
        coprocessor: String,
    },
    /// Touch firmware from an mtprops profile or MTFW personality; see `z2fw`.
    Touch {
        profile: String,
        kind: Touch,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Touch {
    RawPacket {
        key: String,
    },
    Packet {
        packet: String,
        load_address: u64,
        hbpp_version: u64,
    },
    Z2Packet {
        calibration_address: u64,
        calibration_size: u64,
    },
    /// The N1 controller's one packet, or its list of packets.
    Z2PacketN1(N1),
    Z2PacketsN1(N1),
    /// The list of packets with the profile's static calibrations.
    Z2PacketsN1CalibrationConfig(N1),
    Packets {
        packet: String,
    },
    PacketsRequested {
        packet: String,
        hbpp_version: u64,
    },
    Gen1 {
        packet: String,
        values: [u64; 5],
    },
    /// An MTFW personality's Z2 load items; with what its bootloader takes
    /// where the recipe says so.
    Mtfw {
        otp_preflight: bool,
        bootloader: Option<Bootloader>,
    },
    /// A HIDSPI controller's op list; with what its bootloader takes where
    /// the recipe says so.
    Hidspi(Option<Bootloader>),
}

/// What a recipe will do, worked out before anything is fetched.
#[derive(Debug)]
pub struct Plan<'a> {
    build: Vec<(&'a Output, Vec<Step>)>,
    /// Outputs not yet checked against real inputs; never built.
    pub pending: Vec<&'a str>,
    /// Outputs needing a step this version lacks: destination and step name.
    pub unsupported: Vec<(&'a str, &'a str)>,
}

impl<'a> Plan<'a> {
    /// Checks every output's steps and parameters.
    pub fn new(recipe: &'a Recipe) -> Result<Plan<'a>> {
        let mut plan = Plan {
            build: Vec::new(),
            pending: Vec::new(),
            unsupported: Vec::new(),
        };
        let mut seen = std::collections::HashSet::new();
        for output in &recipe.outputs {
            let dest = output.destination.as_str();
            if !seen.insert(dest) || !relative(dest) {
                return Err(Error::new(
                    Code::Format,
                    "destination is repeated or not a plain relative path",
                )
                .context(dest));
            }
            let first_reads_input = output.steps.first().is_some_and(|s| s.input.is_some());
            if !first_reads_input || output.steps.iter().skip(1).any(|s| s.input.is_some()) {
                return Err(
                    Error::new(Code::Format, "only the first step reads an input").context(dest),
                );
            }
            if let Check::Pending(_) = output.check {
                // Its result is what gets measured and pinned, so it may
                // only be made from inputs that are pinned themselves.
                let reads = output.steps.iter().flat_map(|step| {
                    let also = match step.name.as_str() {
                        "trx-add-nvram@1" => step.params.get("nvram"),
                        "isp-setfiles-from-dyld-cache@1" => step.params.get("data"),
                        _ => None,
                    }
                    .and_then(|v| v.as_str());
                    step.input.as_deref().into_iter().chain(also)
                });
                for name in reads {
                    if recipe.inputs.get(name).is_some_and(|input| input.sha256.is_none()) {
                        return Err(Error::new(
                            Code::Format,
                            format!("a pending output reads the unpinned input {name}"),
                        )
                        .context(dest));
                    }
                }
                plan.pending.push(dest);
                continue;
            }
            let mut steps = Vec::new();
            for raw in &output.steps {
                match parse(raw, recipe).context(dest)? {
                    Some(step) => steps.push(step),
                    None => {
                        plan.unsupported.push((dest, raw.name.as_str()));
                        break;
                    }
                }
            }
            if steps.len() == output.steps.len() {
                plan.build.push((output, steps));
            }
        }
        Ok(plan)
    }

    /// Makes every buildable output into `root`, checking each against its
    /// hash, and returns what was written.
    pub fn build(&self, inputs: &mut Inputs, root: &Path) -> Result<Vec<Written>> {
        self.build_heard(inputs, root, &mut |_, _| ())
    }

    /// [`Plan::build`], telling `heard` how many of how many parts are done:
    /// the files fetched ahead and the outputs made.
    pub fn build_heard(
        &self,
        inputs: &mut Inputs,
        root: &Path,
        heard: &mut dyn FnMut(usize, usize),
    ) -> Result<Vec<Written>> {
        let mut written = Vec::new();
        // An output already there with the hash the recipe pins is kept:
        // nothing is fetched for it again (the dyld cache's set-files are
        // read in parts from Apple's servers, for minutes, every time).
        let mut build = Vec::new();
        for entry in &self.build {
            match kept(root, entry.0) {
                Some(done) => written.push(done),
                None => build.push(entry),
            }
        }
        // The inputs read whole; the dyld cache ones are read in parts.
        let whole: Vec<&str> = build
            .iter()
            .filter(|(_, steps)| {
                !matches!(
                    steps.first(),
                    Some(Step::H4isp { .. } | Step::IspSetfile { .. })
                )
            })
            .flat_map(|(output, steps)| {
                let nvram = steps.iter().filter_map(|step| match step {
                    Step::TrxAddNvram { nvram } => Some(nvram.as_str()),
                    _ => None,
                });
                output.steps[0].input.as_deref().into_iter().chain(nvram)
            })
            .collect();
        let parts = inputs.to_prefetch(&whole)? + build.len();
        let mut done = 0;
        heard(done, parts);
        inputs.prefetch(&whole, MAX_FILE, &mut || {
            done += 1;
            heard(done, parts);
        })?;
        let mut kernels = HashMap::new();
        let mut setfiles = Setfiles::new(&build);
        let mut cameras = HashMap::new();
        for (output, steps) in build {
            let dest = &output.destination;
            let bytes = run(output, steps, inputs, &mut kernels, &mut setfiles, &mut cameras)
                .context(dest)?;
            let actual = sha256(&bytes);
            if let Check::Sha256(expected) = &output.check {
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(Error::new(
                        Code::Format,
                        format!("SHA-256 is {actual}, the recipe expects {expected}"),
                    )
                    .context(dest));
                }
            }
            written.push(write(root, dest, &bytes)?);
            done += 1;
            heard(done, parts);
        }
        Ok(written)
    }
}

/// The record of `output` when `root` already holds it with the hash the
/// recipe pins.
fn kept(root: &Path, output: &Output) -> Option<Written> {
    let Check::Sha256(expected) = &output.check else {
        return None;
    };
    let path = root.join(&output.destination);
    let size = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.is_file())?
        .len();
    let actual = sha256(&std::fs::read(&path).ok()?);
    actual.eq_ignore_ascii_case(expected).then(|| Written {
        destination: output.destination.clone(),
        size,
        sha256: actual,
    })
}

/// Decoded kernels by input name, so several outputs share one decode.
type Kernels = HashMap<String, Vec<u8>>;

/// Set-files carved from a pair of dyld cache files (the one with H6ISP's
/// code, the one with its data; one and the same before iOS 15), by
/// module. The files are hundreds of MB to over a GB, so they are read in
/// parts, only where H6ISP is, once for every set-file the plan takes from
/// them; files the cache has whole are read from there.
#[derive(Default)]
struct Setfiles {
    wanted: HashMap<CachePair, Vec<String>>,
    carved: HashMap<CachePair, HashMap<String, Result<Vec<u8>>>>,
}

/// The input names of the dyld cache file with the code, and of the one with
/// the data.
type CachePair = (String, String);

/// A file read in parts, as the dyld cache reader takes one.
struct Parts<S>(S);

impl<S: Source> dyld_cache::Reader for Parts<S> {
    type Error = Error;

    fn size(&self) -> u64 {
        self.0.size()
    }

    fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.0.read_at(offset, len)
    }
}

impl Setfiles {
    fn new(build: &[&(&Output, Vec<Step>)]) -> Setfiles {
        let mut setfiles = Setfiles::default();
        for (output, steps) in build.iter().copied() {
            let code = output.steps[0].input.clone().unwrap_or_default();
            for step in steps {
                if let Step::IspSetfile { module, data } = step {
                    let pair = (code.clone(), data.clone());
                    setfiles
                        .wanted
                        .entry(pair)
                        .or_default()
                        .push(module.clone());
                }
            }
        }
        setfiles
    }

    fn get(
        &mut self,
        inputs: &mut Inputs,
        code: &str,
        data: &str,
        module: &str,
    ) -> Result<Vec<u8>> {
        let pair = (code.to_owned(), data.to_owned());
        if !self.carved.contains_key(&pair) {
            let mut names = vec![code];
            if data != code {
                names.push(data);
            }
            let wanted = self.wanted.get(&pair).cloned().unwrap_or_default();
            let whole = names
                .iter()
                .map(|name| inputs.cached(name, MAX_DYLD_CACHE))
                .collect::<Result<Option<Vec<_>>>>()?;
            let carved = match whole {
                Some(files) => {
                    let mut cache = dyld_cache::Cache::new(files.iter().map(|f| &f[..]).collect())?;
                    carve(&mut cache, &wanted, |e| e.into())
                }
                None => {
                    let files = inputs.open_system(&names)?;
                    let mut cache = dyld_cache::Cache::new(files.into_iter().map(Parts).collect())?;
                    carve(&mut cache, &wanted, |e| e)
                }
            };
            self.carved.insert(pair.clone(), carved);
        }
        match self.carved[&pair].get(module) {
            Some(setfile) => setfile.clone(),
            None => unreachable!("the plan's set-files are all carved"),
        }
    }
}

/// Each module's set-file from `cache`, or why there is none.
fn carve<R: dyld_cache::Reader>(
    cache: &mut dyld_cache::Cache<R>,
    modules: &[String],
    error: impl Fn(R::Error) -> Error,
) -> HashMap<String, Result<Vec<u8>>> {
    modules
        .iter()
        .map(|module| {
            let setfile = isp_setfile::from_dyld_cache(cache, module).map_err(&error);
            (module.clone(), setfile)
        })
        .collect()
}

fn run(
    output: &Output,
    steps: &[Step],
    inputs: &mut Inputs,
    kernels: &mut Kernels,
    setfiles: &mut Setfiles,
    cameras: &mut HashMap<String, h4isp::Services>,
) -> Result<Vec<u8>> {
    let first = output.steps[0].input.as_deref().unwrap_or_default();
    // The armv7s cache exceeds the normal file limit. Read it once per input,
    // then retain only the two H4ISP sections for the other sensor modules.
    let (mut data, steps) = match steps.split_first() {
        Some((Step::H4isp { module }, rest)) => {
            if !cameras.contains_key(first) {
                let cache = inputs.get(first, MAX_DYLD_CACHE)?.bytes;
                cameras.insert(first.to_owned(), h4isp::Services::from_cache(&cache)?);
            }
            (cameras[first].output(module.as_deref())?.to_vec(), rest)
        }
        // Read once for all outputs, through `setfiles`.
        Some((Step::IspSetfile { .. }, _)) => (Vec::new(), steps),
        _ => (inputs.get(first, MAX_FILE)?.bytes, steps),
    };
    for step in steps {
        data = match step {
            Step::IspSetfile { module, data } => setfiles.get(inputs, first, data, module)?,
            Step::Smartio { kext } => {
                kernelcache::smartio(&Kernelcache::new(kernel(kernels, first, &data)?)?, kext)?
                    .to_vec()
            }
            Step::TypecPhySram { kext } => {
                typec_phy::sram(&Kernelcache::new(kernel(kernels, first, &data)?)?, kext)?
            }
            Step::KextSection {
                bundle,
                segment,
                section,
            } => kernelcache::kext_section(
                &Kernelcache::new(kernel(kernels, first, &data)?)?,
                bundle,
                segment,
                section,
            )?
            .to_vec(),
            Step::Vxd => {
                kernelcache::vxd(&Kernelcache::new(kernel(kernels, first, &data)?)?)?.to_vec()
            }
            Step::Vxd390 => kernelcache::vxd390(&Kernelcache::new(&data)?)?,
            Step::Vxd393 => {
                kernelcache::vxd393(&Kernelcache::new(kernel(kernels, first, &data)?)?)?
            }
            Step::Ave2 => pinned(
                output,
                kernelcache::ave2_images(&Kernelcache::new(kernel(kernels, first, &data)?)?)?,
                "video encoder firmware",
            )?,
            Step::AveH7 => pinned(
                output,
                kernelcache::aveh7_images(&Kernelcache::new(kernel(kernels, first, &data)?)?)?,
                "video encoder firmware",
            )?,
            Step::AgxG9p => {
                kernelcache::agx_g9p(&Kernelcache::new(kernel(kernels, first, &data)?)?)?.to_vec()
            }
            Step::AgxG9g => {
                kernelcache::agx_g9g(&Kernelcache::new(kernel(kernels, first, &data)?)?)?.to_vec()
            }
            Step::AgxG10p => {
                kernelcache::agx_g10p(&Kernelcache::new(kernel(kernels, first, &data)?)?)?.to_vec()
            }
            Step::AgxG5p => {
                let image =
                    kernelcache::agx_g5p(&Kernelcache::new(kernel(kernels, first, &data)?)?)?;
                if !sha256(image).eq_ignore_ascii_case(kernelcache::AGX_G5P_SHA256) {
                    return Err(Error::new(
                        Code::Format,
                        "the kernelcache's G5P firmware is not the C0 image the driver knows",
                    ));
                }
                image.to_vec()
            }
            Step::AgxG4pLdr => pinned(
                output,
                kernelcache::agx_g4p_ldrs(kernel(kernels, first, &data)?),
                "A8 GPU firmware",
            )?,
            Step::AgxG4pBorder => pinned(
                output,
                kernelcache::agx_g4p_borders(kernel(kernels, first, &data)?),
                "A8 GPU border colour table",
            )?,
            Step::AgxG3Ldr => pinned(
                output,
                kernelcache::agx_g3_ldrs(kernel(kernels, first, &data)?),
                "A7 GPU firmware",
            )?,
            Step::AopImage { coprocessor } => aop::image(&data, coprocessor)?,
            Step::Touch { profile, kind } => touch(&data, profile, kind)?,
            Step::Copy => data,
            // BlueTool holds several streams; the recipe's hash picks one.
            Step::BluetoolHcd => {
                pinned(output, bluetool::hcd_streams(&data), "Bluetooth firmware")?
            }
            Step::BluetoolRegulatory { address, size } => {
                bluetool::regulatory(&data, *address, *size)?.to_vec()
            }
            // A 32-bit kernel, decoded: the input's own business.
            Step::Sgx { build } => sgx::extract(&data, build)?,
            Step::Sgx554 { build } => sgx::extract_sgx554(&data, build)?,
            Step::TrxAddNvram { nvram } => {
                trx::add_nvram(&data, &inputs.get(nvram, MAX_FILE)?.bytes, PLACEHOLDER_MAC)?
            }
            Step::NvramAddMacaddr => brcm_nvram::add_macaddr(&data, PLACEHOLDER_MAC)?,
            Step::Cs42l75Clp => cs42l75::clp_firmware(&data)?,
            Step::Im4pPayload => {
                let payload = im4p::payload(&data)?;
                if payload.starts_with(b"bvx") {
                    return Err(Error::new(Code::Format, "IM4P payload is compressed"));
                }
                payload.to_vec()
            }
            Step::H4isp { module } => h4isp::Services::from_cache(&data)?
                .output(module.as_deref())?
                .to_vec(),
            Step::Gunzip => gunzip(&data, MAX_FILE)?,
            Step::ZipMember { member } => Archive::open(data)?.read(member, MAX_FILE)?,
        };
    }
    Ok(data)
}

/// The contents of a gzip file, every member of it as gzip(1) gives them, up
/// to `limit` bytes. Each member's CRC and length are checked.
fn gunzip(data: &[u8], limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    if !data.starts_with(&[0x1f, 0x8b]) {
        return Err(Error::new(Code::Format, "not a gzip file"));
    }
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(data)
        .take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::new(Code::Format, format!("gzip: {e}")))?;
    if out.len() as u64 > limit {
        return Err(Error::new(
            Code::Format,
            format!("gzip file inflates to more than {limit} bytes"),
        ));
    }
    Ok(out)
}

fn touch(data: &[u8], profile: &str, kind: &Touch) -> Result<Vec<u8>> {
    let mtprops = || Profile::from_mtprops(data, profile);
    Ok(match kind {
        Touch::RawPacket { key } => z2fw::raw_z2_packet(&mtprops()?, key)?,
        Touch::Packet {
            packet,
            load_address,
            hbpp_version,
        } => z2fw::from_packet(&mtprops()?, packet, *load_address, *hbpp_version)?,
        Touch::Z2Packet {
            calibration_address,
            calibration_size,
        } => z2fw::from_z2_packet(&mtprops()?, *calibration_address, *calibration_size)?,
        Touch::Z2PacketN1(board) => z2fw::from_z2_packet_n1(&mtprops()?, board)?,
        Touch::Z2PacketsN1(board) => z2fw::from_z2_packets_n1(&mtprops()?, board)?,
        Touch::Z2PacketsN1CalibrationConfig(board) => {
            z2fw::from_z2_packets_n1_calibration_config(&mtprops()?, board)?
        }
        Touch::Packets { packet } => z2fw::from_packets(&mtprops()?, packet)?,
        Touch::PacketsRequested {
            packet,
            hbpp_version,
        } => z2fw::from_packets_requested(&mtprops()?, packet, *hbpp_version)?,
        Touch::Gen1 {
            packet,
            values: [touch_maximum, prox_maximum, fll_mval, ref_clk_div, clk32_clock_enable],
        } => {
            let board = Gen1 {
                touch_maximum: *touch_maximum,
                prox_maximum: *prox_maximum,
                fll_mval: *fll_mval,
                ref_clk_div: *ref_clk_div,
                clk32_clock_enable: *clk32_clock_enable,
            };
            z2fw::from_gen1(&mtprops()?, packet, &board)?
        }
        Touch::Mtfw {
            otp_preflight,
            bootloader,
        } => z2fw::from_mtfw(data, profile, *otp_preflight, bootloader.as_ref())?,
        Touch::Hidspi(bootloader) => z2fw::hidspi_from_mtfw(data, profile, bootloader.as_ref())?,
    })
}

/// The candidate with the output's pinned hash.
fn pinned(output: &Output, candidates: Vec<&[u8]>, what: &str) -> Result<Vec<u8>> {
    let Check::Sha256(expected) = &output.check else {
        unreachable!("pending outputs are not built")
    };
    candidates
        .into_iter()
        .find(|c| sha256(c).eq_ignore_ascii_case(expected))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::new(Code::Format, format!("no {what} with the recipe's hash")))
}

/// The decoded kernel for input `name`. A kernelcache input is the decoded
/// Mach-O already (that is what its hash covers); an IM4P, such as a recipe's
/// plain archive member, is decoded the first time.
fn kernel<'k>(kernels: &'k mut Kernels, name: &str, data: &[u8]) -> Result<&'k [u8]> {
    if !kernels.contains_key(name) {
        let decoded = if data.starts_with(&MH_MAGIC_64) || data.starts_with(&FAT_MAGIC) {
            orchard_formats::macho::arm64(data)?.to_vec()
        } else {
            kernelcache::decode(data)?
        };
        kernels.insert(name.to_owned(), decoded);
    }
    Ok(&kernels[name])
}

/// A 64-bit Mach-O, and a universal binary, as their files start.
const MH_MAGIC_64: [u8; 4] = [0xcf, 0xfa, 0xed, 0xfe];
const FAT_MAGIC: [u8; 4] = [0xca, 0xfe, 0xba, 0xbe];

/// The step for a recipe step, `None` if this version does not know it.
fn parse(raw: &catalog::Step, recipe: &Recipe) -> Result<Option<Step>> {
    let string = |name: &str| -> Result<String> {
        raw.params
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| {
                Error::new(
                    Code::Format,
                    format!("step {} needs a text parameter {name}", raw.name),
                )
            })
    };
    let int = |name: &str| -> Result<u64> {
        raw.params
            .get(name)
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                Error::new(
                    Code::Format,
                    format!("step {} needs an integer parameter {name}", raw.name),
                )
            })
    };
    let flag = |name: &str| -> Result<bool> {
        raw.params
            .get(name)
            .and_then(|v| v.as_bool())
            .ok_or_else(|| {
                Error::new(
                    Code::Format,
                    format!("step {} needs a true/false parameter {name}", raw.name),
                )
            })
    };
    let touch = |kind: Touch| -> Result<Step> {
        Ok(Step::Touch {
            profile: string("profile")?,
            kind,
        })
    };
    let (step, expected): (Step, &[&str]) = match raw.name.as_str() {
        "z2-packet-from-mtprops@1" => {
            if raw.params.contains_key("key") {
                (
                    touch(Touch::RawPacket {
                        key: string("key")?,
                    })?,
                    &["key", "profile"],
                )
            } else {
                (
                    touch(Touch::RawPacket {
                        key: "Constructed Firmware".into(),
                    })?,
                    &["profile"],
                )
            }
        }
        "z2fw-from-mtprops@1" => (
            touch(Touch::Packet {
                packet: string("packet")?,
                load_address: int("load_address")?,
                hbpp_version: int("hbpp_version")?,
            })?,
            &["hbpp_version", "load_address", "packet", "profile"],
        ),
        "z2fw-from-z2-packet@1" => (
            touch(Touch::Z2Packet {
                calibration_address: int("calibration_address")?,
                calibration_size: int("calibration_size")?,
            })?,
            &["calibration_address", "calibration_size", "profile"],
        ),
        "z2fw-from-z2-packet@2" | "z2fw-from-z2-packet@3" | "z2fw-from-z2-packet@4" => {
            let board = N1 {
                calibration_address: int("calibration_address")?,
                calibration_size: int("calibration_size")?,
                prox_address: int("prox_address")?,
                prox_size: int("prox_size")?,
            };
            let kind = match &raw.name[raw.name.len() - 2..] {
                "@2" => Touch::Z2PacketN1(board),
                "@3" => Touch::Z2PacketsN1(board),
                _ => Touch::Z2PacketsN1CalibrationConfig(board),
            };
            (
                touch(kind)?,
                &[
                    "calibration_address",
                    "calibration_size",
                    "profile",
                    "prox_address",
                    "prox_size",
                ],
            )
        }
        "z2fw-from-mtprops@2" => (
            touch(Touch::Packets {
                packet: string("packet")?,
            })?,
            &["packet", "profile"],
        ),
        "z2fw-from-mtprops@3" => {
            let values = [
                int("touch_maximum")?,
                int("prox_maximum")?,
                int("fll_mval")?,
                int("ref_clk_div")?,
                int("clk32_clock_enable")?,
            ];
            (
                touch(Touch::Gen1 {
                    packet: string("packet")?,
                    values,
                })?,
                &[
                    "clk32_clock_enable",
                    "fll_mval",
                    "packet",
                    "profile",
                    "prox_maximum",
                    "ref_clk_div",
                    "touch_maximum",
                ],
            )
        }
        "z2fw-from-mtprops@4" => (
            touch(Touch::PacketsRequested {
                packet: string("packet")?,
                hbpp_version: int("hbpp_version")?,
            })?,
            &["hbpp_version", "packet", "profile"],
        ),
        "z2fw-from-mtfw@1" => (
            touch(Touch::Mtfw {
                otp_preflight: flag("otp_preflight")?,
                bootloader: None,
            })?,
            &["otp_preflight", "profile"],
        ),
        "z2fw-from-mtfw@2" => (
            touch(Touch::Mtfw {
                otp_preflight: flag("otp_preflight")?,
                bootloader: Some(Bootloader {
                    hbpp_version: int("hbpp_version")?,
                    blob_size: int("blob_size")?,
                }),
            })?,
            &["blob_size", "hbpp_version", "otp_preflight", "profile"],
        ),
        "hidspi-from-mtfw@1" => (touch(Touch::Hidspi(None))?, &["profile"]),
        "hidspi-from-mtfw@2" => (
            touch(Touch::Hidspi(Some(Bootloader {
                hbpp_version: int("hbpp_version")?,
                blob_size: int("blob_size")?,
            })))?,
            &["blob_size", "hbpp_version", "profile"],
        ),
        "copy@1" => (Step::Copy, &[]),
        "bluetool-hcd@1" => (Step::BluetoolHcd, &[]),
        "bluetool-regulatory@1" => (
            Step::BluetoolRegulatory {
                address: int("address")?,
                size: int("size")?,
            },
            &["address", "size"],
        ),
        "sgx543-from-kernelcache@1" => (
            Step::Sgx {
                build: string("build")?,
            },
            &["build"],
        ),
        "sgx554-from-kernelcache@1" => (
            Step::Sgx554 {
                build: string("build")?,
            },
            &["build"],
        ),
        "im4p-payload@1" => (Step::Im4pPayload, &[]),
        "h4isp-from-services@1" if raw.params.contains_key("module") => (
            Step::H4isp {
                module: Some(string("module")?),
            },
            &["module"],
        ),
        "h4isp-from-services@1" => (Step::H4isp { module: None }, &[]),
        "gunzip@1" => (Step::Gunzip, &[]),
        "zip-member@1" => (
            Step::ZipMember {
                member: string("member")?,
            },
            &["member"],
        ),
        "isp-setfiles-from-dyld-cache@1" => {
            let module = string("module")?;
            isp_setfile::magic(&module)?;
            (
                Step::IspSetfile {
                    module,
                    data: string("data")?,
                },
                &["data", "module"],
            )
        }
        "cs42l75-clp@1" => (Step::Cs42l75Clp, &[]),
        "smartio-from-kernelcache@1" => (
            Step::Smartio {
                kext: kernelcache::SMARTIO_KEXTS[0].to_owned(),
            },
            &[],
        ),
        "smartio-from-kernelcache@2" => {
            let kext = string("kext")?;
            if !kernelcache::SMARTIO_KEXTS.contains(&kext.as_str()) {
                return Err(Error::new(
                    Code::Format,
                    format!("unknown SmartIO kext {kext}"),
                ));
            }
            (Step::Smartio { kext }, &["kext"])
        }
        "typec-phy-sram-from-kernelcache@1" => {
            let kext = string("kext")?;
            if !typec_phy::kexts().any(|k| k == kext) {
                return Err(Error::new(
                    Code::Format,
                    format!("unknown Type-C PHY kext {kext}"),
                ));
            }
            (Step::TypecPhySram { kext }, &["kext"])
        }
        "section-from-kernelcache@1" => (
            Step::KextSection {
                bundle: string("bundle")?,
                segment: string("segment")?,
                section: string("section")?,
            },
            &["bundle", "section", "segment"],
        ),
        "vxd-firmware-from-kernelcache@1" => (Step::Vxd, &[]),
        "vxd390-firmware-from-kernelcache@1" => (Step::Vxd390, &[]),
        "vxd393-firmware-from-kernelcache@1" => (Step::Vxd393, &[]),
        "ave2-firmware-from-kernelcache@1" => (Step::Ave2, &[]),
        "aveh7-firmware-from-kernelcache@1" => (Step::AveH7, &[]),
        "agx-g9p-firmware-from-kernelcache@1" => (Step::AgxG9p, &[]),
        "agx-g9g-firmware-from-kernelcache@1" => (Step::AgxG9g, &[]),
        "agx-g10p-firmware-from-kernelcache@1" => (Step::AgxG10p, &[]),
        "agx-g5p-ldr-from-kernelcache@1" => (Step::AgxG5p, &[]),
        "agx-g4p-ldr-from-kernelcache@1" => (Step::AgxG4pLdr, &[]),
        "agx-g4p-border-from-kernelcache@1" => (Step::AgxG4pBorder, &[]),
        "agx-g3-ldr-from-kernelcache@1" => (Step::AgxG3Ldr, &[]),
        "aop-image@1" => (
            Step::AopImage {
                coprocessor: string("coprocessor")?,
            },
            &["coprocessor"],
        ),
        "trx-add-nvram@1" => {
            if string("placeholder_mac")? != PLACEHOLDER_MAC {
                return Err(Error::new(
                    Code::Format,
                    format!("Wi-Fi firmware must carry the address {PLACEHOLDER_MAC}"),
                ));
            }
            (
                Step::TrxAddNvram {
                    nvram: string("nvram")?,
                },
                &["nvram", "placeholder_mac"],
            )
        }
        "nvram-add-macaddr@1" => {
            if string("placeholder_mac")? != PLACEHOLDER_MAC {
                return Err(Error::new(
                    Code::Format,
                    format!("Wi-Fi NVRAM must carry the address {PLACEHOLDER_MAC}"),
                ));
            }
            (Step::NvramAddMacaddr, &["placeholder_mac"])
        }
        _ => return Ok(None),
    };
    let mut names: Vec<_> = raw.params.keys().map(String::as_str).collect();
    names.sort_unstable();
    if names != expected {
        return Err(Error::new(
            Code::Format,
            format!(
                "step {} has parameters {names:?}, expected {expected:?}",
                raw.name
            ),
        ));
    }
    let mut needed = raw.input.iter().chain(match &step {
        Step::TrxAddNvram { nvram } => Some(nvram),
        Step::IspSetfile { data, .. } => Some(data),
        _ => None,
    });
    if let Some(missing) = needed.find(|n| !recipe.inputs.contains_key(*n)) {
        return Err(Error::new(
            Code::Format,
            format!("step {} reads unknown input {missing}", raw.name),
        ));
    }
    Ok(Some(step))
}

fn relative(path: &str) -> bool {
    let path = Path::new(path);
    path.components().all(|c| matches!(c, Component::Normal(_)))
        && path.components().next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Board, Catalog, Input, Ipsw, Location};
    use orchard_cache::store::{Key, Store};
    use std::collections::BTreeMap;

    fn step(name: &str, input: Option<&str>, params: &[(&str, &str)]) -> catalog::Step {
        catalog::Step {
            name: name.into(),
            input: input.map(Into::into),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::Value::from(*v)))
                .collect(),
        }
    }

    fn output(dest: &str, data: &[u8], steps: Vec<catalog::Step>) -> Output {
        Output {
            destination: dest.into(),
            check: Check::Sha256(sha256(data)),
            steps,
        }
    }

    fn recipe(inputs: &[(&str, &[u8])], outputs: Vec<Output>) -> Recipe {
        Recipe {
            ipsw: Ipsw {
                version: "1".into(),
                build: "1A1".into(),
                url: "https://example.com/x.ipsw".into(),
                size: 1,
                sha256: "00".into(),
            },
            inputs: inputs
                .iter()
                .map(|(name, data)| {
                    (
                        name.to_string(),
                        Input {
                            location: Location::Member(name.to_string()),
                            sha256: Some(sha256(data)),
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>(),
            outputs,
            keys: Default::default(),
            samsung: None,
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

    #[test]
    fn sgx554_step_takes_a_build() {
        let recipe = recipe(&[("kernelcache", b"kernel")], vec![]);
        let plain = step(
            "sgx554-from-kernelcache@1",
            Some("kernelcache"),
            &[("build", "14G60")],
        );
        assert_eq!(
            parse(&plain, &recipe).unwrap(),
            Some(Step::Sgx554 {
                build: "14G60".into()
            })
        );
        let missing = step("sgx554-from-kernelcache@1", Some("kernelcache"), &[]);
        assert!(parse(&missing, &recipe).is_err());
    }

    #[test]
    fn gpu_firmware_steps_are_supported_without_parameters() {
        let steps = [
            ("agx-g9p-firmware-from-kernelcache@1", "t8010", Step::AgxG9p),
            (
                "agx-g10p-firmware-from-kernelcache@1",
                "t8015",
                Step::AgxG10p,
            ),
        ];
        for (name, chip, built) in steps {
            let plan_of = |params: &[(&str, &str)]| {
                let recipe = recipe(
                    &[("kernelcache", b"kernel")],
                    vec![output(
                        &format!("lib/firmware/apple/gfx-{chip}.bin"),
                        b"gpu",
                        vec![step(name, Some("kernelcache"), params)],
                    )],
                );
                Plan::new(&recipe).map(|plan| {
                    assert!(plan.unsupported.is_empty());
                    plan.build[0].1.clone()
                })
            };
            assert_eq!(plan_of(&[]).unwrap(), [built]);
            assert_eq!(plan_of(&[("x", "1")]).unwrap_err().code, Code::Format);
        }
    }

    #[test]
    fn smartio_step_takes_a_known_kext() {
        let plan_of = |kext: &str| {
            let recipe = recipe(
                &[("kernelcache", b"kernel")],
                vec![output(
                    "lib/firmware/apple/smartio.bin",
                    b"fw",
                    vec![step(
                        "smartio-from-kernelcache@2",
                        Some("kernelcache"),
                        &[("kext", kext)],
                    )],
                )],
            );
            Plan::new(&recipe).map(|plan| plan.build[0].1.clone())
        };
        for kext in kernelcache::SMARTIO_KEXTS {
            assert_eq!(
                plan_of(kext).unwrap(),
                [Step::Smartio {
                    kext: (*kext).into()
                }]
            );
        }
        assert!(kernelcache::SMARTIO_KEXTS.contains(&"com.apple.driver.AppleT8015SmartIO"));
        assert_eq!(
            plan_of("com.apple.driver.Other").unwrap_err().code,
            Code::Format
        );
    }

    #[test]
    fn typec_phy_sram_step_takes_a_known_kext() {
        let plan_of = |kext: &str| {
            let recipe = recipe(
                &[("kernelcache", b"kernel")],
                vec![output(
                    "lib/firmware/apple/t8027-usb3-sram.bin",
                    b"fw",
                    vec![step(
                        "typec-phy-sram-from-kernelcache@1",
                        Some("kernelcache"),
                        &[("kext", kext)],
                    )],
                )],
            );
            Plan::new(&recipe).map(|plan| plan.build[0].1.clone())
        };
        let kext = "com.apple.driver.AppleT8027TypeCPhy";
        assert_eq!(
            plan_of(kext).unwrap(),
            [Step::TypecPhySram { kext: kext.into() }]
        );
        assert_eq!(
            plan_of("com.apple.driver.AppleT8020TypeCPhy")
                .unwrap_err()
                .code,
            Code::Format
        );
    }

    #[test]
    fn g9g_gpu_firmware_step_is_supported_without_parameters() {
        let recipe = recipe(
            &[("kernelcache", b"kernel")],
            vec![output(
                "lib/firmware/apple/gfx-t8011.bin",
                b"gpu",
                vec![step(
                    "agx-g9g-firmware-from-kernelcache@1",
                    Some("kernelcache"),
                    &[],
                )],
            )],
        );
        let plan = Plan::new(&recipe).unwrap();
        assert!(plan.unsupported.is_empty());
        assert_eq!(plan.build[0].1, [Step::AgxG9g]);
    }

    #[test]
    fn vxd393_takes_only_a_kernelcache() {
        let recipe = recipe(&[("kernelcache", b"kernel")], vec![]);
        let name = "vxd393-firmware-from-kernelcache@1";
        let plain = step(name, Some("kernelcache"), &[]);
        assert_eq!(parse(&plain, &recipe).unwrap(), Some(Step::Vxd393));
        let extra = step(name, Some("kernelcache"), &[("offset", "123")]);
        assert!(parse(&extra, &recipe).is_err());
    }

    #[test]
    fn the_video_encoder_step_takes_no_parameters() {
        let recipe = recipe(&[("kernelcache", b"kernel")], vec![]);
        for (name, expected) in [
            ("ave2-firmware-from-kernelcache@1", Step::Ave2),
            ("aveh7-firmware-from-kernelcache@1", Step::AveH7),
        ] {
            let plain = step(name, Some("kernelcache"), &[]);
            assert_eq!(parse(&plain, &recipe).unwrap(), Some(expected));
            let extra = step(name, Some("kernelcache"), &[("chip", "rhea")]);
            assert!(parse(&extra, &recipe).is_err());
        }
    }

    #[test]
    fn kext_section_step_takes_bundle_segment_and_section() {
        let params = [
            ("bundle", "com.example.firmware"),
            ("segment", "__DATA"),
            ("section", "fwFirmwareImage"),
        ];
        let plan_of = |params: &[(&str, &str)]| {
            let recipe = recipe(
                &[("kernelcache", b"kernel")],
                vec![output(
                    "lib/firmware/apple/x.bin",
                    b"fw",
                    vec![step(
                        "section-from-kernelcache@1",
                        Some("kernelcache"),
                        params,
                    )],
                )],
            );
            Plan::new(&recipe).map(|plan| plan.build[0].1.clone())
        };
        assert_eq!(
            plan_of(&params).unwrap(),
            [Step::KextSection {
                bundle: "com.example.firmware".into(),
                segment: "__DATA".into(),
                section: "fwFirmwareImage".into(),
            }]
        );
        // Each parameter is needed, and nothing else is taken.
        for missing in 0..params.len() {
            let mut fewer = params.to_vec();
            fewer.remove(missing);
            assert_eq!(plan_of(&fewer).unwrap_err().code, Code::Format);
        }
        let mut more = params.to_vec();
        more.push(("size", "16"));
        assert_eq!(plan_of(&more).unwrap_err().code, Code::Format);
    }

    #[test]
    fn a7_a8_and_a9_gpu_firmware_steps_are_supported_without_parameters() {
        let steps = [
            ("agx-g5p-ldr-from-kernelcache@1", Step::AgxG5p),
            ("agx-g4p-ldr-from-kernelcache@1", Step::AgxG4pLdr),
            ("agx-g4p-border-from-kernelcache@1", Step::AgxG4pBorder),
            ("agx-g3-ldr-from-kernelcache@1", Step::AgxG3Ldr),
        ];
        let outputs = steps
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                output(
                    &format!("lib/firmware/apple/{i}.bin"),
                    b"gpu",
                    vec![step(name, Some("kernelcache"), &[])],
                )
            })
            .collect();
        let recipe = recipe(&[("kernelcache", b"kernel")], outputs);
        let plan = Plan::new(&recipe).unwrap();
        assert!(plan.unsupported.is_empty());
        let built: Vec<_> = plan.build.iter().map(|(_, s)| s[0].clone()).collect();
        assert_eq!(built, steps.map(|(_, s)| s));
        let extra = step(
            "agx-g4p-ldr-from-kernelcache@1",
            Some("kernelcache"),
            &[("x", "1")],
        );
        let recipe = self::recipe(
            &[("kernelcache", b"kernel")],
            vec![output("lib/a", b"a", vec![extra])],
        );
        assert_eq!(Plan::new(&recipe).unwrap_err().code, Code::Format);
    }

    /// Every board of an orchard checkout, where `ORCHARD_TEST_DATA` names
    /// one: its peripheral recipe is read, with every input form in it, and
    /// every output's steps, with their parameters and kexts, are ones this
    /// version runs. Nothing a board's data asks for may be left out
    /// without a word: when orchard gains a step, this fails until it is
    /// here too. CI runs it against orchard's main branch.
    #[test]
    fn every_board_of_an_orchard_checkout_gets_all_its_firmware() {
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = Catalog::open(Path::new(&dir)).unwrap();
        let (mut failed, mut read) = (Vec::new(), 0);
        for name in catalog.boards().unwrap() {
            let board = catalog.board(&name).unwrap();
            let recipe = match board.recipe(crate::catalog::Kind::Peripheral) {
                Ok(recipe) => recipe,
                Err(e) if e.code == Code::NotFound => continue,
                Err(e) => {
                    failed.push(format!("{name}: {e}"));
                    continue;
                }
            };
            read += 1;
            match Plan::new(&recipe) {
                Ok(plan) => failed.extend(
                    plan.unsupported
                        .iter()
                        .map(|(dest, step)| format!("{name}: {dest} needs {step}")),
                ),
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
        assert!(read > 0, "{dir} has no board with a firmware recipe");
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    #[test]
    fn z2fw_mtfw_step_versions_take_their_parameters() {
        let recipe = recipe(&[("mtfw", b"x")], vec![]);
        let with = |name: &str, numbers: &[(&str, u64)]| {
            let mut step = step(name, Some("mtfw"), &[("profile", "P,1")]);
            step.params.insert("otp_preflight".to_string(), false.into());
            for (key, value) in numbers {
                step.params.insert(key.to_string(), (*value).into());
            }
            parse(&step, &recipe)
        };
        let touch = |bootloader| Step::Touch {
            profile: "P,1".into(),
            kind: Touch::Mtfw {
                otp_preflight: false,
                bootloader,
            },
        };
        assert_eq!(with("z2fw-from-mtfw@1", &[]).unwrap(), Some(touch(None)));
        assert_eq!(
            with(
                "z2fw-from-mtfw@2",
                &[("hbpp_version", 0x104), ("blob_size", 0x3f0)]
            )
            .unwrap(),
            Some(touch(Some(Bootloader {
                hbpp_version: 0x104,
                blob_size: 0x3f0,
            })))
        );
        assert!(with("z2fw-from-mtfw@1", &[("blob_size", 0x3f0)]).is_err());
        assert!(with("z2fw-from-mtfw@2", &[("hbpp_version", 0x104)]).is_err());
    }

    #[test]
    fn z2fw_n1_step_versions_take_their_parameters() {
        let recipe = recipe(&[("mtprops", b"x")], vec![]);
        let numbers = [
            ("calibration_address", 0x1000_9000),
            ("calibration_size", 1024),
            ("prox_address", 0x1000_9600),
            ("prox_size", 128),
        ];
        let with = |name: &str, numbers: &[(&str, u64)]| {
            let mut step = step(name, Some("mtprops"), &[("profile", "P,1")]);
            for (key, value) in numbers {
                step.params.insert(key.to_string(), (*value).into());
            }
            parse(&step, &recipe)
        };
        let board = N1 {
            calibration_address: 0x1000_9000,
            calibration_size: 1024,
            prox_address: 0x1000_9600,
            prox_size: 128,
        };
        let touch = |kind| {
            Some(Step::Touch {
                profile: "P,1".into(),
                kind,
            })
        };
        assert_eq!(
            with("z2fw-from-z2-packet@2", &numbers).unwrap(),
            touch(Touch::Z2PacketN1(board))
        );
        assert_eq!(
            with("z2fw-from-z2-packet@3", &numbers).unwrap(),
            touch(Touch::Z2PacketsN1(board))
        );
        assert_eq!(
            with("z2fw-from-z2-packet@4", &numbers).unwrap(),
            touch(Touch::Z2PacketsN1CalibrationConfig(board))
        );
        assert!(with("z2fw-from-z2-packet@4", &numbers[1..]).is_err());
        let mut extra = numbers.to_vec();
        extra.push(("orb_address", 0x40_0800));
        assert!(with("z2fw-from-z2-packet@4", &extra).is_err());
    }

    #[test]
    fn hidspi_step_versions_take_their_parameters() {
        let recipe = recipe(&[("mtfw", b"x")], vec![]);
        let with = |name: &str, numbers: &[(&str, u64)]| {
            let mut step = step(name, Some("mtfw"), &[("profile", "P,1")]);
            for (key, value) in numbers {
                step.params.insert(key.to_string(), (*value).into());
            }
            parse(&step, &recipe)
        };
        let touch = |kind| Step::Touch {
            profile: "P,1".into(),
            kind,
        };
        assert_eq!(
            with("hidspi-from-mtfw@1", &[]).unwrap(),
            Some(touch(Touch::Hidspi(None)))
        );
        assert_eq!(
            with(
                "hidspi-from-mtfw@2",
                &[("hbpp_version", 0x103), ("blob_size", 0x3f0)]
            )
            .unwrap(),
            Some(touch(Touch::Hidspi(Some(Bootloader {
                hbpp_version: 0x103,
                blob_size: 0x3f0,
            }))))
        );
        assert!(with("hidspi-from-mtfw@1", &[("hbpp_version", 0x103)]).is_err());
        assert!(with("hidspi-from-mtfw@2", &[("hbpp_version", 0x103)]).is_err());
        assert!(with("hidspi-from-mtfw@2", &[("blob_size", 0x3f0)]).is_err());
    }

    #[test]
    fn the_nvram_address_step_takes_the_placeholder() {
        let recipe = recipe(&[("nvram", b"a=1\n")], vec![]);
        let with = |params: &[(&str, &str)]| {
            parse(&step("nvram-add-macaddr@1", Some("nvram"), params), &recipe)
        };
        assert_eq!(
            with(&[("placeholder_mac", PLACEHOLDER_MAC)]).unwrap(),
            Some(Step::NvramAddMacaddr)
        );
        assert!(with(&[]).is_err());
        assert!(with(&[("placeholder_mac", "00:11:22:33:44:55")]).is_err());
        assert!(with(&[("placeholder_mac", PLACEHOLDER_MAC), ("nvram", "nvram")]).is_err());
    }

    #[test]
    fn builds_a_wifi_nvram_with_the_placeholder_address() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let nvram = b"boardtype=0x1\n";
        store.put(&Key::Sha256(sha256(nvram)), nvram).unwrap();
        let built = b"boardtype=0x1\nmacaddr=02:00:00:00:00:00\n";
        let recipe = recipe(
            &[("second.txt", nvram)],
            vec![output(
                "lib/firmware/brcm/brcmfmac4329-sdio.txt",
                built,
                vec![step(
                    "nvram-add-macaddr@1",
                    Some("second.txt"),
                    &[("placeholder_mac", PLACEHOLDER_MAC)],
                )],
            )],
        );
        let board = board(dir.path());
        let root = dir.path().join("out");
        Plan::new(&recipe)
            .unwrap()
            .build(&mut Inputs::new(&store, &board, &recipe), &root)
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("lib/firmware/brcm/brcmfmac4329-sdio.txt")).unwrap(),
            built
        );
    }

    #[test]
    fn the_codec_clp_step_takes_no_parameters() {
        let recipe = recipe(&[("callan", b"x")], vec![]);
        let plain = step("cs42l75-clp@1", Some("callan"), &[]);
        assert_eq!(parse(&plain, &recipe).unwrap(), Some(Step::Cs42l75Clp));
        let extra = step("cs42l75-clp@1", Some("callan"), &[("profile", "P,1")]);
        assert!(parse(&extra, &recipe).is_err());
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(data).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn gunzip_inflates_whole_members_within_the_limit() {
        let packed = gzip(b"isp firmware");
        assert_eq!(gunzip(&packed, 64).unwrap(), b"isp firmware");
        let two = [gzip(b"isp "), gzip(b"firmware")].concat();
        assert_eq!(gunzip(&two, 64).unwrap(), b"isp firmware");
        assert_eq!(gunzip(b"isp firmware", 64).unwrap_err().code, Code::Format);
        let cut = &packed[..packed.len() - 4];
        assert_eq!(gunzip(cut, 64).unwrap_err().code, Code::Format);
        let mut corrupt = packed.clone();
        let crc = corrupt.len() - 8;
        corrupt[crc] ^= 1;
        assert_eq!(gunzip(&corrupt, 64).unwrap_err().code, Code::Format);
        assert_eq!(gunzip(&packed, 11).unwrap_err().code, Code::Format);
        assert_eq!(gunzip(&packed, 12).unwrap(), b"isp firmware");
    }

    #[test]
    fn the_gunzip_step_takes_no_parameters() {
        let recipe = recipe(&[("isp.bin.gz", b"x")], vec![]);
        let plain = step("gunzip@1", Some("isp.bin.gz"), &[]);
        assert_eq!(parse(&plain, &recipe).unwrap(), Some(Step::Gunzip));
        let extra = step("gunzip@1", Some("isp.bin.gz"), &[("level", "9")]);
        assert!(parse(&extra, &recipe).is_err());
    }

    #[test]
    fn builds_from_a_gzipped_input() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let packed = gzip(b"isp firmware");
        store.put(&Key::Sha256(sha256(&packed)), &packed).unwrap();
        let recipe = recipe(
            &[("isp.bin.gz", &packed)],
            vec![output(
                "lib/firmware/apple/isp.bin",
                b"isp firmware",
                vec![step("gunzip@1", Some("isp.bin.gz"), &[])],
            )],
        );
        let board = board(dir.path());
        let root = dir.path().join("out");
        Plan::new(&recipe)
            .unwrap()
            .build(&mut Inputs::new(&store, &board, &recipe), &root)
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("lib/firmware/apple/isp.bin")).unwrap(),
            b"isp firmware"
        );
    }

    #[test]
    fn keeps_an_output_already_built_with_the_pinned_hash() {
        let dir = tempfile::tempdir().unwrap();
        let packed = gzip(b"isp firmware");
        let recipe = recipe(
            &[("isp.bin.gz", &packed)],
            vec![output(
                "lib/firmware/apple/isp.bin",
                b"isp firmware",
                vec![step("gunzip@1", Some("isp.bin.gz"), &[])],
            )],
        );
        let board = board(dir.path());
        let root = dir.path().join("out");
        // The input is nowhere: only the file already there can do.
        let empty = Store::open(Some(&dir.path().join("empty"))).unwrap();
        let build = || {
            Plan::new(&recipe)
                .unwrap()
                .build(&mut Inputs::new(&empty, &board, &recipe), &root)
        };
        std::fs::create_dir_all(root.join("lib/firmware/apple")).unwrap();
        std::fs::write(root.join("lib/firmware/apple/isp.bin"), b"isp firmware").unwrap();
        let written = build().unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].sha256, sha256(b"isp firmware"));
        assert_eq!(written[0].size, 12);
        // A file that differs is made again, which here needs the input.
        std::fs::write(root.join("lib/firmware/apple/isp.bin"), b"old firmware").unwrap();
        assert!(build().is_err());
    }

    #[test]
    fn the_zip_member_step_names_its_member() {
        let recipe = recipe(&[("modem.bbfw", b"x")], vec![]);
        let named = step("zip-member@1", Some("modem.bbfw"), &[("member", "sbl1.mbn")]);
        assert_eq!(
            parse(&named, &recipe).unwrap(),
            Some(Step::ZipMember {
                member: "sbl1.mbn".into()
            })
        );
        assert!(parse(&step("zip-member@1", Some("modem.bbfw"), &[]), &recipe).is_err());
    }

    #[test]
    fn builds_from_a_zip_member() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let bbfw = orchard_formats::zip::write(&[
            ("tz.mbn".into(), b"trustzone".to_vec(), 0o644),
            ("sbl1.mbn".into(), b"modem boot loader".to_vec(), 0o644),
        ])
        .unwrap();
        store.put(&Key::Sha256(sha256(&bbfw)), &bbfw).unwrap();
        let recipe = recipe(
            &[("modem.bbfw", &bbfw)],
            vec![output(
                "lib/firmware/apple/mav13/sbl1.mbn",
                b"modem boot loader",
                vec![step(
                    "zip-member@1",
                    Some("modem.bbfw"),
                    &[("member", "sbl1.mbn")],
                )],
            )],
        );
        let board = board(dir.path());
        let root = dir.path().join("out");
        Plan::new(&recipe)
            .unwrap()
            .build(&mut Inputs::new(&store, &board, &recipe), &root)
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("lib/firmware/apple/mav13/sbl1.mbn")).unwrap(),
            b"modem boot loader"
        );
    }

    fn setfile_step(module: &str, data: &str) -> catalog::Step {
        step(
            "isp-setfiles-from-dyld-cache@1",
            Some("dyld.2"),
            &[("module", module), ("data", data)],
        )
    }

    #[test]
    fn the_set_file_step_takes_a_module_and_a_data_input() {
        let recipe = recipe(&[("dyld.2", b"text"), ("dyld.4", b"data")], vec![]);
        assert_eq!(
            parse(&setfile_step("9611_01XX", "dyld.4"), &recipe).unwrap(),
            Some(Step::IspSetfile {
                module: "9611_01XX".into(),
                data: "dyld.4".into(),
            })
        );
        // A module named as in the C string, and a data input the recipe has.
        assert!(parse(&setfile_step("9611_01", "dyld.4"), &recipe).is_err());
        assert!(parse(&setfile_step("9611_01XX", "dyld.5"), &recipe).is_err());
        let mut fewer = setfile_step("9611_01XX", "dyld.4");
        fewer.params.remove("data");
        assert!(parse(&fewer, &recipe).is_err());
        let mut more = setfile_step("9611_01XX", "dyld.4");
        more.params.insert("size".into(), 16.into());
        assert!(parse(&more, &recipe).is_err());
    }

    #[test]
    fn a_pending_set_file_needs_a_pinned_data_input() {
        let mut recipe = recipe(&[("dyld.2", b"text"), ("dyld.4", b"data")], vec![]);
        recipe.outputs.push(Output {
            destination: "lib/firmware/apple/isp-s8000-set-9611_01.bin".into(),
            check: Check::Pending("not measured".into()),
            steps: vec![setfile_step("9611_01XX", "dyld.4")],
        });
        assert_eq!(Plan::new(&recipe).unwrap().pending.len(), 1);
        recipe.inputs.get_mut("dyld.4").unwrap().sha256 = None;
        let e = Plan::new(&recipe).unwrap_err();
        assert!(e.message.contains("unpinned input dyld.4"), "{e}");
    }

    #[test]
    fn set_files_read_both_cache_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        // Caches with no mappings and no images: both are read and parsed,
        // and H6ISP is in neither.
        let mut empty = b"dyld_v1   arm64\0".to_vec();
        empty.resize(0x200, 0);
        empty[0x10] = 0xc8;
        empty[0x11] = 0x01;
        let mut other = empty.clone();
        other[0x1ff] = 1;
        for file in [&empty, &other] {
            store.put(&Key::Sha256(sha256(file)), file).unwrap();
        }
        let recipe = recipe(
            &[("dyld.2", &empty), ("dyld.4", &other)],
            vec![output(
                "lib/firmware/apple/isp-s8000-set-9611_01.bin",
                b"set-file",
                vec![setfile_step("9611_01XX", "dyld.4")],
            )],
        );
        let board = board(dir.path());
        let e = Plan::new(&recipe)
            .unwrap()
            .build(&mut Inputs::new(&store, &board, &recipe), dir.path())
            .unwrap_err();
        assert!(e.message.contains("no such image"), "{e}");
    }

    #[test]
    fn the_output_hash_picks_the_candidate() {
        let out = output("lib/b", b"two", vec![]);
        let candidates = || vec![&b"one"[..], &b"two"[..]];
        assert_eq!(pinned(&out, candidates(), "x").unwrap(), b"two");
        let other = output("lib/b", b"three", vec![]);
        let e = pinned(&other, candidates(), "A8 GPU firmware").unwrap_err();
        assert_eq!(e.message, "no A8 GPU firmware with the recipe's hash");
    }

    #[test]
    fn builds_from_cached_inputs_and_checks_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let wifi = b"wifi firmware".as_slice();
        store.put(&Key::Sha256(sha256(wifi)), wifi).unwrap();
        let recipe = recipe(
            &[("wifi.bin", wifi)],
            vec![
                output(
                    "lib/firmware/brcm/wifi.bin",
                    wifi,
                    vec![step("copy@1", Some("wifi.bin"), &[])],
                ),
                Output {
                    destination: "lib/firmware/later.bin".into(),
                    check: Check::Pending("not measured".into()),
                    steps: vec![step("copy@1", Some("wifi.bin"), &[])],
                },
                output(
                    "lib/firmware/touch.bin",
                    b"?",
                    vec![step("z2fw-from-mtprops@9", Some("wifi.bin"), &[])],
                ),
            ],
        );
        let plan = Plan::new(&recipe).unwrap();
        assert_eq!(plan.pending, ["lib/firmware/later.bin"]);
        assert_eq!(
            plan.unsupported,
            [("lib/firmware/touch.bin", "z2fw-from-mtprops@9")]
        );
        let board = board(dir.path());
        let root = dir.path().join("out");
        let written = plan
            .build(&mut Inputs::new(&store, &board, &recipe), &root)
            .unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(
            std::fs::read(root.join("lib/firmware/brcm/wifi.bin")).unwrap(),
            wifi
        );
    }

    #[test]
    fn wrong_output_hash_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        store.put(&Key::Sha256(sha256(b"a")), b"a").unwrap();
        let recipe = recipe(
            &[("a", b"a")],
            vec![output(
                "lib/a",
                b"not a",
                vec![step("copy@1", Some("a"), &[])],
            )],
        );
        let board = board(dir.path());
        let e = Plan::new(&recipe)
            .unwrap()
            .build(&mut Inputs::new(&store, &board, &recipe), dir.path())
            .unwrap_err();
        assert!(e.message.starts_with("lib/a: SHA-256 is"));
    }

    #[test]
    fn recipe_mistakes_are_caught_before_fetching() {
        let bad = |outputs| {
            Plan::new(&recipe(&[("a", b"a")], outputs))
                .unwrap_err()
                .code
        };
        let copy = || vec![step("copy@1", Some("a"), &[])];
        assert_eq!(bad(vec![output("../etc/x", b"a", copy())]), Code::Format);
        assert_eq!(
            bad(vec![
                output("lib/a", b"a", copy()),
                output("lib/a", b"a", copy())
            ]),
            Code::Format
        );
        assert_eq!(
            bad(vec![output(
                "lib/a",
                b"a",
                vec![step("copy@1", Some("a"), &[("extra", "1")])]
            )]),
            Code::Format
        );
        assert_eq!(
            bad(vec![output(
                "lib/a",
                b"a",
                vec![step("copy@1", Some("missing"), &[])]
            )]),
            Code::Format
        );
        assert_eq!(
            bad(vec![output("lib/a", b"a", vec![step("copy@1", None, &[])])]),
            Code::Format
        );
        let mac = vec![step(
            "trx-add-nvram@1",
            Some("a"),
            &[("nvram", "a"), ("placeholder_mac", "11:22:33:44:55:66")],
        )];
        assert_eq!(bad(vec![output("lib/a", b"a", mac)]), Code::Format);
    }
}
