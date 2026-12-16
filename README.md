# wasmite

A WebAssembly runtime in Rust with no runtime dependencies. Today it's a binary decoder plus an interpreter for the MVP instruction set. The plan is to make it spec-compliant with a validator, add WASI so real programs run, and then a JIT to x86-64.

## What works today (v0.1)

- **Binary decoder** for the type, import, function, table, memory, global, export, start, element, data, code and data-count sections, with LEB128 checks and section ordering. Malformed input returns an error with a byte offset instead of panicking (fuzz-tested by truncation and byte flips).
- **Pre-resolved control flow**: every `block`/`loop`/`if` knows its `else`/`end` index after decoding, so branches are O(1) jumps.
- **Interpreter** with its own heap-allocated call stack. Deep wasm recursion doesn't consume the host thread's stack.
  - Integers: all i32/i64 arithmetic, bitwise, shifts, rotates, clz/ctz/popcnt, comparisons, sign extension.
  - Floats: f32/f64 arithmetic with WebAssembly semantics (NaN-propagating `min`/`max` with −0 < +0, ties-to-even `nearest`, `copysign`).
  - Conversions: checked truncation that traps on NaN or overflow, saturating truncation (`0xFC 0–7`), promote/demote, reinterpret.
  - Memory: all loads and stores with bounds checks, `memory.size`/`memory.grow` with max limits, data segments.
  - Control: `block`, `loop`, `if`/`else`, `br`, `br_if`, `br_table`, `return`, `call`, `call_indirect` with runtime signature checks, tables and element segments, globals, start function.
- **Traps** matching the spec's categories: unreachable, divide by zero, integer overflow, invalid conversion, out-of-bounds memory, undefined/uninitialized element, indirect call type mismatch, call stack exhausted.
- **Host functions**: imported functions are Rust closures that get access to linear memory.
- **CLI**: `wasmite file.wasm export args...`, with `env.print_*` host functions.

```sh
cargo run --release --bin wasmite -- examples/fib.wasm fib 27
cargo run --release --bin wasmite -- examples/hello.wasm main
cargo run --example assemble     # rebuild examples/*.wasm from the .wat sources
```

## Tests

```sh
cargo test --release
```

Tests are written as WebAssembly text and assembled with the `wat` crate (dev-dependency only). They cover recursion, loops, `br_table` defaults, block results, integer and float edge cases (`i32.MIN / -1`, shift masking, `min(0, -0)`, NaN conversions), memory bounds/grow/data segments, globals and start functions, `call_indirect` dispatch and all its traps, host imports that read memory, argument type checking, 40,000-deep recursion on a 256 KiB host thread, a bubble sort over linear memory, and decoder fuzzing.

## Roadmap

| # | Milestone | Status |
|---|-----------|--------|
| 1 | Decoder + MVP interpreter, host imports, traps, CLI | ✅ |
| 2 | Validator (full type checking of function bodies, per the spec algorithm) | ⬜ |
| 3 | Run the official WebAssembly spec test suite (`.wast` runner, assertions); track pass rate in CI | ⬜ |
| 4 | Remaining proposals in the core spec: bulk memory, reference types, multi-value, imported memories/tables/globals | ⬜ |
| 5 | WASI preview 1 (fd_write, args, env, clock, random, sandboxed preopened dirs) so C/Rust programs run unchanged | ⬜ |
| 6 | Faster interpreter: register-based IR, superinstructions, benchmarks (CoreMark-style workloads) | ⬜ |
| 7 | Baseline JIT to x86-64 (single-pass, executable memory, calls back into the runtime) | ⬜ |
| 8 | JIT: register allocation, bounds-check elimination with guard pages, tiering from interpreter | ⬜ |
| 9 | Fuel metering, memory limits, execution timeouts, profiler (per-function hot spots) | ⬜ |

## Layout

```
src/module.rs     binary decoder → Module (types, imports, code with resolved control flow)
src/runtime.rs    Instance: linking, memory, tables, globals, interpreter loop, traps
src/bin/          wasmite CLI
examples/         .wat sources and assembled .wasm files
```

## License

MIT, see [LICENSE](LICENSE).
