//! A minimal encoder for the WebAssembly binary format: just the sections
//! and instructions the backend emits.

use alloc::vec::Vec;

/// Value types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValType {
    I32 = 0x7f,
    I64 = 0x7e,
}

/// Appends `n` as unsigned LEB128.
pub(crate) fn uleb(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Appends `n` as signed LEB128.
pub(crate) fn sleb(out: &mut Vec<u8>, mut n: i64) {
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        let done = (n == 0 && byte & 0x40 == 0) || (n == -1 && byte & 0x40 != 0);
        if done {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn name(out: &mut Vec<u8>, s: &str) {
    uleb(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A function type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// An import.
pub(crate) enum Import {
    Func { name: &'static str, ty: u32 },
    Memory { name: &'static str, min_pages: u32 },
    Table { name: &'static str, min: u32 },
}

/// A module under construction.
#[derive(Default)]
pub(crate) struct Module {
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Type index of each defined function.
    pub funcs: Vec<u32>,
    /// Bodies, encoded (locals and code, without the size prefix).
    pub bodies: Vec<Vec<u8>>,
    /// An active element segment: table index offset and function indices.
    pub elements: Option<(u32, Vec<u32>)>,
}

impl Module {
    /// The index of a function type, added if new.
    pub fn ty(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let t = FuncType {
            params: params.to_vec(),
            results: results.to_vec(),
        };
        match self.types.iter().position(|x| *x == t) {
            Some(i) => i as u32,
            None => {
                self.types.push(t);
                (self.types.len() - 1) as u32
            }
        }
    }

    pub fn finish(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"\0asm");
        out.extend_from_slice(&1u32.to_le_bytes());

        section(&mut out, 1, |s| {
            uleb(s, self.types.len() as u64);
            for t in &self.types {
                s.push(0x60);
                uleb(s, t.params.len() as u64);
                s.extend(t.params.iter().map(|&v| v as u8));
                uleb(s, t.results.len() as u64);
                s.extend(t.results.iter().map(|&v| v as u8));
            }
        });
        section(&mut out, 2, |s| {
            uleb(s, self.imports.len() as u64);
            for import in &self.imports {
                name(s, "env");
                match *import {
                    Import::Func { name: n, ty } => {
                        name(s, n);
                        s.push(0x00);
                        uleb(s, u64::from(ty));
                    }
                    Import::Memory { name: n, min_pages } => {
                        name(s, n);
                        s.push(0x02);
                        s.push(0x00);
                        uleb(s, u64::from(min_pages));
                    }
                    Import::Table { name: n, min } => {
                        name(s, n);
                        s.push(0x01);
                        s.push(0x70); // funcref
                        s.push(0x00);
                        uleb(s, u64::from(min));
                    }
                }
            }
        });
        section(&mut out, 3, |s| {
            uleb(s, self.funcs.len() as u64);
            for &ty in &self.funcs {
                uleb(s, u64::from(ty));
            }
        });
        if let Some((offset, funcs)) = &self.elements {
            section(&mut out, 9, |s| {
                uleb(s, 1);
                // Active, table 0, offset expression, function indices.
                s.push(0x00);
                s.push(0x41);
                sleb(s, i64::from(*offset as i32));
                s.push(0x0b);
                uleb(s, funcs.len() as u64);
                for &f in funcs {
                    uleb(s, u64::from(f));
                }
            });
        }
        section(&mut out, 10, |s| {
            uleb(s, self.bodies.len() as u64);
            for body in &self.bodies {
                uleb(s, body.len() as u64);
                s.extend_from_slice(body);
            }
        });
        out
    }
}

fn section(out: &mut Vec<u8>, id: u8, f: impl FnOnce(&mut Vec<u8>)) {
    let mut body = Vec::new();
    f(&mut body);
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(&body);
}

/// Instruction encoders for a function body.
pub(crate) struct Code {
    pub bytes: Vec<u8>,
}

#[allow(dead_code)]
impl Code {
    pub fn new() -> Code {
        Code { bytes: Vec::new() }
    }

    pub fn op(&mut self, opcode: u8) -> &mut Self {
        self.bytes.push(opcode);
        self
    }

    pub fn local_get(&mut self, i: u32) -> &mut Self {
        self.bytes.push(0x20);
        uleb(&mut self.bytes, u64::from(i));
        self
    }

    pub fn local_set(&mut self, i: u32) -> &mut Self {
        self.bytes.push(0x21);
        uleb(&mut self.bytes, u64::from(i));
        self
    }

    pub fn local_tee(&mut self, i: u32) -> &mut Self {
        self.bytes.push(0x22);
        uleb(&mut self.bytes, u64::from(i));
        self
    }

    pub fn i32_const(&mut self, v: i32) -> &mut Self {
        self.bytes.push(0x41);
        sleb(&mut self.bytes, i64::from(v));
        self
    }

    pub fn i64_const(&mut self, v: i64) -> &mut Self {
        self.bytes.push(0x42);
        sleb(&mut self.bytes, v);
        self
    }

    /// A load or store with alignment (log2) and offset.
    pub fn mem(&mut self, opcode: u8, align: u32, offset: u32) -> &mut Self {
        self.bytes.push(opcode);
        uleb(&mut self.bytes, u64::from(align));
        uleb(&mut self.bytes, u64::from(offset));
        self
    }

    pub fn call(&mut self, f: u32) -> &mut Self {
        self.bytes.push(0x10);
        uleb(&mut self.bytes, u64::from(f));
        self
    }

    pub fn return_call_indirect(&mut self, ty: u32) -> &mut Self {
        self.bytes.push(0x13);
        uleb(&mut self.bytes, u64::from(ty));
        self.bytes.push(0x00);
        self
    }

    /// `if` with no result.
    pub fn if_(&mut self) -> &mut Self {
        self.bytes.extend_from_slice(&[0x04, 0x40]);
        self
    }

    pub fn else_(&mut self) -> &mut Self {
        self.bytes.push(0x05);
        self
    }

    pub fn end(&mut self) -> &mut Self {
        self.bytes.push(0x0b);
        self
    }

    pub fn ret(&mut self) -> &mut Self {
        self.bytes.push(0x0f);
        self
    }
}

// Opcodes.
pub(crate) const SELECT: u8 = 0x1b;
pub(crate) const I32_LOAD: u8 = 0x28;
pub(crate) const I64_LOAD: u8 = 0x29;
pub(crate) const I32_STORE: u8 = 0x36;
pub(crate) const I64_STORE: u8 = 0x37;
pub(crate) const I32_EQ: u8 = 0x46;
pub(crate) const I32_NE: u8 = 0x47;
pub(crate) const I32_LT_S: u8 = 0x48;
pub(crate) const I32_LT_U: u8 = 0x49;
pub(crate) const I32_GT_S: u8 = 0x4a;
pub(crate) const I32_GT_U: u8 = 0x4b;
pub(crate) const I32_LE_S: u8 = 0x4c;
pub(crate) const I32_LE_U: u8 = 0x4d;
pub(crate) const I32_GE_S: u8 = 0x4e;
pub(crate) const I32_GE_U: u8 = 0x4f;
pub(crate) const I64_EQ: u8 = 0x51;
pub(crate) const I64_NE: u8 = 0x52;
pub(crate) const I64_LT_S: u8 = 0x53;
pub(crate) const I64_LT_U: u8 = 0x54;
pub(crate) const I64_GT_S: u8 = 0x55;
pub(crate) const I64_GT_U: u8 = 0x56;
pub(crate) const I64_LE_S: u8 = 0x57;
pub(crate) const I64_LE_U: u8 = 0x58;
pub(crate) const I64_GE_S: u8 = 0x59;
pub(crate) const I64_GE_U: u8 = 0x5a;
pub(crate) const I32_CLZ: u8 = 0x67;
pub(crate) const I32_CTZ: u8 = 0x68;
pub(crate) const I32_POPCNT: u8 = 0x69;
pub(crate) const I32_ADD: u8 = 0x6a;
pub(crate) const I32_SUB: u8 = 0x6b;
pub(crate) const I32_MUL: u8 = 0x6c;
pub(crate) const I32_DIV_S: u8 = 0x6d;
pub(crate) const I32_DIV_U: u8 = 0x6e;
pub(crate) const I32_REM_S: u8 = 0x6f;
pub(crate) const I32_REM_U: u8 = 0x70;
pub(crate) const I32_AND: u8 = 0x71;
pub(crate) const I32_OR: u8 = 0x72;
pub(crate) const I32_XOR: u8 = 0x73;
pub(crate) const I32_SHL: u8 = 0x74;
pub(crate) const I32_SHR_S: u8 = 0x75;
pub(crate) const I32_SHR_U: u8 = 0x76;
pub(crate) const I32_ROTL: u8 = 0x77;
pub(crate) const I32_ROTR: u8 = 0x78;
pub(crate) const I64_CLZ: u8 = 0x79;
pub(crate) const I64_CTZ: u8 = 0x7a;
pub(crate) const I64_POPCNT: u8 = 0x7b;
pub(crate) const I64_ADD: u8 = 0x7c;
pub(crate) const I64_SUB: u8 = 0x7d;
pub(crate) const I64_MUL: u8 = 0x7e;
pub(crate) const I64_DIV_S: u8 = 0x7f;
pub(crate) const I64_DIV_U: u8 = 0x80;
pub(crate) const I64_REM_S: u8 = 0x81;
pub(crate) const I64_REM_U: u8 = 0x82;
pub(crate) const I64_AND: u8 = 0x83;
pub(crate) const I64_OR: u8 = 0x84;
pub(crate) const I64_XOR: u8 = 0x85;
pub(crate) const I64_SHL: u8 = 0x86;
pub(crate) const I64_SHR_S: u8 = 0x87;
pub(crate) const I64_SHR_U: u8 = 0x88;
pub(crate) const I64_ROTL: u8 = 0x89;
pub(crate) const I64_ROTR: u8 = 0x8a;
pub(crate) const I32_WRAP_I64: u8 = 0xa7;
pub(crate) const I64_EXTEND_I32_S: u8 = 0xac;
pub(crate) const I64_EXTEND_I32_U: u8 = 0xad;
pub(crate) const I32_EXTEND8_S: u8 = 0xc0;
pub(crate) const I32_EXTEND16_S: u8 = 0xc1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leb128() {
        let mut v = Vec::new();
        uleb(&mut v, 624485);
        assert_eq!(v, [0xe5, 0x8e, 0x26]);
        v.clear();
        sleb(&mut v, -123456);
        assert_eq!(v, [0xc0, 0xbb, 0x78]);
        v.clear();
        sleb(&mut v, 64);
        assert_eq!(v, [0xc0, 0x00]);
        v.clear();
        sleb(&mut v, -1);
        assert_eq!(v, [0x7f]);
    }
}
