//! C-ABI FFI exports for order-preserving sort key encoding (`src/col/f2/key/enc.h`),
//! backed by `sift_f2_wire::key_marks::enc` and replacing `src/col/f2/key/enc.c`.

use core::cmp::Ordering;
use core::slice;

use sift_f2_wire::key_marks::enc::{
    SiftKeyCol, SiftKeyKind, SiftKeySpec, SiftKeyVal as WireKeyVal, encode_key_tuple,
    encode_key_val, key_tuple_cmp, key_val_cmp, key_val_encodable,
};

/// C-ABI mirror of `SiftKeyVal` in `src/col/f2/key/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyValC {
    pub isnull: bool,
    pub i: i64,
    pub f: f64,
    pub p: *const u8,
    pub len: u32,
}

/// Converts a C `SiftKeyVal` into a borrowed `sift_f2_wire::key_marks::SiftKeyVal`.
///
/// # Safety
/// If `c.kind` is `Uuid`, `Numeric`, or `Text` and `!v.isnull` and `v.len > 0`,
/// `v.p` must be valid for `v.len` readable bytes.
pub(crate) unsafe fn c_val_to_wire<'a>(
    c: &SiftKeyCol,
    v: &'a SiftKeyValC,
) -> Option<WireKeyVal<'a>> {
    if v.isnull {
        return Some(WireKeyVal::Null);
    }
    match SiftKeyKind::from_u8(c.kind)? {
        SiftKeyKind::Bool | SiftKeyKind::Int2 | SiftKeyKind::Int4 | SiftKeyKind::Int8 => {
            Some(WireKeyVal::Int(v.i))
        }
        SiftKeyKind::Float4 | SiftKeyKind::Float8 => Some(WireKeyVal::Float(v.f)),
        SiftKeyKind::Uuid | SiftKeyKind::Numeric | SiftKeyKind::Text => {
            let bytes = if v.len == 0 {
                &[][..]
            } else if v.p.is_null() {
                return None;
            } else {
                // SAFETY: caller guarantees `v.p` is readable for `v.len` bytes.
                unsafe { slice::from_raw_parts(v.p, v.len as usize) }
            };
            Some(WireKeyVal::Bytes(bytes))
        }
    }
}

/// # Safety
/// `s` must be null or point to a valid `SiftKeySpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_spec_valid(s: *const SiftKeySpec) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`.
    unsafe { (*s).is_valid() }
}

/// # Safety
/// `c` and `v` must point to valid `SiftKeyCol` and `SiftKeyValC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_val_encodable(
    c: *const SiftKeyCol,
    v: *const SiftKeyValC,
) -> bool {
    if c.is_null() || v.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `c` and `v`.
    let (col, val) = unsafe { (&*c, &*v) };
    // SAFETY: caller guarantees `val.p` is valid for `val.len` bytes when byte-typed.
    let Some(w) = (unsafe { c_val_to_wire(col, val) }) else {
        return false;
    };
    key_val_encodable(col, w)
}

/// # Safety
/// `c`, `v` must be valid; `out` must be writable for `cap` bytes; `truncated` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_enc_val(
    c: *const SiftKeyCol,
    v: *const SiftKeyValC,
    out: *mut u8,
    cap: u32,
    truncated: *mut bool,
) -> u32 {
    if c.is_null() || v.is_null() || (cap > 0 && out.is_null()) {
        return 0;
    }
    // SAFETY: caller guarantees valid `c` and `v`.
    let (col, val) = unsafe { (&*c, &*v) };
    // SAFETY: caller guarantees `val.p` is valid for `val.len` bytes when byte-typed.
    let Some(w) = (unsafe { c_val_to_wire(col, val) }) else {
        return 0;
    };
    let dst = if cap == 0 {
        &mut [][..]
    } else {
        // SAFETY: `out` is writable for `cap` bytes.
        unsafe { slice::from_raw_parts_mut(out, cap as usize) }
    };
    match encode_key_val(col, w, dst) {
        Ok((n, trunc)) => {
            if trunc && !truncated.is_null() {
                // SAFETY: `truncated` is valid writable bool.
                unsafe { *truncated = true };
            }
            n as u32
        }
        Err(_) => 0,
    }
}

/// # Safety
/// `s` must be valid; `vals` must hold `n` entries when `n > 0`; `out` must hold
/// `s.key_bytes` writable bytes; `truncated` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_enc_tuple(
    s: *const SiftKeySpec,
    vals: *const SiftKeyValC,
    n: i32,
    out: *mut u8,
    truncated: *mut bool,
) -> u32 {
    if s.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `s`.
    let spec = unsafe { &*s };
    let kb = usize::from(spec.key_bytes);
    // SAFETY: `out` holds `kb` writable bytes.
    let dst = unsafe { slice::from_raw_parts_mut(out, kb) };
    if n <= 0 || vals.is_null() {
        dst.fill(0);
        return 0;
    }
    let count = (n as usize).min(usize::from(spec.ncols));
    // SAFETY: `vals` holds at least `count` valid entries.
    let raw_vals = unsafe { slice::from_raw_parts(vals, count) };
    let mut wire_vals = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
    for i in 0..count {
        // SAFETY: caller guarantees `raw_vals[i].p` is valid for `raw_vals[i].len` bytes.
        let Some(wv) = (unsafe { c_val_to_wire(&spec.cols[i], &raw_vals[i]) }) else {
            dst.fill(0);
            return 0;
        };
        wire_vals[i] = wv;
    }
    match encode_key_tuple(spec, &wire_vals[..count], dst) {
        Ok((written, trunc)) => {
            // Note: `sift_key_enc_tuple` in C does not set `*truncated = true` solely
            // because `len == key_bytes` when no subsequent column overflows; `encode_key_tuple`
            // only sets `trunc` when `len >= kb` and another column remains or a value overflows.
            if trunc && !truncated.is_null() {
                // SAFETY: `truncated` is valid writable bool.
                unsafe { *truncated = true };
            }
            written as u32
        }
        Err(_) => {
            dst.fill(0);
            0
        }
    }
}

/// # Safety
/// `c`, `a`, and `b` must point to valid `SiftKeyCol` and `SiftKeyValC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_val_cmp(
    c: *const SiftKeyCol,
    a: *const SiftKeyValC,
    b: *const SiftKeyValC,
) -> i32 {
    if c.is_null() || a.is_null() || b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid pointers.
    let (col, va, vb) = unsafe { (&*c, &*a, &*b) };
    // SAFETY: caller guarantees byte payloads are valid.
    let (Some(wa), Some(wb)) = (unsafe { (c_val_to_wire(col, va), c_val_to_wire(col, vb)) }) else {
        return 0;
    };
    match key_val_cmp(col, wa, wb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// # Safety
/// `spec` must be valid; `a` and `b` must hold `spec.ncols` valid `SiftKeyValC` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_tuple_cmp(
    spec: *const SiftKeySpec,
    a: *const SiftKeyValC,
    b: *const SiftKeyValC,
) -> i32 {
    if spec.is_null() || a.is_null() || b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid pointers.
    let s = unsafe { &*spec };
    let ncols = usize::from(s.ncols).min(sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX);
    // SAFETY: `a` and `b` hold `ncols` entries.
    let (ra, rb) = unsafe {
        (
            slice::from_raw_parts(a, ncols),
            slice::from_raw_parts(b, ncols),
        )
    };
    let mut wa = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
    let mut wb = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
    for k in 0..ncols {
        // SAFETY: caller guarantees valid byte payloads.
        let (Some(x), Some(y)) = (unsafe {
            (
                c_val_to_wire(&s.cols[k], &ra[k]),
                c_val_to_wire(&s.cols[k], &rb[k]),
            )
        }) else {
            return 0;
        };
        wa[k] = x;
        wb[k] = y;
    }
    match key_tuple_cmp(s, &wa[..ncols], &wb[..ncols]) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
