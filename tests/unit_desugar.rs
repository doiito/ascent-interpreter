use ascent_interpreter::syntax::{desugar::*, *};

fn parse_program(input: &str) -> AscentProgram {
    syn::parse_str(input).unwrap()
}

#[test]
fn test_desugar_disjunction() {
    let prog = parse_program(
        r#"
            relation a(i32);
            relation b(i32);
            relation c(i32);
            c(x) <-- (a(x) | b(x));
        "#,
    );

    let desugared = desugar_program(prog);
    assert_eq!(desugared.rules.len(), 2);
}

#[test]
fn test_desugar_nested_disjunction() {
    let prog = parse_program(
        r#"
            relation a(i32);
            relation b(i32);
            relation c(i32);
            relation d(i32);
            d(x) <-- (a(x) | b(x)), (b(x) | c(x));
        "#,
    );

    let desugared = desugar_program(prog);
    // (a|b) × (b|c) = 4 combinations
    assert_eq!(desugared.rules.len(), 4);
}

#[test]
fn test_desugar_wildcards() {
    let prog = parse_program(
        r#"
            relation edge(i32, i32);
            relation node(i32);
            node(x) <-- edge(x, _);
        "#,
    );

    let desugared = desugar_program(prog);
    assert_eq!(desugared.rules.len(), 1);

    // The wildcard should be replaced with a fresh variable
    if let BodyItemNode::Clause(cl) = &desugared.rules[0].body_items[0] {
        assert_eq!(cl.args.len(), 2);
        // Second arg should not be a wildcard anymore
        if let BodyClauseArg::Expr(e) = &cl.args[1] {
            assert!(!is_wildcard(e));
        }
    }
}

#[test]
fn test_desugar_repeated_vars() {
    let prog = parse_program(
        r#"
            relation rel(i32, i32);
            relation same(i32);
            same(x) <-- rel(x, x);
        "#,
    );

    let desugared = desugar_program(prog);
    assert_eq!(desugared.rules.len(), 1);

    // Should have an equality condition added
    if let BodyItemNode::Clause(cl) = &desugared.rules[0].body_items[0] {
        assert!(!cl.cond_clauses.is_empty());
    }
}
