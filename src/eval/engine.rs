//! Semi-naive evaluation engine.

#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
#[path = "engine_stage4.rs"]
mod stage4;

use std::cell::RefCell;
use std::fmt;
#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use std::sync::{Arc, Mutex};

use crate::ir::{BodyItem, Program};
use petgraph::algo::{condensation, toposort};
use petgraph::graph::DiGraph;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::eval::aggregators::apply_compiled;
use crate::eval::compiled::{
    CAggArg, CAggregation, CBodyItem, CClause, CClauseArg, CCondition, CHeadClause, CRule,
    compile_rule, eval_cexpr,
};
use crate::eval::error::EvalError;
use crate::eval::expr::expand_range;
use crate::eval::relation::{Relation, SourceId};
use crate::eval::value::{DynValue, Tuple, Value};

/// Interned variable identifier (u32 index instead of String).
pub type VarId = u32;

/// Variable bindings during rule evaluation.
///
/// Uses Vec-indexed slots for O(1) direct access by VarId,
/// replacing the previous FxHashMap-based approach.
#[derive(Debug, Default)]
pub struct Bindings {
    slots: Vec<Option<Value>>,
}

impl Clone for Bindings {
    fn clone(&self) -> Self {
        Bindings {
            slots: self.slots.clone(),
        }
    }
    fn clone_from(&mut self, source: &Self) {
        self.slots.clone_from(&source.slots);
    }
}

impl Bindings {
    /// Create bindings with pre-allocated slots for `n` variables.
    pub fn new(capacity: usize) -> Self {
        Bindings {
            slots: vec![None; capacity],
        }
    }

    /// Look up a variable binding by VarId.
    #[inline]
    pub fn get(&self, var_id: &VarId) -> Option<&Value> {
        self.slots.get(*var_id as usize)?.as_ref()
    }

    /// Insert a variable binding. Returns the previous value if any.
    #[inline]
    pub fn insert(&mut self, var_id: VarId, value: Value) -> Option<Value> {
        let idx = var_id as usize;
        if idx >= self.slots.len() {
            self.slots.resize(idx + 1, None);
        }
        self.slots[idx].replace(value)
    }

    /// Remove a variable binding. Returns the value if it was present.
    #[inline]
    pub fn remove(&mut self, var_id: &VarId) -> Option<Value> {
        let idx = *var_id as usize;
        if idx < self.slots.len() {
            self.slots[idx].take()
        } else {
            None
        }
    }
}

/// Undo log for rolling back in-place binding modifications.
///
/// Each entry records the VarId that was modified and its previous value
/// (`None` if the key was freshly inserted, `Some(old)` if it was overwritten).
type UndoLog = Vec<(VarId, Option<Value>)>;

/// Rollback bindings to a checkpoint, undoing all insertions since that point.
fn rollback(bindings: &mut Bindings, undo: &mut UndoLog, checkpoint: usize) {
    for (id, old_val) in undo.drain(checkpoint..).rev() {
        match old_val {
            Some(v) => {
                bindings.insert(id, v);
            }
            None => {
                bindings.remove(&id);
            }
        }
    }
}

/// Maps variable name strings to compact u32 identifiers.
///
/// Uses interior mutability so `intern` can be called from `&self` methods
/// without conflicting with other Engine borrows.
#[derive(Debug, Default)]
pub struct VarInterner {
    ids: RefCell<FxHashMap<String, VarId>>,
    next_id: std::cell::Cell<VarId>,
}

impl VarInterner {
    /// Intern a variable name, returning its stable u32 id.
    pub fn intern(&self, name: &str) -> VarId {
        let ids = self.ids.borrow();
        if let Some(&id) = ids.get(name) {
            return id;
        }
        drop(ids);
        let id = self.next_id.get();
        debug_assert!(id < u32::MAX, "VarId overflow");
        self.next_id.set(id + 1);
        self.ids.borrow_mut().insert(name.to_string(), id);
        id
    }

    /// Get the number of interned variables.
    pub fn len(&self) -> usize {
        self.next_id.get() as usize
    }

    /// Check if no variables have been interned.
    pub fn is_empty(&self) -> bool {
        self.next_id.get() == 0
    }
}

/// Constructor function for a custom type: takes arguments, returns a Value.
pub type ValueConstructor = Box<dyn Fn(&[Value]) -> Option<Value> + Send + Sync>;

/// Destructor function for a custom type: takes a Value, returns its fields.
pub type ValueDestructor = Box<dyn Fn(&Value) -> Option<Vec<Value>> + Send + Sync>;

/// Implementation of a single method: takes the receiver and evaluated
/// argument values, returns the result (or `None` if the call doesn't apply,
/// e.g. wrong arity/type).
#[cfg(feature = "method-registry")]
pub type MethodImpl = Box<dyn Fn(&Value, &[Value]) -> Option<Value> + Send + Sync>;

/// Which receivers a registered method entry applies to.
///
/// `Named` keys on [`Value::type_name`] — the same string used to key
/// `Value::Custom` constructors/destructors (a builtin type name like
/// `"i32"`/`"tuple"`, or a registered custom type's name). `Any` is a
/// fallback tier for methods that apply to every receiver (e.g. `clone`,
/// `eq`), checked when no `Named` entry matches.
#[cfg(feature = "method-registry")]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum MethodReceiverKind {
    /// Matches any receiver, if no more specific `Named` entry exists.
    Any,
    /// Matches receivers whose `Value::type_name()` equals this string.
    Named(String),
}

/// Registry of `(receiver-kind, method-name)` -> implementation.
///
/// Seeded with the three builtins (`clone`, `abs`, `eq`) at construction;
/// hosts can add more via [`TypeRegistry::register_method`] /
/// [`Engine::register_method`]. Shared by both the tree-walking evaluator
/// (`eval_method_call` in `src/eval/expr.rs`) and the compiled/bytecode
/// evaluator (`eval_cexpr`'s `MethodCall` arm in `src/eval/compiled.rs`) —
/// one table, two dispatch shapes.
#[cfg(feature = "method-registry")]
pub struct MethodRegistry {
    methods: FxHashMap<(MethodReceiverKind, String), MethodImpl>,
}

#[cfg(feature = "method-registry")]
impl MethodRegistry {
    fn with_builtins() -> Self {
        let mut reg = MethodRegistry {
            methods: FxHashMap::default(),
        };
        reg.register(MethodReceiverKind::Any, "clone", |recv, _args| {
            Some(recv.clone())
        });
        reg.register(MethodReceiverKind::Any, "abs", |recv, _args| recv.abs());
        reg.register(MethodReceiverKind::Any, "eq", |recv, args| {
            if args.len() != 1 {
                return None;
            }
            Some(Value::Bool(recv == &args[0]))
        });
        reg
    }

    /// Register a method implementation for the given receiver kind.
    pub fn register(
        &mut self,
        kind: MethodReceiverKind,
        method: &str,
        f: impl Fn(&Value, &[Value]) -> Option<Value> + Send + Sync + 'static,
    ) {
        self.methods.insert((kind, method.to_string()), Box::new(f));
    }

    /// Look up a method by the receiver's type name, falling back to the
    /// `Any` tier when no type-specific entry exists.
    pub fn lookup(&self, type_name: &str, method: &str) -> Option<&MethodImpl> {
        self.methods
            .get(&(
                MethodReceiverKind::Named(type_name.to_string()),
                method.to_string(),
            ))
            .or_else(|| {
                self.methods
                    .get(&(MethodReceiverKind::Any, method.to_string()))
            })
    }
}

#[cfg(feature = "method-registry")]
impl Default for MethodRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

/// Registry of user-defined types and their constructors/destructors.
pub struct TypeRegistry {
    constructors: FxHashMap<String, ValueConstructor>,
    destructors: FxHashMap<String, ValueDestructor>,
    #[cfg(feature = "method-registry")]
    methods: MethodRegistry,
}

impl TypeRegistry {
    /// Create an empty type registry.
    pub fn new() -> Self {
        TypeRegistry {
            constructors: FxHashMap::default(),
            destructors: FxHashMap::default(),
            #[cfg(feature = "method-registry")]
            methods: MethodRegistry::with_builtins(),
        }
    }

    /// Look up a constructor by name.
    pub fn constructor(&self, name: &str) -> Option<&ValueConstructor> {
        self.constructors.get(name)
    }

    /// Look up a destructor by name.
    pub fn destructor(&self, name: &str) -> Option<&ValueDestructor> {
        self.destructors.get(name)
    }

    /// Register a method implementation, usable from both the tree-walking
    /// and compiled evaluators via this same registry.
    #[cfg(feature = "method-registry")]
    pub fn register_method(
        &mut self,
        kind: MethodReceiverKind,
        method: &str,
        f: impl Fn(&Value, &[Value]) -> Option<Value> + Send + Sync + 'static,
    ) {
        self.methods.register(kind, method, f);
    }

    /// Look up a method implementation by receiver type name.
    #[cfg(feature = "method-registry")]
    pub fn lookup_method(&self, type_name: &str, method: &str) -> Option<&MethodImpl> {
        self.methods.lookup(type_name, method)
    }
}

impl Default for TypeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for TypeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypeRegistry")
            .field("types", &self.constructors.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A `TypeRegistry` seeded only with the builtin methods (`clone`/`abs`/`eq`)
/// and no custom types — used as the method-lookup fallback when tree-walking
/// or compiled evaluation is invoked without an `Engine`-owned registry
/// (e.g. direct unit tests of `eval_expr`), so the builtins keep working
/// exactly as they did before the registry existed.
#[cfg(feature = "method-registry")]
pub(crate) fn default_type_registry() -> &'static TypeRegistry {
    static DEFAULT: std::sync::LazyLock<TypeRegistry> = std::sync::LazyLock::new(TypeRegistry::new);
    &DEFAULT
}

/// Pre-computed SCC stratification with compiled rules.
///
/// Caches the dependency structure and compiled rules so that
/// `run_incremental` can selectively re-run only affected strata.
#[derive(Debug, Clone)]
struct Stratification {
    /// Rule indices per SCC, in topological order.
    sccs: Vec<Vec<usize>>,
    /// Relations read by each SCC (body clauses + aggregations).
    scc_reads: Vec<FxHashSet<String>>,
    /// Relations written by each SCC (head clauses).
    scc_writes: Vec<FxHashSet<String>>,
    /// Compiled rules (indexed by original rule index in the program).
    compiled: Vec<CRule>,
    /// Whether each SCC is monotone (no negation or aggregation).
    /// Monotone SCCs can use delta-only incremental evaluation on pure additions.
    scc_is_monotone: Vec<bool>,
}

impl Stratification {
    /// Build stratification from a program and variable interner.
    fn build(program: &Program, interner: &VarInterner) -> Result<Self, EvalError> {
        let sccs = compute_rule_sccs(program);
        let compiled: Vec<CRule> = program
            .rules
            .iter()
            .map(|r| compile_rule(r, interner))
            .collect::<Result<_, _>>()?;

        let mut scc_reads = Vec::with_capacity(sccs.len());
        let mut scc_writes = Vec::with_capacity(sccs.len());

        let mut scc_is_monotone = Vec::with_capacity(sccs.len());

        for scc_indices in &sccs {
            let mut reads = FxHashSet::default();
            let mut writes = FxHashSet::default();
            let mut monotone = true;
            for &rule_idx in scc_indices {
                let rule = &compiled[rule_idx];
                for item in &rule.body {
                    match item {
                        CBodyItem::Clause(c) => {
                            reads.insert(c.relation.clone());
                        }
                        CBodyItem::Aggregation(a) => {
                            reads.insert(a.relation.clone());
                            // A new input can replace a previous aggregate.
                            monotone = false;
                        }
                        _ => {}
                    }
                }
                for head in &rule.heads {
                    writes.insert(head.relation.clone());
                }
            }
            scc_reads.push(reads);
            scc_writes.push(writes);
            scc_is_monotone.push(monotone);
        }

        Ok(Stratification {
            sccs,
            scc_reads,
            scc_writes,
            compiled,
            scc_is_monotone,
        })
    }
}

/// Relation-name metadata for repopulating a pooled `StratumStage4Runtime`.
/// Parallel arrays match indices of the corresponding pointer arrays in the runtime.
#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
pub(crate) struct StratumStage4RefreshInfo {
    /// Relation name for each slot in `_all_rels`.
    all_rel_names: Box<[String]>,
    /// Relation name for each slot in `_lookup_specs` (parallel to specs).
    lookup_spec_rel_names: Box<[String]>,
    /// Per-rule: name for each clause (+ negation + aggregation) rel slot.
    clause_rel_names: Vec<Box<[String]>>,
    /// Per-rule: name for each head rel slot.
    head_rel_names: Vec<Box<[String]>>,
}

/// Pinned runtime data for a Stage 4 stratum function (inlined rule bodies).
/// All raw pointers in `stage4_ctx` point into the boxes below.
#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
#[allow(dead_code, clippy::vec_box)]
pub(crate) struct StratumStage4Runtime {
    /// Key under which this runtime is stored in `stratum_runtime_pool`.
    /// Includes the stratum fingerprint so pool lookups match only structurally identical strata.
    pool_key: (usize, u64),
    stage4_ctx: Box<crate::eval::jit::packed_helpers::StratumStage4Ctx>,
    _per_rule_clause_rels: Vec<Box<[*const crate::eval::specialized::PackedStorage]>>,
    _per_rule_head_rels: Vec<Box<[*mut crate::eval::specialized::PackedStorage]>>,
    _per_rule_ctxs: Vec<Box<crate::eval::jit::packed_helpers::PackedJitContextV3>>,
    _rule_ctx_ptrs: Box<[*mut crate::eval::jit::packed_helpers::PackedJitContextV3]>,
    _all_rels: Box<[*mut crate::eval::specialized::PackedStorage]>,
    /// Per-rule dedup handle pointer arrays (one *mut JitDedupHandle per head relation per rule).
    _per_rule_dedup_handles: Vec<Box<[*mut crate::eval::jit_index::JitDedupHandle]>>,
    /// Inline hash-probe lookup handles; stage4_ctx.handles_buf points into this.
    _handles_buf: Box<[crate::eval::jit_index::JitLookupHandle]>,
    /// Lookup specs parallel to _handles_buf; stage4_ctx.lookup_specs points into this.
    _lookup_specs: Box<[crate::eval::jit::packed_helpers::LookupSpec]>,
    /// Optional native fast-path runtime (Step 3). `None` if any relation lacks `jit_native`.
    stage4_native_runtime: Option<crate::eval::jit::packed_helpers::StratumStage4NativeRuntime>,
    /// Present when this runtime was built with pooling support (stage4_native_runtime is None).
    /// Used to repopulate pointer slots for a new engine without re-allocating.
    refresh_info: Option<StratumStage4RefreshInfo>,
}

#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
impl std::fmt::Debug for StratumStage4Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StratumStage4Runtime")
            .finish_non_exhaustive()
    }
}

/// A single monotonic timer covers compilation and all strata in one run.
/// No clock reads are required when the caller leaves the timeout disabled.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RunTimer {
    start: Option<(std::time::Instant, std::time::Duration)>,
}

impl RunTimer {
    pub(crate) fn start(timeout: Option<std::time::Duration>) -> Self {
        Self {
            start: timeout.map(|limit| (std::time::Instant::now(), limit)),
        }
    }

    pub(crate) fn check(self) -> Result<(), EvalError> {
        if let Some((start, limit)) = self.start
            && start.elapsed() >= limit
        {
            return Err(EvalError::Timeout { limit });
        }
        Ok(())
    }
}

/// The evaluation engine state.
#[derive(Debug)]
pub struct Engine {
    /// The program being evaluated.
    program: Program,
    /// Storage for each relation.
    relations: FxHashMap<String, Relation>,
    /// Declared column types per relation (primitive type name, or None for complex types).
    column_types: FxHashMap<String, Vec<Option<String>>>,
    /// Registry of custom type constructors.
    pub(crate) type_registry: TypeRegistry,
    /// Intern table for variable names.
    pub(crate) var_interner: VarInterner,
    /// Number of interned variables (for pre-allocating Bindings).
    var_count: usize,
    /// Source name → SourceId interning.
    source_names: FxHashMap<String, SourceId>,
    /// Next source ID to allocate (0 is reserved for ANONYMOUS).
    next_source_id: u32,
    /// Active source context — facts from empty-body rules get this tag during `run`.
    current_source: SourceId,
    /// Cached stratification for incremental re-runs.
    stratification: Option<Stratification>,
    /// JIT compiler for rule bodies (optional, feature-gated).
    /// `Arc<Mutex<_>>` allows sharing a pre-compiled JIT across Engine instances.
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    jit: Option<Arc<Mutex<crate::eval::jit::JitCompiler>>>,
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    jit_stats: crate::eval::jit::JitEngagementStats,
    /// Cache of Stage 4 stratum runtime contexts (inlined rule bodies).
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    stratum_stage4_cache: FxHashMap<usize, StratumStage4Runtime>,
    /// Maximum number of fixpoint iterations before stopping evaluation.
    max_iterations: usize,
    timeout: Option<std::time::Duration>,
    timer: RunTimer,
    /// Whether packed relations have been materialized since the last `run()`.
    materialized: bool,
    /// Set by `eval_condition`/`eval_head_tuple` (both `&self`, deep inside the
    /// recursive `process_body_recursive` join engine which has no `Result`
    /// return path to thread through) when they hit a genuinely unsupported
    /// expression shape. `evaluate_rule` (`&mut self`) checks and clears this
    /// right after deriving a rule's tuples, turning it into a hard
    /// `Err(EvalError)` that aborts `run`/`run_incremental` — the same
    /// abort-the-whole-run convention `IterationLimitExceeded` already uses.
    /// Keeps the first error seen; later ones in the same rule are dropped.
    pending_error: RefCell<Option<crate::eval::error::EvalError>>,
}

/// An opaque, shareable handle to a pre-compiled JIT compiler.
///
/// Obtained from [`Engine::share_jit_compiler`] and passed to
/// [`Engine::set_jit_compiler`] to avoid recompilation across engine instances.
#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[derive(Clone)]
pub struct SharedJitCompiler(Arc<Mutex<crate::eval::jit::JitCompiler>>);

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
impl SharedJitCompiler {
    /// Create a compiler with at most `limit` cached stratum entries. Once
    /// full, cached programs keep running and new shapes use the interpreter.
    /// Dropping every handle and attached engine releases executable memory.
    /// This limit counts entries, not bytes of relation or projection data.
    pub fn with_cache_limit(limit: usize) -> Self {
        Self(Arc::new(Mutex::new(crate::eval::jit::JitCompiler::new(
            limit,
        ))))
    }
}

impl Engine {
    /// Create a new engine from a program.
    pub fn new(program: Program) -> Self {
        let mut relations = FxHashMap::default();
        let mut column_types = FxHashMap::default();
        let type_registry = TypeRegistry::new();

        for (name, rel) in &program.relations {
            let arity = rel.column_types.len();
            let types: Vec<Option<String>> = rel
                .column_types
                .iter()
                .map(|ty| match ty {
                    crate::ir::IrType::Named(name) => Some(name.clone()),
                    crate::ir::IrType::Complex(_) => None,
                })
                .collect();
            relations.insert(
                name.clone(),
                Relation::new_auto_with_registry(arity, rel.is_lattice, &types, &type_registry),
            );
            column_types.insert(name.clone(), types);
        }

        Engine {
            program,
            relations,
            column_types,
            type_registry,
            var_interner: VarInterner::default(),
            var_count: 0,
            source_names: FxHashMap::default(),
            next_source_id: 1,
            current_source: SourceId::ANONYMOUS,
            stratification: None,
            #[cfg(all(
                feature = "jit-asm",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            jit: None,
            #[cfg(all(
                feature = "jit-asm",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            jit_stats: Default::default(),
            #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
            stratum_stage4_cache: FxHashMap::default(),
            max_iterations: 10_000,
            timeout: None,
            timer: RunTimer::default(),
            materialized: true,
            pending_error: RefCell::new(None),
        }
    }

    /// Return a reference to the program this engine was created with.
    pub fn program(&self) -> &Program {
        &self.program
    }

    /// Enable JIT compilation for eligible rules, caching up to 256 strata by default.
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub fn enable_jit(&mut self) -> Result<(), crate::eval::error::EvalError> {
        if self.jit.is_none() {
            self.set_jit_compiler(SharedJitCompiler::with_cache_limit(256));
        }
        Ok(())
    }

    /// Return JIT engagement for the latest run on this engine. Sharing
    /// compiled code never shares the counters or the rejection reasons.
    /// Incremental delta-only strata bypass JIT planning and are not counted.
    ///
    /// Returns `JitEngagementStats::default()` (zero compiled, no fallbacks recorded)
    /// if `enable_jit()` has not been called or no stratum has been evaluated yet.
    /// Use `.jit_engaged()` to check whether the JIT actually engaged at all —
    /// comparing interpreted vs. JIT output alone does not prove this, since an
    /// entirely-ineligible program silently compares the interpreter against itself.
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub fn jit_stats(&self) -> crate::eval::jit::JitEngagementStats {
        self.jit_stats.clone()
    }

    /// Return a shared handle to the compiled JIT state.
    /// Multiple engines can share one handle to avoid recompilation.
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub fn share_jit_compiler(&self) -> Option<SharedJitCompiler> {
        self.jit.clone().map(SharedJitCompiler)
    }

    /// Inject a pre-compiled JIT compiler from another engine.
    /// The injected compiler is shared; compilation results are visible to all sharers.
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub fn set_jit_compiler(&mut self, jit: SharedJitCompiler) {
        #[cfg(target_arch = "x86_64")]
        self.stratum_stage4_cache.clear();
        self.jit = Some(jit.0);
        self.jit_stats = Default::default();
    }

    /// Set the maximum number of fixpoint iterations before evaluation stops.
    ///
    /// Default is 10,000. Programs that exceed this limit will return
    /// `Err(EvalError::IterationLimitExceeded)`.
    pub fn set_max_iterations(&mut self, limit: usize) {
        self.max_iterations = limit;
    }

    /// Set a fresh cooperative time budget for each full or incremental run.
    /// `None` disables the timer. A zero duration stops before evaluation.
    /// A single join, compilation or host callback can exceed the budget.
    /// On error, discard partial results and rebuild from the input facts.
    pub fn set_timeout(&mut self, limit: Option<std::time::Duration>) {
        self.timeout = limit;
    }

    /// Register a custom type with constructor and destructor.
    ///
    /// The `name` is what appears in Ascent source (e.g., `MyPoint`).
    /// The `constructor` takes a slice of `Value` arguments and returns a
    /// `Value::Custom` wrapping the user's type.
    /// The `destructor` takes a `Value` and returns its fields if it matches
    /// the type, enabling pattern destructuring like `if let MyPoint(x, y) = expr`.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use ascent_interpreter::{eval::{Engine, Value}, ir::Program};
    /// # let ast = syn::parse_str("relation r(i32);").unwrap();
    /// # let mut engine = Engine::new(Program::from_ast(ast).unwrap());
    /// #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
    /// struct MyPoint { x: i32, y: i32 }
    /// # impl std::fmt::Display for MyPoint {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    /// #         write!(f, "({}, {})", self.x, self.y)
    /// #     }
    /// # }
    /// engine.register_type(
    ///     "MyPoint",
    ///     |args| {
    ///         let x = args.get(0)?.as_i32()?;
    ///         let y = args.get(1)?.as_i32()?;
    ///         Some(Value::custom(MyPoint { x, y }))
    ///     },
    ///     |val| {
    ///         let p = val.downcast_custom::<MyPoint>()?;
    ///         Some(vec![Value::I32(p.x), Value::I32(p.y)])
    ///     },
    /// );
    /// ```
    pub fn register_type(
        &mut self,
        name: &str,
        constructor: impl Fn(&[Value]) -> Option<Value> + Send + Sync + 'static,
        destructor: impl Fn(&Value) -> Option<Vec<Value>> + Send + Sync + 'static,
    ) {
        let name = name.to_string();
        self.type_registry
            .constructors
            .insert(name.clone(), Box::new(constructor));
        self.type_registry
            .destructors
            .insert(name.clone(), Box::new(destructor));

        // Relations are constructed eagerly in `Engine::new`/`update_program`, which
        // normally run before `register_type` — so a relation whose column is declared
        // with this type name was created before the type was known and fell back to
        // generic storage. Now that the type is registered, upgrade any such relation
        // to packed storage so it participates in JIT packed evaluation.
        //
        // Only relations that are still empty (no tuples inserted yet) are upgraded:
        // migrating already-inserted `Value` data from generic to packed storage would
        // require re-packing every existing tuple, which is out of scope for wiring up
        // eligibility (the normal call order — register types, then insert facts, then
        // run — never hits this case; see the module doc / TODO.md).
        #[cfg(feature = "specialized")]
        {
            let candidates: Vec<String> = self
                .column_types
                .iter()
                .filter(|(_, col_types)| {
                    col_types
                        .iter()
                        .any(|t| t.as_deref() == Some(name.as_str()))
                })
                .map(|(rel_name, _)| rel_name.clone())
                .collect();
            for rel_name in candidates {
                let Some(rel) = self.relations.get(&rel_name) else {
                    continue;
                };
                if rel.is_packed() || !rel.is_empty() {
                    continue;
                }
                let Some(col_types) = self.column_types.get(&rel_name) else {
                    continue;
                };
                if let Some(packed_types) =
                    crate::eval::specialized::try_packed_col_types_with_registry(
                        col_types,
                        &self.type_registry,
                    )
                {
                    self.relations.insert(
                        rel_name,
                        Relation::Packed(crate::eval::specialized::PackedStorage::new(
                            packed_types,
                        )),
                    );
                }
            }
        }
    }

    /// Returns a reference to the type registry.
    pub fn type_registry(&self) -> &TypeRegistry {
        &self.type_registry
    }

    /// Register a method implementation, usable by both `x.method(...)` in
    /// the tree-walking evaluator and in the compiled/bytecode evaluator.
    ///
    /// Mirrors [`Engine::register_type`]'s extensibility: this adds to the
    /// same shared method table the three builtins (`clone`, `abs`, `eq`)
    /// are seeded into, rather than a separate table per evaluator.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use ascent_interpreter::{eval::{Engine, Value}, ir::Program};
    /// # let ast = syn::parse_str("relation r(i32);").unwrap();
    /// # let mut engine = Engine::new(Program::from_ast(ast).unwrap());
    /// use ascent_interpreter::eval::MethodReceiverKind;
    /// engine.register_method(MethodReceiverKind::Named("i32".to_string()), "double", |recv, _args| {
    ///     recv.as_i32().map(|v| Value::I32(v * 2))
    /// });
    /// ```
    #[cfg(feature = "method-registry")]
    pub fn register_method(
        &mut self,
        kind: MethodReceiverKind,
        method: &str,
        f: impl Fn(&Value, &[Value]) -> Option<Value> + Send + Sync + 'static,
    ) {
        self.type_registry.register_method(kind, method, f);
    }

    /// Downcast a custom value to a concrete type.
    ///
    /// Deprecated: use [`Value::downcast_custom`] instead.
    #[deprecated(since = "0.2.0", note = "use Value::downcast_custom instead")]
    pub fn downcast_custom<T: DynValue + 'static>(value: &Value) -> Option<&T> {
        value.downcast_custom()
    }

    /// Get a relation by name.
    ///
    /// If [`Engine::run`] was called since the last [`Engine::materialize`],
    /// packed-relation indices may be stale. Call `materialize()` first when
    /// you need fully-synced data (e.g., key lookups or index scans).
    pub fn relation(&self, name: &str) -> Option<&Relation> {
        if !self.materialized {
            eprintln!(
                "Warning: relation() called before materialize(). \
                 Packed relation data may be stale."
            );
        }
        self.relations.get(name)
    }

    /// Get a mutable relation by name.
    ///
    /// Automatically calls [`Engine::materialize`] if needed.
    pub fn relation_mut(&mut self, name: &str) -> Option<&mut Relation> {
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        self.stratum_stage4_cache.clear();
        if !self.materialized {
            self.materialize();
        }
        self.relations.get_mut(name)
    }

    /// Sync interpreter-only state for all packed relations.
    ///
    /// The JIT hot path skips updating `indices`, `value_data`, and `source_tags` in
    /// `PackedStorage` to reduce per-tuple overhead.  Call this after [`Engine::run`]
    /// and before accessing relation contents (e.g. iterating tuples or doing key lookups).
    /// The benchmark loop does not call this method, so the benchmark measures only the
    /// core JIT computation time.
    pub fn materialize(&mut self) {
        #[cfg(feature = "specialized")]
        for rel in self.relations.values_mut() {
            if let Relation::Packed(ps) = rel {
                ps.ensure_interp_synced();
            }
        }
        self.materialized = true;
    }

    /// Insert a tuple into a relation (untagged / [`SourceId::ANONYMOUS`]).
    pub fn insert(
        &mut self,
        relation: &str,
        tuple: Tuple,
    ) -> Result<bool, crate::eval::error::EvalError> {
        if let Some(rel) = self.relations.get_mut(relation) {
            if let Some(col) = self.column_types.get(relation)
                && col.len() != tuple.len()
            {
                return Err(crate::eval::error::EvalError::ArityMismatch {
                    relation: relation.to_string(),
                    expected: col.len(),
                    got: tuple.len(),
                });
            }
            Ok(rel.insert(tuple))
        } else {
            Err(crate::eval::error::EvalError::UnknownRelation(
                relation.to_string(),
            ))
        }
    }

    /// Insert a tuple tagged with a source.
    ///
    /// Validates that the relation exists and the tuple arity matches, just
    /// like [`Engine::insert`].
    pub fn insert_with_source(
        &mut self,
        relation: &str,
        tuple: Tuple,
        source: SourceId,
    ) -> Result<bool, crate::eval::error::EvalError> {
        if let Some(rel) = self.relations.get_mut(relation) {
            if let Some(col) = self.column_types.get(relation)
                && col.len() != tuple.len()
            {
                return Err(crate::eval::error::EvalError::ArityMismatch {
                    relation: relation.to_string(),
                    expected: col.len(),
                    got: tuple.len(),
                });
            }
            Ok(rel.insert_with_source(tuple, source))
        } else {
            Err(crate::eval::error::EvalError::UnknownRelation(
                relation.to_string(),
            ))
        }
    }

    /// Intern a source name, returning a stable [`SourceId`].
    ///
    /// Repeated calls with the same name return the same ID.
    pub fn intern_source(&mut self, name: &str) -> SourceId {
        if let Some(&id) = self.source_names.get(name) {
            return id;
        }
        debug_assert!(self.next_source_id < u32::MAX, "SourceId overflow");
        let id = SourceId(self.next_source_id);
        self.next_source_id += 1;
        self.source_names.insert(name.to_string(), id);
        id
    }

    /// Set the active source context. Facts from empty-body rules during
    /// subsequent `run()` calls will be tagged with this source.
    pub fn set_source(&mut self, source: SourceId) {
        self.current_source = source;
    }

    /// Get the currently active source context.
    pub fn source(&self) -> SourceId {
        self.current_source
    }

    /// Remove all facts tagged with the given source from every relation.
    /// Returns the total number of tuples removed.
    pub fn retract_source(&mut self, source: SourceId) -> usize {
        let mut total = 0;
        for rel in self.relations.values_mut() {
            total += rel.retract_source(source);
        }
        total
    }

    /// Remove all facts tagged with any of the given sources from every relation.
    /// Returns the total number of tuples removed.
    ///
    /// More efficient than calling `retract_source` in a loop — each relation
    /// is rebuilt at most once regardless of how many sources are retracted.
    pub fn retract_sources(&mut self, sources: impl IntoIterator<Item = SourceId>) -> usize {
        let set: rustc_hash::FxHashSet<SourceId> = sources.into_iter().collect();
        if set.is_empty() {
            return 0;
        }
        let mut total = 0;
        for rel in self.relations.values_mut() {
            total += rel.retract_sources(&set);
        }
        total
    }

    fn begin_run(&mut self) {
        self.timer = RunTimer::start(self.timeout);
        self.materialized = false;
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            self.jit_stats = Default::default();
        }
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        self.stratum_stage4_cache.clear();
    }

    /// Run the program to fixpoint using semi-naive evaluation with SCC-based stratification.
    ///
    /// Rules are grouped into strongly connected components and processed in
    /// topological order. Each SCC runs to fixpoint before dependent SCCs begin.
    pub fn run(&mut self) -> Result<(), crate::eval::error::EvalError> {
        self.begin_run();
        self.timer.check()?;
        self.ensure_stratification()?;
        self.timer.check()?;
        let strat = self
            .stratification
            .as_ref()
            .expect("stratification must be set by ensure_stratification");

        // Clone the SCC indices to avoid borrow conflict with self.
        let sccs: Vec<Vec<usize>> = strat.sccs.clone();
        let compiled: Vec<CRule> = strat.compiled.clone();

        self.var_count = self.var_interner.len();

        for (scc_idx, scc_indices) in sccs.iter().enumerate() {
            let rules: Vec<&CRule> = scc_indices.iter().map(|&i| &compiled[i]).collect();
            self.run_stratum(&rules, scc_idx, scc_indices)?;
        }

        self.timer.check()?;
        // Clear recent/delta so stale data doesn't confuse the next run.
        for rel in self.relations.values_mut() {
            rel.clear_recent();
        }
        Ok(())
    }

    /// Run only the strata affected by changes to the given "dirty" relations.
    ///
    /// Walks the SCC DAG in topological order. For each SCC whose reads
    /// intersect the current dirty set, clears its output relations and
    /// re-runs the stratum to fixpoint. Newly written relations propagate
    /// as dirty to downstream strata.
    ///
    /// `retracted` lists relations that had data removed (not just added).
    /// Monotone SCCs that only read addition-only dirty relations can use
    /// delta-only incremental evaluation; those that read retracted relations
    /// fall back to full clear-and-rederive.
    ///
    /// Returns the set of all relation names that were re-derived.
    pub fn run_incremental(
        &mut self,
        dirty: &[&str],
        retracted: &[&str],
    ) -> Result<FxHashSet<String>, crate::eval::error::EvalError> {
        self.begin_run();
        self.timer.check()?;
        if dirty.is_empty() && retracted.is_empty() {
            return Ok(FxHashSet::default());
        }

        let dirty: FxHashSet<String> = dirty.iter().map(|s| s.to_string()).collect();
        let retracted: FxHashSet<String> = retracted.iter().map(|s| s.to_string()).collect();

        self.ensure_stratification()?;
        self.timer.check()?;
        let strat = self
            .stratification
            .as_ref()
            .expect("stratification must be set by ensure_stratification");

        let sccs: Vec<Vec<usize>> = strat.sccs.clone();
        let scc_reads: Vec<FxHashSet<String>> = strat.scc_reads.clone();
        let scc_writes: Vec<FxHashSet<String>> = strat.scc_writes.clone();
        let compiled: Vec<CRule> = strat.compiled.clone();
        let scc_is_monotone: Vec<bool> = strat.scc_is_monotone.clone();

        self.var_count = self.var_interner.len();

        // A relation may have several writers in different SCCs. Clearing
        // one writer's output requires rerunning all its producers, including
        // ones earlier in topological order, and their downstream readers.
        let mut dirty_sccs = vec![false; sccs.len()];
        let mut current_dirty = dirty;
        current_dirty.extend(retracted.iter().cloned());
        let mut rebuild = FxHashSet::default();
        loop {
            let previous = (current_dirty.len(), rebuild.len());
            for idx in 0..sccs.len() {
                let reads = &scc_reads[idx];
                let writes = &scc_writes[idx];
                let shared_output = !writes.is_disjoint(&rebuild);
                if !shared_output && reads.is_disjoint(&current_dirty) {
                    continue;
                }
                dirty_sccs[idx] = true;
                current_dirty.extend(writes.iter().cloned());
                if shared_output
                    || !scc_is_monotone[idx]
                    || !reads.is_disjoint(&retracted)
                    || !reads.is_disjoint(&rebuild)
                {
                    rebuild.extend(writes.iter().cloned());
                }
            }
            if previous == (current_dirty.len(), rebuild.len()) {
                break;
            }
        }
        self.timer.check()?;
        for name in &rebuild {
            if let Some(rel) = self.relations.get_mut(name) {
                rel.clear();
            }
        }
        // Full evaluation consumes all pending deltas. When a batch mixes
        // full and delta consumers, rescan every affected SCC, clearing only
        // invalidated outputs. Pure additions retain the delta-only path.
        let mut all_rederived = FxHashSet::default();

        // Phase 3: walk dirty SCCs in topological order.
        for (scc_idx, scc_indices) in sccs.iter().enumerate() {
            if !dirty_sccs[scc_idx] {
                continue;
            }
            let rules: Vec<&CRule> = scc_indices.iter().map(|&i| &compiled[i]).collect();

            if !rebuild.is_empty() {
                self.run_stratum(&rules, scc_idx, scc_indices)?;
            } else {
                // Snapshot counts of owned relations before incremental eval
                let pre_counts: Vec<(String, usize)> = scc_writes[scc_idx]
                    .iter()
                    .filter_map(|name| self.relations.get(name).map(|r| (name.clone(), r.len())))
                    .collect();

                self.run_stratum_incremental(&rules, &scc_writes[scc_idx])?;

                // Propagate newly-derived tuples as deltas for downstream SCCs
                for (name, old_count) in pre_counts {
                    if let Some(rel) = self.relations.get_mut(&name)
                        && rel.len() > old_count
                    {
                        rel.set_delta_range(old_count);
                    }
                }
            }
            for rel_name in &scc_writes[scc_idx] {
                all_rederived.insert(rel_name.clone());
            }
        }

        self.timer.check()?;
        // Clear recent/delta so stale data doesn't confuse the next run.
        for rel in self.relations.values_mut() {
            rel.clear_recent();
        }

        self.timer.check()?;
        Ok(all_rederived)
    }

    /// Ensure the stratification cache is populated.
    fn ensure_stratification(&mut self) -> Result<(), EvalError> {
        if self.stratification.is_none() {
            self.stratification = Some(Stratification::build(&self.program, &self.var_interner)?);
        }
        Ok(())
    }

    /// Replace the engine's program and sync the relation registry.
    ///
    /// Creates storage for new relations without disturbing existing ones.
    /// Existing relation data is preserved for incremental re-evaluation.
    /// Invalidates the cached stratification so it is rebuilt on next run.
    pub fn update_program(&mut self, program: Program) {
        self.stratification = None;
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        self.stratum_stage4_cache.clear();
        for (name, rel) in &program.relations {
            let arity = rel.column_types.len();
            let types: Vec<Option<String>> = rel
                .column_types
                .iter()
                .map(|ty| match ty {
                    crate::ir::IrType::Named(name) => Some(name.clone()),
                    crate::ir::IrType::Complex(_) => None,
                })
                .collect();
            let type_registry = &self.type_registry;
            self.relations.entry(name.clone()).or_insert_with(|| {
                Relation::new_auto_with_registry(arity, rel.is_lattice, &types, type_registry)
            });
            self.column_types
                .entry(name.clone())
                .or_insert_with(|| types);
        }
        self.program = program;
    }

    /// Run a set of rules to fixpoint.
    #[allow(unused_variables)]
    fn run_stratum(
        &mut self,
        rules: &[&CRule],
        scc_key: usize,
        rule_indices: &[usize],
    ) -> Result<(), crate::eval::error::EvalError> {
        if rules.is_empty() {
            return Ok(());
        }

        self.timer.check()?;
        // Source facts are data, not rejected JIT candidates. Avoid filling
        // the diagnostics with one fallback string per input row.
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let has_body = rules.iter().any(|rule| !rule.body.is_empty());
        #[cfg(all(feature = "jit-asm", target_arch = "aarch64"))]
        if has_body
            && let Some(compiler) = &self.jit
            && crate::eval::jit::run(
                compiler,
                &mut self.jit_stats,
                &mut self.relations,
                rules,
                scc_key,
                self.var_count,
                crate::eval::jit::Iterations::new(self.max_iterations, false, self.timer),
            )?
        {
            return Ok(());
        }
        #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
        if has_body && self.try_run_stratum_stage4(rules, scc_key, rule_indices)? {
            return Ok(());
        }

        // Interpreter fallback: sync interpreter state for all packed relations.
        // JIT strata skip updating indices/value_data/source_tags; the interpreter
        // reads those structures, so they must be synced before evaluation begins.
        #[cfg(feature = "specialized")]
        {
            use crate::eval::relation::Relation;
            for rel in self.relations.values_mut() {
                if let Relation::Packed(ps) = rel {
                    ps.ensure_interp_synced();
                }
            }
        }

        // Initial iteration: evaluate all rules once
        for rule in rules {
            self.timer.check()?;
            self.evaluate_rule(rule, false)?;
        }

        // Advance all relations
        let mut changed = false;
        for rel in self.relations.values_mut() {
            if rel.advance() {
                changed = true;
            }
        }

        // Semi-naive loop
        let mut iterations = 0usize;
        while changed {
            iterations += 1;
            if iterations > self.max_iterations {
                return Err(crate::eval::error::EvalError::IterationLimitExceeded {
                    limit: self.max_iterations,
                });
            }
            changed = false;

            for rule in rules {
                self.timer.check()?;
                self.evaluate_rule(rule, true)?;
            }

            for rel in self.relations.values_mut() {
                if rel.advance() {
                    changed = true;
                }
            }
        }
        Ok(())
    }

    /// Run a set of rules incrementally (delta-only, no initial full evaluation).
    ///
    /// Assumes new facts are already in `delta` on input relations.
    /// `owned` is the set of relation names this SCC writes to.
    /// Owned relations are advanced normally; input relations use peek-advance
    /// so their deltas survive for downstream SCCs.
    fn run_stratum_incremental(
        &mut self,
        rules: &[&CRule],
        owned: &FxHashSet<String>,
    ) -> Result<(), crate::eval::error::EvalError> {
        if rules.is_empty() {
            return Ok(());
        }

        // Sync interpreter state before incremental evaluation.
        #[cfg(feature = "specialized")]
        {
            use crate::eval::relation::Relation;
            for rel in self.relations.values_mut() {
                if let Relation::Packed(ps) = rel {
                    ps.ensure_interp_synced();
                }
            }
        }

        // Initial advance: owned relations consume delta, input relations peek
        let mut changed = false;
        for (name, rel) in &mut self.relations {
            if owned.contains(name) {
                if rel.advance() {
                    changed = true;
                }
            } else if rel.advance_peek() {
                changed = true;
            }
        }

        if !changed {
            return Ok(());
        }

        // Semi-naive loop: evaluate with use_recent=true, advance, repeat
        let mut iterations = 0usize;
        loop {
            iterations += 1;
            if iterations > self.max_iterations {
                return Err(crate::eval::error::EvalError::IterationLimitExceeded {
                    limit: self.max_iterations,
                });
            }

            for rule in rules {
                self.timer.check()?;
                self.evaluate_rule(rule, true)?;
            }

            changed = false;
            for (name, rel) in &mut self.relations {
                if owned.contains(name) {
                    if rel.advance() {
                        changed = true;
                    }
                } else {
                    // Input relations: clear recent (was peeked), don't advance again
                    rel.clear_recent();
                }
            }

            if !changed {
                break;
            }
        }

        Ok(())
    }

    /// Evaluate a single rule.
    ///
    /// Propagates genuinely-unsupported-expression errors encountered while
    /// deriving this rule's tuples (see `pending_error`/`record_pending_error`).
    /// Checked *before* any derived tuple is inserted, so a rule that hit an
    /// unsupported expression partway through never partially commits results.
    fn evaluate_rule(
        &mut self,
        rule: &CRule,
        use_recent: bool,
    ) -> Result<(), crate::eval::error::EvalError> {
        if !self.rule_has_input(rule, use_recent) {
            return Ok(());
        }

        let derived = self.derive_tuples(rule, use_recent);

        if let Some(err) = self.pending_error.borrow_mut().take() {
            return Err(err);
        }

        // Facts from empty-body rules (base facts) get the current source tag.
        // Derived facts from rules with bodies stay anonymous.
        let source = if rule.body.is_empty() {
            self.current_source
        } else {
            SourceId::ANONYMOUS
        };

        for (relation, tuple) in derived {
            // Internal derivation — relation and arity are guaranteed valid.
            let _ = self.insert_with_source(relation, tuple, source);
        }
        Ok(())
    }

    /// Every positive clause needs at least one row. Empty anti-joins and
    /// aggregates can still produce results, so they must never prune a rule.
    fn rule_has_input(&self, rule: &CRule, use_recent: bool) -> bool {
        let mut ready = !use_recent;
        for item in &rule.body {
            let CBodyItem::Clause(clause) = item else {
                continue;
            };
            let Some(rel) = self.relations.get(&clause.relation) else {
                return false;
            };
            if rel.is_empty() {
                return false;
            }
            ready = ready || rel.iter_recent().next().is_some();
        }
        ready
    }

    /// Derive all tuples from a rule using streaming evaluation.
    ///
    /// In semi-naive mode, for each clause position that has recent tuples,
    /// evaluate the rule with that clause using recent and all others using full.
    /// Uses recursive body processing with undo log to avoid materializing
    /// intermediate `Vec<Bindings>` between body items.
    fn derive_tuples<'a>(&self, rule: &'a CRule, use_recent: bool) -> Vec<(&'a str, Tuple)> {
        let mut results = Vec::new();
        let mut binding = Bindings::new(self.var_count);
        let mut undo = UndoLog::new();
        let mut scratch = Vec::new();

        if !use_recent {
            // Initial iteration: all clauses use full
            self.process_body_recursive(
                &rule.body,
                0,
                &rule.heads,
                &mut binding,
                &mut undo,
                None,
                &mut results,
                &mut scratch,
            );
            return results;
        }

        // Semi-naive: try each clause position with recent data
        for (idx, item) in rule.body.iter().enumerate() {
            let rel_name = match item {
                CBodyItem::Clause(c) => &c.relation,
                _ => continue,
            };
            if let Some(rel) = self.relations.get(rel_name)
                && rel.iter_recent().next().is_some()
            {
                self.process_body_recursive(
                    &rule.body,
                    0,
                    &rule.heads,
                    &mut binding,
                    &mut undo,
                    Some(idx),
                    &mut results,
                    &mut scratch,
                );
            }
        }

        results
    }

    /// Recursively process body items in streaming fashion.
    ///
    /// Instead of materializing intermediate `Vec<Bindings>`, processes each
    /// body item against the current binding in place. On match, recurses to
    /// the next body item. On complete match of all items, emits head tuples.
    /// Uses the undo log to roll back binding modifications after each attempt.
    #[allow(clippy::too_many_arguments)]
    fn process_body_recursive<'a>(
        &self,
        body: &'a [CBodyItem],
        offset: usize,
        heads: &'a [CHeadClause],
        binding: &mut Bindings,
        undo: &mut UndoLog,
        recent_clause_idx: Option<usize>,
        results: &mut Vec<(&'a str, Tuple)>,
        scratch: &mut Vec<Value>,
    ) {
        if offset >= body.len() {
            // All body items matched — emit head tuples
            for head in heads {
                if let Some(tuple) = self.eval_head_tuple(head, binding) {
                    results.push((&head.relation, tuple));
                }
            }
            return;
        }

        match &body[offset] {
            CBodyItem::Clause(clause) => {
                let use_recent = recent_clause_idx == Some(offset);
                self.stream_clause(
                    clause,
                    use_recent,
                    body,
                    offset,
                    heads,
                    binding,
                    undo,
                    recent_clause_idx,
                    results,
                    scratch,
                );
            }
            CBodyItem::Generator(generator) => {
                // Generator-expression evaluation errors are out of scope for the
                // condition/head unsupported-expression fix (see `eval_condition`) —
                // preserved as silent "no values" here, same as the historical
                // `Option`-returning behavior.
                if let Ok(Some(range_val)) = eval_cexpr(
                    &generator.expr,
                    binding,
                    Some(&self.type_registry),
                    &self.var_interner,
                ) && let Some(values) = expand_range(&range_val)
                {
                    for value in values {
                        let cp = undo.len();
                        if let Some(&var_id) = generator.vars.first() {
                            let old = binding.insert(var_id, value);
                            undo.push((var_id, old));
                        }
                        self.process_body_recursive(
                            body,
                            offset + 1,
                            heads,
                            binding,
                            undo,
                            recent_clause_idx,
                            results,
                            scratch,
                        );
                        rollback(binding, undo, cp);
                    }
                }
            }
            CBodyItem::Condition(cond) => {
                let cp = undo.len();
                if self.eval_condition(cond, binding, undo) {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                }
                rollback(binding, undo, cp);
            }
            CBodyItem::Aggregation(agg) => {
                self.stream_aggregation(
                    agg,
                    body,
                    offset,
                    heads,
                    binding,
                    undo,
                    recent_clause_idx,
                    results,
                    scratch,
                );
            }
        }
    }

    /// Stream clause matches, recursing to the next body item for each match.
    ///
    /// Uses index lookups when bound columns are available, with pre-filtering
    /// for multi-column matches. Uses delta-specific indices for recent lookups.
    #[allow(clippy::too_many_arguments)]
    fn stream_clause<'a>(
        &self,
        clause: &CClause,
        use_recent: bool,
        body: &'a [CBodyItem],
        offset: usize,
        heads: &'a [CHeadClause],
        binding: &mut Bindings,
        undo: &mut UndoLog,
        recent_clause_idx: Option<usize>,
        results: &mut Vec<(&'a str, Tuple)>,
        scratch: &mut Vec<Value>,
    ) {
        let Some(rel) = self.relations.get(&clause.relation) else {
            return;
        };

        // Fast path: all columns known bound at compile time and not using recent
        // → build expected tuple directly and do single membership check,
        // skipping find_bound_columns allocation entirely.
        if clause.all_args_bound && !use_recent {
            scratch.clear();
            let mut ok = true;
            for arg in &clause.args {
                match arg {
                    CClauseArg::Var(var_id) => {
                        if let Some(val) = binding.get(var_id) {
                            scratch.push(val.clone());
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    CClauseArg::Expr(expr) => {
                        // Clause-arg expression evaluation errors are out of scope for
                        // the condition/head unsupported-expression fix — preserved as
                        // silent "no match" here, same as the historical behavior.
                        if let Ok(Some(val)) =
                            eval_cexpr(expr, binding, Some(&self.type_registry), &self.var_interner)
                        {
                            scratch.push(val);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok && rel.contains(scratch.as_slice()) {
                if clause.conditions.is_empty() {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                } else {
                    let cp = undo.len();
                    if self.check_clause_conditions(clause, binding, undo) {
                        self.process_body_recursive(
                            body,
                            offset + 1,
                            heads,
                            binding,
                            undo,
                            recent_clause_idx,
                            results,
                            scratch,
                        );
                    }
                    rollback(binding, undo, cp);
                }
            }
            return;
        }

        // Pre-computed single bound column fast path: skip find_bound_columns
        // allocation and match_clause overhead. Directly bind fresh vars.
        if clause.bound_cols.len() == 1 {
            let col = clause.bound_cols[0];
            let val = match &clause.args[col] {
                CClauseArg::Var(id) => {
                    let Some(v) = binding.get(id) else { return };
                    std::borrow::Cow::Borrowed(v)
                }
                CClauseArg::Expr(expr) => {
                    let Ok(Some(v)) =
                        eval_cexpr(expr, binding, Some(&self.type_registry), &self.var_interner)
                    else {
                        return;
                    };
                    std::borrow::Cow::Owned(v)
                }
            };
            let indices = if use_recent {
                rel.lookup_recent(col, &val)
            } else {
                rel.lookup(col, &val)
            };
            for &idx in indices {
                let tuple = rel.get(idx);
                let cp = undo.len();
                // Bind fresh vars directly (no match_clause overhead)
                for &(c, var_id) in &clause.fresh_cols {
                    binding.insert(var_id, tuple[c].clone());
                    undo.push((var_id, None));
                }
                if self.check_clause_conditions(clause, binding, undo) {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                }
                rollback(binding, undo, cp);
            }
            return;
        }

        // Multi-bound or fallback: use runtime find_bound_columns
        let bound_cols = self.find_bound_columns(clause, binding);

        // Runtime fast path fallback: all columns happen to be bound
        // (catches cases the compile-time analysis missed, e.g. vars from if-let patterns).
        if !use_recent && bound_cols.len() == clause.args.len() {
            scratch.clear();
            scratch.extend(bound_cols.iter().map(|(_, val)| val.clone()));
            if rel.contains(scratch.as_slice()) {
                if clause.conditions.is_empty() {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                } else {
                    let cp = undo.len();
                    if self.check_clause_conditions(clause, binding, undo) {
                        self.process_body_recursive(
                            body,
                            offset + 1,
                            heads,
                            binding,
                            undo,
                            recent_clause_idx,
                            results,
                            scratch,
                        );
                    }
                    rollback(binding, undo, cp);
                }
            }
            return;
        }

        if !bound_cols.is_empty() {
            // Pick the most selective column for index lookup
            let (primary_pos, _) = bound_cols
                .iter()
                .enumerate()
                .min_by_key(|&(_, (col, val))| rel.lookup(*col, val).len())
                .expect("bound_cols is non-empty");
            let (primary_col, primary_val) = &bound_cols[primary_pos];
            let indices = if use_recent {
                rel.lookup_recent(*primary_col, primary_val)
            } else {
                rel.lookup(*primary_col, primary_val)
            };

            for &idx in indices {
                let tuple = rel.get(idx);
                // Pre-filter: check remaining bound columns via direct comparison
                if bound_cols.len() > 1 {
                    let pre_match = bound_cols
                        .iter()
                        .enumerate()
                        .all(|(i, (col, val))| i == primary_pos || tuple[*col] == *val);
                    if !pre_match {
                        continue;
                    }
                }
                let cp = undo.len();
                if self.match_clause(clause, tuple, binding, undo)
                    && self.check_clause_conditions(clause, binding, undo)
                {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                }
                rollback(binding, undo, cp);
            }
        } else if clause.bound_cols.is_empty() && !clause.fresh_cols.is_empty() {
            // All args are fresh vars (first clause in body, or all new vars).
            // Skip match_clause: directly bind fresh vars from tuples.
            //
            // Dedup optimization: when meaningful_fresh_cols is a proper subset of fresh_cols
            // (i.e., some fresh vars are wildcards never used downstream) and there are no
            // conditions referencing those wildcards, tuples differing only in wildcard
            // columns produce identical downstream results — we can skip the duplicates.
            let can_dedup = clause.conditions.is_empty()
                && !clause.meaningful_fresh_cols.is_empty()
                && clause.meaningful_fresh_cols.len() < clause.fresh_cols.len();
            if can_dedup && !use_recent {
                if clause.meaningful_fresh_cols.len() == 1 {
                    let (col, var_id) = clause.meaningful_fresh_cols[0];
                    let mut seen: FxHashSet<Value> = FxHashSet::default();
                    for tuple in rel.iter_full() {
                        let val = tuple[col].clone();
                        if seen.insert(val.clone()) {
                            let cp = undo.len();
                            binding.insert(var_id, val);
                            undo.push((var_id, None));
                            self.process_body_recursive(
                                body,
                                offset + 1,
                                heads,
                                binding,
                                undo,
                                recent_clause_idx,
                                results,
                                scratch,
                            );
                            rollback(binding, undo, cp);
                        }
                    }
                } else {
                    let mut seen: FxHashSet<Vec<Value>> = FxHashSet::default();
                    for tuple in rel.iter_full() {
                        let key: Vec<Value> = clause
                            .meaningful_fresh_cols
                            .iter()
                            .map(|&(c, _)| tuple[c].clone())
                            .collect();
                        if seen.insert(key) {
                            let cp = undo.len();
                            for &(c, var_id) in &clause.meaningful_fresh_cols {
                                binding.insert(var_id, tuple[c].clone());
                                undo.push((var_id, None));
                            }
                            self.process_body_recursive(
                                body,
                                offset + 1,
                                heads,
                                binding,
                                undo,
                                recent_clause_idx,
                                results,
                                scratch,
                            );
                            rollback(binding, undo, cp);
                        }
                    }
                }
                return;
            }
            macro_rules! bind_fresh_and_recurse {
                ($tuple:expr) => {{
                    let cp = undo.len();
                    for &(c, var_id) in &clause.fresh_cols {
                        binding.insert(var_id, $tuple[c].clone());
                        undo.push((var_id, None));
                    }
                    if self.check_clause_conditions(clause, binding, undo) {
                        self.process_body_recursive(
                            body,
                            offset + 1,
                            heads,
                            binding,
                            undo,
                            recent_clause_idx,
                            results,
                            scratch,
                        );
                    }
                    rollback(binding, undo, cp);
                }};
            }
            if use_recent {
                for tuple in rel.iter_recent() {
                    bind_fresh_and_recurse!(tuple);
                }
            } else {
                for tuple in rel.iter_full() {
                    bind_fresh_and_recurse!(tuple);
                }
            }
        } else if use_recent {
            // Fallback for complex patterns (expressions, repeated vars, etc.)
            for tuple in rel.iter_recent() {
                let cp = undo.len();
                if self.match_clause(clause, tuple, binding, undo)
                    && self.check_clause_conditions(clause, binding, undo)
                {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                }
                rollback(binding, undo, cp);
            }
        } else {
            for tuple in rel.iter_full() {
                let cp = undo.len();
                if self.match_clause(clause, tuple, binding, undo)
                    && self.check_clause_conditions(clause, binding, undo)
                {
                    self.process_body_recursive(
                        body,
                        offset + 1,
                        heads,
                        binding,
                        undo,
                        recent_clause_idx,
                        results,
                        scratch,
                    );
                }
                rollback(binding, undo, cp);
            }
        }
    }

    /// Find all clause columns that are already bound in the given bindings.
    ///
    /// Returns a list of (column_index, value) pairs for columns where
    /// the clause arg is a bound variable or evaluable expression.
    fn find_bound_columns(&self, clause: &CClause, binding: &Bindings) -> Vec<(usize, Value)> {
        let mut bound = Vec::with_capacity(clause.args.len());
        for (col, arg) in clause.args.iter().enumerate() {
            match arg {
                CClauseArg::Var(var_id) => {
                    if let Some(val) = binding.get(var_id) {
                        bound.push((col, val.clone()));
                    }
                }
                CClauseArg::Expr(expr) => {
                    // Out of scope for the condition/head unsupported-expression fix —
                    // preserved as silent "no value" here, same as historical behavior.
                    if let Ok(Some(val)) =
                        eval_cexpr(expr, binding, Some(&self.type_registry), &self.var_interner)
                    {
                        bound.push((col, val));
                    }
                }
            }
        }
        bound
    }

    /// Try to match a clause against a tuple, extending bindings in place.
    ///
    /// Returns `true` if the match succeeded (bindings extended with new vars).
    /// On failure, rolls back any partial insertions via the undo log.
    fn match_clause(
        &self,
        clause: &CClause,
        tuple: &[Value],
        bindings: &mut Bindings,
        undo: &mut UndoLog,
    ) -> bool {
        if clause.args.len() != tuple.len() {
            return false;
        }

        let cp = undo.len();
        for (arg, value) in clause.args.iter().zip(tuple.iter()) {
            match arg {
                CClauseArg::Var(var_id) => {
                    if let Some(existing) = bindings.get(var_id) {
                        if existing != value {
                            rollback(bindings, undo, cp);
                            return false;
                        }
                    } else {
                        bindings.insert(*var_id, value.clone());
                        undo.push((*var_id, None));
                    }
                }
                CClauseArg::Expr(expr) => {
                    // Out of scope for the condition/head unsupported-expression fix.
                    if let Ok(Some(evaluated)) = eval_cexpr(
                        expr,
                        bindings,
                        Some(&self.type_registry),
                        &self.var_interner,
                    ) && evaluated != *value
                    {
                        rollback(bindings, undo, cp);
                        return false;
                    }
                }
            }
        }

        true
    }

    /// Check additional conditions on a clause, potentially extending bindings in place.
    fn check_clause_conditions(
        &self,
        clause: &CClause,
        bindings: &mut Bindings,
        undo: &mut UndoLog,
    ) -> bool {
        for cond in &clause.conditions {
            if !self.eval_condition(cond, bindings, undo) {
                return false;
            }
        }
        true
    }

    /// Stream aggregation: collect matches, apply aggregator, recurse for each result.
    ///
    /// Uses index lookup when aggregation args have bound columns to avoid
    /// full relation scans. Falls back to full scan when no args are bound.
    #[allow(clippy::too_many_arguments)]
    fn stream_aggregation<'a>(
        &self,
        agg: &CAggregation,
        body: &'a [CBodyItem],
        offset: usize,
        heads: &'a [CHeadClause],
        binding: &mut Bindings,
        undo: &mut UndoLog,
        recent_clause_idx: Option<usize>,
        results: &mut Vec<(&'a str, Tuple)>,
        scratch: &mut Vec<Value>,
    ) {
        let Some(rel) = self.relations.get(&agg.relation) else {
            return;
        };

        if rel.arity() != agg.args.len() {
            self.record_pending_error(EvalError::ArityMismatch {
                relation: agg.relation.clone(),
                expected: rel.arity(),
                got: agg.args.len(),
            });
            return;
        }
        // Fast path: independent all-Var args — skip binding/undo machinery, avoid per-tuple Vec alloc.
        let (agg_results, _flat_storage);
        if let Some(flat) = self.collect_agg_flat_vars(agg, binding) {
            let stride = agg.bound_vars.len().max(1);
            _flat_storage = flat;
            agg_results = apply_compiled(agg, _flat_storage.chunks(stride));
        } else {
            _flat_storage = Vec::new();
            let mut collected: Vec<Vec<Value>> = Vec::new();
            let bound_cols = self.find_bound_agg_columns(agg, binding);

            if !bound_cols.is_empty() {
                let (primary_pos, _) = bound_cols
                    .iter()
                    .enumerate()
                    .min_by_key(|&(_, (col, val))| rel.lookup(*col, val).len())
                    .expect("bound_cols is non-empty");
                let (primary_col, primary_val) = &bound_cols[primary_pos];
                let indices = rel.lookup(*primary_col, primary_val);

                for &idx in indices {
                    let tuple = rel.get(idx);
                    if bound_cols.len() > 1 {
                        let pre_match = bound_cols
                            .iter()
                            .enumerate()
                            .all(|(i, (col, val))| i == primary_pos || tuple[*col] == *val);
                        if !pre_match {
                            continue;
                        }
                    }
                    let cp = undo.len();
                    if self.match_agg_args(agg, tuple, binding, undo) {
                        collected.push(
                            agg.bound_vars
                                .iter()
                                .filter_map(|var_id| binding.get(var_id).cloned())
                                .collect(),
                        );
                    }
                    rollback(binding, undo, cp);
                }
            } else {
                for tuple in rel.iter_full() {
                    let cp = undo.len();
                    if self.match_agg_args(agg, tuple, binding, undo) {
                        collected.push(
                            agg.bound_vars
                                .iter()
                                .filter_map(|var_id| binding.get(var_id).cloned())
                                .collect(),
                        );
                    }
                    rollback(binding, undo, cp);
                }
            }

            agg_results = apply_compiled(agg, collected.iter().map(|v| v.as_slice()));
        }

        // Apply aggregator and recurse for each result

        for result_tuple in agg_results {
            let cp = undo.len();
            for (&var_id, val) in agg.result_vars.iter().zip(result_tuple) {
                let old = binding.insert(var_id, val);
                undo.push((var_id, old));
            }
            self.process_body_recursive(
                body,
                offset + 1,
                heads,
                binding,
                undo,
                recent_clause_idx,
                results,
                scratch,
            );
            rollback(binding, undo, cp);
        }
    }

    /// Fast-path: collect aggregation values when all agg.args are plain Vars.
    ///
    /// Returns `Some(flat)` where `flat` is a flat buffer of values, stride = `agg.bound_vars.len()`,
    /// each stride encoding one matching tuple's bound-var values — ready to pass to
    /// `apply_compiled` via `.chunks(stride)`.  Returns `None` if any arg is an Expr.
    ///
    /// This avoids per-match binding mutations and inner `Vec<Value>` allocations.
    fn collect_agg_flat_vars(&self, agg: &CAggregation, binding: &Bindings) -> Option<Vec<Value>> {
        use crate::eval::compiled::CAggArg;

        if !agg.independent_columns {
            return None;
        }

        let rel = self.relations.get(&agg.relation)?;
        let n_bv = agg.bound_vars.len();

        // Per-column plan: either filter by a pre-bound value, or extract to a bound_var slot.
        enum ColPlan {
            Filter(Value),
            Extract(usize), // index into bound_vars
            Skip,           // free var not in bound_vars (wildcard-like, ignored)
        }
        let col_plans: Vec<ColPlan> = agg
            .args
            .iter()
            .map(|arg| {
                let CAggArg::Var(var_id) = arg else {
                    unreachable!()
                };
                if let Some(val) = binding.get(var_id) {
                    ColPlan::Filter(val.clone())
                } else if let Some(pos) = agg.bound_vars.iter().position(|v| v == var_id) {
                    ColPlan::Extract(pos)
                } else {
                    ColPlan::Skip
                }
            })
            .collect();

        // Primary filter column for index lookup (first Filter column).
        let primary = col_plans.iter().enumerate().find_map(|(col, plan)| {
            if let ColPlan::Filter(val) = plan {
                Some((col, val))
            } else {
                None
            }
        });

        let mut flat: Vec<Value> = Vec::new();

        // Shared inline scan body: append one stride to flat if tuple passes all filters.
        macro_rules! scan_tuple {
            ($tuple:expr) => {{
                let tuple = $tuple;
                let start = flat.len();
                flat.resize(start + n_bv.max(1), Value::Unit);
                let mut ok = true;
                for (col, plan) in col_plans.iter().enumerate() {
                    match plan {
                        ColPlan::Filter(expected) => {
                            if tuple.get(col) != Some(expected) {
                                ok = false;
                                break;
                            }
                        }
                        ColPlan::Extract(pos) => {
                            if let Some(v) = tuple.get(col) {
                                flat[start + pos] = v.clone();
                            }
                        }
                        ColPlan::Skip => {}
                    }
                }
                if !ok {
                    flat.truncate(start);
                }
            }};
        }

        if let Some((primary_col, primary_val)) = primary {
            let indices = rel.lookup(primary_col, primary_val);
            flat.reserve(indices.len() * n_bv.max(1));
            for &idx in indices {
                scan_tuple!(rel.get(idx));
            }
        } else {
            flat.reserve(rel.len() * n_bv.max(1));
            for tuple in rel.iter_full() {
                scan_tuple!(tuple);
            }
        }

        Some(flat)
    }

    /// Find aggregation columns that are already bound in the given bindings.
    fn find_bound_agg_columns(
        &self,
        agg: &CAggregation,
        binding: &Bindings,
    ) -> Vec<(usize, Value)> {
        let mut bound = Vec::with_capacity(agg.args.len());
        for (col, arg) in agg.args.iter().enumerate() {
            match arg {
                CAggArg::Var(var_id) => {
                    if let Some(val) = binding.get(var_id) {
                        bound.push((col, val.clone()));
                    }
                }
                CAggArg::Expr(expr) => {
                    // Aggregation-argument evaluation errors are out of scope for the
                    // condition/head unsupported-expression fix (see `eval_condition`/
                    // `eval_head_tuple`) — preserved as silent "no value" here, same as
                    // the historical `Option`-returning behavior.
                    if let Ok(Some(val)) =
                        eval_cexpr(expr, binding, Some(&self.type_registry), &self.var_interner)
                    {
                        bound.push((col, val));
                    }
                }
            }
        }
        bound
    }

    /// Match aggregation relation arguments against a tuple in place.
    ///
    /// Returns `true` if the match succeeded (bindings extended with new vars).
    /// On failure, rolls back any partial insertions via the undo log.
    fn match_agg_args(
        &self,
        agg: &CAggregation,
        tuple: &[Value],
        bindings: &mut Bindings,
        undo: &mut UndoLog,
    ) -> bool {
        if agg.args.len() != tuple.len() {
            return false;
        }

        let cp = undo.len();
        for (arg, value) in agg.args.iter().zip(tuple.iter()) {
            match arg {
                CAggArg::Var(var_id) => {
                    if let Some(existing) = bindings.get(var_id) {
                        if existing != value {
                            rollback(bindings, undo, cp);
                            return false;
                        }
                    } else {
                        bindings.insert(*var_id, value.clone());
                        undo.push((*var_id, None));
                    }
                }
                CAggArg::Expr(expr) => {
                    // See `find_bound_agg_columns`: aggregation-arg errors stay silent here.
                    if let Ok(Some(evaluated)) = eval_cexpr(
                        expr,
                        bindings,
                        Some(&self.type_registry),
                        &self.var_interner,
                    ) && evaluated != *value
                    {
                        rollback(bindings, undo, cp);
                        return false;
                    }
                }
            }
        }

        true
    }

    /// Record the first genuinely-unsupported-expression error seen during
    /// the current rule's evaluation. `evaluate_rule` checks and clears this
    /// after deriving the rule's tuples, turning it into a hard `Err` that
    /// aborts the run — see the `pending_error` field doc.
    fn record_pending_error(&self, err: crate::eval::error::EvalError) {
        let mut slot = self.pending_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    }

    /// Evaluate a condition in place. Returns `true` on success (bindings may be extended).
    ///
    /// A condition that evaluates to `Some(false)` (or to a non-bool value)
    /// returns `false` here exactly as before — this is normal filtering,
    /// not an error. A condition expression this evaluator has no code path
    /// for at all (`EvalError::UnsupportedExpression`) also returns `false`
    /// (so a partially-evaluated rule doesn't wrongly commit to a match) but
    /// additionally records the error via `record_pending_error`, so the
    /// enclosing `evaluate_rule` aborts the whole run instead of silently
    /// treating "couldn't evaluate" the same as "evaluated to false".
    fn eval_condition(
        &self,
        cond: &CCondition,
        bindings: &mut Bindings,
        undo: &mut UndoLog,
    ) -> bool {
        match cond {
            CCondition::If(expr) => {
                match eval_cexpr(
                    expr,
                    bindings,
                    Some(&self.type_registry),
                    &self.var_interner,
                ) {
                    Ok(Some(v)) => v.as_bool().unwrap_or(false),
                    Ok(None) => false,
                    Err(e) => {
                        self.record_pending_error(e);
                        false
                    }
                }
            }
            CCondition::IfLet { pattern, expr } | CCondition::Let { pattern, expr } => {
                match eval_cexpr(
                    expr,
                    bindings,
                    Some(&self.type_registry),
                    &self.var_interner,
                ) {
                    Ok(Some(value)) => match_pattern(
                        pattern,
                        &value,
                        bindings,
                        Some(&self.type_registry),
                        &self.var_interner,
                        undo,
                    ),
                    Ok(None) => false,
                    Err(e) => {
                        self.record_pending_error(e);
                        false
                    }
                }
            }
        }
    }

    /// Evaluate a head clause to produce a tuple.
    ///
    /// Coerces numeric values to match the declared column types, so that
    /// unsuffixed integer literals (which default to i32) work correctly
    /// in relations declared with other integer types (e.g. u32).
    ///
    /// Returns `None` both when a head-arg expression legitimately produces
    /// no value and when it's genuinely unsupported — in the latter case the
    /// error is also recorded via `record_pending_error` (see `eval_condition`).
    fn eval_head_tuple(&self, head: &CHeadClause, bindings: &Bindings) -> Option<Tuple> {
        let mut tuple = Vec::with_capacity(head.args.len());
        let declared = self.column_types.get(head.relation.as_str());

        for (col_idx, arg) in head.args.iter().enumerate() {
            let value =
                match eval_cexpr(arg, bindings, Some(&self.type_registry), &self.var_interner) {
                    Ok(Some(v)) => v,
                    Ok(None) => return None,
                    Err(e) => {
                        self.record_pending_error(e);
                        return None;
                    }
                };
            let value = if let Some(ty_name) = declared
                .and_then(|cols| cols.get(col_idx))
                .and_then(|t| t.as_deref())
            {
                coerce_to_col_type(value, ty_name)
            } else {
                value
            };
            tuple.push(value);
        }

        Some(tuple)
    }
}

/// Coerce a value to a declared column type if they are compatible integer types.
///
/// This handles the case where an unsuffixed literal (e.g. `0`) is evaluated as
/// `Value::I32` but the column is declared as `u32` or another integer type.
/// Only coerces between numeric types; leaves all other values unchanged.
///
/// If the cast fails (e.g., negative i32 to u32, or incompatible types), the
/// original value is kept as-is. This may cause join mismatches when a column
/// contains mixed types, which is acceptable — it matches Ascent's behavior
/// where type mismatches simply fail to unify.
fn coerce_to_col_type(value: Value, ty_name: &str) -> Value {
    value.cast_to(ty_name).unwrap_or(value)
}

/// Compute strongly connected components of the rule dependency graph.
///
/// Returns rule indices grouped by SCC, in topological order (dependencies first).
fn compute_rule_sccs(program: &Program) -> Vec<Vec<usize>> {
    let n = program.rules.len();
    if n == 0 {
        return vec![];
    }

    // Map: relation_name → rule indices that produce it (appear in head)
    let mut producers: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    for (i, rule) in program.rules.iter().enumerate() {
        for head in &rule.heads {
            producers.entry(&head.relation).or_default().push(i);
        }
    }

    // Build directed graph: edge from producer → consumer
    let mut graph = DiGraph::<usize, ()>::new();
    let nodes: Vec<_> = (0..n).map(|i| graph.add_node(i)).collect();

    for (consumer_idx, rule) in program.rules.iter().enumerate() {
        for item in &rule.body {
            let rel_name = match item {
                BodyItem::Clause(c) => Some(c.relation.as_str()),
                BodyItem::Aggregation(a) => Some(a.relation.as_str()),
                _ => None,
            };
            if let Some(rel) = rel_name
                && let Some(prod_indices) = producers.get(rel)
            {
                for &prod_idx in prod_indices {
                    graph.add_edge(nodes[prod_idx], nodes[consumer_idx], ());
                }
            }
        }
    }

    // Condensation: collapse SCCs into single nodes in a DAG
    let condensed = condensation(graph, true);

    // Topological sort of the condensation DAG
    let order = toposort(&condensed, None).expect("condensation is always a DAG");

    // Extract rule indices for each SCC in topological order.
    // Sort each SCC's rule indices so the order is canonical across Engine instances.
    // Without sorting, FxHashMap iteration non-determinism in edge construction can
    // produce different intra-SCC orderings across runs, causing the JIT function
    // (cached by stratum_key in JitCompiler) to use a rule_i encoding that does not
    // match the runtime's rule_ctxs array order — leading to arity mismatches when
    // packed_try_insert is called with the wrong PackedStorage pointer.
    order
        .iter()
        .map(|&idx| {
            let mut scc = condensed[idx].clone();
            scc.sort_unstable();
            scc
        })
        .collect()
}

/// Match a pattern against a value, extending bindings on success.
///
/// Uses the undo log to track insertions for rollback on partial match failure.
fn match_pattern(
    pat: &crate::ir::IrPattern,
    value: &Value,
    bindings: &mut Bindings,
    registry: Option<&TypeRegistry>,
    interner: &VarInterner,
    undo: &mut UndoLog,
) -> bool {
    match pat {
        // Wildcard: always matches, binds nothing
        crate::ir::IrPattern::Wild => true,

        // Variable binding: `x` or `x @ subpat`
        crate::ir::IrPattern::Var(name, sub_pat) => {
            // Handle `_` identifiers as wildcards
            if name == "_" {
                return true;
            }
            // If there's a subpattern (`name @ pattern`), match it too
            if let Some(sub) = sub_pat
                && !match_pattern(sub, value, bindings, registry, interner, undo)
            {
                return false;
            }
            let var_id = interner.intern(name);
            let old = bindings.insert(var_id, value.clone());
            undo.push((var_id, old));
            true
        }

        // Literal pattern: `42`, `true`, `'a'`
        crate::ir::IrPattern::Lit(ir_lit) => {
            let lit_val = crate::eval::compiled::ir_lit_to_value(ir_lit);
            lit_val == *value
        }

        // Tuple pattern: `(a, b, c)`
        crate::ir::IrPattern::Tuple(pats) => {
            if let Value::Tuple(vals) = value {
                if vals.len() != pats.len() {
                    return false;
                }
                let cp = undo.len();
                for (pat_elem, val) in pats.iter().zip(vals.iter()) {
                    if !match_pattern(pat_elem, val, bindings, registry, interner, undo) {
                        rollback(bindings, undo, cp);
                        return false;
                    }
                }
                true
            } else {
                false
            }
        }

        // Tuple struct pattern: `Some(x)`, `Dual(x)`, or custom types
        crate::ir::IrPattern::TupleStruct(path_str, fields) => match path_str.as_str() {
            "Some" => {
                if let Value::Option(Some(inner)) = value
                    && fields.len() == 1
                {
                    match_pattern(&fields[0], inner, bindings, registry, interner, undo)
                } else {
                    false
                }
            }
            "Dual" => {
                if let Value::Dual(inner) = value
                    && fields.len() == 1
                {
                    match_pattern(&fields[0], inner, bindings, registry, interner, undo)
                } else {
                    false
                }
            }
            "None" => matches!(value, Value::Option(None)),
            _ => {
                if let Some(reg) = registry
                    && let Some(destructor) = reg.destructor(path_str)
                    && let Some(field_vals) = destructor(value)
                    && field_vals.len() == fields.len()
                {
                    let cp = undo.len();
                    for (pat_elem, val) in fields.iter().zip(field_vals.iter()) {
                        if !match_pattern(pat_elem, val, bindings, registry, interner, undo) {
                            rollback(bindings, undo, cp);
                            return false;
                        }
                    }
                    true
                } else {
                    false
                }
            }
        },

        // Path pattern: `None`, `true`, `false`
        crate::ir::IrPattern::Path(path_str) => match path_str.as_str() {
            "None" => matches!(value, Value::Option(None)),
            "true" => matches!(value, Value::Bool(true)),
            "false" => matches!(value, Value::Bool(false)),
            _ => false,
        },

        // Or pattern: `A | B`
        crate::ir::IrPattern::Or(cases) => {
            let cp = undo.len();
            for case in cases {
                if match_pattern(case, value, bindings, registry, interner, undo) {
                    return true;
                }
                rollback(bindings, undo, cp);
            }
            false
        }

        // Reference pattern: `&x` — in Datalog context, match the inner pattern
        crate::ir::IrPattern::Ref(inner) => {
            match_pattern(inner, value, bindings, registry, interner, undo)
        }
    }
}

#[cfg(feature = "serde")]
impl Engine {
    /// Register a custom type using serde for automatic constructor/destructor.
    ///
    /// This is a convenience wrapper around [`Engine::register_type`] that uses
    /// serde's `Serialize`/`Deserialize` to automatically convert between
    /// `T` and `Vec<Value>`.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use ascent_interpreter::{eval::{Engine, Value}, ir::Program};
    /// # let ast = syn::parse_str("relation r(i32);").unwrap();
    /// # let mut engine = Engine::new(Program::from_ast(ast).unwrap());
    /// #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord,
    ///          serde::Serialize, serde::Deserialize)]
    /// struct Point { x: i32, y: i32 }
    /// # impl std::fmt::Display for Point {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    /// #         write!(f, "({}, {})", self.x, self.y)
    /// #     }
    /// # }
    ///
    /// engine.register_serde_type::<Point>("Point");
    /// ```
    pub fn register_serde_type<T>(&mut self, name: &str)
    where
        T: serde::Serialize + serde::de::DeserializeOwned + DynValue + 'static,
    {
        use crate::eval::serde_bridge::{from_values, to_values};
        self.register_type(
            name,
            |args| from_values::<T>(args).ok().map(Value::custom),
            |val| val.downcast_custom::<T>().and_then(|t| to_values(t).ok()),
        );
    }
}
