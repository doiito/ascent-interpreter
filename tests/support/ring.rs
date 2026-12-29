//! Generate one strongly connected component with a controllable last edge.
pub fn ring(size: usize, changed: bool) -> String {
    let mut src = String::new();
    for i in 0..size {
        let next = (i + 1) % size;
        src.push_str(&format!("relation r{i}(i32);"));
        if changed && next == 0 {
            src.push_str(&format!("r{next}(x) <-- r{i}(x) if x < 5;"));
        } else {
            src.push_str(&format!("r{next}(x) <-- r{i}(x);"));
        }
    }
    src
}
