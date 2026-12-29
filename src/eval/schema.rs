//! Check host input before any packed insertion or generic downgrade.
use super::*;
use crate::ir::IrType;
use syn::{GenericArgument, PathArguments, Type};

/// Packed layout names plus parsed descriptions for non-scalar columns.
/// Keep these alongside the storage even when a subsequent program omits it.
#[derive(Debug)]
pub(super) struct Schema {
    pub(super) names: Vec<Option<String>>,
    pub(super) lattice: bool,
    complex: FxHashMap<usize, (String, Option<Type>)>,
}

impl Schema {
    pub(super) fn new(rel: &crate::ir::Relation) -> Self {
        let mut complex = FxHashMap::default();
        let names = rel
            .column_types
            .iter()
            .enumerate()
            .map(|(index, ty)| match ty {
                IrType::Named(name) => Some(name.clone()),
                IrType::Complex(source) => {
                    complex.insert(index, (source.clone(), syn::parse_str::<Type>(source).ok()));
                    None
                }
            })
            .collect();
        Self {
            names,
            complex,
            lattice: rel.is_lattice,
        }
    }

    pub(super) fn agrees(&self, rel: &crate::ir::Relation) -> bool {
        self.lattice == rel.is_lattice
            && self.names.len() == rel.column_types.len()
            && rel.column_types.iter().enumerate().all(|(i, ty)| match ty {
                IrType::Named(name) => self.names[i].as_ref() == Some(name),
                IrType::Complex(source) => self.complex.get(&i).is_some_and(|(s, _)| s == source),
            })
    }

    pub(super) fn storage(&self, registry: &TypeRegistry) -> Relation {
        Relation::new_auto_with_registry(self.names.len(), self.lattice, &self.names, registry)
    }
}

impl Engine {
    // Check shapes once before routing to paths that write packed rows directly.
    pub(super) fn validate_arities(&self, rules: &[CRule]) -> Result<(), EvalError> {
        for rule in rules {
            for head in &rule.heads {
                self.require_arity(&head.relation, head.args.len())?;
            }
            for item in &rule.body {
                match item {
                    CBodyItem::Clause(c) => self.require_arity(&c.relation, c.args.len())?,
                    CBodyItem::Aggregation(a) => self.require_arity(&a.relation, a.args.len())?,
                    _ => continue,
                };
            }
        }
        Ok(())
    }

    fn require_arity(&self, relation: &str, got: usize) -> Result<&Schema, EvalError> {
        let schema = self
            .column_types
            .get(relation)
            .ok_or_else(|| EvalError::UnknownRelation(relation.to_owned()))?;
        if schema.names.len() != got {
            return Err(EvalError::ArityMismatch {
                relation: relation.to_owned(),
                expected: schema.names.len(),
                got,
            });
        }
        Ok(schema)
    }

    pub(super) fn validate_row(&self, relation: &str, tuple: &[Value]) -> Result<(), EvalError> {
        let schema = self.require_arity(relation, tuple.len())?;
        for (index, (ty, value)) in schema.names.iter().zip(tuple).enumerate() {
            let expected = match ty {
                Some(name) if self.matches_named(name, value) => continue,
                Some(name) => name,
                None => {
                    let (source, ty) = &schema.complex[&index];
                    if ty.as_ref().is_some_and(|ty| self.matches_type(ty, value)) {
                        continue;
                    }
                    source
                }
            };
            return Err(EvalError::ColumnTypeMismatch {
                relation: relation.to_owned(),
                column: index,
                expected: expected.clone(),
                got: value.type_name().to_string(),
            });
        }
        Ok(())
    }

    fn matches_named(&self, name: &str, value: &Value) -> bool {
        match name {
            "i8" => matches!(value, Value::I8(_)),
            "i16" => matches!(value, Value::I16(_)),
            "i32" => matches!(value, Value::I32(_)),
            "i64" => matches!(value, Value::I64(_)),
            "i128" => matches!(value, Value::I128(_)),
            "isize" => matches!(value, Value::Isize(_)),
            "u8" => matches!(value, Value::U8(_)),
            "u16" => matches!(value, Value::U16(_)),
            "u32" => matches!(value, Value::U32(_)),
            "u64" => matches!(value, Value::U64(_)),
            "u128" => matches!(value, Value::U128(_)),
            "usize" => matches!(value, Value::Usize(_)),
            "f32" => matches!(value, Value::F32(_)),
            "f64" => matches!(value, Value::F64(_)),
            "bool" => matches!(value, Value::Bool(_)),
            "char" => matches!(value, Value::Char(_)),
            "str" | "String" => value.as_str().is_some(),
            _ => {
                value.type_name().rsplit("::").next() == Some(name)
                    || self
                        .type_registry
                        .destructor(name)
                        .is_some_and(|f| f(value).is_some())
            }
        }
    }

    fn matches_type(&self, ty: &Type, value: &Value) -> bool {
        match ty {
            Type::Tuple(t) if t.elems.is_empty() => matches!(value, Value::Unit),
            Type::Tuple(t) => {
                let Value::Tuple(items) = value else {
                    return false;
                };
                items.len() == t.elems.len()
                    && t.elems
                        .iter()
                        .zip(items.iter())
                        .all(|(ty, val)| self.matches_type(ty, val))
            }
            Type::Array(array) => {
                let syn::Expr::Lit(length) = &array.len else {
                    return false;
                };
                let syn::Lit::Int(length) = &length.lit else {
                    return false;
                };
                matches!(value, Value::Tuple(items)
                    if length.base10_parse::<usize>().ok() == Some(items.len())
                    && items.iter().all(|item|self.matches_type(&array.elem,item)))
            }
            Type::Reference(r) => self.matches_type(&r.elem, value),
            Type::Paren(p) => self.matches_type(&p.elem, value),
            Type::Path(p) => {
                let Some(last) = p.path.segments.last() else {
                    return false;
                };
                let name = last.ident.to_string();
                if let PathArguments::AngleBracketed(args) = &last.arguments
                    && let Some(GenericArgument::Type(inner)) = args.args.first()
                {
                    match name.as_str() {
                        "Option" => {
                            let Value::Option(item) = value else {
                                return false;
                            };
                            return item
                                .as_ref()
                                .is_none_or(|item| self.matches_type(inner, item));
                        }
                        "Dual" => {
                            let Value::Dual(item) = value else {
                                return false;
                            };
                            return self.matches_type(inner, item);
                        }
                        _ => {}
                    }
                }
                self.matches_named(&name, value)
            }
            _ => false,
        }
    }
}
