//! Binds one guarded install to the exact Plan bytes accepted by recovery.

use orchard_cache::{Code, Error, Result};
use orchard_usb::install::{Info, Phase};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Prepared,
    Accepted,
    Complete,
}

/// Evidence for a canonical P105 install. Older receivers remain usable when
/// no guard is created for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    expected: String,
    state: State,
}

impl Guard {
    /// Hashes the exact payload later passed to
    /// [`orchard_usb::install::Session::plan_payload`].
    pub fn new(payload: &[u8]) -> Guard {
        Guard::from_sha256(&hex(Sha256::digest(payload).as_slice()))
            .expect("a computed SHA-256 is canonical")
    }

    /// Reopens a guard from the digest held by the install journal.
    pub fn from_sha256(expected: &str) -> Result<Guard> {
        if !lower_sha256(expected) {
            return Err(format_error(
                "the journal has an invalid Plan digest".into(),
            ));
        }
        Ok(Guard {
            expected: expected.into(),
            state: State::Prepared,
        })
    }

    pub fn expected(&self) -> &str {
        &self.expected
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Checks one Info response. Every reconnect after Plan acceptance must
    /// repeat the same digest. Ready and failed have no Plan digest in
    /// protocol 1.
    pub fn observe_info(&mut self, info: &Info) -> Result<()> {
        match (self.state, info.phase) {
            (State::Prepared, Phase::Ready | Phase::Failed) | (State::Accepted, Phase::Failed) => {
                if info.plan_sha256.is_some() {
                    return Err(format_error(format!(
                        "the install system reported Plan evidence while {:?}",
                        info.phase
                    )));
                }
            }
            (
                State::Prepared | State::Accepted,
                Phase::Planned | Phase::StreamIncomplete | Phase::Finishing,
            ) => {
                self.require(info.plan_sha256.as_deref(), "Info")?;
                self.state = State::Accepted;
            }
            (_, Phase::Done) => {
                self.require(info.plan_sha256.as_deref(), "Info")?;
                self.state = State::Complete;
            }
            (State::Accepted, Phase::Ready) => {
                return Err(format_error(
                    "the guarded install system lost its accepted Plan on reconnect".into(),
                ));
            }
            (State::Complete, phase) => {
                return Err(format_error(format!(
                    "the completed guarded install regressed to {phase:?}"
                )));
            }
        }
        Ok(())
    }

    /// Checks the digest repeated beside a Done event.
    pub fn observe_done(&mut self, plan_sha256: Option<&str>) -> Result<()> {
        self.require(plan_sha256, "Done")?;
        self.state = State::Complete;
        Ok(())
    }

    fn require(&self, observed: Option<&str>, source: &str) -> Result<()> {
        let observed = observed.ok_or_else(|| {
            format_error(format!(
                "the guarded install system omitted plan_sha256 from {source}"
            ))
        })?;
        if !lower_sha256(observed) {
            return Err(format_error(format!(
                "the guarded install system sent an invalid plan_sha256 in {source}"
            )));
        }
        if observed != self.expected {
            return Err(format_error(format!(
                "the guarded install system changed the Plan digest in {source}: expected {}, got {observed}",
                self.expected
            )));
        }
        Ok(())
    }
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

fn format_error(message: String) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const PLAN: &[u8] = br#"{"version":1}"#;
    const PLAN_SHA: &str = "2430f1a2ad2982d0067885488a4c89e21ad1d7c83b115ba8f1b20acc88dfaea8";

    fn info(phase: Phase, digest: Option<&str>) -> Info {
        Info {
            protocol: 1,
            ecid: Some("aaaabbbbccc".into()),
            board: "p105ap".into(),
            boot_id: "boot-a".into(),
            phase,
            plan_sha256: digest.map(str::to_owned),
            staged: Vec::new(),
            stream: None,
            record: None,
            error: None,
        }
    }

    #[test]
    fn hashes_the_exact_raw_plan_bytes() {
        let compact = Guard::new(PLAN);
        let spaced = Guard::new(br#"{ "version": 1 }"#);
        assert_eq!(compact.expected(), PLAN_SHA);
        assert_eq!(
            spaced.expected(),
            "ccf09d78163ff5dbe1efb47ac1de94696c4e96e2a9979ac74ddcc3a69325aefd"
        );
        assert_ne!(compact.expected(), spaced.expected());
    }

    #[test]
    fn matching_reconnects_advance_and_keep_the_binding() {
        let mut guard = Guard::from_sha256(PLAN_SHA).unwrap();
        guard.observe_info(&info(Phase::Ready, None)).unwrap();
        assert_eq!(guard.state(), State::Prepared);
        guard
            .observe_info(&info(Phase::Planned, Some(PLAN_SHA)))
            .unwrap();
        guard
            .observe_info(&info(Phase::Finishing, Some(PLAN_SHA)))
            .unwrap();
        assert_eq!(guard.state(), State::Accepted);
        guard
            .observe_info(&info(Phase::Done, Some(PLAN_SHA)))
            .unwrap();
        assert_eq!(guard.state(), State::Complete);
    }

    #[test]
    fn a_journal_digest_must_be_canonical() {
        assert!(Guard::from_sha256("short").is_err());
        assert!(Guard::from_sha256(
            "2430F1A2AD2982D0067885488A4C89E21AD1D7C83B115BA8F1B20ACC88DFAEA8"
        )
        .is_err());
    }

    #[test]
    fn a_reconnect_cannot_swap_the_digest() {
        let mut guard = Guard::new(PLAN);
        guard
            .observe_info(&info(Phase::Planned, Some(PLAN_SHA)))
            .unwrap();
        let error = guard
            .observe_info(&info(
                Phase::StreamIncomplete,
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            ))
            .unwrap_err();
        assert!(error.to_string().contains("changed the Plan digest"));
        assert_eq!(guard.state(), State::Accepted);
    }

    #[test]
    fn accepted_plan_cannot_regress_to_ready() {
        let mut guard = Guard::new(PLAN);
        guard
            .observe_info(&info(Phase::Planned, Some(PLAN_SHA)))
            .unwrap();
        assert!(guard.observe_info(&info(Phase::Ready, None)).is_err());
        assert_eq!(guard.state(), State::Accepted);
    }

    #[test]
    fn completed_plan_cannot_regress() {
        let mut guard = Guard::new(PLAN);
        guard.observe_done(Some(PLAN_SHA)).unwrap();
        assert!(guard
            .observe_info(&info(Phase::Finishing, Some(PLAN_SHA)))
            .is_err());
        assert_eq!(guard.state(), State::Complete);
        guard
            .observe_info(&info(Phase::Done, Some(PLAN_SHA)))
            .unwrap();
    }

    #[test]
    fn guarded_post_plan_info_requires_a_canonical_digest() {
        for digest in [
            None,
            Some("ABCDEF"),
            Some("2430F1A2AD2982D0067885488A4C89E21AD1D7C83B115BA8F1B20ACC88DFAEA8"),
        ] {
            let mut guard = Guard::new(PLAN);
            assert!(guard.observe_info(&info(Phase::Planned, digest)).is_err());
            assert_eq!(guard.state(), State::Prepared);
        }
    }

    #[test]
    fn done_requires_the_same_digest() {
        let mut guard = Guard::new(PLAN);
        assert!(guard.observe_done(None).is_err());
        assert!(guard
            .observe_done(Some(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            ))
            .is_err());
        assert_eq!(guard.state(), State::Prepared);
        guard.observe_done(Some(PLAN_SHA)).unwrap();
        assert_eq!(guard.state(), State::Complete);
    }

    #[test]
    fn legacy_parsed_info_can_omit_the_field() {
        let parsed: Info = serde_json::from_value(serde_json::json!({
            "protocol": 1,
            "ecid": "aaaabbbbccc",
            "board": "p105ap",
            "boot_id": "boot-a",
            "phase": "ready",
            "staged": [],
            "stream": null,
            "record": null,
            "error": null
        }))
        .unwrap();
        assert_eq!(parsed.plan_sha256, None);
        let _: Option<Value> = parsed.record;
    }
}
