//! The interpreter: instantiation, linking and execution.
//!
//! Values live on the operand stack as raw `u64` bits (an `i32` uses the low
//! 32 bits, an `f32` its IEEE bits). Types are only reattached at the API
//! boundary, using the function signature.

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use crate::module::{
    ConstExpr, ExportKind, FuncType, Instr, Module, ValType, BLOCK_EMPTY, BLOCK_VALTYPE,
};

const PAGE: usize = 65_536;
const MAX_PAGES: u32 = 65_536;
/// Maximum nested wasm calls before trapping with `StackOverflow`.
pub const MAX_CALL_DEPTH: usize = 50_000;

/// A typed WebAssembly value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
}

impl Value {
    fn to_bits(self) -> u64 {
        match self {
            Value::I32(v) => v as u32 as u64,
            Value::I64(v) => v as u64,
            Value::F32(v) => v.to_bits() as u64,
            Value::F64(v) => v.to_bits(),
        }
    }

    fn from_bits(bits: u64, ty: ValType) -> Self {
        match ty {
            ValType::I32 => Value::I32(bits as u32 as i32),
            ValType::I64 => Value::I64(bits as i64),
            ValType::F32 => Value::F32(f32::from_bits(bits as u32)),
            ValType::F64 => Value::F64(f64::from_bits(bits)),
        }
    }

    /// The value's type.
    pub fn ty(&self) -> ValType {
        match self {
            Value::I32(_) => ValType::I32,
            Value::I64(_) => ValType::I64,
            Value::F32(_) => ValType::F32,
            Value::F64(_) => ValType::F64,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::I32(v) => write!(f, "{v}:i32"),
            Value::I64(v) => write!(f, "{v}:i64"),
            Value::F32(v) => write!(f, "{v}:f32"),
            Value::F64(v) => write!(f, "{v}:f64"),
        }
    }
}

/// A runtime trap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trap {
    Unreachable,
    IntegerDivideByZero,
    IntegerOverflow,
    InvalidConversionToInteger,
    OutOfBoundsMemoryAccess,
    UndefinedElement,
    UninitializedElement,
    IndirectCallTypeMismatch,
    StackOverflow,
    /// Raised by a host function.
    Host(String),
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Trap::Unreachable => "unreachable",
            Trap::IntegerDivideByZero => "integer divide by zero",
            Trap::IntegerOverflow => "integer overflow",
            Trap::InvalidConversionToInteger => "invalid conversion to integer",
            Trap::OutOfBoundsMemoryAccess => "out of bounds memory access",
            Trap::UndefinedElement => "undefined element",
            Trap::UninitializedElement => "uninitialized element",
            Trap::IndirectCallTypeMismatch => "indirect call type mismatch",
            Trap::StackOverflow => "call stack exhausted",
            Trap::Host(m) => return write!(f, "host error: {m}"),
        };
        f.write_str(s)
    }
}

/// Errors from instantiation or invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The module needs an import that was not provided, or similar.
    Link(String),
    /// Wrong export name or argument types.
    Usage(String),
    /// Execution trapped.
    Trap(Trap),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Link(m) => write!(f, "link error: {m}"),
            Error::Usage(m) => write!(f, "{m}"),
            Error::Trap(t) => write!(f, "trap: {t}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Trap> for Error {
    fn from(t: Trap) -> Self {
        Error::Trap(t)
    }
}

/// Signature of a host function: it receives the instance's linear memory
/// (empty if the module has none) and the typed arguments.
pub type HostFn = Box<dyn FnMut(&mut Vec<u8>, &[Value]) -> Result<Vec<Value>, Trap>>;

/// Host functions offered to a module, keyed by `(module, name)`.
#[derive(Default)]
pub struct Imports {
    funcs: HashMap<(String, String), HostFn>,
}

impl fmt::Debug for Imports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Imports")
            .field("funcs", &self.funcs.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Imports {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a host function.
    pub fn func(
        mut self,
        module: &str,
        name: &str,
        f: impl FnMut(&mut Vec<u8>, &[Value]) -> Result<Vec<Value>, Trap> + 'static,
    ) -> Self {
        self.funcs
            .insert((module.to_string(), name.to_string()), Box::new(f));
        self
    }
}

/// A suspended caller while a callee runs.
struct Frame<'m> {
    code: &'m crate::module::Code,
    pc: usize,
    locals: Vec<u64>,
    labels: Vec<Label>,
    base: usize,
    n_results: usize,
}

#[derive(Debug, Clone, Copy)]
struct Label {
    is_loop: bool,
    start_pc: usize,
    end_pc: usize,
    height: usize,
    branch_arity: usize,
}

/// An instantiated module.
pub struct Instance {
    module: Rc<Module>,
    hosts: Vec<HostFn>,
    memory: Vec<u8>,
    max_pages: u32,
    globals: Vec<u64>,
    table: Vec<Option<u32>>,
}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Instance")
            .field("memory_bytes", &self.memory.len())
            .field("globals", &self.globals.len())
            .field("table", &self.table.len())
            .finish_non_exhaustive()
    }
}

fn eval_const(e: ConstExpr, globals: &[u64]) -> Result<u64, Error> {
    match e {
        ConstExpr::Value(v) => Ok(v),
        ConstExpr::GlobalGet(i) => globals
            .get(i as usize)
            .copied()
            .ok_or_else(|| Error::Link(format!("constant expression uses unknown global {i}"))),
    }
}

impl Instance {
    /// Links imports, allocates memory/table/globals, applies data and
    /// element segments, and runs the start function.
    pub fn new(module: Module, mut imports: Imports) -> Result<Self, Error> {
        let mut hosts = Vec::with_capacity(module.imports.len());
        for imp in &module.imports {
            let f = imports
                .funcs
                .remove(&(imp.module.clone(), imp.name.clone()))
                .ok_or_else(|| {
                    Error::Link(format!("missing import {}.{}", imp.module, imp.name))
                })?;
            hosts.push(f);
        }
        let mut globals = Vec::with_capacity(module.globals.len());
        for g in &module.globals {
            let v = eval_const(g.init, &globals)?;
            globals.push(v);
        }
        let (memory, max_pages) = match module.memory {
            Some(l) => {
                if l.min > MAX_PAGES {
                    return Err(Error::Link("memory too large".into()));
                }
                (
                    vec![0u8; l.min as usize * PAGE],
                    l.max.unwrap_or(MAX_PAGES).min(MAX_PAGES),
                )
            }
            None => (Vec::new(), 0),
        };
        let table = vec![None; module.table.map(|t| t.min as usize).unwrap_or(0)];
        let mut inst = Instance {
            module: Rc::new(module),
            hosts,
            memory,
            max_pages,
            globals,
            table,
        };
        let module = Rc::clone(&inst.module);
        let total_funcs = module.imports.len() + module.funcs.len();
        for e in &module.elems {
            let off = eval_const(e.offset, &inst.globals)? as u32 as usize;
            if off + e.funcs.len() > inst.table.len() {
                return Err(Error::Trap(Trap::OutOfBoundsMemoryAccess));
            }
            for (i, &f) in e.funcs.iter().enumerate() {
                if f as usize >= total_funcs {
                    return Err(Error::Link(format!(
                        "element refers to unknown function {f}"
                    )));
                }
                inst.table[off + i] = Some(f);
            }
        }
        for d in &module.data {
            let off = eval_const(d.offset, &inst.globals)? as u32 as usize;
            let end = off
                .checked_add(d.bytes.len())
                .filter(|&e| e <= inst.memory.len())
                .ok_or(Error::Trap(Trap::OutOfBoundsMemoryAccess))?;
            inst.memory[off..end].copy_from_slice(&d.bytes);
        }
        if let Some(start) = module.start {
            inst.call(start, Vec::new())?;
        }
        Ok(inst)
    }

    /// Calls an exported function by name.
    pub fn invoke(&mut self, name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
        let idx = self
            .module
            .exports
            .iter()
            .find_map(|(n, k)| match k {
                ExportKind::Func(i) if n == name => Some(*i),
                _ => None,
            })
            .ok_or_else(|| Error::Usage(format!("no exported function named {name:?}")))?;
        let ty = self.func_type(idx).clone();
        if args.len() != ty.params.len() || args.iter().zip(&ty.params).any(|(a, t)| a.ty() != *t) {
            return Err(Error::Usage(format!(
                "{name} expects {:?}, got {:?}",
                ty.params,
                args.iter().map(Value::ty).collect::<Vec<_>>()
            )));
        }
        let raw = self.call(idx, args.iter().map(|a| a.to_bits()).collect())?;
        Ok(raw
            .into_iter()
            .zip(&ty.results)
            .map(|(b, t)| Value::from_bits(b, *t))
            .collect())
    }

    /// Signature of an exported function.
    pub fn export_type(&self, name: &str) -> Option<&FuncType> {
        self.module.exports.iter().find_map(|(n, k)| match k {
            ExportKind::Func(i) if n == name => Some(self.func_type(*i)),
            _ => None,
        })
    }

    /// The instance's linear memory.
    pub fn memory(&self) -> &[u8] {
        &self.memory
    }

    /// Mutable access to linear memory.
    pub fn memory_mut(&mut self) -> &mut [u8] {
        &mut self.memory
    }

    /// Current value of a global, by index.
    pub fn global(&self, idx: u32) -> Option<Value> {
        let g = self.module.globals.get(idx as usize)?;
        Some(Value::from_bits(self.globals[idx as usize], g.ty))
    }

    fn func_type(&self, f: u32) -> &FuncType {
        let m = &self.module;
        let n_imp = m.imports.len();
        let ty = if (f as usize) < n_imp {
            m.imports[f as usize].type_idx
        } else {
            m.funcs[f as usize - n_imp]
        };
        &m.types[ty as usize]
    }

    fn call(&mut self, f: u32, args: Vec<u64>) -> Result<Vec<u64>, Trap> {
        let module = Rc::clone(&self.module);
        let n_imp = module.imports.len();
        let ty = self.func_type(f).clone();
        if (f as usize) < n_imp {
            let typed: Vec<Value> = args
                .iter()
                .zip(&ty.params)
                .map(|(b, t)| Value::from_bits(*b, *t))
                .collect();
            let out = (self.hosts[f as usize])(&mut self.memory, &typed)?;
            if out.len() != ty.results.len()
                || out.iter().zip(&ty.results).any(|(v, t)| v.ty() != *t)
            {
                return Err(Trap::Host("host function returned wrong types".into()));
            }
            return Ok(out.into_iter().map(Value::to_bits).collect());
        }
        self.execute(&module, f, args)
    }

    /// Calls a host function with raw arguments.
    fn call_host(&mut self, f: u32, args: &[u64]) -> Result<Vec<u64>, Trap> {
        let ty = self.func_type(f).clone();
        let typed: Vec<Value> = args
            .iter()
            .zip(&ty.params)
            .map(|(b, t)| Value::from_bits(*b, *t))
            .collect();
        let out = (self.hosts[f as usize])(&mut self.memory, &typed)?;
        if out.len() != ty.results.len() || out.iter().zip(&ty.results).any(|(v, t)| v.ty() != *t) {
            return Err(Trap::Host("host function returned wrong types".into()));
        }
        Ok(out.into_iter().map(Value::to_bits).collect())
    }

    fn block_arity(&self, module: &Module, bt: u64) -> (usize, usize) {
        if bt == BLOCK_EMPTY {
            (0, 0)
        } else if bt & BLOCK_VALTYPE != 0 {
            (0, 1)
        } else {
            let t = &module.types[bt as usize];
            (t.params.len(), t.results.len())
        }
    }

    fn mem_addr(&self, base: u64, offset: u32, size: usize) -> Result<usize, Trap> {
        let ea = (base as u32 as u64) + offset as u64;
        let end = ea + size as u64;
        if end > self.memory.len() as u64 {
            return Err(Trap::OutOfBoundsMemoryAccess);
        }
        Ok(ea as usize)
    }

    fn load<const N: usize>(&self, base: u64, offset: u32) -> Result<[u8; N], Trap> {
        let a = self.mem_addr(base, offset, N)?;
        Ok(self.memory[a..a + N].try_into().unwrap())
    }

    fn store(&mut self, base: u64, offset: u32, bytes: &[u8]) -> Result<(), Trap> {
        let a = self.mem_addr(base, offset, bytes.len())?;
        self.memory[a..a + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    /// Runs defined function `f` to completion.
    ///
    /// Wasm-to-wasm calls do not recurse on the Rust stack: the interpreter
    /// keeps its own call stack (`frames`), so deep wasm recursion is bounded
    /// by [`MAX_CALL_DEPTH`] rather than by the host thread's stack size.
    fn execute(&mut self, module: &Module, f: u32, args: Vec<u64>) -> Result<Vec<u64>, Trap> {
        let n_imp = module.imports.len();
        let mut st: Vec<u64> = Vec::with_capacity(64);
        let mut frames: Vec<Frame> = Vec::new();

        // State of the currently executing function.
        let mut code = &module.code[f as usize - n_imp];
        let mut body = &code.body;
        let mut locals = args;
        locals.resize(locals.len() + code.locals.len(), 0);
        let mut labels: Vec<Label> = Vec::with_capacity(8);
        let mut pc = 0usize;
        let mut base = 0usize;
        let mut n_results = self.func_type(f).results.len();

        macro_rules! pop {
            () => {
                st.pop()
                    .expect("operand stack underflow (module not validated)")
            };
        }
        // Returns from the current function: hands its results to the caller
        // frame, or out of `execute` when the outermost call finishes.
        macro_rules! do_return {
            () => {{
                let results = st.split_off(st.len() - n_results);
                st.truncate(base);
                match frames.pop() {
                    None => return Ok(results),
                    Some(fr) => {
                        code = fr.code;
                        body = &code.body;
                        locals = fr.locals;
                        labels = fr.labels;
                        pc = fr.pc + 1;
                        base = fr.base;
                        n_results = fr.n_results;
                        st.extend_from_slice(&results);
                        continue;
                    }
                }
            }};
        }
        // Enters defined function `$f` with its arguments already on `st`.
        macro_rules! do_call {
            ($f:expr) => {{
                let f = $f;
                let ty = self.func_type(f);
                let n_params = ty.params.len();
                let callee_results = ty.results.len();
                if (f as usize) < n_imp {
                    let args = st.split_off(st.len() - n_params);
                    let out = self.call_host(f, &args)?;
                    st.extend_from_slice(&out);
                } else {
                    if frames.len() >= MAX_CALL_DEPTH {
                        return Err(Trap::StackOverflow);
                    }
                    let callee = &module.code[f as usize - n_imp];
                    let mut new_locals = st.split_off(st.len() - n_params);
                    new_locals.resize(n_params + callee.locals.len(), 0);
                    frames.push(Frame {
                        code,
                        pc,
                        locals: std::mem::replace(&mut locals, new_locals),
                        labels: std::mem::take(&mut labels),
                        base,
                        n_results,
                    });
                    code = callee;
                    body = &code.body;
                    pc = 0;
                    base = st.len();
                    n_results = callee_results;
                    continue;
                }
            }};
        }
        macro_rules! un {
            ($t:ty, $f:expr) => {{
                let a = pop!() as $t;
                let r: $t = $f(a);
                st.push(r as u64);
            }};
        }
        macro_rules! bin32 {
            ($f:expr) => {{
                let b = pop!() as u32;
                let a = pop!() as u32;
                let r: u32 = $f(a, b);
                st.push(r as u64);
            }};
        }
        macro_rules! bin64 {
            ($f:expr) => {{
                let b = pop!();
                let a = pop!();
                let r: u64 = $f(a, b);
                st.push(r);
            }};
        }
        macro_rules! cmp32 {
            ($f:expr) => {{
                let b = pop!() as u32;
                let a = pop!() as u32;
                st.push($f(a, b) as u64);
            }};
        }
        macro_rules! cmp64 {
            ($f:expr) => {{
                let b = pop!();
                let a = pop!();
                st.push($f(a, b) as u64);
            }};
        }
        macro_rules! f32bin {
            ($f:expr) => {{
                let b = f32::from_bits(pop!() as u32);
                let a = f32::from_bits(pop!() as u32);
                let r: f32 = $f(a, b);
                st.push(r.to_bits() as u64);
            }};
        }
        macro_rules! f64bin {
            ($f:expr) => {{
                let b = f64::from_bits(pop!());
                let a = f64::from_bits(pop!());
                let r: f64 = $f(a, b);
                st.push(r.to_bits());
            }};
        }
        macro_rules! f32un {
            ($f:expr) => {{
                let a = f32::from_bits(pop!() as u32);
                let r: f32 = $f(a);
                st.push(r.to_bits() as u64);
            }};
        }
        macro_rules! f64un {
            ($f:expr) => {{
                let a = f64::from_bits(pop!());
                let r: f64 = $f(a);
                st.push(r.to_bits());
            }};
        }
        macro_rules! f32cmp {
            ($f:expr) => {{
                let b = f32::from_bits(pop!() as u32);
                let a = f32::from_bits(pop!() as u32);
                st.push($f(a, b) as u64);
            }};
        }
        macro_rules! f64cmp {
            ($f:expr) => {{
                let b = f64::from_bits(pop!());
                let a = f64::from_bits(pop!());
                st.push($f(a, b) as u64);
            }};
        }

        loop {
            let Instr { op, a, b, c } = body[pc];
            match op {
                0x00 => return Err(Trap::Unreachable),
                0x01 => {}
                0x02 | 0x03 => {
                    let (params, results) = self.block_arity(module, b);
                    labels.push(Label {
                        is_loop: op == 0x03,
                        start_pc: pc,
                        end_pc: a as usize,
                        height: st.len() - params,
                        branch_arity: if op == 0x03 { params } else { results },
                    });
                }
                0x04 => {
                    let cond = pop!() as u32;
                    let (params, results) = self.block_arity(module, b);
                    labels.push(Label {
                        is_loop: false,
                        start_pc: pc,
                        end_pc: a as usize,
                        height: st.len() - params,
                        branch_arity: results,
                    });
                    if cond == 0 {
                        // Jump to the instruction after `else`, or to `end`.
                        pc = if c != u32::MAX {
                            c as usize
                        } else {
                            a as usize - 1
                        };
                    }
                }
                0x05 => {
                    // Reached the end of the `then` arm: skip the `else` arm.
                    pc = a as usize - 1;
                }
                0x0B => {
                    if labels.pop().is_none() {
                        // End of the function body.
                        do_return!();
                    }
                }
                0x0C..=0x0E => {
                    let depth = match op {
                        0x0C => a as usize,
                        0x0D => {
                            if pop!() as u32 == 0 {
                                pc += 1;
                                continue;
                            }
                            a as usize
                        }
                        _ => {
                            let i = pop!() as u32 as usize;
                            let (targets, default) = &code.br_tables[a as usize];
                            *targets.get(i).unwrap_or(default) as usize
                        }
                    };
                    if depth >= labels.len() {
                        // Branch to the function's outermost block = return.
                        do_return!();
                    }
                    let target = labels[labels.len() - 1 - depth];
                    let vals = st.split_off(st.len() - target.branch_arity);
                    st.truncate(target.height);
                    st.extend_from_slice(&vals);
                    if target.is_loop {
                        labels.truncate(labels.len() - depth);
                        pc = target.start_pc + 1;
                    } else {
                        labels.truncate(labels.len() - 1 - depth);
                        pc = target.end_pc + 1;
                    }
                    continue;
                }
                0x0F => do_return!(),
                0x10 => do_call!(a),
                0x11 => {
                    let i = pop!() as u32 as usize;
                    let f = match self.table.get(i) {
                        None => return Err(Trap::UndefinedElement),
                        Some(None) => return Err(Trap::UninitializedElement),
                        Some(Some(f)) => *f,
                    };
                    if *self.func_type(f) != module.types[a as usize] {
                        return Err(Trap::IndirectCallTypeMismatch);
                    }
                    do_call!(f);
                }
                0x1A => {
                    pop!();
                }
                0x1B => {
                    let cond = pop!() as u32;
                    let v2 = pop!();
                    let v1 = pop!();
                    st.push(if cond != 0 { v1 } else { v2 });
                }
                0x20 => st.push(locals[a as usize]),
                0x21 => locals[a as usize] = pop!(),
                0x22 => locals[a as usize] = *st.last().unwrap(),
                0x23 => st.push(self.globals[a as usize]),
                0x24 => self.globals[a as usize] = pop!(),

                // Loads.
                0x28 => {
                    let v = u32::from_le_bytes(self.load::<4>(pop!(), a)?);
                    st.push(v as u64);
                }
                0x29 => {
                    let base = pop!();
                    st.push(u64::from_le_bytes(self.load::<8>(base, a)?));
                }
                0x2A => {
                    let v = u32::from_le_bytes(self.load::<4>(pop!(), a)?);
                    st.push(v as u64);
                }
                0x2B => {
                    let base = pop!();
                    st.push(u64::from_le_bytes(self.load::<8>(base, a)?));
                }
                0x2C => {
                    let base = pop!();
                    st.push(i8::from_le_bytes(self.load::<1>(base, a)?) as i32 as u32 as u64);
                }
                0x2D => {
                    let base = pop!();
                    st.push(self.load::<1>(base, a)?[0] as u64);
                }
                0x2E => {
                    let base = pop!();
                    st.push(i16::from_le_bytes(self.load::<2>(base, a)?) as i32 as u32 as u64);
                }
                0x2F => {
                    let base = pop!();
                    st.push(u16::from_le_bytes(self.load::<2>(base, a)?) as u64);
                }
                0x30 => {
                    let base = pop!();
                    st.push(i8::from_le_bytes(self.load::<1>(base, a)?) as i64 as u64);
                }
                0x31 => {
                    let base = pop!();
                    st.push(self.load::<1>(base, a)?[0] as u64);
                }
                0x32 => {
                    let base = pop!();
                    st.push(i16::from_le_bytes(self.load::<2>(base, a)?) as i64 as u64);
                }
                0x33 => {
                    let base = pop!();
                    st.push(u16::from_le_bytes(self.load::<2>(base, a)?) as u64);
                }
                0x34 => {
                    let base = pop!();
                    st.push(i32::from_le_bytes(self.load::<4>(base, a)?) as i64 as u64);
                }
                0x35 => {
                    let base = pop!();
                    st.push(u32::from_le_bytes(self.load::<4>(base, a)?) as u64);
                }

                // Stores.
                0x36..=0x3E => {
                    let v = pop!();
                    let base = pop!();
                    match op {
                        0x36 | 0x38 => self.store(base, a, &(v as u32).to_le_bytes())?,
                        0x37 | 0x39 => self.store(base, a, &v.to_le_bytes())?,
                        0x3A | 0x3C => self.store(base, a, &[v as u8])?,
                        0x3B | 0x3D => self.store(base, a, &(v as u16).to_le_bytes())?,
                        _ => self.store(base, a, &(v as u32).to_le_bytes())?,
                    }
                }
                0x3F => st.push((self.memory.len() / PAGE) as u64),
                0x40 => {
                    let delta = pop!() as u32;
                    let old = (self.memory.len() / PAGE) as u32;
                    match old
                        .checked_add(delta)
                        .filter(|&n| n <= self.max_pages && module.memory.is_some())
                    {
                        Some(new) => {
                            self.memory.resize(new as usize * PAGE, 0);
                            st.push(old as u64);
                        }
                        None => st.push(u32::MAX as u64),
                    }
                }
                0x41..=0x44 => st.push(b),

                // i32 comparisons.
                0x45 => un!(u32, |a: u32| (a == 0) as u32),
                0x46 => cmp32!(|a, b| a == b),
                0x47 => cmp32!(|a, b| a != b),
                0x48 => cmp32!(|a: u32, b: u32| (a as i32) < (b as i32)),
                0x49 => cmp32!(|a, b| a < b),
                0x4A => cmp32!(|a: u32, b: u32| (a as i32) > (b as i32)),
                0x4B => cmp32!(|a, b| a > b),
                0x4C => cmp32!(|a: u32, b: u32| (a as i32) <= (b as i32)),
                0x4D => cmp32!(|a, b| a <= b),
                0x4E => cmp32!(|a: u32, b: u32| (a as i32) >= (b as i32)),
                0x4F => cmp32!(|a, b| a >= b),

                // i64 comparisons.
                0x50 => {
                    let v = pop!();
                    st.push((v == 0) as u64);
                }
                0x51 => cmp64!(|a, b| a == b),
                0x52 => cmp64!(|a, b| a != b),
                0x53 => cmp64!(|a: u64, b: u64| (a as i64) < (b as i64)),
                0x54 => cmp64!(|a, b| a < b),
                0x55 => cmp64!(|a: u64, b: u64| (a as i64) > (b as i64)),
                0x56 => cmp64!(|a, b| a > b),
                0x57 => cmp64!(|a: u64, b: u64| (a as i64) <= (b as i64)),
                0x58 => cmp64!(|a, b| a <= b),
                0x59 => cmp64!(|a: u64, b: u64| (a as i64) >= (b as i64)),
                0x5A => cmp64!(|a, b| a >= b),

                // f32 / f64 comparisons.
                0x5B => f32cmp!(|a, b| a == b),
                0x5C => f32cmp!(|a, b| a != b),
                0x5D => f32cmp!(|a, b| a < b),
                0x5E => f32cmp!(|a, b| a > b),
                0x5F => f32cmp!(|a, b| a <= b),
                0x60 => f32cmp!(|a, b| a >= b),
                0x61 => f64cmp!(|a, b| a == b),
                0x62 => f64cmp!(|a, b| a != b),
                0x63 => f64cmp!(|a, b| a < b),
                0x64 => f64cmp!(|a, b| a > b),
                0x65 => f64cmp!(|a, b| a <= b),
                0x66 => f64cmp!(|a, b| a >= b),

                // i32 arithmetic.
                0x67 => un!(u32, |a: u32| a.leading_zeros()),
                0x68 => un!(u32, |a: u32| a.trailing_zeros()),
                0x69 => un!(u32, |a: u32| a.count_ones()),
                0x6A => bin32!(|a: u32, b| a.wrapping_add(b)),
                0x6B => bin32!(|a: u32, b| a.wrapping_sub(b)),
                0x6C => bin32!(|a: u32, b| a.wrapping_mul(b)),
                0x6D..=0x70 => {
                    let b = pop!() as u32;
                    let a = pop!() as u32;
                    if b == 0 {
                        return Err(Trap::IntegerDivideByZero);
                    }
                    let r = match op {
                        0x6D => {
                            if a as i32 == i32::MIN && b as i32 == -1 {
                                return Err(Trap::IntegerOverflow);
                            }
                            ((a as i32) / (b as i32)) as u32
                        }
                        0x6E => a / b,
                        0x6F => (a as i32).wrapping_rem(b as i32) as u32,
                        _ => a % b,
                    };
                    st.push(r as u64);
                }
                0x71 => bin32!(|a: u32, b| a & b),
                0x72 => bin32!(|a: u32, b| a | b),
                0x73 => bin32!(|a: u32, b| a ^ b),
                0x74 => bin32!(|a: u32, b: u32| a.wrapping_shl(b)),
                0x75 => bin32!(|a: u32, b: u32| (a as i32).wrapping_shr(b) as u32),
                0x76 => bin32!(|a: u32, b: u32| a.wrapping_shr(b)),
                0x77 => bin32!(|a: u32, b: u32| a.rotate_left(b % 32)),
                0x78 => bin32!(|a: u32, b: u32| a.rotate_right(b % 32)),

                // i64 arithmetic.
                0x79 => un!(u64, |a: u64| a.leading_zeros() as u64),
                0x7A => un!(u64, |a: u64| a.trailing_zeros() as u64),
                0x7B => un!(u64, |a: u64| a.count_ones() as u64),
                0x7C => bin64!(|a: u64, b| a.wrapping_add(b)),
                0x7D => bin64!(|a: u64, b| a.wrapping_sub(b)),
                0x7E => bin64!(|a: u64, b| a.wrapping_mul(b)),
                0x7F..=0x82 => {
                    let b = pop!();
                    let a = pop!();
                    if b == 0 {
                        return Err(Trap::IntegerDivideByZero);
                    }
                    let r = match op {
                        0x7F => {
                            if a as i64 == i64::MIN && b as i64 == -1 {
                                return Err(Trap::IntegerOverflow);
                            }
                            ((a as i64) / (b as i64)) as u64
                        }
                        0x80 => a / b,
                        0x81 => (a as i64).wrapping_rem(b as i64) as u64,
                        _ => a % b,
                    };
                    st.push(r);
                }
                0x83 => bin64!(|a: u64, b| a & b),
                0x84 => bin64!(|a: u64, b| a | b),
                0x85 => bin64!(|a: u64, b| a ^ b),
                0x86 => bin64!(|a: u64, b: u64| a.wrapping_shl(b as u32)),
                0x87 => bin64!(|a: u64, b: u64| (a as i64).wrapping_shr(b as u32) as u64),
                0x88 => bin64!(|a: u64, b: u64| a.wrapping_shr(b as u32)),
                0x89 => bin64!(|a: u64, b: u64| a.rotate_left((b % 64) as u32)),
                0x8A => bin64!(|a: u64, b: u64| a.rotate_right((b % 64) as u32)),

                // f32 arithmetic.
                0x8B => f32un!(|a: f32| a.abs()),
                0x8C => f32un!(|a: f32| -a),
                0x8D => f32un!(|a: f32| a.ceil()),
                0x8E => f32un!(|a: f32| a.floor()),
                0x8F => f32un!(|a: f32| a.trunc()),
                0x90 => f32un!(|a: f32| a.round_ties_even()),
                0x91 => f32un!(|a: f32| a.sqrt()),
                0x92 => f32bin!(|a, b| a + b),
                0x93 => f32bin!(|a, b| a - b),
                0x94 => f32bin!(|a, b| a * b),
                0x95 => f32bin!(|a, b| a / b),
                0x96 => f32bin!(wasm_min_f32),
                0x97 => f32bin!(wasm_max_f32),
                0x98 => f32bin!(|a: f32, b: f32| a.copysign(b)),

                // f64 arithmetic.
                0x99 => f64un!(|a: f64| a.abs()),
                0x9A => f64un!(|a: f64| -a),
                0x9B => f64un!(|a: f64| a.ceil()),
                0x9C => f64un!(|a: f64| a.floor()),
                0x9D => f64un!(|a: f64| a.trunc()),
                0x9E => f64un!(|a: f64| a.round_ties_even()),
                0x9F => f64un!(|a: f64| a.sqrt()),
                0xA0 => f64bin!(|a, b| a + b),
                0xA1 => f64bin!(|a, b| a - b),
                0xA2 => f64bin!(|a, b| a * b),
                0xA3 => f64bin!(|a, b| a / b),
                0xA4 => f64bin!(wasm_min_f64),
                0xA5 => f64bin!(wasm_max_f64),
                0xA6 => f64bin!(|a: f64, b: f64| a.copysign(b)),

                // Conversions.
                0xA7 => {
                    let v = pop!();
                    st.push(v as u32 as u64);
                }
                0xA8..=0xAB | 0xAE..=0xB1 => {
                    let raw = pop!();
                    let x = if matches!(op, 0xA8 | 0xA9 | 0xAE | 0xAF) {
                        f32::from_bits(raw as u32) as f64
                    } else {
                        f64::from_bits(raw)
                    };
                    st.push(trunc_checked(op, x)?);
                }
                0xAC => {
                    let v = pop!();
                    st.push(v as u32 as i32 as i64 as u64);
                }
                0xAD => {
                    let v = pop!();
                    st.push(v as u32 as u64);
                }
                0xB2 => un!(u64, |a: u64| (a as u32 as i32 as f32).to_bits() as u64),
                0xB3 => un!(u64, |a: u64| (a as u32 as f32).to_bits() as u64),
                0xB4 => un!(u64, |a: u64| (a as i64 as f32).to_bits() as u64),
                0xB5 => un!(u64, |a: u64| (a as f32).to_bits() as u64),
                0xB6 => un!(u64, |a: u64| (f64::from_bits(a) as f32).to_bits() as u64),
                0xB7 => un!(u64, |a: u64| (a as u32 as i32 as f64).to_bits()),
                0xB8 => un!(u64, |a: u64| (a as u32 as f64).to_bits()),
                0xB9 => un!(u64, |a: u64| (a as i64 as f64).to_bits()),
                0xBA => un!(u64, |a: u64| (a as f64).to_bits()),
                0xBB => un!(u64, |a: u64| (f32::from_bits(a as u32) as f64).to_bits()),
                // Reinterpretations are no-ops on raw bits (i32/f32 keep the low 32 bits).
                0xBC..=0xBF => {}

                // Sign extension.
                0xC0 => un!(u64, |a: u64| a as u8 as i8 as i32 as u32 as u64),
                0xC1 => un!(u64, |a: u64| a as u16 as i16 as i32 as u32 as u64),
                0xC2 => un!(u64, |a: u64| a as u8 as i8 as i64 as u64),
                0xC3 => un!(u64, |a: u64| a as u16 as i16 as i64 as u64),
                0xC4 => un!(u64, |a: u64| a as u32 as i32 as i64 as u64),

                // Saturating truncation (0xFC 0..=7): Rust's `as` already
                // saturates and maps NaN to 0, exactly as the spec requires.
                0xFC00..=0xFC07 => {
                    let raw = pop!();
                    let sub = op & 0xFF;
                    let x = if sub == 0 || sub == 1 || sub == 4 || sub == 5 {
                        f32::from_bits(raw as u32) as f64
                    } else {
                        f64::from_bits(raw)
                    };
                    let r = match sub {
                        0 | 2 => x as i32 as u32 as u64,
                        1 | 3 => x as u32 as u64,
                        4 | 6 => x as i64 as u64,
                        _ => x as u64,
                    };
                    st.push(r);
                }
                other => unreachable!("opcode 0x{other:x} accepted by decoder but not executed"),
            }
            pc += 1;
        }
    }
}

fn trunc_checked(op: u16, x: f64) -> Result<u64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    let ok = match op {
        // i32.trunc_f32_s / i32.trunc_f64_s
        0xA8 | 0xAA => (-2_147_483_648.0..2_147_483_648.0).contains(&t),
        // i32.trunc_f32_u / i32.trunc_f64_u
        0xA9 | 0xAB => t > -1.0 && t < 4_294_967_296.0,
        // i64.trunc_f32_s / i64.trunc_f64_s
        0xAE | 0xB0 => (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&t),
        // i64.trunc_f32_u / i64.trunc_f64_u
        _ => t > -1.0 && t < 18_446_744_073_709_551_616.0,
    };
    if !ok {
        return Err(Trap::IntegerOverflow);
    }
    Ok(match op {
        0xA8 | 0xAA => t as i32 as u32 as u64,
        0xA9 | 0xAB => t as u32 as u64,
        0xAE | 0xB0 => t as i64 as u64,
        _ => t as u64,
    })
}

// WebAssembly min/max: NaN if either operand is NaN, and -0 < +0.
fn wasm_min_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_negative() {
            a
        } else {
            b
        }
    } else {
        a.min(b)
    }
}
fn wasm_max_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_positive() {
            a
        } else {
            b
        }
    } else {
        a.max(b)
    }
}
fn wasm_min_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() {
            a
        } else {
            b
        }
    } else {
        a.min(b)
    }
}
fn wasm_max_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_positive() {
            a
        } else {
            b
        }
    } else {
        a.max(b)
    }
}
