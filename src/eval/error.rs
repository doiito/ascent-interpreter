//! Error types for Datalog program evaluation.

use std::fmt;

/// Errors that can occur during Datalog program evaluation.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum EvalError {
    /// A variable was referenced but not bound in the current scope.
    UndefinedVariable(String),
    /// A binary/unary operation received incompatible types.
    TypeMismatch {
        op: String,
        left: String,
        right: Option<String>,
    },
    /// An integer operation exceeded its type in checked mode.
    IntegerOverflow(&'static str),
    /// Division or remainder by zero.
    DivisionByZero,
    /// Expression form not supported by the evaluator.
    UnsupportedExpression(String),
    /// Relation not found during insert.
    UnknownRelation(String),
    /// Tuple arity doesn't match relation definition.
    ArityMismatch {
        relation: String,
        expected: usize,
        got: usize,
    },
    /// An update tried to reinterpret retained relation storage.
    SchemaChange(String),
    /// A declared column rejected an input value. Column indices start at zero.
    ColumnTypeMismatch {
        relation: String,
        column: usize,
        expected: String,
        got: String,
    },
    /// Aggregator name not recognized.
    UnknownAggregator(String),
    /// Invalid parameters for a built-in aggregator.
    InvalidAggregator(String),
    /// A relation would exceed the total row or logical payload budget.
    RelationLimit {
        resource: &'static str,
        limit: usize,
    },
    /// A host value has no measurable payload under the byte limit.
    OpaquePayload,
    /// Cooperative elapsed-time limit reached at a rule or iteration boundary.
    Timeout { limit: std::time::Duration },
    /// Fixpoint iteration limit exceeded.
    IterationLimitExceeded { limit: usize },
    /// Range too large to materialize.
    RangeTooLarge { size: usize, limit: usize },
    /// Invalid join parallelism or a failed worker.
    JoinWorker(String),
    /// JIT compilation or execution error.
    Jit(String),
    /// IR lowering error.
    Lowering(String),
    /// Parse error.
    Parse(String),
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UndefinedVariable(name) => write!(f, "undefined variable: {name}"),
            Self::TypeMismatch {
                op,
                left,
                right: Some(right),
            } => write!(f, "type mismatch in {op}: {left} vs {right}"),
            Self::TypeMismatch {
                op,
                left,
                right: None,
            } => write!(f, "type mismatch in {op}: {left}"),
            Self::IntegerOverflow(op) => write!(f, "integer overflow in {op}"),
            Self::DivisionByZero => write!(f, "division by zero"),
            Self::UnsupportedExpression(desc) => write!(f, "unsupported expression: {desc}"),
            Self::UnknownRelation(name) => write!(f, "unknown relation: {name}"),
            Self::ArityMismatch {
                relation,
                expected,
                got,
            } => write!(
                f,
                "arity mismatch for {relation}: expected {expected}, got {got}"
            ),
            Self::SchemaChange(name) => write!(f, "incompatible schema change for {name}"),
            Self::ColumnTypeMismatch {
                relation,
                column,
                expected,
                got,
            } => write!(
                f,
                "type mismatch for {relation} column {}: expected {expected}, got {got}",
                column + 1
            ),
            Self::UnknownAggregator(name) => write!(f, "unknown aggregator: {name}"),
            Self::InvalidAggregator(reason) => write!(f, "invalid aggregator: {reason}"),
            Self::RelationLimit { resource, limit } => {
                write!(f, "relation budget exceeded ({limit} {resource})")
            }
            Self::OpaquePayload => {
                write!(f, "cannot measure opaque values with a relation byte limit")
            }
            Self::Timeout { limit } => write!(f, "evaluation timeout ({limit:?})"),
            Self::IterationLimitExceeded { limit } => {
                write!(f, "fixpoint iteration limit exceeded ({limit})")
            }
            Self::RangeTooLarge { size, limit } => {
                write!(f, "range too large: {size} elements (limit: {limit})")
            }
            Self::JoinWorker(msg) => write!(f, "join worker: {msg}"),
            Self::Jit(msg) => write!(f, "JIT error: {msg}"),
            Self::Lowering(msg) => write!(f, "lowering error: {msg}"),
            Self::Parse(msg) => write!(f, "parse error: {msg}"),
        }
    }
}

impl std::error::Error for EvalError {}
