//! Host coordinator for the qualified P105 resize and install sequence.
//!
//! The coordinator owns ordering and durable state. Device entry, SSH
//! admission, the external driver process and Orchard installation stay
//! behind injected boundaries. This keeps every handoff visible while the
//! journal remains the only authority after a process restart.

use super::artifact::Driver;
use super::convert::{
    self, CollectedTicket, DriverRequest, RequestContext, Ssh, StatusTarget, VerifiedP105Ticket,
};
use super::journal::{
    self, ApprovalBinding, DispatchBinding, EntryInspectionBinding, IdentityBinding,
    InstallLayoutBinding, Operation, PhaseState, PlanBinding, RunBinding, RunOutcome,
    StatusResolutionBinding, Store, TerminalBinding, TerminalOutcome, TicketBinding,
};
use super::protocol::{Invocation, MutationState, MutationStatus, PreparedInvocation, Terminal};
use crate::install_guard::InstallGuard;
use orchard_cache::{Code, Error, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

const IOS_TARGET_BYTES: u64 = 40 << 30;
const DRIVER_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// A transport which has already proved the current target and session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub ssh: Ssh,
    pub identity: IdentityBinding,
}

/// Device entry never happens implicitly. A backend can return the required
/// handoff before it opens a transport or sends a boot payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Ready(Session),
    HandoffRequired { route: String },
    InspectionRequired { receipt_sha256: String },
}

/// One approval prompt with the exact prepared request and affected geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub operation: Operation,
    pub request_sha256: String,
    pub plan_id: String,
    pub target_bytes: Option<u64>,
    pub ticket: Option<TicketBinding>,
    pub request: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    Required,
    Granted { receipt_sha256: String },
}

/// Frozen downstream install work. Install-layout and receiver-plan evidence
/// can be added to this boundary without changing the backend payload type.
#[derive(Debug)]
pub struct PreparedInstall<T> {
    pub plan_sha256: String,
    pub layout: InstallLayoutBinding,
    pub payload: T,
}

/// The externally visible stop points of one coordinator pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Completed,
    /// The resize and verification phases are durable. The normal guarded
    /// installer owns the remaining OrchardInstall phase.
    ReadyForInstall,
    HandoffRequired {
        operation: Operation,
        route: String,
    },
    ApprovalRequired {
        operation: Operation,
        request_sha256: String,
        plan_id: String,
    },
    NeedsAction {
        operation: Operation,
    },
    InspectionRequired {
        operation: Operation,
    },
    Failed {
        operation: Operation,
    },
}

/// Result of transferring the final journal phase to the normal installer.
///
/// A handoff consumes this coordinator. The journal stays pending and a later
/// process reopens the same bound run before it tries the recovery entry again.
#[derive(Debug)]
pub enum InstallBridge {
    Ready(InstallGuard),
    HandoffRequired {
        operation: Operation,
        route: String,
    },
    InspectionRequired {
        operation: Operation,
    },
}

/// The command's only legal handoffs to the existing install/launch driver.
pub enum CommandBoundary {
    Install(InstallGuard),
    Launch(InstallGuard),
    Stopped(Progress),
}

/// The real implementation calls [`super::protocol::prepare`], retains the
/// returned value without rebinding its inputs, then calls
/// [`super::protocol::invoke_prepared`]. Tests can supply a simulated runner.
pub trait DriverIo {
    type Prepared;

    fn prepare(&mut self, driver: &Driver, request: &Value) -> Result<Self::Prepared>;
    fn invoke(
        &mut self,
        driver: &Driver,
        prepared: Self::Prepared,
        timeout: Duration,
    ) -> Result<Invocation>;
    fn mutation_status(
        &mut self,
        driver: &Driver,
        terminal: &Terminal,
        operation: &str,
        plan_id: &str,
    ) -> Result<MutationStatus>;
}

/// Production process boundary for the authenticated Resize HFS bundle.
#[derive(Debug, Default)]
pub struct ProcessDriver;

impl DriverIo for ProcessDriver {
    type Prepared = PreparedInvocation;

    fn prepare(&mut self, driver: &Driver, request: &Value) -> Result<Self::Prepared> {
        super::protocol::prepare(driver, request)
    }

    fn invoke(
        &mut self,
        driver: &Driver,
        prepared: Self::Prepared,
        timeout: Duration,
    ) -> Result<Invocation> {
        super::protocol::invoke_prepared(driver, prepared, timeout)
    }

    fn mutation_status(
        &mut self,
        driver: &Driver,
        terminal: &Terminal,
        operation: &str,
        plan_id: &str,
    ) -> Result<MutationStatus> {
        super::protocol::mutation_status(driver, terminal, operation, plan_id)
    }
}

impl<D: DriverIo + ?Sized> DriverIo for &mut D {
    type Prepared = D::Prepared;
    fn prepare(&mut self, driver: &Driver, request: &Value) -> Result<Self::Prepared> {
        (**self).prepare(driver, request)
    }
    fn invoke(&mut self, driver: &Driver, request: Self::Prepared, timeout: Duration) -> Result<Invocation> {
        (**self).invoke(driver, request, timeout)
    }
    fn mutation_status(&mut self, driver: &Driver, terminal: &Terminal, operation: &str, plan: &str) -> Result<MutationStatus> {
        (**self).mutation_status(driver, terminal, operation, plan)
    }
}

/// Mode transitions and evidence which do not belong to the driver process.
pub trait Backend {
    type Install;

    fn enter(
        &mut self,
        operation: Operation,
        binding: &RunBinding,
        ticket: Option<&VerifiedP105Ticket>,
    ) -> Result<Entry>;

    fn approve(&mut self, request: &ApprovalRequest) -> Result<ApprovalDecision>;

    /// Independently reopens the protected ticket named by the terminal.
    fn collect_ticket(
        &mut self,
        terminal: &Terminal,
        reviewed_plan: &PlanBinding,
        binding: &RunBinding,
    ) -> Result<CollectedTicket>;

    /// Reopens the protected ticket for every later recovery or install step.
    fn reopen_ticket(
        &mut self,
        ticket: &TicketBinding,
        plan: &PlanBinding,
        binding: &RunBinding,
    ) -> Result<VerifiedP105Ticket>;

    /// Freezes the exact downstream install request before the journal records
    /// its dispatch. The hash covers the bytes the install receiver consumes.
    fn prepare_install(
        &mut self,
        binding: &RunBinding,
        ticket: &CollectedTicket,
    ) -> Result<PreparedInstall<Self::Install>>;

    fn install(
        &mut self,
        prepared: Self::Install,
        identity: &IdentityBinding,
    ) -> Result<TerminalBinding>;
}

impl<B: Backend + ?Sized> Backend for &mut B {
    type Install = B::Install;
    fn enter(&mut self, op: Operation, binding: &RunBinding, ticket: Option<&VerifiedP105Ticket>) -> Result<Entry> {
        (**self).enter(op, binding, ticket)
    }
    fn approve(&mut self, request: &ApprovalRequest) -> Result<ApprovalDecision> { (**self).approve(request) }
    fn collect_ticket(&mut self, terminal: &Terminal, plan: &PlanBinding, binding: &RunBinding) -> Result<CollectedTicket> {
        (**self).collect_ticket(terminal, plan, binding)
    }
    fn reopen_ticket(&mut self, ticket: &TicketBinding, plan: &PlanBinding, binding: &RunBinding) -> Result<VerifiedP105Ticket> {
        (**self).reopen_ticket(ticket, plan, binding)
    }
    fn prepare_install(&mut self, binding: &RunBinding, ticket: &CollectedTicket) -> Result<PreparedInstall<Self::Install>> {
        (**self).prepare_install(binding, ticket)
    }
    fn install(&mut self, prepared: Self::Install, identity: &IdentityBinding) -> Result<TerminalBinding> {
        (**self).install(prepared, identity)
    }
}

/// Opens a bound journal or creates it once. An existing path always passes
/// through [`Store::open`], including provider and target comparison.
pub fn open_or_create(directory: &Path, binding: RunBinding) -> Result<Store> {
    match fs::symlink_metadata(directory) {
        Ok(_) => Store::open_or_initialize(directory, binding),
        Err(error) if error.kind() == ErrorKind::NotFound => Store::create(directory, binding),
        Err(error) => Err(Error::from(error).context(directory.display())),
    }
}

pub struct Coordinator<'a, B, D> {
    driver: &'a Driver,
    context: RequestContext,
    store: Store,
    backend: B,
    driver_io: D,
}

impl<'a, B: Backend, D: DriverIo> Coordinator<'a, B, D> {
    pub fn new(
        driver: &'a Driver,
        context: RequestContext,
        store: Store,
        backend: B,
        driver_io: D,
    ) -> Result<Self> {
        if context.run_id != store.journal().binding.run_id
            || context.target != store.journal().binding.target
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the coordinator context differs from the durable run binding",
            ));
        }
        validate_driver_binding(driver, &store.journal().binding)?;
        Ok(Self {
            driver,
            context,
            store,
            backend,
            driver_io,
        })
    }

    pub fn journal(&self) -> &journal::Journal {
        self.store.journal()
    }

    pub fn into_parts(self) -> (Store, B, D) {
        (self.store, self.backend, self.driver_io)
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn driver_io_mut(&mut self) -> &mut D {
        &mut self.driver_io
    }

    /// Runs until the journal completes or reaches one explicit external stop.
    pub fn run(&mut self) -> Result<Progress> {
        self.run_inner(true)
    }

    /// Runs the eight resize and verification phases, leaving OrchardInstall
    /// pending for the normal receiver flow and its InstallGuard.
    pub fn run_until_install(&mut self) -> Result<Progress> {
        self.run_inner(false)
    }

    /// Used by the production CLI and software simulations alike. It never
    /// calls Backend::install: only the normal receiver may own phase nine.
    pub fn command_boundary(
        mut self,
        mut needs_action: impl FnMut(&mut B, Operation) -> Result<()>,
    ) -> Result<CommandBoundary> {
        if self.store.journal().outcome == RunOutcome::Completed {
            return self.into_completed_install_guard().map(CommandBoundary::Launch);
        }
        loop {
            match self.run_until_install()? {
                Progress::ReadyForInstall => return Ok(match self.into_install_guard()? {
                    InstallBridge::Ready(guard) => CommandBoundary::Install(guard),
                    InstallBridge::HandoffRequired { operation, route } =>
                        CommandBoundary::Stopped(Progress::HandoffRequired { operation, route }),
                    InstallBridge::InspectionRequired { operation } =>
                        CommandBoundary::Stopped(Progress::InspectionRequired { operation }),
                }),
                Progress::NeedsAction { operation } => needs_action(&mut self.backend, operation)?,
                progress => return Ok(CommandBoundary::Stopped(progress)),
            }
        }
    }

    fn run_inner(&mut self, install_here: bool) -> Result<Progress> {
        loop {
            match self.store.journal().outcome {
                RunOutcome::Completed => return Ok(Progress::Completed),
                RunOutcome::Failed => {
                    return Ok(Progress::Failed {
                        operation: self.current_operation()?,
                    })
                }
                RunOutcome::InspectionRequired => {
                    let operation = self.current_operation()?;
                    if self
                        .store
                        .current()
                        .is_some_and(|phase| phase.entry_inspection.is_some())
                    {
                        return Ok(Progress::InspectionRequired { operation });
                    }
                    if matches!(operation, Operation::IosShrink | Operation::LinuxApply) {
                        match self.resolve_mutation(operation)? {
                            Some(progress) => return Ok(progress),
                            None => continue,
                        }
                    }
                    return Ok(Progress::InspectionRequired { operation });
                }
                RunOutcome::Active => {}
            }

            let operation = self.current_operation()?;
            if operation == Operation::OrchardInstall {
                let phase = self
                    .store
                    .current()
                    .ok_or_else(|| format_error("the active journal has no install phase"))?;
                if !phase.attempts.is_empty() {
                    return Ok(Progress::InspectionRequired { operation });
                }
                if !install_here {
                    return Ok(if phase.state == PhaseState::Pending {
                        Progress::ReadyForInstall
                    } else {
                        Progress::InspectionRequired { operation }
                    });
                }
                match self.orchard_install()? {
                    Some(progress) => return Ok(progress),
                    None => continue,
                }
            }
            match self.driver_operation(operation)? {
                Some(progress) => return Ok(progress),
                None => continue,
            }
        }
    }

    /// Enters the exact install recovery and transfers the locked journal to
    /// the normal installer. Phase nine remains undispatched until the guard
    /// admits the receiver's Plan bytes.
    pub fn into_install_guard(mut self) -> Result<InstallBridge> {
        if self.store.journal().outcome != RunOutcome::Active {
            return Err(Error::new(
                Code::Refused,
                "the resize journal is not awaiting the guarded Orchard install",
            ));
        }
        let phase = self
            .store
            .current()
            .ok_or_else(|| format_error("the active journal has no install phase"))?;
        if phase.operation != Operation::OrchardInstall
            || phase.state != PhaseState::Pending
            || !phase.attempts.is_empty()
        {
            return Err(Error::new(
                Code::Refused,
                "the Orchard install phase is not at its guarded boundary",
            ));
        }

        let ticket = self
            .reopen_ticket()?
            .ok_or_else(|| format_error("the Orchard install has no verified ticket"))?;
        let session = match self.backend.enter(
            Operation::OrchardInstall,
            &self.store.journal().binding,
            Some(&ticket),
        )? {
            Entry::Ready(session) => session,
            Entry::HandoffRequired { route } => {
                return Ok(InstallBridge::HandoffRequired {
                    operation: Operation::OrchardInstall,
                    route,
                })
            }
            Entry::InspectionRequired { receipt_sha256 } => {
                self.store.block_entry(
                    Operation::OrchardInstall,
                    EntryInspectionBinding { receipt_sha256 },
                )?;
                return Ok(InstallBridge::InspectionRequired {
                    operation: Operation::OrchardInstall,
                });
            }
        };
        let binding = self
            .store
            .journal()
            .ticket
            .clone()
            .ok_or_else(|| format_error("the Orchard install has no durable ticket binding"))?;
        let guard = InstallGuard::new(
            self.store,
            CollectedTicket {
                binding,
                verified: ticket,
            },
            session.identity,
        )?;
        Ok(InstallBridge::Ready(guard))
    }

    /// Reopens a durably completed Orchard install for installed-system
    /// qualification. This path reauthenticates the protected ticket and
    /// retains the exact recovery identity from phase nine without entering
    /// recovery or dispatching the install again.
    pub fn into_completed_install_guard(mut self) -> Result<InstallGuard> {
        if self.store.journal().outcome != RunOutcome::Completed {
            return Err(Error::new(
                Code::Refused,
                "the resize journal has no completed Orchard install",
            ));
        }
        let identity = completed_install_identity(self.store.journal())?;
        let ticket = self
            .reopen_ticket()?
            .ok_or_else(|| format_error("the completed Orchard install has no verified ticket"))?;
        let binding = self.store.journal().ticket.clone().ok_or_else(|| {
            format_error("the completed Orchard install has no durable ticket binding")
        })?;
        InstallGuard::new(
            self.store,
            CollectedTicket {
                binding,
                verified: ticket,
            },
            identity,
        )
    }

    fn driver_operation(&mut self, operation: Operation) -> Result<Option<Progress>> {
        let ticket = self.reopen_ticket()?;
        let session =
            match self
                .backend
                .enter(operation, &self.store.journal().binding, ticket.as_ref())?
            {
                Entry::Ready(session) => session,
                Entry::HandoffRequired { route } => {
                    return Ok(Some(Progress::HandoffRequired { operation, route }))
                }
                Entry::InspectionRequired { receipt_sha256 } => {
                    self.store
                        .block_entry(operation, EntryInspectionBinding { receipt_sha256 })?;
                    return Ok(Some(Progress::InspectionRequired { operation }));
                }
            };

        if operation == Operation::LinuxApply
            && self.linux_preflight_identity()? != &session.identity
        {
            return self.repeat_linux_preflight(
                session,
                ticket.as_ref().ok_or_else(|| {
                    format_error("the Linux preflight has no verified recovery ticket")
                })?,
            );
        }

        let intent = self.intent(operation)?;
        let request =
            self.driver_request(operation, &session, ticket.as_ref(), intent.as_deref())?;
        let value = convert::request(&self.context, &request)?;
        let request_sha256 = request_sha256(&value)?;
        let prepared = self.driver_io.prepare(self.driver, &value)?;

        if operation_is_mutation(operation) {
            let plan_id = self.plan_id(operation)?.to_owned();
            let phase = self
                .store
                .current()
                .ok_or_else(|| format_error("the mutation has no current phase"))?;
            match phase.state {
                PhaseState::Approved => {
                    if phase
                        .approval
                        .as_ref()
                        .map(|approval| approval.request_sha256.as_str())
                        != Some(request_sha256.as_str())
                    {
                        return Err(Error::new(
                            Code::DeviceChanged,
                            "the retained mutation approval names another prepared request",
                        ));
                    }
                }
                PhaseState::Pending => {
                    let decision = self.backend.approve(&ApprovalRequest {
                        operation,
                        request_sha256: request_sha256.clone(),
                        plan_id: plan_id.clone(),
                        target_bytes: (operation == Operation::IosShrink)
                            .then_some(IOS_TARGET_BYTES),
                        ticket: self.store.journal().ticket.clone(),
                        request: value,
                    })?;
                    let receipt_sha256 = match decision {
                        ApprovalDecision::Required => {
                            return Ok(Some(Progress::ApprovalRequired {
                                operation,
                                request_sha256,
                                plan_id,
                            }))
                        }
                        ApprovalDecision::Granted { receipt_sha256 } => receipt_sha256,
                    };
                    self.store.approve(
                        operation,
                        ApprovalBinding {
                            request_sha256: request_sha256.clone(),
                            receipt_sha256,
                        },
                    )?;
                }
                _ => return Err(format_error("the mutation is not ready for dispatch")),
            }
        }

        let ledger_key = if operation_is_mutation(operation) {
            Some(journal::mutation_ledger_key(
                &self.store.journal().binding,
                operation,
                self.plan_id(operation)?,
            )?)
        } else {
            None
        };
        self.store.begin(
            operation,
            DispatchBinding {
                request_sha256,
                intent_sha256: intent,
                ledger_key,
                identity: session.identity.clone(),
            },
        )?;
        let invocation = self
            .driver_io
            .invoke(self.driver, prepared, DRIVER_TIMEOUT)?;
        let terminal =
            convert::terminal_binding(operation, &invocation.terminal, session.identity.clone())?;

        if terminal.outcome == TerminalOutcome::Ok {
            match operation {
                Operation::IosPlan => {
                    let plan = convert::plan_binding(&invocation.terminal)?;
                    self.store.bind_plan(plan)?;
                }
                Operation::IosCollectTicket => {
                    let plan = self
                        .store
                        .journal()
                        .plan
                        .as_ref()
                        .ok_or_else(|| format_error("the ticket has no reviewed iOS plan"))?
                        .clone();
                    let collected = self.backend.collect_ticket(
                        &invocation.terminal,
                        &plan,
                        &self.store.journal().binding,
                    )?;
                    validate_collected_ticket(&collected, &plan)?;
                    self.store.bind_ticket(collected.binding)?;
                }
                _ => {}
            }
        }
        let outcome = terminal.outcome;
        self.store.finish(operation, terminal)?;
        Ok(progress_for_terminal(operation, outcome))
    }

    fn repeat_linux_preflight(
        &mut self,
        session: Session,
        ticket: &VerifiedP105Ticket,
    ) -> Result<Option<Progress>> {
        let request = convert::request(
            &self.context,
            &DriverRequest::LinuxPreflight {
                ssh: session.ssh.clone(),
                ticket: ticket.path.clone(),
            },
        )?;
        let request_sha256 = request_sha256(&request)?;
        let prepared = self.driver_io.prepare(self.driver, &request)?;
        self.store.repeat_linux_preflight(DispatchBinding {
            request_sha256,
            intent_sha256: None,
            ledger_key: None,
            identity: session.identity.clone(),
        })?;
        let invocation = self
            .driver_io
            .invoke(self.driver, prepared, DRIVER_TIMEOUT)?;
        let terminal = convert::terminal_binding(
            Operation::LinuxPreflight,
            &invocation.terminal,
            session.identity,
        )?;
        let outcome = terminal.outcome;
        self.store.finish(Operation::LinuxPreflight, terminal)?;
        Ok(progress_for_terminal(Operation::LinuxPreflight, outcome))
    }

    fn resolve_mutation(&mut self, operation: Operation) -> Result<Option<Progress>> {
        let (dispatch_intent, plan_id) = {
            let phase = self
                .store
                .current()
                .ok_or_else(|| format_error("the inspection journal has no current phase"))?;
            let attempt = phase
                .attempts
                .last()
                .ok_or_else(|| format_error("the interrupted mutation has no dispatch"))?;
            (
                attempt
                    .dispatch
                    .intent_sha256
                    .clone()
                    .ok_or_else(|| format_error("the interrupted mutation has no intent"))?,
                self.plan_id(operation)?.to_owned(),
            )
        };
        let ticket = self.reopen_ticket()?;
        let session =
            match self
                .backend
                .enter(operation, &self.store.journal().binding, ticket.as_ref())?
            {
                Entry::Ready(session) => session,
                Entry::HandoffRequired { route } => {
                    return Ok(Some(Progress::HandoffRequired { operation, route }))
                }
                Entry::InspectionRequired { receipt_sha256 } => {
                    self.store.attach_entry_inspection(
                        operation,
                        EntryInspectionBinding { receipt_sha256 },
                    )?;
                    return Ok(Some(Progress::InspectionRequired { operation }));
                }
            };
        let target = match operation {
            Operation::IosShrink => StatusTarget::IosShrink { ssh: session.ssh },
            Operation::LinuxApply => StatusTarget::LinuxApply {
                ssh: session.ssh,
                ticket: ticket
                    .as_ref()
                    .ok_or_else(|| format_error("the Linux status has no verified ticket"))?
                    .path
                    .clone(),
            },
            _ => return Err(format_error("the inspected phase is not a mutation")),
        };
        let request = convert::request(
            &self.context,
            &DriverRequest::Status {
                target,
                plan_id: plan_id.clone(),
                dispatch_intent_sha256: dispatch_intent,
            },
        )?;
        let request_sha256 = request_sha256(&request)?;
        let prepared = self.driver_io.prepare(self.driver, &request)?;
        let invocation = self
            .driver_io
            .invoke(self.driver, prepared, DRIVER_TIMEOUT)?;
        let status = self.driver_io.mutation_status(
            self.driver,
            &invocation.terminal,
            operation.as_str(),
            &plan_id,
        )?;
        let state = status.state;
        self.store.resolve_mutation(
            &status,
            StatusResolutionBinding {
                status_request_sha256: request_sha256,
                status_terminal_receipt_sha256: invocation.terminal.receipt_sha256,
            },
        )?;
        match state {
            MutationState::InspectionRequired => {
                Ok(Some(Progress::InspectionRequired { operation }))
            }
            MutationState::NotStarted | MutationState::Completed => Ok(None),
        }
    }

    fn orchard_install(&mut self) -> Result<Option<Progress>> {
        let ticket = self
            .reopen_ticket()?
            .ok_or_else(|| format_error("the Orchard install has no verified ticket"))?;
        let operation = Operation::OrchardInstall;
        let session =
            match self
                .backend
                .enter(operation, &self.store.journal().binding, Some(&ticket))?
            {
                Entry::Ready(session) => session,
                Entry::HandoffRequired { route } => {
                    return Ok(Some(Progress::HandoffRequired { operation, route }))
                }
                Entry::InspectionRequired { receipt_sha256 } => {
                    self.store
                        .block_entry(operation, EntryInspectionBinding { receipt_sha256 })?;
                    return Ok(Some(Progress::InspectionRequired { operation }));
                }
            };
        let ticket_binding = self
            .store
            .journal()
            .ticket
            .clone()
            .ok_or_else(|| format_error("the Orchard install has no durable ticket binding"))?;
        let collected = CollectedTicket {
            binding: ticket_binding,
            verified: ticket,
        };
        let PreparedInstall {
            plan_sha256,
            layout,
            payload,
        } = self
            .backend
            .prepare_install(&self.store.journal().binding, &collected)?;
        require_sha(&plan_sha256, "Orchard install Plan")?;
        if plan_sha256 != layout.plan_sha256 {
            return Err(Error::new(
                Code::DeviceChanged,
                "the prepared Orchard install differs from its admitted Plan payload",
            ));
        }
        match self.store.journal().install_layout.as_ref() {
            Some(existing) if existing == &layout => {}
            Some(_) => {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the prepared Orchard install differs from its retained layout",
                ))
            }
            None => self.store.bind_install_layout(layout)?,
        }
        self.store.begin(
            operation,
            DispatchBinding {
                request_sha256: plan_sha256,
                intent_sha256: None,
                ledger_key: None,
                identity: session.identity.clone(),
            },
        )?;
        let terminal = self.backend.install(payload, &session.identity)?;
        let outcome = terminal.outcome;
        self.store.finish(operation, terminal)?;
        Ok(progress_for_terminal(operation, outcome))
    }

    fn reopen_ticket(&mut self) -> Result<Option<VerifiedP105Ticket>> {
        let Some(ticket) = self.store.journal().ticket.clone() else {
            return Ok(None);
        };
        let plan = self
            .store
            .journal()
            .plan
            .as_ref()
            .ok_or_else(|| format_error("the bound recovery ticket has no iOS plan"))?
            .clone();
        let verified = self
            .backend
            .reopen_ticket(&ticket, &plan, &self.store.journal().binding)?;
        validate_reopened_ticket(&verified, &ticket, &plan)?;
        Ok(Some(verified))
    }

    fn driver_request(
        &self,
        operation: Operation,
        session: &Session,
        ticket: Option<&VerifiedP105Ticket>,
        intent: Option<&str>,
    ) -> Result<DriverRequest> {
        let ssh = session.ssh.clone();
        let request = match operation {
            Operation::IosPrepare => DriverRequest::IosPrepare { ssh },
            Operation::IosPlan => DriverRequest::IosPlan { ssh },
            Operation::IosShrink => DriverRequest::IosShrink {
                ssh,
                plan_id: self.plan_id(operation)?.into(),
                dispatch_intent_sha256: intent
                    .ok_or_else(|| format_error("the iOS mutation has no dispatch intent"))?
                    .into(),
            },
            Operation::IosCollectTicket => DriverRequest::IosCollectTicket {
                ssh,
                plan_id: self.plan_id(operation)?.into(),
            },
            Operation::NativeProve => DriverRequest::NativeProve {
                ssh,
                ticket: ticket_path(ticket)?,
            },
            Operation::LinuxPreflight => DriverRequest::LinuxPreflight {
                ssh,
                ticket: ticket_path(ticket)?,
            },
            Operation::LinuxApply => DriverRequest::LinuxApply {
                ssh,
                ticket: ticket_path(ticket)?,
                plan_id: self.plan_id(operation)?.into(),
                dispatch_intent_sha256: intent
                    .ok_or_else(|| format_error("the Linux mutation has no dispatch intent"))?
                    .into(),
            },
            Operation::IosVerify => DriverRequest::IosVerify {
                ssh,
                ticket: ticket_path(ticket)?,
            },
            Operation::OrchardInstall => {
                return Err(format_error("the Orchard install is not a driver request"))
            }
        };
        Ok(request)
    }

    fn current_operation(&self) -> Result<Operation> {
        self.store
            .current()
            .map(|phase| phase.operation)
            .ok_or_else(|| format_error("the active journal has no current phase"))
    }

    fn plan_id(&self, operation: Operation) -> Result<&str> {
        match operation {
            Operation::IosShrink | Operation::IosCollectTicket => self
                .store
                .journal()
                .plan
                .as_ref()
                .map(|plan| plan.plan_id.as_str())
                .ok_or_else(|| format_error("the iOS operation has no reviewed plan")),
            Operation::LinuxApply => self
                .store
                .journal()
                .ticket
                .as_ref()
                .map(|ticket| ticket.recovery_plan_id.as_str())
                .ok_or_else(|| format_error("the Linux mutation has no recovery plan")),
            _ => Err(format_error("this operation has no mutation plan")),
        }
    }

    fn intent(&self, operation: Operation) -> Result<Option<String>> {
        if !operation_is_mutation(operation) {
            return Ok(None);
        }
        let phase = self
            .store
            .current()
            .ok_or_else(|| format_error("the mutation has no journal phase"))?;
        let attempt = u64::try_from(phase.attempts.len() + 1)
            .map_err(|_| format_error("the mutation attempt number overflowed"))?;
        let mut hash = Sha256::new();
        for field in [
            "orchard.external-resize-dispatch-intent.v1",
            &self.store.journal().binding.run_id,
            operation.as_str(),
            self.plan_id(operation)?,
            &attempt.to_string(),
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        Ok(Some(hex_digest(&hash.finalize())))
    }

    fn linux_preflight_identity(&self) -> Result<&IdentityBinding> {
        let phase = self
            .store
            .journal()
            .phases
            .iter()
            .find(|phase| phase.operation == Operation::LinuxPreflight)
            .ok_or_else(|| format_error("the journal has no Linux preflight"))?;
        if phase.state != PhaseState::Completed {
            return Err(format_error("the Linux preflight is not complete"));
        }
        phase
            .attempts
            .last()
            .and_then(|attempt| attempt.terminal.as_ref())
            .map(|terminal| &terminal.identity)
            .ok_or_else(|| format_error("the Linux preflight has no terminal identity"))
    }
}

fn completed_install_identity(journal: &journal::Journal) -> Result<IdentityBinding> {
    let phase = journal
        .phases
        .iter()
        .find(|phase| phase.operation == Operation::OrchardInstall)
        .ok_or_else(|| format_error("the completed journal has no Orchard install phase"))?;
    if phase.state != PhaseState::Completed {
        return Err(format_error("the Orchard install phase is not complete"));
    }
    let terminal = phase
        .attempts
        .last()
        .and_then(|attempt| attempt.terminal.as_ref())
        .ok_or_else(|| format_error("the completed Orchard install has no terminal evidence"))?;
    if terminal.outcome != TerminalOutcome::Ok {
        return Err(format_error(
            "the completed Orchard install terminal did not succeed",
        ));
    }
    Ok(terminal.identity.clone())
}

fn ticket_path(ticket: Option<&VerifiedP105Ticket>) -> Result<PathBuf> {
    ticket
        .map(|ticket| ticket.path.clone())
        .ok_or_else(|| format_error("the recovery operation has no verified ticket"))
}

fn validate_driver_binding(driver: &Driver, binding: &RunBinding) -> Result<()> {
    let target = &binding.target;
    let release = &binding.release;
    if driver.protocol != 1
        || driver.target.board != target.board
        || driver.target.hardware_model != target.hardware_model
        || driver.target.product != target.product
        || driver.target.ios_build != target.ios_build
        || driver.target.capacity_bytes != target.capacity_bytes
        || driver.target.data_target_bytes != IOS_TARGET_BYTES
        || driver.index_sha256 != release.index_sha256
        || driver.archive_sha256 != release.archive_sha256
        || driver.manifest_sha256 != release.manifest_sha256
        || driver.source_revision != release.source_revision
        || driver.driver_revision != release.driver_revision
        || driver.orchard_recovery_revision != release.orchard_recovery_revision
        || driver.storage_fence_sha256 != release.storage_fence_sha256
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the resize driver differs from the durable release binding",
        ));
    }
    Ok(())
}

fn validate_collected_ticket(collected: &CollectedTicket, plan: &PlanBinding) -> Result<()> {
    validate_reopened_ticket(&collected.verified, &collected.binding, plan)
}

fn validate_reopened_ticket(
    verified: &VerifiedP105Ticket,
    binding: &TicketBinding,
    plan: &PlanBinding,
) -> Result<()> {
    if !verified.path.is_absolute()
        || verified.ticket_sha256 != binding.ticket_sha256
        || verified.material_sha256 != binding.layout_sha256
        || verified.recovery_plan_id != binding.recovery_plan_id
        || verified.resize_plan_id != binding.resize_plan_id
        || verified.resize_plan_id != plan.plan_id
        || hex_digest(&Sha256::digest(verified.before_header)) != binding.before_header_sha256
        || hex_digest(&Sha256::digest(verified.allocated_header)) != binding.allocated_header_sha256
        || hex_digest(&Sha256::digest(verified.volume_identity)) != binding.volume_identity_sha256
        || verified.linux.number as u32 != binding.linux_number
        || verified.linux.partuuid != binding.linux_partuuid
        || verified.linux.virtual_begin != binding.linux_virtual_begin
        || verified.linux.virtual_end != binding.linux_virtual_end
        || verified.linux.physical_begin != binding.linux_physical_begin
        || verified.linux.bytes != binding.linux_bytes
        || verified.linux.mapped_chunks != binding.mapped_chunks
        || verified.linux.chunk_bytes != binding.chunk_bytes
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the reopened recovery ticket differs from its durable binding",
        ));
    }
    Ok(())
}

fn progress_for_terminal(operation: Operation, outcome: TerminalOutcome) -> Option<Progress> {
    match outcome {
        TerminalOutcome::Ok => None,
        TerminalOutcome::NeedsAction => Some(Progress::NeedsAction { operation }),
        TerminalOutcome::BlockedInspection => Some(Progress::InspectionRequired { operation }),
        TerminalOutcome::Failed if operation_is_mutation(operation) => {
            Some(Progress::InspectionRequired { operation })
        }
        TerminalOutcome::Failed => Some(Progress::Failed { operation }),
    }
}

fn operation_is_mutation(operation: Operation) -> bool {
    matches!(operation, Operation::IosShrink | Operation::LinuxApply)
}

fn request_sha256(value: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(&canonical(value.clone()))
        .map_err(|error| format_error(format!("cannot encode driver request: {error}")))?;
    Ok(hex_digest(&Sha256::digest(bytes)))
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!(
            "the {name} is not a lowercase SHA-256"
        )));
    }
    Ok(())
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut value, "{byte:02x}").expect("writing to a string cannot fail");
    }
    value
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::super::artifact::Target;
    use super::super::journal::{
        ContentReceipt, InstallPartitionBinding, InstallTableBinding, LinuxRouteBinding,
        MemberReceipt, NativeInputsBinding, NativeMaterializationBinding, NativePublicKeyBinding,
        NativeRouteBinding, ProviderBinding, ReleaseBinding, RouteBinding, TargetBinding,
    };
    use super::super::protocol::UpdateProvider;
    use super::super::run_discovery::{self, RunDisposition, RunPurpose};
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const E: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    const F: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

    fn content(url: &str, sha256: &str) -> ContentReceipt {
        ContentReceipt {
            url: url.into(),
            bytes: 1024,
            sha256: sha256.into(),
        }
    }

    fn member(path: &str, mode: u32, sha256: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1024,
            mode,
            sha256: sha256.into(),
        }
    }

    fn binding() -> RunBinding {
        let mut binding = RunBinding {
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0xaaaabbbbccc".into(),
                capacity_bytes: 64_000_000_000,
            },
            board_data: crate::external_resize::journal::test_board_data_binding(),
            release: ReleaseBinding {
                index_sha256: A.into(),
                archive_sha256: B.into(),
                manifest_sha256: C.into(),
                source_revision: "a".repeat(40),
                driver_revision: "b".repeat(40),
                orchard_recovery_revision: "c".repeat(40),
                storage_fence_sha256: A.into(),
            },
            routes: RouteBinding {
                native: NativeRouteBinding {
                    name: "p105-resize-native".into(),
                    provider: ProviderBinding {
                        repository: "example/native-provider".into(),
                        revision: "d".repeat(40),
                        index: content("native-index.json", A),
                        archive: content("native-provider.tar.gz", B),
                        manifest_sha256: C.into(),
                        materializer: member("bin/materialize-native", 0o755, A),
                        recipe: member("recipe/p105-13G36.json", 0o644, B),
                    },
                    launch_contract_sha256: D.into(),
                    materialization: NativeMaterializationBinding {
                        request: member("native/materialize-request.json", 0o600, A),
                        manifest: member("native/materialized/MANIFEST.json", 0o600, B),
                        client_public: NativePublicKeyBinding {
                            algorithm: "ssh-ed25519".into(),
                            bytes: 108,
                            sha256: A.into(),
                            blob_sha256: E.into(),
                            comment: "orchard-p105-client-123456".into(),
                        },
                        host_public: NativePublicKeyBinding {
                            algorithm: "ssh-ed25519".into(),
                            bytes: 106,
                            sha256: B.into(),
                            blob_sha256: C.into(),
                            comment: "orchard-p105-host-123456".into(),
                        },
                    },
                    launcher: member("bin/launch-native", 0o755, A),
                    host_key: MemberReceipt {
                        bytes: 106,
                        ..member("etc/ssh/ssh_host_ed25519_key.pub", 0o644, B)
                    },
                    inputs: NativeInputsBinding {
                        ios_kloader: member("inputs/kloader", 0o755, A),
                        ibss_raw: member("inputs/iBSS.raw", 0o644, B),
                        ibec_raw: MemberReceipt {
                            bytes: 282_624,
                            sha256:
                                "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
                                    .into(),
                            ..member("inputs/iBEC.raw", 0o644, C)
                        },
                        ramdisk: member("inputs/ramdisk.dmg", 0o600, D),
                        devicetree_img3: member("inputs/devicetree.img3", 0o644, A),
                        kernelcache_img3: member("inputs/kernelcache.img3", 0o644, B),
                        recovery_marker: member("inputs/recovery-marker", 0o644, C),
                    },
                    boot_payload_sha256: D.into(),
                },
                linux: LinuxRouteBinding {
                    name: "p105-resize-linux".into(),
                    orchard_repository: "OrchardLinux/orchard".into(),
                    orchard_revision: "c".repeat(40),
                    index: content("orchard-index.toml", A),
                    release: content("orchard-release.toml", B),
                    platform_layer: content("platform-armv7.tar.gz", C),
                    install_tools: content("install-tools.tar.gz", D),
                    m1n1: content("m1n1-armv7.macho", A),
                    m1n1_revision: "e".repeat(40),
                    m1n1_source_key: E.into(),
                    devicetree: member("boot/p105.dtb", 0o644, B),
                    storage_fence: member("install/storage-fence", 0o755, A),
                    authorized_keys: MemberReceipt {
                        path: "install/authorized_keys".into(),
                        bytes: 81,
                        mode: 0o600,
                        sha256: C.into(),
                    },
                    authorized_key_blob_sha256: E.into(),
                    boot_payload_sha256: D.into(),
                },
            },
        };
        binding.routes.native.boot_payload_sha256 =
            journal::native_boot_payload_sha256(&binding).unwrap();
        binding.routes.linux.boot_payload_sha256 =
            journal::linux_boot_payload_sha256(&binding).unwrap();
        binding
    }

    fn driver(binding: &RunBinding) -> Driver {
        Driver {
            root: PathBuf::from("/private/tmp/resize-driver"),
            entrypoint: PathBuf::from("/usr/bin/true"),
            platform: "darwin-arm64".into(),
            protocol: 1,
            index_sha256: binding.release.index_sha256.clone(),
            archive_sha256: binding.release.archive_sha256.clone(),
            manifest_sha256: binding.release.manifest_sha256.clone(),
            source_repository: "example/resize-hfs".into(),
            source_revision: binding.release.source_revision.clone(),
            driver_revision: binding.release.driver_revision.clone(),
            driver_topics: [
                "1".repeat(40),
                "2".repeat(40),
                "3".repeat(40),
                binding.release.driver_revision.clone(),
            ],
            ios_package_sha256: D.into(),
            ios_worker_sha256: E.into(),
            orchard_recovery_revision: binding.release.orchard_recovery_revision.clone(),
            storage_fence_sha256: binding.release.storage_fence_sha256.clone(),
            target: Target {
                board: binding.target.board.clone(),
                hardware_model: binding.target.hardware_model.clone(),
                product: binding.target.product.clone(),
                ios_build: binding.target.ios_build.clone(),
                capacity_bytes: binding.target.capacity_bytes,
                data_target_bytes: IOS_TARGET_BYTES,
            },
        }
    }

    fn ticket(root: &Path) -> CollectedTicket {
        let before_header = [0; orchard_formats::lwvm::HEADER_BYTES];
        let allocated_header = [0; orchard_formats::lwvm::HEADER_BYTES];
        let volume_identity = [0; 12];
        let begin = 45_665_857_536;
        let partuuid = "11111111-2222-3333-4444-555555555555";
        let binding = TicketBinding {
            ticket_sha256: A.into(),
            layout_sha256: B.into(),
            resize_plan_id: B.into(),
            recovery_plan_id: E.into(),
            before_header_sha256: hex_digest(&Sha256::digest(before_header)),
            allocated_header_sha256: hex_digest(&Sha256::digest(allocated_header)),
            volume_identity_sha256: hex_digest(&Sha256::digest(volume_identity)),
            layout_class: "p105-allocated".into(),
            space: "linux".into(),
            created_linux: true,
            replace_following: false,
            linux_number: 3,
            linux_partuuid: partuuid.into(),
            linux_virtual_begin: begin,
            linux_virtual_end: begin + 17_752_043_520,
            linux_physical_begin: 45_768_245_248,
            chunk_bytes: 64 << 20,
            linux_bytes: 17_752_043_520,
            mapped_chunks: 265,
        };
        CollectedTicket {
            binding: binding.clone(),
            verified: VerifiedP105Ticket {
                path: root.join(E).join("ResizeHFS-Recovery.json"),
                ticket_sha256: binding.ticket_sha256,
                material_sha256: binding.layout_sha256,
                recovery_plan_id: binding.recovery_plan_id,
                resize_plan_id: B.into(),
                before_header,
                allocated_header,
                volume_identity,
                linux: convert::LinuxGeometry {
                    number: 3,
                    partuuid: partuuid.into(),
                    virtual_begin: begin,
                    virtual_end: begin + 17_752_043_520,
                    physical_begin: 45_768_245_248,
                    bytes: 17_752_043_520,
                    chunk_bytes: 64 << 20,
                    mapped_chunks: 265,
                },
            },
        }
    }

    fn install_layout(ticket: &TicketBinding) -> InstallLayoutBinding {
        let root_bytes = 17_215_172_608;
        let boot_bytes = 536_870_912;
        let root_virtual_end = ticket.linux_virtual_begin + root_bytes;
        let boot_physical_begin = ticket.linux_physical_begin
            + root_bytes.div_ceil(ticket.chunk_bytes) * ticket.chunk_bytes;
        InstallLayoutBinding {
            installed_evidence: "p105-autonomous-v1".into(),
            plan_sha256: A.into(),
            entry_id: "omarchy-a".into(),
            image_sha256: B.into(),
            layer_sha256: C.into(),
            hfs_plan_id: ticket.resize_plan_id.clone(),
            recovery_plan_id: ticket.recovery_plan_id.clone(),
            ticket_sha256: ticket.ticket_sha256.clone(),
            ticket_layout_sha256: ticket.layout_sha256.clone(),
            before_header_sha256: ticket.before_header_sha256.clone(),
            allocated_header_sha256: ticket.allocated_header_sha256.clone(),
            volume_identity_sha256: ticket.volume_identity_sha256.clone(),
            root_split: true,
            table: InstallTableBinding {
                path: "/dev/applesftl0".into(),
                kind: "lwvm".into(),
                sector_bytes: 4096,
                media_bytes: 64_000_000_000,
                chunk_bytes: ticket.chunk_bytes,
                inspected_header_sha256: ticket.allocated_header_sha256.clone(),
                planned_header_sha256: C.into(),
                inspected_entries: 3,
                planned_entries: 4,
            },
            root: InstallPartitionBinding {
                number: 3,
                name: "Linux".into(),
                kind: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
                partuuid: ticket.linux_partuuid.clone(),
                virtual_begin: ticket.linux_virtual_begin,
                virtual_end: root_virtual_end,
                physical_begin: ticket.linux_physical_begin,
                bytes: root_bytes,
                start_blocks: ticket.linux_physical_begin / 4096,
                blocks: root_bytes / 4096,
                attributes: 0,
                create: false,
                filesystem: "ext4".into(),
                filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
                label: "omarchy-a".into(),
            },
            boot: InstallPartitionBinding {
                number: 4,
                name: "Boot".into(),
                kind: "bc13c2ff-59e6-4262-a352-b275fd6f7172".into(),
                partuuid: "33333333-3333-4333-8333-333333333333".into(),
                virtual_begin: root_virtual_end,
                virtual_end: ticket.linux_virtual_end,
                physical_begin: boot_physical_begin,
                bytes: boot_bytes,
                start_blocks: boot_physical_begin / 4096,
                blocks: boot_bytes / 4096,
                attributes: 0,
                create: true,
                filesystem: "vfat".into(),
                filesystem_uuid: "A1B2C3D4".into(),
                label: String::new(),
            },
        }
    }

    #[derive(Debug)]
    struct FakeBackend {
        collected: CollectedTicket,
        approve: bool,
        corrupt_reopen: bool,
        handoff_once: Option<Operation>,
        inspection_once: Option<Operation>,
        linux_apply_boot: Option<String>,
        install_plan_sha256: String,
        install_layout_sha256: String,
        tamper_install_ticket: bool,
        interrupt_install_once: bool,
        installs: usize,
        entered: Vec<Operation>,
    }

    impl FakeBackend {
        fn new(root: &Path) -> Self {
            Self {
                collected: ticket(root),
                approve: true,
                corrupt_reopen: false,
                handoff_once: None,
                inspection_once: None,
                linux_apply_boot: None,
                install_plan_sha256: A.into(),
                install_layout_sha256: A.into(),
                tamper_install_ticket: false,
                interrupt_install_once: false,
                installs: 0,
                entered: Vec::new(),
            }
        }

        fn identity(&self, operation: Operation) -> IdentityBinding {
            let boot_sha256 = match operation {
                Operation::NativeProve => Some(A.into()),
                Operation::LinuxPreflight => Some(D.into()),
                Operation::LinuxApply => {
                    Some(self.linux_apply_boot.clone().unwrap_or_else(|| D.into()))
                }
                Operation::OrchardInstall => Some(D.into()),
                _ => None,
            };
            IdentityBinding {
                boot_sha256,
                session_sha256: if matches!(
                    operation,
                    Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall
                ) {
                    E.into()
                } else {
                    B.into()
                },
            }
        }
    }

    impl Backend for FakeBackend {
        type Install = ();

        fn enter(
            &mut self,
            operation: Operation,
            _binding: &RunBinding,
            _ticket: Option<&VerifiedP105Ticket>,
        ) -> Result<Entry> {
            self.entered.push(operation);
            if self.inspection_once == Some(operation) {
                self.inspection_once = None;
                return Ok(Entry::InspectionRequired {
                    receipt_sha256: E.into(),
                });
            }
            if self.handoff_once == Some(operation) {
                self.handoff_once = None;
                return Ok(Entry::HandoffRequired {
                    route: match operation {
                        Operation::NativeProve => "p105-resize-native",
                        Operation::LinuxPreflight
                        | Operation::LinuxApply
                        | Operation::OrchardInstall => "p105-resize-linux",
                        _ => "ios",
                    }
                    .into(),
                });
            }
            let environment = match operation {
                Operation::NativeProve => "native",
                Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall => {
                    "linux"
                }
                _ => "ios",
            };
            Ok(Entry::Ready(Session {
                ssh: Ssh {
                    alias: format!("p105-{environment}"),
                    config: PathBuf::from(format!("/private/tmp/p105-{environment}-ssh")),
                },
                identity: self.identity(operation),
            }))
        }

        fn approve(&mut self, _request: &ApprovalRequest) -> Result<ApprovalDecision> {
            Ok(if self.approve {
                ApprovalDecision::Granted {
                    receipt_sha256: D.into(),
                }
            } else {
                ApprovalDecision::Required
            })
        }

        fn collect_ticket(
            &mut self,
            _terminal: &Terminal,
            _reviewed_plan: &PlanBinding,
            _binding: &RunBinding,
        ) -> Result<CollectedTicket> {
            Ok(self.collected.clone())
        }

        fn reopen_ticket(
            &mut self,
            _ticket: &TicketBinding,
            _plan: &PlanBinding,
            _binding: &RunBinding,
        ) -> Result<VerifiedP105Ticket> {
            let mut ticket = self.collected.verified.clone();
            if self.corrupt_reopen {
                ticket.material_sha256 = C.into();
            }
            Ok(ticket)
        }

        fn prepare_install(
            &mut self,
            _binding: &RunBinding,
            ticket: &CollectedTicket,
        ) -> Result<PreparedInstall<Self::Install>> {
            let mut layout = install_layout(&ticket.binding);
            layout.plan_sha256 = self.install_layout_sha256.clone();
            if self.tamper_install_ticket {
                layout.ticket_sha256 = B.into();
            }
            Ok(PreparedInstall {
                plan_sha256: self.install_plan_sha256.clone(),
                layout,
                payload: (),
            })
        }

        fn install(
            &mut self,
            _prepared: Self::Install,
            identity: &IdentityBinding,
        ) -> Result<TerminalBinding> {
            self.installs += 1;
            if self.interrupt_install_once {
                self.interrupt_install_once = false;
                return Err(format_error("simulated interrupted Orchard install"));
            }
            Ok(TerminalBinding {
                installed_entry: Some("omarchy-a-11111111-6.12.0-orchard".into()),
                receipt_sha256: C.into(),
                outcome: TerminalOutcome::Ok,
                identity: identity.clone(),
                mutation: None,
            })
        }
    }

    #[derive(Debug)]
    struct FakeDriver {
        binding: RunBinding,
        invoked: Vec<String>,
        interrupt_once: Option<String>,
        status_state: MutationState,
    }

    impl FakeDriver {
        fn new(binding: RunBinding) -> Self {
            Self {
                binding,
                invoked: Vec::new(),
                interrupt_once: None,
                status_state: MutationState::Completed,
            }
        }

        fn terminal(&self, request: &Value) -> Terminal {
            let operation = request["operation"].as_str().unwrap();
            if operation == "ios-plan" {
                return plan_terminal(&self.binding);
            }
            let mutation = matches!(operation, "ios-shrink" | "linux-apply");
            let plan_id = request
                .get("plan_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let intent = request
                .get("dispatch_intent_sha256")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let ledger_key = if mutation {
                Some(
                    journal::mutation_ledger_key(
                        &self.binding,
                        if operation == "ios-shrink" {
                            Operation::IosShrink
                        } else {
                            Operation::LinuxApply
                        },
                        plan_id.as_deref().unwrap(),
                    )
                    .unwrap(),
                )
            } else {
                None
            };
            let (status, needs_action) = match operation {
                "ios-shrink" => ("needs-action", Some("collect-ticket".into())),
                "status" if self.status_state == MutationState::InspectionRequired => {
                    ("blocked-inspection", Some("inspect-media".into()))
                }
                _ => ("ok", None),
            };
            Terminal {
                run_id: self.binding.run_id.clone(),
                operation: operation.into(),
                status: status.into(),
                target: json!({}),
                plan_id,
                ticket_sha256: None,
                ssh_config_sha256: Some(A.into()),
                observed_identity: Some(json!({"qualified": true})),
                intent_receipt_sha256: mutation.then(|| B.into()),
                dispatch_intent_sha256: intent,
                ledger_key,
                mutation_count: u32::from(mutation),
                dispatch_state: if mutation { "reported" } else { "not-started" }.into(),
                needs_action,
                result: None,
                message: None,
                receipt_sha256: C.into(),
            }
        }
    }

    impl DriverIo for FakeDriver {
        type Prepared = Value;

        fn prepare(&mut self, _driver: &Driver, request: &Value) -> Result<Self::Prepared> {
            Ok(request.clone())
        }

        fn invoke(
            &mut self,
            _driver: &Driver,
            prepared: Self::Prepared,
            _timeout: Duration,
        ) -> Result<Invocation> {
            let operation = prepared["operation"].as_str().unwrap().to_owned();
            self.invoked.push(operation.clone());
            if self.interrupt_once.as_deref() == Some(operation.as_str()) {
                self.interrupt_once = None;
                return Err(Error::new(Code::Io, "simulated coordinator interruption"));
            }
            Ok(Invocation {
                terminal: self.terminal(&prepared),
                diagnostics: String::new(),
            })
        }

        fn mutation_status(
            &mut self,
            _driver: &Driver,
            terminal: &Terminal,
            operation: &str,
            plan_id: &str,
        ) -> Result<MutationStatus> {
            let operation_kind = if operation == "ios-shrink" {
                Operation::IosShrink
            } else {
                Operation::LinuxApply
            };
            let completed = self.status_state == MutationState::Completed;
            let definitive = self.status_state != MutationState::InspectionRequired;
            Ok(MutationStatus {
                operation: operation.into(),
                plan_id: plan_id.into(),
                dispatch_intent_sha256: terminal
                    .dispatch_intent_sha256
                    .clone()
                    .expect("status request carries intent"),
                mutation_count: u32::from(self.status_state != MutationState::NotStarted),
                state: self.status_state,
                observation_sha256: A.into(),
                intent_receipt_sha256: completed.then(|| B.into()),
                terminal_receipt_sha256: completed.then(|| C.into()),
                local_intent_sha256: None,
                ledger_key: journal::mutation_ledger_key(&self.binding, operation_kind, plan_id)?,
                issues: Vec::new(),
                orchard_recovery_revision: (operation_kind == Operation::LinuxApply)
                    .then(|| self.binding.release.orchard_recovery_revision.clone()),
                storage_fence_sha256: (operation_kind == Operation::LinuxApply)
                    .then(|| self.binding.release.storage_fence_sha256.clone()),
                update_request_sha256: (operation_kind == Operation::LinuxApply && definitive)
                    .then(|| A.into()),
                update_capabilities_sha256: (operation_kind == Operation::LinuxApply && definitive)
                    .then(|| B.into()),
                update_provider: (operation_kind == Operation::LinuxApply && definitive).then(
                    || UpdateProvider {
                        name: "applesftl0".into(),
                        dev: "8:0".into(),
                    },
                ),
                receipt_sha256: C.into(),
            })
        }
    }

    fn plan_terminal(binding: &RunBinding) -> Terminal {
        Terminal {
            run_id: binding.run_id.clone(),
            operation: "ios-plan".into(),
            status: "ok".into(),
            target: json!({}),
            plan_id: Some(B.into()),
            ticket_sha256: None,
            ssh_config_sha256: Some(A.into()),
            observed_identity: Some(json!({"qualified": true})),
            intent_receipt_sha256: None,
            dispatch_intent_sha256: None,
            ledger_key: None,
            mutation_count: 0,
            dispatch_state: "not-started".into(),
            needs_action: None,
            result: Some(json!({
                "inspection": {
                    "schemaVersion": 1,
                    "scope": "mounted_geometry",
                    "productType": "iPad2,5",
                    "buildVersion": "13G36",
                    "system": {
                        "bsdName": "disk0s1s1",
                        "filesystemType": "hfs",
                        "blockBytes": 4096,
                        "filesystemBytes": 2u64 << 30,
                        "filesystemFreeBytes": 1u64 << 30,
                        "filesystemAvailableBytes": 1u64 << 30,
                        "providerBytes": 2u64 << 30,
                    },
                    "data": {
                        "bsdName": "disk0s1s2",
                        "filesystemType": "hfs",
                        "blockBytes": 4096,
                        "filesystemBytes": 60_701_716_480u64,
                        "filesystemFreeBytes": 15u64 << 30,
                        "filesystemAvailableBytes": 10u64 << 30,
                        "providerBytes": 60_701_716_480u64,
                    },
                },
                "plan": {
                    "schemaVersion": 1,
                    "protocol": 2,
                    "planID": B,
                    "layoutID": C,
                    "filesystemBytes": 60_701_716_480u64,
                    "targetBytes": IOS_TARGET_BYTES,
                    "providerBytes": 60_701_716_480u64,
                    "minimumTargetBytes": 30u64 << 30,
                    "filesystemAvailableBytes": 10u64 << 30,
                    "applyAvailable": true,
                    "reason": "",
                },
                "planID": B,
                "ticketPolicy": {"space": "linux", "replace_following": false},
            })),
            message: None,
            receipt_sha256: A.into(),
        }
    }

    fn setup<'a>(
        temporary: &'a tempfile::TempDir,
        binding: &RunBinding,
        driver: &'a Driver,
        backend: FakeBackend,
        driver_io: FakeDriver,
    ) -> Coordinator<'a, FakeBackend, FakeDriver> {
        let directory = temporary.path().join("run");
        let store = open_or_create(&directory, binding.clone()).unwrap();
        let context = RequestContext {
            run_id: binding.run_id.clone(),
            target: binding.target.clone(),
            records_directory: temporary.path().join("records"),
        };
        Coordinator::new(driver, context, store, backend, driver_io).unwrap()
    }

    #[test]
    fn command_boundary_transfers_one_guard_without_using_backend_install() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        let mut io = FakeDriver::new(binding.clone());
        let guard = match command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| panic!("the simulation needs no physical prompt")).unwrap()
        {
            CommandBoundary::Install(guard) => guard,
            _ => panic!("expected the guarded install boundary"),
        };
        assert_eq!(backend.installs, 0);
        assert_eq!(backend.entered, journal::OPERATIONS);
        assert_eq!(io.invoked.len(), 8);
        assert!(!guard.completed().unwrap());
        assert!(guard.journal().unwrap().phases[8].attempts.is_empty());
        drop(guard);

        let count = io.invoked.len();
        let guard = match command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| unreachable!()).unwrap()
        {
            CommandBoundary::Install(guard) => guard,
            _ => panic!("reopen must retain the exact boundary"),
        };
        assert_eq!(io.invoked.len(), count);
        assert_eq!(backend.installs, 0);
        assert_eq!(guard.journal().unwrap().phases[8].state, PhaseState::Pending);
    }

    #[test]
    fn command_boundary_does_not_dispatch_after_approval_is_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.approve = false;
        let mut io = FakeDriver::new(binding.clone());
        let boundary = command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| unreachable!()).unwrap();
        assert!(matches!(boundary, CommandBoundary::Stopped(Progress::ApprovalRequired { operation: Operation::IosShrink, .. })));
        assert_eq!(io.invoked, ["ios-prepare", "ios-plan"]);
        assert_eq!(backend.installs, 0);
    }

    #[test]
    fn command_boundary_resolves_an_interrupted_mutation_without_redispatch() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        let mut io = FakeDriver::new(binding.clone());
        io.interrupt_once = Some("ios-shrink".into());
        assert!(command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| unreachable!()).is_err());
        assert_eq!(io.invoked.iter().filter(|s| s.as_str() == "ios-shrink").count(), 1);
        let guard = match command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| unreachable!()).unwrap()
        {
            CommandBoundary::Install(guard) => guard,
            _ => panic!("authenticated completed status must advance to the receiver"),
        };
        assert_eq!(io.invoked.iter().filter(|s| s.as_str() == "ios-shrink").count(), 1);
        assert_eq!(io.invoked.iter().filter(|s| s.as_str() == "status").count(), 1);
        assert!(guard.journal().unwrap().phases[2].attempts[0].status.is_some());
        assert_eq!(backend.installs, 0);
    }

    #[test]
    fn command_boundary_reopens_a_completed_install_for_launch_only() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        let mut io = FakeDriver::new(binding.clone());
        let mut coordinator = command_setup(&temporary, &binding, &driver, &mut backend, &mut io);
        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
        drop(coordinator);
        let count = io.invoked.len();
        let installs = backend.installs;
        let entries = backend.entered.len();
        let guard = match command_setup(&temporary, &binding, &driver, &mut backend, &mut io)
            .command_boundary(|_, _| unreachable!()).unwrap()
        {
            CommandBoundary::Launch(guard) => guard,
            _ => panic!("completed installation must resume launch"),
        };
        assert!(guard.completed().unwrap());
        assert_eq!(io.invoked.len(), count);
        assert_eq!(backend.installs, installs);
        assert_eq!(backend.entered.len(), entries);
    }

    fn command_setup<'a>(
        temporary: &tempfile::TempDir, binding: &RunBinding, driver: &'a Driver,
        backend: &'a mut FakeBackend, io: &'a mut FakeDriver,
    ) -> Coordinator<'a, &'a mut FakeBackend, &'a mut FakeDriver> {
        let store = open_or_create(&temporary.path().join("run"), binding.clone()).unwrap();
        let context = RequestContext { run_id: binding.run_id.clone(), target: binding.target.clone(),
            records_directory: temporary.path().join("records") };
        Coordinator::new(driver, context, store, backend, io).unwrap()
    }

    #[test]
    fn simulated_clean_run_completes_all_nine_operations() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
        assert_eq!(coordinator.journal().outcome, RunOutcome::Completed);
        assert!(coordinator
            .journal()
            .phases
            .iter()
            .all(|phase| phase.state == PhaseState::Completed));
        let layout = coordinator.journal().install_layout.as_ref().unwrap();
        assert_eq!(layout.plan_sha256, A);
        assert_eq!(
            coordinator.journal().phases[8].attempts[0]
                .dispatch
                .request_sha256,
            layout.plan_sha256
        );
        let (_, backend, driver_io) = coordinator.into_parts();
        assert_eq!(backend.entered, journal::OPERATIONS);
        assert_eq!(
            driver_io.invoked,
            [
                "ios-prepare",
                "ios-plan",
                "ios-shrink",
                "ios-collect-ticket",
                "native-prove",
                "linux-preflight",
                "linux-apply",
                "ios-verify",
            ]
        );
    }

    #[test]
    fn completed_install_reopens_for_qualification_without_replay() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
        let guard = coordinator.into_completed_install_guard().unwrap();
        assert!(guard.completed().unwrap());
        assert_eq!(guard.journal().unwrap().outcome, RunOutcome::Completed);
    }

    #[test]
    fn completed_install_guard_refuses_an_active_install_boundary() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert_eq!(
            coordinator.into_completed_install_guard().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn run_until_install_completes_eight_operations_and_stops() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert_eq!(coordinator.journal().outcome, RunOutcome::Active);
        assert!(coordinator.journal().phases[..8]
            .iter()
            .all(|phase| phase.state == PhaseState::Completed));
        let install = &coordinator.journal().phases[8];
        assert_eq!(install.operation, Operation::OrchardInstall);
        assert_eq!(install.state, PhaseState::Pending);
        assert!(install.attempts.is_empty());
        assert!(coordinator.journal().install_layout.is_none());

        let (_, backend, driver_io) = coordinator.into_parts();
        assert_eq!(backend.entered.as_slice(), &journal::OPERATIONS[..8]);
        assert_eq!(
            driver_io.invoked,
            [
                "ios-prepare",
                "ios-plan",
                "ios-shrink",
                "ios-collect-ticket",
                "native-prove",
                "linux-preflight",
                "linux-apply",
                "ios-verify",
            ]
        );
    }

    #[test]
    fn install_bridge_enters_recovery_and_returns_the_pending_guard() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        let guard = match coordinator.into_install_guard().unwrap() {
            InstallBridge::Ready(guard) => guard,
            InstallBridge::HandoffRequired { route, .. } => {
                panic!("unexpected install handoff through {route}")
            }
            InstallBridge::InspectionRequired { .. } => {
                panic!("unexpected uncertain install entry")
            }
        };
        assert!(!guard.completed().unwrap());
        let journal = guard.journal().unwrap();
        assert!(journal.plan.is_some());
        assert!(journal.ticket.is_some());
        assert!(journal.install_layout.is_none());
        assert_eq!(journal.outcome, RunOutcome::Active);
        assert_eq!(journal.phases[8].state, PhaseState::Pending);
        assert!(journal.phases[8].attempts.is_empty());
    }

    #[test]
    fn reopening_the_install_boundary_does_not_repeat_resize_work() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        let (store, backend, driver_io) = coordinator.into_parts();
        drop(store);

        let mut reopened = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(
            reopened.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert_eq!(reopened.backend.entered.as_slice(), &journal::OPERATIONS[..8]);
        assert_eq!(reopened.driver_io.invoked.len(), 8);
        assert!(reopened.journal().phases[8].attempts.is_empty());
        assert!(matches!(
            reopened.into_install_guard().unwrap(),
            InstallBridge::Ready(_)
        ));
    }

    #[test]
    fn install_recovery_handoff_is_a_durable_pending_stop() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.handoff_once = Some(Operation::OrchardInstall);
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert!(matches!(
            coordinator.into_install_guard().unwrap(),
            InstallBridge::HandoffRequired {
                operation: Operation::OrchardInstall,
                ref route,
            } if route == "p105-resize-linux"
        ));

        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::Active);
        assert_eq!(store.journal().phases[8].state, PhaseState::Pending);
        assert!(store.journal().phases[8].attempts.is_empty());
        drop(store);

        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut reopened = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(
            reopened.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert!(matches!(
            reopened.into_install_guard().unwrap(),
            InstallBridge::Ready(_)
        ));
    }

    #[test]
    fn uncertain_install_entry_is_durable_before_guard_transfer() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.inspection_once = Some(Operation::OrchardInstall);
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert!(matches!(
            coordinator.into_install_guard().unwrap(),
            InstallBridge::InspectionRequired {
                operation: Operation::OrchardInstall,
            }
        ));

        let reopened = Store::open(&temporary.path().join("run"), &binding).unwrap();
        assert_eq!(reopened.journal().outcome, RunOutcome::InspectionRequired);
        let phase = reopened.current().unwrap();
        assert_eq!(phase.operation, Operation::OrchardInstall);
        assert!(phase.entry_inspection.is_some());
        assert!(phase.attempts.is_empty());
    }

    #[test]
    fn persistence_failure_before_verify_dispatch_reopens_safely() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.handoff_once = Some(Operation::IosVerify);
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert_eq!(
            coordinator.run_until_install().unwrap(),
            Progress::HandoffRequired {
                operation: Operation::IosVerify,
                route: "ios".into(),
            }
        );
        coordinator.store.fail_next_persist_for_test();
        let error = coordinator.run_until_install().unwrap_err();
        assert_eq!(error.code, Code::Io);
        let (store, backend, driver_io) = coordinator.into_parts();
        drop(store);

        let mut reopened = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(reopened.journal().phases[7].state, PhaseState::Pending);
        assert!(reopened.journal().phases[7].attempts.is_empty());
        assert_eq!(
            reopened.run_until_install().unwrap(),
            Progress::ReadyForInstall
        );
        assert_eq!(
            reopened
                .driver_io
                .invoked
                .iter()
                .filter(|operation| operation.as_str() == "ios-verify")
                .count(),
            1
        );
        assert!(reopened.journal().phases[8].attempts.is_empty());
    }

    #[test]
    fn reopened_incomplete_phase_nine_requires_inspection_without_redispatch() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.interrupt_install_once = true;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        assert!(coordinator.run().is_err());
        assert_eq!(coordinator.journal().phases[8].state, PhaseState::Running);
        assert_eq!(coordinator.journal().phases[8].attempts.len(), 1);
        let (store, backend, driver_io) = coordinator.into_parts();
        drop(store);

        let mut reopened = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(reopened.journal().phases[8].state, PhaseState::Pending);
        assert_eq!(reopened.journal().phases[8].attempts.len(), 1);
        assert_eq!(
            reopened.run_until_install().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::OrchardInstall,
            }
        );
        assert_eq!(reopened.backend.entered.len(), 9);
        assert_eq!(reopened.driver_io.invoked.len(), 8);
        let error = reopened.into_install_guard().unwrap_err();
        assert_eq!(error.code, Code::Refused);
    }

    #[test]
    fn orchard_install_rejects_plan_digest_and_ticket_layout_swaps() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.install_plan_sha256 = B.into();
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        let error = coordinator.run().unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(coordinator.journal().install_layout.is_none());
        assert!(coordinator.journal().phases[8].attempts.is_empty());

        let other = tempfile::tempdir().unwrap();
        let mut backend = FakeBackend::new(&other.path().join("records"));
        backend.tamper_install_ticket = true;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&other, &binding, &driver, backend, driver_io);
        let error = coordinator.run().unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(coordinator.journal().install_layout.is_none());
        assert!(coordinator.journal().phases[8].attempts.is_empty());
    }

    #[test]
    fn interrupted_orchard_install_never_redispatches() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.interrupt_install_once = true;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert!(coordinator.run().is_err());
        assert_eq!(coordinator.journal().phases[8].state, PhaseState::Running);
        assert_eq!(coordinator.journal().phases[8].attempts.len(), 1);
        assert_eq!(
            coordinator
                .journal()
                .install_layout
                .as_ref()
                .unwrap()
                .plan_sha256,
            A
        );
        let (store, backend, driver_io) = coordinator.into_parts();
        drop(store);

        let mut resumed = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(resumed.journal().phases[8].state, PhaseState::Pending);
        assert_eq!(resumed.journal().phases[8].attempts.len(), 1);
        assert_eq!(
            resumed.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::OrchardInstall,
            }
        );
        assert_eq!(resumed.journal().phases[8].attempts.len(), 1);
        assert_eq!(resumed.backend.entered.len(), 9);
    }

    #[test]
    fn approval_stops_before_mutation_dispatch() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.approve = false;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);

        let progress = coordinator.run().unwrap();
        assert!(matches!(
            progress,
            Progress::ApprovalRequired {
                operation: Operation::IosShrink,
                ..
            }
        ));
        let phase = coordinator.journal().phases.get(2).unwrap();
        assert_eq!(phase.state, PhaseState::Pending);
        assert!(phase.approval.is_none());
        assert!(phase.attempts.is_empty());

        coordinator.backend_mut().approve = true;
        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
    }

    #[test]
    fn durable_approval_resumes_without_a_second_prompt() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.approve = false;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        let request_sha256 = match coordinator.run().unwrap() {
            Progress::ApprovalRequired {
                operation: Operation::IosShrink,
                request_sha256,
                ..
            } => request_sha256,
            progress => panic!("unexpected progress: {progress:?}"),
        };
        let (mut store, backend, driver_io) = coordinator.into_parts();
        store
            .approve(
                Operation::IosShrink,
                ApprovalBinding {
                    request_sha256,
                    receipt_sha256: D.into(),
                },
            )
            .unwrap();
        drop(store);

        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        let context = RequestContext {
            run_id: binding.run_id.clone(),
            target: binding.target.clone(),
            records_directory: temporary.path().join("records"),
        };
        let mut resumed = Coordinator::new(&driver, context, store, backend, driver_io).unwrap();
        assert!(matches!(
            resumed.run().unwrap(),
            Progress::ApprovalRequired {
                operation: Operation::LinuxApply,
                ..
            }
        ));
        assert_eq!(resumed.journal().phases[2].state, PhaseState::Completed);
        resumed.backend_mut().approve = true;
        assert_eq!(resumed.run().unwrap(), Progress::Completed);
    }

    #[test]
    fn interrupted_mutation_resolves_from_authenticated_status() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let mut driver_io = FakeDriver::new(binding.clone());
        driver_io.interrupt_once = Some("ios-shrink".into());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert!(coordinator.run().is_err());
        let (store, backend, mut driver_io) = coordinator.into_parts();
        drop(store);

        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
        driver_io.status_state = MutationState::Completed;
        let context = RequestContext {
            run_id: binding.run_id.clone(),
            target: binding.target.clone(),
            records_directory: temporary.path().join("records"),
        };
        let mut resumed = Coordinator::new(&driver, context, store, backend, driver_io).unwrap();
        assert_eq!(resumed.run().unwrap(), Progress::Completed);
        assert_eq!(
            resumed.journal().phases[2].attempts[0]
                .status
                .as_ref()
                .unwrap()
                .state,
            journal::RecordedMutationState::Completed
        );
    }

    #[test]
    fn uncertain_status_entry_stays_blocked_across_retry_and_reopen() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let mut driver_io = FakeDriver::new(binding.clone());
        driver_io.interrupt_once = Some("ios-shrink".into());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert!(coordinator.run().is_err());
        let (store, mut backend, mut driver_io) = coordinator.into_parts();
        drop(store);

        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        backend.inspection_once = Some(Operation::IosShrink);
        driver_io.status_state = MutationState::NotStarted;
        let context = RequestContext {
            run_id: binding.run_id.clone(),
            target: binding.target.clone(),
            records_directory: temporary.path().join("records"),
        };
        let mut resumed = Coordinator::new(&driver, context, store, backend, driver_io).unwrap();
        assert_eq!(
            resumed.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::IosShrink,
            }
        );
        let entered = resumed.backend_mut().entered.len();
        assert_eq!(
            resumed.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::IosShrink,
            }
        );
        assert_eq!(resumed.backend_mut().entered.len(), entered);
        let (store, _, _) = resumed.into_parts();
        drop(store);

        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        assert!(store.current().unwrap().entry_inspection.is_some());
    }

    #[test]
    fn not_started_status_requires_a_new_approval_and_intent() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let mut driver_io = FakeDriver::new(binding.clone());
        driver_io.interrupt_once = Some("ios-shrink".into());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert!(coordinator.run().is_err());
        let (store, backend, mut driver_io) = coordinator.into_parts();
        drop(store);
        let store = Store::open(&temporary.path().join("run"), &binding).unwrap();
        driver_io.status_state = MutationState::NotStarted;
        let context = RequestContext {
            run_id: binding.run_id.clone(),
            target: binding.target.clone(),
            records_directory: temporary.path().join("records"),
        };
        let mut resumed = Coordinator::new(&driver, context, store, backend, driver_io).unwrap();
        assert_eq!(resumed.run().unwrap(), Progress::Completed);
        let attempts = &resumed.journal().phases[2].attempts;
        assert_eq!(attempts.len(), 2);
        assert_ne!(
            attempts[0].dispatch.intent_sha256,
            attempts[1].dispatch.intent_sha256
        );
        assert_eq!(
            attempts[0].status.as_ref().unwrap().state,
            journal::RecordedMutationState::NotStarted
        );
    }

    #[test]
    fn corrupt_reopened_ticket_stops_before_native_handoff() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.corrupt_reopen = true;
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        let error = coordinator.run().unwrap_err();
        assert!(error
            .to_string()
            .contains("reopened recovery ticket differs"));
        assert_eq!(
            coordinator
                .journal()
                .phases
                .iter()
                .find(|phase| phase.state != PhaseState::Completed)
                .unwrap()
                .operation,
            Operation::NativeProve
        );
    }

    #[test]
    fn provider_swap_is_rejected_on_resume() {
        let temporary = tempfile::tempdir().unwrap();
        let expected = binding();
        let directory = temporary.path().join("run");
        drop(Store::create(&directory, expected.clone()).unwrap());
        let mut swapped = expected;
        swapped.routes.native.provider.revision = "f".repeat(40);
        swapped.routes.native.boot_payload_sha256 =
            journal::native_boot_payload_sha256(&swapped).unwrap();
        assert!(Store::open(&directory, &swapped).is_err());
    }

    #[test]
    fn explicit_handoff_leaves_the_phase_pending() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.handoff_once = Some(Operation::NativeProve);
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(
            coordinator.run().unwrap(),
            Progress::HandoffRequired {
                operation: Operation::NativeProve,
                route: "p105-resize-native".into(),
            }
        );
        assert_eq!(
            coordinator
                .journal()
                .phases
                .iter()
                .find(|phase| phase.state != PhaseState::Completed)
                .unwrap()
                .state,
            PhaseState::Pending
        );
        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
    }

    #[test]
    fn uncertain_entry_stops_before_driver_dispatch() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.inspection_once = Some(Operation::NativeProve);
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(
            coordinator.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::NativeProve,
            }
        );
        assert_eq!(
            coordinator
                .journal()
                .phases
                .iter()
                .find(|phase| phase.state != PhaseState::Completed)
                .unwrap()
                .state,
            PhaseState::InspectionRequired
        );
        let entered = coordinator.backend_mut().entered.len();
        assert_eq!(
            coordinator.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::NativeProve,
            }
        );
        assert_eq!(coordinator.backend_mut().entered.len(), entered);
        assert_eq!(
            coordinator.driver_io_mut().invoked,
            vec![
                "ios-prepare",
                "ios-plan",
                "ios-shrink",
                "ios-collect-ticket",
            ]
        );
        let (store, _, _) = coordinator.into_parts();
        drop(store);
        let backend = FakeBackend::new(&temporary.path().join("records"));
        let driver_io = FakeDriver::new(binding.clone());
        let mut reopened = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(
            reopened.run().unwrap(),
            Progress::InspectionRequired {
                operation: Operation::NativeProve,
            }
        );
        assert!(reopened.backend_mut().entered.is_empty());
    }

    #[test]
    fn changed_linux_boot_repeats_preflight_before_approval() {
        let temporary = tempfile::tempdir().unwrap();
        let binding = binding();
        let driver = driver(&binding);
        let mut backend = FakeBackend::new(&temporary.path().join("records"));
        backend.linux_apply_boot = Some(F.into());
        let driver_io = FakeDriver::new(binding.clone());
        let mut coordinator = setup(&temporary, &binding, &driver, backend, driver_io);
        assert_eq!(coordinator.run().unwrap(), Progress::Completed);
        let (_, _, driver_io) = coordinator.into_parts();
        assert_eq!(
            driver_io
                .invoked
                .iter()
                .filter(|operation| operation.as_str() == "linux-preflight")
                .count(),
            2
        );
    }

    #[test]
    fn request_hash_and_intent_are_stable_and_distinct() {
        let value = json!({"z": [3, {"b": 2, "a": 1}], "a": true});
        let reordered = json!({"a": true, "z": [3, {"a": 1, "b": 2}]});
        assert_eq!(
            request_sha256(&value).unwrap(),
            request_sha256(&reordered).unwrap()
        );
        assert_eq!(request_sha256(&value).unwrap().len(), 64);

        let values: BTreeSet<_> = [A, B, C, D, E, F].into_iter().collect();
        assert_eq!(values.len(), 6);
    }

    #[test]
    fn discovered_run_creates_and_reopens_its_journal_child() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path().join("state");
        let mut expected = binding();
        let lease = run_discovery::open_or_create(
            &state,
            &expected.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        assert_eq!(lease.disposition(), RunDisposition::New);
        assert!(!lease.journal_directory().exists());
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(lease.journal_directory()).unwrap();
        expected.run_id = lease.run_id().to_owned();
        let suffix: String = expected
            .run_id
            .bytes()
            .filter(|byte| *byte != b'-')
            .take(6)
            .map(char::from)
            .collect();
        expected.routes.native.materialization.client_public.comment =
            format!("orchard-p105-client-{suffix}");
        expected.routes.native.materialization.host_public.comment =
            format!("orchard-p105-host-{suffix}");
        expected.routes.native.boot_payload_sha256 =
            journal::native_boot_payload_sha256(&expected).unwrap();
        expected.routes.linux.boot_payload_sha256 =
            journal::linux_boot_payload_sha256(&expected).unwrap();
        let store = open_or_create(lease.journal_directory(), expected.clone()).unwrap();
        assert_eq!(store.journal().binding, expected);
        drop(store);
        drop(lease);

        let lease = run_discovery::open_or_create(
            &state,
            &expected.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        assert_eq!(lease.disposition(), RunDisposition::ResumeInstall);
        let store = open_or_create(lease.journal_directory(), expected.clone()).unwrap();
        assert_eq!(store.journal().binding, expected);
    }
}
