//! The ramdisk access route: Apple's restore ramdisk of the installed iOS,
//! started from DFU mode with our program in it, which answers the
//! companion's protocol there. iOS itself never starts.
//!
//! Experimental and taken only when named. Its two programs are a tool of
//! their own ([`crate::ramdisk_asset`]), fetched when the route runs; a
//! folder given instead (`--ramdisk-files`, as `--companion DIR` for the
//! companion) holds them as ramdisk/build.sh builds them, and may hold
//! `kpf.bin`, the kernel patcher of orchard's Pongo build, which the chips
//! that go through Pongo need. Pongo itself is the run's own, or `--pongo`'s.
use crate::chain::{self, Ramdisk};
use crate::companion::Client;
use crate::exec::Executor;
use crate::{lockdown, restore_firmware, usbmux};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::Device;
use serde_json::json;
use std::path::Path;
use orchard_usb::Mode;
use std::time::{Duration, Instant};

/// The chips whose ramdisk boot goes through Pongo. The A10, A10X and A11:
/// their Secure Enclave refuses a start from DFU mode, and Pongo brings it up
/// first. The A7: started by the patched iBSS and iBEC, Apple's restore
/// kernel panics at launchd (libSystem.B.dylib's code signature is refused:
/// j86m and j71, iOS 12.5.x, #393); through Pongo it runs (j71).
const THROUGH_PONGO: [&str; 4] = ["s5l8960x", "t8010", "t8011", A11];

/// The A11: taken only once its owner has answered for the passcode
/// ([`confirm_a11`]), and only through Pongo.
const A11: &str = "t8015";
static A11_CONFIRMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The owner said that no passcode was set since the phone's last restore:
/// what the A11's Secure Enclave needs to unlock the data volume in a boot
/// like this one (palera1n names the same condition). It can't be read off
/// the phone; a caller that didn't ask is refused the A11.
pub fn confirm_a11() {
    A11_CONFIRMED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Where the starter looks for the full program (ramdisk/orchard-ramdisk.c).
const FULL: &str = "/mnt10/bin/orchard-ramdisk";

/// What the device said of its iOS while it ran: the restore firmware is
/// that version's.
#[derive(Debug, Clone, Default)]
pub struct Installed {
    pub product: Option<String>,
    pub build: Option<String>,
    pub version: Option<String>,
}

impl From<&lockdown::Answers> for Installed {
    fn from(a: &lockdown::Answers) -> Installed {
        Installed { product: a.product.clone(), build: a.build.clone(), version: a.version.clone() }
    }
}

/// The running ramdisk: its UDID on usbmux and the token its program takes.
pub struct Started {
    pub udid: String,
    pub token: String,
}

/// Whether the board's chip can take the route at all.
pub fn fits(chip: &str) -> bool {
    // A7 to A10, and the A11 once its owner answered for the passcode.
    //
    // The A11, all on one iPhone 8 (d201):
    // - Started from DFU mode by the patched iBSS, the Secure Enclave is
    //   not running; `seputil --load` of the phone's own firmware succeeds
    //   and the phone leaves USB right after, every time. On 2026-12-20
    //   (iOS 16.1.2, years with a passcode, fingers and an Apple ID, the
    //   passcode switched off before the run) iOS did not start again and
    //   Apple's own update left the phone at factory settings, its data
    //   lost. On 2026-12-21 (restored to iOS 16.7.16) iOS came back each
    //   time, with no passcode ever set, with one set and removed, and with
    //   a finger enrolled besides. What made the difference is not known.
    //   So the A11 is never started that way.
    // - Through Pongo, which starts the Secure Enclave before the kernel
    //   (nothing is loaded from the ramdisk), the resize ran with no
    //   passcode ever set since the restore. With one set once and removed,
    //   the phone left USB where the data volume is mounted, and iOS came
    //   back by itself.
    ["s5l8960x", "t7000", "t7001", "s8000", "s8001", "s8003", "t8010", "t8011"].contains(&chip)
        || (chip == A11 && A11_CONFIRMED.load(std::sync::atomic::Ordering::SeqCst))
}

/// The restore firmware of the device's installed iOS and true; where
/// nothing told which iOS that is, the model's newest and false: its ramdisk
/// is started to ask the device ([`start`]).
pub fn firmware(catalog: &Catalog, device: &Device, installed: &Installed) -> Result<(restore_firmware::Restore, bool)> {
    let board = catalog.board(&device.board)?;
    let product = installed.product.clone().or_else(|| board.products.first().cloned()).ok_or_else(|| Error::new(Code::NotFound, "the board's model identifier is not known"))?;
    if installed.build.is_none() && installed.version.is_none() {
        return Ok((restore_firmware::newest(&product)?, false));
    }
    Ok((restore_firmware::find(&product, installed.build.as_deref(), installed.version.as_deref())?, true))
}

/// How long the person has to put the device into DFU mode once more.
const AGAIN: Duration = Duration::from_secs(600);

/// The chips on which the newest ramdisk of the installed iOS's own major
/// version is known to resize it (iPhone 6s, iOS 15.3.1 from 15.8.8,
/// 2026-12-27). The others take the installed version's own.
const SAME_MAJOR: [&str; 2] = ["s8000", "s8003"];

/// Whether the ramdisk of `ramdisk` (version, build) resizes an installed
/// iOS `installed` on this chip.
pub fn resizes(chip: &str, ramdisk: (&str, &str), installed: (&str, &str)) -> bool {
    let major = |version: &str| version.split('.').next().and_then(|m| m.parse::<u32>().ok());
    ramdisk.1.eq_ignore_ascii_case(installed.1)
        || (SAME_MAJOR.contains(&chip) && major(ramdisk.0).is_some() && major(ramdisk.0) == major(installed.0))
}

/// Which iOS the device in our ramdisk has: version and build, read from
/// its system volume, read-only.
pub fn installed_ios(client: &mut Client) -> Result<(String, String)> {
    client.answer_within(Duration::from_secs(120))?;
    let has = client.call(json!({"installed": {}}))?;
    let text = |key: &str| has[key].as_str().unwrap_or_default().to_owned();
    Ok((text("version"), text("build")))
}

/// Starts the ramdisk of the installed iOS on the device in DFU mode
/// ([`start_once`]). Where nothing told which iOS is installed (the device
/// was not seen running it, or did not answer), the model's newest ramdisk
/// is started first and our program reads the build from the system volume,
/// read-only and before anything else: where that ramdisk resizes it
/// ([`resizes`]) it goes on as it is, else the installed version's own is
/// started in its place once the device is in DFU mode again.
pub fn start(executor: &Executor, device: &Device, installed: &Installed, files: Option<&Path>, most: Duration, say: &dyn Fn(&str)) -> Result<Started> {
    start_guided(executor, device, installed, files, most, say, &mut || {
        say("Put it into DFU mode once more");
        Ok(())
    })
}

/// [`start`], with `again` to bring the device into DFU mode a second time;
/// it is waited for there after that.
pub fn start_guided(executor: &Executor, device: &Device, installed: &Installed, files: Option<&Path>, most: Duration, say: &dyn Fn(&str), again: &mut dyn FnMut() -> Result<()>) -> Result<Started> {
    let (started, restore, known) = start_once(executor, device, installed, files, most, say)?;
    if known {
        return Ok(started);
    }
    let socket = Path::new(usbmux::SOCKET);
    let (mut client, _) = Client::connect_port(socket, &started.udid, orchard_boards::ramdisk::PROBE_PORT, &started.token)?;
    let (version, build) = match installed_ios(&mut client) {
        Ok(has) => has,
        Err(why) => {
            let why = Error::new(why.code, format!("which iOS the device has could not be read from Apple's restore ramdisk ({why}); name its build with --ios-build"));
            return Err(give_up(executor.cache(), socket, &started.udid, client, why, say));
        }
    };
    drop(client);
    let catalog = Catalog::open(&executor.data()?)?;
    let chip = catalog.board(&device.board).and_then(|board| catalog.board_chip(&board))?;
    // For a test: ORCHARD_RAMDISK_NEWEST=1 resizes from the newest ramdisk
    // whatever iOS is installed. Not known to be safe.
    let test = std::env::var("ORCHARD_RAMDISK_NEWEST").as_deref() == Ok("1");
    if test || resizes(&chip.soc, (&restore.version, &restore.build), (&version, &build)) {
        say(&format!("It has iOS {version} ({build}): {}'s restore ramdisk resizes it", restore.version));
        return Ok(started);
    }
    say(&format!("It has iOS {version} ({build}): the resize runs from that version's own restore ramdisk"));
    let installed = Installed { product: installed.product.clone(), build: Some(build), version: Some(version).filter(|v| !v.is_empty()) };
    // Found before the person is asked: a version without a firmware ends here.
    firmware(&catalog, device, &installed)?;
    again()?;
    let until = Instant::now() + AGAIN;
    loop {
        let there = chain::session(device).is_ok_and(|mut session| session.wait_for(Mode::Dfu, Duration::from_millis(1)).is_ok() || chain::in_pongo(&mut session));
        if there {
            break;
        }
        if Instant::now() > until {
            return Err(Error::new(Code::Timeout, "the device did not come back in DFU mode").hint("nothing was written; restart it by holding its buttons"));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    start_once(executor, device, &installed, files, most, say).map(|(started, _, _)| started)
}

/// Starts the ramdisk on the device in DFU mode, waits for it on USB and
/// puts the full program there. `say` gets each step. With the firmware it
/// is of, and whether that is known to be the installed iOS's.
fn start_once(executor: &Executor, device: &Device, installed: &Installed, files: Option<&Path>, most: Duration, say: &dyn Fn(&str)) -> Result<(Started, restore_firmware::Restore, bool)> {
    let (starter, full) = executor.ramdisk_programs(files)?;
    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(&device.board)?;
    let chip = catalog.board_chip(&board)?;
    if !fits(&chip.soc) {
        let refused = Error::new(Code::Unsupported, format!("the ramdisk route does not work on the {} chip", chip.name));
        return Err(match chip.soc == A11 {
            // It does from `orchard resize --ramdisk`, which asks first.
            true => Error::new(Code::Unsupported, format!("on the {} chip the ramdisk route starts only from orchard resize --ramdisk, which asks about the passcode first", chip.name)),
            false => refused,
        });
    }
    let (restore, known) = firmware(&catalog, device, installed)?;
    match known {
        true => say(&format!("Apple's restore firmware for iOS {} ({})", restore.version, restore.build)),
        false => say(&format!("Which iOS it has is not known: Apple's newest restore ramdisk for it ({}) reads that first", restore.version)),
    }
    let token = crate::overlay::Identity::random().token_hex();
    let trusted = [full.clone()];
    let program = orchard_boards::ramdisk::Program { binary: &starter, token: &token, trusted: &trusted, whole: Some(&full) };
    // Kept before the boot: a run that ends meanwhile leaves a ramdisk the
    // next one can still talk to.
    save_token(executor.cache(), &device.id.0, &token)?;
    std::fs::write(version_file(executor.cache(), &device.id.0), format!("{} {}\n", restore.version, restore.build))?;
    let mut session = chain::session(device)?;
    // Before the start, and said: it can take a minute the first time.
    let store = orchard_cache::store::Store::open(Some(executor.cache()))?;
    orchard_boards::ramdisk::fetch_url_heard(&store, &board, &restore.url, &mut orchard_boards::ramdisk::download_lines(format!("Apple's restore system for iOS {}", restore.version), say))?;
    say("Starting Apple's restore ramdisk");
    // For a test: ORCHARD_RAMDISK_THROUGH=pongo starts any chip's ramdisk
    // through Pongo (as the A10's), =ibss through the patched iBSS.
    let through_pongo = match std::env::var("ORCHARD_RAMDISK_THROUGH").as_deref() {
        Ok("pongo") => true,
        // Never the A11: started that way, an iPhone 8's iOS was lost (fits()).
        Ok("ibss") if chip.soc != A11 => false,
        _ => THROUGH_PONGO.contains(&chip.soc.as_str()),
    // A device that already runs Pongo starts from there, whatever the chip.
    } || chain::in_pongo(&mut session);
    if through_pongo {
        let kpf = match files.map(|dir| dir.join("kpf.bin")).filter(|path| path.exists()) {
            Some(path) => std::fs::read(&path).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", path.display())))?,
            None => executor.pongo_kernel_patcher()?,
        };
        // Pongo is the run's own: the release's, or the one given (--pongo).
        chain::start_ramdisk(executor, &mut session, &board.name, &kpf, Ramdisk::Apple(Some(&program), Some(&restore.url)))?;
    } else {
        crate::ibss::start_ramdisk(executor, &mut session, &board.name, None, Some(&program), None, Some(&restore.url))?;
    }
    drop(session);

    // The ramdisk shows up on usbmux within a minute; the starter answers
    // on its first connection.
    say("Waiting for the ramdisk on USB");
    let socket = Path::new(usbmux::SOCKET);
    let until = Instant::now() + most;
    let (udid, mut client, ram_error, whole) = loop {
        let restored = usbmux::devices(socket)
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.usb)
            .find(|d| is_ramdisk(socket, &d.udid));
        let tried = restored.map(|d| (Client::connect_port(socket, &d.udid, orchard_boards::ramdisk::PROBE_PORT, &token), d.udid));
        match tried {
            Some((Ok((client, hello)), udid)) => {
                if hello.ecid.as_deref() != Some(device.id.0.as_str()) {
                    return Err(Error::new(Code::DeviceChanged, "the device in the ramdisk is not the one that was in DFU mode"));
                }
                break (udid, client, hello.ram_error, hello.split);
            }
            _ if Instant::now() > until => {
                return Err(Error::new(Code::Timeout, "the ramdisk did not answer on USB").hint("restart the device by holding its buttons; nothing was written"));
            }
            _ => std::thread::sleep(Duration::from_secs(2)),
        }
    };
    // An older ramdisk has the whole program in it already (its root takes
    // no files, and the program keeps what it must in memory).
    if whole {
        return Ok((Started { udid, token }, restore, known));
    }
    say("Sending the split's program");
    let sent = match ram_error {
        Some(why) => Err(Error::new(Code::Io, format!("Apple's restore ramdisk of iOS {} has no folder that takes the program ({why})", restore.version))),
        None => client.answer_within(Duration::from_secs(120)).and_then(|()| client.put(&full, FULL, 0o755)),
    };
    match sent {
        Ok(()) => Ok((Started { udid, token }, restore, known)),
        Err(why) => Err(give_up(executor.cache(), socket, &udid, client, why, say)),
    }
}

/// A start that failed once the ramdisk answered: the program's log is
/// fetched and kept in the logs folder, its last lines go to `say`, and the
/// device restarts into iOS (nothing was written to it by then). `why` comes
/// back saying so.
fn give_up(cache: &Path, socket: &Path, udid: &str, mut client: Client, why: Error, say: &dyn Fn(&str)) -> Error {
    let _ = client.answer_within(Duration::from_secs(20));
    let text = client.log().unwrap_or_default();
    drop(client);
    let short: String = udid.chars().take(12).collect();
    let file = cache.join("logs").join(format!("ramdisk-{short}.log"));
    let kept = !text.is_empty() && std::fs::create_dir_all(cache.join("logs")).and_then(|()| std::fs::write(&file, &text)).is_ok();
    if text.is_empty() {
        say("The ramdisk's program gave no log");
    } else {
        say("The ramdisk's program says:");
        for line in tail(&text, 40) {
            say(&format!("  {line}"));
        }
    }
    let restarted = restart(socket, udid).is_ok();
    let mut hint = String::from(if restarted { "nothing was written to the device, and it restarts into iOS" } else { "nothing was written to the device; restart it by holding its buttons" });
    if kept {
        hint.push_str(&format!("; the ramdisk's log is {}", file.display()));
    }
    why.hint(hint)
}

/// The last `most` lines of a log.
fn tail(text: &str, most: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(most)..].to_vec()
}

/// What a ramdisk of ours says of itself without the token: an installer
/// that did not start this boot (another computer, a run that ended) asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The device's ECID, as the flow keys it.
    pub ecid: String,
    /// Its product type, such as iPad7,5.
    pub machine: String,
    /// A split's state there (`running`, `completed`, `stopped`), if one ran.
    pub operation: Option<String>,
}

/// One request to our program without a hello: only `status` and `restart`
/// are answered that way (ramdisk/orchard-ramdisk.c).
fn ask(socket: &Path, udid: &str, body: serde_json::Value) -> Result<serde_json::Value> {
    use std::io::{BufRead, BufReader, Write};
    let fail = |message: &str| Error::new(Code::Network, format!("the ramdisk's program: {message}"));
    let mut stream = usbmux::connect(socket, udid, orchard_boards::ramdisk::PROBE_PORT)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = body.to_string().into_bytes();
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut answer = String::new();
    if BufReader::new(stream).read_line(&mut answer)? == 0 {
        return Err(fail("no answer"));
    }
    let value: serde_json::Value = serde_json::from_str(&answer).map_err(|_| fail("its answer is not JSON"))?;
    match value.get("ok") {
        Some(ok) => Ok(ok.clone()),
        None => Err(Error::new(Code::Refused, value["error"]["message"].as_str().unwrap_or("refused").to_owned())),
    }
}

/// Asks the device with this UDID whether it runs our ramdisk, and what a
/// split is doing there.
pub fn status(socket: &Path, udid: &str) -> Result<Status> {
    let said = ask(socket, udid, json!({"status": {}}))?;
    let text = |key: &str| said[key].as_str().map(str::to_owned).ok_or_else(|| Error::new(Code::Format, format!("the ramdisk's status has no {key}")));
    Ok(Status { ecid: crate::ecid_key(&text("ecid")?), machine: text("machine")?, operation: said["operation"]["status"].as_str().map(str::to_owned) })
}

/// Restarts the device out of our ramdisk into iOS, without the token.
/// Refused while a split runs there.
pub fn restart(socket: &Path, udid: &str) -> Result<()> {
    ask(socket, udid, json!({"restart": {}})).map(drop)
}

/// Cancels the shrink that runs in our ramdisk on the device with this ECID:
/// APFS gives it up and puts the container back as it was (the program's
/// `cancel`). Needs the token kept for the device. Then, once the program
/// says the shrink has ended (at most `wait`), restarts the device into iOS.
/// Ok(true) when a ramdisk was found and took the cancel.
pub fn cancel(socket: &Path, cache: &Path, ecid: &str, wait: Duration) -> Result<bool> {
    let ecid = crate::ecid_key(ecid);
    let Some(udid) = usbmux::devices(socket)?.into_iter().filter(|d| d.usb).map(|d| d.udid).find(|udid| status(socket, udid).is_ok_and(|s| s.ecid == ecid)) else {
        return Ok(false);
    };
    let token = saved_token(cache, &ecid).ok_or_else(|| Error::new(Code::NotFound, "this computer has no key for the ramdisk that runs on the device"))?;
    let (mut client, _) = Client::connect_port(socket, &udid, orchard_boards::ramdisk::PROBE_PORT, &token)?;
    client.answer_within(Duration::from_secs(30))?;
    client.call(json!({"cancel": {}}))?;
    drop(client);
    // APFS takes a moment to put the container back; the restart is refused
    // until the split's process has said how it ended.
    let until = Instant::now() + wait;
    while Instant::now() < until {
        match status(socket, &udid) {
            Ok(s) if s.operation.as_deref() == Some("running") => std::thread::sleep(Duration::from_millis(500)),
            _ => break,
        }
    }
    let _ = restart(socket, &udid);
    Ok(true)
}

/// Where a boot's token is kept for the device with this ECID, so that a
/// run started later finds the ramdisk it can still talk to.
fn token_file(cache: &Path, ecid: &str) -> std::path::PathBuf {
    let name: String = crate::ecid_key(ecid).chars().filter(char::is_ascii_alphanumeric).collect();
    cache.join("ramdisk-tokens").join(name)
}

/// Which ramdisk was started on the device last, beside its token.
fn version_file(cache: &Path, ecid: &str) -> std::path::PathBuf {
    token_file(cache, ecid).with_extension("ios")
}

/// The version and build of the ramdisk this computer started on the device
/// last; None where it is not known.
pub fn saved_version(cache: &Path, ecid: &str) -> Option<(String, String)> {
    let said = std::fs::read_to_string(version_file(cache, ecid)).ok()?;
    let (version, build) = said.trim().split_once(' ')?;
    Some((version.to_owned(), build.to_owned()))
}

/// Keeps `token` for the device (readable by this user only).
pub fn save_token(cache: &Path, ecid: &str, token: &str) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = token_file(cache, ecid);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut open = std::fs::OpenOptions::new();
    std::io::Write::write_all(&mut open.write(true).create(true).truncate(true).mode(0o600).open(&file)?, token.as_bytes())?;
    Ok(())
}

/// The token kept for the device, if one was.
pub fn saved_token(cache: &Path, ecid: &str) -> Option<String> {
    let token = std::fs::read_to_string(token_file(cache, ecid)).ok()?;
    let token = token.trim();
    (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())).then(|| token.to_owned())
}

/// Whether the device with this UDID runs Apple's restore ramdisk, not iOS.
pub fn is_ramdisk(socket: &Path, udid: &str) -> bool {
    // Apple's restore daemon ends after a while; our program still answers.
    lockdown::query_type(socket, udid).is_ok_and(|kind| kind == "com.apple.mobile.restored") || status(socket, udid).is_ok()
}

impl Client {
    /// Writes a file into the ramdisk program's folders, in pieces.
    pub fn put(&mut self, bytes: &[u8], remote: &str, mode: u32) -> Result<()> {
        const CHUNK: usize = 512 << 10;
        for (i, piece) in bytes.chunks(CHUNK).enumerate() {
            self.call(json!({"put": {"path": remote, "data": base64(piece), "append": i > 0, "mode": mode}}))?;
        }
        if bytes.is_empty() {
            self.call(json!({"put": {"path": remote, "data": "", "mode": mode}}))?;
        }
        Ok(())
    }
}

fn base64(data: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let v = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_a7_goes_through_pongo_and_the_a8_and_a9_through_the_patched_ibss() {
        assert!(super::fits("s5l8960x") && super::THROUGH_PONGO.contains(&"s5l8960x"));
        for soc in ["t7000", "t7001", "s8000", "s8001", "s8003"] {
            assert!(super::fits(soc) && !super::THROUGH_PONGO.contains(&soc));
        }
    }

    /// Nothing in the tests answers the A11's question.
    #[test]
    fn the_a11_is_refused_until_its_owner_answered_for_the_passcode() {
        assert!(super::fits("t8010") && !super::fits("t8015") && !super::fits("t8020"));
    }

    #[test]
    fn a_logs_last_lines_are_shown() {
        assert_eq!(super::tail("a\nb\nc\n", 2), ["b", "c"]);
        assert_eq!(super::tail("a\n", 40), ["a"]);
        assert!(super::tail("", 40).is_empty());
    }

    #[test]
    fn a_ramdisk_resizes_its_own_ios_and_on_the_a9_its_whole_major_version() {
        use super::resizes;
        let newest = ("15.8.8", "19H422");
        assert!(resizes("s8000", newest, ("15.3.1", "19D52")));
        assert!(!resizes("s8000", newest, ("14.8", "18H17")) && !resizes("s8000", newest, ("", "")));
        // Not tried on the others yet: only the very same iOS.
        assert!(!resizes("t8010", newest, ("15.3.1", "19D52")) && resizes("t8010", newest, ("15.8.8", "19h422")));
    }

    #[test]
    fn a_boots_token_is_kept_for_its_device_only() {
        let cache = std::env::temp_dir().join(format!("orchard-ramdisk-token-{}", std::process::id()));
        let token = "0123456789abcdef".repeat(4);
        assert_eq!(super::saved_token(&cache, "0x000A45D0"), None);
        super::save_token(&cache, "0x000A45D0", &token).unwrap();
        // The same device in another spelling of its ECID; no other device.
        assert_eq!(super::saved_token(&cache, "a45d0").as_deref(), Some(token.as_str()));
        assert_eq!(super::saved_token(&cache, "a45d1"), None);
        // Readable by this user only.
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(super::token_file(&cache, "a45d0")).unwrap().permissions());
        assert_eq!(mode & 0o077, 0);
        // Anything that is not a token is none.
        std::fs::write(super::token_file(&cache, "a45d0"), "not a token").unwrap();
        assert_eq!(super::saved_token(&cache, "a45d0"), None);
        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn base64_pads() {
        assert_eq!(super::base64(b"a"), "YQ==");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b"abc"), "YWJj");
    }
}
