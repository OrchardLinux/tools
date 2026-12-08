//! Keeps one P105 install bound to its allocated ticket and receiver Plan.

use crate::external_resize::convert::{self, CollectedTicket};
use crate::external_resize::journal::{
    Attempt, BoardDataBinding, CompletedRunReceipt, DispatchBinding, IdentityBinding,
    InstallLayoutBinding, Journal, LinuxRouteBinding, Operation, Phase, PhaseState, RunOutcome,
    Store, TargetBinding, TerminalBinding, TerminalOutcome,
};
use crate::external_resize::launch_receipt::{self, QualificationReceipt};
use crate::install_plan_digest::Guard as DigestGuard;
use orchard_boards::install_plan::Layout;
use orchard_cache::{Code, Error, Result};
use orchard_flow::LaunchReceipt;
use orchard_usb::install::{Info, Phase as ReceiverPhase, Session};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};

/// The locked durable state shared by the flow driver and install worker.
#[derive(Debug, Clone)]
pub struct InstallGuard {
    inner: Arc<Mutex<State>>,
}

#[derive(Debug)]
struct State {
    journal: JournalBackend,
    ticket: CollectedTicket,
    target: TargetBinding,
    identity: IdentityBinding,
    digest: Option<DigestGuard>,
    payload: Option<Vec<u8>>,
    durable_complete: bool,
    finish_failed: bool,
}

#[derive(Debug)]
enum JournalBackend {
    Store(Store),
    #[cfg(test)]
    Test(TestJournal),
}

#[cfg(test)]
#[derive(Debug)]
struct TestJournal {
    board_data: BoardDataBinding,
    layout: Option<InstallLayoutBinding>,
    state: PhaseState,
    dispatch: Option<DispatchBinding>,
    terminal: Option<TerminalBinding>,
    outcome: RunOutcome,
    starts: usize,
    finish_failure: bool,
}

#[cfg(test)]
impl TestJournal {
    fn pending() -> Self {
        Self {
            board_data: crate::external_resize::journal::test_board_data_binding(),
            layout: None,
            state: PhaseState::Pending,
            dispatch: None,
            terminal: None,
            outcome: RunOutcome::Active,
            starts: 0,
            finish_failure: false,
        }
    }

    fn snapshot(&self) -> Journal {
        panic!("the in-memory install journal has no full run binding")
    }

    fn ensure_started(
        &mut self,
        layout: &InstallLayoutBinding,
        identity: &IdentityBinding,
    ) -> Result<()> {
        match &self.layout {
            Some(existing) if existing == layout => {}
            Some(_) => {
                return Err(changed(
                    "the admitted Orchard layout differs from the retained layout",
                ))
            }
            None => self.layout = Some(layout.clone()),
        }
        let dispatch = DispatchBinding {
            request_sha256: layout.plan_sha256.clone(),
            intent_sha256: None,
            ledger_key: None,
            identity: identity.clone(),
        };
        match self.state {
            PhaseState::Pending => {
                self.state = PhaseState::Running;
                self.dispatch = Some(dispatch);
                self.starts += 1;
                Ok(())
            }
            PhaseState::Running if self.dispatch.as_ref() == Some(&dispatch) => Ok(()),
            PhaseState::Completed if self.outcome == RunOutcome::Completed => Ok(()),
            _ => Err(refused(
                "the guarded Orchard install is not ready for dispatch",
            )),
        }
    }

    fn finish(&mut self, terminal: TerminalBinding) -> Result<()> {
        if self.state == PhaseState::Completed {
            return if self.terminal.as_ref() == Some(&terminal) {
                Ok(())
            } else {
                Err(changed(
                    "the completed Orchard install has other terminal evidence",
                ))
            };
        }
        if self.state != PhaseState::Running {
            return Err(refused("the Orchard install has no running dispatch"));
        }
        self.terminal = Some(terminal);
        self.state = PhaseState::Completed;
        self.outcome = RunOutcome::Completed;
        if self.finish_failure {
            return Err(Error::new(
                Code::Io,
                "simulated failure after the terminal journal mutation",
            ));
        }
        Ok(())
    }
}

impl InstallGuard {
    #[cfg(test)]
    fn test(
        ticket: CollectedTicket,
        target: TargetBinding,
        identity: IdentityBinding,
        journal: TestJournal,
    ) -> Self {
        let digest = journal
            .layout
            .as_ref()
            .map(|layout| DigestGuard::from_sha256(&layout.plan_sha256).unwrap());
        let durable_complete = journal.outcome == RunOutcome::Completed;
        Self {
            inner: Arc::new(Mutex::new(State {
                journal: JournalBackend::Test(journal),
                ticket,
                target,
                identity,
                digest,
                payload: None,
                durable_complete,
                finish_failed: false,
            })),
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_for_test() -> Self {
        tests::guard()
    }

    #[cfg(test)]
    pub(crate) fn pending_for_board_data_test(
        receipt: &crate::board_data_snapshot::Receipt,
    ) -> Self {
        tests::guard_for_board_data(BoardDataBinding::from(receipt))
    }

    #[cfg(test)]
    pub(crate) fn board_data_store_for_test(store: Store) -> Self {
        Self {
            inner: Arc::new(Mutex::new(State {
                journal: JournalBackend::Store(store),
                ticket: tests::ticket(),
                target: tests::target(),
                identity: tests::identity(),
                digest: None,
                payload: None,
                durable_complete: false,
                finish_failed: false,
            })),
        }
    }

    /// Requires a prepared driver's board-data receipt to match the durable
    /// run binding before the guarded installer can start.
    pub(crate) fn require_board_data(
        &self,
        receipt: &crate::board_data_snapshot::Receipt,
    ) -> Result<()> {
        let state = self.lock()?;
        let retained = match &state.journal {
            JournalBackend::Store(store) => &store.journal().binding.board_data,
            #[cfg(test)]
            JournalBackend::Test(journal) => &journal.board_data,
        };
        if retained != &BoardDataBinding::from(receipt) {
            return Err(changed(
                "the prepared board data differs from the resize journal",
            ));
        }
        Ok(())
    }

    /// Takes the phase journal lock for the normal installer. The preceding
    /// eight resize operations must already be complete and the exact ticket
    /// must match the journal.
    pub fn new(store: Store, ticket: CollectedTicket, identity: IdentityBinding) -> Result<Self> {
        let journal = store.journal();
        if journal.ticket.as_ref() != Some(&ticket.binding) {
            return Err(changed(
                "the install guard ticket differs from the resize journal",
            ));
        }
        let phase = install_phase(journal)?;
        if journal.outcome != RunOutcome::Completed
            && (phase.operation != Operation::OrchardInstall
                || !matches!(phase.state, PhaseState::Pending | PhaseState::Running))
        {
            return Err(refused(
                "the resize journal is not ready for the Orchard install",
            ));
        }
        validate_identity(&identity)?;
        if journal.outcome == RunOutcome::Completed {
            validate_completed_identity(phase, &identity)?;
        }
        let digest = journal
            .install_layout
            .as_ref()
            .map(|layout| DigestGuard::from_sha256(&layout.plan_sha256))
            .transpose()?;
        let durable_complete = journal.outcome == RunOutcome::Completed;
        let target = journal.binding.target.clone();
        Ok(Self {
            inner: Arc::new(Mutex::new(State {
                journal: JournalBackend::Store(store),
                ticket,
                target,
                identity,
                digest,
                payload: None,
                durable_complete,
                finish_failed: false,
            })),
        })
    }

    /// Checks the receiver's read-only Ready inspection against the exact
    /// R1.4 allocated-ticket preimage.
    pub fn inspect(&self, layout: &Layout) -> Result<()> {
        let state = self.lock()?;
        convert::validate_p105_install_preimage(&state.ticket, &state.target, layout)
    }

    /// Encodes and admits one Plan, persists its layout and dispatch, and
    /// returns the exact bytes which must be passed to `plan_payload`.
    pub fn prepare_plan(&self, layout: &Layout, plan: &Value) -> Result<Vec<u8>> {
        self.prepare_plan_with(
            layout,
            plan,
            convert::validate_p105_install_preimage,
            convert::admit_p105_install_layout,
        )
    }

    fn prepare_plan_with<V, A>(
        &self,
        layout: &Layout,
        plan: &Value,
        validate: V,
        admit: A,
    ) -> Result<Vec<u8>>
    where
        V: FnOnce(&CollectedTicket, &TargetBinding, &Layout) -> Result<()>,
        A: FnOnce(&CollectedTicket, &TargetBinding, &Layout, &[u8]) -> Result<InstallLayoutBinding>,
    {
        let mut state = self.lock()?;
        require_unpoisoned(&state)?;
        validate(&state.ticket, &state.target, layout)?;
        if let Some(payload) = &state.payload {
            return Ok(payload.clone());
        }
        if state.journal.completed() {
            return Err(refused("the guarded Orchard install is already complete"));
        }
        let mut plan = plan.clone();
        let object = plan
            .as_object_mut()
            .ok_or_else(|| format_error("the Orchard install Plan is not an object"))?;
        object.insert(
            "installed_evidence".into(),
            Value::String("p105-autonomous-v1".into()),
        );
        let payload = Session::encode_plan(&plan);
        let admitted = admit(&state.ticket, &state.target, layout, &payload)?;
        let identity = state.identity.clone();
        state.journal.ensure_started(&admitted, &identity)?;
        state.digest = Some(DigestGuard::from_sha256(&admitted.plan_sha256)?);
        state.payload = Some(payload.clone());
        Ok(payload)
    }

    /// Checks every Info response. A reconnect at planned or later also
    /// restores the journal's running phase before completion can be accepted.
    pub fn observe_info(&self, info: &Info) -> Result<()> {
        let mut state = self.lock()?;
        require_unpoisoned(&state)?;
        if state.digest.is_none() {
            if let Some(layout) = state.journal.layout() {
                state.digest = Some(DigestGuard::from_sha256(&layout.plan_sha256)?);
            } else if info.phase == ReceiverPhase::Ready {
                if info.plan_sha256.is_some() {
                    return Err(format_error(
                        "the install system reported Plan evidence before admission",
                    ));
                }
                return Ok(());
            } else {
                return Err(refused(
                    "the install system advanced without an admitted Orchard Plan",
                ));
            }
        }
        let layout = state
            .journal
            .layout()
            .ok_or_else(|| refused("the guarded install has no retained layout"))?;
        let mut digest = state
            .digest
            .clone()
            .expect("the digest is established above");
        digest.observe_info(info)?;
        if info.phase == ReceiverPhase::Done {
            let record = info
                .record
                .as_ref()
                .ok_or_else(|| format_error("the completed install Info has no record"))?;
            validate_completion(record, &layout)?;
        }
        if matches!(
            info.phase,
            ReceiverPhase::Planned
                | ReceiverPhase::StreamIncomplete
                | ReceiverPhase::Finishing
                | ReceiverPhase::Done
        ) {
            let identity = state.identity.clone();
            state.journal.ensure_started(&layout, &identity)?;
        }
        state.digest = Some(digest);
        if info.phase == ReceiverPhase::Done {
            let record = info
                .record
                .as_ref()
                .ok_or_else(|| format_error("the completed install Info has no record"))?;
            complete(&mut state, info.plan_sha256.as_deref(), record)?;
        }
        Ok(())
    }

    /// Checks the receiver's asynchronous Done evidence and durably closes
    /// OrchardInstall before the flow is allowed to report success.
    pub fn observe_done(&self, plan_sha256: Option<&str>, record: &Value) -> Result<()> {
        let mut state = self.lock()?;
        require_unpoisoned(&state)?;
        let layout = state
            .journal
            .layout()
            .ok_or_else(|| refused("the guarded install has no retained layout"))?;
        validate_completion(record, &layout)?;
        let mut digest = state
            .digest
            .clone()
            .ok_or_else(|| refused("the guarded install has no Plan digest"))?;
        digest.observe_done(plan_sha256)?;
        let identity = state.identity.clone();
        state.journal.ensure_started(&layout, &identity)?;
        state.digest = Some(digest);
        complete(&mut state, plan_sha256, record)
    }

    /// Whether both receiver evidence and the durable phase journal reached
    /// completion.
    pub fn completed(&self) -> Result<bool> {
        let state = self.lock()?;
        require_unpoisoned(&state)?;
        Ok(state.journal.completed() && state.durable_complete)
    }

    /// Fails closed when post-install launch is requested before completion.
    pub fn require_complete(&self) -> Result<()> {
        if self.completed()? {
            Ok(())
        } else {
            Err(refused(
                "the guarded Orchard install has no completed receiver evidence",
            ))
        }
    }

    /// Issues the directory-bound capability which permits the target run
    /// registry to retain this completed install for autonomous qualification.
    pub fn completed_run_receipt(&self) -> Result<CompletedRunReceipt> {
        let state = self.lock()?;
        require_unpoisoned(&state)?;
        if !state.journal.completed() || !state.durable_complete {
            return Err(refused(
                "the guarded Orchard install has no completed receiver evidence",
            ));
        }
        match &state.journal {
            JournalBackend::Store(store) => store.completed_run_receipt(),
            #[cfg(test)]
            JournalBackend::Test(_) => Err(refused(
                "the in-memory install journal cannot complete a run registry",
            )),
        }
    }

    /// Returns the exact Linux route retained by the completed install run.
    /// The guarded launcher must use this binding instead of resolving the
    /// mutable current release again.
    pub fn retained_linux_route(&self) -> Result<LinuxRouteBinding> {
        let state = self.lock()?;
        require_unpoisoned(&state)?;
        if !state.journal.completed() || !state.durable_complete {
            return Err(refused(
                "the guarded Orchard install has no completed receiver evidence",
            ));
        }
        match &state.journal {
            JournalBackend::Store(store) => Ok(store.journal().binding.routes.linux.clone()),
            #[cfg(test)]
            JournalBackend::Test(_) => Err(refused(
                "the in-memory install journal has no retained Linux route",
            )),
        }
    }

    /// Persists autonomous launch evidence while this guard still owns the
    /// completed run journal lock. A flow event is accepted only after this
    /// call returns its durable, reread qualification receipt.
    pub fn persist_autonomous_launch(
        &self,
        launch: &LaunchReceipt,
    ) -> Result<QualificationReceipt> {
        let state = self.lock()?;
        require_unpoisoned(&state)?;
        if !state.journal.completed() || !state.durable_complete {
            return Err(refused(
                "the guarded Orchard install has no completed receiver evidence",
            ));
        }
        match &state.journal {
            JournalBackend::Store(store) => {
                launch_receipt::persist(store.directory(), store.journal(), launch)
            }
            #[cfg(test)]
            JournalBackend::Test(_) => Err(refused(
                "the in-memory install journal has no durable run directory",
            )),
        }
    }

    /// Reopens the autonomous qualification receipt when a prior process
    /// durably recorded it. `None` means this completed run still needs its
    /// installed launch.
    pub fn autonomous_launch_receipt(&self) -> Result<Option<QualificationReceipt>> {
        let state = self.lock()?;
        require_unpoisoned(&state)?;
        if !state.journal.completed() || !state.durable_complete {
            return Err(refused(
                "the guarded Orchard install has no completed receiver evidence",
            ));
        }
        match &state.journal {
            JournalBackend::Store(store) => {
                launch_receipt::open_optional(store.directory(), store.journal())
            }
            #[cfg(test)]
            JournalBackend::Test(_) => Err(refused(
                "the in-memory install journal has no durable run directory",
            )),
        }
    }

    /// A copy for diagnostics and tests; the live Store lock stays held.
    pub fn journal(&self) -> Result<Journal> {
        Ok(self.lock()?.journal.snapshot())
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        self.inner
            .lock()
            .map_err(|_| Error::new(Code::Io, "the install guard lock is poisoned"))
    }
}

impl JournalBackend {
    fn snapshot(&self) -> Journal {
        match self {
            Self::Store(store) => store.journal().clone(),
            #[cfg(test)]
            Self::Test(test) => test.snapshot(),
        }
    }

    fn layout(&self) -> Option<InstallLayoutBinding> {
        match self {
            Self::Store(store) => store.journal().install_layout.clone(),
            #[cfg(test)]
            Self::Test(test) => test.layout.clone(),
        }
    }

    fn ensure_started(
        &mut self,
        layout: &InstallLayoutBinding,
        identity: &IdentityBinding,
    ) -> Result<()> {
        match self {
            Self::Store(store) => {
                match store.journal().install_layout.as_ref() {
                    Some(existing) if existing == layout => {}
                    Some(_) => {
                        return Err(changed(
                            "the admitted Orchard layout differs from the retained layout",
                        ))
                    }
                    None => store.bind_install_layout(layout.clone())?,
                }
                let phase = install_phase(store.journal())?;
                match phase.state {
                    PhaseState::Pending => store.begin(
                        Operation::OrchardInstall,
                        DispatchBinding {
                            request_sha256: layout.plan_sha256.clone(),
                            intent_sha256: None,
                            ledger_key: None,
                            identity: identity.clone(),
                        },
                    ),
                    PhaseState::Running
                        if phase.attempts.last().is_some_and(|attempt| {
                            attempt.dispatch.request_sha256 == layout.plan_sha256
                                && attempt.dispatch.identity == *identity
                                && attempt.terminal.is_none()
                        }) =>
                    {
                        Ok(())
                    }
                    PhaseState::Completed if store.journal().outcome == RunOutcome::Completed => {
                        Ok(())
                    }
                    PhaseState::Completed => {
                        Err(refused("the guarded Orchard install is already complete"))
                    }
                    _ => Err(refused(
                        "the guarded Orchard install is not ready for dispatch",
                    )),
                }
            }
            #[cfg(test)]
            Self::Test(test) => test.ensure_started(layout, identity),
        }
    }

    fn finish(&mut self, mut terminal: TerminalBinding) -> Result<()> {
        match self {
            Self::Store(store) => {
                let phase = install_phase(store.journal())?;
                if phase.state == PhaseState::Completed {
                    let stored = phase
                        .attempts
                        .last()
                        .and_then(|attempt| attempt.terminal.as_ref());
                    // A legacy terminal hashes the same complete Done record
                    // but does not separately store its entry. Preserve its digest.
                    if stored.is_some_and(|t| t.installed_entry.is_none()) {
                        terminal.installed_entry = None;
                    }
                    return if stored == Some(&terminal) {
                        Ok(())
                    } else {
                        Err(changed(
                            "the completed Orchard install has other terminal evidence",
                        ))
                    };
                }
                store.finish(Operation::OrchardInstall, terminal)
            }
            #[cfg(test)]
            Self::Test(test) => test.finish(terminal),
        }
    }

    fn completed(&self) -> bool {
        match self {
            Self::Store(store) => store.journal().outcome == RunOutcome::Completed,
            #[cfg(test)]
            Self::Test(test) => test.outcome == RunOutcome::Completed,
        }
    }
}

fn complete(state: &mut State, plan_sha256: Option<&str>, record: &Value) -> Result<()> {
    require_unpoisoned(state)?;
    let plan_sha256 =
        plan_sha256.ok_or_else(|| format_error("the completed install has no Plan digest"))?;
    let layout = state
        .journal
        .layout()
        .ok_or_else(|| refused("the guarded install has no retained layout"))?;
    let installed_entry = validate_completion(record, &layout)?;
    let terminal = TerminalBinding {
        installed_entry: Some(installed_entry),
        receipt_sha256: completion_receipt(&state.target, &state.identity, plan_sha256, record)?,
        outcome: TerminalOutcome::Ok,
        identity: state.identity.clone(),
        mutation: None,
    };
    if let Err(error) = state.journal.finish(terminal) {
        state.finish_failed = true;
        return Err(error);
    }
    state.durable_complete = true;
    Ok(())
}

fn require_unpoisoned(state: &State) -> Result<()> {
    if state.finish_failed {
        Err(refused(
            "the Orchard install journal finish failed; reopen its durable state",
        ))
    } else {
        Ok(())
    }
}

fn completion_receipt(
    target: &TargetBinding,
    identity: &IdentityBinding,
    plan_sha256: &str,
    record: &Value,
) -> Result<String> {
    let value = canonical(json!({
        "kind": "orchard.install-completion.v1",
        "target": target,
        "identity": identity,
        "plan_sha256": plan_sha256,
        "record": record,
    }));
    let bytes = serde_json::to_vec(&value)
        .map_err(|error| format_error(format!("cannot encode install completion: {error}")))?;
    Ok(hex(&Sha256::digest(bytes)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionRecord {
    root_partuuid: String,
    boot_partuuid: String,
    entry: String,
    os: CompletionOs,
    image_sha256: String,
    layer_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionOs {
    id: String,
    name: String,
    version: String,
}

fn validate_completion(record: &Value, layout: &InstallLayoutBinding) -> Result<String> {
    let record: CompletionRecord = serde_json::from_value(record.clone()).map_err(|error| {
        format_error(format!("the completed install record is invalid: {error}"))
    })?;
    if record.root_partuuid != layout.root.partuuid || record.boot_partuuid != layout.boot.partuuid
    {
        return Err(changed(
            "the completed install record names another partition layout",
        ));
    }
    if !layout.owns_entry(&record.entry) {
        return Err(format_error(
            "the completed install record has another boot entry",
        ));
    }
    if record.os.id != layout.entry_id
        || !bounded_text(&record.os.id, 64)
        || !bounded_text(&record.os.name, 128)
        || !bounded_text(&record.os.version, 128)
    {
        return Err(format_error(
            "the completed install record has invalid OS identity",
        ));
    }
    if !lower_sha256(&record.image_sha256)
        || !lower_sha256(&record.layer_sha256)
        || record.image_sha256 != layout.image_sha256
        || record.layer_sha256 != layout.layer_sha256
    {
        return Err(changed(
            "the completed install record names other release artifacts",
        ));
    }
    Ok(record.entry)
}

fn bounded_text(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .chars()
            .all(|character| !character.is_control() && character != '\u{7f}')
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, canonical(value)))
                    .collect(),
            )
        }
        value => value,
    }
}

fn install_phase(journal: &Journal) -> Result<&Phase> {
    journal
        .phases
        .iter()
        .find(|phase| phase.operation == Operation::OrchardInstall)
        .ok_or_else(|| format_error("the resize journal has no Orchard install phase"))
}

fn completed_attempt(phase: &Phase) -> Result<&Attempt> {
    if phase.operation != Operation::OrchardInstall || phase.state != PhaseState::Completed {
        return Err(format_error(
            "the completed resize journal lacks a completed Orchard install",
        ));
    }
    let attempt = phase
        .attempts
        .last()
        .ok_or_else(|| format_error("the completed Orchard install has no dispatch"))?;
    if attempt.terminal.is_none() {
        return Err(format_error(
            "the completed Orchard install has no terminal evidence",
        ));
    }
    Ok(attempt)
}

fn validate_completed_identity(phase: &Phase, identity: &IdentityBinding) -> Result<()> {
    let attempt = completed_attempt(phase)?;
    let terminal = attempt.terminal.as_ref().expect("checked above");
    if attempt.dispatch.identity != *identity || terminal.identity != *identity {
        return Err(changed(
            "the completed Orchard install belongs to another recovery identity",
        ));
    }
    Ok(())
}

fn validate_identity(identity: &IdentityBinding) -> Result<()> {
    let boot = identity
        .boot_sha256
        .as_deref()
        .ok_or_else(|| format_error("the install guard has no recovery boot identity"))?;
    if !lower_sha256(boot) || !lower_sha256(&identity.session_sha256) {
        return Err(format_error("the install guard identity is invalid"));
    }
    Ok(())
}

fn lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::convert::{LinuxGeometry, VerifiedP105Ticket};
    use crate::external_resize::journal::{
        InstallPartitionBinding, InstallTableBinding, TicketBinding,
    };
    use orchard_boards::install_plan::{Disk, Layout};
    use orchard_formats::lwvm;
    use std::path::PathBuf;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const ROOT: &str = "11111111-1111-4111-8111-111111111111";
    const BOOT: &str = "22222222-2222-4222-8222-222222222222";

    pub(super) fn target() -> TargetBinding {
        TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0x1f5e41c7da8".into(),
            capacity_bytes: 64_000_000_000,
        }
    }

    pub(super) fn identity() -> IdentityBinding {
        IdentityBinding {
            boot_sha256: Some(A.into()),
            session_sha256: B.into(),
        }
    }

    pub(super) fn ticket() -> CollectedTicket {
        let binding = TicketBinding {
            ticket_sha256: A.into(),
            layout_sha256: B.into(),
            resize_plan_id: C.into(),
            recovery_plan_id: D.into(),
            before_header_sha256: A.into(),
            allocated_header_sha256: B.into(),
            volume_identity_sha256: C.into(),
            layout_class: "p105-allocated".into(),
            space: "linux".into(),
            created_linux: true,
            replace_following: false,
            linux_number: 3,
            linux_partuuid: ROOT.into(),
            linux_virtual_begin: 45_665_857_536,
            linux_virtual_end: 63_417_901_056,
            linux_physical_begin: 45_768_245_248,
            chunk_bytes: 64 << 20,
            linux_bytes: 17_752_043_520,
            mapped_chunks: 265,
        };
        CollectedTicket {
            verified: VerifiedP105Ticket {
                path: PathBuf::from("/private/tmp/ResizeHFS-Recovery.json"),
                ticket_sha256: binding.ticket_sha256.clone(),
                material_sha256: binding.layout_sha256.clone(),
                recovery_plan_id: binding.recovery_plan_id.clone(),
                resize_plan_id: binding.resize_plan_id.clone(),
                before_header: [0; lwvm::HEADER_BYTES],
                allocated_header: [0; lwvm::HEADER_BYTES],
                volume_identity: [0; 12],
                linux: LinuxGeometry {
                    number: 3,
                    partuuid: ROOT.into(),
                    virtual_begin: binding.linux_virtual_begin,
                    virtual_end: binding.linux_virtual_end,
                    physical_begin: binding.linux_physical_begin,
                    bytes: binding.linux_bytes,
                    chunk_bytes: binding.chunk_bytes,
                    mapped_chunks: binding.mapped_chunks,
                },
            },
            binding,
        }
    }

    fn inspected() -> Layout {
        Layout {
            disk: Disk {
                path: "/dev/applesftl0".into(),
                sector: 4096,
                bytes: 64_000_000_000,
                table_sha256: B.into(),
                table: Some("lwvm".into()),
                entries: Some(3),
                chunk_bytes: Some(64 << 20),
                header: None,
            },
            partitions: Vec::new(),
            free: Vec::new(),
        }
    }

    fn plan() -> Value {
        json!({
            "version": 2,
            "entry": {"id": "omarchy-a"},
            "image": {"sha256": B},
            "layer": {"sha256": C},
        })
    }

    fn binding(plan_sha256: &str) -> InstallLayoutBinding {
        InstallLayoutBinding {
            installed_evidence: "p105-autonomous-v1".into(),
            plan_sha256: plan_sha256.into(),
            entry_id: "omarchy-a".into(),
            image_sha256: B.into(),
            layer_sha256: C.into(),
            hfs_plan_id: C.into(),
            recovery_plan_id: D.into(),
            ticket_sha256: A.into(),
            ticket_layout_sha256: B.into(),
            before_header_sha256: A.into(),
            allocated_header_sha256: B.into(),
            volume_identity_sha256: C.into(),
            root_split: true,
            table: InstallTableBinding {
                path: "/dev/applesftl0".into(),
                kind: "lwvm".into(),
                sector_bytes: 4096,
                media_bytes: 64_000_000_000,
                chunk_bytes: 64 << 20,
                inspected_header_sha256: B.into(),
                planned_header_sha256: D.into(),
                inspected_entries: 3,
                planned_entries: 4,
            },
            root: partition(3, ROOT, "Linux", "ext4", "root"),
            boot: partition(4, BOOT, "Boot", "vfat", ""),
        }
    }

    fn partition(
        number: u32,
        partuuid: &str,
        name: &str,
        filesystem: &str,
        label: &str,
    ) -> InstallPartitionBinding {
        InstallPartitionBinding {
            number,
            name: name.into(),
            kind: if number == 3 {
                "0fc63daf-8483-4772-8e79-3d69d8477de4"
            } else {
                "bc13c2ff-59e6-4262-a352-b275fd6f7172"
            }
            .into(),
            partuuid: partuuid.into(),
            virtual_begin: number as u64,
            virtual_end: number as u64 + 1,
            physical_begin: number as u64 * 4096,
            bytes: 4096,
            start_blocks: number as u64,
            blocks: 1,
            attributes: 0,
            create: number == 4,
            filesystem: filesystem.into(),
            filesystem_uuid: if number == 3 {
                "33333333-3333-4333-8333-333333333333"
            } else {
                "A1B2C3D4"
            }
            .into(),
            label: label.into(),
        }
    }

    pub(super) fn guard() -> InstallGuard {
        InstallGuard::test(ticket(), target(), identity(), TestJournal::pending())
    }

    pub(super) fn guard_for_board_data(board_data: BoardDataBinding) -> InstallGuard {
        let mut journal = TestJournal::pending();
        journal.board_data = board_data;
        InstallGuard::test(ticket(), target(), identity(), journal)
    }

    fn prepared() -> (InstallGuard, Vec<u8>) {
        let guard = guard();
        let payload = guard
            .prepare_plan_with(
                &inspected(),
                &plan(),
                |_, _, _| Ok(()),
                |_, _, _, payload| Ok(binding(&hex(&Sha256::digest(payload)))),
            )
            .unwrap();
        (guard, payload)
    }

    fn record() -> Value {
        json!({
            "root_partuuid": ROOT,
            "boot_partuuid": BOOT,
            "entry": "omarchy-a-11111111-6.12.0-orchard",
            "os": {"id": "omarchy-a", "name": "Omarchy A", "version": "2026.12"},
            "image_sha256": B,
            "layer_sha256": C,
        })
    }

    fn info(phase: ReceiverPhase, digest: Option<&str>, record: Option<Value>) -> Info {
        Info {
            protocol: 1,
            ecid: Some("1f5e41c7da8".into()),
            board: "p105ap".into(),
            boot_id: "boot-a".into(),
            phase,
            plan_sha256: digest.map(str::to_owned),
            staged: Vec::new(),
            stream: None,
            record,
            error: None,
        }
    }

    #[test]
    fn the_live_preimage_is_checked_before_plan_admission() {
        let error = guard().inspect(&inspected()).unwrap_err();
        assert!(error.to_string().contains("LwVM"), "{error}");
    }

    #[test]
    fn one_exact_payload_is_journaled_before_it_can_be_sent() {
        let (guard, payload) = prepared();
        let encoded: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(encoded["installed_evidence"], "p105-autonomous-v1");
        {
            let state = guard.lock().unwrap();
            let JournalBackend::Test(journal) = &state.journal else {
                panic!("test guard uses the in-memory journal")
            };
            assert_eq!(journal.state, PhaseState::Running);
            assert_eq!(journal.starts, 1);
            assert_eq!(state.payload.as_deref(), Some(payload.as_slice()));
        }
        let mut changed_plan = plan();
        changed_plan["entry"]["id"] = Value::String("other".into());
        let replayed = guard
            .prepare_plan_with(
                &inspected(),
                &changed_plan,
                |_, _, _| Ok(()),
                |_, _, _, _| panic!("a retained payload must not be admitted twice"),
            )
            .unwrap();
        assert_eq!(replayed, payload);
    }

    #[test]
    fn a_reopened_plan_cannot_replace_the_retained_layout() {
        let retained = binding(A);
        let journal = TestJournal {
            layout: Some(retained),
            ..TestJournal::pending()
        };
        let guard = InstallGuard::test(ticket(), target(), identity(), journal);
        let error = guard
            .prepare_plan_with(
                &inspected(),
                &plan(),
                |_, _, _| Ok(()),
                |_, _, _, payload| Ok(binding(&hex(&Sha256::digest(payload)))),
            )
            .unwrap_err();
        assert!(error.to_string().contains("retained layout"), "{error}");
    }

    #[test]
    fn info_and_done_require_the_retained_digest() {
        let (guard, payload) = prepared();
        let digest = hex(&Sha256::digest(&payload));
        assert!(guard
            .observe_info(&info(ReceiverPhase::Planned, Some(D), None))
            .is_err());
        guard
            .observe_info(&info(ReceiverPhase::Planned, Some(&digest), None))
            .unwrap();
        assert!(guard.observe_done(None, &record()).is_err());
        assert!(guard.observe_done(Some(D), &record()).is_err());
        assert!(!guard.completed().unwrap());
    }

    #[test]
    fn duplicate_done_must_repeat_the_same_typed_record() {
        let (guard, payload) = prepared();
        let digest = hex(&Sha256::digest(&payload));
        assert!(guard.require_complete().is_err());
        guard.observe_done(Some(&digest), &record()).unwrap();
        guard.observe_done(Some(&digest), &record()).unwrap();
        guard.require_complete().unwrap();

        let mut changed = record();
        changed["os"]["name"] = Value::String("Another OS".into());
        let error = guard.observe_done(Some(&digest), &changed).unwrap_err();
        assert!(error.to_string().contains("terminal evidence"), "{error}");
    }

    #[test]
    fn failed_terminal_persistence_never_opens_the_launch_gate() {
        let (guard, payload) = prepared();
        {
            let mut state = guard.lock().unwrap();
            let JournalBackend::Test(journal) = &mut state.journal else {
                panic!("test guard uses the in-memory journal")
            };
            journal.finish_failure = true;
        }
        let digest = hex(&Sha256::digest(&payload));
        let error = guard.observe_done(Some(&digest), &record()).unwrap_err();
        assert!(error.to_string().contains("simulated failure"), "{error}");
        {
            let state = guard.lock().unwrap();
            assert!(state.journal.completed());
            assert!(!state.durable_complete);
            assert!(state.finish_failed);
        }
        let repeated = guard.observe_done(Some(&digest), &record()).unwrap_err();
        assert!(
            repeated.to_string().contains("reopen its durable state"),
            "{repeated}"
        );
        assert!(guard.require_complete().is_err());
        assert!(guard.completed_run_receipt().is_err());
    }

    #[test]
    fn completion_record_shape_and_release_evidence_are_strict() {
        let rejected = |record: Value| {
            let (guard, payload) = prepared();
            let digest = hex(&Sha256::digest(&payload));
            assert!(guard.observe_done(Some(&digest), &record).is_err());
            assert!(!guard.completed().unwrap());
        };

        let mut missing = record();
        missing.as_object_mut().unwrap().remove("os");
        rejected(missing);

        let mut extra = record();
        extra["unexpected"] = Value::Bool(true);
        rejected(extra);

        let mut nested_extra = record();
        nested_extra["os"]["unexpected"] = Value::Bool(true);
        rejected(nested_extra);

        let mut wrong_root = record();
        wrong_root["root_partuuid"] = Value::String(BOOT.into());
        rejected(wrong_root);

        let mut wrong_image = record();
        wrong_image["image_sha256"] = Value::String(D.into());
        rejected(wrong_image);

        let mut wrong_entry = record();
        wrong_entry["entry"] = Value::String("omarchy-a-other".into());
        rejected(wrong_entry);
    }

    #[test]
    fn a_completed_durable_journal_reopens_as_launchable() {
        let journal = TestJournal {
            board_data: crate::external_resize::journal::test_board_data_binding(),
            layout: Some(binding(A)),
            state: PhaseState::Completed,
            dispatch: Some(DispatchBinding {
                request_sha256: A.into(),
                intent_sha256: None,
                ledger_key: None,
                identity: identity(),
            }),
            terminal: None,
            outcome: RunOutcome::Completed,
            starts: 1,
            finish_failure: false,
        };
        let guard = InstallGuard::test(ticket(), target(), identity(), journal);
        guard.require_complete().unwrap();
        assert_eq!(
            guard.completed_run_receipt().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn an_active_install_cannot_complete_a_run_registry() {
        assert_eq!(
            guard().completed_run_receipt().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn a_completed_journal_reopens_only_for_its_final_identity() {
        let expected = identity();
        let terminal = TerminalBinding {
            installed_entry: None,
            receipt_sha256: A.into(),
            outcome: TerminalOutcome::Ok,
            identity: expected.clone(),
            mutation: None,
        };
        let phase = Phase {
            operation: Operation::OrchardInstall,
            state: PhaseState::Completed,
            approval: None,
            entry_inspection: None,
            attempts: vec![Attempt {
                approval: None,
                dispatch: DispatchBinding {
                    request_sha256: B.into(),
                    intent_sha256: None,
                    ledger_key: None,
                    identity: expected.clone(),
                },
                terminal: Some(terminal),
                status: None,
            }],
        };
        validate_completed_identity(&phase, &expected).unwrap();
        let swapped = IdentityBinding {
            boot_sha256: Some(C.into()),
            session_sha256: D.into(),
        };
        let error = validate_completed_identity(&phase, &swapped).unwrap_err();
        assert!(
            error.to_string().contains("another recovery identity"),
            "{error}"
        );
    }
}
