#![allow(unsafe_code)]
#![allow(unused_parens)]
//! x19 holds the invocation, x20 the packed bindings. x21..x24 hold a scan
//! across helper calls. Nested scans spill these registers to aligned slots.
//! x25 is the output cursor and x26 is the start of the batch in bindings.
use super::*;
use crate::eval::compiled::{CBinOp, CClauseArg, CCondition, CExpr, CUnOp};
use dynasmrt::{
    DynamicLabel, DynasmApi, DynasmLabelApi, ExecutableBuffer, aarch64::Assembler, dynasm,
};

pub(in crate::eval::jit) struct Code {
    buffer: ExecutableBuffer,
}

impl Code {
    pub(super) fn code_len(&self) -> usize {
        self.buffer.len()
    }

    pub(super) fn buffer_capacity(&self) -> usize {
        self.buffer.size()
    }

    pub(super) fn pass(&self, frame: &mut Frame<'_>, recent: bool) {
        // SAFETY: Only a segmented buffer reaches this entry. It accepts
        // an exclusive invocation in x0 and a phase selector in w1.
        let entry: unsafe extern "C" fn(&mut Frame<'_>, u32) =
            unsafe { std::mem::transmute(self.buffer.ptr(dynasmrt::AssemblyOffset(0))) };
        // SAFETY: Both the executable and invocation stay live and aligned
        // until all staged rows have been flushed and the call returns.
        unsafe { entry(frame, u32::from(recent)) };
    }

    pub(super) fn run(&self, frame: &mut Frame<'_>) {
        // SAFETY: the buffer owns a finalized AAPCS64 function at offset zero.
        // The caller keeps all scan data and bindings alive until the function returns.
        let entry: unsafe extern "C" fn(&mut Frame<'_>) =
            unsafe { std::mem::transmute(self.buffer.ptr(dynasmrt::AssemblyOffset(0))) };
        // SAFETY: The exclusive frame and aligned scratch slots stay live through the synchronous AAPCS64 call.
        unsafe { entry(frame) };
    }
}

pub(super) fn compile(
    rules: &[plan::Rule],
    vars: usize,
    relations: &FxHashMap<&str, &[PackedType]>,
    recursive: &[plan::RecursiveInputs],
    segment: Option<segments::Base>,
) -> Result<Code, String> {
    let mut asm = Assembler::new().map_err(|e| e.to_string())?;
    dynasm!(asm
        ; .arch aarch64
        ; stp x29, x30, [sp, #-80]!
        ; mov x29, sp
        ; stp x19, x20, [sp, #16]
        ; stp x21, x22, [sp, #32]
        ; stp x23, x24, [sp, #48]
        ; stp x25, x26, [sp, #64]
        ; mov x19, x0
    );
    if segment.is_some() {
        // Preserve the phase across the bindings callback.
        dynasm!(asm; .arch aarch64; mov w21, w1);
    }
    call(&mut asm, bindings as *const ());
    dynasm!(asm
        ; .arch aarch64
        ; mov x20, x0
        ; movz w9, #(vars as u32 * 4)
        ; add x26, x20, x9
        ; mov x25, x26
    );
    let base = segment.unwrap_or_default();
    let recent_loop = asm.new_dynamic_label();
    let exit = asm.new_dynamic_label();
    if segment.is_some() {
        dynasm!(asm; .arch aarch64; cbnz w21, =>recent_loop);
    }
    for recent in [false, true] {
        if recent {
            dynasm!(asm; .arch aarch64; =>recent_loop);
        }
        let mut head_base = base.head;
        for (index, rule) in rules.iter().enumerate() {
            if head_base + rule.heads.len() > u16::MAX as usize {
                return Err("too many output heads".into());
            }
            let mut emitter = Emitter {
                asm: &mut asm,
                rule,
                index: (base.rule + index) as u32,
                head_base,
                relations,
            };
            if recent {
                for (level, &writes) in recursive[index].iter().enumerate() {
                    if writes {
                        emitter.variant(Some(level))?;
                    }
                }
            } else {
                emitter.variant(None)?;
            }
            head_base += rule.heads.len();
            if asm.offset().0 > 512 * 1024 {
                return Err("stratum code exceeds branch budget".into());
            }
        }
        dynasm!(asm; .arch aarch64; sub x1, x25, x26; lsr x1, x1, #2; mov x25, x26);
        if segment.is_some() {
            call(&mut asm, flush as *const ());
            dynasm!(asm; .arch aarch64; b =>exit);
        } else {
            call(&mut asm, advance as *const ());
            if recent {
                dynasm!(asm; .arch aarch64; cbnz w0, =>recent_loop);
            } else {
                dynasm!(asm; .arch aarch64; cbz w0, =>exit);
            }
        }
    }
    dynasm!(asm
        ; .arch aarch64
        ; =>exit
        ; ldp x19, x20, [sp, #16]
        ; ldp x21, x22, [sp, #32]
        ; ldp x25, x26, [sp, #64]
        ; ldp x23, x24, [sp, #48]
        ; ldp x29, x30, [sp], #80
        ; ret
    );
    if asm.offset().0 > 512 * 1024 {
        return Err("stratum code exceeds branch budget".into());
    }
    let buffer = asm
        .finalize()
        .map_err(|_| "AArch64 relocation failed".to_string())?;
    Ok(Code { buffer })
}

fn call(asm: &mut Assembler, address: *const ()) {
    let addr = address as usize;
    dynasm!(asm
        ; .arch aarch64
        ; mov x0, x19
        ; movz x16, #(addr as u32 & 0xffff)
        ; movk x16, #((addr >> 16) as u32 & 0xffff), lsl #16
        ; movk x16, #((addr >> 32) as u32 & 0xffff), lsl #32
        ; movk x16, #((addr >> 48) as u32), lsl #48
        ; blr x16
    );
}

struct Emitter<'a> {
    asm: &'a mut Assembler,
    rule: &'a plan::Rule,
    index: u32,
    head_base: usize,
    relations: &'a FxHashMap<&'a str, &'a [PackedType]>,
}

impl Emitter<'_> {
    fn args(&mut self, position: usize) {
        dynasm!(self.asm
            ; .arch aarch64
            ; movz w1, #self.index
            ; movz w2, #(position as u32)
        );
    }

    fn variant(&mut self, recent: Option<usize>) -> Result<(), String> {
        if self.index > 65535
            || self.rule.heads.len() > 65535
            || self.rule.negations.len() > 65535
            || self.rule.aggregates.len() > 65535
        {
            return Err("too many rule operands".into());
        }
        let exit = self.asm.new_dynamic_label();
        self.level(0, recent, exit)?;
        dynasm!(self.asm; .arch aarch64; =>exit);
        Ok(())
    }

    fn level(
        &mut self,
        level: usize,
        recent: Option<usize>,
        skip: DynamicLabel,
    ) -> Result<(), String> {
        let Some(clause) = self.rule.clauses.get(level) else {
            return self.finish(skip);
        };
        if let Some(merge) = plan::merge(&self.rule.clauses, level)
            && recent != Some(level)
            && recent != Some(level + 1)
        {
            return self.intersect(level, recent, &merge);
        }
        let arity = clause.args.len();
        if arity > 4095 {
            return Err("clause arity exceeds addressable range".into());
        }
        let next = self.asm.new_dynamic_label();
        let end = self.asm.new_dynamic_label();
        let row = self.asm.new_dynamic_label();
        let asm = &mut *self.asm;
        dynasm!(asm
            ; .arch aarch64
            ; stp x21, x22, [sp, #-32]!
            ; stp x23, x24, [sp, #16]
        );
        if let Some(&col) = clause.bound_cols.first() {
            self.argument(&clause.args[col], end)?;
            dynasm!(self.asm; .arch aarch64; mov w4, w9);
        }
        self.args(level);
        dynasm!(self.asm; .arch aarch64; movz w3, #u32::from(recent == Some(level)));
        call(self.asm, open as *const ());
        dynasm!(self.asm
            ; .arch aarch64
            ; ldr x21, [x0]
            ; ldr x22, [x0, #8]
            ; ldr x23, [x0, #16]
            ; mov x24, xzr
            ; =>next
            ; cmp x24, x23
            ; b.hs =>end
            ; mov x10, x24
            ; add x24, x24, #1
            ; cbz x22, =>row
            ; ldr x10, [x22, x10, lsl #3]
            ; =>row
            ; movz x11, #((arity * 4) as u32)
            ; madd x12, x10, x11, x21
        );
        for (col, id) in &clause.fresh_cols {
            dynasm!(self.asm; .arch aarch64; ldr w9, [x12, #(*col as u32 * 4)]);
            self.store(*id);
        }
        for &col in &clause.bound_cols {
            if Some(&col) == clause.bound_cols.first() {
                continue;
            }
            let invalid = self.asm.new_dynamic_label();
            let checked = self.asm.new_dynamic_label();
            dynasm!(self.asm; .arch aarch64; str x12, [sp, #-16]!);
            self.argument(&clause.args[col], invalid)?;
            dynasm!(self.asm
                ; .arch aarch64
                ; ldr x12, [sp], #16
                ; ldr w10, [x12, #(col as u32 * 4)]
                ; cmp w9, w10
                ; b.ne =>next
                ; b =>checked
                ; =>invalid
                ; add sp, sp, #16
                ; b =>next
                ; =>checked
            );
        }
        for condition in &clause.conditions {
            let CCondition::If(expr) = condition else {
                return Err("unsupported condition".into());
            };
            self.guard(expr, next)?;
        }
        self.level(level + 1, recent, next)?;
        dynasm!(self.asm
            ; .arch aarch64
            ; b =>next
            ; =>end
            ; ldp x23, x24, [sp, #16]
            ; ldp x21, x22, [sp], #32
        );
        Ok(())
    }

    fn intersect(
        &mut self,
        level: usize,
        recent: Option<usize>,
        merge: &plan::Merge,
    ) -> Result<(), String> {
        let next = self.asm.new_dynamic_label();
        let end = self.asm.new_dynamic_label();
        let first = self.asm.new_dynamic_label();
        let second = self.asm.new_dynamic_label();
        dynasm!(self.asm
            ; .arch aarch64
            ; stp x21, x22, [sp, #-32]!
            ; stp x23, x24, [sp, #16]
        );
        self.argument(&self.rule.clauses[level].args[merge.scan_primary_col], end)?;
        self.args(level);
        dynasm!(self.asm; .arch aarch64; mov w4, w9; movz w3, #(merge.scan_primary_col as u32));
        call(self.asm, sorted_group as *const ());
        dynasm!(self.asm; .arch aarch64; ldr x21, [x0]; ldr x22, [x0, #16]; add x22, x21, x22, lsl #2);
        self.load(merge.exist_key_var);
        self.args(level + 1);
        dynasm!(self.asm; .arch aarch64; mov w4, w9; movz w3, #(merge.exist_primary_col as u32));
        call(self.asm, sorted_group as *const ());
        dynasm!(self.asm
            ; .arch aarch64
            ; ldr x23, [x0]
            ; ldr x24, [x0, #16]
            ; add x24, x23, x24, lsl #2
            ; =>next
            ; cmp x21, x22
            ; b.hs =>end
            ; cmp x23, x24
            ; b.hs =>end
            ; ldr w9, [x21]
            ; ldr w10, [x23]
            ; cmp w9, w10
            ; b.lo =>first
            ; b.hi =>second
            ; add x21, x21, #4
            ; add x23, x23, #4
        );
        self.store(merge.fresh_var);
        self.level(level + 2, recent, next)?;
        dynasm!(self.asm
            ; .arch aarch64
            ; b =>next
            ; =>first
            ; add x21, x21, #4
            ; b =>next
            ; =>second
            ; add x23, x23, #4
            ; b =>next
            ; =>end
            ; ldp x23, x24, [sp, #16]
            ; ldp x21, x22, [sp], #32
        );
        Ok(())
    }

    fn finish(&mut self, skip: DynamicLabel) -> Result<(), String> {
        for i in 0..self.rule.aggregates.len() {
            self.args(i);
            call(self.asm, aggregate as *const ());
            dynasm!(self.asm; .arch aarch64; cbz w0, =>skip);
        }
        for expr in &self.rule.conditions {
            self.guard(expr, skip)?;
        }
        for i in 0..self.rule.negations.len() {
            self.args(i);
            call(self.asm, negate as *const ());
            dynasm!(self.asm; .arch aarch64; cbz w0, =>skip);
        }
        for (i, head) in self.rule.heads.iter().enumerate() {
            let next = self.asm.new_dynamic_label();
            for (col, expr) in head.args.iter().enumerate() {
                self.expr(expr, next)?;
                dynasm!(self.asm; .arch aarch64; str w9, [x25, #((col as u32 + 1) * 4)]);
            }
            // Publish the record only after every expression succeeds. A
            // failed expression leaves the cursor ready to overwrite it.
            dynasm!(self.asm
                ; .arch aarch64
                ; movz w9, #((self.head_base + i) as u32)
                ; str w9, [x25]
                ; add x25, x25, #((head.args.len() as u32 + 1) * 4)
                ; sub x1, x25, x26
                ; cmp x1, #((BATCH_WORDS - MAX_RECORD_WORDS) as u32 * 4)
                ; b.ls =>next
                ; lsr x1, x1, #2
            );
            call(self.asm, flush as *const ());
            dynasm!(self.asm; .arch aarch64; mov x25, x26; =>next);
        }
        Ok(())
    }

    fn guard(&mut self, expr: &CExpr, skip: DynamicLabel) -> Result<(), String> {
        self.expr(expr, skip)?;
        dynasm!(self.asm; .arch aarch64; cbz w9, =>skip);
        Ok(())
    }

    fn argument(&mut self, arg: &CClauseArg, skip: DynamicLabel) -> Result<(), String> {
        match arg {
            CClauseArg::Var(id) => self.load(*id),
            CClauseArg::Expr(expr) => self.expr(expr, skip)?,
        }
        Ok(())
    }

    fn load(&mut self, id: u32) {
        dynasm!(self.asm; .arch aarch64; movz w11, #id; ldr w9, [x20, x11, lsl #2]);
    }

    fn store(&mut self, id: u32) {
        dynasm!(self.asm; .arch aarch64; movz w11, #id; str w9, [x20, x11, lsl #2]);
    }

    fn literal(&mut self, value: &crate::eval::value::Value) -> Result<(), String> {
        let raw = plan::literal_i32_imm(value).ok_or("unsupported literal")? as u32;
        dynasm!(self.asm; .arch aarch64; movz w9, #(raw & 65535); movk w9, #(raw >> 16), lsl #16);
        Ok(())
    }

    fn expr(&mut self, expr: &CExpr, skip: DynamicLabel) -> Result<(), String> {
        use CExpr::*;
        let (op, left, right) = match expr {
            Var(id) | DerefVar(id) => {
                self.load(*id);
                return Ok(());
            }
            Literal(value) => return self.literal(value),
            Unary(op, inner) => {
                self.expr(inner, skip)?;
                match op {
                    CUnOp::Neg => dynasm!(self.asm; .arch aarch64; neg w9, w9),
                    CUnOp::Not => dynasm!(self.asm; .arch aarch64; eor w9, w9, #1),
                    CUnOp::Deref => {}
                }
                return Ok(());
            }
            VarBinVar(op, a, b) => (*op, Var(*a), Var(*b)),
            VarBinLit(op, a, b) => (*op, Var(*a), Literal(b.clone())),
            LitBinVar(op, a, b) => (*op, Literal(a.clone()), Var(*b)),
            Binary(op, a, b) => (*op, *a.clone(), *b.clone()),
            _ => return Err("unsupported packed expression".into()),
        };
        self.expr(&left, skip)?;
        let done = self.asm.new_dynamic_label();
        if matches!(op, CBinOp::And | CBinOp::Or) {
            if matches!(op, CBinOp::And) {
                dynasm!(self.asm; .arch aarch64; cbz w9, =>done);
            } else {
                dynasm!(self.asm; .arch aarch64; cbnz w9, =>done);
            }
            self.expr(&right, skip)?;
            dynasm!(self.asm; .arch aarch64; =>done);
            return Ok(());
        }
        dynasm!(self.asm; .arch aarch64; str x9, [sp, #-16]!);
        let invalid = self.asm.new_dynamic_label();
        self.expr(&right, invalid)?;
        dynasm!(self.asm; .arch aarch64; mov w10, w9; ldr x9, [sp], #16);
        self.binary(op, &left, &right, skip);
        dynasm!(self.asm
            ; .arch aarch64
            ; b =>done
            ; =>invalid
            ; add sp, sp, #16
            ; b =>skip
            ; =>done
        );
        Ok(())
    }

    fn binary(&mut self, op: CBinOp, left: &CExpr, right: &CExpr, skip: DynamicLabel) {
        use CBinOp::*;
        let asm = &mut *self.asm;
        match op {
            Add => dynasm!(asm; .arch aarch64; add w9, w9, w10),
            Sub => dynasm!(asm; .arch aarch64; sub w9, w9, w10),
            Mul => dynasm!(asm; .arch aarch64; mul w9, w9, w10),
            BitAnd | And => dynasm!(asm; .arch aarch64; and w9, w9, w10),
            BitOr | Or => dynasm!(asm; .arch aarch64; orr w9, w9, w10),
            BitXor => dynasm!(asm; .arch aarch64; eor w9, w9, w10),
            Shl | Shr => {
                dynasm!(asm; .arch aarch64; cmp w10, #32; b.hs =>skip);
                if matches!(op, Shl) {
                    dynasm!(asm; .arch aarch64; lsl w9, w9, w10);
                } else {
                    dynasm!(asm; .arch aarch64; asr w9, w9, w10);
                }
            }
            Div | Rem => {
                let valid = asm.new_dynamic_label();
                dynasm!(asm
                    ; .arch aarch64
                    ; cbz w10, =>skip
                    ; cmn w10, #1
                    ; b.ne =>valid
                    ; movz w11, #32768, lsl #16
                    ; cmp w9, w11
                    ; b.eq =>skip
                    ; =>valid
                    ; sdiv w11, w9, w10
                );
                if matches!(op, Div) {
                    dynasm!(asm; .arch aarch64; mov w9, w11);
                } else {
                    dynasm!(asm; .arch aarch64; msub w9, w11, w10, w9);
                }
            }
            _ => {
                let variable = [left, right].into_iter().find_map(|expr| match expr {
                    CExpr::Var(id) | CExpr::DerefVar(id) => Some(*id),
                    _ => None,
                });
                let ty = variable.and_then(|id| {
                    self.rule.clauses.iter().find_map(|clause| {
                        let (col, _) = clause.fresh_cols.iter().find(|(_, var)| *var == id)?;
                        Some(&self.relations[clause.relation.as_str()][*col])
                    })
                });
                if matches!(op, Lt | Le | Gt | Ge) && matches!(ty, Some(PackedType::Interned(_))) {
                    dynasm!(asm; .arch aarch64; mov w3, w9; mov w4, w10; movz w1, #self.index; movz w2, #variable.unwrap());
                    call(asm, compare as *const ());
                    dynasm!(asm; .arch aarch64; cmp w0, #0);
                } else {
                    dynasm!(asm; .arch aarch64; cmp w9, w10);
                }
                let unsigned = matches!(ty, Some(PackedType::U32));
                match op {
                    Eq => dynasm!(asm; .arch aarch64; cset w9, eq),
                    Ne => dynasm!(asm; .arch aarch64; cset w9, ne),
                    Lt if unsigned => dynasm!(asm; .arch aarch64; cset w9, lo),
                    Le if unsigned => dynasm!(asm; .arch aarch64; cset w9, ls),
                    Gt if unsigned => dynasm!(asm; .arch aarch64; cset w9, hi),
                    Ge if unsigned => dynasm!(asm; .arch aarch64; cset w9, hs),
                    Lt => dynasm!(asm; .arch aarch64; cset w9, lt),
                    Le => dynasm!(asm; .arch aarch64; cset w9, le),
                    Gt => dynasm!(asm; .arch aarch64; cset w9, gt),
                    Ge => dynasm!(asm; .arch aarch64; cset w9, ge),
                    _ => unreachable!(),
                }
            }
        }
    }
}
