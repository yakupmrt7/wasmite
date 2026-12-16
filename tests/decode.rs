//! Decoder robustness: malformed input must produce errors, never panics.

#[test]
fn rejects_bad_headers() {
    assert!(wasmite::decode(b"").is_err());
    assert!(wasmite::decode(b"\0asm").is_err());
    assert!(wasmite::decode(b"\0asm\x02\0\0\0").is_err());
    assert!(wasmite::decode(b"\0wat\x01\0\0\0").is_err());
    assert!(
        wasmite::decode(b"\0asm\x01\0\0\0").is_ok(),
        "empty module is valid"
    );
}

#[test]
fn truncations_never_panic() {
    let bytes = wat::parse_str(
        r#"(module
          (memory 1) (global (mut i32) (i32.const 1))
          (data (i32.const 0) "abc")
          (func (export "f") (param i32) (result i32)
            (block (result i32) (local.get 0) (br_table 0 0 (i32.const 0)))))"#,
    )
    .unwrap();
    assert!(wasmite::decode(&bytes).is_ok());
    for cut in 0..bytes.len() {
        let _ = wasmite::decode(&bytes[..cut]); // must return, not panic
    }
}

#[test]
fn byte_flips_never_panic() {
    let bytes = wat::parse_str(
        r#"(module (func (export "f") (param i32 i32) (result i32)
             (i32.add (local.get 0) (local.get 1))))"#,
    )
    .unwrap();
    for pos in 8..bytes.len() {
        for flip in [0x01u8, 0x80, 0xFF] {
            let mut b = bytes.clone();
            b[pos] ^= flip;
            let _ = wasmite::decode(&b);
        }
    }
}
