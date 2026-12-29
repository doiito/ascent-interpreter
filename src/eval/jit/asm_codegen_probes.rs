//! x86-64 tuple set probes, column probes and merge intersections.
use super::*;

// ─── JitTupleSet probe ────────────────────────────────────────────────────

/// Emit an inline `JitTupleSet` probe for a fully-bound clause (all args already bound).
///
/// On match (tuple found in set): fall through.
/// On no-match (empty slot encountered): jump to `when_exhausted`.
///
/// # Constraints
/// - Supports arity 1–3 (returns Err for arity 0 or > 3).
/// - All clause args must be `Var`, `I32`, or `Bool`.
///
/// # Register protocol
/// Clobbers: rax, rcx, rdx, rdi, rsi, r8, r9, r10, r11.
///
/// # Source of JitTupleSet pointer
/// - Native path: `Some((flat_idx, total_rels_slot))` — load `total_rels[flat_idx]->tuple_set`
///   where `total_rels` is read from the precomputed stack slot `total_rels_slot`.
/// - Old path: `None` — ctx->tuple_sets_buf[handle_idx] via CTX_SLOT.
///
/// # JitTupleSet layout (from storage.rs)
/// - slots @ 0, mask @ 8, len @ 16
/// - stride = arity + 1 words per slot
/// - slot[0] = hash_tag (0 = empty), slot[1..N] = tuple words
///
/// Scalar (non-SIMD) tuple-set probe against `JitTupleSet` (open-addressed,
/// stride = arity+1).  Used for the non-native path and arity-3 fall-back.
///
/// When `native_probe` is `Some((flat_idx, tr_slot))`, loads the `JitTupleSet`
/// from `total_rels[flat_idx].tuple_set` (offset 32).  When `None`, loads from
/// the old `ctx->tuple_sets_buf[handle_idx]` path.
///
/// Caller must have already loaded `edi=arg0`, `esi=arg1` (arity≥2),
/// `r11d=arg2` (arity=3) before calling.
fn emit_tuple_set_probe_scalar(
    asm: &mut Assembler,
    clause: &CClause,
    handle_idx: usize,
    when_exhausted: DynamicLabel,
    var_locs: &[VarLoc],
    native_probe: Option<(usize, i32)>,
) -> Result<(), String> {
    let arity = clause.args.len();

    macro_rules! load_arg {
        ($asm:expr, $idx:expr, $tgt:ident) => {
            match &clause.args[$idx] {
                CClauseArg::Var(var_id) => {
                    emit_load_var($asm, var_locs, *var_id);
                    dynasm!($asm; mov $tgt, eax);
                }
                CClauseArg::Expr(CExpr::Literal(v)) => {
                    let n = literal_i32_imm(v).ok_or_else(|| {
                        format!("emit_tuple_set_probe: unsupported literal arg: {v:?}")
                    })?;
                    dynasm!($asm; mov $tgt, n);
                }
                _ => return Err(format!("emit_tuple_set_probe: unsupported arg type")),
            }
        };
    }

    // Load JitTupleSet pointer into rdi FIRST (uses rdi which aliases edi).
    if let Some((flat_idx, tr_slot)) = native_probe {
        let flat_idx_i32 = (flat_idx * 8) as i32;
        dynasm!(asm
            ; mov rdi, [rbp + tr_slot]
            ; mov rdi, [rdi + flat_idx_i32]
            ; add rdi, 32              // &JitRelData.tuple_set (offset 32)
        );
    } else {
        let handle_idx_i32 = (handle_idx * 8) as i32;
        dynasm!(asm
            ; mov rdi, [rbp + CTX_SLOT]
            ; mov rdi, [rdi + 56]      // tuple_sets_buf
            ; mov rdi, [rdi + handle_idx_i32]
        );
    }

    // r8 = slots ptr, r9 = mask
    dynasm!(asm; mov r8, [rdi]; mov r9, [rdi + 8]);

    // Load args AFTER rdi (safe: rdi no longer needed as pointer).
    load_arg!(asm, 0, edi);
    if arity >= 2 {
        load_arg!(asm, 1, esi);
    }
    if arity >= 3 {
        load_arg!(asm, 2, r11d);
    }

    // Compute tuple_hash
    dynasm!(asm; mov eax, 0x9e3779b9u32 as i32);
    dynasm!(asm; imul eax, eax, 0x9e3779b9u32 as i32; add eax, edi);
    if arity >= 2 {
        dynasm!(asm; imul eax, eax, 0x9e3779b9u32 as i32; add eax, esi);
    }
    if arity >= 3 {
        dynasm!(asm; imul eax, eax, 0x9e3779b9u32 as i32; add eax, r11d);
    }
    let hash_ok = asm.new_dynamic_label();
    dynasm!(asm; test eax, eax; jnz =>hash_ok; mov eax, 1; =>hash_ok);
    dynasm!(asm; mov edx, eax); // edx = hash_tag
    dynasm!(asm; mov r10, rax; and r10, r9); // r10 = slot

    let probe_lp = asm.new_dynamic_label();
    let probe_next = asm.new_dynamic_label();
    let probe_done = asm.new_dynamic_label();

    dynasm!(asm; =>probe_lp);
    match arity {
        1 => dynasm!(asm; lea rcx, [r10 + r10]),
        2 => dynasm!(asm; lea rcx, [r10 + r10*2]),
        _ => dynasm!(asm; lea rcx, [r10 + r10*3]),
    }
    dynasm!(asm
        ; mov eax, [r8 + rcx*4]
        ; test eax, eax
        ; je =>when_exhausted
        ; cmp eax, edx
        ; jne =>probe_next
    );
    dynasm!(asm; cmp [r8 + rcx*4 + 4], edi; jne =>probe_next);
    if arity >= 2 {
        dynasm!(asm; cmp [r8 + rcx*4 + 8], esi;   jne =>probe_next);
    }
    if arity >= 3 {
        dynasm!(asm; cmp [r8 + rcx*4 + 12], r11d; jne =>probe_next);
    }
    dynasm!(asm; jmp =>probe_done);
    dynasm!(asm; =>probe_next; inc r10; and r10, r9; jmp =>probe_lp);
    dynasm!(asm; =>probe_done);
    Ok(())
}

pub(super) fn emit_tuple_set_probe(
    asm: &mut Assembler,
    clause: &CClause,
    handle_idx: usize,
    when_exhausted: DynamicLabel,
    var_locs: &[VarLoc],
    // When Some((flat_idx, total_rels_slot)), native path: use cached total_rels slot.
    // When None, old ctx->tuple_sets_buf path.
    native_probe: Option<(usize, i32)>,
) -> Result<(), String> {
    let arity = clause.args.len();
    if arity == 0 || arity > 3 {
        return Err(format!(
            "emit_tuple_set_probe: arity {arity} unsupported (supported: 1–3)"
        ));
    }

    // Validate arg types
    for arg in &clause.args {
        match arg {
            CClauseArg::Var(_) => {}
            CClauseArg::Expr(CExpr::Literal(v)) if literal_i32_imm(v).is_some() => {}
            _ => {
                return Err(format!(
                    "emit_tuple_set_probe: unsupported arg type: {arg:?}"
                ));
            }
        }
    }

    // For both native and non-native paths, use the scalar JitTupleSet probe.
    // The SIMD Swiss-table path (JitSwissTable, commit 3392df1) was measured to add
    // ~15 instructions of setup overhead vs no benefit for small hot tables that fit
    // in L1/L2 cache.  The scalar probe is faster in the common case.
    emit_tuple_set_probe_scalar(
        asm,
        clause,
        handle_idx,
        when_exhausted,
        var_locs,
        native_probe,
    )
}

// ─── EDB full-probe via JitColIndex scan ───────────────────────────────────
//
// For an arity-2 clause where ALL args are bound (existence check), the
// JitTupleSet hash table is a poor fit at large n: the table is 12 bytes/slot
// and grows to ~96 KB for 5000 tuples, causing L2/L3 cache misses on every
// random probe.
//
// Instead: look up the bound primary-column value in the JitColIndex (which
// holds a compact hash of ~99 unique keys, ~1 KB, always in L1), get the
// start/count of the corresponding sorted col-1 values, then scan linearly
// through that contiguous range (≤50 u32s = ≤200 bytes, fits in L1).
//
// Preconditions:
//   - p.use_jit_native && !is_rec (EDB relation, native path)
//   - clause.fresh_cols.is_empty() (all args already bound)
//   - clause.args.len() == 2
//   - level >= 1
//
// On miss: jumps to when_not_found.
// On hit:  falls through (caller emits conditions/heads).
//
// Registers used (caller-saved or saved by level entry code):
//   rdi  = JitRelData*   (scratch)
//   r8   = JitColIndex*  (scratch)
//   r9   = keys ptr      (scratch)
//   eax, edx = hash slot / count (scratch)
//   ecx  = primary key   (scratch)
//   esi  = start         (scratch)
//   r11  = vals ptr      (scratch)
//   r10d = secondary key (scratch)
//   r15, rbx = scan ptr / count (saved by level >= 2 entry; free at level 1)
pub(super) fn emit_native_edb_full_probe(
    asm: &mut Assembler,
    p: &EmitParams<'_>,
    level: usize,
    clause: &CClause,
    when_not_found: DynamicLabel,
) -> Result<(), String> {
    let arity = clause.args.len();
    debug_assert_eq!(arity, 2);

    // flat handle index for total (non-recent) version of this clause's relation
    let total_flat_idx = p.rule_handle_base + level * 2;
    let total_flat_idx_i32 = (total_flat_idx * 8) as i32;

    // Load JitRelData* for this clause → rdi
    dynasm!(asm
        ; mov rdi, [rbp + CTX_SLOT]
        ; mov rdi, [rdi]                       // scan_rels ptr
        ; mov rdi, [rdi + total_flat_idx_i32]  // *mut JitRelData
    );

    // Use bound_cols[0] as the primary lookup column.
    let primary_col = clause.bound_cols[0];
    let secondary_col = 1 - primary_col;
    let primary_col_i32 = (primary_col * 8) as i32;

    // Load JitColIndex* for primary_col → r8
    dynasm!(asm
        ; mov r8, [rdi + 24]              // col_indices: *mut *mut JitColIndex
        ; mov r8, [r8 + primary_col_i32]  // JitColIndex* for primary_col
    );

    // Load primary key → ecx
    match &clause.args[primary_col] {
        CClauseArg::Var(var_id) => emit_load_var_ecx(asm, p.var_locs, *var_id),
        CClauseArg::Expr(CExpr::Literal(v)) => {
            let n = literal_i32_imm(v).ok_or_else(|| {
                format!("emit_native_edb_full_probe: unsupported primary literal: {v:?}")
            })?;
            dynasm!(asm; mov ecx, n);
        }
        _ => return Err("emit_native_edb_full_probe: unsupported primary arg type".to_string()),
    }

    // Hash-probe JitColIndex for primary key → start (esi), count (eax), vals (r11)
    // Knuth multiplicative hash: slot = (key * 0x9e3779b9) & mask
    dynasm!(asm
        ; mov eax, ecx
        ; imul eax, eax, 0x9e3779b9u32 as i32
        ; mov edx, [r8 + 24]   // JitColIndex.mask
        ; and eax, edx          // slot
        ; mov r9, [r8]          // keys ptr
    );

    let probe_lp = asm.new_dynamic_label();
    let probe_hit = asm.new_dynamic_label();

    dynasm!(asm; =>probe_lp);
    dynasm!(asm
        ; mov esi, [r9 + rax*4]
        ; cmp esi, -1i32           // EMPTY_KEY → key absent
        ; je =>when_not_found
        ; cmp esi, ecx
        ; je =>probe_hit
        ; inc eax
        ; and eax, edx
        ; jmp =>probe_lp
    );

    dynasm!(asm; =>probe_hit);
    // ranges[slot] = start(lo32) | count(hi32)
    dynasm!(asm
        ; mov r11, [r8 + 8]       // ranges ptr
        ; mov r11, [r11 + rax*8]  // ranges[slot]
        ; mov esi, r11d            // start = lo32
        ; shr r11, 32
        ; mov eax, r11d            // count = hi32
        ; mov r11, [r8 + 16]      // vals ptr
    );

    // Check count is non-zero and compute hi before loading secondary key
    // (secondary key load may clobber eax which holds count).
    dynasm!(asm
        ; test eax, eax
        ; jz =>when_not_found               // count == 0: not in relation
        ; lea edx, [rsi + rax - 1]          // edx = hi = start + count - 1
    );

    // Load secondary key → r10d  (emit_load_var writes eax; move to r10d)
    match &clause.args[secondary_col] {
        CClauseArg::Var(var_id) => {
            emit_load_var(asm, p.var_locs, *var_id);
            dynasm!(asm; mov r10d, eax);
        }
        CClauseArg::Expr(CExpr::Literal(v)) => {
            let n = literal_i32_imm(v).ok_or_else(|| {
                format!("emit_native_edb_full_probe: unsupported secondary literal: {v:?}")
            })?;
            dynasm!(asm; mov r10d, n);
        }
        _ => return Err("emit_native_edb_full_probe: unsupported secondary arg type".to_string()),
    }

    // Binary search: vals[lo..=hi] for secondary key (target = r10d).
    //
    // Registers:
    //   esi  = lo  (start index, updated each iteration)
    //   edx  = hi  (end index, updated each iteration)
    //   ecx  = mid (= (lo+hi)/2 each iteration)
    //   eax  = vals[mid]  (scratch)
    //   r10d = target (secondary key)
    //   r11  = vals base ptr
    //
    // vals is sorted ascending (JitColIndex invariant), so binary search
    // terminates in ceil(log₂(count)) ≤ 7 iterations for count ≤ 99.
    // The ~400-byte slice for a fixed primary key is L1-resident after the
    // first probe, making each subsequent probe essentially free.
    let bsearch_loop = asm.new_dynamic_label();
    let bsearch_right = asm.new_dynamic_label();
    let bsearch_found = asm.new_dynamic_label();

    dynasm!(asm
        ; =>bsearch_loop
        ; cmp esi, edx
        ; jg =>when_not_found               // lo > hi: not found
        ; lea ecx, [rsi + rdx]
        ; shr ecx, 1                        // mid = (lo + hi) / 2
        ; mov eax, [r11 + rcx*4]            // val = vals[mid]
        ; cmp eax, r10d
        ; je =>bsearch_found                // hit: fall through
        ; jb =>bsearch_right                // val < target → search right half
        ; lea edx, [rcx - 1]               // hi = mid - 1
        ; jmp =>bsearch_loop
        ; =>bsearch_right
        ; lea esi, [rcx + 1]               // lo = mid + 1
        ; jmp =>bsearch_loop
        ; =>bsearch_found
    );

    Ok(())
}

// ─── Merge intersection ───────────────────────────────────────────────────

/// Emit a two-pointer sorted-merge intersection loop.
///
/// Replaces the col-scan at `level` and the existence check at `level+1`.
/// For each (key_b, key_a) pair already established, probes both JitColIndex
/// sorted slices once and walks them with two pointers in O(|A|+|B|) steps,
/// binding the matched value as `fresh_var` and emitting heads (or deeper levels)
/// for each hit.
///
/// Register contract during the merge loop:
///   r15 = ptr_b: advancing pointer into scan vals slice
///   rbx = end_b: end of scan vals slice (fixed)
///   [rbp + ptr_a_slot] = ptr_a: advancing pointer into exist vals slice
///   [rbp + end_a_slot] = end_a: end of exist vals slice (fixed)
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_merge_scan_exist(
    asm: &mut Assembler,
    p: &EmitParams<'_>,
    level: usize,
    outer_exit: DynamicLabel,
    when_exhausted: DynamicLabel,
    mp: &MergePattern,
) -> Result<(), String> {
    // Reuse per-level stack slots for ptr_a and end_a.
    // level_vptr_slot  → ptr_a (current position in exist vals slice)
    // level_count_slot → end_a (fixed end of exist vals slice)
    let ptr_a_slot = level_vptr_slot(level, p.var_count, p.max_head_arity);
    let end_a_slot = level_count_slot(level, p.var_count, p.max_head_arity, p.max_depth);
    let exist_flat_idx_i32 = (mp.exist_flat_idx * 8) as i32;
    let scan_flat_idx_i32 = (mp.scan_flat_idx * 8) as i32;

    // ── Step 1: Probe existence relation for key_a → load vals_a slice ──────
    // Load JitRelData* for existence rel → rdi
    dynasm!(asm
        ; mov rdi, [rbp + CTX_SLOT]
        ; mov rdi, [rdi]                              // scan_rels ptr (NativeCtx offset 0)
        ; mov rdi, [rdi + exist_flat_idx_i32]         // *mut JitRelData for exist rel
    );
    let exist_pcol_off = (mp.exist_primary_col * 8) as i32;
    dynasm!(asm
        ; mov r8, [rdi + 24]                          // col_indices: *mut *mut JitColIndex
        ; mov r8, [r8 + exist_pcol_off]               // JitColIndex* for exist_primary_col
    );
    // Load exist key into ecx
    emit_load_var_ecx(asm, p.var_locs, mp.exist_key_var);
    // Hash probe JitColIndex: slot = (key * KNUTH32) & mask
    dynasm!(asm
        ; mov eax, ecx
        ; imul eax, eax, 0x9e3779b9u32 as i32
        ; mov edx, [r8 + 24]                          // JitColIndex.mask
        ; and eax, edx                                 // slot = hash & mask
        ; mov r9, [r8]                                 // keys ptr
    );
    let probe_a_lp = asm.new_dynamic_label();
    let probe_a_hit = asm.new_dynamic_label();
    dynasm!(asm; =>probe_a_lp);
    dynasm!(asm
        ; mov esi, [r9 + rax*4]
        ; cmp esi, -1i32
        ; je =>when_exhausted          // key absent: no intersection possible
        ; cmp esi, ecx
        ; je =>probe_a_hit
        ; inc eax
        ; and eax, edx
        ; jmp =>probe_a_lp
    );
    dynasm!(asm; =>probe_a_hit);
    // ranges[slot] = start(lo32) | count(hi32)
    dynasm!(asm
        ; mov r11, [r8 + 8]            // ranges ptr
        ; mov r11, [r11 + rax*8]       // ranges[slot]
        ; mov esi, r11d                // start_a = lo32
        ; shr r11, 32
        ; mov eax, r11d                // count_a = hi32
        ; mov r11, [r8 + 16]           // vals_a ptr
    );
    dynasm!(asm; test eax, eax; jz =>when_exhausted);
    // ptr_a = vals_a + start_a*4;  end_a = ptr_a + count_a*4
    // (rsi = start_a u32 zero-extended; rax = count_a u32 zero-extended)
    dynasm!(asm
        ; lea rcx, [r11 + rsi*4]       // ptr_a
        ; mov [rbp + ptr_a_slot], rcx
        ; lea rax, [rcx + rax*4]       // end_a = ptr_a + count_a*4
        ; mov [rbp + end_a_slot], rax
    );

    // ── Step 2: Probe scan relation for key_b → r15=ptr_b, rbx=end_b ────────
    dynasm!(asm
        ; mov rdi, [rbp + CTX_SLOT]
        ; mov rdi, [rdi]
        ; mov rdi, [rdi + scan_flat_idx_i32]          // *mut JitRelData for scan rel
    );
    let scan_pcol_off = (mp.scan_primary_col * 8) as i32;
    dynasm!(asm
        ; mov r8, [rdi + 24]
        ; mov r8, [r8 + scan_pcol_off]                // JitColIndex* for scan_primary_col
    );
    // Load scan key into ecx
    let scan_clause = &p.clauses[level];
    match &scan_clause.args[mp.scan_primary_col] {
        CClauseArg::Var(var_id) => emit_load_var_ecx(asm, p.var_locs, *var_id),
        CClauseArg::Expr(CExpr::Literal(v)) => {
            let n = literal_i32_imm(v)
                .ok_or_else(|| format!("emit_merge: unsupported scan key literal: {v:?}"))?;
            dynasm!(asm; mov ecx, n);
        }
        _ => return Err("emit_merge: unsupported scan key arg type".to_string()),
    }
    // Hash probe
    dynasm!(asm
        ; mov eax, ecx
        ; imul eax, eax, 0x9e3779b9u32 as i32
        ; mov edx, [r8 + 24]
        ; and eax, edx
        ; mov r9, [r8]
    );
    let probe_b_lp = asm.new_dynamic_label();
    let probe_b_hit = asm.new_dynamic_label();
    dynasm!(asm; =>probe_b_lp);
    dynasm!(asm
        ; mov esi, [r9 + rax*4]
        ; cmp esi, -1i32
        ; je =>when_exhausted
        ; cmp esi, ecx
        ; je =>probe_b_hit
        ; inc eax
        ; and eax, edx
        ; jmp =>probe_b_lp
    );
    dynasm!(asm; =>probe_b_hit);
    dynasm!(asm
        ; mov r11, [r8 + 8]
        ; mov r11, [r11 + rax*8]
        ; mov esi, r11d
        ; shr r11, 32
        ; mov eax, r11d
        ; mov r11, [r8 + 16]
    );
    dynasm!(asm; test eax, eax; jz =>when_exhausted);
    // r15 = ptr_b = vals_b + start_b*4;  rbx = end_b = ptr_b + count_b*4
    dynasm!(asm
        ; lea r15, [r11 + rsi*4]
        ; lea rbx, [r15 + rax*4]
    );

    // ── Step 3: Two-pointer sorted merge loop ────────────────────────────────
    // Each iteration: compare *ptr_b vs *ptr_a
    //   equal   → match: bind fresh_var, emit body, advance both
    //   b < a   → advance ptr_b (scan pointer)
    //   b > a   → advance ptr_a (exist pointer, in [rbp + ptr_a_slot])
    let merge_loop = asm.new_dynamic_label();
    let merge_adv_b = asm.new_dynamic_label();
    let merge_match = asm.new_dynamic_label();
    let merge_cont = asm.new_dynamic_label();

    dynasm!(asm; =>merge_loop);
    // Bounds checks
    dynasm!(asm; cmp r15, rbx; jge =>when_exhausted); // ptr_b >= end_b
    dynasm!(asm
        ; mov rax, [rbp + ptr_a_slot]
        ; cmp rax, [rbp + end_a_slot]
        ; jge =>when_exhausted                                // ptr_a >= end_a
    );
    // Compare elements (rax still = ptr_a)
    dynasm!(asm
        ; mov ecx, [r15]               // b_val = *ptr_b
        ; mov r10d, [rax]              // a_val = *ptr_a
        ; cmp ecx, r10d
        ; je =>merge_match
        ; jb =>merge_adv_b
        // b_val > a_val: advance ptr_a
        ; add rax, 4
        ; mov [rbp + ptr_a_slot], rax
        ; jmp =>merge_loop
    );
    dynasm!(asm; =>merge_adv_b);
    dynasm!(asm; add r15, 4; jmp =>merge_loop);

    dynasm!(asm; =>merge_match);
    // Bind fresh_var = ecx (the matched value)
    dynasm!(asm; mov edx, ecx);
    emit_store_var(asm, p.var_locs, mp.fresh_var);

    // Clause L conditions
    for cond in &scan_clause.conditions {
        if let CCondition::If(expr) = cond {
            emit_expr(asm, expr, p.var_locs, p.intern_cmp, merge_cont)?;
            dynasm!(asm; test eax, eax; jz =>merge_cont);
        }
    }
    // Clause L+1 conditions (existence check may carry additional filters)
    let exist_clause = &p.clauses[mp.exist_level];
    for cond in &exist_clause.conditions {
        if let CCondition::If(expr) = cond {
            emit_expr(asm, expr, p.var_locs, p.intern_cmp, merge_cont)?;
            dynasm!(asm; test eax, eax; jz =>merge_cont);
        }
    }

    if mp.exist_level + 1 == p.clauses.len() {
        // Terminal: emit rule-level conditions, anti-joins, and heads.
        for expr in p.rule_conds {
            emit_expr(asm, expr, p.var_locs, p.intern_cmp, merge_cont)?;
            dynasm!(asm; test eax, eax; jz =>merge_cont);
        }
        emit_not_probes(
            asm,
            p.negations,
            p.clauses.len(),
            p.rule_i,
            p.var_locs,
            merge_cont,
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
        // Non-terminal: recurse into deeper level (exist_level+1).
        // emit_clause_level(exist_level+1) will save r15/rbx at its top
        // (since exist_level+1 >= 2 when level >= 1) and sub_exhausted restores them.
        let sub_exhausted = asm.new_dynamic_label();
        emit_clause_level(asm, p, mp.exist_level + 1, outer_exit, sub_exhausted)?;
        dynasm!(asm; =>sub_exhausted);
        let node_slot =
            level_node_save_slot(mp.exist_level, p.var_count, p.max_head_arity, p.max_depth);
        let dptr_slot =
            level_dptr_save_slot(mp.exist_level, p.var_count, p.max_head_arity, p.max_depth);
        dynasm!(asm
            ; mov r15, [rbp + node_slot]
            ; mov rbx, [rbp + dptr_slot]
        );
    }

    // merge_cont: advance both pointers, then loop.
    dynasm!(asm; =>merge_cont);
    dynasm!(asm; add r15, 4); // advance ptr_b
    dynasm!(asm
        ; mov rax, [rbp + ptr_a_slot]
        ; add rax, 4
        ; mov [rbp + ptr_a_slot], rax            // advance ptr_a
        ; jmp =>merge_loop
    );
    Ok(())
}
