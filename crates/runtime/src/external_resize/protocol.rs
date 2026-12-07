//! Strict process and receipt boundary for the external resize driver.
//!
//! Bundle verification proves which program Orchard starts. This module then
//! confines one protocol request to that entrypoint, bounds its output and
//! checks both the outer terminal receipt and the normalized mutation receipt
//! before any coordinator may act on the reported state.
use super::artifact::Driver;
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

const PROTOCOL: u32 = 1;
const MAX_STDOUT: usize = 1 << 20;
const MAX_STDERR: usize = 256 << 10;
const POLL: Duration = Duration::from_millis(25);

/// A terminal event which passed the protocol and receipt checks.
#[derive(Debug, Clone, PartialEq)]
pub struct Terminal {
    pub run_id: String,
    pub operation: String,
    pub status: String,
    pub target: Value,
    pub plan_id: Option<String>,
    pub ticket_sha256: Option<String>,
    pub ssh_config_sha256: Option<String>,
    pub observed_identity: Option<Value>,
    pub intent_receipt_sha256: Option<String>,
    pub dispatch_intent_sha256: Option<String>,
    pub ledger_key: Option<String>,
    pub mutation_count: u32,
    pub dispatch_state: String,
    pub needs_action: Option<String>,
    pub result: Option<Value>,
    pub message: Option<String>,
    pub receipt_sha256: String,
}

/// A completed invocation. Diagnostics are bounded and never mixed with the
/// authenticated JSON Lines stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub terminal: Terminal,
    pub diagnostics: String,
}

/// One request after canonical encoding and all host-side admission checks.
/// Its digest is the exact value a coordinator approves and journals before
/// the same bytes cross the process boundary.
#[derive(Debug, Clone)]
pub struct PreparedInvocation {
    request: Value,
    bytes: Vec<u8>,
    binding: RequestBinding,
}

impl PreparedInvocation {
    pub fn request_sha256(&self) -> &str {
        &self.binding.request_sha256
    }

    pub fn request(&self) -> &Value {
        &self.request
    }
}

/// The three states a mutation status receipt may authorize Orchard to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MutationState {
    NotStarted,
    Completed,
    InspectionRequired,
}

/// The live Linux block provider which supplied updater evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateProvider {
    pub name: String,
    pub dev: String,
}

/// Authenticated, plan-bound state returned by the driver's `status`
/// operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationStatus {
    pub operation: String,
    pub plan_id: String,
    pub dispatch_intent_sha256: String,
    pub mutation_count: u32,
    pub state: MutationState,
    pub observation_sha256: String,
    pub intent_receipt_sha256: Option<String>,
    pub terminal_receipt_sha256: Option<String>,
    pub local_intent_sha256: Option<String>,
    pub ledger_key: String,
    pub issues: Vec<String>,
    pub orchard_recovery_revision: Option<String>,
    pub storage_fence_sha256: Option<String>,
    pub update_request_sha256: Option<String>,
    pub update_capabilities_sha256: Option<String>,
    pub update_provider: Option<UpdateProvider>,
    pub receipt_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunningEvent {
    kind: String,
    protocol: u32,
    run_id: String,
    operation: String,
    phase: String,
    status: String,
    target: Value,
    request_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalEvent {
    kind: String,
    protocol: u32,
    run_id: String,
    operation: String,
    phase: String,
    status: String,
    target: Value,
    request_sha256: String,
    plan_id: Option<String>,
    ticket_sha256: Option<String>,
    ssh_config_sha256: Option<String>,
    observed_identity: Option<Value>,
    intent_receipt_sha256: Option<String>,
    dispatch_intent_sha256: RequiredNullable<String>,
    ledger_key: Option<String>,
    mutation_count: u32,
    dispatch_state: String,
    completed_at_ns: u64,
    needs_action: Option<String>,
    automatic_retry: bool,
    result: Option<Value>,
    message: Option<String>,
    receipt_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct RequiredNullable<T>(Option<T>);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MutationReceipt {
    kind: String,
    schema: u32,
    operation: String,
    plan_id: String,
    dispatch_intent_sha256: String,
    mutation_count: u32,
    state: MutationState,
    observation_sha256: String,
    intent_receipt_sha256: Option<String>,
    terminal_receipt_sha256: Option<String>,
    local_intent_sha256: Option<String>,
    ledger_key: String,
    issues: Vec<String>,
    orchard_recovery_revision: Option<String>,
    storage_fence_sha256: Option<String>,
    update_request_sha256: Option<String>,
    update_capabilities_sha256: Option<String>,
    update_provider: Option<UpdateProvider>,
    receipt_sha256: String,
}

#[derive(Debug)]
struct ProcessOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug, Clone)]
struct RequestBinding {
    request_sha256: String,
    ticket_sha256: Option<String>,
    ssh_config_sha256: Option<String>,
}

/// Runs one canonical request through an authenticated driver bundle.
pub fn invoke(driver: &Driver, request: &Value, timeout: Duration) -> Result<Invocation> {
    invoke_prepared(driver, prepare(driver, request)?, timeout)
}

/// Freezes the canonical bytes and content-addressed request inputs before a
/// coordinator asks for approval or publishes dispatch intent.
pub fn prepare(driver: &Driver, request: &Value) -> Result<PreparedInvocation> {
    if driver.protocol != PROTOCOL {
        return Err(format_error(
            "the resize driver uses an unsupported protocol",
        ));
    }
    let request_bytes = canonical_bytes(request)?;
    validate_request(driver, request, &request_bytes)?;
    let binding = bind_request(driver, request)?;
    Ok(PreparedInvocation {
        request: request.clone(),
        bytes: request_bytes,
        binding,
    })
}

/// Invokes exactly one previously prepared request. No file-backed ticket or
/// SSH receipt is rebound after journal approval.
pub fn invoke_prepared(
    driver: &Driver,
    prepared: PreparedInvocation,
    timeout: Duration,
) -> Result<Invocation> {
    if driver.protocol != PROTOCOL {
        return Err(format_error(
            "the resize driver uses an unsupported protocol",
        ));
    }
    let output = run_process(driver, &prepared.bytes, timeout)?;
    validate_output(&prepared.request, &prepared.binding, output)
}

/// Extracts and verifies the mutation status bound to the expected operation
/// and reviewed plan. A terminal event alone never proves this state.
pub fn mutation_status(
    driver: &Driver,
    terminal: &Terminal,
    expected_operation: &str,
    expected_plan_id: &str,
) -> Result<MutationStatus> {
    if terminal.operation != "status" {
        return Err(format_error(
            "the resize driver terminal is not a status result",
        ));
    }
    if terminal.plan_id.as_deref() != Some(expected_plan_id) {
        return Err(format_error(
            "the resize driver terminal names a different plan",
        ));
    }
    let result = terminal
        .result
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(|| format_error("the resize driver status has no result object"))?;
    let value = result
        .get("mutationStatus")
        .cloned()
        .ok_or_else(|| format_error("the resize driver status has no mutation receipt"))?;
    verify_receipt(&value, "mutation status")?;
    let fields = value
        .as_object()
        .ok_or_else(|| format_error("the mutation status is not an object"))?;
    let updater_fields_present = [
        "update_request_sha256",
        "update_capabilities_sha256",
        "update_provider",
    ]
    .map(|field| fields.contains_key(field));
    let receipt: MutationReceipt = serde_json::from_value(value).map_err(|error| {
        format_error(format!("the mutation status fields are invalid: {error}"))
    })?;
    if receipt.kind != "resize-hfs.driver.mutation-status.v1"
        || receipt.schema != 1
        || receipt.operation != expected_operation
        || receipt.plan_id != expected_plan_id
    {
        return Err(format_error(
            "the mutation status is bound to different work",
        ));
    }
    if terminal.dispatch_intent_sha256.as_deref()
        != Some(receipt.dispatch_intent_sha256.as_str())
    {
        return Err(format_error(
            "the mutation status names a different dispatch intent",
        ));
    }
    require_sha(&receipt.dispatch_intent_sha256, "mutation dispatch intent")?;
    require_sha(&receipt.observation_sha256, "mutation observation")?;
    require_sha(&receipt.ledger_key, "mutation ledger key")?;
    for (value, name) in [
        (&receipt.intent_receipt_sha256, "intent receipt"),
        (&receipt.terminal_receipt_sha256, "terminal receipt"),
        (&receipt.local_intent_sha256, "local intent"),
        (&receipt.update_request_sha256, "Linux update request"),
        (
            &receipt.update_capabilities_sha256,
            "Linux update capabilities",
        ),
    ] {
        if let Some(value) = value {
            require_sha(value, name)?;
        }
    }
    let mut issues = receipt.issues.clone();
    issues.sort();
    issues.dedup();
    if issues != receipt.issues {
        return Err(format_error("the mutation status issues are not canonical"));
    }
    if receipt.state == MutationState::NotStarted
        && (receipt.mutation_count != 0
            || receipt.intent_receipt_sha256.is_some()
            || receipt.terminal_receipt_sha256.is_some()
            || receipt.local_intent_sha256.is_some()
            || !receipt.issues.is_empty())
    {
        return Err(format_error(
            "the not-started receipt contains mutation evidence",
        ));
    }
    if receipt.state == MutationState::Completed
        && (receipt.mutation_count != 1
            || receipt.intent_receipt_sha256.is_none()
            || receipt.terminal_receipt_sha256.is_none())
    {
        return Err(format_error(
            "the completed mutation receipt lacks durable evidence",
        ));
    }
    if receipt.state == MutationState::InspectionRequired && receipt.mutation_count > 1 {
        return Err(format_error(
            "the inspection receipt has an invalid mutation count",
        ));
    }
    let expected_status = if receipt.state == MutationState::InspectionRequired {
        "blocked-inspection"
    } else {
        "ok"
    };
    if terminal.status != expected_status
        || (receipt.state == MutationState::InspectionRequired
            && terminal.needs_action.as_deref() != Some("inspect-media"))
        || (receipt.state != MutationState::InspectionRequired && terminal.needs_action.is_some())
    {
        return Err(format_error(
            "the terminal status disagrees with the mutation receipt",
        ));
    }
    match expected_operation {
        "ios-shrink" => {
            if updater_fields_present.into_iter().any(|present| present)
                || receipt.orchard_recovery_revision.is_some()
                || receipt.storage_fence_sha256.is_some()
                || receipt.update_request_sha256.is_some()
                || receipt.update_capabilities_sha256.is_some()
                || receipt.update_provider.is_some()
            {
                return Err(format_error(
                    "the iOS mutation receipt contains Linux evidence",
                ));
            }
        }
        "linux-apply" => {
            if updater_fields_present.into_iter().any(|present| !present) {
                return Err(format_error(
                    "the Linux mutation receipt omits updater evidence fields",
                ));
            }
            let revision = receipt
                .orchard_recovery_revision
                .as_deref()
                .ok_or_else(|| {
                    format_error("the Linux mutation receipt lacks a recovery revision")
                })?;
            require_revision(revision, "Orchard recovery revision")?;
            let fence = receipt.storage_fence_sha256.as_deref().ok_or_else(|| {
                format_error("the Linux mutation receipt lacks the storage fence")
            })?;
            require_sha(fence, "storage fence")?;
            if revision != driver.orchard_recovery_revision || fence != driver.storage_fence_sha256
            {
                return Err(format_error(
                    "the Linux mutation receipt differs from the verified recovery pins",
                ));
            }
            if receipt.state != MutationState::InspectionRequired
                && (receipt.update_request_sha256.is_none()
                    || receipt.update_capabilities_sha256.is_none()
                    || receipt.update_provider.is_none())
            {
                return Err(format_error(
                    "the definitive Linux mutation receipt lacks updater evidence",
                ));
            }
            let qualified = [
                receipt.update_request_sha256.is_some(),
                receipt.update_capabilities_sha256.is_some(),
                receipt.update_provider.is_some(),
            ];
            if qualified.iter().any(|value| *value) && qualified.iter().any(|value| !*value) {
                return Err(format_error(
                    "the Linux mutation receipt has partial updater evidence",
                ));
            }
            if let Some(provider) = &receipt.update_provider {
                validate_update_provider(provider)?;
            }
        }
        _ => return Err(format_error("the mutation operation is unsupported")),
    }
    Ok(MutationStatus {
        operation: receipt.operation,
        plan_id: receipt.plan_id,
        dispatch_intent_sha256: receipt.dispatch_intent_sha256,
        mutation_count: receipt.mutation_count,
        state: receipt.state,
        observation_sha256: receipt.observation_sha256,
        intent_receipt_sha256: receipt.intent_receipt_sha256,
        terminal_receipt_sha256: receipt.terminal_receipt_sha256,
        local_intent_sha256: receipt.local_intent_sha256,
        ledger_key: receipt.ledger_key,
        issues: receipt.issues,
        orchard_recovery_revision: receipt.orchard_recovery_revision,
        storage_fence_sha256: receipt.storage_fence_sha256,
        update_request_sha256: receipt.update_request_sha256,
        update_capabilities_sha256: receipt.update_capabilities_sha256,
        update_provider: receipt.update_provider,
        receipt_sha256: receipt.receipt_sha256,
    })
}

fn run_process(driver: &Driver, request: &[u8], timeout: Duration) -> Result<ProcessOutput> {
    let started = Instant::now();
    let mut command = std::process::Command::new(&driver.entrypoint);
    command
        .args(["driver", "--protocol", "1", "--request", "-"])
        .current_dir(&driver.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A timeout must stop SSH and every helper the driver started too.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("start resize driver")?;
    let pid = child.id() as i32;
    let mut stdin = child.stdin.take().expect("piped resize driver stdin");
    let request = request.to_vec();
    let writer = std::thread::spawn(move || -> Result<()> {
        stdin
            .write_all(&request)
            .context("write resize driver request")?;
        stdin
            .write_all(b"\n")
            .context("finish resize driver request")?;
        Ok(())
    });
    let stdout = child.stdout.take().expect("piped resize driver stdout");
    let stderr = child.stderr.take().expect("piped resize driver stderr");
    let stdout = std::thread::spawn(move || bounded_read(stdout, MAX_STDOUT));
    let stderr = std::thread::spawn(move || bounded_read(stderr, MAX_STDERR));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                stop_group(pid, &mut child);
                let _ = writer.join();
                let _ = stdout.join();
                let _ = stderr.join();
                return Err(Error::from(error).context("wait for resize driver"));
            }
        }
        if started.elapsed() >= timeout {
            stop_group(pid, &mut child);
            let _ = writer.join();
            let _ = stdout.join();
            let _ = stderr.join();
            return Err(Error::new(Code::Timeout, "the resize driver timed out"));
        }
        std::thread::sleep(POLL);
    };
    // A helper which detached from the driver process can still hold either
    // pipe open. End the isolated group before joining any pipe reader.
    stop_group(pid, &mut child);
    writer
        .join()
        .map_err(|_| Error::new(Code::Io, "the resize driver input writer failed"))??;
    let stdout = stdout
        .join()
        .map_err(|_| Error::new(Code::Io, "the resize driver stdout reader failed"))??;
    let stderr = stderr
        .join()
        .map_err(|_| Error::new(Code::Io, "the resize driver stderr reader failed"))??;
    Ok(ProcessOutput {
        status,
        stdout,
        stderr,
    })
}

fn stop_group(pid: i32, child: &mut std::process::Child) {
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn bounded_read(mut input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut overflow = false;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(&buffer[..count.min(room)]);
        overflow |= count > room;
    }
    if overflow {
        return Err(Error::new(
            Code::TooLarge,
            "the resize driver output exceeded its limit",
        ));
    }
    Ok(kept)
}

fn validate_output(
    request: &Value,
    binding: &RequestBinding,
    output: ProcessOutput,
) -> Result<Invocation> {
    let diagnostics = String::from_utf8(output.stderr)
        .map_err(|_| format_error("the resize driver diagnostics are not UTF-8"))?;
    if output.stdout.last() != Some(&b'\n') {
        return Err(format_error(
            "the resize driver event stream is not newline terminated",
        ));
    }
    let lines: Vec<&[u8]> = output.stdout[..output.stdout.len() - 1]
        .split(|byte| *byte == b'\n')
        .collect();
    if !(lines.len() == 1 || lines.len() == 2) {
        return Err(format_error(
            "the resize driver returned an invalid event sequence",
        ));
    }
    let request_object = request
        .as_object()
        .ok_or_else(|| format_error("the resize driver request is not an object"))?;
    let run_id = request_object["run_id"].as_str().expect("validated run id");
    let operation = request_object["operation"]
        .as_str()
        .expect("validated operation");
    let target = &request_object["target"];
    let dispatch_intent_sha256 = request_object
        .get("dispatch_intent_sha256")
        .and_then(Value::as_str);
    let request_sha256 = &binding.request_sha256;
    if lines.len() == 2 {
        let event_value = parse_canonical_line(lines[0], "running event")?;
        let event: RunningEvent = serde_json::from_value(event_value).map_err(|error| {
            format_error(format!("the running event fields are invalid: {error}"))
        })?;
        if event.kind != "resize-hfs.driver.event.v1"
            || event.protocol != PROTOCOL
            || event.run_id != run_id
            || event.operation != operation
            || event.phase != operation
            || event.status != "running"
            || event.target != *target
            || event.request_sha256 != *request_sha256
        {
            return Err(format_error(
                "the resize driver running event is mismatched",
            ));
        }
    }
    let terminal_value = parse_canonical_line(lines[lines.len() - 1], "terminal event")?;
    verify_receipt(&terminal_value, "terminal")?;
    let terminal: TerminalEvent = serde_json::from_value(terminal_value)
        .map_err(|error| format_error(format!("the terminal event fields are invalid: {error}")))?;
    if terminal.kind != "resize-hfs.driver.terminal.v1"
        || terminal.protocol != PROTOCOL
        || terminal.run_id != run_id
        || terminal.operation != operation
        || terminal.phase != operation
        || terminal.target != *target
        || terminal.request_sha256 != *request_sha256
        || terminal.ticket_sha256 != binding.ticket_sha256
        || terminal.ssh_config_sha256 != binding.ssh_config_sha256
        || terminal.dispatch_intent_sha256.0.as_deref() != dispatch_intent_sha256
        || terminal.completed_at_ns == 0
        || terminal.automatic_retry
    {
        return Err(format_error("the resize driver terminal is mismatched"));
    }
    for (value, name) in [
        (&terminal.ticket_sha256, "ticket"),
        (&terminal.ssh_config_sha256, "SSH config"),
        (&terminal.intent_receipt_sha256, "intent receipt"),
        (&terminal.dispatch_intent_sha256.0, "dispatch intent"),
        (&terminal.ledger_key, "ledger key"),
    ] {
        if let Some(value) = value {
            require_sha(value, name)?;
        }
    }
    let dispatch_ok = match (terminal.mutation_count, terminal.dispatch_state.as_str()) {
        (0, "not-started") => true,
        (1, "possible" | "reported" | "replayed") => {
            matches!(operation, "ios-shrink" | "linux-apply")
        }
        _ => false,
    };
    if !dispatch_ok {
        return Err(format_error(
            "the resize driver terminal has invalid dispatch evidence",
        ));
    }
    if !matches!(operation, "ios-shrink" | "linux-apply")
        && (terminal.intent_receipt_sha256.is_some() || terminal.ledger_key.is_some())
    {
        return Err(format_error(
            "the resize driver terminal adds mutation evidence to a read-only operation",
        ));
    }
    if let Some(plan_id) = request_object.get("plan_id").and_then(Value::as_str) {
        if terminal.plan_id.as_deref() != Some(plan_id) {
            return Err(format_error(
                "the resize driver terminal names a different plan",
            ));
        }
    }
    let success = matches!(terminal.status.as_str(), "ok" | "needs-action");
    if success != output.status.success()
        || !matches!(
            terminal.status.as_str(),
            "ok" | "needs-action" | "blocked-inspection" | "failed"
        )
    {
        return Err(format_error(
            "the resize driver exit status disagrees with its terminal",
        ));
    }
    Ok(Invocation {
        terminal: Terminal {
            run_id: terminal.run_id,
            operation: terminal.operation,
            status: terminal.status,
            target: terminal.target,
            plan_id: terminal.plan_id,
            ticket_sha256: terminal.ticket_sha256,
            ssh_config_sha256: terminal.ssh_config_sha256,
            observed_identity: terminal.observed_identity,
            intent_receipt_sha256: terminal.intent_receipt_sha256,
            dispatch_intent_sha256: terminal.dispatch_intent_sha256.0,
            ledger_key: terminal.ledger_key,
            mutation_count: terminal.mutation_count,
            dispatch_state: terminal.dispatch_state,
            needs_action: terminal.needs_action,
            result: terminal.result,
            message: terminal.message,
            receipt_sha256: terminal.receipt_sha256,
        },
        diagnostics,
    })
}

fn validate_request(driver: &Driver, request: &Value, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_STDOUT {
        return Err(Error::new(
            Code::TooLarge,
            "the resize driver request is too large",
        ));
    }
    let object = request
        .as_object()
        .ok_or_else(|| format_error("the resize driver request is not an object"))?;
    if object.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL.into())
        || object
            .get("run_id")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || object
            .get("operation")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || !object.get("target").is_some_and(Value::is_object)
        || !object.get("records_directory").is_some_and(|value| {
            value
                .as_str()
                .is_some_and(|path| std::path::Path::new(path).is_absolute())
        })
        || !object
            .get("environment")
            .and_then(Value::as_str)
            .is_some_and(|value| matches!(value, "local" | "ios" | "native" | "linux"))
    {
        return Err(format_error(
            "the resize driver request lacks its protocol identity",
        ));
    }
    let operation = object["operation"].as_str().expect("validated operation");
    let dispatch_intent = object
        .get("dispatch_intent_sha256")
        .and_then(Value::as_str);
    if matches!(operation, "ios-shrink" | "linux-apply" | "status") {
        let intent = dispatch_intent.ok_or_else(|| {
            format_error("the resize driver mutation or status request lacks its dispatch intent")
        })?;
        require_sha(intent, "dispatch intent")?;
    } else if object
        .get("dispatch_intent_sha256")
        .is_some_and(|value| !value.is_null())
    {
        return Err(format_error(
            "a read-only resize driver request carries a dispatch intent",
        ));
    }
    let target = object["target"]
        .as_object()
        .expect("validated target object");
    let keys: std::collections::BTreeSet<_> = target.keys().map(String::as_str).collect();
    let expected =
        std::collections::BTreeSet::from(["board", "build", "capacity_bytes", "ecid", "product"]);
    let ecid = target.get("ecid").and_then(Value::as_str);
    if keys != expected
        || target.get("board").and_then(Value::as_str) != Some(driver.target.board.as_str())
        || target.get("product").and_then(Value::as_str) != Some(driver.target.product.as_str())
        || target.get("build").and_then(Value::as_str) != Some(driver.target.ios_build.as_str())
        || target.get("capacity_bytes").and_then(Value::as_u64)
            != Some(driver.target.capacity_bytes)
        || !ecid.is_some_and(canonical_ecid)
    {
        return Err(format_error(
            "the resize driver request target differs from the verified bundle",
        ));
    }
    Ok(())
}

fn bind_request(driver: &Driver, request: &Value) -> Result<RequestBinding> {
    let object = request.as_object().expect("validated request object");
    let mut bound = object.clone();
    bound.remove("records_directory");
    let ticket_sha256 = bound
        .get("ticket")
        .and_then(Value::as_str)
        .map(|path| bounded_file_digest(path, 32 << 10, "resize recovery ticket"))
        .transpose()?;
    if let Some(digest) = &ticket_sha256 {
        bound.insert("ticket_sha256".into(), Value::String(digest.clone()));
    }
    let ssh_config_sha256 = bound
        .get("ssh")
        .and_then(Value::as_object)
        .and_then(|ssh| ssh.get("config"))
        .and_then(Value::as_str)
        .map(|path| bounded_file_digest(path, 1 << 20, "resize SSH config"))
        .transpose()?;
    if let Some(digest) = &ssh_config_sha256 {
        bound.insert("ssh_config_sha256".into(), Value::String(digest.clone()));
    }
    if object.get("operation").and_then(Value::as_str) == Some("ios-prepare") {
        bound.insert(
            "ios_package_sha256".into(),
            Value::String(driver.ios_package_sha256.clone()),
        );
        bound.insert(
            "ios_worker_sha256".into(),
            Value::String(driver.ios_worker_sha256.clone()),
        );
    }
    Ok(RequestBinding {
        request_sha256: hex_digest(&canonical_bytes(&Value::Object(bound))?),
        ticket_sha256,
        ssh_config_sha256,
    })
}

fn bounded_file_digest(path: &str, limit: u64, name: &str) -> Result<String> {
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return Err(format_error(format!("the {name} path is not absolute")));
    }
    let file = std::fs::File::open(path).context(path.display())?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(
            Code::TooLarge,
            format!("the {name} is too large"),
        ));
    }
    Ok(hex_digest(&bytes))
}

fn canonical_ecid(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("0x") else {
        return false;
    };
    if !(8..=16).contains(&hex.len())
        || !hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return false;
    }
    u64::from_str_radix(hex, 16).is_ok_and(|number| format!("0x{number:x}") == value)
}

fn validate_update_provider(provider: &UpdateProvider) -> Result<()> {
    let valid_dev = provider.dev.split_once(':').is_some_and(|(major, minor)| {
        !major.is_empty()
            && !minor.is_empty()
            && major.bytes().all(|byte| byte.is_ascii_digit())
            && minor.bytes().all(|byte| byte.is_ascii_digit())
    });
    if provider.name != "applesftl0" || !valid_dev {
        return Err(format_error(
            "the Linux mutation receipt names another update provider",
        ));
    }
    Ok(())
}

fn parse_canonical_line(line: &[u8], name: &str) -> Result<Value> {
    let value: Value = serde_json::from_slice(line).map_err(|error| {
        format_error(format!("the resize driver {name} is invalid JSON: {error}"))
    })?;
    if canonical_bytes(&value)?.as_slice() != line {
        return Err(format_error(format!(
            "the resize driver {name} is not canonical JSON"
        )));
    }
    Ok(value)
}

fn verify_receipt(value: &Value, name: &str) -> Result<()> {
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error(format!("the resize driver {name} is not an object")))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error(format!("the resize driver {name} lacks a receipt")))?;
    require_sha(&receipt, name)?;
    let expected = hex_digest(&canonical_bytes(&Value::Object(body))?);
    if receipt != expected {
        return Err(format_error(format!(
            "the resize driver {name} receipt is corrupt"
        )));
    }
    Ok(())
}

fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical(value.clone()))
        .map_err(|error| format_error(format!("cannot encode resize driver JSON: {error}")))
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
            "the resize driver {name} digest is invalid"
        )));
    }
    Ok(())
}

fn require_revision(value: &str, name: &str) -> Result<()> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!(
            "the resize driver {name} is not a full lowercase commit"
        )));
    }
    Ok(())
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const PLAN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn request() -> Value {
        json!({
            "dispatch_intent_sha256": HASH,
            "environment": "ios",
            "operation": "status",
            "plan_id": PLAN,
            "protocol": 1,
            "records_directory": "/private/tmp/resize-records",
            "run_id": "status-ios",
            "ssh": {"alias": "p105-ios", "config": "/private/tmp/ssh-config"},
            "target": {
                "board": "p105", "build": "13G36", "capacity_bytes": 64000000000u64,
                "ecid": "0x1f5e41c7da8", "product": "iPad2,5"
            }
        })
    }

    fn with_receipt(mut value: Value) -> Value {
        let receipt = hex_digest(&canonical_bytes(&value).unwrap());
        value
            .as_object_mut()
            .unwrap()
            .insert("receipt_sha256".into(), Value::String(receipt));
        value
    }

    fn mutation(state: &str) -> Value {
        let mut value = json!({
            "dispatch_intent_sha256": HASH,
            "intent_receipt_sha256": null,
            "issues": [],
            "kind": "resize-hfs.driver.mutation-status.v1",
            "ledger_key": HASH,
            "local_intent_sha256": null,
            "mutation_count": if state == "not-started" { 0 } else { 1 },
            "observation_sha256": HASH,
            "operation": "ios-shrink",
            "plan_id": PLAN,
            "schema": 1,
            "state": state,
            "terminal_receipt_sha256": null
        });
        if state == "inspection-required" {
            value["local_intent_sha256"] = Value::String(HASH.into());
        } else if state == "completed" {
            value["intent_receipt_sha256"] = Value::String(HASH.into());
            value["terminal_receipt_sha256"] = Value::String(HASH.into());
        }
        with_receipt(value)
    }

    fn driver(entrypoint: std::path::PathBuf) -> Driver {
        Driver {
            root: entrypoint
                .parent()
                .unwrap_or_else(|| std::path::Path::new("/"))
                .to_owned(),
            entrypoint,
            platform: "darwin-arm64".into(),
            protocol: 1,
            index_sha256: HASH.into(),
            archive_sha256: HASH.into(),
            manifest_sha256: HASH.into(),
            source_repository: "shaynelegault/resize-hfs".into(),
            source_revision: "a".repeat(40),
            driver_revision: "b".repeat(40),
            driver_topics: [
                "1".repeat(40),
                "2".repeat(40),
                "3".repeat(40),
                "b".repeat(40),
            ],
            ios_package_sha256: HASH.into(),
            ios_worker_sha256: HASH.into(),
            orchard_recovery_revision: "c".repeat(40),
            storage_fence_sha256: HASH.into(),
            target: super::super::artifact::Target {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                capacity_bytes: 64_000_000_000,
                data_target_bytes: 40u64 << 30,
            },
        }
    }

    fn test_driver() -> Driver {
        driver("/bin/true".into())
    }

    fn script(source: &str) -> (tempfile::TempDir, Driver) {
        let directory = tempfile::tempdir().unwrap();
        let entrypoint = directory.path().join("resize-hfs");
        std::fs::write(&entrypoint, format!("#!/bin/sh\n{source}\n")).unwrap();
        let mut mode = std::fs::metadata(&entrypoint).unwrap().permissions();
        mode.set_mode(0o755);
        std::fs::set_permissions(&entrypoint, mode).unwrap();
        let driver = driver(entrypoint);
        (directory, driver)
    }

    fn transcript(state: &str) -> ProcessOutput {
        let request = request();
        let request_sha = HASH;
        let status = if state == "inspection-required" {
            "blocked-inspection"
        } else {
            "ok"
        };
        let running = json!({
            "kind": "resize-hfs.driver.event.v1", "operation": "status",
            "phase": "status", "protocol": 1, "request_sha256": request_sha,
            "run_id": "status-ios", "status": "running", "target": request["target"]
        });
        let terminal = with_receipt(json!({
            "automatic_retry": false, "completed_at_ns": 1, "dispatch_state": "not-started",
            "dispatch_intent_sha256": HASH,
            "intent_receipt_sha256": null, "kind": "resize-hfs.driver.terminal.v1",
            "ledger_key": null, "message": null, "mutation_count": 0,
            "needs_action": if state == "inspection-required" { Some("inspect-media") } else { None },
            "observed_identity": null, "operation": "status", "phase": "status",
            "plan_id": PLAN, "protocol": 1, "request_sha256": request_sha,
            "result": {"mutationStatus": mutation(state)}, "run_id": "status-ios",
            "ssh_config_sha256": HASH, "status": status, "target": request["target"],
            "ticket_sha256": null
        }));
        let mut stdout = canonical_bytes(&running).unwrap();
        stdout.push(b'\n');
        stdout.extend(canonical_bytes(&terminal).unwrap());
        stdout.push(b'\n');
        ProcessOutput {
            status: ExitStatus::from_raw(if state == "inspection-required" {
                256
            } else {
                0
            }),
            stdout,
            stderr: Vec::new(),
        }
    }

    fn validated(state: &str) -> Invocation {
        let request = request();
        validate_output(&request, &binding(), transcript(state)).unwrap()
    }

    fn binding() -> RequestBinding {
        RequestBinding {
            request_sha256: HASH.into(),
            ticket_sha256: None,
            ssh_config_sha256: Some(HASH.into()),
        }
    }

    #[test]
    fn completed_status_is_accepted() {
        let invocation = validated("completed");
        let status =
            mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN).unwrap();
        assert_eq!(status.state, MutationState::Completed);
        assert_eq!(status.dispatch_intent_sha256, HASH);
        assert_eq!(status.mutation_count, 1);
    }

    #[test]
    fn not_started_status_is_accepted() {
        let invocation = validated("not-started");
        assert_eq!(
            mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN)
                .unwrap()
                .state,
            MutationState::NotStarted
        );
    }

    #[test]
    fn inspection_required_status_is_accepted_as_a_gate() {
        let invocation = validated("inspection-required");
        assert_eq!(
            mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN)
                .unwrap()
                .state,
            MutationState::InspectionRequired
        );
    }

    #[test]
    fn corrupt_mutation_receipt_is_rejected() {
        let mut output = transcript("completed");
        let mut lines: Vec<Value> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        lines[1]["result"]["mutationStatus"]["observation_sha256"] = Value::String(
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".into(),
        );
        lines[1] = {
            let mut body = lines[1].as_object().unwrap().clone();
            body.remove("receipt_sha256");
            with_receipt(Value::Object(body))
        };
        output.stdout = lines
            .into_iter()
            .flat_map(|line| {
                let mut bytes = canonical_bytes(&line).unwrap();
                bytes.push(b'\n');
                bytes
            })
            .collect();
        let request = request();
        let invocation = validate_output(&request, &binding(), output).unwrap();
        assert!(mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN).is_err());
    }

    #[test]
    fn mismatched_plan_is_rejected() {
        let invocation = validated("completed");
        assert!(mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", HASH).is_err());
    }

    #[test]
    fn completed_status_requires_durable_intent_and_terminal_evidence() {
        let mut invocation = validated("completed");
        let receipt = invocation.terminal.result.as_mut().unwrap()["mutationStatus"]
            .as_object_mut()
            .unwrap();
        receipt.insert("intent_receipt_sha256".into(), Value::Null);
        receipt.insert("terminal_receipt_sha256".into(), Value::Null);
        receipt.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(receipt.clone())).unwrap());
        receipt.insert("receipt_sha256".into(), Value::String(digest));
        assert!(mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN).is_err());
    }

    #[test]
    fn completed_status_requires_one_recorded_mutation() {
        let mut invocation = validated("completed");
        let receipt = invocation.terminal.result.as_mut().unwrap()["mutationStatus"]
            .as_object_mut()
            .unwrap();
        receipt.insert("mutation_count".into(), Value::from(0));
        receipt.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(receipt.clone())).unwrap());
        receipt.insert("receipt_sha256".into(), Value::String(digest));
        assert!(mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN).is_err());
    }

    #[test]
    fn status_request_requires_a_dispatch_intent_before_spawn() {
        let driver = test_driver();
        let mut request = request();
        request
            .as_object_mut()
            .unwrap()
            .remove("dispatch_intent_sha256");
        let bytes = canonical_bytes(&request).unwrap();
        assert!(validate_request(&driver, &request, &bytes).is_err());

        for operation in ["ios-shrink", "linux-apply"] {
            request["operation"] = Value::String(operation.into());
            let bytes = canonical_bytes(&request).unwrap();
            assert!(validate_request(&driver, &request, &bytes).is_err());
        }

        request["operation"] = Value::String("ios-plan".into());
        request["dispatch_intent_sha256"] = Value::String(HASH.into());
        let bytes = canonical_bytes(&request).unwrap();
        assert!(validate_request(&driver, &request, &bytes).is_err());
    }

    fn linux_receipt(revision: &str, fence: &str) -> Value {
        with_receipt(json!({
            "dispatch_intent_sha256": HASH,
            "intent_receipt_sha256": HASH, "issues": [],
            "kind": "resize-hfs.driver.mutation-status.v1", "ledger_key": HASH,
            "local_intent_sha256": null, "mutation_count": 1,
            "observation_sha256": HASH,
            "operation": "linux-apply", "orchard_recovery_revision": revision,
            "plan_id": PLAN, "schema": 1, "state": "completed",
            "storage_fence_sha256": fence, "terminal_receipt_sha256": HASH,
            "update_capabilities_sha256": HASH,
            "update_provider": {"dev": "8:0", "name": "applesftl0"},
            "update_request_sha256": HASH
        }))
    }

    #[test]
    fn linux_status_is_bound_to_the_verified_recovery_pins() {
        let driver = test_driver();
        let mut invocation = validated("completed");
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = linux_receipt(
            &driver.orchard_recovery_revision,
            &driver.storage_fence_sha256,
        );
        let status =
            mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).unwrap();
        assert_eq!(status.state, MutationState::Completed);
        assert_eq!(status.update_request_sha256.as_deref(), Some(HASH));
        assert_eq!(status.update_capabilities_sha256.as_deref(), Some(HASH));
        assert_eq!(
            status.update_provider,
            Some(UpdateProvider {
                name: "applesftl0".into(),
                dev: "8:0".into(),
            })
        );
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] =
            linux_receipt(&"d".repeat(40), &driver.storage_fence_sha256);
        assert!(mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).is_err());
    }

    #[test]
    fn linux_definitive_status_requires_canonical_updater_evidence() {
        let driver = test_driver();
        for field in [
            "update_request_sha256",
            "update_capabilities_sha256",
            "update_provider",
        ] {
            let mut invocation = validated("completed");
            let mut receipt = linux_receipt(
                &driver.orchard_recovery_revision,
                &driver.storage_fence_sha256,
            );
            receipt.as_object_mut().unwrap().remove(field);
            let body = receipt.as_object_mut().unwrap();
            body.remove("receipt_sha256");
            let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
            body.insert("receipt_sha256".into(), Value::String(digest));
            invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt;
            assert!(mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).is_err());
        }

        for provider in [
            json!({"dev": "8:a", "name": "applesftl0"}),
            json!({"dev": "8:0", "name": "another-device"}),
            json!({"dev": "8", "name": "applesftl0"}),
        ] {
            let mut invocation = validated("completed");
            let mut receipt = linux_receipt(
                &driver.orchard_recovery_revision,
                &driver.storage_fence_sha256,
            );
            receipt["update_provider"] = provider;
            let body = receipt.as_object_mut().unwrap();
            body.remove("receipt_sha256");
            let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
            body.insert("receipt_sha256".into(), Value::String(digest));
            invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt;
            assert!(mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).is_err());
        }
    }

    #[test]
    fn linux_inspection_keeps_present_null_updater_fields() {
        let driver = test_driver();
        let mut invocation = validated("inspection-required");
        let mut receipt = linux_receipt(
            &driver.orchard_recovery_revision,
            &driver.storage_fence_sha256,
        );
        receipt["state"] = Value::String("inspection-required".into());
        receipt["update_request_sha256"] = Value::Null;
        receipt["update_capabilities_sha256"] = Value::Null;
        receipt["update_provider"] = Value::Null;
        let body = receipt.as_object_mut().unwrap();
        body.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
        body.insert("receipt_sha256".into(), Value::String(digest));
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt.clone();
        let status =
            mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).unwrap();
        assert!(status.update_request_sha256.is_none());
        assert!(status.update_capabilities_sha256.is_none());
        assert!(status.update_provider.is_none());

        receipt["update_request_sha256"] = Value::String(HASH.into());
        let body = receipt.as_object_mut().unwrap();
        body.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
        body.insert("receipt_sha256".into(), Value::String(digest));
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt.clone();
        assert!(mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).is_err());

        receipt["update_request_sha256"] = Value::Null;
        receipt.as_object_mut().unwrap().remove("update_provider");
        let body = receipt.as_object_mut().unwrap();
        body.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
        body.insert("receipt_sha256".into(), Value::String(digest));
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt;
        assert!(mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).is_err());
    }

    #[test]
    fn linux_not_started_status_retains_updater_evidence() {
        let driver = test_driver();
        let mut invocation = validated("not-started");
        let mut receipt = linux_receipt(
            &driver.orchard_recovery_revision,
            &driver.storage_fence_sha256,
        );
        receipt["state"] = Value::String("not-started".into());
        receipt["mutation_count"] = Value::from(0);
        receipt["intent_receipt_sha256"] = Value::Null;
        receipt["terminal_receipt_sha256"] = Value::Null;
        let body = receipt.as_object_mut().unwrap();
        body.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
        body.insert("receipt_sha256".into(), Value::String(digest));
        invocation.terminal.result.as_mut().unwrap()["mutationStatus"] = receipt;
        let status =
            mutation_status(&driver, &invocation.terminal, "linux-apply", PLAN).unwrap();
        assert_eq!(status.state, MutationState::NotStarted);
        assert_eq!(status.update_request_sha256.as_deref(), Some(HASH));
        assert_eq!(status.update_capabilities_sha256.as_deref(), Some(HASH));
        assert_eq!(status.update_provider.unwrap().dev, "8:0");
    }

    #[test]
    fn mutation_status_is_bound_to_the_terminal_dispatch_intent() {
        let mut invocation = validated("completed");
        let receipt = invocation.terminal.result.as_mut().unwrap()["mutationStatus"]
            .as_object_mut()
            .unwrap();
        receipt.insert("dispatch_intent_sha256".into(), Value::String("c".repeat(64)));
        receipt.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(receipt.clone())).unwrap());
        receipt.insert("receipt_sha256".into(), Value::String(digest));
        assert!(mutation_status(&test_driver(), &invocation.terminal, "ios-shrink", PLAN).is_err());
    }

    #[test]
    fn terminal_dispatch_intent_is_required_and_bound_to_the_request() {
        for replacement in [None, Some(Value::String("c".repeat(64)))] {
            let mut output = transcript("completed");
            let mut lines: Vec<Value> = output
                .stdout
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(|line| serde_json::from_slice(line).unwrap())
                .collect();
            let body = lines[1].as_object_mut().unwrap();
            match replacement.clone() {
                Some(value) => {
                    body.insert("dispatch_intent_sha256".into(), value);
                }
                None => {
                    body.remove("dispatch_intent_sha256");
                }
            }
            body.remove("receipt_sha256");
            let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
            body.insert("receipt_sha256".into(), Value::String(digest));
            output.stdout = lines
                .into_iter()
                .flat_map(|line| {
                    let mut bytes = canonical_bytes(&line).unwrap();
                    bytes.push(b'\n');
                    bytes
                })
                .collect();
            assert!(validate_output(&request(), &binding(), output).is_err());
        }
    }

    #[test]
    fn read_only_terminal_carries_an_explicit_null_dispatch_intent() {
        let driver = test_driver();
        let mut request = request();
        request["operation"] = Value::String("ios-plan".into());
        request.as_object_mut().unwrap().remove("dispatch_intent_sha256");
        let request_bytes = canonical_bytes(&request).unwrap();
        validate_request(&driver, &request, &request_bytes).unwrap();

        let mut output = transcript("completed");
        let mut lines: Vec<Value> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        lines[0]["operation"] = Value::String("ios-plan".into());
        lines[0]["phase"] = Value::String("ios-plan".into());
        lines[1]["operation"] = Value::String("ios-plan".into());
        lines[1]["phase"] = Value::String("ios-plan".into());
        lines[1]["dispatch_intent_sha256"] = Value::Null;
        lines[1]["result"] = Value::Null;
        let body = lines[1].as_object_mut().unwrap();
        body.remove("receipt_sha256");
        let digest = hex_digest(&canonical_bytes(&Value::Object(body.clone())).unwrap());
        body.insert("receipt_sha256".into(), Value::String(digest));
        output.stdout = lines
            .into_iter()
            .flat_map(|line| {
                let mut bytes = canonical_bytes(&line).unwrap();
                bytes.push(b'\n');
                bytes
            })
            .collect();
        let invocation = validate_output(&request, &binding(), output).unwrap();
        assert!(invocation.terminal.dispatch_intent_sha256.is_none());
    }

    #[test]
    fn noncanonical_and_extra_events_are_rejected() {
        let request = request();
        let mut output = transcript("completed");
        output.stdout.splice(0..0, b"{}\n".iter().copied());
        assert!(validate_output(&request, &binding(), output).is_err());
        let mut blank = transcript("completed");
        blank.stdout.push(b'\n');
        assert!(validate_output(&request, &binding(), blank).is_err());
    }

    #[test]
    fn a_replayed_terminal_without_a_running_event_is_accepted() {
        let request = request();
        let mut output = transcript("completed");
        let first = output
            .stdout
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap();
        output.stdout.drain(..=first);
        assert!(validate_output(&request, &binding(), output).is_ok());
    }

    #[test]
    fn outer_receipt_request_binding_and_exit_status_are_enforced() {
        let request = request();
        let mut corrupt = transcript("completed");
        let last = corrupt.stdout.len() - 2;
        corrupt.stdout[last] ^= 1;
        assert!(validate_output(&request, &binding(), corrupt).is_err());

        let mut wrong_request = binding();
        wrong_request.request_sha256 = "f".repeat(64);
        assert!(validate_output(&request, &wrong_request, transcript("completed")).is_err());

        let mut wrong_exit = transcript("completed");
        wrong_exit.status = ExitStatus::from_raw(256);
        assert!(validate_output(&request, &binding(), wrong_exit).is_err());
    }

    #[test]
    fn request_digest_binds_frozen_inputs_and_excludes_the_records_path() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("ssh-config");
        let ticket = directory.path().join("ticket.json");
        std::fs::write(&config, b"Host p105\n  HostName localhost\n").unwrap();
        std::fs::write(&ticket, b"qualified ticket bytes").unwrap();
        let mut request = request();
        request["ssh"]["config"] = Value::String(config.display().to_string());
        request["ticket"] = Value::String(ticket.display().to_string());
        let driver = test_driver();
        let binding = bind_request(&driver, &request).unwrap();
        let mut expected = request.as_object().unwrap().clone();
        expected.remove("records_directory");
        expected.insert(
            "ticket_sha256".into(),
            Value::String(hex_digest(b"qualified ticket bytes")),
        );
        expected.insert(
            "ssh_config_sha256".into(),
            Value::String(hex_digest(b"Host p105\n  HostName localhost\n")),
        );
        let prepared = prepare(&driver, &request).unwrap();
        assert_eq!(
            binding.request_sha256,
            hex_digest(&canonical_bytes(&Value::Object(expected)).unwrap())
        );
        assert_eq!(prepared.request_sha256(), binding.request_sha256);
        assert_eq!(prepared.request(), &request);

        std::fs::write(&config, b"Host changed\n  HostName localhost\n").unwrap();
        assert_eq!(prepared.request_sha256(), binding.request_sha256);
        assert_ne!(
            prepare(&driver, &request).unwrap().request_sha256(),
            binding.request_sha256
        );

        request["operation"] = Value::String("ios-prepare".into());
        request.as_object_mut().unwrap().remove("ticket");
        let prepared = bind_request(&driver, &request).unwrap();
        assert_ne!(prepared.request_sha256, binding.request_sha256);
    }

    #[test]
    fn output_limit_is_enforced_while_the_pipe_is_drained() {
        assert_eq!(
            bounded_read(&b"12345"[..], 4).unwrap_err().code,
            Code::TooLarge
        );
    }

    #[test]
    fn timeout_covers_a_driver_which_does_not_read_its_request() {
        let (_directory, driver) = script("sleep 30");
        let started = Instant::now();
        let error =
            run_process(&driver, &vec![b'x'; MAX_STDOUT], Duration::from_millis(75)).unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_descendant_holding_the_output_pipe_is_stopped_before_join() {
        let (_directory, driver) = script("dd of=/dev/null 2>/dev/null; (sleep 30) & exit 0");
        let started = Instant::now();
        let output = run_process(&driver, b"{}", Duration::from_secs(2)).unwrap();
        assert!(output.status.success());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn receipt_serialization_is_independent_of_map_insertion_order() {
        let mut map = Map::new();
        map.insert("z".into(), json!(1));
        map.insert("a".into(), json!(2));
        assert_eq!(
            canonical_bytes(&Value::Object(map)).unwrap(),
            br#"{"a":2,"z":1}"#
        );
    }
}
