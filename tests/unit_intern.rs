use ascent_interpreter::eval::{Value, intern::*};

#[test]
fn intern_returns_same_id() {
    let table = string_table();
    let a = table.intern("hello");
    let b = table.intern("hello");
    assert_eq!(a, b);
}

#[test]
fn different_strings_different_ids() {
    let table = string_table();
    let a = table.intern("foo");
    let b = table.intern("bar");
    assert_ne!(a, b);
}

#[test]
fn resolve_round_trips() {
    let table = string_table();
    let id = table.intern("world");
    assert_eq!(table.resolve(id), "world");
}

#[test]
fn string_value_display_and_debug() {
    let v = Value::string("test");
    assert_eq!(format!("{v}"), "test");
    assert_eq!(format!("{v:?}"), "\"test\"");
}

#[test]
fn string_value_equality() {
    let a = Value::string("hello");
    let b = Value::string("hello");
    let c = Value::string("world");
    assert_eq!(a, b);
    assert_ne!(a, c);
}
