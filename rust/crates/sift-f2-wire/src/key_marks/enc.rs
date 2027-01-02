//! Format 2.0–2.5 `SEC_KEY_MARKS` (`0x020D`, `"KMRK"` v1 & v2) order-preserving
//! key encoder, builder, 10% sub-granule cap, v1-only `aux_bytes`, verifier,
//! concatenator, and 256-row frame-mask pruning matching `src/col/f2/key/{enc,marks,plan}.{h,c}`
//! and `src/col/f2/scan/stride.c`.

use sift_host::SiftError;

pub const SIFT_KEY_MARKS_MAGIC: u32 = 0x4B4D_524B; // "KMRK"
pub const SIFT_KEY_MARKS_VERSION: u16 = 1;
pub const SIFT_KEY_MARKS_VERSION_V2: u16 = 2;

/// Last key of every granule follows its first.
pub const SIFT_KEY_MARKS_HAS_HI: u32 = 1;
/// No tuple of the marks was cut to `key_bytes`.
pub const SIFT_KEY_MARKS_EXACT: u32 = 2;
/// v2: 256-row sub-granule marks follow the granule marks.
pub const SIFT_KEY_MARKS_SUBGRAN: u32 = 4;
/// Sub-granule frame row stride (`SIFT_KEY_SUBGRAN_ROWS`, matches `SIFT_FRAME_ROWS`).
pub const SIFT_KEY_SUBGRAN_ROWS: u16 = 256;

pub const SIFT_KEY_COLS_MAX: usize = 8;
pub(crate) const SIFT_KEY_BYTES_MIN: u8 = 8;
pub const SIFT_KEY_BYTES_MAX: u8 = 40;

pub const SIFT_KEYCOL_DESC: u8 = 1;
pub(crate) const SIFT_KEYCOL_NULLS_FIRST: u8 = 2;
pub const SIFT_KEY_VALUE_TAG: u8 = 0x01;

sift_abi::int_enum! {
    /// Key column kind mirroring `enum SiftKeyKind` in `src/col/f2/key/marks.h`.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
    pub enum SiftKeyKind : u8 => from_u8 {
        Bool = 1,
        Int2 = 2,
        Int4 = 3,
        Int8 = 4,
        Float4 = 5,
        Float8 = 6,
        Uuid = 7,
        Numeric = 8,
        Text = 9,
    }
}

/// Key column descriptor mirroring `SiftKeyCol`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyCol {
    pub kind: u8,
    pub flags: u8,
}

impl SiftKeyCol {
    pub const fn new(kind: SiftKeyKind, desc: bool, nulls_first: bool) -> Self {
        let mut flags = 0u8;
        if desc {
            flags |= SIFT_KEYCOL_DESC;
        }
        if nulls_first {
            flags |= SIFT_KEYCOL_NULLS_FIRST;
        }
        Self { kind: kind as u8, flags }
    }
}

/// Sort key specification mirroring `SiftKeySpec`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeySpec {
    pub ncols: u8,
    pub key_bytes: u8,
    pub cols: [SiftKeyCol; SIFT_KEY_COLS_MAX],
}

impl SiftKeySpec {
    pub fn is_valid(&self) -> bool {
        if self.ncols < 1
            || usize::from(self.ncols) > SIFT_KEY_COLS_MAX
            || self.key_bytes < SIFT_KEY_BYTES_MIN
            || self.key_bytes > SIFT_KEY_BYTES_MAX
            || !self.key_bytes.is_multiple_of(8)
        {
            return false;
        }
        for i in 0..usize::from(self.ncols) {
            let c = self.cols[i];
            if SiftKeyKind::from_u8(c.kind).is_none() || (c.flags & !(SIFT_KEYCOL_DESC | SIFT_KEYCOL_NULLS_FIRST)) != 0
            {
                return false;
            }
        }
        true
    }
}

/// Typed key column value mirroring `SiftKeyVal`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SiftKeyVal<'a> {
    Null,
    Int(i64),
    Float(f64),
    Bytes(&'a [u8]),
}

struct Emit<'a> {
    out: &'a mut [u8],
    n: usize,
    trunc: bool,
    xor: u8,
}

impl<'a> Emit<'a> {
    fn new(out: &'a mut [u8]) -> Self {
        Self { out, n: 0, trunc: false, xor: 0 }
    }

    fn put(&mut self, b: u8) {
        if self.n < self.out.len() {
            self.out[self.n] = b ^ self.xor;
            self.n += 1;
        } else {
            self.trunc = true;
        }
    }

    fn put_be(&mut self, v: u64, bytes: usize) {
        for i in (0..bytes).rev() {
            self.put((v >> (8 * i)) as u8);
        }
    }
}

fn f8_key(mut d: f64) -> u64 {
    if d.is_nan() {
        return 0xFFF8_0000_0000_0000;
    }
    if d == 0.0 {
        d = 0.0;
    }
    let b = d.to_bits();
    if (b >> 63) != 0 { !b } else { b | (1u64 << 63) }
}

fn f4_key(d: f64) -> u32 {
    let mut f = d as f32;
    if f.is_nan() {
        return 0xFFC0_0000;
    }
    if f == 0.0 {
        f = 0.0;
    }
    let b = f.to_bits();
    if (b >> 31) != 0 { !b } else { b | 0x8000_0000 }
}

fn numeric_spans(p: &[u8]) -> Option<(bool, usize, usize, usize, usize)> {
    let mut i = 0usize;
    let mut neg = false;
    if i < p.len() && (p[i] == b'-' || p[i] == b'+') {
        neg = p[i] == b'-';
        i += 1;
    }
    let ip = i;
    i += p[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    let ie = i;
    let mut fp = i;
    let mut fe = i;
    if p.get(i) == Some(&b'.') {
        i += 1;
        fp = i;
        i += p[i..].iter().take_while(|b| b.is_ascii_digit()).count();
        fe = i;
    }
    if i == p.len() && (ie != ip || fe != fp) { Some((neg, ip, ie, fp, fe)) } else { None }
}

fn enc_numeric(e: &mut Emit<'_>, p: &[u8]) -> Result<(), SiftError> {
    if p == b"NaN" || p == b"Infinity" || p == b"+Infinity" || p == b"-Infinity" {
        let tag = if p == b"NaN" {
            0xF0
        } else if p[0] == b'-' {
            0x20
        } else {
            0xE0
        };
        e.put(tag);
        return Ok(());
    }
    let (neg, mut ip, mut ie, mut fp, mut fe) =
        numeric_spans(p).ok_or_else(|| SiftError::invalid("malformed numeric key value"))?;
    ip += p[ip..ie].iter().take_while(|&&b| b == b'0').count();
    while fe > fp && p[fe - 1] == b'0' {
        fe -= 1;
    }
    let exp10: i32 = if ip == ie {
        let z = p[fp..fe].iter().take_while(|&&b| b == b'0').count();
        fp += z;
        -(z as i32)
    } else {
        (ie - ip) as i32
    };
    if ip == ie && fp == fe {
        e.put(0x80);
        return Ok(());
    }
    let saved = e.xor;
    e.put(if neg { 0x40 } else { 0xC0 });
    if neg {
        e.xor ^= 0xFF;
    }
    e.put_be(u64::from((exp10 as u32).wrapping_add(0x8000_0000)), 4);
    if fe == fp {
        while ie > ip && p[ie - 1] == b'0' {
            ie -= 1;
        }
    }
    for &ch in &p[ip..ie] {
        e.put(ch - b'0' + 1);
    }
    for &ch in &p[fp..fe] {
        e.put(ch - b'0' + 1);
    }
    e.put(0x00);
    e.xor = saved;
    Ok(())
}

/// Fast inline encoder for integer key columns (`Bool`/`Int2`/`Int4`/`Int8`) used in key-mark probing.
#[inline]
pub fn encode_int_key_val(col: &SiftKeyCol, val: i64) -> Option<([u8; 9], usize)> {
    let xor = if (col.flags & SIFT_KEYCOL_DESC) != 0 { 0xFF } else { 0x00 };
    Some(match SiftKeyKind::from_u8(col.kind)? {
        SiftKeyKind::Bool => ([SIFT_KEY_VALUE_TAG, u8::from(val != 0) ^ xor, 0, 0, 0, 0, 0, 0, 0], 2),
        SiftKeyKind::Int2 => {
            let b = ((val as u16) ^ 0x8000).to_be_bytes();
            ([SIFT_KEY_VALUE_TAG, b[0] ^ xor, b[1] ^ xor, 0, 0, 0, 0, 0, 0], 3)
        }
        SiftKeyKind::Int4 => {
            let b = ((val as u32) ^ 0x8000_0000).to_be_bytes();
            ([SIFT_KEY_VALUE_TAG, b[0] ^ xor, b[1] ^ xor, b[2] ^ xor, b[3] ^ xor, 0, 0, 0, 0], 5)
        }
        SiftKeyKind::Int8 => {
            let b = ((val as u64) ^ (1u64 << 63)).to_be_bytes();
            (
                [
                    SIFT_KEY_VALUE_TAG,
                    b[0] ^ xor,
                    b[1] ^ xor,
                    b[2] ^ xor,
                    b[3] ^ xor,
                    b[4] ^ xor,
                    b[5] ^ xor,
                    b[6] ^ xor,
                    b[7] ^ xor,
                ],
                9,
            )
        }
        _ => return None,
    })
}

/// Encodes one key column value into `dst`, returning `None` if the column kind or value is unsupported.
pub fn encode_key_val_opt(col: &SiftKeyCol, val: SiftKeyVal<'_>, dst: &mut [u8]) -> Option<(usize, bool)> {
    let kind = SiftKeyKind::from_u8(col.kind)?;
    let mut e = Emit::new(dst);
    match val {
        SiftKeyVal::Null => {
            let null_tag = if (col.flags & SIFT_KEYCOL_NULLS_FIRST) != 0 { 0x00 } else { 0x02 };
            e.put(null_tag);
        }
        _ => {
            e.put(SIFT_KEY_VALUE_TAG);
            e.xor = if (col.flags & SIFT_KEYCOL_DESC) != 0 { 0xFF } else { 0x00 };
            match (kind, val) {
                (SiftKeyKind::Bool, SiftKeyVal::Int(i)) => e.put(u8::from(i != 0)),
                (SiftKeyKind::Int2, SiftKeyVal::Int(i)) => {
                    e.put_be(u64::from((i as u16) ^ 0x8000), 2);
                }
                (SiftKeyKind::Int4, SiftKeyVal::Int(i)) => {
                    e.put_be(u64::from((i as u32) ^ 0x8000_0000), 4);
                }
                (SiftKeyKind::Int8, SiftKeyVal::Int(i)) => {
                    e.put_be((i as u64) ^ (1u64 << 63), 8);
                }
                (SiftKeyKind::Float4, SiftKeyVal::Float(f)) => {
                    e.put_be(u64::from(f4_key(f)), 4);
                }
                (SiftKeyKind::Float8, SiftKeyVal::Float(f)) => {
                    e.put_be(f8_key(f), 8);
                }
                (SiftKeyKind::Uuid, SiftKeyVal::Bytes(b)) => {
                    if b.len() != 16 {
                        return None;
                    }
                    for &byte in b {
                        e.put(byte);
                    }
                }
                (SiftKeyKind::Numeric, SiftKeyVal::Bytes(b)) => {
                    if enc_numeric(&mut e, b).is_err() {
                        return None;
                    }
                }
                (SiftKeyKind::Text, SiftKeyVal::Bytes(b)) => {
                    for &byte in b {
                        e.put(byte);
                        if byte == 0 {
                            e.put(0xFF);
                        }
                    }
                    e.put(0x00);
                    e.put(0x01);
                }
                _ => return None,
            }
        }
    }
    Some((e.n, e.trunc))
}

/// Encodes one key column value into `out` (`sift_key_enc_val`), returning `(bytes_written, truncated)`.
pub fn encode_key_val(col: &SiftKeyCol, val: SiftKeyVal<'_>, out: &mut [u8]) -> Result<(usize, bool), SiftError> {
    let kind =
        SiftKeyKind::from_u8(col.kind).ok_or_else(|| SiftError::invalid(format!("invalid key kind {}", col.kind)))?;
    if let (SiftKeyKind::Uuid, SiftKeyVal::Bytes(b)) = (kind, val)
        && b.len() != 16
    {
        return Err(SiftError::invalid(format!("a uuid key value is 16 bytes, not {}", b.len())));
    }
    encode_key_val_opt(col, val, out)
        .ok_or_else(|| SiftError::invalid(format!("key value variant does not match kind {kind:?}")))
}

/// Encodes a key tuple into `out[..spec.key_bytes]` zero-padded (`sift_key_enc_tuple`),
/// returning `(bytes_written_before_padding, truncated)`.
pub fn encode_key_tuple(
    spec: &SiftKeySpec,
    vals: &[SiftKeyVal<'_>],
    out: &mut [u8],
) -> Result<(usize, bool), SiftError> {
    let kb = usize::from(spec.key_bytes);
    if !spec.is_valid() || out.len() < kb || vals.len() > usize::from(spec.ncols) {
        return Err(SiftError::invalid("invalid key tuple spec or output buffer"));
    }
    out[..kb].fill(0);
    let mut len = 0usize;
    let mut truncated = false;
    for (i, &v) in vals.iter().enumerate() {
        if len >= kb {
            truncated = true;
            break;
        }
        let (written, t) = encode_key_val(&spec.cols[i], v, &mut out[len..kb])?;
        len += written;
        truncated |= t;
    }
    Ok((len, truncated))
}

/// Returns `true` if `val` can be encoded for column `col` (`sift_key_val_encodable`).
pub fn key_val_encodable(col: &SiftKeyCol, val: SiftKeyVal<'_>) -> bool {
    let Some(kind) = SiftKeyKind::from_u8(col.kind) else {
        return false;
    };
    match (kind, val) {
        (SiftKeyKind::Uuid, SiftKeyVal::Bytes(b)) => b.len() == 16,
        (SiftKeyKind::Numeric, SiftKeyVal::Bytes(b)) => {
            b == b"NaN" || b == b"Infinity" || b == b"+Infinity" || b == b"-Infinity" || numeric_spans(b).is_some()
        }
        (_, SiftKeyVal::Null)
        | (SiftKeyKind::Text, SiftKeyVal::Bytes(_))
        | (SiftKeyKind::Bool | SiftKeyKind::Int2 | SiftKeyKind::Int4 | SiftKeyKind::Int8, SiftKeyVal::Int(_))
        | (SiftKeyKind::Float4 | SiftKeyKind::Float8, SiftKeyVal::Float(_)) => true,
        _ => false,
    }
}

/// Compares two non-null key column values in ascending value order (`sift_key_val_cmp`).
pub fn key_val_cmp(col: &SiftKeyCol, a: SiftKeyVal<'_>, b: SiftKeyVal<'_>) -> core::cmp::Ordering {
    let Some(kind) = SiftKeyKind::from_u8(col.kind) else {
        return core::cmp::Ordering::Equal;
    };
    match (kind, a, b) {
        (
            SiftKeyKind::Bool | SiftKeyKind::Int2 | SiftKeyKind::Int4 | SiftKeyKind::Int8,
            SiftKeyVal::Int(x),
            SiftKeyVal::Int(y),
        ) => x.cmp(&y),
        (SiftKeyKind::Float4, SiftKeyVal::Float(x), SiftKeyVal::Float(y)) => f4_key(x).cmp(&f4_key(y)),
        (SiftKeyKind::Float8, SiftKeyVal::Float(x), SiftKeyVal::Float(y)) => f8_key(x).cmp(&f8_key(y)),
        (SiftKeyKind::Uuid, SiftKeyVal::Bytes(x), SiftKeyVal::Bytes(y)) => {
            let n = x.len().min(y.len()).min(16);
            x[..n].cmp(&y[..n])
        }
        (SiftKeyKind::Numeric | SiftKeyKind::Text, SiftKeyVal::Bytes(x), SiftKeyVal::Bytes(y)) => {
            let asc = SiftKeyCol { kind: col.kind, flags: 0 };
            let mut bx = vec![0u8; x.len().saturating_mul(2) + 16];
            let mut by = vec![0u8; y.len().saturating_mul(2) + 16];
            let nx = encode_key_val(&asc, SiftKeyVal::Bytes(x), &mut bx).map(|(n, _)| n).unwrap_or(0);
            let ny = encode_key_val(&asc, SiftKeyVal::Bytes(y), &mut by).map(|(n, _)| n).unwrap_or(0);
            bx[..nx].cmp(&by[..ny])
        }
        _ => core::cmp::Ordering::Equal,
    }
}

/// Compares two key tuples according to `spec` column ordering (`sift_key_tuple_cmp`).
pub fn key_tuple_cmp(spec: &SiftKeySpec, a: &[SiftKeyVal<'_>], b: &[SiftKeyVal<'_>]) -> core::cmp::Ordering {
    let ncols = usize::from(spec.ncols).min(a.len()).min(b.len());
    for k in 0..ncols {
        let col = &spec.cols[k];
        let a_null = matches!(a[k], SiftKeyVal::Null);
        let b_null = matches!(b[k], SiftKeyVal::Null);
        let ord = if a_null || b_null {
            if a_null == b_null {
                core::cmp::Ordering::Equal
            } else {
                let nulls_first = (col.flags & SIFT_KEYCOL_NULLS_FIRST) != 0;
                if a_null {
                    if nulls_first { core::cmp::Ordering::Less } else { core::cmp::Ordering::Greater }
                } else if nulls_first {
                    core::cmp::Ordering::Greater
                } else {
                    core::cmp::Ordering::Less
                }
            }
        } else {
            let base = key_val_cmp(col, a[k], b[k]);
            if (col.flags & SIFT_KEYCOL_DESC) != 0 { base.reverse() } else { base }
        };
        if ord != core::cmp::Ordering::Equal {
            return ord;
        }
    }
    core::cmp::Ordering::Equal
}
