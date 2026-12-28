//! Shared packed JIT planning and native code generation.
#[cfg(target_arch = "x86_64")]
pub(crate) mod asm_codegen;
mod layout;
#[cfg(target_arch = "x86_64")]
pub(crate) mod packed_helpers;
pub(crate) mod plan;
#[cfg(target_arch = "x86_64")]
pub mod storage;
#[cfg(target_arch = "x86_64")]
mod x64;
#[cfg(target_arch = "x86_64")]
pub(crate) use x64::JitCompiler;
#[cfg(target_arch = "aarch64")]
mod arm64;
#[cfg(target_arch = "aarch64")]
pub(crate) use arm64::{JitCompiler, run};

/// Aggregate JIT engagement stats, exposed via `Engine::jit_stats()`.
///
/// This answers "did the JIT actually engage?" — as opposed to just comparing
/// outputs, which passes trivially when every stratum silently falls back to
/// interpretation (interpreter compared against itself).
#[derive(Debug, Clone, Default)]
pub struct JitEngagementStats {
    /// Number of strata that executed machine code in this run.
    pub compiled_strata: usize,
    /// Executed strata whose code was reused from a previous compilation.
    pub cache_hits: usize,
    /// Strata that fell back to interpretation: `(stratum_key, rejection reason)`.
    pub fallback_strata: Vec<(usize, String)>,
}

impl JitEngagementStats {
    pub(crate) fn executed(&mut self, hit: bool) {
        self.compiled_strata += 1;
        self.cache_hits += usize::from(hit);
    }

    pub(crate) fn fallback(&mut self, index: usize, reason: String) {
        if std::env::var_os("ASCENT_DUMP_JIT").is_some() {
            eprintln!("JIT: stratum {index} fallback: {reason}");
        }
        self.fallback_strata.push((index, reason));
    }

    /// True if at least one stratum was actually JIT-compiled.
    pub fn jit_engaged(&self) -> bool {
        self.compiled_strata > 0
    }
}

/// The interpreter counts only rounds after the full pass.
#[derive(Debug, Default)]
pub(crate) struct Iterations {
    limit: usize,
    rounds: usize,
    exceeded: bool,
    timer: super::engine::RunTimer,
    initializing: bool,
}

impl Iterations {
    pub fn new(limit: usize, initializing: bool, timer: super::engine::RunTimer) -> Self {
        Self {
            limit,
            initializing,
            timer,
            ..Self::default()
        }
    }

    pub fn check(&self) -> Result<(), super::error::EvalError> {
        self.timer.check()?;
        if self.exceeded {
            return Err(super::error::EvalError::IterationLimitExceeded { limit: self.limit });
        }
        Ok(())
    }

    pub(crate) fn advance(&mut self, changed: bool) -> bool {
        if self.timer.check().is_err() {
            return false;
        }
        if self.initializing {
            self.initializing = false;
            return changed;
        }
        if !changed {
            return false;
        }
        if self.rounds == self.limit {
            self.exceeded = true;
            return false;
        }
        self.rounds += 1;
        true
    }
}
