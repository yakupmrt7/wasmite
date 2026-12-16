//! Execution tests. Modules are written in the text format and assembled with
//! the `wat` crate (a dev-dependency only; the runtime itself has none).

use std::cell::RefCell;
use std::rc::Rc;

use wasmite::{Error, Imports, Instance, Trap, Value};

fn inst(src: &str) -> Instance {
    inst_with(src, Imports::new())
}

fn inst_with(src: &str, imports: Imports) -> Instance {
    let bytes = wat::parse_str(src).expect("invalid test module");
    let module = wasmite::decode(&bytes).expect("decode failed");
    Instance::new(module, imports).expect("instantiation failed")
}

fn call(i: &mut Instance, name: &str, args: &[Value]) -> Vec<Value> {
    i.invoke(name, args)
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn trap(i: &mut Instance, name: &str, args: &[Value]) -> Trap {
    match i.invoke(name, args) {
        Err(Error::Trap(t)) => t,
        other => panic!("{name}: expected trap, got {other:?}"),
    }
}

use Value::{F32, F64, I32, I64};

#[test]
fn recursive_fibonacci_and_factorial() {
    let mut i = inst(
        r#"(module
          (func $fib (export "fib") (param i32) (result i32)
            (if (result i32) (i32.lt_s (local.get 0) (i32.const 2))
              (then (local.get 0))
              (else (i32.add (call $fib (i32.sub (local.get 0) (i32.const 1)))
                             (call $fib (i32.sub (local.get 0) (i32.const 2)))))))
          (func $fac (export "fac") (param i64) (result i64)
            (if (result i64) (i64.eqz (local.get 0))
              (then (i64.const 1))
              (else (i64.mul (local.get 0) (call $fac (i64.sub (local.get 0) (i64.const 1))))))))"#,
    );
    assert_eq!(call(&mut i, "fib", &[I32(20)]), [I32(6765)]);
    assert_eq!(
        call(&mut i, "fac", &[I64(20)]),
        [I64(2_432_902_008_176_640_000)]
    );
}

#[test]
fn loops_and_branches() {
    let mut i = inst(
        r#"(module
          (func (export "sum") (param $n i32) (result i32) (local $acc i32)
            (block $done
              (loop $top
                (br_if $done (i32.eqz (local.get $n)))
                (local.set $acc (i32.add (local.get $acc) (local.get $n)))
                (local.set $n (i32.sub (local.get $n) (i32.const 1)))
                (br $top)))
            (local.get $acc))
          (func (export "classify") (param i32) (result i32)
            (block $c (block $b (block $a
              (br_table $a $b $c (local.get 0)))
              (return (i32.const 100)))
              (return (i32.const 200)))
            (i32.const 300))
          (func (export "block_value") (result i32)
            (i32.add (block (result i32) (i32.const 1) (br 0 (i32.const 41)) (drop)) (i32.const 1)))
          (func (export "early_return") (param i32) (result i32)
            (if (local.get 0) (then (return (i32.const 7))))
            (i32.const 9)))"#,
    );
    assert_eq!(call(&mut i, "sum", &[I32(100)]), [I32(5050)]);
    assert_eq!(call(&mut i, "classify", &[I32(0)]), [I32(100)]);
    assert_eq!(call(&mut i, "classify", &[I32(1)]), [I32(200)]);
    assert_eq!(call(&mut i, "classify", &[I32(2)]), [I32(300)]);
    assert_eq!(
        call(&mut i, "classify", &[I32(99)]),
        [I32(300)],
        "default target"
    );
    assert_eq!(call(&mut i, "block_value", &[]), [I32(42)]);
    assert_eq!(call(&mut i, "early_return", &[I32(1)]), [I32(7)]);
    assert_eq!(call(&mut i, "early_return", &[I32(0)]), [I32(9)]);
}

#[test]
fn integer_edge_cases() {
    let mut i = inst(
        r#"(module
          (func (export "div_s") (param i32 i32) (result i32) (i32.div_s (local.get 0) (local.get 1)))
          (func (export "rem_s") (param i32 i32) (result i32) (i32.rem_s (local.get 0) (local.get 1)))
          (func (export "div_u") (param i32 i32) (result i32) (i32.div_u (local.get 0) (local.get 1)))
          (func (export "shl") (param i32 i32) (result i32) (i32.shl (local.get 0) (local.get 1)))
          (func (export "shr_s") (param i32 i32) (result i32) (i32.shr_s (local.get 0) (local.get 1)))
          (func (export "rotl") (param i32 i32) (result i32) (i32.rotl (local.get 0) (local.get 1)))
          (func (export "clz") (param i32) (result i32) (i32.clz (local.get 0)))
          (func (export "popcnt64") (param i64) (result i64) (i64.popcnt (local.get 0)))
          (func (export "div64_s") (param i64 i64) (result i64) (i64.div_s (local.get 0) (local.get 1)))
          (func (export "ext8") (param i32) (result i32) (i32.extend8_s (local.get 0)))
          (func (export "wrap") (param i64) (result i32) (i32.wrap_i64 (local.get 0)))
          (func (export "extend_u") (param i32) (result i64) (i64.extend_i32_u (local.get 0))))"#,
    );
    assert_eq!(call(&mut i, "div_s", &[I32(-7), I32(2)]), [I32(-3)]);
    assert_eq!(call(&mut i, "rem_s", &[I32(-7), I32(2)]), [I32(-1)]);
    assert_eq!(call(&mut i, "rem_s", &[I32(i32::MIN), I32(-1)]), [I32(0)]);
    assert_eq!(
        call(&mut i, "div_u", &[I32(-1), I32(2)]),
        [I32(0x7FFF_FFFF)]
    );
    assert_eq!(
        trap(&mut i, "div_s", &[I32(1), I32(0)]),
        Trap::IntegerDivideByZero
    );
    assert_eq!(
        trap(&mut i, "div_s", &[I32(i32::MIN), I32(-1)]),
        Trap::IntegerOverflow
    );
    assert_eq!(
        trap(&mut i, "div64_s", &[I64(i64::MIN), I64(-1)]),
        Trap::IntegerOverflow
    );
    assert_eq!(
        call(&mut i, "shl", &[I32(1), I32(33)]),
        [I32(2)],
        "shift count is mod 32"
    );
    assert_eq!(call(&mut i, "shr_s", &[I32(-8), I32(1)]), [I32(-4)]);
    assert_eq!(
        call(&mut i, "rotl", &[I32(0x8000_0001u32 as i32), I32(1)]),
        [I32(3)]
    );
    assert_eq!(call(&mut i, "clz", &[I32(1)]), [I32(31)]);
    assert_eq!(call(&mut i, "clz", &[I32(0)]), [I32(32)]);
    assert_eq!(call(&mut i, "popcnt64", &[I64(-1)]), [I64(64)]);
    assert_eq!(call(&mut i, "ext8", &[I32(0x80)]), [I32(-128)]);
    assert_eq!(call(&mut i, "wrap", &[I64(0x1_0000_0005)]), [I32(5)]);
    assert_eq!(call(&mut i, "extend_u", &[I32(-1)]), [I64(0xFFFF_FFFF)]);
}

#[test]
fn float_semantics() {
    let mut i = inst(
        r#"(module
          (func (export "min") (param f64 f64) (result f64) (f64.min (local.get 0) (local.get 1)))
          (func (export "max32") (param f32 f32) (result f32) (f32.max (local.get 0) (local.get 1)))
          (func (export "nearest") (param f64) (result f64) (f64.nearest (local.get 0)))
          (func (export "sqrt") (param f64) (result f64) (f64.sqrt (local.get 0)))
          (func (export "trunc_s") (param f64) (result i32) (i32.trunc_f64_s (local.get 0)))
          (func (export "trunc_u64") (param f32) (result i64) (i64.trunc_f32_u (local.get 0)))
          (func (export "trunc_sat") (param f64) (result i32) (i32.trunc_sat_f64_s (local.get 0)))
          (func (export "convert") (param i64) (result f64) (f64.convert_i64_u (local.get 0)))
          (func (export "bits") (param f32) (result i32) (i32.reinterpret_f32 (local.get 0))))"#,
    );
    assert!(matches!(call(&mut i, "min", &[F64(f64::NAN), F64(1.0)])[0], F64(v) if v.is_nan()));
    let F64(neg0) = call(&mut i, "min", &[F64(0.0), F64(-0.0)])[0] else {
        panic!()
    };
    assert!(neg0 == 0.0 && neg0.is_sign_negative(), "min(0, -0) = -0");
    let F32(pos0) = call(&mut i, "max32", &[F32(-0.0), F32(0.0)])[0] else {
        panic!()
    };
    assert!(pos0.is_sign_positive(), "max(-0, 0) = +0");
    assert_eq!(
        call(&mut i, "nearest", &[F64(2.5)]),
        [F64(2.0)],
        "ties to even"
    );
    assert_eq!(call(&mut i, "nearest", &[F64(3.5)]), [F64(4.0)]);
    assert_eq!(call(&mut i, "sqrt", &[F64(2.25)]), [F64(1.5)]);
    assert_eq!(call(&mut i, "trunc_s", &[F64(-3.9)]), [I32(-3)]);
    assert_eq!(
        trap(&mut i, "trunc_s", &[F64(f64::NAN)]),
        Trap::InvalidConversionToInteger
    );
    assert_eq!(
        trap(&mut i, "trunc_s", &[F64(2_147_483_648.0)]),
        Trap::IntegerOverflow
    );
    assert_eq!(
        call(&mut i, "trunc_s", &[F64(-2_147_483_648.9)]),
        [I32(i32::MIN)]
    );
    assert_eq!(
        trap(&mut i, "trunc_u64", &[F32(-1.0)]),
        Trap::IntegerOverflow
    );
    assert_eq!(call(&mut i, "trunc_u64", &[F32(-0.9)]), [I64(0)]);
    assert_eq!(call(&mut i, "trunc_sat", &[F64(1e20)]), [I32(i32::MAX)]);
    assert_eq!(call(&mut i, "trunc_sat", &[F64(f64::NAN)]), [I32(0)]);
    assert_eq!(
        call(&mut i, "convert", &[I64(-1)]),
        [F64(18_446_744_073_709_551_616.0)]
    );
    assert_eq!(call(&mut i, "bits", &[F32(1.0)]), [I32(0x3F80_0000)]);
}

#[test]
fn memory_loads_stores_grow_and_bounds() {
    let mut i = inst(
        r#"(module
          (memory (export "mem") 1 3)
          (data (i32.const 16) "hello")
          (func (export "load8_s") (param i32) (result i32) (i32.load8_s (local.get 0)))
          (func (export "load16_u") (param i32) (result i32) (i32.load16_u offset=1 (local.get 0)))
          (func (export "store_load64") (param i32 i64) (result i64)
            (i64.store (local.get 0) (local.get 1)) (i64.load (local.get 0)))
          (func (export "size") (result i32) (memory.size))
          (func (export "grow") (param i32) (result i32) (memory.grow (local.get 0))))"#,
    );
    assert_eq!(&i.memory()[16..21], b"hello");
    assert_eq!(call(&mut i, "load8_s", &[I32(16)]), [I32(b'h' as i32)]);
    i.memory_mut()[100] = 0xFF;
    assert_eq!(call(&mut i, "load8_s", &[I32(100)]), [I32(-1)]);
    assert_eq!(
        call(&mut i, "load16_u", &[I32(15)]),
        [I32(0x6568)],
        "little endian 'he'"
    );
    assert_eq!(
        call(&mut i, "store_load64", &[I32(8), I64(-42)]),
        [I64(-42)]
    );
    assert_eq!(
        trap(&mut i, "load8_s", &[I32(65_536)]),
        Trap::OutOfBoundsMemoryAccess
    );
    assert_eq!(
        trap(&mut i, "store_load64", &[I32(65_530), I64(1)]),
        Trap::OutOfBoundsMemoryAccess
    );
    assert_eq!(
        trap(&mut i, "load8_s", &[I32(-1)]),
        Trap::OutOfBoundsMemoryAccess
    );
    assert_eq!(call(&mut i, "size", &[]), [I32(1)]);
    assert_eq!(call(&mut i, "grow", &[I32(2)]), [I32(1)]);
    assert_eq!(call(&mut i, "size", &[]), [I32(3)]);
    assert_eq!(call(&mut i, "grow", &[I32(1)]), [I32(-1)], "max is 3 pages");
    assert_eq!(
        call(&mut i, "load8_s", &[I32(65_536 * 2)]),
        [I32(0)],
        "grown memory is zeroed"
    );
}

#[test]
fn globals_and_start_function() {
    let mut i = inst(
        r#"(module
          (global $counter (mut i32) (i32.const 10))
          (global $k i64 (i64.const 7))
          (func $init (global.set $counter (i32.add (global.get $counter) (i32.const 5))))
          (start $init)
          (func (export "bump") (result i32)
            (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
            (global.get $counter))
          (func (export "k") (result i64) (global.get $k)))"#,
    );
    assert_eq!(
        call(&mut i, "bump", &[]),
        [I32(16)],
        "start function ran once"
    );
    assert_eq!(call(&mut i, "bump", &[]), [I32(17)]);
    assert_eq!(call(&mut i, "k", &[]), [I64(7)]);
}

#[test]
fn call_indirect_dispatch_and_traps() {
    let mut i = inst(
        r#"(module
          (type $binop (func (param i32 i32) (result i32)))
          (type $unop (func (param i32) (result i32)))
          (table 4 funcref)
          (elem (i32.const 0) $add $sub $neg)
          (func $add (type $binop) (i32.add (local.get 0) (local.get 1)))
          (func $sub (type $binop) (i32.sub (local.get 0) (local.get 1)))
          (func $neg (type $unop) (i32.sub (i32.const 0) (local.get 0)))
          (func (export "apply") (param i32 i32 i32) (result i32)
            (call_indirect (type $binop) (local.get 1) (local.get 2) (local.get 0))))"#,
    );
    assert_eq!(call(&mut i, "apply", &[I32(0), I32(5), I32(3)]), [I32(8)]);
    assert_eq!(call(&mut i, "apply", &[I32(1), I32(5), I32(3)]), [I32(2)]);
    assert_eq!(
        trap(&mut i, "apply", &[I32(2), I32(5), I32(3)]),
        Trap::IndirectCallTypeMismatch
    );
    assert_eq!(
        trap(&mut i, "apply", &[I32(3), I32(5), I32(3)]),
        Trap::UninitializedElement
    );
    assert_eq!(
        trap(&mut i, "apply", &[I32(9), I32(5), I32(3)]),
        Trap::UndefinedElement
    );
}

#[test]
fn host_imports_can_read_memory() {
    let out = Rc::new(RefCell::new(String::new()));
    let sink = Rc::clone(&out);
    let imports = Imports::new().func("env", "log", move |mem, args| {
        let (I32(p), I32(n)) = (args[0], args[1]) else {
            unreachable!()
        };
        let s = &mem[p as usize..(p + n) as usize];
        sink.borrow_mut().push_str(std::str::from_utf8(s).unwrap());
        Ok(vec![])
    });
    let mut i = inst_with(
        r#"(module
          (import "env" "log" (func $log (param i32 i32)))
          (memory 1)
          (data (i32.const 0) "Hello, wasm!")
          (func (export "main") (call $log (i32.const 0) (i32.const 12))))"#,
        imports,
    );
    call(&mut i, "main", &[]);
    assert_eq!(*out.borrow(), "Hello, wasm!");
}

#[test]
fn missing_import_is_a_link_error() {
    let bytes = wat::parse_str(r#"(module (import "env" "nope" (func)))"#).unwrap();
    let m = wasmite::decode(&bytes).unwrap();
    assert!(matches!(
        Instance::new(m, Imports::new()),
        Err(Error::Link(_))
    ));
}

#[test]
fn traps_unreachable_and_stack_overflow() {
    let mut i = inst(
        r#"(module
          (func (export "boom") unreachable)
          (func $inf (export "inf") (call $inf)))"#,
    );
    assert_eq!(trap(&mut i, "boom", &[]), Trap::Unreachable);
    assert_eq!(trap(&mut i, "inf", &[]), Trap::StackOverflow);
    // The instance is still usable after a trap.
    assert_eq!(trap(&mut i, "boom", &[]), Trap::Unreachable);
}

#[test]
fn argument_type_checking() {
    let mut i = inst(r#"(module (func (export "f") (param i32) (result i32) (local.get 0)))"#);
    assert!(matches!(i.invoke("f", &[I64(1)]), Err(Error::Usage(_))));
    assert!(matches!(i.invoke("f", &[]), Err(Error::Usage(_))));
    assert!(matches!(i.invoke("g", &[]), Err(Error::Usage(_))));
}

/// A small "real" program: bubble sort over an array in linear memory.
#[test]
fn sorts_an_array_in_memory() {
    let mut i = inst(
        r#"(module
          (memory (export "mem") 1)
          (func (export "sort") (param $ptr i32) (param $n i32)
            (local $i i32) (local $j i32) (local $a i32) (local $b i32)
            (block $outer_done
              (loop $outer
                (br_if $outer_done (i32.ge_u (local.get $i) (local.get $n)))
                (local.set $j (i32.const 0))
                (block $inner_done
                  (loop $inner
                    (br_if $inner_done
                      (i32.ge_u (local.get $j)
                                (i32.sub (i32.sub (local.get $n) (local.get $i)) (i32.const 1))))
                    (local.set $a (i32.load (i32.add (local.get $ptr) (i32.shl (local.get $j) (i32.const 2)))))
                    (local.set $b (i32.load offset=4 (i32.add (local.get $ptr) (i32.shl (local.get $j) (i32.const 2)))))
                    (if (i32.gt_s (local.get $a) (local.get $b))
                      (then
                        (i32.store (i32.add (local.get $ptr) (i32.shl (local.get $j) (i32.const 2))) (local.get $b))
                        (i32.store offset=4 (i32.add (local.get $ptr) (i32.shl (local.get $j) (i32.const 2))) (local.get $a))))
                    (local.set $j (i32.add (local.get $j) (i32.const 1)))
                    (br $inner)))
                (local.set $i (i32.add (local.get $i) (i32.const 1)))
                (br $outer)))))"#,
    );
    let input: Vec<i32> = vec![42, -7, 13, 0, 99, -100, 5, 5, 1];
    for (k, v) in input.iter().enumerate() {
        i.memory_mut()[64 + k * 4..68 + k * 4].copy_from_slice(&v.to_le_bytes());
    }
    call(&mut i, "sort", &[I32(64), I32(input.len() as i32)]);
    let got: Vec<i32> = (0..input.len())
        .map(|k| i32::from_le_bytes(i.memory()[64 + k * 4..68 + k * 4].try_into().unwrap()))
        .collect();
    let mut want = input.clone();
    want.sort();
    assert_eq!(got, want);
}

/// Deep (non-tail) recursion runs on the interpreter's own call stack, so it
/// works the same in debug and release builds and on small host threads.
#[test]
fn deep_recursion_does_not_use_host_stack() {
    let src = r#"(module
          (func $depth (export "depth") (param i32) (result i32)
            (if (result i32) (i32.eqz (local.get 0))
              (then (i32.const 0))
              (else (i32.add (i32.const 1) (call $depth (i32.sub (local.get 0) (i32.const 1))))))))"#;
    let r = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || inst(src).invoke("depth", &[I32(40_000)]))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(r.unwrap(), [I32(40_000)]);
}
