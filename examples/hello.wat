;; wasmite examples/hello.wasm main
(module
  (import "env" "print_str" (func $print (param i32 i32)))
  (import "env" "print_i32" (func $print_i32 (param i32)))
  (memory 1)
  (data (i32.const 0) "Hello from wasmite! Squares:\n")
  (func (export "main") (local $i i32)
    (call $print (i32.const 0) (i32.const 29))
    (loop $l
      (call $print_i32 (i32.mul (local.get $i) (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (i32.const 5))))))
