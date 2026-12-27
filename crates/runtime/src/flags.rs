//! Switches from the environment, to try variants on a tester's computer
//! without a new build. Unset means the built-in behaviour; each one set is
//! logged when the installer or launcher starts.
//!
//! - `ORCHARD_PORT_RESET_SECONDS`: seconds after "Checkmate" before the USB
//!   port reset (Linux, 10 when unset); 0 turns the reset off.
//! - `ORCHARD_PALERA1N_BETA=0`: runs palera1n v2.4 (pinned, checked like the
//!   beta) instead of the 3.0 beta.
//! - `ORCHARD_BOOT=NAME`: the boot route (`routes.toml` in the board data),
//!   as `--boot NAME`, which counts over it.
//! - `ORCHARD_KEEP_AWAKE=1`: keeps the CPU out of its deep sleep states while
//!   the exploit runs (Linux, `/dev/cpu_dma_latency`, which must be writable:
//!   root's by default).
//! - `ORCHARD_BUSY_CPU=1`: as `--busy-cpu` (busy.rs), for computers where
//!   checkm8 only succeeds under load.
//! - `ORCHARD_GASTER_RECONNECT_SECONDS`: how long the ibss route waits for
//!   the device to connect again after gaster and its USB reset (30 when
//!   unset).
//! - `ORCHARD_PWNED_DFU_SECONDS`: how long `launch` and `run` wait for a
//!   device whose boot ROM a board enters to show up in pwned DFU mode (600
//!   when unset).
use std::time::Duration;

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// What the window's Options chose for the next start; it counts over the
/// environment's switches.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chosen {
    /// palera1n 2.4 in place of the 3.0 beta.
    pub palera1n_two: bool,
    /// Zero: no port reset.
    pub port_reset: Option<Duration>,
    pub busy_cpu: bool,
}

static CHOSEN: std::sync::Mutex<Option<Chosen>> = std::sync::Mutex::new(None);

pub fn choose(chosen: Chosen) {
    *CHOSEN.lock().expect("chosen lock") = Some(chosen);
}

fn chosen() -> Option<Chosen> {
    CHOSEN.lock().expect("chosen lock").clone()
}

static BOOT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The boot route the next start takes, by its name in routes.toml: the
/// Options' choice, or the only one that works from where the device is.
pub fn choose_boot(route: Option<&str>) {
    *BOOT.lock().expect("boot lock") = route.map(str::to_owned);
}

pub fn chosen_boot() -> Option<String> {
    BOOT.lock().expect("boot lock").clone()
}

/// None: the built-in wait. Some(zero): no port reset.
pub fn port_reset() -> Option<Duration> {
    if let Some(chosen) = chosen() {
        return chosen.port_reset;
    }
    var("ORCHARD_PORT_RESET_SECONDS")?.parse::<f64>().ok().filter(|s| *s >= 0.0).map(Duration::from_secs_f64)
}

/// How long the ibss route waits for the device after gaster.
pub fn gaster_reconnect() -> Duration {
    var("ORCHARD_GASTER_RECONNECT_SECONDS")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map_or(Duration::from_secs(30), Duration::from_secs_f64)
}

/// How long `launch` and `run` wait for a device in pwned DFU mode.
pub fn pwned_dfu_wait() -> Duration {
    pwned_dfu_seconds(var("ORCHARD_PWNED_DFU_SECONDS").as_deref())
}

fn pwned_dfu_seconds(value: Option<&str>) -> Duration {
    value
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map_or(Duration::from_secs(600), Duration::from_secs_f64)
}

/// The palera1n to run on this computer: the 3.0 beta, or v2.4 with
/// ORCHARD_PALERA1N_BETA=0.
pub fn palera1n_pin() -> Option<(&'static orchard_flow::assets::Pin, &'static str)> {
    use orchard_flow::assets::{palera1n_2_pin, palera1n_pin, PALERA1N_2_RELEASE, PALERA1N_RELEASE};
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let two = chosen().map_or_else(|| var("ORCHARD_PALERA1N_BETA").as_deref() == Some("0"), |c| c.palera1n_two);
    if two {
        palera1n_2_pin(os, arch).map(|p| (p, PALERA1N_2_RELEASE))
    } else {
        palera1n_pin(os, arch).map(|p| (p, PALERA1N_RELEASE))
    }
}

/// The boot route ORCHARD_BOOT names, for a run that was given no `--boot`.
pub fn boot() -> Option<String> {
    var("ORCHARD_BOOT")
}

/// The checkra1n to run on this computer.
pub fn checkra1n_pin() -> Option<(&'static orchard_flow::assets::Pin, &'static str)> {
    use orchard_flow::assets::{checkra1n_pin, CHECKRA1N_RELEASE};
    checkra1n_pin(std::env::consts::OS, std::env::consts::ARCH).map(|p| (p, CHECKRA1N_RELEASE))
}

/// The checkra1n the access route runs on this computer (0.12.4): the one
/// that starts iOS with its loader and SSH server.
pub fn checkra1n_jailbreak_pin() -> Option<(&'static orchard_flow::assets::Pin, &'static str)> {
    use orchard_flow::assets::{checkra1n_jailbreak_pin, CHECKRA1N_JAILBREAK_RELEASE};
    checkra1n_jailbreak_pin(std::env::consts::OS, std::env::consts::ARCH).map(|p| (p, CHECKRA1N_JAILBREAK_RELEASE))
}

static BUSY_CPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--busy-cpu` was given.
pub fn set_busy_cpu() {
    BUSY_CPU.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn busy_cpu() -> bool {
    chosen().is_some_and(|c| c.busy_cpu) || BUSY_CPU.load(std::sync::atomic::Ordering::Relaxed) || var("ORCHARD_BUSY_CPU").is_some_and(|v| v != "0")
}

pub fn keep_awake() -> bool {
    var("ORCHARD_KEEP_AWAKE").is_some_and(|v| v != "0")
}

/// While held, the computer does not go to sleep in a way that would break
/// the exploit: on Linux the CPU stays out of deep sleep states (PM QoS: a
/// 0 µs latency request lasts as long as the file stays open); on a
/// jailbroken iPhone the screen is kept from locking (an IOKit power
/// assertion), because iOS suspends the terminal app the moment its screen
/// locks and the exploit then dies mid-run. None, with the reason logged,
/// where it isn't possible or wanted.
pub enum Awake {
    /// A Linux PM-QoS request, held open.
    #[cfg(target_os = "linux")]
    Cpu(std::fs::File),
    /// An iOS display-sleep assertion, released on drop.
    #[cfg(target_os = "ios")]
    Display(u32),
}

#[cfg(target_os = "ios")]
impl Drop for Awake {
    fn drop(&mut self) {
        let Awake::Display(id) = self;
        // SAFETY: releases an assertion this created; the id is valid.
        unsafe { ios_power::IOPMAssertionRelease(*id) };
    }
}

/// The IOKit power-assertion calls, present on iOS as on macOS.
#[cfg(target_os = "ios")]
mod ios_power {
    use std::ffi::c_void;
    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        pub fn IOPMAssertionCreateWithName(kind: *const c_void, level: u32, name: *const c_void, id: *mut u32) -> i32;
        pub fn IOPMAssertionRelease(id: u32) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFStringCreateWithCString(allocator: *const c_void, text: *const i8, encoding: u32) -> *const c_void;
        pub fn CFRelease(object: *const c_void);
    }
}

/// Keeps the host awake for as long as the returned value is held. On iOS
/// this is always done while the exploit runs; elsewhere only when asked
/// (ORCHARD_KEEP_AWAKE).
pub fn stay_awake() -> Option<Awake> {
    #[cfg(target_os = "ios")]
    {
        use std::ffi::CString;
        // kIOPMAssertionTypePreventUserIdleDisplaySleep; level 255 = on.
        let kind = CString::new("PreventUserIdleDisplaySleep").expect("no NUL");
        let name = CString::new("orchard: booting a device over USB").expect("no NUL");
        // SAFETY: both CFStrings are released; `id` is written on success.
        unsafe {
            let kind_cf = ios_power::CFStringCreateWithCString(std::ptr::null(), kind.as_ptr(), 0x0800_0100);
            let name_cf = ios_power::CFStringCreateWithCString(std::ptr::null(), name.as_ptr(), 0x0800_0100);
            let mut id = 0u32;
            let ok = (!kind_cf.is_null() && !name_cf.is_null())
                && ios_power::IOPMAssertionCreateWithName(kind_cf, 255, name_cf, &mut id) == 0;
            if !kind_cf.is_null() {
                ios_power::CFRelease(kind_cf);
            }
            if !name_cf.is_null() {
                ios_power::CFRelease(name_cf);
            }
            if ok {
                orchard_cache::note!("flags: keeping the screen awake while the exploit runs (do not leave the terminal app)");
                Some(Awake::Display(id))
            } else {
                orchard_cache::note!("flags: could not keep the screen awake; keep the terminal app in front so iOS does not suspend it");
                None
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if !keep_awake() {
            return None;
        }
        use std::io::Write;
        let opened = std::fs::OpenOptions::new().write(true).open("/dev/cpu_dma_latency");
        match opened.and_then(|mut f| f.write_all(&0i32.to_ne_bytes()).map(|_| f)) {
            Ok(file) => {
                orchard_cache::note!("flags: keeping the CPU awake while the exploit runs");
                Some(Awake::Cpu(file))
            }
            Err(e) => {
                orchard_cache::note!("flags: ORCHARD_KEEP_AWAKE: /dev/cpu_dma_latency: {e} (sudo chmod o+w /dev/cpu_dma_latency allows it until a restart)");
                None
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "ios")))]
    {
        if keep_awake() {
            orchard_cache::note!("flags: ORCHARD_KEEP_AWAKE does nothing on this system");
        }
        None
    }
}

/// One line per switch that is set (and understood), for the log.
pub fn log_active() {
    for name in ["ORCHARD_PORT_RESET_SECONDS", "ORCHARD_PALERA1N_BETA", "ORCHARD_BOOT", "ORCHARD_KEEP_AWAKE", "ORCHARD_BUSY_CPU", "ORCHARD_GASTER_RECONNECT_SECONDS", "ORCHARD_PWNED_DFU_SECONDS"] {
        if let Some(value) = var(name) {
            let understood = match name {
                "ORCHARD_PORT_RESET_SECONDS" => port_reset().is_some(),
                _ => true,
            };
            orchard_cache::note!("flags: {name}={value}{}", if understood { "" } else { " (not understood, ignored)" });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pwned_dfu_wait_is_ten_minutes_unless_set() {
        assert_eq!(pwned_dfu_seconds(None), Duration::from_secs(600));
        assert_eq!(pwned_dfu_seconds(Some("30")), Duration::from_secs(30));
        assert_eq!(pwned_dfu_seconds(Some("0")), Duration::ZERO);
        assert_eq!(pwned_dfu_seconds(Some("soon")), Duration::from_secs(600));
        assert_eq!(pwned_dfu_seconds(Some("-1")), Duration::from_secs(600));
    }
}
