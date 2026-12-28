use super::*;
/// Build and insert all heads.
///
/// Non-native path: inline dedup probe for duplicates, then `packed_try_insert`.
///
/// Native path (Step 5): fully inline — JitTupleSet probe for dedup, then
/// direct write to `JitRelData.data` + JitTupleSet insert.  Growth callbacks
/// (`jit_rel_data_grow`, `jit_tuple_set_grow`) are called only on overflow.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_heads(
    asm: &mut Assembler,
    heads: &[CHeadClause],
    rule_i: usize,
    var_count: usize,
    max_head_arity: usize,
    max_depth: usize,
    pti: usize,
    var_locs: &[VarLoc],
    // When true, write directly to JitRelData (head_rels[flat_hi]) without any Rust
    // call in the common case.  CTX_SLOT holds a *mut StratumStage4NativeCtx.
    use_jit_native: bool,
    rule_head_base: usize,
    jit_rel_data_grow_addr: usize,
    jit_tuple_set_grow_addr: usize,
    icmp: &InternCmp,
) -> Result<(), String> {
    // Precompute native ctx array-ptr cache slots (used throughout native write path).
    let hr_slot = if use_jit_native {
        native_head_rels_slot(var_count, max_head_arity, max_depth)
    } else {
        0
    };
    let htr_slot = if use_jit_native {
        native_head_total_rels_slot(var_count, max_head_arity, max_depth)
    } else {
        0
    };

    for (hi, head) in heads.iter().enumerate() {
        let arity = head.args.len();
        let hoff: i32 = (hi as i32) * 8;
        let t0_off = head_col_slot(var_count, max_head_arity, 0);

        let after_emit = asm.new_dynamic_label();
        for (col, arg) in head.args.iter().enumerate() {
            emit_expr(asm, arg, var_locs, icmp, after_emit)?;
            dynasm!(asm; mov [rbp + head_col_slot(var_count, max_head_arity, col)], eax);
        }

        if use_jit_native {
            // ── Step 5: fully inline native write path ──────────────────────────
            //
            // Layout refs:
            //   StratumStage4NativeCtx:
            //     head_rels @ 24  (*mut *mut JitRelData)
            //   JitRelData:
            //     data      @  0  (*mut u32)
            //     len       @  8  (u64)
            //     cap       @ 16  (u64)
            //     tuple_set @ 32  (JitTupleSet embedded, 24 bytes)
            //     arity     @ 56  (u32)
            //   JitTupleSet (at JitRelData+32):
            //     slots     @  0  (*mut u32)   → absolute: JitRelData+32
            //     mask      @  8  (u64)        → absolute: JitRelData+40
            //     len       @ 16  (u64)        → absolute: JitRelData+48
            //
            // flat_hi = rule_head_base + hi; head_rels[flat_hi] = *mut JitRelData (.new buf)
            //
            // Register protocol:
            //   rdi = *mut JitRelData (reloaded after any call)
            //   r8  = tuple_set.slots (*mut u32)
            //   r9  = tuple_set.mask (u64)
            //   r10 = probe slot index (u64)
            //   rdx = hash_tag (u32; non-zero)
            //   rsi, rcx, rax = scratch

            let flat_hi = rule_head_base + hi;
            let flat_hi_i32 = (flat_hi * 8) as i32;

            if arity == 0 {
                // Zero-arity head: set new.len to 1 if not already 1 (idempotent).
                // No tuple_set probe needed — arity-0 has exactly one possible fact.
                // JitRelData.len @ 8; if already 1, skip write.
                dynasm!(asm
                    ; mov rdi, [rbp + hr_slot]         // head_rels (pre-cached)
                    ; mov rdi, [rdi + flat_hi_i32]     // *mut JitRelData
                    ; mov rax, [rdi + 8]               // len
                    ; test rax, rax
                    ; jnz =>after_emit                // if len != 0 → already inserted
                    ; mov rax, 1i32
                    ; mov [rdi + 8], rax               // set len = 1
                    ; =>after_emit
                );
                continue;
            }

            let write_path = asm.new_dynamic_label();
            let stride = (arity + 1) as i32;

            // ── 1. Compute tuple hash (shared for both probes) ───────────────────
            //   h = 0x9e3779b9; for each word w: h = h*0x9e3779b9 + w; if h==0: h=1
            dynasm!(asm; mov edx, 0x9e3779b9u32 as i32);
            for col in 0..arity {
                dynasm!(asm
                    ; imul edx, edx, 0x9e3779b9u32 as i32
                    ; add edx, [rbp + head_col_slot(var_count, max_head_arity, col)]
                );
            }
            {
                let hash_nonzero = asm.new_dynamic_label();
                dynasm!(asm; test edx, edx; jnz =>hash_nonzero; mov edx, 1; =>hash_nonzero);
            }
            // rdx = hash_tag (non-zero)

            // ── 2a. Cross-iteration dedup: probe total.tuple_set ─────────────────
            //   head_total_rels is pre-cached in htr_slot.
            //   total.tuple_set.slots @ JitRelData+32, mask @ JitRelData+40
            {
                dynasm!(asm
                    ; mov rdi, [rbp + htr_slot]        // head_total_rels (pre-cached)
                    ; mov rdi, [rdi + flat_hi_i32]     // *mut JitRelData (total)
                    ; mov r8, [rdi + 32]               // total.tuple_set.slots
                    ; mov r9, [rdi + 40]               // total.tuple_set.mask
                    ; mov r10, rdx                     // slot = hash & mask
                    ; and r10, r9
                );
                let total_probe_lp = asm.new_dynamic_label();
                let total_probe_next = asm.new_dynamic_label();
                let total_probe_miss = asm.new_dynamic_label();
                dynasm!(asm; =>total_probe_lp);
                dynasm!(asm; imul rcx, r10, stride);
                dynasm!(asm
                    ; mov eax, [r8 + rcx*4]
                    ; test eax, eax
                    ; jz =>total_probe_miss    // empty → not in total
                    ; cmp eax, edx
                    ; jne =>total_probe_next   // hash mismatch
                );
                for col in 0..arity {
                    let field_off = ((1 + col) as i32) * 4;
                    dynasm!(asm
                        ; mov eax, [r8 + rcx*4 + field_off]
                        ; cmp eax, [rbp + head_col_slot(var_count, max_head_arity, col)]
                        ; jne =>total_probe_next
                    );
                }
                // Found in total → cross-iteration duplicate, skip
                dynasm!(asm; jmp =>after_emit);
                dynasm!(asm; =>total_probe_next);
                dynasm!(asm; inc r10; and r10, r9; jmp =>total_probe_lp);
                dynasm!(asm; =>total_probe_miss);
                // Not in total → check new (within-iteration dedup)
            }

            // ── 2b. Within-iteration dedup: probe new.tuple_set ──────────────────
            //   head_rels is pre-cached in hr_slot.
            //   Reuse r10 as slot (recompute from hash & mask of new.tuple_set).
            {
                dynasm!(asm
                    ; mov rdi, [rbp + hr_slot]         // head_rels (pre-cached)
                    ; mov rdi, [rdi + flat_hi_i32]     // *mut JitRelData (new)
                    ; mov r8, [rdi + 32]               // new.tuple_set.slots
                    ; mov r9, [rdi + 40]               // new.tuple_set.mask
                    ; mov r10, rdx                     // slot = hash & mask
                    ; and r10, r9
                );
                let probe_lp = asm.new_dynamic_label();
                let probe_next = asm.new_dynamic_label();
                dynasm!(asm; =>probe_lp);
                dynasm!(asm; imul rcx, r10, stride);
                dynasm!(asm
                    ; mov eax, [r8 + rcx*4]
                    ; test eax, eax
                    ; jz =>write_path          // empty → not found, proceed to write
                    ; cmp eax, edx
                    ; jne =>probe_next
                );
                for col in 0..arity {
                    let field_off = ((1 + col) as i32) * 4;
                    dynasm!(asm
                        ; mov eax, [r8 + rcx*4 + field_off]
                        ; cmp eax, [rbp + head_col_slot(var_count, max_head_arity, col)]
                        ; jne =>probe_next
                    );
                }
                // All match → within-iteration duplicate, skip
                dynasm!(asm; jmp =>after_emit);
                dynasm!(asm; =>probe_next);
                dynasm!(asm; inc r10; and r10, r9; jmp =>probe_lp);
                // (write_path follows below — rdi still = *mut JitRelData (new))
            }

            // ── 6. write_path: new tuple — write to JitRelData.data + tuple_set ──
            dynasm!(asm; =>write_path);
            // r10 = empty slot index (save across grow calls by using callee-saved pattern)
            // rdx = hash_tag
            // rdi = *mut JitRelData
            // r8  = slots ptr (may need reload after jit_rel_data_grow if data changed)
            // r9  = mask

            // 6a. Check capacity; call jit_rel_data_grow if full
            //   len @ rdi+8, cap @ rdi+16
            {
                let skip_grow = asm.new_dynamic_label();
                dynasm!(asm
                    ; mov rsi, [rdi + 8]    // len
                    ; mov rcx, [rdi + 16]   // cap
                    ; cmp rsi, rcx
                    ; jne =>skip_grow
                    // Save r10 (slot) and rdx (hash) across the grow call.
                    // r10 and rdx are caller-saved; push/pop around call.
                    ; push r10
                    ; push rdx
                    // rdi already = *mut JitRelData (first arg)
                    ; mov rax, QWORD jit_rel_data_grow_addr as _
                    ; call rax
                    // Restore
                    ; pop rdx
                    ; pop r10
                    // Reload rdi (clobbered by call); use pre-cached head_rels slot
                    ; mov rdi, [rbp + hr_slot]
                    ; mov rdi, [rdi + flat_hi_i32]
                    ; =>skip_grow
                );
            }

            // 6b. Write arity words to data[len * arity]
            //   data @ rdi+0, len @ rdi+8 (reload after possible grow)
            dynasm!(asm
                ; mov rsi, [rdi + 8]         // len (reload)
                ; mov rcx, [rdi]             // data ptr
                ; imul rax, rsi, (arity * 4) as i32  // byte offset = len * arity * 4
                ; add rcx, rax               // write_ptr = data + len*arity*4
            );
            for col in 0..arity {
                dynasm!(asm
                    ; mov eax, [rbp + head_col_slot(var_count, max_head_arity, col)]
                    ; mov [rcx + (col * 4) as i32], eax
                );
            }
            // Increment len (rdi = *mut JitRelData, len @ offset 8)
            dynasm!(asm
                ; mov rax, [rdi + 8]
                ; inc rax
                ; mov [rdi + 8], rax
            );

            // 6c. Insert into JitTupleSet at the empty slot (r10 = slot, rdx = hash_tag)
            //   slots ptr may be stale if jit_rel_data_grow moved data — but JitRelData
            //   itself didn't move, so reload r8/r9 from rdi+32/rdi+40.
            dynasm!(asm
                ; mov r8, [rdi + 32]   // reload slots ptr (in case grow ran)
                ; mov r9, [rdi + 40]   // reload mask
            );
            // Write slot: slots[r10*stride + 0] = hash_tag; slots[r10*stride + k+1] = col[k]
            dynasm!(asm; imul rcx, r10, stride); // rcx = r10 * stride (word index)
            dynasm!(asm; mov [r8 + rcx*4], edx); // write hash_tag
            for col in 0..arity {
                let field_off = ((1 + col) as i32) * 4;
                dynasm!(asm
                    ; mov eax, [rbp + head_col_slot(var_count, max_head_arity, col)]
                    ; mov [r8 + rcx*4 + field_off], eax
                );
            }
            // Increment tuple_set.len (JitRelData+48 = JitRelData.tuple_set.len)
            dynasm!(asm
                ; mov rax, [rdi + 48]
                ; inc rax
                ; mov [rdi + 48], rax
            );

            // 6d. Load-factor check: if (new_len)*10 > (mask+1)*7 → call jit_tuple_set_grow
            //   new_len = tuple_set.len (just incremented), mask = r9
            //   (mask+1) is a power of two → cap_in_slots
            //   condition: len*10 > cap*7  →  len*10 > (mask+1)*7
            {
                let no_ts_grow = asm.new_dynamic_label();
                dynasm!(asm
                    ; mov rax, [rdi + 48]         // tuple_set.len (JitRelData+48)
                    ; imul rax, rax, 10i8
                    ; lea rcx, [r9 + 1]           // cap = mask + 1
                    ; imul rcx, rcx, 7i8
                    ; cmp rax, rcx
                    ; jle =>no_ts_grow
                    // call jit_tuple_set_grow(ts: *mut JitTupleSet, arity: u32)
                    // ts = rdi + 32, arity = compile-time constant
                    ; push r10
                    ; push rdx
                    ; lea rdi, [rdi + 32]          // rdi = &JitRelData.tuple_set
                    ; mov esi, arity as i32
                    ; mov rax, QWORD jit_tuple_set_grow_addr as _
                    ; call rax
                    ; pop rdx
                    ; pop r10
                    ; =>no_ts_grow
                );
                // Note: after jit_tuple_set_grow, r8/r9 are stale, but we don't need them
                // again (insert is already done; the grow only rehashes existing entries).
            }

            dynasm!(asm; =>after_emit);
            continue;
        }

        if arity == 0 {
            // Zero-arity: no dedup table in JIT; fall back to packed_try_insert.
            load_rule_ctx!(asm, rule_i);
            dynasm!(asm
                ; mov rax, [rax + 16i8]
                ; mov r8, [rax + hoff]
            );
            dynasm!(asm; mov rdi, r8; xor rsi, rsi; xor edx, edx);
            call_abs!(asm, pti);
            dynasm!(asm; =>after_emit);
            continue;
        }

        // Load JitDedupHandle for this head:
        //   rule_ctx->head_dedup_handles[hi] → *mut JitDedupHandle
        //   JitDedupHandle: entries @ 0, cap @ 8
        load_rule_ctx!(asm, rule_i);
        dynasm!(asm
            ; mov rax, [rax + 32i8]      // head_dedup_handles ptr
            ; mov r10, [rax + hoff]      // *mut JitDedupHandle
            ; mov r11, [r10]             // r11 = entries (*mut u32)
            ; mov r10d, [r10 + 8i8]     // r10d = cap (u32)
        );

        let call_insert = asm.new_dynamic_label();

        // If cap == 0, the dedup table is uninitialized; must insert via Rust.
        dynasm!(asm; test r10d, r10d; jz =>call_insert);

        // Compute hash (same as jit_dedup_hash / tuple_hash): h = 0x9e3779b9; for each word: h = h*KNUTH + word
        dynasm!(asm; mov eax, 0x9e3779b9u32 as i32);
        for col in 0..arity {
            dynasm!(asm
                ; imul eax, eax, 0x9e3779b9u32 as i32
                ; add eax, [rbp + head_col_slot(var_count, max_head_arity, col)]
            );
        }
        // Remap hash 0 → 1 (avoid sentinel JITDEDUP_EMPTY = 0)
        dynasm!(asm; test eax, eax; jnz >hash_nonzero_d; mov eax, 1; hash_nonzero_d:);

        // probe: mask = cap - 1 (in rcx), slot = hash & mask (in rdx)
        dynasm!(asm
            ; lea rcx, [r10 - 1]
            ; mov edx, eax
            ; and rdx, rcx
        );

        let stride_d = ((arity + 1) * 4) as i32;
        let probe_lp = asm.new_dynamic_label();
        let probe_nx = asm.new_dynamic_label();

        dynasm!(asm; =>probe_lp);
        dynasm!(asm
            ; imul rsi, rdx, stride_d
            ; add rsi, r11              // rsi = &slot[0]
            ; mov edi, [rsi]            // edi = slot hash
            ; test edi, edi
            ; jz =>call_insert          // empty slot (JITDEDUP_EMPTY=0) → new tuple
            ; cmp edi, eax
            ; jne =>probe_nx            // hash mismatch → next slot
        );
        // Hash match: compare tuple words
        for col in 0..arity {
            dynasm!(asm
                ; mov edi, [rsi + ((1+col)*4) as i32]
                ; mov r8d, [rbp + head_col_slot(var_count, max_head_arity, col)]
                ; cmp edi, r8d
                ; jne =>probe_nx
            );
        }
        // All words match → duplicate, skip
        dynasm!(asm; jmp =>after_emit);

        dynasm!(asm; =>probe_nx);
        dynasm!(asm; inc rdx; and rdx, rcx; jmp =>probe_lp);

        // ── call_insert: new tuple found; delegate to packed_try_insert ──
        // This handles dedup table growth (maybe_grow) and storage insertion
        // correctly. The inline probe above handled the fast duplicate-skip path;
        // new tuples always go through Rust so count stays accurate and the table
        // never fills to 100% occupancy.
        dynasm!(asm; =>call_insert);
        load_rule_ctx!(asm, rule_i);
        dynasm!(asm
            ; mov rax, [rax + 16i8]
            ; mov rdi, [rax + hoff]
            ; lea rsi, [rbp + t0_off]
            ; mov edx, arity as i32
        );
        call_abs!(asm, pti);

        dynasm!(asm; =>after_emit);
    }
    Ok(())
}
