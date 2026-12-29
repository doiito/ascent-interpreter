//! Shared packed JIT planning and native code generation.
#[cfg(target_arch = "x86_64")]
pub(crate) mod asm_codegen;
mod layout;
mod segments;
pub use segments::{SegmentConfig, SegmentStats};
#[cfg(target_arch = "x86_64")]
pub(crate) mod packed_helpers;
pub(crate) mod plan;
#[cfg(target_arch = "x86_64")]
pub mod storage;
#[cfg(target_arch = "x86_64")]
mod x64;
#[cfg(target_arch = "x86_64")]
pub(crate) use x64::{Entry, JitCompiler, drive_segments};
#[cfg(target_arch = "aarch64")]
mod arm64;
#[cfg(target_arch = "aarch64")]
pub(crate) use arm64::{JitCompiler, run};

/// Optional wall-clock totals over the JIT strata in one engine invocation.
#[derive(Debug, Clone, Default)]
pub struct JitTimings {
    /// Validation, cache lookup, lock wait and any code generation.
    pub prepare: std::time::Duration,
    /// Initial runtime buffers and indices, including projection cache lookup.
    pub setup: std::time::Duration,
    /// Generated loops, callbacks and index maintenance during execution.
    pub execute: std::time::Duration,
}

/// Aggregate JIT engagement stats, exposed via `Engine::jit_stats()`.
///
/// This answers "did the JIT actually engage?" — as opposed to just comparing
/// outputs, which passes trivially when every stratum silently falls back to
/// interpretation (interpreter compared against itself).
#[derive(Debug, Clone, Default)]
pub struct JitEngagementStats {
    /// Segment-level counters, separate from whole-stratum hits.
    pub segments: SegmentStats,
    /// Number of strata that executed machine code in this run.
    pub compiled_strata: usize,
    /// Executable buffers added to the compiler in this run.
    pub emitted_buffers: usize,
    /// Finalized instruction bytes emitted during this run, excluding page slack.
    pub emitted_code_bytes: usize,
    /// Available when engine profiling is enabled.
    pub timings: Option<JitTimings>,
    /// Executed strata whose code was reused from a previous compilation.
    pub cache_hits: usize,
    /// Strata that fell back to interpretation: `(stratum_key, rejection reason)`.
    pub fallback_strata: Vec<(usize, String)>,
}

impl JitEngagementStats {
    pub(crate) fn clock(&self) -> Option<std::time::Instant> {
        self.timings.as_ref().map(|_| std::time::Instant::now())
    }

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

impl JitCompiler {
    pub(crate) fn segmented(config: SegmentConfig) -> Result<Self, String> {
        config.validate()?;
        let mut compiler = Self::new(256);
        compiler.segments = Some(segments::Cache::new(config));
        Ok(compiler)
    }
}

/// A single phase barrier for both backends. All segments see the same
/// full/delta selection, and no segment advances the stratum independently.
fn drive<C, S>(
    code: &[std::sync::Arc<C>],
    frame: &mut S,
    iterations: impl Fn(&S) -> &Iterations,
    pass: impl Fn(&C, &mut S, bool),
    advance: impl Fn(&mut S) -> bool,
) -> Result<(), super::error::EvalError> {
    let mut recent = false;
    loop {
        for segment in code {
            iterations(frame).check()?;
            pass(segment, frame, recent);
        }
        if !advance(frame) {
            return iterations(frame).check();
        }
        recent = true;
    }
}
