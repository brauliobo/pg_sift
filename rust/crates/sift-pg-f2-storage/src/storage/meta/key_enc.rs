use core::cmp::Ordering;
use sift_f2_wire::key_marks::enc::{
    SiftKeyCol, SiftKeyKind, SiftKeySpec, SiftKeyVal as WireKeyVal, encode_key_tuple, encode_key_val, key_tuple_cmp,
    key_val_cmp, key_val_encodable,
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
sift_pg_base::from_zeros!(SiftKeyValC);
/// # Safety
/// For variable-length key kinds with `v.len > 0`, `v.p` must be valid for `v.len` bytes for `'a`.
pub(crate) unsafe fn c_val_to_wire<'a>(c: &SiftKeyCol, v: &'a SiftKeyValC) -> Option<WireKeyVal<'a>> {
    if v.isnull {
        return Some(WireKeyVal::Null);
    }
    match SiftKeyKind::from_u8(c.kind)? {
        SiftKeyKind::Bool | SiftKeyKind::Int2 | SiftKeyKind::Int4 | SiftKeyKind::Int8 => Some(WireKeyVal::Int(v.i)),
        SiftKeyKind::Float4 | SiftKeyKind::Float8 => Some(WireKeyVal::Float(v.f)),
        SiftKeyKind::Uuid | SiftKeyKind::Numeric | SiftKeyKind::Text => {
            let bytes = if v.len == 0 {
                &[][..]
            } else if v.p.is_null() {
                return None;
            } else {
                unsafe { sift_pg_base::guard::opt_slice(v.p, v.len as usize) }
            };
            Some(WireKeyVal::Bytes(bytes))
        }
    }
}
pub unsafe fn sift_key_val_encodable(c: &SiftKeyCol, v: &SiftKeyValC) -> bool {
    unsafe { c_val_to_wire(c, v) }.is_some_and(|w| key_val_encodable(c, w))
}
pub unsafe fn sift_key_enc_val(c: &SiftKeyCol, v: &SiftKeyValC, out: &mut [u8], truncated: &mut bool) -> u32 {
    let Some(w) = (unsafe { c_val_to_wire(c, v) }) else { return 0 };
    let Ok((n, trunc)) = encode_key_val(c, w, out) else { return 0 };
    *truncated |= trunc;
    n as u32
}
pub unsafe fn sift_key_enc_tuple(
    spec: &SiftKeySpec,
    raw_vals: &[SiftKeyValC],
    out: &mut [core::mem::MaybeUninit<u8>],
    truncated: &mut bool,
) -> u32 {
    unsafe {
        let dst = out.write_copy_of_slice(&[0; u8::MAX as usize][..out.len()]);
        let count = raw_vals.len().min(usize::from(spec.ncols));
        let mut wire_vals = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        for (i, val) in raw_vals[..count].iter().enumerate() {
            let Some(wv) = c_val_to_wire(&spec.cols[i], val) else {
                return 0;
            };
            wire_vals[i] = wv;
        }
        match encode_key_tuple(spec, &wire_vals[..count], dst) {
            Ok((written, trunc)) => {
                *truncated |= trunc;
                written as u32
            }
            Err(_) => {
                dst.fill(0);
                0
            }
        }
    }
}
pub unsafe fn sift_key_val_cmp(c: &SiftKeyCol, a: &SiftKeyValC, b: &SiftKeyValC) -> i32 {
    let (Some(wa), Some(wb)) = (unsafe { (c_val_to_wire(c, a), c_val_to_wire(c, b)) }) else {
        return 0;
    };
    match key_val_cmp(c, wa, wb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
pub unsafe fn sift_key_tuple_cmp(s: &SiftKeySpec, ra: &[SiftKeyValC], rb: &[SiftKeyValC]) -> i32 {
    unsafe {
        let ncols = usize::from(s.ncols).min(sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX);
        let mut wa = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        let mut wb = [WireKeyVal::Null; sift_f2_wire::key_marks::SIFT_KEY_COLS_MAX];
        for k in 0..ncols {
            let (Some(x), Some(y)) = (c_val_to_wire(&s.cols[k], &ra[k]), c_val_to_wire(&s.cols[k], &rb[k])) else {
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
