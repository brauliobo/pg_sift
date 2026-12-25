//! Safe streaming JSONB container walker & escaper drained from
//! `src/bm25/build/jsonb.c` into `#![forbid(unsafe_code)]` Rust.

use sift_host::SiftError;

use crate::wbuf_pack::json_escape_into;

const JB_CMASK: u32 = 0x0FFF_FFFF;
const JB_FSCALAR: u32 = 0x1000_0000;
const JB_FOBJECT: u32 = 0x2000_0000;

const JENTRY_OFFLENMASK: u32 = 0x0FFF_FFFF;
const JENTRY_TYPEMASK: u32 = 0x7000_0000;
const JENTRY_HAS_OFF: u32 = 0x8000_0000;
const JENTRY_ISSTRING: u32 = 0x0000_0000;
const JENTRY_ISNUMERIC: u32 = 0x1000_0000;
const JENTRY_ISBOOL_FALSE: u32 = 0x2000_0000;
const JENTRY_ISNULL: u32 = 0x4000_0000;
const JENTRY_ISCONTAINER: u32 = 0x5000_0000;

#[inline]
const fn intalign(v: i32) -> i32 {
    (v + 3) & !3
}

#[inline]
const fn jbe_advance(cur: i32, je: u32) -> i32 {
    let v = (je & JENTRY_OFFLENMASK) as i32;
    if (je & JENTRY_HAS_OFF) != 0 {
        v
    } else {
        cur + v
    }
}

/// Host I/O callbacks for `walk_jsonb_slices` (`src/bm25/build/jsonb.c`).
pub trait JsonbWalkHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError>;
    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError>;
    fn emit_numeric(&mut self, off: i32, len: i32) -> Result<(), SiftError>;
}

#[derive(Copy, Clone, Debug)]
struct JsonFrame {
    entries: i32,
    data: i32,
    count: i32,
    next: i32,
    keys: i32,
    values: i32,
    object: bool,
    scalar: bool,
}

fn read_u32<H: JsonbWalkHost>(host: &mut H, off: i32) -> Result<u32, SiftError> {
    let mut b = [0u8; 4];
    host.read_datum(off, &mut b)?;
    Ok(u32::from_ne_bytes(b))
}

fn emit_escaped_slice<H: JsonbWalkHost>(host: &mut H, off: i32, len: i32) -> Result<(), SiftError> {
    let mut raw = [0u8; 512];
    let mut esc = [0u8; 6 * 512 + 1];
    host.write_text(b"\"")?;
    let mut i = 0i32;
    while i < len {
        let take = (len - i).min(raw.len() as i32) as usize;
        host.check_interrupts()?;
        host.read_datum(off + i, &mut raw[..take])?;
        let n = json_escape_into(&raw[..take], &mut esc);
        host.write_text(&esc[..n])?;
        i += take as i32;
    }
    host.write_text(b"\"")
}

fn begin_frame<H: JsonbWalkHost>(host: &mut H, base: i32) -> Result<JsonFrame, SiftError> {
    let hdr = read_u32(host, base)?;
    let count = (hdr & JB_CMASK) as i32;
    let object = (hdr & JB_FOBJECT) != 0;
    let scalar = (hdr & JB_FSCALAR) != 0;
    let entries = base + 4;
    let data = entries + count * if object { 8 } else { 4 };
    let mut values = 0i32;
    if object {
        let mut i = count - 1;
        while i >= 0 {
            let e = read_u32(host, entries + i * 4)?;
            values += (e & JENTRY_OFFLENMASK) as i32;
            if (e & JENTRY_HAS_OFF) != 0 {
                break;
            }
            i -= 1;
        }
    }
    if !scalar {
        host.write_text(if object { b"{" } else { b"[" })?;
    }
    Ok(JsonFrame {
        entries,
        data,
        count,
        next: 0,
        keys: 0,
        values,
        object,
        scalar,
    })
}

/// Walks a sliced (possibly TOASTed) PostgreSQL JSONB binary container and emits
/// its canonical escaped text representation (`src/bm25/build/jsonb.c:json_slices`).
pub fn walk_jsonb_slices<H: JsonbWalkHost>(host: &mut H) -> Result<(), SiftError> {
    let mut stack: Vec<JsonFrame> = Vec::with_capacity(32);
    let mut f = begin_frame(host, 0)?;
    loop {
        host.check_interrupts()?;
        if f.next == f.count {
            if !f.scalar {
                host.write_text(if f.object { b"}" } else { b"]" })?;
            }
            let Some(parent) = stack.pop() else {
                break;
            };
            f = parent;
            continue;
        }
        if f.next > 0 {
            host.write_text(b", ")?;
        }
        if f.object {
            let key = read_u32(host, f.entries + f.next * 4)?;
            let off = f.keys;
            f.keys = jbe_advance(f.keys, key);
            emit_escaped_slice(host, f.data + off, f.keys - off)?;
            host.write_text(b": ")?;
        }
        let e = read_u32(
            host,
            f.entries + (f.next + if f.object { f.count } else { 0 }) * 4,
        )?;
        f.next += 1;
        let off = f.values;
        f.values = jbe_advance(f.values, e);
        let ty = e & JENTRY_TYPEMASK;
        if ty == JENTRY_ISCONTAINER {
            stack.push(f);
            f = begin_frame(host, intalign(f.data + off))?;
        } else if ty == JENTRY_ISSTRING {
            emit_escaped_slice(host, f.data + off, f.values - off)?;
        } else if ty == JENTRY_ISNUMERIC {
            let pad = intalign(f.data + off) - (f.data + off);
            host.emit_numeric(f.data + off + pad, (f.values - off) - pad)?;
        } else if ty == JENTRY_ISBOOL_FALSE {
            host.write_text(b"false")?;
        } else if ty == JENTRY_ISNULL {
            host.write_text(b"null")?;
        } else {
            host.write_text(b"true")?;
        }
    }
    Ok(())
}
