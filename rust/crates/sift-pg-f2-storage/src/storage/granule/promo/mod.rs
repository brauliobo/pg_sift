use crate::f2::storage::abi::base::{
    CColIn, CDictEnc, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_BOOL,
    SIFT_CHINT_NUM64,
};
use crate::f2::storage::abi::granule::{
    CChunk, CChunkOpts, CChunkRef, CPromoPrefix, CPromoSpec, CStringInfoData, CZone,
    SIFT_CENC_STR_PROMO, SIFT_CHUNK_ALL_VALID, SIFT_ENC_MASK, SIFT_PROMO_BOOL, SIFT_PROMO_FLOAT64,
    SIFT_PROMO_NUM64, SIFT_PROMO_PREFIX_INT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC,
    maxalign64, sift_f2d_gran_chunk_ints_try, sift_f2d_gran_chunk_put_int_try,
    sift_f2d_gran_double_shortest, sift_f2d_gran_prefix_get_head_try,
    sift_f2d_gran_prefix_put_head_try, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8, sift_f2d_scope_alloc, sift_f2d_scope_free, sift_prefix_derive,
    sift_prefix_format, sift_prefix_typed, sift_promo_prefix_infer,
};
use crate::f2::storage::common::{corrupt_data, oom_err};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::promo_codec::{
    PromoShape, SIFT_PROMO_ARENA_ROW, SIFT_PROMO_FMT_MAX, SIFT_PROMO_GRANULE_PERCENT,
    SIFT_PROMO_MIN_ROWS, SIFT_PROMO_NSLOTS, SIFT_PROMO_PART_PERMILLE, SIFT_PROMO_SAMPLE,
    format_non_float_value, key_f64, pick_slot, promo_valid as promo_shape_valid,
    promo_value as promo_shape_value, slot_promo_shape, tag_is_text,
};
#[inline]
const fn to_shape(pm: CPromoSpec) -> PromoShape {
    PromoShape {
        kind: pm.kind,
        flags: pm.flags,
        param: pm.param,
        orig_tag: pm.orig_tag,
    }
}
#[inline]
const fn from_shape(sh: PromoShape) -> CPromoSpec {
    CPromoSpec {
        col: 0,
        kind: sh.kind,
        flags: sh.flags,
        param: sh.param,
        orig_tag: sh.orig_tag,
        _pad: 0,
    }
}
#[inline]
fn promo_value(pm: CPromoSpec, s: &[u8]) -> Option<i64> {
    promo_shape_value(to_shape(pm), s)
}
#[inline]
const fn promo_valid(pm: CPromoSpec) -> bool {
    promo_shape_valid(to_shape(pm))
}
#[inline]
const fn slot_promo(slot: usize) -> CPromoSpec {
    from_shape(slot_promo_shape(slot))
}
fn format_value(pm: CPromoSpec, v: i64, out: &mut [u8]) -> Result<usize, sift_host::SiftError> {
    if pm.kind == SIFT_PROMO_FLOAT64 {
        let n =
            unsafe { sift_f2d_gran_double_shortest(key_f64(v), out.as_mut_ptr().cast::<c_char>()) };
        return Ok(n.max(0) as usize);
    }
    format_non_float_value(to_shape(pm), v, out)
}
fn row_is_typed(pm: CPromoSpec, s: &[u8], tag: u8) -> Option<i64> {
    if pm.orig_tag == SIFT_COLTAG_UNKNOWN {
        if !tag_is_text(tag) {
            return None;
        }
    } else if tag != pm.orig_tag {
        return None;
    }
    if s.is_empty() || s.len() >= SIFT_PROMO_FMT_MAX {
        return None;
    }
    let v = promo_value(pm, s)?;
    let mut back = [0u8; SIFT_PROMO_FMT_MAX];
    let blen = format_value(pm, v, &mut back).ok()?;
    (blen == s.len() && &back[..blen] == s).then_some(v)
}
#[inline]
fn col_str_bytes(col: &CColIn, i: usize) -> &[u8] {
    unsafe {
        let p = *col.s.add(i);
        let len = (*col.slen.add(i)) as usize;
        if len == 0 || p.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(p.cast::<u8>(), len)
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_promo_infer(
    col: *const CColIn,
    n: c_int,
    dict: *const CDictEnc,
    out: *mut CPromoSpec,
) -> bool {
    unsafe {
        if !dict.is_null() {
            return sift_promo_prefix_infer(col, n, dict, out);
        }
        let cr = &*col;
        if cr.kind != (SIFT_CELL_STR as i32)
            || !cr.astext
            || cr.hint != SIFT_CHINT_AUTO
            || !cr.dcode.is_null()
            || cr.group1 > 0
            || cr.s.is_null()
        {
            return sift_promo_prefix_infer(col, n, ptr::null(), out);
        }
        let nr = n.max(0) as usize;
        let mut nn = 0usize;
        for i in 0..nr {
            if cr.isnull.is_null() || !*cr.isnull.add(i) {
                nn += 1;
            }
        }
        if nn < SIFT_PROMO_MIN_ROWS {
            return false;
        }
        let step = (nn / SIFT_PROMO_SAMPLE).max(1);
        let (mut sampled, mut k) = (0usize, 0usize);
        let mut count = [0usize; SIFT_PROMO_NSLOTS];
        for i in 0..nr {
            if !cr.isnull.is_null() && *cr.isnull.add(i) {
                continue;
            }
            let cur = k;
            k += 1;
            if !cur.is_multiple_of(step) {
                continue;
            }
            sampled += 1;
            let s = col_str_bytes(cr, i);
            let tag = if cr.tag.is_null() { 0 } else { *cr.tag.add(i) };
            for (slot, cnt) in count.iter_mut().enumerate() {
                let pm = slot_promo(slot);
                if row_is_typed(pm, s, tag).is_some() {
                    *cnt += 1;
                }
            }
        }
        let Some(best) = pick_slot(&count, sampled) else {
            return sift_promo_prefix_infer(col, n, ptr::null(), out);
        };
        let chosen = slot_promo(best);
        *out = chosen;
        let mut conforming = 0i64;
        for i in 0..nr {
            if !cr.isnull.is_null() && *cr.isnull.add(i) {
                continue;
            }
            let s = col_str_bytes(cr, i);
            let tag = if cr.tag.is_null() { 0 } else { *cr.tag.add(i) };
            if row_is_typed(chosen, s, tag).is_some() {
                conforming += 1;
            }
        }
        conforming * 1000 >= (nn as i64) * SIFT_PROMO_PART_PERMILLE
            || sift_promo_prefix_infer(col, n, ptr::null(), out)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_promo_zone(
    pm: *const CPromoSpec,
    col: *const CColIn,
    n: c_int,
    z: *mut CZone,
) {
    unsafe {
        let (pmr, cr, zr) = (&*pm, &*col, &mut *z);
        let mut any = false;
        zr.flags = SIFT_ZONE_NONE;
        for i in 0..(n.max(0) as usize) {
            if !cr.isnull.is_null() && *cr.isnull.add(i) {
                if !cr.tag.is_null() && *cr.tag.add(i) != 0 {
                    zr.flags |= SIFT_ZONE_PROMO_EXC;
                }
                continue;
            }
            let s = col_str_bytes(cr, i);
            let tag = if cr.tag.is_null() { 0 } else { *cr.tag.add(i) };
            if let Some(v) = row_is_typed(*pmr, s, tag) {
                if !any {
                    zr.min = v;
                    zr.max = v;
                    any = true;
                } else {
                    zr.min = zr.min.min(v);
                    zr.max = zr.max.max(v);
                }
            } else {
                zr.flags |= SIFT_ZONE_PROMO_EXC;
            }
        }
        if any {
            zr.flags &= !SIFT_ZONE_NONE;
        }
        zr.flags |= SIFT_ZONE_PROMO
            | (u32::from(pmr.kind) << 8)
            | (u32::from(pmr.param) << 12)
            | (u32::from(pmr.flags) << 16);
    }
}
pub unsafe fn sift_rs_promo_literal(
    zone_flags: u32,
    s: *const c_char,
    len: u32,
    v: *mut i64,
) -> bool {
    unsafe {
        let l = len as usize;
        if l == 0 || l >= SIFT_PROMO_FMT_MAX || s.is_null() || v.is_null() {
            return false;
        }
        let pm = CPromoSpec {
            col: 0,
            kind: ((zone_flags >> 8) & 0xF) as u8,
            flags: ((zone_flags >> 16) & 0xFF) as u8,
            param: ((zone_flags >> 12) & 0xF) as u8,
            orig_tag: 0,
            _pad: 0,
        };
        if !promo_valid(pm) {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), l);
        let Some(val) = promo_value(pm, bytes) else {
            return false;
        };
        let mut back = [0u8; SIFT_PROMO_FMT_MAX];
        let Ok(blen) = format_value(pm, val, &mut back) else {
            return false;
        };
        if blen == l && &back[..blen] == bytes {
            *v = val;
            true
        } else {
            false
        }
    }
}
pub mod strings;
pub use strings as ext;
pub use strings::*;
