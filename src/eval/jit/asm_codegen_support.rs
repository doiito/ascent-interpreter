use super::*;
/// Detected pattern for a two-pointer sorted-merge intersection.
///
/// Fuses a col-scan level L (arity-2 EDB, one fresh col) with a fully-bound
/// existence-check level L+1 (arity-2 EDB, no fresh cols) into a single
/// two-pointer sorted-merge loop that eliminates the per-element hash probe.
///
/// Both relations must be native-path EDB (JitColIndex sorted vals arrays).
pub(super) struct MergePattern {
    /// Flat handle index for the scan relation at level L (includes use_recent).
    pub(super) scan_flat_idx: usize,
    /// Primary column for JitColIndex probe on the scan relation.
    pub(super) scan_primary_col: usize,
    /// Flat handle index for the existence relation at level L+1 (always total).
    pub(super) exist_flat_idx: usize,
    /// Primary column for JitColIndex probe on the existence relation.
    pub(super) exist_primary_col: usize,
    /// Variable ID of the key for the existence probe (bound before level L).
    pub(super) exist_key_var: u32,
    /// Variable ID bound as the fresh column from the scan level.
    pub(super) fresh_var: u32,
    /// Index of level L+1 (the existence check level).
    pub(super) exist_level: usize,
}

/// Detect whether levels [level, level+1] form a merge-intersectable pattern.
pub(super) fn detect_merge_pattern(p: &EmitParams<'_>, level: usize) -> Option<MergePattern> {
    if !p.use_jit_native {
        return None;
    }
    let exist_level = level + 1;
    let merge = crate::eval::jit::plan::merge(p.clauses, level)?;
    if p.is_rec[level] || p.is_rec[exist_level] || p.use_recent[exist_level] {
        return None;
    }
    let scan_flat_idx = p.rule_handle_base + level * 2 + if p.use_recent[level] { 1 } else { 0 };
    let exist_flat_idx = p.rule_handle_base + exist_level * 2; // total (use_recent=false)
    Some(MergePattern {
        scan_flat_idx,
        scan_primary_col: merge.scan_primary_col,
        exist_flat_idx,
        exist_primary_col: merge.exist_primary_col,
        exist_key_var: merge.exist_key_var,
        fresh_var: merge.fresh_var,
        exist_level,
    })
}

/// Validate a literal used as one operand of a binary op (`VarBinLit`/`LitBinVar`).
/// Eq/Ne are sound for any supported literal type (raw compare). Ordering
/// (Lt/Le/Gt/Ge) against an interned literal is rejected — `jit_cmp_interned`
/// is not wired for the literal-operand case (only var-var / var-var-via-Binary).
pub(super) fn check_literal_binop(op: CBinOp, lit: &Value) -> Result<(), String> {
    if literal_i32_imm(lit).is_none() {
        return Err(format!("asm: unsupported literal in binop: {lit:?}"));
    }
    if matches!(lit, Value::Interned(..))
        && matches!(op, CBinOp::Lt | CBinOp::Le | CBinOp::Gt | CBinOp::Ge)
    {
        return Err(format!(
            "asm: ordering ({op:?}) on interned literal not supported \
             (raw ID compare would be unsound; jit_cmp_interned not wired for literal operands)"
        ));
    }
    Ok(())
}

pub(super) fn check_expr(expr: &CExpr) -> Result<(), String> {
    match expr {
        CExpr::Var(_) | CExpr::DerefVar(_) => Ok(()),
        CExpr::Literal(v) => {
            if literal_i32_imm(v).is_some() {
                Ok(())
            } else {
                Err(format!("asm: unsupported literal: {v:?}"))
            }
        }
        CExpr::VarBinVar(op, _, _) => check_binop(*op),
        CExpr::VarBinLit(op, _, lit) | CExpr::LitBinVar(op, lit, _) => {
            check_binop(*op)?;
            check_literal_binop(*op, lit)
        }
        CExpr::Binary(op, a, b) => {
            check_binop(*op)?;
            check_expr(a)?;
            check_expr(b)?;
            if matches!(op, CBinOp::Lt | CBinOp::Le | CBinOp::Gt | CBinOp::Ge)
                && (is_interned_literal(a) || is_interned_literal(b))
            {
                return Err(format!(
                    "asm: ordering ({op:?}) on interned literal not supported \
                     (raw ID compare would be unsound; jit_cmp_interned not wired for literal operands)"
                ));
            }
            Ok(())
        }
        CExpr::Unary(CUnOp::Not | CUnOp::Neg | CUnOp::Deref, i) => check_expr(i),
        _ => Err(format!("asm: unsupported expr: {expr:?}")),
    }
}

pub(super) fn check_binop(op: CBinOp) -> Result<(), String> {
    use CBinOp::*;
    match op {
        Add | Sub | Mul | Div | Rem | Eq | Ne | Lt | Le | Gt | Ge | And | Or | BitAnd | BitOr
        | BitXor | Shl | Shr => Ok(()),
    }
}

pub(super) struct SimdFilter {
    comparand: SimdComparand,
    pub(super) elements_gt: bool,
    /// Index in `clause.conditions` to skip inside the SIMD element body (already filtered).
    pub(super) skip_cond: usize,
}

/// Try to detect a SIMD-filterable `>` or `<` condition on the free column.
///
/// Returns `Some(SimdFilter)` when:
///   - `clause.args[free_col]` is a fresh variable (being bound by this scan).
///   - One of `clause.conditions` is `CCondition::If(VarBinVar(Lt|Gt, ...) | VarBinLit(...) | LitBinVar(...))`.
///   - The comparand is a bound variable on the stack or an i32 literal.
pub(super) fn detect_simd_filter(
    clause: &CClause,
    free_col: usize,
    var_locs: &[VarLoc],
) -> Option<SimdFilter> {
    // Only applicable when the free column arg is a fresh variable.
    let free_var = match &clause.args[free_col] {
        CClauseArg::Var(vid) if clause.fresh_cols.iter().any(|&(c, _)| c == free_col) => *vid,
        _ => return None,
    };

    for (idx, cond) in clause.conditions.iter().enumerate() {
        let CCondition::If(expr) = cond else { continue };
        let result = match expr {
            // free_var < v2 → element < bound → elements_gt = false
            CExpr::VarBinVar(CBinOp::Lt, v1, v2) if *v1 == free_var && v1 != v2 => {
                var_loc_stack(var_locs, *v2).map(|s| (SimdComparand::Var(s), false))
            }
            // v1 < free_var → free_var > v1 → elements_gt = true
            CExpr::VarBinVar(CBinOp::Lt, v1, v2) if *v2 == free_var && v1 != v2 => {
                var_loc_stack(var_locs, *v1).map(|s| (SimdComparand::Var(s), true))
            }
            // free_var > v2 → elements_gt = true
            CExpr::VarBinVar(CBinOp::Gt, v1, v2) if *v1 == free_var && v1 != v2 => {
                var_loc_stack(var_locs, *v2).map(|s| (SimdComparand::Var(s), true))
            }
            // v1 > free_var → free_var < v1 → elements_gt = false
            CExpr::VarBinVar(CBinOp::Gt, v1, v2) if *v2 == free_var && v1 != v2 => {
                var_loc_stack(var_locs, *v1).map(|s| (SimdComparand::Var(s), false))
            }
            // free_var < n
            CExpr::VarBinLit(CBinOp::Lt, v, Value::I32(n)) if *v == free_var => {
                Some((SimdComparand::Lit(*n), false))
            }
            // free_var > n
            CExpr::VarBinLit(CBinOp::Gt, v, Value::I32(n)) if *v == free_var => {
                Some((SimdComparand::Lit(*n), true))
            }
            // n < free_var → free_var > n
            CExpr::LitBinVar(CBinOp::Lt, Value::I32(n), v) if *v == free_var => {
                Some((SimdComparand::Lit(*n), true))
            }
            // n > free_var → free_var < n
            CExpr::LitBinVar(CBinOp::Gt, Value::I32(n), v) if *v == free_var => {
                Some((SimdComparand::Lit(*n), false))
            }
            _ => None,
        };
        if let Some((comparand, elements_gt)) = result {
            return Some(SimdFilter {
                comparand,
                elements_gt,
                skip_cond: idx,
            });
        }
    }
    None
}

/// Emit an AVX2 SIMD prefix loop for an `is_col_value` contiguous scan.
///
/// Entry state: r15 = elem_ptr (u32*), rbx = end_ptr (exclusive).
/// Processes batches of 8 elements at a time using `vpcmpgtd` to filter.
/// Falls through to `scalar_hdr` when fewer than 8 elements remain.
///
/// Element body: for each passing element, binds the free column variable and
/// recurses into clause level+1 (or emits heads if at the last clause).
/// Conditions in `clause.conditions[filter.skip_cond]` are skipped (already filtered).
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_col_value_simd_prefix(
    asm: &mut Assembler,
    p: &EmitParams<'_>,
    level: usize,
    outer_exit: DynamicLabel,
    scalar_hdr: DynamicLabel,
    filter: &SimdFilter,
) -> Result<(), String> {
    let clause = &p.clauses[level];
    let free_col = 1 - clause.bound_cols[0];
    let mask_slot = simd_mask_slot(p.var_count, p.max_head_arity, p.max_depth);
    let vals_slot = simd_vals_slot(p.var_count, p.max_head_arity, p.max_depth);
    let simd_hdr = asm.new_dynamic_label();
    let simd_elem_hdr = asm.new_dynamic_label();
    let simd_elem_continue = asm.new_dynamic_label();

    // ── SIMD batch loop ───────────────────────────────────────────────────
    // Precondition: r15 = elem_ptr, rbx = end_ptr.
    // Jump to scalar_hdr when fewer than 8 elements remain.
    dynasm!(asm; =>simd_hdr);
    dynasm!(asm
        ; lea rdx, [r15 + 32]         // rdx = r15 + 32 (one past last batch element)
        ; cmp rdx, rbx
        ; jg =>scalar_hdr             // fewer than 8 elements → fall to scalar tail
    );
    // Broadcast the comparand value into ymm1.
    // Store comparand to simd_mask_slot temporarily (will be overwritten with the actual mask).
    // vpbroadcastd with mem32 source avoids the vmovd r32→xmm→ymm sequence.
    match &filter.comparand {
        SimdComparand::Var(slot) => dynasm!(asm
            ; mov eax, [rbp + *slot]
            ; mov [rbp + mask_slot], eax
        ),
        SimdComparand::Lit(n) => dynasm!(asm
            ; mov eax, DWORD *n
            ; mov [rbp + mask_slot], eax
        ),
    }
    dynasm!(asm
        ; vmovdqu ymm0, [r15]                      // load 8 u32 column values
        ; vpbroadcastd ymm1, [rbp + mask_slot]     // broadcast comparand (32-bit mem source)
    );
    // Signed compare: vpcmpgtd sets lane to 0xFFFFFFFF where lhs > rhs, else 0.
    if filter.elements_gt {
        dynasm!(asm; vpcmpgtd ymm2, ymm0, ymm1); // element > comparand
    } else {
        dynasm!(asm; vpcmpgtd ymm2, ymm1, ymm0); // comparand > element ⟺ element < comparand
    }
    // Extract the high bit of each 32-bit float lane as an 8-bit mask.
    // vmovmskps eax, ymm2 encoded as raw bytes: VEX.256.0F 50 /r
    //   C4 E1 7C 50 C2  →  vmovmskps eax, ymm2
    dynasm!(asm; .bytes [0xC4u8, 0xE1, 0x7C, 0x50, 0xC2]);
    dynasm!(asm
        ; vmovdqu [rbp + vals_slot], ymm0  // save batch values to stack
        ; vzeroupper                        // clear YMM upper halves before any Rust calls
        ; mov [rbp + mask_slot], eax        // overwrite temp comparand with actual mask
        ; add r15, 32                       // advance elem_ptr to next batch
    );

    // ── SIMD element body loop ────────────────────────────────────────────
    // r15 = next-batch ptr (callee-saved, survives Rust calls).
    // rbx = end_ptr (callee-saved, survives Rust calls).
    // [rbp + mask_slot]: 8-bit mask of remaining passing elements for this batch.
    // [rbp + vals_slot]: saved u32 values for this batch.
    dynasm!(asm; =>simd_elem_hdr);
    dynasm!(asm
        ; mov eax, [rbp + mask_slot]
        ; test eax, eax
        ; jz =>simd_hdr               // batch exhausted → fetch next
        ; bsf r10d, eax               // r10d = index of lowest set bit (0–7)
        ; btr eax, r10d               // clear that bit
        ; mov [rbp + mask_slot], eax
        ; lea r9, [rbp + vals_slot]
        ; mov ecx, [r9 + r10*4]       // ecx = element value at index r10
    );

    // Bind the free column variable from ecx (fresh → store; bound → compare+skip).
    emit_bind_col_value(asm, clause, free_col, simd_elem_continue, p.var_locs)?;

    // Emit conditions, skipping the one already handled by SIMD.
    for (idx, cond) in clause.conditions.iter().enumerate() {
        if idx == filter.skip_cond {
            continue;
        }
        if let CCondition::If(expr) = cond {
            emit_expr(asm, expr, p.var_locs, p.intern_cmp, simd_elem_continue)?;
            dynasm!(asm; test eax, eax; jz =>simd_elem_continue);
        }
    }

    // Emit level+1 body or (if last clause) rule conditions and heads.
    if level + 1 == p.clauses.len() {
        for expr in p.rule_conds {
            emit_expr(asm, expr, p.var_locs, p.intern_cmp, simd_elem_continue)?;
            dynasm!(asm; test eax, eax; jz =>simd_elem_continue);
        }
        emit_not_probes(
            asm,
            p.negations,
            p.clauses.len(),
            p.rule_i,
            p.var_locs,
            simd_elem_continue,
        )?;
        emit_heads(
            asm,
            p.heads,
            p.rule_i,
            p.var_count,
            p.max_head_arity,
            p.max_depth,
            p.pti,
            p.var_locs,
            p.use_jit_native,
            p.rule_head_base,
            p.jit_rel_data_grow_addr,
            p.jit_tuple_set_grow_addr,
            p.intern_cmp,
        )?;
    } else {
        let simd_sub_exhausted = asm.new_dynamic_label();
        emit_clause_level(asm, p, level + 1, outer_exit, simd_sub_exhausted)?;

        // When the level+1 body exhausts, restore r15/rbx from the slots written
        // by level+1's entry code (lines that save r15/rbx when level >= 2).
        // At entry to the element body: r15 = next_batch_ptr, rbx = end_ptr.
        // Level+1 saves these and simd_sub_exhausted restores them.
        dynasm!(asm; =>simd_sub_exhausted);
        let node_slot = level_node_save_slot(level, p.var_count, p.max_head_arity, p.max_depth);
        let dptr_slot = level_dptr_save_slot(level, p.var_count, p.max_head_arity, p.max_depth);
        dynasm!(asm
            ; mov r15, [rbp + node_slot]
            ; mov rbx, [rbp + dptr_slot]
        );
    }

    dynasm!(asm; =>simd_elem_continue);
    dynasm!(asm; jmp =>simd_elem_hdr);

    Ok(())
}
