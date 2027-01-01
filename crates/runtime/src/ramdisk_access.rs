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
use std::time::{Duration, Instant};

/// The chips whose ramdisk boot goes through Pongo. The A10, A10X and A11:
/// their Secure Enclave refuses a start from DFU mode, and Pongo brings it up
/// first.
const THROUGH_PONGO: [&str; 3] = ["t8010", "t8011", A11];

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

/// The 32-bit chips with a board of ours, A5 to A6X. Their restore system
/// is the board's own firmware's, with the one program in it from the start.
const ARM32: [&str; 6] = ["s5l8940x", "s5l8942x", "s5l8945x", "s5l8947x", "s5l8950x", "s5l8955x"];

/// Where the starter looks for the full program (ramdisk/orchard-ramdisk.c).
const FULL: &str = "/mnt10/bin/orchard-ramdisk";

/// The running ramdisk: its UDID on usbmux and the token its program takes.
pub struct Started {
    pub udid: String,
    pub token: String,
    /// The installed version is another than the ramdisk's: what to try
    /// should it fail.
    pub hint: Option<String>,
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
    //
    // The A5 to A6X (HFS+ on LwVM, ramdisk/arm32/resize.c): run on an
    // iPhone 4s with iOS 9.3.6, with and without a passcode. What the
    // program finds that it can't change (another file system, a table it
    // doesn't know) it names and leaves alone.
    ["s5l8960x", "t7000", "t7001", "s8000", "s8001", "s8003", "t8010", "t8011"].contains(&chip)
        || ARM32.contains(&chip)
        || (chip == A11 && A11_CONFIRMED.load(std::sync::atomic::Ordering::SeqCst))
}

/// Names another ramdisk than the newest, by its iOS version (15.3.1).
const VERSION: &str = "ORCHARD_RAMDISK_VERSION";

/// The restore firmware whose ramdisk is started: the model's newest,
/// whatever iOS is installed, or the version [`VERSION`] names.
pub fn firmware(catalog: &Catalog, device: &Device) -> Result<restore_firmware::Restore> {
    let board = catalog.board(&device.board)?;
    let product = board.products.first().ok_or_else(|| Error::new(Code::NotFound, "the board's model identifier is not known"))?;
    match std::env::var(VERSION).ok().filter(|version| !version.is_empty()) {
        Some(version) => restore_firmware::find(product, None, Some(&version)),
        None => restore_firmware::newest(product),
    }
}

/// What to try should the ramdisk of version `ramdisk` fail on a device with
/// `installed`; None where they are the same.
fn mismatch(ramdisk: &str, installed: &str) -> Option<String> {
    (!installed.is_empty() && installed != ramdisk).then(|| {
        let system = orchard_flow::for_device("iPadOS");
        format!("The ramdisk is {system} {ramdisk}, installed is {installed}. If this fails, try:\n{VERSION}={installed} orchard resize")
    })
}

/// Starts the ramdisk on the device in DFU mode, waits for it on USB and
/// puts the full program there. `say` gets each step.
pub fn start(executor: &Executor, device: &Device, files: Option<&Path>, most: Duration, say: &dyn Fn(&str)) -> Result<Started> {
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
    let token = crate::overlay::Identity::random().token_hex();
    let socket = Path::new(usbmux::SOCKET);
    if chip.image_format == "img3" {
        let program = executor.ramdisk_program_arm32(files)?;
        let firmware = orchard_boards::boot_firmware::Plan::new(&catalog, &board, Some("iboot"))?.firmware().clone();
        say(&format!("Apple's restore ramdisk of iOS {} ({})", firmware.version, firmware.build));
        let program = orchard_boards::ramdisk::Program { binary: &program, token: &token, trusted: &[], whole: None };
        save_token(executor.cache(), &device.id.0, &token)?;
        let mut session = chain::session(device)?;
        say("Starting Apple's restore ramdisk");
        crate::ibss::start_ramdisk(executor, &mut session, &board.name, None, Some(&program), None, None)?;
        drop(session);
        say("Waiting for the ramdisk on USB");
        // The one program is the whole of it, and the ramdisk is the
        // firmware's own whatever is installed: nothing to put there or
        // to compare.
        let (udid, _, _) = answered(socket, device, &token, Instant::now() + most)?;
        return Ok(Started { udid, token, hint: None });
    }
    let (starter, full) = executor.ramdisk_programs(files)?;
    let restore = firmware(&catalog, device)?;
    say(&format!("Apple's restore ramdisk of iOS {} ({})", restore.version, restore.build));
    let trusted = [full.clone()];
    let program = orchard_boards::ramdisk::Program { binary: &starter, token: &token, trusted: &trusted, whole: Some(&full) };
    // Kept before the boot: a run that ends meanwhile leaves a ramdisk the
    // next one can still talk to.
    save_token(executor.cache(), &device.id.0, &token)?;
    let mut session = chain::session(device)?;
    // Before the start, and said: it can take a minute the first time.
    let store = orchard_cache::store::Store::open(Some(executor.cache()))?;
    orchard_boards::ramdisk::fetch_url_heard(&store, &board, &restore.url, &mut orchard_boards::ramdisk::download_lines(format!("Apple's restore system for iOS {}", restore.version), say))?;
    say("Starting Apple's restore ramdisk");
    // For a test: ORCHARD_RAMDISK_THROUGH=pongo starts any chip's ramdisk
    // through Pongo (as the A10's), =ibss through the patched iBSS.
    // A device that already runs Pongo starts from there, whatever the chip.
    let through_pongo = through_pongo(&chip.soc) || chain::in_pongo(&mut session);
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
    let (udid, mut client, hello) = answered(socket, device, &token, Instant::now() + most)?;
    let (ram_error, whole) = (hello.ram_error, hello.split);
    // An older ramdisk has the whole program in it already (its root takes
    // no files, and the program keeps what it must in memory).
    if whole {
        let hint = compare(&mut client, &restore.version, say);
        return Ok(Started { udid, token, hint });
    }
    say("Sending the split's program");
    let sent = match ram_error {
        Some(why) => Err(Error::new(Code::Io, format!("Apple's restore ramdisk of iOS {} has no folder that takes the program ({why})", restore.version))),
        None => client.answer_within(Duration::from_secs(120)).and_then(|()| client.put(&full, FULL, 0o755)),
    };
    match sent {
        Ok(()) => {
            let hint = compare(&mut client, &restore.version, say);
            Ok(Started { udid, token, hint })
        }
        Err(why) => Err(give_up(executor.cache(), socket, &udid, client, why, say)),
    }
}

/// Waits until `until` for our program in the ramdisk that `device` was
/// started into: the ramdisk shows up on usbmux within a minute, and the
/// program answers on its first connection.
fn answered(socket: &Path, device: &Device, token: &str, until: Instant) -> Result<(String, Client, crate::companion::Hello)> {
    loop {
        let there: Vec<_> = usbmux::devices(socket).unwrap_or_default().into_iter().filter(|d| d.usb).collect();
        // The ramdisk's kernel stopped, and the device started its own
        // system: no ramdisk comes any more. Nothing was written yet.
        if there.iter().any(|d| lockdown::query_type(socket, &d.udid).is_ok_and(|kind| runs_ios(&kind, &device.id.0, || lockdown::ask(socket, &d.udid).ok()?.ecid))) {
            orchard_cache::note!("ramdisk: the device answers as iOS again");
            return Err(Error::new(Code::DeviceChanged, orchard_flow::for_device("Your iPad restarted into iPadOS")).hint("Nothing was changed."));
        }
        let restored = there.into_iter().find(|d| is_ramdisk(socket, &d.udid));
        let tried = restored.map(|d| (Client::connect_port(socket, &d.udid, orchard_boards::ramdisk::PROBE_PORT, token), d.udid));
        match tried {
            Some((Ok((client, hello)), udid)) => {
                if hello.ecid.as_deref() != Some(device.id.0.as_str()) {
                    return Err(Error::new(Code::DeviceChanged, "the device in the ramdisk is not the one that was in DFU mode"));
                }
                return Ok((udid, client, hello));
            }
            _ if Instant::now() > until => {
                return Err(Error::new(Code::Timeout, "the ramdisk did not answer on USB").hint("restart the device by holding its buttons; nothing was written"));
            }
            _ => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

/// Whether the ramdisk starts through Pongo on this chip. What brings a
/// device there takes the first one it finds: no other may be connected.
pub fn through_pongo(soc: &str) -> bool {
    match std::env::var("ORCHARD_RAMDISK_THROUGH").as_deref() {
        Ok("pongo") => true,
        // Never the A11: started that way, an iPhone 8's iOS was lost (fits()).
        Ok("ibss") if soc != A11 => false,
        _ => THROUGH_PONGO.contains(&soc),
    }
}

/// The installed version, read in the ramdisk from the system volume
/// (read-only), against the ramdisk's own. One that can't be read stops
/// nothing.
fn compare(client: &mut Client, ramdisk: &str, say: &dyn Fn(&str)) -> Option<String> {
    let read = client.answer_within(Duration::from_secs(60)).and_then(|()| client.call(json!({"installed": {}})));
    let hint = match read {
        Ok(has) => mismatch(ramdisk, has["version"].as_str().unwrap_or_default()),
        Err(why) => {
            say(&format!("The installed version was not read: {why}"));
            None
        }
    };
    if let Some(hint) = &hint {
        say(hint);
    }
    hint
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

/// Keeps `token` for the device (readable by this user only).
pub fn save_token(cache: &Path, ecid: &str, token: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = token_file(cache, ecid);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    write_token(&file, token)
}

/// `token` in `file`, readable by this user only, also where the file was
/// there before with wider rights.
pub fn write_token(file: &Path, token: &str) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut open = std::fs::OpenOptions::new();
    let mut out = open.write(true).create(true).truncate(true).mode(0o600).open(file)?;
    out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    std::io::Write::write_all(&mut out, token.as_bytes())?;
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

/// Whether what answers on usbmux as `kind` is iOS on the device `wanted`:
/// another device's iOS, or Apple's restore ramdisk, is not.
fn runs_ios(kind: &str, wanted: &str, ecid: impl FnOnce() -> Option<String>) -> bool {
    kind == "com.apple.mobile.lockdown" && ecid().is_some_and(|ecid| crate::ecid_key(&ecid) == crate::ecid_key(wanted))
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
    fn only_this_devices_own_ios_ends_the_wait() {
        let says = |ecid: &str| Some(ecid.to_owned());
        assert!(super::runs_ios("com.apple.mobile.lockdown", "000000000000abcd", || says("abcd")));
        assert!(!super::runs_ios("com.apple.mobile.lockdown", "000000000000abcd", || says("abce")));
        assert!(!super::runs_ios("com.apple.mobile.lockdown", "000000000000abcd", || None));
        assert!(!super::runs_ios("com.apple.mobile.restored", "000000000000abcd", || says("abcd")));
    }

    #[test]
    fn another_installed_version_is_named_with_what_to_try() {
        let hint = super::mismatch("15.8.8", "15.3.1").unwrap();
        assert!(hint.contains("15.8.8, installed is 15.3.1") && hint.ends_with("\nORCHARD_RAMDISK_VERSION=15.3.1 orchard resize"), "{hint}");
        assert_eq!((super::mismatch("15.8.8", "15.8.8"), super::mismatch("15.8.8", "")), (None, None));
    }

    #[test]
    fn the_a7_to_a9_go_through_the_patched_ibss() {
        for soc in ["s5l8960x", "t7000", "t7001", "s8000", "s8001", "s8003"] {
            assert!(super::fits(soc) && !super::THROUGH_PONGO.contains(&soc));
        }
    }

    #[test]
    fn the_32_bit_chips_take_the_route() {
        for soc in ["s5l8940x", "s5l8942x", "s5l8945x", "s5l8947x", "s5l8950x", "s5l8955x"] {
            assert!(super::fits(soc) && !super::through_pongo(soc));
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

    /// The token `orchard ramdisk-shell` reads is this user's alone, also
    /// where the file was there before with wider rights; a run that names
    /// no file for it has none, and waits 300 s for its ramdisk as before.
    #[test]
    fn a_boots_token_for_the_shell_is_written_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let file = std::env::temp_dir().join(format!("orchard-shell-token-{}", std::process::id()));
        std::fs::write(&file, "an older boot's token, longer than the new one").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        super::write_token(&file, "0123abcd").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "0123abcd");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_file(&file).unwrap();
        let options = crate::driver::Options::new(orchard_flow::App::Installer);
        assert_eq!((options.ramdisk_start, options.ramdisk_token), (crate::driver::RAMDISK_START, None));
        assert_eq!(crate::driver::RAMDISK_START, std::time::Duration::from_secs(300));
    }

    #[test]
    fn base64_pads() {
        assert_eq!(super::base64(b"a"), "YQ==");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b"abc"), "YWJj");
    }
}
