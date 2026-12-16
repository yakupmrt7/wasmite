//! Binary decoder: turns a `.wasm` file into a [`Module`].
//!
//! Function bodies are decoded once into a flat `Vec<Instr>`, and every
//! `block`/`loop`/`if` gets the index of its matching `else`/`end` resolved
//! up front, so branches at run time are O(1) jumps instead of scans.

use std::fmt;

/// A value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
}

/// A function signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// A decoded instruction. `op` is the opcode (`0xFC00 | sub` for the `0xFC`
/// prefix); `a` and `b` hold immediates, whose meaning depends on the opcode:
///
/// - block/loop/if: `a` = index of the matching `end`, `b` = block type
///   (`u64::MAX` for empty, `0x8000_0000 | valtype` for a single result,
///   otherwise a type index); `if` also stores its `else` index in `c`
/// - br/br_if: `a` = label depth; br_table: `a` = index into `br_tables`
/// - loads/stores: `a` = static offset
/// - consts: `b` = raw bits
/// - locals/globals/calls: `a` = index
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instr {
    pub op: u16,
    pub a: u32,
    pub b: u64,
    pub c: u32,
}

/// A decoded function body.
#[derive(Debug, Clone)]
pub struct Code {
    /// Declared locals (not counting parameters).
    pub locals: Vec<ValType>,
    pub body: Vec<Instr>,
    /// Targets for `br_table` instructions in this body.
    pub br_tables: Vec<(Vec<u32>, u32)>,
}

/// An imported function.
#[derive(Debug, Clone)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub type_idx: u32,
}

/// What an export refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Func(u32),
    Table(u32),
    Memory(u32),
    Global(u32),
}

/// Size limits of a memory or table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}

/// A global definition.
#[derive(Debug, Clone)]
pub struct Global {
    pub ty: ValType,
    pub mutable: bool,
    pub init: ConstExpr,
}

/// A constant initializer expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstExpr {
    /// A literal with its raw bits.
    Value(u64),
    /// `global.get` of an (imported) global.
    GlobalGet(u32),
}

/// An active element segment for table 0.
#[derive(Debug, Clone)]
pub struct Elem {
    pub offset: ConstExpr,
    pub funcs: Vec<u32>,
}

/// An active data segment for memory 0.
#[derive(Debug, Clone)]
pub struct Data {
    pub offset: ConstExpr,
    pub bytes: Vec<u8>,
}

/// A decoded module.
#[derive(Debug, Clone, Default)]
pub struct Module {
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Type index of each defined (non-imported) function.
    pub funcs: Vec<u32>,
    pub table: Option<Limits>,
    pub memory: Option<Limits>,
    pub globals: Vec<Global>,
    pub exports: Vec<(String, ExportKind)>,
    pub start: Option<u32>,
    pub elems: Vec<Elem>,
    pub data: Vec<Data>,
    pub code: Vec<Code>,
}

/// Why a module failed to decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "decode error at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for DecodeError {}

type Result<T> = std::result::Result<T, DecodeError>;

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn err<T>(&self, msg: impl Into<String>) -> Result<T> {
        Err(DecodeError {
            offset: self.pos,
            message: msg.into(),
        })
    }

    fn eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn byte(&mut self) -> Result<u8> {
        match self.buf.get(self.pos) {
            Some(&b) => {
                self.pos += 1;
                Ok(b)
            }
            None => self.err("unexpected end of input"),
        }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.buf.len() - self.pos < n {
            return self.err("unexpected end of input");
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn uleb(&mut self, max_bits: u32) -> Result<u64> {
        let mut result: u64 = 0;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= max_bits {
                return self.err("integer representation too long");
            }
            result |= ((b & 0x7F) as u64) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift > max_bits && (b as u64) >> (max_bits + 7 - shift) != 0 {
                    return self.err("integer too large");
                }
                return Ok(result);
            }
        }
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(self.uleb(32)? as u32)
    }

    fn sleb(&mut self, bits: u32) -> Result<i64> {
        let mut result: i64 = 0;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= bits {
                return self.err("integer representation too long");
            }
            result |= ((b & 0x7F) as i64) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && b & 0x40 != 0 {
                    result |= -1i64 << shift;
                }
                return Ok(result);
            }
        }
    }

    fn name(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        let b = self.bytes(n)?;
        match std::str::from_utf8(b) {
            Ok(s) => Ok(s.to_string()),
            Err(_) => self.err("malformed UTF-8 name"),
        }
    }

    fn valtype(&mut self) -> Result<ValType> {
        match self.byte()? {
            0x7F => Ok(ValType::I32),
            0x7E => Ok(ValType::I64),
            0x7D => Ok(ValType::F32),
            0x7C => Ok(ValType::F64),
            b => self.err(format!("unsupported value type 0x{b:02x}")),
        }
    }

    fn limits(&mut self) -> Result<Limits> {
        match self.byte()? {
            0 => Ok(Limits {
                min: self.u32()?,
                max: None,
            }),
            1 => Ok(Limits {
                min: self.u32()?,
                max: Some(self.u32()?),
            }),
            b => self.err(format!("bad limits flag {b}")),
        }
    }

    fn const_expr(&mut self) -> Result<ConstExpr> {
        let e = match self.byte()? {
            0x41 => ConstExpr::Value(self.sleb(32)? as i32 as u32 as u64),
            0x42 => ConstExpr::Value(self.sleb(64)? as u64),
            0x43 => ConstExpr::Value(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()) as u64),
            0x44 => ConstExpr::Value(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            0x23 => ConstExpr::GlobalGet(self.u32()?),
            b => return self.err(format!("unsupported constant expression opcode 0x{b:02x}")),
        };
        if self.byte()? != 0x0B {
            return self.err("constant expression must end with `end`");
        }
        Ok(e)
    }
}

/// Encodes a block type into the `b` immediate.
pub const BLOCK_EMPTY: u64 = u64::MAX;
pub const BLOCK_VALTYPE: u64 = 0x8000_0000;

/// Decodes a binary module.
pub fn decode(bytes: &[u8]) -> Result<Module> {
    let mut r = Reader { buf: bytes, pos: 0 };
    if r.bytes(4)? != b"\0asm" {
        return r.err("missing \\0asm magic");
    }
    if r.bytes(4)? != [1, 0, 0, 0] {
        return r.err("unsupported binary version");
    }
    let mut m = Module::default();
    let mut last_id = 0u8;
    while !r.eof() {
        let id = r.byte()?;
        let size = r.u32()? as usize;
        let start = r.pos;
        let body = r.bytes(size)?;
        if id != 0 {
            if id <= last_id && id != 12 {
                return Err(DecodeError {
                    offset: start,
                    message: "sections out of order or duplicated".into(),
                });
            }
            last_id = id.max(last_id);
        }
        let mut s = Reader {
            buf: &bytes[..start + size],
            pos: start,
        };
        let _ = body;
        match id {
            0 => {} // custom section: ignored
            1 => {
                for _ in 0..s.u32()? {
                    if s.byte()? != 0x60 {
                        return s.err("expected function type");
                    }
                    let np = s.u32()?;
                    let params = (0..np).map(|_| s.valtype()).collect::<Result<_>>()?;
                    let nr = s.u32()?;
                    let results = (0..nr).map(|_| s.valtype()).collect::<Result<_>>()?;
                    m.types.push(FuncType { params, results });
                }
            }
            2 => {
                for _ in 0..s.u32()? {
                    let module = s.name()?;
                    let name = s.name()?;
                    match s.byte()? {
                        0 => {
                            let type_idx = s.u32()?;
                            m.imports.push(Import {
                                module,
                                name,
                                type_idx,
                            })
                        }
                        k => {
                            return s.err(format!(
                                "import kind {k} not supported yet (only functions)"
                            ))
                        }
                    }
                }
            }
            3 => {
                for _ in 0..s.u32()? {
                    m.funcs.push(s.u32()?);
                }
            }
            4 => {
                let n = s.u32()?;
                if n > 1 {
                    return s.err("multiple tables not supported");
                }
                if n == 1 {
                    if s.byte()? != 0x70 {
                        return s.err("only funcref tables supported");
                    }
                    m.table = Some(s.limits()?);
                }
            }
            5 => {
                let n = s.u32()?;
                if n > 1 {
                    return s.err("multiple memories not supported");
                }
                if n == 1 {
                    m.memory = Some(s.limits()?);
                }
            }
            6 => {
                for _ in 0..s.u32()? {
                    let ty = s.valtype()?;
                    let mutable = match s.byte()? {
                        0 => false,
                        1 => true,
                        _ => return s.err("bad global mutability"),
                    };
                    let init = s.const_expr()?;
                    m.globals.push(Global { ty, mutable, init });
                }
            }
            7 => {
                for _ in 0..s.u32()? {
                    let name = s.name()?;
                    let kind = s.byte()?;
                    let idx = s.u32()?;
                    let k = match kind {
                        0 => ExportKind::Func(idx),
                        1 => ExportKind::Table(idx),
                        2 => ExportKind::Memory(idx),
                        3 => ExportKind::Global(idx),
                        _ => return s.err("bad export kind"),
                    };
                    if m.exports.iter().any(|(n, _)| *n == name) {
                        return s.err(format!("duplicate export name {name:?}"));
                    }
                    m.exports.push((name, k));
                }
            }
            8 => m.start = Some(s.u32()?),
            9 => {
                for _ in 0..s.u32()? {
                    if s.u32()? != 0 {
                        return s.err("only active element segments for table 0 supported");
                    }
                    let offset = s.const_expr()?;
                    let n = s.u32()?;
                    let funcs = (0..n).map(|_| s.u32()).collect::<Result<_>>()?;
                    m.elems.push(Elem { offset, funcs });
                }
            }
            10 => {
                let n = s.u32()?;
                if n as usize != m.funcs.len() {
                    return s.err("function and code section counts differ");
                }
                for _ in 0..n {
                    let size = s.u32()? as usize;
                    let end = match s.pos.checked_add(size) {
                        Some(e) if e <= s.buf.len() => e,
                        _ => return s.err("function body extends past its section"),
                    };
                    let mut f = Reader {
                        buf: &bytes[..end],
                        pos: s.pos,
                    };
                    let code = decode_code(&mut f, &m.types)?;
                    s.pos = end;
                    m.code.push(code);
                }
            }
            11 => {
                for _ in 0..s.u32()? {
                    if s.u32()? != 0 {
                        return s.err("only active data segments for memory 0 supported");
                    }
                    let offset = s.const_expr()?;
                    let n = s.u32()? as usize;
                    let bytes = s.bytes(n)?.to_vec();
                    m.data.push(Data { offset, bytes });
                }
            }
            12 => {
                s.u32()?; // data count: only needed by bulk-memory validation
            }
            _ => return s.err(format!("unknown section id {id}")),
        }
        if id != 0 && s.pos != start + size {
            return s.err("section size mismatch");
        }
    }
    if m.code.len() != m.funcs.len() {
        return r.err("function section without matching code section");
    }
    Ok(m)
}

/// Number of bytes of the memory immediate (align, offset): returns offset.
fn memarg(r: &mut Reader<'_>) -> Result<u32> {
    let _align = r.u32()?;
    r.u32()
}

fn block_type(r: &mut Reader<'_>, types: &[FuncType]) -> Result<u64> {
    let b = r.buf.get(r.pos).copied();
    match b {
        Some(0x40) => {
            r.pos += 1;
            Ok(BLOCK_EMPTY)
        }
        Some(0x7C..=0x7F) => {
            let t = r.valtype()?;
            Ok(BLOCK_VALTYPE | t as u64)
        }
        _ => {
            let idx = r.sleb(33)?;
            if idx < 0 || idx as usize >= types.len() {
                return r.err("bad block type index");
            }
            Ok(idx as u64)
        }
    }
}

fn decode_code(r: &mut Reader<'_>, types: &[FuncType]) -> Result<Code> {
    let mut locals = Vec::new();
    for _ in 0..r.u32()? {
        let n = r.u32()?;
        let t = r.valtype()?;
        if locals.len() + n as usize > 50_000 {
            return r.err("too many locals");
        }
        locals.extend(std::iter::repeat_n(t, n as usize));
    }
    let mut body: Vec<Instr> = Vec::new();
    let mut br_tables = Vec::new();
    // Indices of open block/loop/if instructions awaiting their `end`.
    let mut open: Vec<usize> = Vec::new();
    let ins = |op: u16| Instr {
        op,
        a: 0,
        b: 0,
        c: 0,
    };

    loop {
        if r.eof() {
            return r.err("function body missing final `end`");
        }
        let op = r.byte()?;
        let mut i = ins(op as u16);
        match op {
            0x00 | 0x01 | 0x0F | 0x1A | 0x1B => {}
            0x02..=0x04 => {
                i.b = block_type(r, types)?;
                i.c = u32::MAX; // `else` index for `if`, filled in later
                open.push(body.len());
            }
            0x05 => {
                let Some(&top) = open.last() else {
                    return r.err("`else` without `if`");
                };
                if body[top].op != 0x04 || body[top].c != u32::MAX {
                    return r.err("misplaced `else`");
                }
                body[top].c = body.len() as u32;
            }
            0x0B => {
                match open.pop() {
                    Some(start) => {
                        body[start].a = body.len() as u32;
                        // `else` jumps to the end of its `if`.
                        let else_idx = body[start].c;
                        if body[start].op == 0x04 && else_idx != u32::MAX {
                            body[else_idx as usize].a = body.len() as u32;
                        }
                    }
                    None => {
                        body.push(i);
                        if !r.eof() {
                            return r.err("trailing bytes after function body");
                        }
                        break;
                    }
                }
            }
            0x0C | 0x0D => i.a = r.u32()?,
            0x0E => {
                let n = r.u32()?;
                let targets = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
                let default = r.u32()?;
                i.a = br_tables.len() as u32;
                br_tables.push((targets, default));
            }
            0x10 => i.a = r.u32()?,
            0x11 => {
                i.a = r.u32()?;
                if r.byte()? != 0 {
                    return r.err("call_indirect table index must be 0");
                }
            }
            0x1C => {
                // select with explicit types
                let n = r.u32()?;
                for _ in 0..n {
                    r.valtype()?;
                }
                i.op = 0x1B;
            }
            0x20..=0x24 => i.a = r.u32()?,
            0x28..=0x3E => i.a = memarg(r)?,
            0x3F | 0x40 => {
                if r.byte()? != 0 {
                    return r.err("memory index must be 0");
                }
            }
            0x41 => i.b = r.sleb(32)? as i32 as u32 as u64,
            0x42 => i.b = r.sleb(64)? as u64,
            0x43 => i.b = u32::from_le_bytes(r.bytes(4)?.try_into().unwrap()) as u64,
            0x44 => i.b = u64::from_le_bytes(r.bytes(8)?.try_into().unwrap()),
            0x45..=0xC4 => {}
            0xFC => {
                let sub = r.u32()?;
                if sub > 7 {
                    return r.err(format!("0xFC {sub} (bulk memory) not supported yet"));
                }
                i.op = 0xFC00 | sub as u16;
            }
            _ => return r.err(format!("unsupported opcode 0x{op:02x}")),
        }
        body.push(i);
    }
    if !open.is_empty() {
        return r.err("unclosed block");
    }
    Ok(Code {
        locals,
        body,
        br_tables,
    })
}
