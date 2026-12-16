//! Regenerates examples/*.wasm from the .wat sources: `cargo run --example assemble`.

fn main() {
    for name in ["fib", "hello"] {
        let src = std::fs::read_to_string(format!("examples/{name}.wat")).unwrap();
        std::fs::write(
            format!("examples/{name}.wasm"),
            wat::parse_str(&src).unwrap(),
        )
        .unwrap();
    }
}
