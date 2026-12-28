//! Opt-in diagnostics. Compiled strata are measured as a unit because the
//! generated loops fuse work from multiple rules.
use super::{CRule, Engine, EvalError};
use std::time::{Duration, Instant};

/// The actual execution path for a stratum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionPath {
    Interpreter,
    Delta,
    Jit,
    CachedJit,
}

/// Work attributed to an interpreted rule, including its input checks.
#[derive(Clone, Debug, Default)]
pub struct RuleTiming {
    pub attempts: usize,
    pub elapsed: Duration,
}

/// A rule's zero-based position in the lowered program.
#[derive(Clone, Debug)]
pub struct RuleProfile {
    pub rule_index: usize,
    /// Generated loops do not collect individual rule timings.
    pub timing: Option<RuleTiming>,
}

/// One executed stratum, including any native compilation and fallback.
#[derive(Clone, Debug)]
pub struct StratumProfile {
    pub stratum: usize,
    pub path: ExecutionPath,
    pub elapsed: Duration,
    pub rules: Vec<RuleProfile>,
    pub failed: bool,
}

/// Only the most recent full or incremental run is retained.
#[derive(Clone, Debug, Default)]
pub struct ExecutionProfile {
    pub reused_plan: bool,
    /// An incremental call reused the reverse read/write dependency index.
    pub reused_dependencies: bool,
    pub strata: Vec<StratumProfile>,
}

pub(super) struct Measurement {
    start: Instant,
    native: (usize, usize),
}

impl Engine {
    /// Enable or disable profiling and clear the previous report.
    /// Disabled by default. Does not change JIT eligibility.
    pub fn set_profiling(&mut self, enabled: bool) {
        self.profile = enabled.then(ExecutionProfile::default);
    }

    /// Per-engine execution data. An early error may leave an empty report.
    pub fn execution_profile(&self) -> Option<&ExecutionProfile> {
        self.profile.as_ref()
    }

    fn native_counts(&self) -> (usize, usize) {
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        return (self.jit_stats.compiled_strata, self.jit_stats.cache_hits);
        #[cfg(not(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        (0, 0)
    }

    pub(super) fn start_measurement(
        &mut self,
        key: usize,
        indices: &[usize],
        delta: bool,
    ) -> Option<Measurement> {
        let profile = self.profile.as_mut()?;
        profile.strata.push(StratumProfile {
            stratum: key,
            path: if delta {
                ExecutionPath::Delta
            } else {
                ExecutionPath::Interpreter
            },
            elapsed: Duration::ZERO,
            rules: indices
                .iter()
                .map(|&rule_index| RuleProfile {
                    rule_index,
                    timing: Some(RuleTiming::default()),
                })
                .collect(),
            failed: false,
        });
        Some(Measurement {
            start: Instant::now(),
            native: self.native_counts(),
        })
    }

    pub(super) fn finish_measurement(&mut self, measurement: Measurement, failed: bool) {
        let elapsed = measurement.start.elapsed();
        let native = self.native_counts();
        let layer = self
            .profile
            .as_mut()
            .and_then(|p| p.strata.last_mut())
            .expect("active stratum");
        layer.elapsed = elapsed;
        layer.failed = failed;
        if native.0 > measurement.native.0 {
            layer.path = if native.1 > measurement.native.1 {
                ExecutionPath::CachedJit
            } else {
                ExecutionPath::Jit
            };
            for rule in &mut layer.rules {
                rule.timing = None;
            }
        }
    }

    pub(super) fn interpret_rules(
        &mut self,
        rules: &[&CRule],
        recent: bool,
        round: &mut super::binary_join::Round,
    ) -> Result<(), EvalError> {
        for (index, rule) in rules.iter().enumerate() {
            self.timer.check()?;
            let start = self.profile.as_ref().map(|_| Instant::now());
            let outcome = self.evaluate_rule(rule, recent, round);
            if let (Some(start), Some(profile)) = (start, &mut self.profile) {
                let result = &mut profile.strata.last_mut().expect("active stratum").rules[index];
                let timing = result.timing.as_mut().expect("interpreted rule");
                timing.elapsed += start.elapsed();
                timing.attempts += 1;
            }
            outcome?;
        }
        Ok(())
    }
}
