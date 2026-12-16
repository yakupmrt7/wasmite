//! `wasmite <file.wasm> <export> [args...]`
//!
//! Arguments are parsed according to the export's signature. The host
//! provides `env.print_i32(i32)`, `env.print_i64(i64)`, `env.print_f64(f64)`
//! and `env.print_str(ptr: i32, len: i32)` for modules that import them.

use std::process::ExitCode;

use wasmite::{Imports, Instance, Trap, ValType, Value};

fn host_imports() -> Imports {
    Imports::new()
        .func("env", "print_i32", |_, a| {
            println!(
                "{}",
                match a[0] {
                    Value::I32(v) => v,
                    _ => 0,
                }
            );
            Ok(vec![])
        })
        .func("env", "print_i64", |_, a| {
            println!(
                "{}",
                match a[0] {
                    Value::I64(v) => v,
                    _ => 0,
                }
            );
            Ok(vec![])
        })
        .func("env", "print_f64", |_, a| {
            println!(
                "{}",
                match a[0] {
                    Value::F64(v) => v,
                    _ => 0.0,
                }
            );
            Ok(vec![])
        })
        .func("env", "print_str", |mem, a| {
            let (Value::I32(ptr), Value::I32(len)) = (a[0], a[1]) else {
                return Err(Trap::Host("print_str expects (i32, i32)".into()));
            };
            let (ptr, len) = (ptr as u32 as usize, len as u32 as usize);
            let bytes = mem
                .get(ptr..ptr.saturating_add(len))
                .ok_or(Trap::OutOfBoundsMemoryAccess)?;
            print!("{}", String::from_utf8_lossy(bytes));
            Ok(vec![])
        })
}

fn parse_arg(s: &str, t: ValType) -> Result<Value, String> {
    let err = || format!("cannot parse {s:?} as {t:?}");
    Ok(match t {
        ValType::I32 => Value::I32(s.parse().map_err(|_| err())?),
        ValType::I64 => Value::I64(s.parse().map_err(|_| err())?),
        ValType::F32 => Value::F32(s.parse().map_err(|_| err())?),
        ValType::F64 => Value::F64(s.parse().map_err(|_| err())?),
    })
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err("usage: wasmite <file.wasm> <export> [args...]".into());
    }
    let bytes = std::fs::read(&args[0]).map_err(|e| format!("{}: {e}", args[0]))?;
    let module = wasmite::decode(&bytes).map_err(|e| e.to_string())?;
    let mut inst = Instance::new(module, host_imports()).map_err(|e| e.to_string())?;
    let ty = inst
        .export_type(&args[1])
        .ok_or_else(|| format!("no exported function {:?}", args[1]))?
        .clone();
    if ty.params.len() != args.len() - 2 {
        return Err(format!(
            "{} takes {} argument(s): {:?}",
            args[1],
            ty.params.len(),
            ty.params
        ));
    }
    let vals = args[2..]
        .iter()
        .zip(&ty.params)
        .map(|(s, t)| parse_arg(s, *t))
        .collect::<Result<Vec<_>, _>>()?;
    let out = inst.invoke(&args[1], &vals).map_err(|e| e.to_string())?;
    for v in out {
        println!("{v}");
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
