//! Thin facade for candidate verification command parsing, nsh test reporting,
//! failure diagnostics/fingerprinting, and parallel/serial execution scheduling.

mod command;
mod diagnostics;
mod nsh_report;
mod runner;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use command::{Step, StepOutput, has_typecheck, suite_steps};
#[allow(unused_imports)]
pub(crate) use diagnostics::failure_observations;
#[allow(unused_imports)]
pub(super) use diagnostics::{error_fingerprint, normalize_error_fingerprint};
#[allow(unused_imports)]
pub(crate) use runner::CandidateTests;
#[allow(unused_imports)]
pub(super) use runner::{
    CancelBridge, MAX_VERIFY_REPAIRS, MAX_VERIFY_RETRIES, run_verification, scope_repair_count,
};
