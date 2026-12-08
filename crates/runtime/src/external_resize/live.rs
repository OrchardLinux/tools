//! Live device adapters for the receipt-bound resize coordinator.
//!
//! Construction is host-only. Device calls happen only through `Backend::enter`
//! after a frontend has explicitly chosen the installation workflow.

use super::convert::{CollectedTicket, RequestContext, Ssh, VerifiedP105Ticket};
use super::coordinator::{
    ApprovalDecision, ApprovalRequest, Backend, DriverIo, Entry, PreparedInstall, Session,
};
use super::entry::{IdentityEvidence, ProvedIdentity};
use super::journal::{Operation, RunBinding};
use super::production::PreparedContext;
use super::run_discovery::RunLease;
use super::transport::SshTransport;
use super::{
    convert, entry, ios_entry, journal, mode_transition, native_dispatch, native_dispatch_ledger,
    native_entry, native_transport, p105_linux_route, protocol,
};
use crate::{lockdown, usbmux};
use orchard_cache::{Code, Error, Result};
use orchard_device::{select::Selector, session::Session as DeviceSession};
use orchard_usb::{Host, Mode};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Only the frontend prompts; SSH itself reads the password from the terminal.
pub trait Operator {
    fn approve(&mut self, request: &ApprovalRequest) -> Result<bool>;
    fn reconnect_native_cable(&mut self) -> Result<()>;
    fn confirm_blue_recovery(&mut self) -> Result<()>;
    fn authorize_boot(&mut self, operation: Operation) -> Result<()>;
}

enum LiveSession {
    Ios(ios_entry::AdmittedIos),
    Native {
        ssh: native_transport::AdmittedNativeSession,
        _usb: DeviceSession<Host>,
        proof: ProvedIdentity,
    },
    Linux(p105_linux_route::AdmittedLinuxSession),
}

impl LiveSession {
    fn with_transport<T>(&mut self, work: impl FnOnce(&SshTransport) -> Result<T>) -> Result<T> {
        match self {
            Self::Ios(ios) => ios.with_transport(work),
            Self::Native { ssh, .. } => ssh.transport().with_transport(work),
            Self::Linux(linux) => linux.with_transport(work),
        }
    }

    fn session(&mut self) -> Result<Session> {
        let identity = match self {
            Self::Ios(ios) => ios.proof()?.binding().clone(),
            Self::Native { proof, .. } => proof.binding().clone(),
            Self::Linux(linux) => linux.proof().binding().clone(),
        };
        self.with_transport(|ssh| {
            Ok(Session {
                ssh: Ssh {
                    alias: ssh.alias.clone(),
                    config: ssh.config.clone(),
                },
                identity,
            })
        })
    }
}

type SharedSession = Rc<RefCell<Option<LiveSession>>>;

/// The process side borrows the *same* admitted session selected by the backend.
/// It cannot substitute an ordinary SSH configuration at invocation time.
pub struct LiveDriver {
    session: SharedSession,
}

pub struct LiveInvocation {
    protocol: protocol::PreparedInvocation,
    session: Session,
}

impl DriverIo for LiveDriver {
    type Prepared = LiveInvocation;

    fn prepare(
        &mut self,
        driver: &super::artifact::Driver,
        request: &Value,
    ) -> Result<Self::Prepared> {
        let mut held = self.session.borrow_mut();
        let session = held
            .as_mut()
            .ok_or_else(|| refused("no admitted driver session"))?;
        let bound = session.session()?;
        session.with_transport(|ssh| {
            require_driver_ssh(request, ssh)?;
            Ok(LiveInvocation {
                protocol: protocol::prepare(driver, request)?,
                session: bound,
            })
        })
    }

    fn invoke(
        &mut self,
        driver: &super::artifact::Driver,
        request: Self::Prepared,
        timeout: Duration,
    ) -> Result<protocol::Invocation> {
        let mut held = self.session.borrow_mut();
        let current = held
            .as_mut()
            .ok_or_else(|| refused("the admitted driver session was released"))?;
        if current.session()? != request.session {
            return Err(changed(
                "the prepared driver session changed before dispatch",
            ));
        }
        current.with_transport(|ssh| {
            require_driver_ssh(request.protocol.request(), ssh)?;
            protocol::invoke_prepared(driver, request.protocol, timeout)
        })
    }

    fn mutation_status(
        &mut self,
        driver: &super::artifact::Driver,
        terminal: &protocol::Terminal,
        operation: &str,
        plan: &str,
    ) -> Result<protocol::MutationStatus> {
        protocol::mutation_status(driver, terminal, operation, plan)
    }
}

pub struct LiveBackend<'a, O> {
    prepared: &'a PreparedContext,
    entries: entry::Store,
    native_calls: native_dispatch_ledger::Store,
    transitions: mode_transition::Store<'a>,
    records: PathBuf,
    program: PathBuf,
    operator: O,
    session: SharedSession,
    operation: Option<Operation>,
}

impl<O> Drop for LiveBackend<'_, O> {
    fn drop(&mut self) {
        if let Ok(mut held) = self.session.try_borrow_mut() {
            if let Some(session) = held.as_mut() {
                let _ = session.with_transport(|ssh| {
                    ssh.close();
                    Ok(())
                });
            }
            held.take();
        }
    }
}

impl<'a, O: Operator> LiveBackend<'a, O> {
    /// The provider and all release roles must already have passed preparation.
    pub fn new(
        prepared: &'a PreparedContext,
        lease: &'a mut RunLease,
        program: &Path,
        operator: O,
    ) -> Result<(Self, LiveDriver)> {
        prepared.require_binding(prepared.binding())?;
        if prepared.binding().run_id != lease.run_id()
            || &prepared.binding().target != lease.target()
        {
            return Err(changed("the live backend belongs to another run lease"));
        }
        let native_calls =
            native_dispatch_ledger::Store::open_or_create(lease, prepared.binding())?;
        let records = lease.directory().to_owned();
        let entries = entry::Store::open_or_create(&records, prepared.binding())?;
        let transitions = mode_transition::Store::open_or_create(lease, prepared.binding())?;
        let session = Rc::new(RefCell::new(None));
        Ok((
            Self {
                prepared,
                entries,
                native_calls,
                transitions,
                records,
                program: program.to_owned(),
                operator,
                session: Rc::clone(&session),
                operation: None,
            },
            LiveDriver { session },
        ))
    }

    pub fn request_context(&self) -> RequestContext {
        RequestContext {
            run_id: self.prepared.binding().run_id.clone(),
            target: self.prepared.binding().target.clone(),
            records_directory: self.records.clone(),
        }
    }

    pub fn operator_mut(&mut self) -> &mut O {
        &mut self.operator
    }

    /// Called only after the guarded receiver handoff has been prepared. The
    /// frontend keeps the run lease and journal locked while its normal driver
    /// reacquires the install receiver.
    pub fn release_install_transport(&mut self) {
        self.session.borrow_mut().take();
    }

    fn open_ios(&self) -> Result<ios_entry::AdmittedIos> {
        let udid = find_ios(self.prepared.binding(), Duration::from_secs(120))?;
        ios_entry::admit_linux_kdfu_ios(
            self.prepared.binding(),
            self.prepared.driver(),
            &self.records,
            &udid,
            &self.program,
        )
    }

    fn ios(&mut self, operation: Operation) -> Result<Entry> {
        if operation == Operation::IosVerify
            && !matches!(self.session.borrow().as_ref(), Some(LiveSession::Ios(_)))
        {
            let admitted = self.return_to_ios(mode_transition::Edge::LinuxApplyToIosVerify)?;
            *self.session.borrow_mut() = Some(LiveSession::Ios(admitted));
        }
        if self.session.borrow().is_none() {
            let admitted = if operation == Operation::IosVerify {
                self.return_to_ios(mode_transition::Edge::LinuxApplyToIosVerify)?
            } else {
                self.open_ios()?
            };
            *self.session.borrow_mut() = Some(LiveSession::Ios(admitted));
        }
        let mut held = self.session.borrow_mut();
        let Some(LiveSession::Ios(ios)) = held.as_mut() else {
            return Err(refused("the phase requires normal iOS"));
        };
        let handle = self.entries.start(operation)?;
        self.entries.ready(handle, ios.proof()?.clone())?;
        Ok(Entry::Ready(ios.session()?.clone()))
    }

    fn retained_proof(&mut self, operation: Operation) -> Result<ProvedIdentity> {
        let handle = self.entries.start(operation)?;
        let evidence = self
            .entries
            .record(handle)?
            .identity_evidence
            .as_ref()
            .ok_or_else(|| refused("the preceding mode has no completed identity"))?;
        let binding = self.prepared.binding();
        match evidence {
            IdentityEvidence::Ios(e) => entry::ios_identity(binding, e),
            IdentityEvidence::Native(e) => entry::native_identity(binding, e),
            IdentityEvidence::Linux(e) => entry::linux_identity(binding, e),
        }
    }

    fn return_to_ios(&mut self, edge: mode_transition::Edge) -> Result<ios_entry::AdmittedIos> {
        if self.transitions.record(edge)?.is_none() && self.session.borrow().is_none() {
            // A fresh reboot requires a live reproof of its retained source.
            // An existing reboot intent is observation-only instead.
            match edge {
                mode_transition::Edge::NativeToLinuxPreflight => {
                    self.native()?;
                }
                _ => {
                    self.linux(edge.source())?;
                }
            }
        }
        let proof = self.retained_proof(edge.source())?;
        let handle = self.entries.start(edge.source())?;
        let boot = match self.entries.record(handle)?.identity_evidence.as_ref() {
            Some(IdentityEvidence::Linux(e)) => e.boot_id.clone(),
            Some(IdentityEvidence::Native(_)) => self.prepared.binding().run_id.clone(),
            _ => return Err(refused("the reboot source is not recovery")),
        };
        let request = entry::digest_value(&json!({
            "action": "sync-and-reboot-to-ios", "edge": edge,
            "source_boot_id": boot, "source_identity": proof.binding(),
        }))?;
        let disposition = self.transitions.begin(edge, &proof, &boot, &request)?;
        let transition = match disposition {
            mode_transition::BeginDisposition::Dispatch { handle, .. } => {
                // A fresh intent is not replay authority. The already-live
                // source session must still be present for this dispatch.
                let mut held = self.session.borrow_mut();
                let source = held
                    .as_mut()
                    .ok_or_else(|| refused("recovery disconnected before its reboot intent"))?;
                let output = source.with_transport(|ssh| ssh.reboot(Duration::from_secs(30)))?;
                if !output.dispatched {
                    self.transitions.observe(
                        handle,
                        mode_transition::ObservedEndpoint::SourceRecovery {
                            proof: &proof,
                            boot_id: &boot,
                        },
                    )?;
                    return Err(refused(
                        "recovery did not acknowledge the reboot exec marker",
                    ));
                }
                handle
            }
            mode_transition::BeginDisposition::ObserveOnly { handle, .. }
            | mode_transition::BeginDisposition::Completed { handle, .. } => handle,
            mode_transition::BeginDisposition::InspectionRequired { .. } => {
                return Err(refused("the recovery reboot requires inspection"))
            }
        };
        self.session.borrow_mut().take();
        let ios = self.open_ios()?;
        match self.transitions.observe(
            transition,
            mode_transition::ObservedEndpoint::Ios {
                proof: ios.proof()?,
            },
        )? {
            mode_transition::ObservationDisposition::Completed { .. } => Ok(ios),
            mode_transition::ObservationDisposition::InspectionRequired { .. } => {
                Err(refused("the reboot observation requires inspection"))
            }
        }
    }

    fn linux(&mut self, operation: Operation) -> Result<Entry> {
        let handle = self.entries.start(operation)?;
        let record = self.entries.record(handle)?.clone();
        if record.state == entry::EntryState::InspectionRequired {
            return Ok(Entry::InspectionRequired {
                receipt_sha256: self.entries.receipt_sha256().into(),
            });
        }
        let native = self.prepared.native();
        let linux =
            if let Some(IdentityEvidence::Linux(identity)) = record.identity_evidence.as_ref() {
                p105_linux_route::reopen_ready(
                    self.prepared.binding(),
                    &native.keys,
                    self.prepared.linux(),
                    identity,
                    &self.records,
                    &self.program,
                )?
            } else {
                let kdfu = if !record.calls.is_empty() {
                    ios_entry::resume_linux_kdfu(
                        &mut self.entries,
                        self.prepared.binding(),
                        operation,
                        native,
                        &self.records,
                    )?
                } else {
                    let ios = match operation {
                        Operation::LinuxPreflight => {
                            self.return_to_ios(mode_transition::Edge::NativeToLinuxPreflight)?
                        }
                        Operation::LinuxApply => {
                            self.return_to_ios(mode_transition::Edge::LinuxPreflightToLinuxApply)?
                        }
                        Operation::OrchardInstall => match self.session.borrow_mut().take() {
                            Some(LiveSession::Ios(ios)) => ios,
                            _ => return Err(refused("install recovery requires verified iOS")),
                        },
                        _ => return Err(refused("unsupported Linux entry operation")),
                    };
                    self.operator.authorize_boot(operation)?;
                    ios_entry::enter_linux_kdfu(
                        &mut self.entries,
                        self.prepared.binding(),
                        operation,
                        native,
                        ios,
                    )?
                };
                p105_linux_route::enter_and_admit(
                    &mut self.entries,
                    operation,
                    self.prepared.executor(),
                    kdfu.session,
                    self.prepared.binding(),
                    &native.keys,
                    self.prepared.linux(),
                    &self.records,
                    &self.program,
                )?
            };
        let session = Session {
            ssh: Ssh {
                alias: linux.transport().alias.clone(),
                config: linux.transport().config.clone(),
            },
            identity: linux.proof().binding().clone(),
        };
        *self.session.borrow_mut() = Some(LiveSession::Linux(linux));
        Ok(Entry::Ready(session))
    }

    fn native(&mut self) -> Result<Entry> {
        let binding = self.prepared.binding();
        let handle = self.entries.start(Operation::NativeProve)?;
        let record = self.entries.record(handle)?.clone();
        if record.state == entry::EntryState::InspectionRequired {
            return Ok(Entry::InspectionRequired {
                receipt_sha256: self.entries.receipt_sha256().into(),
            });
        }
        let materialization = &self.prepared.native().materialization.materialization;
        let provider = self.prepared.provider();
        let (target, mut usb, resume) = if let Some(observed) = record.recovery_observation.as_ref()
        {
            let target = native_dispatch::TargetIdentity {
                ecid: observed.ecid.clone(),
                location: observed.location.clone(),
                serial_number: observed.serial_number.clone(),
            };
            let session = DeviceSession::start(
                Host,
                &Selector {
                    ecid: None,
                    location: Some(target.location.clone()),
                    mode: None,
                },
                None,
            )?;
            (target, session, record.state == entry::EntryState::Ready)
        } else if !record.calls.is_empty() {
            let (progress, target) = native_entry::resume_handoff(&mut self.entries)?;
            if progress == native_entry::Progress::InspectionRequired {
                return Ok(Entry::InspectionRequired {
                    receipt_sha256: self.entries.receipt_sha256().into(),
                });
            }
            self.operator.reconnect_native_cable()?;
            let session = DeviceSession::start(
                Host,
                &Selector {
                    ecid: None,
                    location: Some(target.location.clone()),
                    mode: None,
                },
                None,
            )?;
            (target, session, false)
        } else {
            let cached = self.session.borrow_mut().take();
            let mut ios = match cached {
                Some(LiveSession::Ios(ios)) => ios,
                None => self.open_ios()?,
                _ => return Err(refused("native proof requires the admitted iOS session")),
            };
            let udid = ios.udid();
            let serial_number = lockdown::serial_number(Path::new(usbmux::SOCKET), udid)?;
            let target = native_dispatch::TargetIdentity {
                ecid: format!("{:016x}", target_ecid(binding)?),
                location: ios.usb_location().into(),
                serial_number,
            };
            self.operator.authorize_boot(Operation::NativeProve)?;
            match native_entry::dispatch(
                &mut self.entries,
                provider,
                materialization,
                &target,
                &mut ios,
                Duration::from_secs(180),
            )? {
                native_entry::Progress::InspectionRequired => {
                    return Ok(Entry::InspectionRequired {
                        receipt_sha256: self.entries.receipt_sha256().into(),
                    })
                }
                native_entry::Progress::HandoffRequired => {
                    self.operator.reconnect_native_cable()?
                }
            }
            (target, ios.into_usb(), false)
        };
        let mut endpoint = native_transport::Native::process(
            &self.records,
            &self.program,
            &self.prepared.native().keys.client_private,
            &binding.run_id,
            &target,
            &provider.launch.description().native_endpoint,
        )?;
        let (handoff, progress) = if resume {
            let handoff = self.entries.native_handoff(handle)?;
            let progress = native_dispatch::resume_ready(
                &self.records,
                provider,
                materialization,
                &binding.routes.native,
                &target,
                &handoff,
                &mut self.native_calls,
                &mut endpoint,
            )?;
            (handoff, progress)
        } else {
            // Native dispatch owns the recovery channel only after the
            // operator's cable confirmation and exact recovery observation.
            let ready = native_entry::observe(
                &mut self.entries,
                provider,
                &target,
                &mut usb,
                native_entry::CableReconnect::Confirmed,
            )?;
            let (handoff, mut recovery) = ready.into_parts();
            let progress = native_dispatch::dispatch(
                provider,
                materialization,
                &binding.routes.native,
                &target,
                &handoff,
                native_dispatch::Confirmations::default(),
                &mut self.native_calls,
                &mut recovery,
                &mut endpoint,
            )?;
            let progress = match progress {
                native_dispatch::Progress::HandoffRequired { .. } => {
                    self.operator.confirm_blue_recovery()?;
                    native_dispatch::dispatch(
                        provider,
                        materialization,
                        &binding.routes.native,
                        &target,
                        &handoff,
                        native_dispatch::Confirmations {
                            blue_screen_visible: true,
                        },
                        &mut self.native_calls,
                        &mut recovery,
                        &mut endpoint,
                    )?
                }
                other => other,
            };
            (handoff, progress)
        };
        let receipt = match progress {
            native_dispatch::Progress::Ready { receipt, .. } => receipt,
            native_dispatch::Progress::InspectionRequired { reason, .. } => {
                return Err(refused(reason))
            }
            native_dispatch::Progress::HandoffRequired { .. } => {
                return Err(refused("native recovery confirmation is incomplete"))
            }
        };
        native_dispatch::persist_boot_receipt(
            &self.records,
            &receipt,
            provider,
            &binding.routes.native,
            &target,
            &handoff,
        )?;
        let ssh = endpoint.take_admitted_session()?;
        let evidence = ssh.evidence();
        let proof = entry::native_identity(
            binding,
            &entry::NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: receipt.endpoint.udid.clone(),
                boot_payload_sha256: binding.routes.native.boot_payload_sha256.clone(),
                dispatcher_receipt_sha256: receipt.receipt_sha256.clone(),
                entry_handoff_ledger_receipt_sha256: handoff.entry_ledger_receipt_sha256().into(),
                host_key_blob_sha256: evidence.host_key_blob_sha256.clone(),
                ssh_config_sha256: evidence.config_sha256.clone(),
            },
        )?;
        self.entries.ready(handle, proof.clone())?;
        *self.session.borrow_mut() = Some(LiveSession::Native {
            ssh,
            _usb: usb,
            proof,
        });
        let session = self.session.borrow_mut().as_mut().unwrap().session()?;
        Ok(Entry::Ready(session))
    }
}

impl<O: Operator> Backend for LiveBackend<'_, O> {
    type Install = ();
    fn enter(
        &mut self,
        operation: Operation,
        binding: &RunBinding,
        _: Option<&VerifiedP105Ticket>,
    ) -> Result<Entry> {
        self.prepared.require_binding(binding)?;
        if self.operation == Some(operation) {
            if let Some(session) = self.session.borrow_mut().as_mut() {
                return Ok(Entry::Ready(session.session()?));
            }
        }
        let entered = match operation {
            Operation::IosPrepare
            | Operation::IosPlan
            | Operation::IosShrink
            | Operation::IosCollectTicket
            | Operation::IosVerify => self.ios(operation),
            Operation::NativeProve => self.native(),
            Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall => {
                self.linux(operation)
            }
        }?;
        if matches!(entered, Entry::Ready(_)) {
            self.operation = Some(operation);
        }
        Ok(entered)
    }
    fn approve(&mut self, request: &ApprovalRequest) -> Result<ApprovalDecision> {
        if !self.operator.approve(request)? {
            return Ok(ApprovalDecision::Required);
        }
        Ok(ApprovalDecision::Granted {
            receipt_sha256: entry::digest_value(&json!({
                "operation": request.operation, "plan_id": request.plan_id,
                "request_sha256": request.request_sha256, "approved": true,
            }))?,
        })
    }
    fn collect_ticket(
        &mut self,
        terminal: &protocol::Terminal,
        plan: &journal::PlanBinding,
        binding: &RunBinding,
    ) -> Result<CollectedTicket> {
        self.prepared.require_binding(binding)?;
        convert::collected_ticket(&self.records, terminal, &plan.plan_id, &binding.target)
    }
    fn reopen_ticket(
        &mut self,
        ticket: &journal::TicketBinding,
        plan: &journal::PlanBinding,
        binding: &RunBinding,
    ) -> Result<VerifiedP105Ticket> {
        self.prepared.require_binding(binding)?;
        convert::reopen_ticket(&self.records, ticket, plan, &binding.target)
    }
    fn prepare_install(
        &mut self,
        _: &RunBinding,
        _: &CollectedTicket,
    ) -> Result<PreparedInstall<()>> {
        Err(refused(
            "transfer the final phase to the guarded install receiver",
        ))
    }
    fn install(&mut self, _: (), _: &journal::IdentityBinding) -> Result<journal::TerminalBinding> {
        Err(refused(
            "the live backend never writes an unguarded install",
        ))
    }
}

fn target_ecid(binding: &RunBinding) -> Result<u64> {
    u64::from_str_radix(binding.target.ecid.trim_start_matches("0x"), 16)
        .map_err(|_| changed("invalid retained target ECID"))
}

fn find_ios(binding: &RunBinding, most: Duration) -> Result<String> {
    let ecid = target_ecid(binding)?;
    let deadline = Instant::now() + most;
    loop {
        let mut matching = Vec::new();
        for device in orchard_usb::list().map_err(orchard_device::usb::error)? {
            if device.mode != Mode::Normal || device.system.is_some() {
                continue;
            }
            let Some(udid) = device.identity.udid.as_deref() else {
                continue;
            };
            // An unrelated unpaired unit must not block discovery of the
            // ECID-selected device. No SSH is opened until the match is exact.
            let Ok(answer) = lockdown::ask(Path::new(usbmux::SOCKET), udid) else {
                continue;
            };
            if answer
                .ecid
                .as_deref()
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                == Some(ecid)
            {
                if answer.product.as_deref() != Some(binding.target.product.as_str()) {
                    return Err(changed("the USB-selected iOS product changed"));
                }
                matching.push(udid.to_owned());
            }
        }
        match matching.as_slice() {
            [udid] => return Ok(udid.clone()),
            [] if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(250)),
            [] => {
                return Err(Error::new(
                    Code::NoDevice,
                    "the target did not return to normal iOS",
                ))
            }
            _ => {
                return Err(Error::new(
                    Code::Ambiguous,
                    "two iOS endpoints claim the target ECID",
                ))
            }
        }
    }
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}
fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message.into())
}

fn require_driver_ssh(request: &Value, ssh: &SshTransport) -> Result<()> {
    if request.get("ssh") != Some(&json!({"alias": ssh.alias, "config": ssh.config})) {
        return Err(changed("the driver request names another SSH transport"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driver_cannot_prepare_without_an_admitted_transport() {
        let mut session = LiveDriver {
            session: Rc::new(RefCell::new(None)),
        };
        let driver = super::super::protocol::tests::test_driver();
        assert_eq!(
            session.prepare(&driver, &json!({})).err().unwrap().code,
            Code::Refused
        );
    }
}
