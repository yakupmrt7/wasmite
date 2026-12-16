//! # wasmite
//!
//! A WebAssembly runtime written from scratch: a binary decoder and an
//! interpreter for the MVP instruction set (integer, float, control flow,
//! memory, tables, globals), plus host function imports.
//!
//! ```no_run
//! use wasmite::{Imports, Instance, Value};
//!
//! let bytes = std::fs::read("fib.wasm").unwrap();
//! let module = wasmite::decode(&bytes).unwrap();
//! let mut inst = Instance::new(module, Imports::new()).unwrap();
//! let out = inst.invoke("fib", &[Value::I32(20)]).unwrap();
//! assert_eq!(out, vec![Value::I32(6765)]);
//! ```

pub mod module;
pub mod runtime;

pub use module::{decode, DecodeError, FuncType, Module, ValType};
pub use runtime::{Error, Imports, Instance, Trap, Value};
