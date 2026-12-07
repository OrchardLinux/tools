//! Installed launch worker. Autonomous launch sends a pinned loader-only
//! m1n1 image and observes Linux without opening the proxy. Listing and
//! explicit entry selection retain BootManager.
use crate::exec::Executor;
use crate::external_resize::journal::LinuxRouteBinding;
use orchard_flow::{Device, Entry, Event, LaunchReceipt};
use orchard_usb::boot_manager::BootManager;
use std::sync::mpsc::{self, Sender};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Start the default entry through loader autoboot, without a proxy.
    Autonomous {
        device: Device,
        /// The exact route from a completed guarded install. A standalone
        /// launcher has no retained run and resolves the current loader.
        retained: Option<LinuxRouteBinding>,
    },
    /// Start m1n1's proxy and list the entries.
    List(Device),
    /// Start this entry through the proxy retained by `List`.
    Boot(String),
}

trait Backend {
    type Manager;

    fn autonomous(
        &self,
        device: &Device,
        retained: Option<&LinuxRouteBinding>,
    ) -> Result<LaunchReceipt, String>;
    fn list(&self, device: &Device) -> Result<(Self::Manager, Vec<Entry>), String>;
    fn boot(
        &self,
        manager: &mut Self::Manager,
        id: &str,
        events: &Sender<Event>,
    ) -> Result<(), String>;
}

struct Runtime {
    executor: Executor,
}

impl Backend for Runtime {
    type Manager = BootManager;

    fn autonomous(
        &self,
        device: &Device,
        retained: Option<&LinuxRouteBinding>,
    ) -> Result<LaunchReceipt, String> {
        match retained {
            Some(retained) => {
                crate::autonomous_launch::launch_retained(&self.executor, device, retained)
            }
            None => crate::autonomous_launch::launch(&self.executor, device),
        }
        .map_err(|error| error.to_string())
    }

    fn list(&self, device: &Device) -> Result<(BootManager, Vec<Entry>), String> {
        list(&self.executor, device)
    }

    fn boot(
        &self,
        manager: &mut BootManager,
        id: &str,
        events: &Sender<Event>,
    ) -> Result<(), String> {
        let sent = std::time::Instant::now();
        manager
            .send_start(id)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                eprintln!(
                    "{} launcher: start command sent for {id}",
                    crate::install::stamp()
                );
                let _ = events.send(Event::EntryStarted);
                manager.started().map_err(|e| e.to_string()).map(|()| {
                    eprintln!(
                        "{} launcher: m1n1 answered after {:.1}s",
                        crate::install::stamp(),
                        sent.elapsed().as_secs_f64()
                    );
                })
            })
    }
}

fn perform<B: Backend>(
    backend: &B,
    manager: &mut Option<B::Manager>,
    events: &Sender<Event>,
    job: Job,
) -> Result<(), String> {
    match job {
        Job::Autonomous { device, retained } => {
            // A retained diagnostic proxy can never become an autonomous
            // fallback. Drop it before beginning the independent path.
            *manager = None;
            let receipt = backend.autonomous(&device, retained.as_ref())?;
            let _ = events.send(Event::AutonomousStarted(receipt));
            Ok(())
        }
        Job::List(device) => backend.list(&device).map(|(opened, entries)| {
            *manager = Some(opened);
            let _ = events.send(Event::EntriesListed(entries));
        }),
        Job::Boot(id) => match manager.as_mut() {
            Some(manager) => backend.boot(manager, &id, events),
            None => Err("m1n1 is not running".into()),
        },
    }
}

pub fn spawn(executor: Executor, events: Sender<Event>) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        let backend = Runtime { executor };
        let mut manager = None;
        for job in rx {
            if let Err(error) = perform(&backend, &mut manager, &events, job) {
                eprintln!("launcher: {error}");
                let _ = events.send(Event::ChainFailed(error));
            }
        }
    });
    tx
}

/// m1n1 up, storage up, the entries that can boot (in BLS order).
fn list(executor: &Executor, device: &Device) -> Result<(BootManager, Vec<Entry>), String> {
    let usb = crate::chain::start_m1n1(executor, device).map_err(|e| e.to_string())?;
    let proxy = orchard_usb::m1n1::Proxy::open(&usb).map_err(|e| e.to_string())?;
    let mut manager = BootManager::new(proxy).map_err(|e| e.to_string())?;
    manager.storage_init().map_err(|e| e.to_string())?;
    let listed = match manager.entries() {
        Err(e) if nothing_installed(&e.to_string()) => Vec::new(),
        other => other.map_err(|e| e.to_string())?,
    };
    let entries = listed
        .into_iter()
        .filter(|e| e.problems.is_empty())
        .map(|e| Entry {
            title: e.title().to_owned(),
            kernel: e.get("version").unwrap_or_default().to_owned(),
            default: e.default(),
            id: e.id,
        })
        .collect();
    Ok((manager, entries))
}

fn nothing_installed(answer: &str) -> bool {
    answer.contains("boot partition, found 0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        calls: Mutex<Vec<&'static str>>,
        autonomous: Result<LaunchReceipt, String>,
    }

    impl Fake {
        fn success() -> Fake {
            Fake {
                calls: Mutex::new(Vec::new()),
                autonomous: Ok(receipt()),
            }
        }
    }

    impl Backend for Fake {
        type Manager = ();

        fn autonomous(
            &self,
            _device: &Device,
            _retained: Option<&LinuxRouteBinding>,
        ) -> Result<LaunchReceipt, String> {
            self.calls.lock().unwrap().push("autonomous");
            self.autonomous.clone()
        }

        fn list(&self, _device: &Device) -> Result<((), Vec<Entry>), String> {
            self.calls.lock().unwrap().push("proxy-list");
            Ok(((), vec![]))
        }

        fn boot(
            &self,
            _manager: &mut (),
            _id: &str,
            _events: &Sender<Event>,
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push("proxy-boot");
            Ok(())
        }
    }

    fn device() -> Device {
        Device {
            id: orchard_flow::DeviceId("1f5e41c7da8".into()),
            board: "p105".into(),
            name: "iPad mini".into(),
            model: orchard_flow::Model::IpadHome,
            sequence: orchard_flow::Sequence::HomePower,
            support: orchard_flow::Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: Default::default(),
        }
    }

    fn receipt() -> LaunchReceipt {
        LaunchReceipt {
            board: "p105".into(),
            unit: "001122aabbcc".into(),
            installed_location: "0x2110000".into(),
            installed_product: Some("Orchard Linux".into()),
            ready_path: "/run/omarchy-session/ready.json".into(),
            boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            kernel_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            ready_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            ready_sha256: "af1cb028ededf9b44f53504733ed65055b0c4d6de29bf09e2b3f99c08073d840".into(),
            ready_size: 110,
            ready_raw_base64: "eyJib290X2lkIjoiMTIzNDU2NzgtMTIzNC00YWJjLThkZWYtMTIzNDU2Nzg5YWJjIiwic2hlbGxfcGlkIjozMjEsIndheWxhbmRfc29ja2V0IjoiL3J1bi91c2VyLzEwMDAvd2F5bGFuZC0xIn0=".into(),
            shell_pid: 321,
            shell_uid: 1000,
            wayland_socket: "/run/user/1000/wayland-1".into(),
            wayland_socket_uid: 1000,
            bls_entry: "omarchy-a".into(),
            sftl_map_runs: 42,
            linux_bytes: 100,
            initrd_bytes: 200,
            devicetree_bytes: 300,
            bls_entry_path: "/loader/entries/omarchy-a.conf".into(),
            kernel_command_line: "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into(),
            chosen: [
                ("orchard,m1n1-bls-entry".into(), "omarchy-a".into()),
                ("orchard,m1n1-sftl-map-runs".into(), "42".into()),
                ("orchard,m1n1-linux-bytes".into(), "100".into()),
                ("orchard,m1n1-initrd-bytes".into(), "200".into()),
                ("orchard,m1n1-devicetree-bytes".into(), "300".into()),
                ("orchard,m1n1-bls-entry-path".into(), "/loader/entries/omarchy-a.conf".into()),
                ("orchard,m1n1-kernel-command-line".into(), "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into()),
            ]
            .into(),
            root_device: "/dev/applesftl0p3".into(),
            root_filesystem: "ext4".into(),
            root_filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
            boot_device: "/dev/applesftl0p4".into(),
            boot_filesystem: "vfat".into(),
            boot_partuuid: "33333333-3333-4333-8333-333333333333".into(),
            loader_release: "nightly-1".into(),
            m1n1_revision: "1".repeat(40),
            m1n1_source_key: "d".repeat(64),
            m1n1_artifact_sha256: "a".repeat(64),
            autoboot_macho_sha256: "b".repeat(64),
            final_img3_sha256: "e".repeat(64),
            proxy_opened: false,
        }
    }

    #[test]
    fn autonomous_success_never_calls_the_proxy_backend() {
        let backend = Fake::success();
        let (events, received) = mpsc::channel();
        let mut manager = None;
        perform(
            &backend,
            &mut manager,
            &events,
            Job::Autonomous {
                device: device(),
                retained: None,
            },
        )
        .unwrap();
        assert_eq!(*backend.calls.lock().unwrap(), ["autonomous"]);
        assert!(manager.is_none());
        let Event::AutonomousStarted(receipt) = received.recv().unwrap() else {
            panic!("autonomous receipt")
        };
        assert!(!receipt.proxy_opened);
    }

    #[test]
    fn autonomous_fallback_is_a_failure_instead_of_a_proxy_list() {
        let backend = Fake {
            calls: Mutex::new(Vec::new()),
            autonomous: Err("autonomous-launch/proxy-fallback: m1n1 appeared".into()),
        };
        let (events, _received) = mpsc::channel();
        let mut manager = None;
        let error = perform(
            &backend,
            &mut manager,
            &events,
            Job::Autonomous {
                device: device(),
                retained: None,
            },
        )
        .unwrap_err();
        assert!(error.contains("proxy-fallback"));
        assert_eq!(*backend.calls.lock().unwrap(), ["autonomous"]);
    }

    #[test]
    fn list_and_explicit_entry_keep_the_proxy_backend() {
        let backend = Fake::success();
        let (events, _received) = mpsc::channel();
        let mut manager = None;
        perform(&backend, &mut manager, &events, Job::List(device())).unwrap();
        perform(&backend, &mut manager, &events, Job::Boot("omarchy".into())).unwrap();
        assert_eq!(*backend.calls.lock().unwrap(), ["proxy-list", "proxy-boot"]);
    }

    #[test]
    fn no_boot_partition_is_nothing_installed_and_other_answers_are_failures() {
        assert!(nothing_installed(
            "m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 0"
        ));
        assert!(!nothing_installed(
            "m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 2"
        ));
        assert!(!nothing_installed("m1n1 could not list the boot entries"));
    }
}
