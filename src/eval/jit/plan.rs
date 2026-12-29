#![forbid(unsafe_code)]
use crate::eval::compiled::*;
use crate::eval::value::Value;

/// Verify bindings before any code emission. In particular, an unbound
/// wildcard in a negated clause cannot be passed as a complete tuple.
fn eligible(rule: &CRule) -> Result<(), &'static str> {
    let mut defined = rustc_hash::FxHashSet::default();
    let mut clauses = 0;
    let mut aggregate = false;
    let mut has_count = false;
    for item in &rule.body {
        match item {
            CBodyItem::Clause(clause) => {
                clauses += 1;
                if clauses > MAX_CLAUSES {
                    return Err("more than 4 clause body items");
                }
                for arg in &clause.args {
                    if let CClauseArg::Expr(expr) = arg {
                        check_expr(expr, &defined)?;
                    }
                }
                defined.extend(clause.fresh_cols.iter().map(|(_, id)| *id));
                for cond in &clause.conditions {
                    let CCondition::If(expr) = cond else {
                        return Err("unsupported clause condition");
                    };
                    check_expr(expr, &defined)?;
                }
            }
            CBodyItem::Condition(CCondition::If(expr)) => check_expr(expr, &defined)?,
            CBodyItem::Aggregation(a) if a.aggregator_name == "not" => {
                if a.args.len() > 8 {
                    return Err("not-clause arity exceeds 8");
                }
                if !a
                    .args
                    .iter()
                    .all(|arg| matches!(arg, CAggArg::Var(id) if defined.contains(id)))
                {
                    return Err("negation requires fully bound variables");
                }
            }
            CBodyItem::Aggregation(a) => {
                if a.typed {
                    return Err("typed aggregation requires interpreter");
                }
                if clauses != 0
                    || a.result_vars.len() != 1
                    || !matches!(a.aggregator_name.as_str(), "count" | "sum" | "min" | "max")
                {
                    return Err("unsupported aggregation");
                }
                let mut seen = rustc_hash::FxHashSet::default();
                if !a.args.iter().all(|arg| matches!(arg, CAggArg::Var(id) if !defined.contains(id) && seen.insert(*id))) {
                    return Err("aggregation requires independent columns");
                }
                if a.aggregator_name != "count"
                    && (a.bound_vars.len() != 1 || !seen.contains(&a.bound_vars[0]))
                {
                    return Err("aggregation requires a single bound column");
                }
                has_count |= a.aggregator_name == "count";
                defined.insert(a.result_vars[0]);
                aggregate = true;
            }
            _ => return Err("unsupported rule body"),
        }
    }
    if clauses == 0 && !aggregate {
        return Err("no clause body items and no supported aggregation");
    }
    if clauses != 0 && aggregate {
        return Err("mixed aggregation and scan");
    }
    // count() returns i64 until head conversion. A raw 32-bit comparison
    // or arithmetic operation would lose the interpreter's type semantics.
    if has_count
        && (rule.body.len() != 1
            || rule
                .heads
                .iter()
                .flat_map(|head| &head.args)
                .any(|arg| !matches!(arg, CExpr::Var(_) | CExpr::DerefVar(_))))
    {
        return Err("count requires direct projection to a packed head");
    }
    for head in &rule.heads {
        for expr in &head.args {
            check_expr(expr, &defined)?;
        }
    }
    Ok(())
}

fn check_expr(expr: &CExpr, defined: &rustc_hash::FxHashSet<u32>) -> Result<(), &'static str> {
    if !cexpr_vars_defined(expr, defined) {
        return Err("unbound expression variable");
    }
    if !is_supported_packed_expr(expr) {
        return Err("unsupported packed expression");
    }
    Ok(())
}

fn is_ordering_binop(op: CBinOp) -> bool {
    matches!(op, CBinOp::Lt | CBinOp::Le | CBinOp::Gt | CBinOp::Ge)
}

/// Check whether a CExpr can be compiled by the packed JIT condition emitter.
///
/// Literal types accepted: `I32`, `Bool`, `U32` (raw-value immediate), and
/// `Interned` (raw intern-ID immediate — sound for Eq/Ne since equal IDs mean
/// equal values, but NOT sound for ordering since intern IDs reflect insertion
/// order, not semantic order). Ordering against an interned literal is
/// therefore rejected here rather than routed through a (currently unwired)
/// literal-operand `jit_cmp_interned` path — see `asm_codegen::check_literal_binop`.
fn is_supported_packed_expr(expr: &CExpr) -> bool {
    match expr {
        CExpr::Bytecode(program) => decode(program).is_some_and(|e| is_supported_packed_expr(&e)),
        CExpr::Var(_) | CExpr::DerefVar(_) => true,
        CExpr::Literal(v) => literal_i32_imm(v).is_some(),
        CExpr::VarBinVar(op, _, _) => is_supported_packed_binop(*op),
        CExpr::VarBinLit(op, _, lit) | CExpr::LitBinVar(op, lit, _) => {
            is_supported_packed_binop(*op)
                && literal_i32_imm(lit).is_some()
                && !(is_ordering_binop(*op)
                    && matches!(lit, crate::eval::value::Value::Interned(..)))
        }
        CExpr::Binary(op, a, b) => {
            is_supported_packed_binop(*op)
                && is_supported_packed_expr(a)
                && is_supported_packed_expr(b)
                && !(is_ordering_binop(*op) && (is_interned_literal(a) || is_interned_literal(b)))
        }
        CExpr::Unary(op, inner) => {
            matches!(op, CUnOp::Not | CUnOp::Neg | CUnOp::Deref) && is_supported_packed_expr(inner)
        }
        _ => false,
    }
}

fn is_supported_packed_binop(op: CBinOp) -> bool {
    matches!(
        op,
        CBinOp::Eq
            | CBinOp::Ne
            | CBinOp::Lt
            | CBinOp::Le
            | CBinOp::Gt
            | CBinOp::Ge
            | CBinOp::Add
            | CBinOp::Sub
            | CBinOp::Mul
            | CBinOp::Div
            | CBinOp::Rem
            | CBinOp::BitAnd
            | CBinOp::BitOr
            | CBinOp::BitXor
            | CBinOp::Shl
            | CBinOp::Shr
            | CBinOp::And
            | CBinOp::Or
    )
}
pub(crate) fn literal_i32_imm(v: &Value) -> Option<i32> {
    match v {
        Value::I32(n) => Some(*n),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        Value::U32(n) => Some(*n as i32),
        Value::Interned(_, id) => Some(*id as i32),
        _ => None,
    }
}

/// Is this expression a bare interned-literal leaf? Used to reject ordering
/// comparisons against an interned literal (raw ID compare is unsound for
/// Lt/Le/Gt/Ge — intern IDs reflect insertion order, not semantic order).
pub(crate) fn is_interned_literal(e: &CExpr) -> bool {
    matches!(e, CExpr::Literal(Value::Interned(..)))
}

pub(super) const MAX_CLAUSES: usize = 4;
pub(super) type RecursiveInputs = [bool; MAX_CLAUSES];

/// Classify every positive input once on a cache miss. The write set spans
/// all heads in the SCC, including heads of other rules. Validation bounds
/// each rule to MAX_CLAUSES before either emitter is called.
pub(super) fn recursive_inputs(rules: &[Rule]) -> Vec<RecursiveInputs> {
    let single = match rules {
        [rule] if rule.heads.len() == 1 => Some(rule.heads[0].relation.as_str()),
        _ => None,
    };
    let mut writes = rustc_hash::FxHashSet::default();
    if single.is_none() {
        writes.extend(
            rules
                .iter()
                .flat_map(|r| &r.heads)
                .map(|h| h.relation.as_str()),
        );
    }
    rules
        .iter()
        .map(|rule| {
            let mut flags = [false; MAX_CLAUSES];
            for (flag, clause) in flags.iter_mut().zip(&rule.clauses) {
                *flag = match single {
                    Some(name) => name == clause.relation,
                    None => writes.contains(clause.relation.as_str()),
                };
            }
            flags
        })
        .collect()
}

pub(super) struct Rule {
    pub clauses: Vec<CClause>,
    pub heads: Vec<CHeadClause>,
    pub conditions: Vec<CExpr>,
    pub negations: Vec<CAggregation>,
    pub aggregates: Vec<CAggregation>,
}
#[cfg(target_arch = "x86_64")]
impl Rule {
    pub fn as_ref(&self) -> super::asm_codegen::AsmRuleRef<'_> {
        (
            &self.clauses,
            &self.heads,
            &self.conditions,
            &self.negations,
            &self.aggregates,
        )
    }
}
fn lower(expr: &mut CExpr) {
    if let CExpr::Bytecode(program) = expr
        && let Some(tree) = decode(program)
    {
        *expr = tree;
    }
}

fn decode(program: &crate::eval::bytecode::BytecodeProgram) -> Option<CExpr> {
    use crate::eval::bytecode::Op;
    let mut stack = Vec::new();
    if program.ops.len() > 128 {
        return None;
    }
    // Jump targets are absolute. Accept only the structured branch pairs
    // generated by bytecode::emit_short_circuit, including nested pairs.
    let mut branches = Vec::new();
    let mut pc = 0;
    while let Some(op) = program.ops.get(pc) {
        pc += 1;
        let expr = match *op {
            Op::JumpIfFalse(target) | Op::JumpIfTrue(target) => {
                let target = usize::from(target);
                let on_true = matches!(op, Op::JumpIfTrue(_));
                if target <= pc || program.ops.get(target) != Some(&Op::PushBool(on_true)) {
                    return None;
                }
                branches.push((target, on_true, stack.len()));
                continue;
            }
            Op::Jump(end) => {
                let (target, on_true, depth) = branches.pop()?;
                if pc != target || usize::from(end) != target + 1 || stack.len() != depth + 1 {
                    return None;
                }
                pc += 1; // consume the constant on the short-circuit path
                let right = stack.pop()?;
                let left = stack.pop()?;
                let op = if on_true { CBinOp::Or } else { CBinOp::And };
                CExpr::Binary(op, Box::new(left), Box::new(right))
            }
            Op::LoadConst(index) => CExpr::Literal(program.constants.get(index as usize)?.clone()),
            Op::LoadVar(id) => CExpr::Var(id),
            Op::Binary(op) => {
                let right = stack.pop()?;
                let left = stack.pop()?;
                CExpr::Binary(op, Box::new(left), Box::new(right))
            }
            Op::Unary(op) => CExpr::Unary(op, Box::new(stack.pop()?)),
            Op::PushBool(_) => return None,
        };
        stack.push(expr);
    }
    if !branches.is_empty() {
        return None;
    }
    if stack.len() != 1 {
        return None;
    }
    stack.pop()
}

pub(super) fn group(rules: &[&CRule]) -> Vec<Rule> {
    rules
        .iter()
        .map(|rule| {
            let mut group = Rule {
                clauses: Vec::new(),
                heads: rule.heads.clone(),
                conditions: Vec::new(),
                negations: Vec::new(),
                aggregates: Vec::new(),
            };
            for item in &rule.body {
                match item {
                    CBodyItem::Clause(c) => {
                        let mut clause = c.clone();
                        for arg in &mut clause.args {
                            if let CClauseArg::Expr(expr) = arg {
                                lower(expr);
                            }
                        }
                        for cond in &mut clause.conditions {
                            if let CCondition::If(expr) = cond {
                                lower(expr);
                            }
                        }
                        group.clauses.push(clause);
                    }
                    CBodyItem::Condition(CCondition::If(expr)) => {
                        let mut expr = expr.clone();
                        lower(&mut expr);
                        group.conditions.push(expr);
                    }
                    CBodyItem::Aggregation(a) if a.aggregator_name == "not" => {
                        group.negations.push(a.clone())
                    }
                    CBodyItem::Aggregation(a) => group.aggregates.push(a.clone()),
                    _ => {}
                }
            }
            for head in &mut group.heads {
                for arg in &mut head.args {
                    lower(arg);
                }
            }
            group
        })
        .collect()
}

/// A typed, equality-checked key. Lengths delimit each variable-length sequence.
/// Unsupported rules never reach a code cache.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Signature {
    words: Vec<Word>,
    pub tables: Vec<Vec<(u32, (usize, usize))>>,
    schema: Vec<Column>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum Word {
    Name(String),
    Length(usize),
    Variable(u32),
    Constant(Value),
    Binary(CBinOp),
    Unary(CUnOp),
    Bytecode(Vec<crate::eval::bytecode::Op>),
    Clause,
    ExpressionArgument,
    Condition,
    Aggregation,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum Column {
    Signed,
    Unsigned,
    Bool,
    Interned(usize),
}

impl Column {
    fn of(ty: &crate::eval::specialized::PackedType) -> Self {
        use crate::eval::specialized::PackedType;
        match ty {
            PackedType::I32 => Self::Signed,
            PackedType::U32 => Self::Unsigned,
            PackedType::Bool => Self::Bool,
            PackedType::Interned(table) => {
                Self::Interned(std::sync::Arc::as_ptr(table) as *const () as usize)
            }
        }
    }

    fn literal(value: &Value) -> Option<Self> {
        Some(match value {
            Value::I32(_) => Self::Signed,
            Value::U32(_) => Self::Unsigned,
            Value::Bool(_) => Self::Bool,
            Value::Interned(table, _) => {
                Self::Interned(std::sync::Arc::as_ptr(table) as *const () as usize)
            }
            _ => return None,
        })
    }
}

/// Keep the packed operators type-preserving. The interpreter compares
/// typed Values, so e.g. 1u32 == 1i32 must never become a raw word compare.
fn result_type(expr: &CExpr, types: &FxHashMap<u32, Column>) -> Option<Column> {
    use CBinOp::*;
    use Column::*;
    let (op, left, right) = match expr {
        CExpr::Var(id) | CExpr::DerefVar(id) => return types.get(id).copied(),
        CExpr::Literal(value) => return Column::literal(value),
        CExpr::Bytecode(program) => return result_type(&decode(program)?, types),
        CExpr::Unary(op, inner) => {
            let ty = result_type(inner, types)?;
            return match (op, ty) {
                (CUnOp::Deref, _) | (CUnOp::Neg, Signed) | (CUnOp::Not, Bool) => Some(ty),
                _ => None,
            };
        }
        CExpr::VarBinVar(op, a, b) => (*op, *types.get(a)?, *types.get(b)?),
        CExpr::VarBinLit(op, a, b) => (*op, *types.get(a)?, Column::literal(b)?),
        CExpr::LitBinVar(op, a, b) => (*op, Column::literal(a)?, *types.get(b)?),
        CExpr::Binary(op, a, b) => (*op, result_type(a, types)?, result_type(b, types)?),
        _ => return None,
    };
    if left != right {
        return None;
    }
    match op {
        Eq | Ne | Lt | Le | Gt | Ge => Some(Bool),
        And | Or => (left == Bool).then_some(Bool),
        _ => (left == Signed).then_some(Signed),
    }
}

fn validate_types(rule: &CRule, relations: &FxHashMap<String, Relation>) -> Result<(), String> {
    let mut types = FxHashMap::default();
    let columns = |name: &str| match &relations[name] {
        Relation::Packed(rel) => rel.col_types.iter().map(Column::of),
        _ => unreachable!("relations validated before type checking"),
    };
    let mismatch = "packed expression requires typed interpreter evaluation";
    for item in &rule.body {
        match item {
            CBodyItem::Clause(c) => {
                for (arg, ty) in c.args.iter().zip(columns(&c.relation)) {
                    match arg {
                        CClauseArg::Var(id) if *types.entry(*id).or_insert(ty) == ty => {}
                        CClauseArg::Expr(expr) if result_type(expr, &types) == Some(ty) => {}
                        _ => return Err(mismatch.into()),
                    }
                }
                for cond in &c.conditions {
                    if let CCondition::If(expr) = cond
                        && result_type(expr, &types) != Some(Column::Bool)
                    {
                        return Err(mismatch.into());
                    }
                }
            }
            CBodyItem::Aggregation(agg) if agg.aggregator_name == "not" => {
                for (arg, ty) in agg.args.iter().zip(columns(&agg.relation)) {
                    if !matches!(arg, CAggArg::Var(id) if types.get(id) == Some(&ty)) {
                        return Err(mismatch.into());
                    }
                }
            }
            CBodyItem::Aggregation(agg) => {
                types.insert(agg.result_vars[0], Column::Signed);
            }
            CBodyItem::Condition(CCondition::If(expr))
                if result_type(expr, &types) != Some(Column::Bool) =>
            {
                return Err(mismatch.into());
            }
            _ => {}
        }
    }
    for head in &rule.heads {
        for (arg, ty) in head.args.iter().zip(columns(&head.relation)) {
            if result_type(arg, &types) != Some(ty) {
                return Err(mismatch.into());
            }
        }
    }
    Ok(())
}

impl Signature {
    pub fn new(rules: &[&CRule], var_count: usize) -> Self {
        let mut key = Self {
            words: Vec::with_capacity(1 + 12 * rules.len()),
            tables: Vec::new(),
            schema: Vec::new(),
        };
        key.words.push(Word::Length(var_count));
        for rule in rules {
            key.words.push(Word::Length(rule.heads.len()));
            for head in &rule.heads {
                key.words.push(Word::Name(head.relation.clone()));
                key.words.push(Word::Length(head.args.len()));
                for arg in &head.args {
                    key.expr(arg);
                }
            }
            key.words.push(Word::Length(rule.body.len()));
            for item in &rule.body {
                match item {
                    CBodyItem::Clause(c) => {
                        key.words.push(Word::Clause);
                        key.words.push(Word::Name(c.relation.clone()));
                        key.words.push(Word::Length(c.args.len()));
                        for arg in &c.args {
                            match arg {
                                CClauseArg::Var(id) => key.words.push(Word::Variable(*id)),
                                CClauseArg::Expr(expr) => {
                                    key.words.push(Word::ExpressionArgument);
                                    key.expr(expr);
                                }
                            }
                        }
                        key.words.push(Word::Length(c.conditions.len()));
                        for cond in &c.conditions {
                            key.condition(cond);
                        }
                    }
                    CBodyItem::Condition(cond) => key.condition(cond),
                    CBodyItem::Aggregation(a) => {
                        key.words.push(Word::Aggregation);
                        key.words.push(Word::Name(a.relation.clone()));
                        key.words.push(Word::Name(a.aggregator_name.clone()));
                        for vars in [&a.result_vars, &a.bound_vars] {
                            key.words.push(Word::Length(vars.len()));
                            key.words.extend(vars.iter().copied().map(Word::Variable));
                        }
                        key.words.push(Word::Length(a.args.len()));
                        for arg in &a.args {
                            match arg {
                                CAggArg::Var(id) => key.words.push(Word::Variable(*id)),
                                CAggArg::Expr(expr) => key.expr(expr),
                            }
                        }
                    }
                    _ => key.words.push(Word::Unsupported),
                }
            }
        }
        key
    }

    #[cfg(target_arch = "x86_64")]
    pub fn add_tables(&mut self, cmps: &[super::asm_codegen::InternCmp]) {
        // Both words of every embedded trait object must match a live table
        // supplied by the current invocation, including on shared cache hits.
        if cmps.iter().any(|cmp| !cmp.vars.is_empty()) {
            for cmp in cmps {
                let mut tables: Vec<_> = cmp.vars.iter().map(|(&id, &ptr)| (id, ptr)).collect();
                tables.sort_unstable();
                self.tables.push(tables);
            }
        }
    }

    pub fn add_schema(&mut self, rules: &[&CRule], relations: &FxHashMap<String, Relation>) {
        for rule in rules {
            let names =
                rule.heads
                    .iter()
                    .map(|head| &head.relation)
                    .chain(rule.body.iter().filter_map(|item| match item {
                        CBodyItem::Clause(c) => Some(&c.relation),
                        CBodyItem::Aggregation(a) => Some(&a.relation),
                        _ => None,
                    }));
            for name in names {
                if let Some(Relation::Packed(rel)) = relations.get(name) {
                    self.schema.extend(rel.col_types.iter().map(Column::of));
                }
            }
        }
    }

    fn condition(&mut self, condition: &CCondition) {
        self.words.push(Word::Condition);
        match condition {
            CCondition::If(expr) => self.expr(expr),
            _ => self.words.push(Word::Unsupported),
        }
    }

    fn expr(&mut self, expr: &CExpr) {
        match expr {
            CExpr::Var(id) | CExpr::DerefVar(id) => self.words.push(Word::Variable(*id)),
            CExpr::Literal(value) => self.words.push(Word::Constant(value.clone())),
            CExpr::VarBinVar(op, left, right) => self.words.extend([
                Word::Binary(*op),
                Word::Variable(*left),
                Word::Variable(*right),
            ]),
            CExpr::VarBinLit(op, left, right) => self.words.extend([
                Word::Binary(*op),
                Word::Variable(*left),
                Word::Constant(right.clone()),
            ]),
            CExpr::LitBinVar(op, left, right) => self.words.extend([
                Word::Binary(*op),
                Word::Constant(left.clone()),
                Word::Variable(*right),
            ]),
            CExpr::Binary(op, left, right) => {
                self.words.push(Word::Binary(*op));
                self.expr(left);
                self.expr(right);
            }
            CExpr::Unary(op, inner) => {
                self.words.push(Word::Unary(*op));
                self.expr(inner);
            }
            CExpr::Bytecode(program) => {
                self.words.push(Word::Bytecode(program.ops.clone()));
                self.words.push(Word::Length(program.constants.len()));
                self.words
                    .extend(program.constants.iter().cloned().map(Word::Constant));
            }
            _ => self.words.push(Word::Unsupported),
        }
    }
}

use crate::eval::relation::Relation;
use rustc_hash::FxHashMap;
pub(crate) fn validate(
    rules: &[&CRule],
    relations: &FxHashMap<String, Relation>,
) -> Result<(), String> {
    use crate::eval::compiled::CBodyItem;
    if cfg!(target_os = "windows") {
        return Err("native calling convention unavailable on Windows".into());
    }
    let check = |name: &str, arity: usize| match relations.get(name) {
        #[cfg(target_arch = "x86_64")]
        Some(Relation::Packed(_)) if arity == 0 => {
            Err("unit relations require the interpreter".into())
        }
        #[cfg(target_arch = "x86_64")]
        Some(Relation::Packed(rel))
            if rel
                .col_types
                .iter()
                .any(|ty| matches!(ty, crate::eval::specialized::PackedType::U32)) =>
        {
            Err("unsigned columns require interpreter evaluation".into())
        }
        Some(Relation::Packed(rel)) if rel.arity == arity => Ok(()),
        _ => Err(format!(
            "expected packed relation {name} with arity {arity}"
        )),
    };
    // Adjacent probes of the same key (including a closing triangle
    // edge) can share this validation while the packed rows are borrowed.
    #[cfg(target_arch = "x86_64")]
    let mut checked = None;
    for rule in rules {
        eligible(rule)?;
        for head in &rule.heads {
            if head.args.len() > 8 {
                return Err("head arity exceeds 8".into());
            }
            check(&head.relation, head.args.len())?;
        }
        for item in &rule.body {
            match item {
                CBodyItem::Clause(c) => {
                    check(&c.relation, c.args.len())?;
                    #[cfg(target_arch = "x86_64")]
                    if let Some(&col) = c.bound_cols.first()
                        && checked != Some((&c.relation, col))
                        && let Relation::Packed(rel) = &relations[&c.relation]
                    {
                        if rel
                            .packed_data
                            .chunks_exact(rel.arity)
                            .any(|row| row[col] == u32::MAX)
                        {
                            return Err("indexed relation contains reserved empty key".into());
                        }
                        checked = Some((&c.relation, col));
                    }
                }
                CBodyItem::Aggregation(a) => {
                    check(&a.relation, a.args.len())?;
                    if matches!(a.aggregator_name.as_str(), "sum" | "min" | "max")
                        && let Relation::Packed(rel) = &relations[&a.relation]
                        && !rel
                            .col_types
                            .iter()
                            .all(|ty| matches!(ty, crate::eval::specialized::PackedType::I32))
                    {
                        return Err("numeric aggregation requires signed integer columns".into());
                    }
                }
                _ => {}
            }
        }
        validate_types(rule, relations)?;
    }
    Ok(())
}

/// Two adjacent binary clauses can share one intersection when the second
/// checks the newly bound value against a key from an earlier level.
pub(super) struct Merge {
    pub scan_primary_col: usize,
    pub exist_primary_col: usize,
    pub exist_key_var: u32,
    pub fresh_var: u32,
}

pub(super) fn merge(clauses: &[CClause], level: usize) -> Option<Merge> {
    let scan = clauses.get(level)?;
    let exist = clauses.get(level + 1)?;
    if scan.args.len() != 2
        || scan.fresh_cols.len() != 1
        || scan.bound_cols.len() != 1
        || exist.args.len() != 2
        || !exist.fresh_cols.is_empty()
        || !exist.conditions.is_empty()
        || !scan.conditions.is_empty()
    {
        return None;
    }
    let fresh_var = scan.fresh_cols[0].1;
    let (exist_primary_col, exist_key_var) = match (&exist.args[0], &exist.args[1]) {
        (CClauseArg::Var(a), CClauseArg::Var(b)) if *b == fresh_var && *a != fresh_var => (0, *a),
        (CClauseArg::Var(a), CClauseArg::Var(b)) if *a == fresh_var && *b != fresh_var => (1, *b),
        _ => return None,
    };
    Some(Merge {
        scan_primary_col: scan.bound_cols[0],
        exist_primary_col,
        exist_key_var,
        fresh_var,
    })
}
