use ascent_interpreter::eval::Value;
#[test]
fn size_constants_match_runtime() {
    assert_eq!(std::mem::size_of::<Value>(), 32);
    assert_eq!(std::mem::size_of::<usize>(), 8);
    assert!(std::mem::size_of::<Option<Value>>() >= std::mem::size_of::<Value>());
}
