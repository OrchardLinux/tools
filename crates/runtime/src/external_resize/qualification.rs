//! Keeps the completed install journal and its per-target run lease locked
//! through autonomous installed-system qualification.

use super::journal::LinuxRouteBinding;
use super::launch_receipt::QualificationReceipt;
use super::run_discovery::{RunDisposition, RunLease};
use crate::install_guard::InstallGuard;
use orchard_cache::{Code, Error, Result};
use orchard_flow::LaunchReceipt;
use std::path::Path;

/// The next safe action for a completed install run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The installed session was already qualified and durably recorded.
    Qualified(QualificationReceipt),
    /// Launch the installed system with this exact retained Linux route.
    LaunchRequired(LinuxRouteBinding),
}

/// One completed run retained for autonomous installed-system qualification.
///
/// Construction authenticates the journal-issued completion capability and
/// durably marks the ECID registry complete. The held lease excludes another
/// process until this value is dropped.
#[derive(Debug)]
pub struct QualificationRun {
    lease: RunLease,
    guard: InstallGuard,
}

impl QualificationRun {
    /// Joins a completed install guard to its exact per-target lease.
    ///
    /// This works both immediately after phase nine and after reopening a
    /// completed run for qualification. The completion capability binds the
    /// run UUID, target identity and journal directory.
    pub fn retain(mut lease: RunLease, guard: InstallGuard) -> Result<Self> {
        let completed = guard.completed_run_receipt()?;
        lease.mark_completed(&completed)?;
        if lease.disposition() != RunDisposition::ResumeQualification {
            return Err(Error::new(
                Code::Refused,
                "the completed resize run is not retained for qualification",
            ));
        }
        Ok(Self { lease, guard })
    }

    pub fn run_id(&self) -> &str {
        self.lease.run_id()
    }

    pub fn directory(&self) -> &Path {
        self.lease.directory()
    }

    /// A clone for the normal driver. The live journal and lease remain held
    /// by this run while the driver observes autonomous launch evidence.
    pub fn install_guard(&self) -> InstallGuard {
        self.guard.clone()
    }

    /// Reopens prior evidence or returns the exact retained route required for
    /// the first autonomous launch.
    pub fn state(&self) -> Result<State> {
        match self.guard.autonomous_launch_receipt()? {
            Some(receipt) => Ok(State::Qualified(receipt)),
            None => Ok(State::LaunchRequired(self.guard.retained_linux_route()?)),
        }
    }

    /// Durably records the observed installed session. An equal retry repairs
    /// an interrupted directory sync and returns the same receipt.
    pub fn record(&self, launch: &LaunchReceipt) -> Result<QualificationReceipt> {
        self.guard.persist_autonomous_launch(launch)
    }
}
