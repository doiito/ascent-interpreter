//! Only the validated, lowered subset crosses a thread boundary. CExpr::Dynamic
//! can hold a thread-local syn tree, so CExpr itself must stay on its owner.
#![forbid(unsafe_code)]
use super::plan::Rule;
use crate::eval::{compiled::*, value::Value};

type Result<T> = std::result::Result<T, String>;

enum Expr {
    Literal(Value),
    Var(u32),
    Deref(u32),
    Pair(CBinOp, u32, u32),
    Right(CBinOp, u32, Value),
    Left(CBinOp, Value, u32),
    Binary(CBinOp, Box<Expr>, Box<Expr>),
    Unary(CUnOp, Box<Expr>),
}

impl Expr {
    fn from(e: &CExpr) -> Result<Self> {
        Ok(match e {
            CExpr::Literal(v) => Self::Literal(v.clone()),
            CExpr::Var(i) => Self::Var(*i),
            CExpr::DerefVar(i) => Self::Deref(*i),
            CExpr::VarBinVar(op, a, b) => Self::Pair(*op, *a, *b),
            CExpr::VarBinLit(op, a, b) => Self::Right(*op, *a, b.clone()),
            CExpr::LitBinVar(op, a, b) => Self::Left(*op, a.clone(), *b),
            CExpr::Binary(op, a, b) => {
                Self::Binary(*op, Box::new(Self::from(a)?), Box::new(Self::from(b)?))
            }
            CExpr::Unary(op, a) => Self::Unary(*op, Box::new(Self::from(a)?)),
            _ => return Err("unsupported segment worker expression".into()),
        })
    }

    fn into_expr(self) -> CExpr {
        match self {
            Self::Literal(v) => CExpr::Literal(v),
            Self::Var(i) => CExpr::Var(i),
            Self::Deref(i) => CExpr::DerefVar(i),
            Self::Pair(op, a, b) => CExpr::VarBinVar(op, a, b),
            Self::Right(op, a, b) => CExpr::VarBinLit(op, a, b),
            Self::Left(op, a, b) => CExpr::LitBinVar(op, a, b),
            Self::Binary(op, a, b) => {
                CExpr::Binary(op, Box::new(a.into_expr()), Box::new(b.into_expr()))
            }
            Self::Unary(op, a) => CExpr::Unary(op, Box::new(a.into_expr())),
        }
    }
}

enum Arg {
    Var(u32),
    Expr(Expr),
}

struct Clause {
    name: String,
    args: Vec<Arg>,
    guards: Vec<Expr>,
    all: bool,
    bound: Vec<usize>,
    fresh: Vec<(usize, u32)>,
    used: Vec<(usize, u32)>,
}

impl Clause {
    fn from(c: &CClause) -> Result<Self> {
        let args = c
            .args
            .iter()
            .map(|a| {
                Ok(match a {
                    CClauseArg::Var(id) => Arg::Var(*id),
                    CClauseArg::Expr(e) => Arg::Expr(Expr::from(e)?),
                })
            })
            .collect::<Result<_>>()?;
        let guards = c
            .conditions
            .iter()
            .map(|c| match c {
                CCondition::If(e) => Expr::from(e),
                _ => Err("unsupported segment guard".into()),
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            name: c.relation.clone(),
            args,
            guards,
            all: c.all_args_bound,
            bound: c.bound_cols.clone(),
            fresh: c.fresh_cols.clone(),
            used: c.meaningful_fresh_cols.clone(),
        })
    }
    fn into_clause(self) -> CClause {
        CClause {
            relation: self.name,
            args: self
                .args
                .into_iter()
                .map(|a| match a {
                    Arg::Var(id) => CClauseArg::Var(id),
                    Arg::Expr(e) => CClauseArg::Expr(e.into_expr()),
                })
                .collect(),
            conditions: self
                .guards
                .into_iter()
                .map(|e| CCondition::If(e.into_expr()))
                .collect(),
            all_args_bound: self.all,
            bound_cols: self.bound,
            fresh_cols: self.fresh,
            meaningful_fresh_cols: self.used,
        }
    }
}

type Aggregate = Box<dyn FnOnce() -> CAggregation + Send>;
fn aggregate(a: &CAggregation) -> Result<Aggregate> {
    let CAggregation {
        result_vars,
        aggregator_name,
        percentile,
        independent_columns,
        typed,
        input_type,
        bound_vars,
        relation,
        args,
    } = a.clone();
    let vars = args
        .into_iter()
        .map(|arg| match arg {
            CAggArg::Var(id) => Ok(id),
            _ => Err("unsupported segment aggregate operand".into()),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Box::new(move || CAggregation {
        result_vars,
        aggregator_name,
        percentile,
        independent_columns,
        typed,
        input_type,
        bound_vars,
        relation,
        args: vars.into_iter().map(CAggArg::Var).collect(),
    }))
}

pub(super) struct Frozen {
    clauses: Vec<Clause>,
    conditions: Vec<Expr>,
    heads: Vec<(String, Vec<Expr>)>,
    negations: Vec<Aggregate>,
    aggregates: Vec<Aggregate>,
}

pub(super) fn freeze(rules: &[Rule]) -> Result<Vec<Frozen>> {
    rules
        .iter()
        .map(|r| {
            Ok(Frozen {
                clauses: r.clauses.iter().map(Clause::from).collect::<Result<_>>()?,
                conditions: r.conditions.iter().map(Expr::from).collect::<Result<_>>()?,
                heads: r
                    .heads
                    .iter()
                    .map(|h| {
                        Ok((
                            h.relation.clone(),
                            h.args.iter().map(Expr::from).collect::<Result<_>>()?,
                        ))
                    })
                    .collect::<Result<_>>()?,
                negations: r.negations.iter().map(aggregate).collect::<Result<_>>()?,
                aggregates: r.aggregates.iter().map(aggregate).collect::<Result<_>>()?,
            })
        })
        .collect()
}

pub(super) fn thaw(input: Vec<Frozen>) -> Vec<Rule> {
    input
        .into_iter()
        .map(|r| Rule {
            clauses: r.clauses.into_iter().map(Clause::into_clause).collect(),
            conditions: r.conditions.into_iter().map(Expr::into_expr).collect(),
            heads: r
                .heads
                .into_iter()
                .map(|(relation, exprs)| CHeadClause {
                    relation,
                    args: exprs.into_iter().map(Expr::into_expr).collect(),
                })
                .collect(),
            negations: r.negations.into_iter().map(|build| build()).collect(),
            aggregates: r.aggregates.into_iter().map(|build| build()).collect(),
        })
        .collect()
}
