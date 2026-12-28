use ascent_interpreter::ir::*;
use ascent_interpreter::syntax::AscentProgram;

fn parse_and_lower(input: &str) -> Program {
    let ast: AscentProgram = syn::parse_str(input).unwrap();
    Program::from_ast(ast).expect("lowering should succeed")
}

#[test]
fn test_lower_simple_program() {
    let prog = parse_and_lower(
        r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#,
    );

    assert_eq!(prog.relations.len(), 2);
    assert!(prog.relations.contains_key("edge"));
    assert!(prog.relations.contains_key("path"));
    assert_eq!(prog.rules.len(), 2);
}

#[test]
fn test_lower_with_condition() {
    let prog = parse_and_lower(
        r#"
            relation number(i32);
            relation even(i32);
            even(x) <-- number(x), if x % 2 == 0;
        "#,
    );

    assert_eq!(prog.rules.len(), 1);
    assert_eq!(prog.rules[0].body.len(), 2);

    // Second body item should be a condition
    assert!(matches!(prog.rules[0].body[1], BodyItem::Condition(_)));
}

#[test]
fn test_lower_with_generator() {
    let prog = parse_and_lower(
        r#"
            relation number(i32);
            number(x) <-- for x in 0..10;
        "#,
    );

    assert_eq!(prog.rules.len(), 1);
    assert!(matches!(prog.rules[0].body[0], BodyItem::Generator(_)));
}

#[test]
fn test_lower_disjunction_expands() {
    let prog = parse_and_lower(
        r#"
            relation a(i32);
            relation b(i32);
            relation c(i32);
            c(x) <-- (a(x) | b(x));
        "#,
    );

    // Disjunction should expand to 2 rules
    assert_eq!(prog.rules.len(), 2);
}

#[test]
fn test_lower_aggregation() {
    let prog = parse_and_lower(
        r#"
            relation number(i32);
            relation total(i32);
            total(s) <-- agg s = sum(x) in number(x);
        "#,
    );

    assert_eq!(prog.rules.len(), 1);
    assert!(matches!(prog.rules[0].body[0], BodyItem::Aggregation(_)));
}

#[test]
fn test_clause_args() {
    let prog = parse_and_lower(
        r#"
            relation edge(i32, i32);
            relation self_loop(i32);
            self_loop(x) <-- edge(x, x);
        "#,
    );

    // After desugaring, repeated var becomes var + condition
    if let BodyItem::Clause(cl) = &prog.rules[0].body[0] {
        // Should have a condition for equality check
        assert!(!cl.conditions.is_empty());
    }
}

#[test]
fn test_attributes_preserved() {
    let prog = parse_and_lower(
        r#"
            #[ds(btree)]
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
        "#,
    );

    let edge = prog.relations.get("edge").unwrap();
    assert_eq!(edge.attrs.len(), 1);

    let path = prog.relations.get("path").unwrap();
    assert!(path.attrs.is_empty());
}
