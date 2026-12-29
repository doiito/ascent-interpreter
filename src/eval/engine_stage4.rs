#![allow(unsafe_code)]
use super::*;
#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
impl StratumStage4Runtime {
    // One extra scratch slot for all evictable plans. A matching slot alone
    // never authorizes reuse. Weak references prevent address recycling.
    fn slot(key: (usize, u64)) -> (usize, u64) {
        if key.1 == u64::MAX {
            (usize::MAX, u64::MAX)
        } else {
            key
        }
    }

    fn matches(&self, key: (usize, u64), entry: &crate::eval::jit::Entry) -> bool {
        if self.pool_key != key {
            return false;
        }
        match entry {
            crate::eval::jit::Entry::Segmented { code, .. } => {
                self.segment_layout.len() == code.len()
                    && self
                        .segment_layout
                        .iter()
                        .zip(code)
                        .all(|(old, new)| std::ptr::eq(old.as_ptr(), std::sync::Arc::as_ptr(new)))
            }
            _ => self.segment_layout.is_empty(),
        }
    }
}

impl Engine {
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    pub(super) fn try_run_stratum_stage4(
        &mut self,
        rules: &[&CRule],
        scc_key: usize,
        _rule_indices: &[usize],
    ) -> Result<bool, crate::eval::error::EvalError> {
        if rules.is_empty() {
            return Ok(false);
        }

        let stratum_key = scc_key;
        if self.jit.is_none() {
            return Ok(false);
        }
        let prepare = self.jit_stats.clock();
        if let Err(reason) = crate::eval::jit::plan::validate(rules, &self.relations) {
            self.jit_stats.fallback(stratum_key, reason);
            return Ok(false);
        }

        // Step 0b: build per-rule interned variable info for JIT ordering comparisons.
        // When a variable is bound to an interned column, ordering comparisons (Lt/Le/Gt/Ge)
        // must call InternTable::cmp_ids via a trampoline instead of raw u32 comparison.
        let intern_cmps: Vec<crate::eval::jit::asm_codegen::InternCmp> = {
            use crate::eval::jit::asm_codegen::InternCmp;
            use crate::eval::specialized::PackedType;
            let cmp_addr = crate::eval::jit::packed_helpers::jit_cmp_interned as *const () as usize;
            rules
                .iter()
                .map(|rule| {
                    let mut vars = FxHashMap::default();
                    for item in &rule.body {
                        if let CBodyItem::Clause(clause) = item
                            && let Some(Relation::Packed(ps)) = self.relations.get(&clause.relation)
                        {
                            for &(col, var_id) in &clause.fresh_cols {
                                if col < ps.col_types.len()
                                    && let PackedType::Interned(table) = &ps.col_types[col]
                                {
                                    let raw: *const dyn crate::eval::value::InternTable =
                                        std::sync::Arc::as_ptr(table);
                                    // SAFETY: The matching trampoline reconstructs these words in this binary while the intern table Arc lives.
                                    let (data, vtable) = unsafe {
                                        std::mem::transmute::<
                                            *const dyn crate::eval::value::InternTable,
                                            (usize, usize),
                                        >(raw)
                                    };
                                    vars.insert(var_id, (data, vtable));
                                }
                            }
                        }
                    }
                    InternCmp {
                        vars,
                        addr: cmp_addr,
                    }
                })
                .collect()
        };

        // Step 1: select one entry point and its matching context layout.
        let (pool_key, functions, hit) = {
            let Some(jit_cell) = self.jit.as_ref() else {
                return Ok(false);
            };
            let mut jit = jit_cell.lock().unwrap_or_else(|e| e.into_inner());
            let before = jit.asm_buffers.len();
            let result = jit.compile(
                stratum_key,
                self.var_count,
                rules,
                &intern_cmps,
                &self.relations,
                &mut self.jit_stats,
            );
            self.jit_stats.emitted_buffers += jit.asm_buffers.len() - before;
            for entry in &jit.asm_buffers[before..] {
                self.jit_stats.emitted_code_bytes += entry.code_len();
            }
            match result {
                Ok(compiled) => compiled,
                Err(reason) => {
                    self.jit_stats.fallback(stratum_key, reason);
                    return Ok(false);
                }
            }
        };
        if let Some(start) = prepare {
            self.jit_stats.timings.as_mut().unwrap().prepare += start.elapsed();
        }
        let setup = self.jit_stats.clock();
        use crate::eval::jit::Entry;
        let strat = self.stratification.as_ref().expect("active plan");
        let heads = &strat.scc_writes[stratum_key];
        // Only inner scans can probe an index. Keep the scan and output flags
        // local to the current stratum, including when a relation changes roles.
        let mut probes: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
        for rule in rules {
            let mut first = true;
            for item in &rule.body {
                if let CBodyItem::Clause(clause) = item {
                    let cols = probes.entry(&clause.relation).or_default();
                    if !first
                        && let Some(&col) = clause.bound_cols.first()
                        && !cols.contains(&col)
                    {
                        cols.push(col);
                    }
                    first = false;
                }
            }
        }
        // The packed emitter runs the full variant once. In this shape its
        // only subsequent variant probes the right-hand recent rows. A self
        // join also has a left-delta variant and still needs the full index.
        let recent_only = if let [rule] = rules
            && let [head] = rule.heads.as_slice()
            && let [CBodyItem::Clause(left), CBodyItem::Clause(right)] = rule.body.as_slice()
            && left.relation != head.relation
            && right.relation == head.relation
            && !right.bound_cols.is_empty()
            && !right.fresh_cols.is_empty()
        {
            Some(right.relation.as_str())
        } else {
            None
        };
        for name in heads {
            if let Some(Relation::Packed(ps)) = self.relations.get_mut(name) {
                ps.jit_is_sink = !strat.program_reads.contains(name);
                ps.jit_is_edb = false;
                if !probes.contains_key(name.as_str()) {
                    ps.jit_probe_cols.clear();
                }
            }
        }
        for (name, cols) in probes {
            if let Some(Relation::Packed(ps)) = self.relations.get_mut(name) {
                ps.jit_is_edb = !heads.contains(name);
                ps.jit_is_sink = false;
                if !functions.native() {
                    ps.prepare_probes(cols, recent_only != Some(name));
                }
            }
        }
        let mut native = if functions.native() {
            let Some(runtime) = self.build_stratum_stage4_native_runtime(rules) else {
                self.jit_stats
                    .fallback(stratum_key, "native context unavailable".into());
                return Ok(false);
            };
            Some(runtime)
        } else {
            // Step 2: build or repopulate the runtime context if not yet cached.
            if self
                .stratum_stage4_cache
                .get(&stratum_key)
                .is_some_and(|rt| !rt.matches(pool_key, &functions))
            {
                self.stratum_stage4_cache.remove(&stratum_key);
            }
            if !self.stratum_stage4_cache.contains_key(&stratum_key) {
                // Pre-size jit_indices BEFORE building or repopulating the runtime so that
                // JitLookupHandle::from_index (called in both build and repopulate) captures
                // the post-reserve entries_ptr.  If we reserved after, the handle would hold
                // a dangling pointer into the freed pre-reserve allocation → SIGSEGV.
                let pool_runtime = if let Some(jit_cell) = self.jit.as_ref() {
                    let mut jit = jit_cell.lock().unwrap_or_else(|e| e.into_inner());
                    if !jit.tuple_count_hints.is_empty() {
                        use crate::eval::relation::Relation;
                        for rule in rules {
                            for head in &rule.heads {
                                if let Some(&count_hint) =
                                    jit.tuple_count_hints.get(head.relation.as_str())
                                    && let Some(Relation::Packed(ps)) =
                                        self.relations.get_mut(&head.relation)
                                    && ps.jit_refresh_full
                                {
                                    for &col in &ps.jit_probe_cols {
                                        ps.jit_indices[col].reserve(count_hint as usize);
                                    }
                                }
                            }
                        }
                    }
                    // Also try the pool: if a prior engine returned its runtime, we can
                    // repopulate in-place (pointer writes only, zero allocations).
                    // Use pool_key (includes fingerprint) so we never recycle a runtime from
                    // a structurally different stratum of another program.
                    jit.stratum_runtime_pool
                        .remove(&StratumStage4Runtime::slot(pool_key))
                } else {
                    None
                };

                let runtime = if let Some(mut rt) = pool_runtime
                    && rt.matches(pool_key, &functions)
                    && self.repopulate_runtime(&mut rt)
                {
                    // Pool hit: pointer writes only, zero allocations.
                    rt
                } else {
                    // Pool miss or non-repopulatable (native path): build fresh.
                    match self.build_stratum_stage4_runtime(rules, pool_key) {
                        Some(mut r) => {
                            if let crate::eval::jit::Entry::Segmented { code, .. } = &functions {
                                r.segment_layout =
                                    code.iter().map(std::sync::Arc::downgrade).collect();
                            }
                            r
                        }
                        None => {
                            self.jit_stats
                                .fallback(stratum_key, "stage4 runtime construction failed".into());
                            return Ok(false);
                        }
                    }
                };
                self.stratum_stage4_cache.insert(stratum_key, runtime);
            }

            None
        };
        // Step 3a: pre-size IDB head relations using hints from a previous run.
        // Avoids 6–8 dedup reallocs and ~13 packed_data/delta reallocs on each
        // fresh-engine iteration, eliminating malloc/memmove overhead.
        if let Some(jit_cell) = self.jit.as_ref() {
            let jit = jit_cell.lock().unwrap_or_else(|e| e.into_inner());
            let has_hints = !jit.dedup_cap_hints.is_empty() || !jit.tuple_count_hints.is_empty();
            if has_hints {
                use crate::eval::relation::Relation;
                for rule in rules {
                    for head in &rule.heads {
                        if let Some(Relation::Packed(ps)) = self.relations.get_mut(&head.relation) {
                            if let Some(&dedup_hint) =
                                jit.dedup_cap_hints.get(head.relation.as_str())
                            {
                                ps.jit_dedup.reserve(dedup_hint);
                            }
                            if let Some(&count_hint) =
                                jit.tuple_count_hints.get(head.relation.as_str())
                            {
                                ps.reserve_tuples(count_hint as usize);
                                // Pre-size jit_native.new to avoid grow cascades in the
                                // hot inner loop. new starts at capacity 16; for triangle
                                // n=20 (1140 tuples) it grows 7× without hints, replaced
                                // here with a single upfront alloc+memset.
                                if let Some(native) = ps.jit_native.as_mut() {
                                    // Safety: native.new is a fully initialized JitRelData
                                    // built by build_native_projection (valid buffers).
                                    // SAFETY: new is an initialized, owned output buffer. No entry has borrowed its data yet.
                                    unsafe { native.new.pre_size(count_hint as usize) };
                                }
                                // Pre-size recent indices: recent typically holds 1–2
                                // tuples per iteration; cap=4 avoids any rehash after warmup.
                                // Safe here (after runtime build) because recent handles are
                                // only used in the recent loop, which runs after advance()
                                // refreshes the handles from the current index state.
                                for idx in &mut ps.jit_recent_indices {
                                    idx.reserve(2);
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(start) = setup {
            self.jit_stats.timings.as_mut().unwrap().setup += start.elapsed();
        }
        let execute = self.jit_stats.clock();
        self.jit_stats.executed(hit);
        self.timer.check()?;
        match functions {
            Entry::Segmented {
                native: is_native,
                code,
            } => {
                use crate::eval::jit::{Iterations, drive_segments, packed_helpers};
                self.jit_stats.segments.strata += 1;
                if is_native {
                    let ctx = native
                        .as_mut()
                        .expect("segmented native context")
                        .ctx
                        .as_mut();
                    ctx.iterations = Iterations::new(self.max_iterations, true, self.timer);
                    // SAFETY: The complete native frame owns its aligned descriptors.
                    // Refresh once before the full pass, just like the monolithic entry.
                    unsafe { packed_helpers::jit_advance_native(ctx) };
                    // SAFETY: All pinned entries use the same native layout. The
                    // exclusive boxed context outlives every segment and barrier.
                    unsafe {
                        drive_segments(
                            &code,
                            ctx,
                            |c| &c.iterations,
                            packed_helpers::jit_advance_native,
                        )
                    }?;
                } else {
                    let runtime = self
                        .stratum_stage4_cache
                        .get_mut(&stratum_key)
                        .expect("segmented packed context");
                    let ctx = runtime.stage4_ctx.as_mut();
                    ctx.iterations = Iterations::new(self.max_iterations, false, self.timer);
                    // SAFETY: The packed frame is rebuilt for this exact invocation.
                    // Pointers are rebound at each barrier before the next phase.
                    unsafe {
                        drive_segments(
                            &code,
                            ctx,
                            |c| &c.iterations,
                            packed_helpers::jit_stratum_advance_s4,
                        )
                    }?;
                }
            }
            Entry::Native(native_fn) => {
                let native_runtime = native.as_mut().expect("matching native context");
                // The native fn takes *mut StratumStage4NativeCtx, but StratumStage4Fn
                // is typed as *mut StratumStage4Ctx. Both are opaque pointers at the ABI
                // level; transmute is safe here since we know which ctx the fn expects.
                type NativeFn = unsafe extern "C" fn(
                    *mut crate::eval::jit::packed_helpers::StratumStage4NativeCtx,
                );
                // SAFETY: Only a Native entry reaches this branch. Both aliases use the emitted System V pointer ABI.
                let native_fn_typed: NativeFn = unsafe { std::mem::transmute(native_fn) };
                native_runtime.ctx.iterations =
                    crate::eval::jit::Iterations::new(self.max_iterations, true, self.timer);
                // SAFETY: The compiler retains the executable mapping. This engine exclusively owns the boxed native frame.
                unsafe { native_fn_typed(&raw mut *native_runtime.ctx) };
                native_runtime.ctx.iterations.check()?;
            }
            Entry::Packed(stage4_fn) => {
                let runtime = self
                    .stratum_stage4_cache
                    .get_mut(&stratum_key)
                    .expect("matching packed context");
                runtime.stage4_ctx.iterations =
                    crate::eval::jit::Iterations::new(self.max_iterations, false, self.timer);
                // SAFETY: the compiler selected the packed ABI and all context
                // pointers were refreshed after index preparation.
                unsafe { stage4_fn(&raw mut *runtime.stage4_ctx) };
                runtime.stage4_ctx.iterations.check()?;
            }
        }
        if let Some(start) = execute {
            self.jit_stats.timings.as_mut().unwrap().execute += start.elapsed();
        }
        self.update_dedup_cap_hints(rules);
        Ok(true)
    }

    /// Record the peak dedup-table capacity and tuple count for each IDB head
    /// relation into `JitCompiler`.  Called after each stratum run completes.
    /// After the final fixpoint advance, `jit_dedup.clear()` zeroes the count but
    /// preserves the capacity allocation — so `handle.cap` is the peak capacity.
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    fn update_dedup_cap_hints(&self, rules: &[&crate::eval::compiled::CRule]) {
        let Some(jit_cell) = self.jit.as_ref() else {
            return;
        };
        use crate::eval::relation::Relation;
        let mut hints: Vec<(String, u32, u32)> = Vec::new(); // (name, dedup_cap, tuple_count)
        for rule in rules {
            for head in &rule.heads {
                if let Some(Relation::Packed(ps)) = self.relations.get(&head.relation) {
                    let cap = ps.jit_dedup.handle.cap;
                    let count = ps.count as u32;
                    if cap > 0 || count > 0 {
                        hints.push((head.relation.clone(), cap, count));
                    }
                }
            }
        }
        if hints.is_empty() {
            return;
        }
        let mut jit = jit_cell.lock().unwrap_or_else(|e| e.into_inner());
        for (name, cap, count) in hints {
            if cap > 0 {
                let entry = jit.dedup_cap_hints.entry(name.clone()).or_insert(0);
                *entry = (*entry).max(cap);
            }
            if count > 0 {
                let entry = jit.tuple_count_hints.entry(name).or_insert(0);
                *entry = (*entry).max(count);
            }
        }
    }

    /// Build the runtime context for Stage 4 stratum execution.
    ///
    /// Returns `None` if any rule doesn't have all-packed clause or head relations.
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    fn build_stratum_stage4_runtime(
        &mut self,
        rules: &[&CRule],
        pool_key: (usize, u64),
    ) -> Option<StratumStage4Runtime> {
        use crate::eval::jit::packed_helpers::{LookupSpec, PackedJitContextV3, StratumStage4Ctx};
        use crate::eval::jit_index::JitLookupHandle;
        use crate::eval::relation::Relation;
        use crate::eval::specialized::PackedStorage;

        let mut per_rule_clause_rels: Vec<Box<[*const PackedStorage]>> = Vec::new();
        let mut per_rule_head_rels: Vec<Box<[*mut PackedStorage]>> = Vec::new();
        let mut per_rule_dedup_handles: Vec<Box<[*mut crate::eval::jit_index::JitDedupHandle]>> =
            Vec::new();
        let mut per_rule_ctxs: Vec<Box<PackedJitContextV3>> = Vec::new();
        let mut rule_ctx_ptrs_vec: Vec<*mut PackedJitContextV3> = Vec::new();

        // Flat handles and specs (all rules concatenated).
        let mut handles_flat: Vec<JitLookupHandle> = Vec::new();
        let mut specs_flat: Vec<LookupSpec> = Vec::new();
        // Starting handle index for each rule (for setting lookup_handles ptr later).
        let mut rule_handle_offsets: Vec<usize> = Vec::new();

        // Refresh info: relation names parallel to pointer arrays (for pool reuse).
        let mut ri_clause_rel_names: Vec<Box<[String]>> = Vec::new();
        let mut ri_head_rel_names: Vec<Box<[String]>> = Vec::new();
        let mut ri_spec_rel_names: Vec<String> = Vec::new();

        for rule in rules {
            // Clause rel pointers (with parallel name collection for pool refresh).
            let (mut clause_rel_names_rule, mut clause_rels): (
                Vec<String>,
                Vec<*const PackedStorage>,
            ) = rule
                .body
                .iter()
                .filter_map(|item| match item {
                    CBodyItem::Clause(c) => match self.relations.get(&c.relation)? {
                        Relation::Packed(p) => {
                            Some((c.relation.clone(), p as *const PackedStorage))
                        }
                        Relation::Generic(_) => None,
                    },
                    _ => None,
                })
                .unzip();

            let clause_count = rule
                .body
                .iter()
                .filter(|i| matches!(i, CBodyItem::Clause(_)))
                .count();

            if clause_rels.len() != clause_count {
                return None;
            }

            // Append negation relation pointers after clause rels.
            // The asm backend accesses these as rels[clause_count + neg_i].
            let not_count_expected = rule
                .body
                .iter()
                .filter(|i| matches!(i, CBodyItem::Aggregation(a) if a.aggregator_name == "not"))
                .count();
            for item in &rule.body {
                if let CBodyItem::Aggregation(a) = item
                    && a.aggregator_name == "not"
                {
                    match self.relations.get(&a.relation) {
                        Some(Relation::Packed(p)) => {
                            clause_rels.push(p as *const PackedStorage);
                            clause_rel_names_rule.push(a.relation.clone());
                        }
                        _ => return None,
                    }
                }
            }
            if clause_rels.len() != clause_count + not_count_expected {
                return None;
            }

            // Append real aggregation relation pointers after negation rels.
            // The asm backend accesses these as rels[clause_count + not_count + agg_i].
            let agg_count_expected = rule
                .body
                .iter()
                .filter(|i| matches!(i, CBodyItem::Aggregation(a) if a.aggregator_name != "not"))
                .count();
            for item in &rule.body {
                if let CBodyItem::Aggregation(a) = item
                    && a.aggregator_name != "not"
                {
                    match self.relations.get(&a.relation) {
                        Some(Relation::Packed(p)) => {
                            clause_rels.push(p as *const PackedStorage);
                            clause_rel_names_rule.push(a.relation.clone());
                        }
                        _ => return None,
                    }
                }
            }
            if clause_rels.len() != clause_count + not_count_expected + agg_count_expected {
                return None;
            }

            // Head rel pointers (with parallel name collection for pool refresh).
            let (head_rel_names_rule, head_rels): (Vec<String>, Vec<*mut PackedStorage>) = rule
                .heads
                .iter()
                .filter_map(|head| match self.relations.get(&head.relation)? {
                    Relation::Packed(p) => Some((
                        head.relation.clone(),
                        p as *const PackedStorage as *mut PackedStorage,
                    )),
                    Relation::Generic(_) => None,
                })
                .unzip();

            if head_rels.len() != rule.heads.len() {
                return None;
            }

            // Build 2 handles per clause (full + recent).
            // Index: clause_offset * 2 + use_recent
            let rule_handle_start = handles_flat.len();
            rule_handle_offsets.push(rule_handle_start);

            // Extract clause body items in order to find the primary bound column.
            let rule_clauses: Vec<&crate::eval::compiled::CClause> = rule
                .body
                .iter()
                .filter_map(|item| match item {
                    CBodyItem::Clause(c) => Some(c),
                    _ => None,
                })
                .collect();

            for (clause_offset, clause) in rule_clauses.iter().enumerate() {
                let rel_ptr = clause_rels[clause_offset];
                let rel_name = &clause_rel_names_rule[clause_offset];
                for use_recent_flag in [0u32, 1u32] {
                    ri_spec_rel_names.push(rel_name.clone());
                    if clause.bound_cols.is_empty() {
                        // Full-scan clause — null handle (never accessed by inline probe)
                        handles_flat.push(JitLookupHandle::null());
                        specs_flat.push(LookupSpec {
                            rel: rel_ptr,
                            col: 0,
                            use_recent: use_recent_flag,
                        });
                    } else {
                        let col = clause.bound_cols[0];
                        // SAFETY: The engine holds this packed input stable during context construction.
                        let ps = unsafe { &*rel_ptr };
                        let idx = if use_recent_flag != 0 {
                            ps.jit_recent_indices.get(col)
                        } else {
                            ps.jit_indices.get(col)
                        };
                        let handle = match idx {
                            Some(i) => JitLookupHandle::from_index(i),
                            None => JitLookupHandle::null(),
                        };
                        handles_flat.push(handle);
                        specs_flat.push(LookupSpec {
                            rel: rel_ptr,
                            col: col as u32,
                            use_recent: use_recent_flag,
                        });
                    }
                }
            }

            ri_clause_rel_names.push(clause_rel_names_rule.into_boxed_slice());
            ri_head_rel_names.push(head_rel_names_rule.into_boxed_slice());

            let clause_rels_box: Box<[*const PackedStorage]> = clause_rels.into_boxed_slice();
            let head_rels_box: Box<[*mut PackedStorage]> = head_rels.into_boxed_slice();
            let head_rels_ptr: *const *mut PackedStorage = head_rels_box.as_ptr();

            // Build dedup handle pointers (one per head relation).
            let dedup_handles: Box<[*mut crate::eval::jit_index::JitDedupHandle]> = head_rels_box
                .iter()
                // SAFETY: Each pointer names live packed storage. Taking a raw field address creates no mutable reference.
                .map(|&ps| unsafe { &raw mut (*ps).jit_dedup.handle })
                .collect();
            let head_dedup_handles_ptr = dedup_handles.as_ptr();

            // lookup_handles and jit_rels pointers will be fixed up after flat buffers are boxed.
            let ctx = Box::new(PackedJitContextV3 {
                rels: clause_rels_box.as_ptr(),
                rels_len: clause_rels_box.len() as u32,
                _pad: 0,
                head_rels: head_rels_ptr,
                lookup_handles: std::ptr::null(), // fixed up below
                head_dedup_handles: head_dedup_handles_ptr,
                jit_rels: std::ptr::null(), // fixed up below
            });

            rule_ctx_ptrs_vec.push(&*ctx as *const PackedJitContextV3 as *mut PackedJitContextV3);

            per_rule_clause_rels.push(clause_rels_box);
            per_rule_head_rels.push(head_rels_box);
            per_rule_dedup_handles.push(dedup_handles);
            per_rule_ctxs.push(ctx);
        }

        let total_handles = handles_flat.len() as u32;
        let mut handles_box: Box<[JitLookupHandle]> = handles_flat.into_boxed_slice();
        let specs_box: Box<[LookupSpec]> = specs_flat.into_boxed_slice();

        // Fix up per-rule ctx lookup_handles pointers now that handles_box is stable.
        for (rule_i, ctx) in per_rule_ctxs.iter_mut().enumerate() {
            let offset = rule_handle_offsets[rule_i];
            // SAFETY: handles_box is pinned in a Box which won't move.
            ctx.lookup_handles = unsafe { handles_box.as_mut_ptr().add(offset) };
        }

        // Advance only writable relations. All other inputs were consumed
        // in full and have no recent variants in this stratum.
        let written = &self.stratification.as_ref()?.scc_writes[pool_key.0];
        let (ri_all_rel_names, all_rels): (Vec<String>, Vec<*mut PackedStorage>) = self
            .relations
            .iter()
            .filter(|(name, _)| written.contains(*name))
            .filter_map(|(name, rel)| match rel {
                Relation::Packed(p) => Some((
                    name.clone(),
                    p as *const PackedStorage as *mut PackedStorage,
                )),
                Relation::Generic(_) => None,
            })
            .unzip();

        let all_rels_box: Box<[*mut PackedStorage]> = all_rels.into_boxed_slice();
        let rule_ctx_ptrs_box: Box<[*mut PackedJitContextV3]> =
            rule_ctx_ptrs_vec.into_boxed_slice();

        let stage4_ctx = Box::new(StratumStage4Ctx {
            iterations: Default::default(),
            rule_ctxs: rule_ctx_ptrs_box.as_ptr(),
            num_rules: per_rule_ctxs.len() as u32,
            _pad: 0,
            all_rels: all_rels_box.as_ptr(),
            n_all_rels: all_rels_box.len() as u32,
            _pad2: 0,
            handles_buf: handles_box.as_mut_ptr(),
            lookup_specs: specs_box.as_ptr(),
            total_handles,
            _pad3: 0,
            // Unused fields (reserved for future use):
            tuple_sets_buf: std::ptr::null(),
            jit_rel_specs: std::ptr::null(),
            jit_rel_ptrs: std::ptr::null_mut(),
            total_jit_rels: 0,
            _pad5: 0,
        });

        let refresh_info = StratumStage4RefreshInfo {
            all_rel_names: ri_all_rel_names.into_boxed_slice(),
            lookup_spec_rel_names: ri_spec_rel_names.into_boxed_slice(),
            clause_rel_names: ri_clause_rel_names,
            head_rel_names: ri_head_rel_names,
        };
        Some(StratumStage4Runtime {
            pool_key,
            segment_layout: Vec::new(),
            stage4_ctx,
            _per_rule_clause_rels: per_rule_clause_rels,
            _per_rule_head_rels: per_rule_head_rels,
            _per_rule_ctxs: per_rule_ctxs,
            _rule_ctx_ptrs: rule_ctx_ptrs_box,
            _all_rels: all_rels_box,
            _per_rule_dedup_handles: per_rule_dedup_handles,
            _handles_buf: handles_box,
            _lookup_specs: specs_box,
            refresh_info,
        })
    }

    /// Repopulate a pooled `StratumStage4Runtime` with new engine-specific pointers.
    ///
    /// Updates all raw `*const/*mut PackedStorage` and `*mut JitDedupHandle` slots in the
    /// runtime to point to this engine's relations.  Also rebuilds `jit_indices` and
    /// the `_handles_buf` so the first JIT body execution sees valid data.
    ///
    /// Returns `false` if any required relation is missing (shouldn't happen for pooled runtimes
    /// built from the same program).
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    fn repopulate_runtime(&mut self, rt: &mut StratumStage4Runtime) -> bool {
        use crate::eval::jit_index::JitLookupHandle;
        use crate::eval::relation::Relation;

        let info = &rt.refresh_info;

        // 1. Update _all_rels
        for (slot, name) in rt._all_rels.iter_mut().zip(info.all_rel_names.iter()) {
            if let Some(Relation::Packed(ps)) = self.relations.get(name.as_str()) {
                *slot = ps as *const _ as *mut _;
            } else {
                return false;
            }
        }
        // stage4_ctx.all_rels already points into _all_rels (Box didn't move). ✓

        // 2. Update _lookup_specs.rel
        for (spec, name) in rt
            ._lookup_specs
            .iter_mut()
            .zip(info.lookup_spec_rel_names.iter())
        {
            if let Some(Relation::Packed(ps)) = self.relations.get(name.as_str()) {
                spec.rel = ps as *const _;
            } else {
                return false;
            }
        }

        // 3. Update _per_rule_clause_rels and _per_rule_head_rels and _per_rule_dedup_handles
        for rule_i in 0..rt._per_rule_clause_rels.len() {
            let clause_names = &info.clause_rel_names[rule_i];
            for (slot, name) in rt._per_rule_clause_rels[rule_i]
                .iter_mut()
                .zip(clause_names.iter())
            {
                if let Some(Relation::Packed(ps)) = self.relations.get(name.as_str()) {
                    *slot = ps as *const _;
                } else {
                    return false;
                }
            }
            // ctx.rels already points into clause_rels_box (Box didn't move). ✓

            let head_names = &info.head_rel_names[rule_i];
            for (slot, name) in rt._per_rule_head_rels[rule_i]
                .iter_mut()
                .zip(head_names.iter())
            {
                if let Some(Relation::Packed(ps)) = self.relations.get(name.as_str()) {
                    *slot = ps as *const _ as *mut _;
                } else {
                    return false;
                }
            }
            // ctx.head_rels already points into head_rels_box (Box didn't move). ✓

            // Rebuild dedup handles from updated head_rels.
            for (slot, &head_ps) in rt._per_rule_dedup_handles[rule_i]
                .iter_mut()
                .zip(rt._per_rule_head_rels[rule_i].iter())
            {
                // SAFETY: The current run owns this head. Refresh its raw handle address without borrowing the field.
                *slot = unsafe { &raw mut (*head_ps).jit_dedup.handle };
            }
            // ctx.head_dedup_handles already points into dedup_box (Box didn't move). ✓
        }

        // 5. Rebuild _handles_buf from new jit_indices.
        //    Non-native path runs full-variant body BEFORE first advance_s4 call,
        //    so stale handle entries would be dereferenced → must be refreshed here.
        let total = rt.stage4_ctx.total_handles as usize;
        for i in 0..total {
            // SAFETY: i indexes the retained boxed spec array populated for this invocation.
            let spec = unsafe { &*rt.stage4_ctx.lookup_specs.add(i) };
            // SAFETY: The rebound spec points into this engine's relation map, which stays fixed during execution.
            let ps = unsafe { &*spec.rel };
            let idx_opt = if spec.use_recent != 0 {
                ps.jit_recent_indices.get(spec.col as usize)
            } else {
                ps.jit_indices.get(spec.col as usize)
            };
            // SAFETY: The parallel handle array has an exclusive cell for each spec before the next probe.
            let handle = unsafe { &mut *rt.stage4_ctx.handles_buf.add(i) };
            *handle = match idx_opt {
                Some(idx) => JitLookupHandle::from_index(idx),
                None => JitLookupHandle::null(),
            };
        }

        true
    }

    /// Build the native runtime context for Stage 4 stratum execution.
    ///
    /// Returns `None` if any clause or head relation lacks `jit_native` (i.e., `advance_jit()`
    /// has not yet been called), or if any relation is not packed.
    ///
    /// The returned `StratumStage4NativeRuntime` holds the `StratumStage4NativeCtx` and
    /// all backing allocations.  `jit_advance_native` refreshes the pointer buffers
    /// after each `advance_jit()` call.
    ///
    #[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
    fn build_stratum_stage4_native_runtime(
        &mut self,
        rules: &[&CRule],
    ) -> Option<crate::eval::jit::packed_helpers::StratumStage4NativeRuntime> {
        use crate::eval::jit::packed_helpers::{
            NativeHeadSpec, NativeScanSpec, StratumStage4NativeCtx, StratumStage4NativeRuntime,
        };
        use crate::eval::jit::storage::JitRelData;
        use crate::eval::relation::Relation;
        use crate::eval::specialized::PackedStorage;

        // Eagerly advance any packed relation that hasn't yet had `advance_jit()` called.
        // This serves two purposes:
        //   1. Populates `jit_native` so the `?` guards below don't return None.
        //   2. Moves initial EDB facts from `delta` → `recent`, so the JIT's upfront
        //      `jit_advance_native` sees `had_delta=false` and takes the cheap EDB path
        //      instead of rebuilding the full projection a second time.
        //
        // Without pre-advancing, the eager init would call `build_native_projection()` and
        // the upfront JIT advance would immediately rebuild it (double-build), adding ~50–100µs
        // of wasted work per engine run.
        {
            // Clone the JIT Arc once before borrowing self.relations mutably,
            // so cache lookups/updates don't conflict with the relation borrow.
            let jit_arc = self.jit.as_ref().map(Arc::clone);

            let indexed: FxHashSet<&str> = rules
                .iter()
                .flat_map(|r| {
                    r.body
                        .iter()
                        .filter_map(|item| match item {
                            CBodyItem::Clause(c) => Some(c.relation.as_str()),
                            _ => None,
                        })
                        .skip(1)
                })
                .collect();
            let all_rels: FxHashSet<&str> = rules
                .iter()
                .flat_map(|r| {
                    r.body
                        .iter()
                        .filter_map(|item| {
                            if let CBodyItem::Clause(c) = item {
                                Some(c.relation.as_str())
                            } else {
                                None
                            }
                        })
                        .chain(r.heads.iter().map(|h| h.relation.as_str()))
                })
                .collect();
            for name in all_rels {
                if let Some(Relation::Packed(ps)) = self.relations.get_mut(name) {
                    let needs_indices = ps.jit_is_edb && indexed.contains(name);
                    if ps
                        .jit_native
                        .as_ref()
                        .is_some_and(|native| native.total_built_count != ps.count)
                    {
                        ps.jit_native = None;
                    }
                    if ps.jit_native.is_none() {
                        // Cold path: move delta→recent, then build the native projection.
                        // Skip JitHashIndex rebuild: the native path uses JitColIndex (in
                        // jit_native) and never reads jit_indices / jit_recent_indices.
                        // Hash indices are never consumed anywhere. Skipping the 4×O(n log n)
                        // JitHashIndex builds saves ~20µs per stratum run for triangle n=20.
                        ps.advance_jit_skip_hash_indices();

                        // EDB total cache: for EDB non-sink relations, the sorted `total`
                        // JitRelData (with JitColIndex) can be reused across Engine instances
                        // when the same facts are loaded (same count + same data hash).
                        // Saves O(n log n) sort + JitColIndex rebuild per hot-bench iteration.
                        let native = if needs_indices {
                            if let Some(arc) = &jit_arc {
                                let arity = ps.arity;
                                let count = ps.count;
                                let data_hash = {
                                    use std::hash::Hasher;
                                    let mut h = rustc_hash::FxHasher::default();
                                    let words = &ps.packed_data;
                                    // SAFETY: A u32 slice has four initialized bytes per word and u8 has no stronger alignment requirement.
                                    let bytes = unsafe {
                                        std::slice::from_raw_parts(
                                            words.as_ptr() as *const u8,
                                            words.len() * 4,
                                        )
                                    };
                                    h.write(bytes);
                                    h.finish()
                                };
                                // Try cache hit (lock, check, clone, unlock).
                                let cached = {
                                    let jit = arc.lock().unwrap_or_else(|e| e.into_inner());
                                    jit.edb_native_total_cache.get(name).and_then(
                                        |(cached_count, cached_hash, cached_rel)| {
                                            if *cached_count == count && *cached_hash == data_hash
                                                && cached_rel.arity as usize == arity
                                                // SAFETY: The compiler lock retains the immutable cached allocation. Count and arity were checked above.
                                                && unsafe { std::slice::from_raw_parts(cached_rel.data, count * arity) } == ps.packed_data {

                                                // SAFETY: The locked projection has matching arity and initialized rows. Cloning copies all owned buffers.
                                                Some(unsafe {
                                                    crate::eval::jit::storage::clone_jit_rel_data_with_indices(
                                                        cached_rel, arity, true,
                                                    )
                                                })
                                            } else {
                                                None
                                            }
                                        },
                                    )
                                };
                                if let Some(cached_total) = cached {
                                    // Use pre-sorted total from cache — O(n) clone.
                                    ps.build_native_projection_with_total(cached_total)
                                } else {
                                    // Cache miss: build normally, then populate cache.
                                    let native = ps.build_projection(needs_indices);
                                    {
                                        // SAFETY: The freshly built total is live and its arity matches this packed source. The clone owns its storage.
                                        let total_clone = unsafe {
                                            crate::eval::jit::storage::clone_jit_rel_data_with_indices(
                                                &native.total, arity, true,
                                            )
                                        };
                                        let mut jit = arc.lock().unwrap_or_else(|e| e.into_inner());
                                        jit.edb_native_total_cache.insert(
                                            name.to_owned(),
                                            (count, data_hash, total_clone),
                                        );
                                    }
                                    native
                                }
                            } else {
                                ps.build_projection(needs_indices)
                            }
                        } else {
                            ps.build_projection(needs_indices)
                        };
                        ps.jit_native = Some(native);
                    } else {
                        // jit_native already exists.  Two cases:
                        // 1. Delta is non-empty: deep-cloned (PackedStorage::clone) and new facts
                        //    were inserted since the clone.  Advance to move delta→recent and
                        //    refresh jit_native.
                        // 2. build_indices mismatch: jit_native was built in an earlier stratum
                        //    where jit_is_edb was false (e.g. fact stratum where the relation was
                        //    a head), but this stratum uses the relation as an EDB body clause.
                        //    Rebuild jit_native with col_indices so inner-clause probes work.
                        if !ps.delta.is_empty() {
                            ps.advance_jit_skip_hash_indices();
                        }
                        if needs_indices && !ps.jit_native.as_ref().unwrap().build_indices {
                            ps.jit_native = Some(ps.build_projection(needs_indices));
                        }
                    }
                }
            }
        }

        let mut scan_rels_vec: Vec<*mut JitRelData> = Vec::new();
        let mut total_rels_vec: Vec<*mut JitRelData> = Vec::new();
        let mut head_rels_vec: Vec<*mut JitRelData> = Vec::new();
        let mut head_total_rels_vec: Vec<*mut JitRelData> = Vec::new();
        let mut scan_specs_vec: Vec<NativeScanSpec> = Vec::new();
        let mut head_specs_vec: Vec<NativeHeadSpec> = Vec::new();

        for rule in rules {
            // Collect clause packed relations in order.
            let rule_clauses: Vec<&crate::eval::compiled::CClause> = rule
                .body
                .iter()
                .filter_map(|item| match item {
                    CBodyItem::Clause(c) => Some(c),
                    _ => None,
                })
                .collect();

            for clause in &rule_clauses {
                let ps = match self.relations.get(&clause.relation)? {
                    Relation::Packed(p) => p,
                    Relation::Generic(_) => return None,
                };
                let native = ps.jit_native.as_ref()?;
                let ps_ptr = ps as *const PackedStorage as *mut PackedStorage;

                // use_recent = 0 (total scan)
                let total_ptr = native.total.as_ref() as *const JitRelData as *mut JitRelData;
                scan_rels_vec.push(total_ptr);
                total_rels_vec.push(total_ptr);
                scan_specs_vec.push(NativeScanSpec {
                    rel: ps_ptr,
                    use_recent: 0,
                    _pad: 0,
                });

                // use_recent = 1 (recent scan)
                let recent_ptr = native.recent.as_ref() as *const JitRelData as *mut JitRelData;
                scan_rels_vec.push(recent_ptr);
                total_rels_vec.push(total_ptr);
                scan_specs_vec.push(NativeScanSpec {
                    rel: ps_ptr,
                    use_recent: 1,
                    _pad: 0,
                });
            }

            // Collect head packed relations.
            for head in &rule.heads {
                let ps = match self.relations.get(&head.relation)? {
                    Relation::Packed(p) => p,
                    Relation::Generic(_) => return None,
                };
                let native = ps.jit_native.as_ref()?;
                let ps_ptr = ps as *const PackedStorage as *mut PackedStorage;
                let new_ptr = native.new.as_ref() as *const JitRelData as *mut JitRelData;
                let total_ptr = native.total.as_ref() as *const JitRelData as *mut JitRelData;
                head_rels_vec.push(new_ptr);
                head_total_rels_vec.push(total_ptr);
                head_specs_vec.push(NativeHeadSpec { rel: ps_ptr });
            }
        }

        // Unique PackedStorage relations involved in this stratum (scan + head).
        // Only these relations need advancing during the fixpoint loop.
        // Including ALL relations is incorrect: jit_advance_native builds jit_native
        // for any relation with jit_native=None, but jit_is_edb may not be set correctly
        // for relations outside the current stratum, causing col_indices to be missing.
        let mut advance_set: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut advance_rels_vec: Vec<*mut PackedStorage> = Vec::new();
        for spec in &scan_specs_vec {
            let addr = spec.rel as usize;
            if advance_set.insert(addr) {
                advance_rels_vec.push(spec.rel);
            }
        }
        for spec in &head_specs_vec {
            let addr = spec.rel as usize;
            if advance_set.insert(addr) {
                advance_rels_vec.push(spec.rel);
            }
        }

        let n_scan_rels = scan_rels_vec.len() as u32;
        let n_head_rels = head_rels_vec.len() as u32;
        let n_advance_rels = advance_rels_vec.len() as u32;

        let mut scan_rels_buf: Box<[*mut JitRelData]> = scan_rels_vec.into_boxed_slice();
        let mut total_rels_buf: Box<[*mut JitRelData]> = total_rels_vec.into_boxed_slice();
        let mut head_rels_buf: Box<[*mut JitRelData]> = head_rels_vec.into_boxed_slice();
        let mut head_total_rels_buf: Box<[*mut JitRelData]> =
            head_total_rels_vec.into_boxed_slice();
        let advance_rels_buf: Box<[*mut PackedStorage]> = advance_rels_vec.into_boxed_slice();
        let scan_specs_buf: Box<[NativeScanSpec]> = scan_specs_vec.into_boxed_slice();
        let head_specs_buf: Box<[NativeHeadSpec]> = head_specs_vec.into_boxed_slice();

        let ctx = Box::new(StratumStage4NativeCtx {
            iterations: Default::default(),
            scan_rels: scan_rels_buf.as_mut_ptr(),
            total_rels: total_rels_buf.as_mut_ptr(),
            n_scan_rels,
            _pad0: 0,
            head_rels: head_rels_buf.as_mut_ptr(),
            n_head_rels,
            _pad1: 0,
            advance_rels: advance_rels_buf.as_ptr(),
            n_advance_rels,
            _pad2: 0,
            head_total_rels: head_total_rels_buf.as_mut_ptr(),
            scan_specs: scan_specs_buf.as_ptr(),
            head_specs: head_specs_buf.as_ptr(),
        });

        Some(StratumStage4NativeRuntime {
            ctx,
            _scan_rels_buf: scan_rels_buf,
            _total_rels_buf: total_rels_buf,
            _head_rels_buf: head_rels_buf,
            _head_total_rels_buf: head_total_rels_buf,
            _advance_rels_buf: advance_rels_buf,
            _scan_specs_buf: scan_specs_buf,
            _head_specs_buf: head_specs_buf,
        })
    }
}
/// Return Stage 4 runtimes to the JIT pool when an engine is dropped.
/// On the next hot-bench iteration, `repopulate_runtime` rewrites engine-specific pointers
/// into the already-allocated boxes (zero allocations vs the ~9 Box allocs in a fresh build).
#[cfg(all(feature = "jit-asm", target_arch = "x86_64"))]
impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(jit_cell) = self.jit.as_ref()
            && !self.stratum_stage4_cache.is_empty()
            && let Ok(mut jit) = jit_cell.lock()
        {
            for (_stratum_key, runtime) in self.stratum_stage4_cache.drain() {
                let slot = StratumStage4Runtime::slot(runtime.pool_key);
                jit.stratum_runtime_pool.entry(slot).or_insert(runtime);
            }
        }
    }
}
