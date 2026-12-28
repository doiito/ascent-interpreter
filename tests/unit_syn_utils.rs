use ascent_interpreter::syntax::*;
use syn::{Expr, Pat};

use std::collections::HashSet;

#[test]
fn test_pattern_get_vars() {
    use syn::parse::Parser;

    let pattern = quote::quote! {
        SomePair(x, (y, z))
    };
    let pat = Pat::parse_single.parse2(pattern).unwrap();
    assert_eq!(
        ["x", "y", "z"]
            .iter()
            .map(ToString::to_string)
            .collect::<HashSet<_>>(),
        pattern_get_vars(&pat)
            .into_iter()
            .map(|id| id.to_string())
            .collect()
    );
}

#[test]
fn test_expr_get_vars() {
    let expr: Expr = syn::parse_str("x + y * z").unwrap();
    let vars: HashSet<_> = expr_get_vars(&expr)
        .into_iter()
        .map(|i| i.to_string())
        .collect();
    assert!(vars.contains("x"));
    assert!(vars.contains("y"));
    assert!(vars.contains("z"));
}
