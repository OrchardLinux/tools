//! The automatic resize command's production composition boundary.
use super::*;
use orchard_cache::{Code, Error, Result};
use orchard_runtime::external_resize::launch_receipt::QualificationReceipt;
use orchard_runtime::external_resize::{coordinator, journal, live, run_discovery};
use std::os::unix::fs::DirBuilderExt;

pub(super) struct ActiveRun {
    lease: run_discovery::RunLease,
    guard: InstallGuard,
    pub resuming_launch: bool,
    marked_complete: bool,
}

impl ActiveRun {
    pub fn installed(&mut self) -> Result<()> {
        self.guard.require_complete()?;
        if !self.marked_complete {
            self.lease
                .mark_completed(&self.guard.completed_run_receipt()?)?;
            self.marked_complete = true;
        }
        Ok(())
    }
}

pub(super) enum Started {
    Active {
        handle: driver::Handle,
        flows: Receiver<Flow>,
        run: ActiveRun,
    },
    Qualified(QualificationReceipt),
}

struct CliOperator<'a> {
    out: &'a mut Out,
}

impl CliOperator<'_> {
    fn acknowledge(&mut self, message: &str) -> Result<()> {
        self.out.term.live(None);
        self.out.term.bell();
        self.out.sub(message);
        self.out.event(json!({"event": "needs", "action": message}));
        let reply = self.out.term.ask(
            vec![s("  Press Enter when ready (or type stop): ", FG)],
            false,
        );
        match reply.as_deref() {
            Some("") => Ok(()),
            _ => Err(Error::new(
                Code::Refused,
                "the requested device action was not confirmed",
            )),
        }
    }
}

impl live::Operator for CliOperator<'_> {
    fn approve(&mut self, request: &coordinator::ApprovalRequest) -> Result<bool> {
        self.out.term.live(None);
        self.out.event(json!({
            "event": "storage-approval", "operation": request.operation.as_str(),
            "plan_id": request.plan_id, "request_sha256": request.request_sha256,
            "target_bytes": request.target_bytes, "ticket": request.ticket,
        }));
        self.out.heading("Review the storage change", None);
        self.out.sub(format!(
            "Operation: {} · plan {}",
            request.operation.as_str(),
            request.plan_id
        ));
        if let Some(bytes) = request.target_bytes {
            self.out
                .sub(format!("The iOS Data filesystem will be {bytes} bytes."));
        }
        if let Some(ticket) = &request.ticket {
            self.out.sub(format!(
                "Linux allocation: {} bytes · ticket {}",
                ticket.linux_bytes, ticket.ticket_sha256
            ));
            self.out.sub(format!(
                "Logical bytes {}..{}; physical start {}.",
                ticket.linux_virtual_begin, ticket.linux_virtual_end, ticket.linux_physical_begin
            ));
            self.out.muted(format!(
                "Header preimage: {} · result: {}",
                ticket.before_header_sha256, ticket.allocated_header_sha256
            ));
        }
        self.out
            .warn("Confirm your backup is complete. An uncertain write stops for inspection.");
        Ok(self
            .out
            .term
            .ask(vec![s("  Type yes to apply this exact plan: ", FG)], false)
            .as_deref()
            == Some("yes"))
    }

    fn reconnect_native_cable(&mut self) -> Result<()> {
        self.acknowledge("Reconnect the P105 USB cable once for the native recovery handoff.")
    }
    fn confirm_blue_recovery(&mut self) -> Result<()> {
        self.acknowledge("Confirm that the P105 recovery screen is solid blue.")
    }
    fn authorize_boot(&mut self, operation: journal::Operation) -> Result<()> {
        self.acknowledge(&format!(
            "Ready for one {} recovery boot attempt? Enter authorizes this attempt.",
            operation.as_str()
        ))
    }
}

/// No ordinary installer is started until eight phases and the exact recovery
/// admission have produced an InstallGuard. The same prepared driver owns the
/// release snapshot before and after this handoff.
pub(super) fn start(global: &Global, index: String, out: &mut Out) -> Result<Started> {
    let target = production::expected_target(global.device.ecid.as_deref().unwrap_or_default())?;
    let (events, flows) = mpsc::channel();
    let mut options = Options::new(App::Installer);
    options.index = Some(index);
    options.data = global.data.clone();
    options.only = Some(orchard_runtime::Only {
        ecid: Some(target.ecid.clone()),
        location: global.device.location.clone(),
    });
    options.boot = Some("ibss".into());
    options.autonomous_launch = true;
    options.live = true;
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    let mut driver = driver::prepare(options)?;
    // Reject a wrong architecture/index before registering a transaction.
    driver.executor().release_snapshot_arm()?;
    let root = state_root()?;
    let mut lease = run_discovery::open_or_create(
        &root,
        &target,
        run_discovery::RunPurpose::InstallAndQualify,
    )?;
    let prepared = production::prepare(driver.executor(), &mut lease)?;
    let journal_directory = lease.journal_directory().to_owned();
    out.event(json!({
        "event": "resize-run", "run_id": lease.run_id(),
        "release_sha256": prepared.release().selected.sha256,
        "driver_sha256": prepared.driver().archive_sha256,
        "native_provider_sha256": prepared.provider().archive.sha256,
    }));
    let store = coordinator::open_or_create(&journal_directory, prepared.binding().clone())?;
    let resuming_launch = store.journal().outcome == journal::RunOutcome::Completed;
    let program = std::env::current_exe()?;
    let (mut backend, process) =
        live::LiveBackend::new(&prepared, &mut lease, &program, CliOperator { out })?;
    let context = backend.request_context();
    let mut coordinator =
        coordinator::Coordinator::new(prepared.driver(), context, store, &mut backend, process)?;
    let guard = if resuming_launch {
        coordinator.into_completed_install_guard()?
    } else {
        loop {
            if INTERRUPTS.load(Ordering::SeqCst) > 0 {
                return Err(Error::new(
                    Code::Refused,
                    "automatic installation interrupted",
                ));
            }
            match coordinator.run_until_install()? {
                coordinator::Progress::ReadyForInstall => break,
                coordinator::Progress::NeedsAction { operation } => {
                    coordinator.backend_mut().operator_mut().acknowledge(&format!(
                        "{} needs attention. Follow Resize HFS's on-device instructions and confirm when its recovery ticket is available.",
                        operation.as_str(),
                    ))?;
                }
                coordinator::Progress::ApprovalRequired { .. } => {
                    return Err(Error::new(
                        Code::Refused,
                        "storage approval was not granted",
                    ))
                }
                coordinator::Progress::HandoffRequired { route, .. } => {
                    return Err(Error::new(
                        Code::Refused,
                        format!("the retained handoff requires attention: {route}"),
                    ))
                }
                coordinator::Progress::InspectionRequired { operation } => {
                    return Err(Error::new(
                        Code::Refused,
                        format!(
                            "{} requires media inspection; no mutation was replayed",
                            operation.as_str()
                        ),
                    ))
                }
                coordinator::Progress::Failed { operation } => {
                    return Err(Error::new(
                        Code::Refused,
                        format!("{} failed", operation.as_str()),
                    ))
                }
                coordinator::Progress::Completed => {
                    return Err(Error::new(
                        Code::Format,
                        "the install phase completed without the guarded receiver",
                    ))
                }
            }
        }
        match coordinator.into_install_guard()? {
            coordinator::InstallBridge::Ready(guard) => guard,
            _ => {
                return Err(Error::new(
                    Code::Refused,
                    "install recovery admission requires attention",
                ))
            }
        }
    };
    backend.release_install_transport();
    drop(backend);
    if resuming_launch {
        lease.mark_completed(&guard.completed_run_receipt()?)?;
        if let Some(receipt) = guard.autonomous_launch_receipt()? {
            return Ok(Started::Qualified(receipt));
        }
    }
    driver.set_install_guard(guard.clone())?;
    if resuming_launch {
        driver.resume_installed_launch()?;
    }
    let handle = driver.start(Relay(events))?;
    Ok(Started::Active {
        handle,
        flows,
        run: ActiveRun {
            lease,
            guard,
            resuming_launch,
            marked_complete: resuming_launch,
        },
    })
}

fn state_root() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::new(Code::InvalidInput, "HOME is not an absolute path"))?;
    let root = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Orchard")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("orchard")
    };
    if !root.is_absolute() {
        return Err(Error::new(
            Code::InvalidInput,
            "the platform data path is not absolute",
        ));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    Ok(root)
}
