use core::cmp::Ordering;
use core::slice;
use sift_f2_wire::key_marks::enc::{
    SiftKeyCol, SiftKeyKind, SiftKeySpec, SiftKeyVal as WireKeyVal, encode_key_tuple,
    encode_key_val, key_tuple_cmp, key_val_cmp, key_val_encodable,
};
/// C-ABI mirror of `SiftKeyVal` in `src/col/f2/key/marks.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyValC {
    pub isnull: bool,
    pub i: i64,
    pub f: f64,
    pub p: *const u8,
    pub len: u32,
}
pub(crate) fn c_val_to_wire<'a>(c: &SiftKeyCol, v: &'a SiftKeyValC) -> Option<WireKeyVal<'a>> {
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
                unsafe { slice::from_raw_parts(v.p, v.len as usize) }
            };
            Some(WireKeyVal::Bytes(bytes))
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_spec_valid(s: *const SiftKeySpec) -> bool {
    if s.is_null() {
        return false;
    }
    unsafe { (*s).is_valid() }
}
pub unsafe fn sift_key_val_encodable(c: *const SiftKeyCol, v: *const SiftKeyValC) -> bool {
    if c.is_null() || v.is_null() {
        return false;
    }
    let (col, val) = unsafe { (&*c, &*v) };
    let Some(w) = c_val_to_wire(col, val) else {
        return false;
    };
    key_val_encodable(col, w)
}
pub unsafe fn sift_key_enc_val(
    c: *const SiftKeyCol,
    v: *const SiftKeyValC,
    out: *mut u8,
    cap: u32,
    truncated: *mut bool,
) -> u32 {
    unsafe {
        if c.is_null() || v.is_null() || (cap > 0 && out.is_null()) {
            return 0;
        }
        let (col, val) = (&*c, &*v);
        let Some(w) = c_val_to_wire(col, val) else {
            return 0;
        };
        let dst = if cap == 0 {
            &mut [][..]
        } else {
            slice::from_raw_parts_mut(out, cap as usize)
        };
        match encode_key_val(col, w, dst) {
            Ok((n, trunc)) => {
                if trunc && !truncated.is_null() {
                    *truncated = true;
                }
                n as u32
            }
            Err(_) => 0,
        }
    }
}
pub unsafe fn sift_key_enc_tuple(
    s: *const SiftKeySpec,
    vals: *const SiftKeyValC,
    n: i32,
    out: *mut u8,
    truncated: *mut bool,
) -> u32 {
    unsafe {
        if s.is_null() || out.is_null() {
            return 0;
        }
        let spec = &*s;
        let kb = usize::from(spec.key_bytes);
        let dst = slice::from_raw_parts_mut(out, kb);
        if n <= 0 || vals.is_null() {
            dst.fill(0);
            return 0;
        }
        let count = (n as usize).min(usize::from(spec.ncols));
        let raw_vals = slice::from_raw_parts(vals, count);
        let mut wire_vals = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        for i in 0..count {
            let Some(wv) = c_val_to_wire(&spec.cols[i], &raw_vals[i]) else {
                dst.fill(0);
                return 0;
            };
            wire_vals[i] = wv;
        }
        match encode_key_tuple(spec, &wire_vals[..count], dst) {
            Ok((written, trunc)) => {
                if trunc && !truncated.is_null() {
                    *truncated = true;
                }
                written as u32
            }
            Err(_) => {
                dst.fill(0);
                0
            }
        }
    }
}
pub unsafe fn sift_key_val_cmp(
    c: *const SiftKeyCol,
    a: *const SiftKeyValC,
    b: *const SiftKeyValC,
) -> i32 {
    if c.is_null() || a.is_null() || b.is_null() {
        return 0;
    }
    let (col, va, vb) = unsafe { (&*c, &*a, &*b) };
    let (Some(wa), Some(wb)) = (c_val_to_wire(col, va), c_val_to_wire(col, vb)) else {
        return 0;
    };
    match key_val_cmp(col, wa, wb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
pub unsafe fn sift_key_tuple_cmp(
    spec: *const SiftKeySpec,
    a: *const SiftKeyValC,
    b: *const SiftKeyValC,
) -> i32 {
    unsafe {
        if spec.is_null() || a.is_null() || b.is_null() {
            return 0;
        }
        let s = &*spec;
        let ncols = usize::from(s.ncols).min(sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX);
        let (ra, rb) = (
            slice::from_raw_parts(a, ncols),
            slice::from_raw_parts(b, ncols),
        );
        let mut wa = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        let mut wb = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        for k in 0..ncols {
            let (Some(x), Some(y)) = (
                c_val_to_wire(&s.cols[k], &ra[k]),
                c_val_to_wire(&s.cols[k], &rb[k]),
            ) else {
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
}
