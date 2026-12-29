//! Per-engine aggregate policy, signature checking and group scans.
use super::*;
use crate::eval::aggregators::{AggResult, apply_compiled};
use crate::eval::compiled::CExpr;
use crate::eval::value::OrderedFloat;

/// Numeric behavior for built-in aggregate results. Selected when creating an engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AggregateMode {
    /// Original count, mean and empty sum behavior.
    #[default]
    Legacy,
    /// Use usize counts, floating-point means and checked, typed integer sums.
    Ascent,
}

type Callback = dyn Fn(&[Value]) -> Result<Option<Value>, EvalError> + Send + Sync;

struct Signature {
    input: String,
    output: String,
    call: Box<Callback>,
}

#[derive(Default)]
pub(super) struct Registry {
    mode: AggregateMode,
    callbacks: FxHashMap<String, Signature>,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("mode", &self.mode)
            .field("registered", &self.callbacks.keys().collect::<Vec<_>>())
            .finish()
    }
}

fn integer_zero(ty: &str) -> Option<Value> {
    match ty {
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" => Value::I32(0).cast_to(ty),
        _ => None,
    }
}

fn scalar(ty: &str) -> bool {
    integer_zero(ty).is_some() || matches!(ty, "f32" | "f64" | "char" | "bool")
}

fn checked_add(total: &Value, value: &Value) -> Result<Value, EvalError> {
    macro_rules! checked {
        ($v:expr, $($kind:ident),*) => {
            match (total,$v) {
                $((Value::$kind(a),Value::$kind(b)) => a.checked_add(*b).map(Value::$kind)
                    .ok_or_else(|| EvalError::InvalidAggregator("sum overflow".into()))?,)*
                _ => return Err(EvalError::InvalidAggregator("sum type mismatch".into())),
            }
        };
    }
    Ok(checked!(
        value, I8, I16, I32, I64, I128, Isize, U8, U16, U32, U64, U128, Usize
    ))
}

fn matches_scalar(value: &Value, ty: &str) -> bool {
    !matches!(value, Value::Custom(_) | Value::Interned(..)) && value.type_name() == ty
}

fn builtin(name: &str) -> bool {
    matches!(
        name,
        "sum" | "count" | "min" | "max" | "mean" | "percentile" | "not"
    )
}

impl Engine {
    /// Construct an engine with a fixed aggregate policy. The default constructor
    /// retains legacy behavior. Create a new engine to change a live program's policy.
    pub fn with_aggregate_mode(program: Program, mode: AggregateMode) -> Self {
        let mut engine = Self::new(program);
        engine.aggregates.mode = mode;
        engine
    }

    /// Register a named single-column aggregate. Input and output types are
    /// primitive Rust scalar names. The callback receives all matched values,
    /// including an empty slice for an empty group, and produces at most one row.
    /// Use only trusted callbacks. They execute synchronously in the interpreter.
    pub fn register_aggregator(
        &mut self,
        name: &str,
        input: &str,
        output: &str,
        callback: impl Fn(&[Value]) -> Result<Option<Value>, EvalError> + Send + Sync + 'static,
    ) -> Result<(), EvalError> {
        if syn::parse_str::<syn::Ident>(name).is_err()
            || builtin(name)
            || self.aggregates.callbacks.contains_key(name)
            || !scalar(input)
            || !scalar(output)
        {
            return Err(EvalError::InvalidAggregator(format!(
                "invalid or duplicate signature for {name}"
            )));
        }
        self.aggregates.callbacks.insert(
            name.to_owned(),
            Signature {
                input: input.to_owned(),
                output: output.to_owned(),
                call: Box::new(callback),
            },
        );
        self.stratification = None;
        Ok(())
    }

    /// Validate every aggregate before the first rule can mutate a relation.
    pub(super) fn prepare_aggregates(&self, plan: &mut Stratification) -> Result<(), EvalError> {
        for rule in &mut plan.compiled {
            for item in &mut rule.body {
                let CBodyItem::Aggregation(agg) = item else {
                    continue;
                };
                let name = agg.aggregator_name.as_str();
                let custom = self.aggregates.callbacks.get(name);
                if custom.is_none() && !builtin(name) {
                    return Err(EvalError::UnknownAggregator(name.into()));
                }
                let schema = self
                    .column_types
                    .get(&agg.relation)
                    .ok_or_else(|| EvalError::UnknownRelation(agg.relation.clone()))?;
                if schema.names.len() != agg.args.len() {
                    return Err(EvalError::ArityMismatch {
                        relation: agg.relation.clone(),
                        expected: schema.names.len(),
                        got: agg.args.len(),
                    });
                }
                if custom.is_none()
                    && (self.aggregates.mode == AggregateMode::Legacy
                        || !matches!(name, "count" | "sum" | "mean"))
                {
                    continue;
                }
                let invalid = || {
                    EvalError::InvalidAggregator(format!(
                        "invalid signature or column type for {name}"
                    ))
                };
                if agg.result_vars.len() != 1
                    || agg.bound_vars.len() != usize::from(name != "count")
                {
                    return Err(invalid());
                }
                // A native count or sum would have the legacy width and empty-group behavior.
                agg.typed = true;
                if name == "count" {
                    continue;
                }
                let col = agg
                    .args
                    .iter()
                    .position(|a| matches!(a, CAggArg::Var(id) if *id == agg.bound_vars[0]))
                    .ok_or_else(invalid)?;
                let ty = schema.names[col].as_deref().ok_or_else(invalid)?;
                if custom.is_some_and(|sig| sig.input != ty)
                    || (name == "sum" && integer_zero(ty).is_none())
                    || (name == "mean"
                        && !matches!(
                            ty,
                            "i8" | "i16" | "i32" | "u8" | "u16" | "u32" | "f32" | "f64"
                        ))
                {
                    return Err(invalid());
                }
                agg.input_type = Some(ty.to_string());
            }
        }
        Ok(())
    }

    pub(super) fn aggregate_group(
        &self,
        agg: &CAggregation,
        binding: &mut Bindings,
        undo: &mut UndoLog,
    ) -> Result<AggResult, EvalError> {
        let rel = &self.relations[&agg.relation];
        let name = agg.aggregator_name.as_str();
        let counting = matches!(name, "count" | "not");
        // Select the narrowest bound column, including literal filters.
        let primary = agg
            .args
            .iter()
            .enumerate()
            .filter_map(|(col, arg)| {
                let value = match arg {
                    CAggArg::Var(id) => binding.get(id)?,
                    CAggArg::Expr(CExpr::Literal(v)) => v,
                    _ => return None,
                };
                Some(rel.lookup(col, value))
            })
            .min_by_key(|rows| rows.len());
        let mut values = Vec::new();
        let mut count = 0usize;
        let mut sum = if name == "sum" && agg.typed {
            agg.input_type.as_deref().and_then(integer_zero)
        } else {
            None
        };
        let mut total = 0.0;
        let mut accept = |value: &Value| -> Result<(), EvalError> {
            if let Some(ty) = &agg.input_type
                && !matches_scalar(value, ty)
            {
                return Err(EvalError::InvalidAggregator(format!(
                    "expected {ty} input for {name}"
                )));
            }
            if let Some(acc) = &mut sum {
                *acc = checked_add(acc, value)?;
            } else if agg.typed && name == "mean" {
                total += value
                    .as_f64()
                    .ok_or_else(|| EvalError::InvalidAggregator("expected numeric input".into()))?;
            } else {
                values.push(value.clone());
            }
            Ok(())
        };
        let length = primary.map_or_else(|| rel.len(), <[usize]>::len);
        let row = |i| rel.get(primary.map_or(i, |indices| indices[i]));
        if agg.independent_columns && (counting || agg.bound_vars.len() == 1) {
            // Wildcards and distinct variables need no temporary bindings.
            // With at most one filter the index already provides an exact count.
            let filters: Vec<_> = agg
                .args
                .iter()
                .enumerate()
                .filter_map(|(col, arg)| {
                    if let CAggArg::Var(id) = arg {
                        binding.get(id).map(|v| (col, v))
                    } else {
                        None
                    }
                })
                .collect();
            let output = agg.args.iter().position(
                |arg| matches!(arg, CAggArg::Var(id) if Some(id)==agg.bound_vars.first()),
            );
            if counting && filters.len() <= 1 {
                count = length;
            } else {
                for i in 0..length {
                    if i % 1024 == 0 {
                        self.timer.check()?;
                    }
                    let tuple = row(i);
                    if filters.iter().any(|&(col, v)| tuple[col] != *v) {
                        continue;
                    }
                    count += 1;
                    if name == "not" {
                        break;
                    }
                    if !counting {
                        accept(output.map_or(&Value::Unit, |col| &tuple[col]))?;
                    }
                }
            }
        } else {
            for i in 0..length {
                if i % 1024 == 0 {
                    self.timer.check()?;
                }
                let cp = undo.len();
                let matched = self
                    .match_agg_args(agg, row(i), binding, undo)
                    .and_then(|matched| {
                        if matched && !counting {
                            for id in &agg.bound_vars {
                                accept(binding.get(id).unwrap_or(&Value::Unit))?;
                            }
                        }
                        Ok(matched)
                    });
                rollback(binding, undo, cp);
                if matched? {
                    count += 1;
                    if name == "not" {
                        break;
                    }
                }
            }
        }
        let one = |v| vec![vec![v]];
        match name {
            "not" => Ok(if count == 0 { one(Value::Unit) } else { vec![] }),
            "count" => Ok(one(if agg.typed {
                Value::Usize(count)
            } else {
                Value::I64(count as i64)
            })),
            "sum" if agg.typed => sum
                .map(one)
                .ok_or_else(|| EvalError::InvalidAggregator("expected integer".into())),
            "mean" if agg.typed => Ok(if count == 0 {
                vec![]
            } else {
                one(Value::F64(OrderedFloat(total / count as f64)))
            }),
            _ if agg.typed => {
                let sig = &self.aggregates.callbacks[name];
                match (sig.call)(&values)? {
                    Some(v) if matches_scalar(&v, &sig.output) => Ok(one(v)),
                    Some(_) => Err(EvalError::InvalidAggregator(format!(
                        "invalid return type for {name}"
                    ))),
                    None => Ok(vec![]),
                }
            }
            "sum" if self.type_registry.checked_arithmetic && !values.is_empty() => {
                let mut acc = values[0].clone();
                for value in &values[1..] {
                    acc = crate::eval::compiled::eval_binary_op(
                        crate::eval::compiled::CBinOp::Add,
                        &acc,
                        value,
                        true,
                    )?
                    .ok_or_else(|| EvalError::InvalidAggregator("sum type mismatch".into()))?;
                }
                Ok(one(acc))
            }
            _ => Ok(apply_compiled(
                agg,
                values.chunks(agg.bound_vars.len().max(1)),
            )),
        }
    }

    // The caller unwinds the temporary bindings even on expression errors.
    fn match_agg_args(
        &self,
        agg: &CAggregation,
        tuple: &[Value],
        bindings: &mut Bindings,
        undo: &mut UndoLog,
    ) -> Result<bool, EvalError> {
        for (arg, value) in agg.args.iter().zip(tuple) {
            match arg {
                CAggArg::Var(id) => {
                    if let Some(previous) = bindings.get(id) {
                        if previous != value {
                            return Ok(false);
                        }
                    } else {
                        bindings.insert(*id, value.clone());
                        undo.push((*id, None));
                    }
                }
                CAggArg::Expr(CExpr::Dynamic(syn::Expr::Infer(_))) => {}
                CAggArg::Expr(expr) => {
                    let evaluated = eval_cexpr(
                        expr,
                        bindings,
                        Some(&self.type_registry),
                        &self.var_interner,
                    )?;
                    if evaluated.as_ref() != Some(value) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}
