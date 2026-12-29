//! Streaming body evaluation, condition checks and head projection.
use super::*;

impl Engine {
    // Clause arguments and generators historically skip unsupported shapes.
    // A checked operation must abort the rule even in those positions.
    fn eval_input(
        &self,
        expr: &crate::eval::compiled::CExpr,
        bindings: &Bindings,
    ) -> Result<Option<Value>, EvalError> {
        eval_cexpr(
            expr,
            bindings,
            Some(&self.type_registry),
            &self.var_interner,
        )
        .inspect_err(|err| {
            if matches!(err, EvalError::IntegerOverflow(_)) {
                self.record_pending_error(err.clone());
            }
        })
    }

    /// Derive all tuples from a rule using streaming evaluation.
    ///
    /// In semi-naive mode, for each clause position that has recent tuples,
    /// evaluate the rule with that clause using recent and all others using full.
    /// Uses recursive body processing with undo log to avoid materializing
    /// intermediate `Vec<Bindings>` between body items.
    pub(super) fn derive_tuples<'a>(&self, rule: &'a CRule, use_recent: bool) -> limits::Batch<'a> {
        let mut results = limits::Batch::new(self.budget);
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
            if self.pending_error.borrow().is_some() {
                break;
            }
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
        results: &mut limits::Batch<'a>,
        scratch: &mut Vec<Value>,
    ) {
        if offset >= body.len() {
            // All body items matched — emit head tuples
            for head in heads {
                if let Some(tuple) = self.eval_head_tuple(head, binding)
                    && let Err(err) = results.push(self, &head.relation, tuple)
                {
                    self.record_pending_error(err);
                    return;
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
                // Generate lazily so a failed rule need not materialize the rest of the range.
                if let Ok(Some(range_val)) = self.eval_input(&generator.expr, binding)
                    && let Some(values) = range_values(&range_val)
                {
                    for value in values {
                        if self.pending_error.borrow().is_some() {
                            break;
                        }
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
        results: &mut limits::Batch<'a>,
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
                        if let Ok(Some(val)) = self.eval_input(expr, binding) {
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
                    let Ok(Some(v)) = self.eval_input(expr, binding) else {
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
                if self.pending_error.borrow().is_some() {
                    break;
                }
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
                if self.pending_error.borrow().is_some() {
                    break;
                }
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
                        if self.pending_error.borrow().is_some() {
                            break;
                        }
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
                        if self.pending_error.borrow().is_some() {
                            break;
                        }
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
                    if self.pending_error.borrow().is_some() {
                        break;
                    }
                    bind_fresh_and_recurse!(tuple);
                }
            } else {
                for tuple in rel.iter_full() {
                    if self.pending_error.borrow().is_some() {
                        break;
                    }
                    bind_fresh_and_recurse!(tuple);
                }
            }
        } else if use_recent {
            // Fallback for complex patterns (expressions, repeated vars, etc.)
            for tuple in rel.iter_recent() {
                if self.pending_error.borrow().is_some() {
                    break;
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
        } else {
            for tuple in rel.iter_full() {
                if self.pending_error.borrow().is_some() {
                    break;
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
                    if let Ok(Some(val)) = self.eval_input(expr, binding) {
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
                    if let Ok(Some(evaluated)) = self.eval_input(expr, bindings)
                        && evaluated != *value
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
        results: &mut limits::Batch<'a>,
        scratch: &mut Vec<Value>,
    ) {
        let agg_results = match self.aggregate_group(agg, binding, undo) {
            Ok(rows) => rows,
            Err(error) => {
                self.record_pending_error(error);
                return;
            }
        };
        for result_tuple in agg_results {
            if self.pending_error.borrow().is_some() {
                break;
            }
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
            CCondition::If(expr) => match self.eval_input(expr, bindings) {
                Ok(Some(v)) => v.as_bool().unwrap_or(false),
                Ok(None) => false,
                Err(e) => {
                    self.record_pending_error(e);
                    false
                }
            },
            CCondition::IfLet { pattern, expr } | CCondition::Let { pattern, expr } => {
                match self.eval_input(expr, bindings) {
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
                .and_then(|cols| cols.names.get(col_idx))
                .and_then(|t| t.as_deref())
            {
                // Unsuffixed literals start as i32. Preserve existing casts in
                // wrapping mode but diagnose lossy implicit integer narrowing
                // in checked mode, including a signed-to-unsigned sign change.
                if value.type_name() == ty_name {
                    value
                } else if let Some(cast) = value.cast_to(ty_name) {
                    if self.type_registry.checked_arithmetic
                        && let Some(original) = value.as_i64()
                        && !matches!(ty_name, "f32" | "f64")
                        && !integer_cast_preserves(original, &cast)
                    {
                        self.record_pending_error(EvalError::IntegerOverflow("head conversion"));
                        return None;
                    }
                    cast
                } else {
                    value
                }
            } else {
                value
            };
            tuple.push(value);
        }

        Some(tuple)
    }
}

// Value::cast_to uses i64 for its integer input path. Compare the exact
// result, including wider targets which are outside Value::as_i64.
fn integer_cast_preserves(original: i64, cast: &Value) -> bool {
    match cast {
        Value::I128(n) => *n == i128::from(original),
        Value::U128(n) => u128::try_from(original) == Ok(*n),
        Value::U64(n) => u64::try_from(original) == Ok(*n),
        Value::Usize(n) => usize::try_from(original) == Ok(*n),
        _ => cast.as_i64() == Some(original),
    }
}
