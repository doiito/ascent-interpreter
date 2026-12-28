use ascent_interpreter::syntax::*;

#[test]
fn test_parse_simple_program() {
    let input = r#"
            relation edge(i32, i32);
            relation path(i32, i32);
            path(x, y) <-- edge(x, y);
            path(x, z) <-- edge(x, y), path(y, z);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.relations.len(), 2);
    assert_eq!(program.rules.len(), 2);
}

#[test]
fn test_parse_lattice() {
    let input = r#"
            lattice shortest(i32, i32, Dual<u32>);
            shortest(x, z, Dual(w + l)) <-- edge(x, y, w), shortest(y, z, ?Dual(l));
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.relations.len(), 1);
    assert!(program.relations[0].is_lattice);
}

#[test]
fn test_parse_aggregation() {
    let input = r#"
            relation number(i32);
            relation lowest(i32);
            lowest(y) <-- agg y = min(x) in number(x);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
}

#[test]
fn test_parse_negation() {
    let input = r#"
            relation a(i32);
            relation b(i32);
            a(x) <-- b(x), !a(x);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
}

#[test]
fn test_parse_generator() {
    let input = r#"
            relation number(i32);
            number(x) <-- for x in 0..10;
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
}

#[test]
fn test_parse_conditions() {
    let input = r#"
            relation number(i32);
            relation even(i32);
            even(x) <-- number(x), if x % 2 == 0;
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
}

#[test]
fn test_parse_disjunction() {
    let input = r#"
            relation a(i32);
            relation b(i32);
            relation c(i32);
            c(x) <-- (a(x) | b(x));
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
}

#[test]
fn test_parse_fact() {
    let input = r#"
            relation edge(i32, i32);
            edge(1, 2);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.rules.len(), 1);
    assert!(program.rules[0].body_items.is_empty());
}

#[test]
fn test_parse_macro() {
    let input = r#"
            relation shared(i32);
            macro wrap($x: expr) { shared($x) }
            wrap!(42);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert_eq!(program.macros.len(), 1);
}

#[test]
fn test_parse_with_struct() {
    let input = r#"
            struct MyProgram;
            relation edge(i32, i32);
        "#;

    let program: AscentProgram = syn::parse_str(input).unwrap();
    assert!(program.signatures.is_some());
    assert_eq!(
        program.signatures.unwrap().declaration.ident.to_string(),
        "MyProgram"
    );
}
