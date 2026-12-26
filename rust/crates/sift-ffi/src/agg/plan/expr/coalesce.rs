//! Thin C-ABI shim for `src/agg/expr/{coal,pg,safety}.c`, backed by safe
//! `sift_agg_vexpr::{ext_ops, val_cache}`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ext_ops::{
    murmurhash64, scatter_masked_slice, val_cache_must_freeze, val_cache_should_disable,
};
use sift_agg_vexpr::{
    VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES,
    VAL_CACHE_MAX_KEY_LEN,
};

use crate::agg_exec_f2_ffi::expr_str::{CSiftAggDerive, CSiftVxOut, sift_vx_strview};
use crate::agg_exec_f2_ffi::{
    CSiftBatchSel, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_STRVIEW,
};
use crate::agg1_exec_ffi::{
    CALL_OFF_ARG, CALL_OFF_KIND, COL_OFF_TYPID, FLOAT4OID, FLOAT8OID, SAGG_AVG, SAGG_SUM,
    SIFT_AGG_CALL_SIZE, SPEC_OFF_AGG, SPEC_OFF_NAGGS,
};
use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_hash_bytes_ext};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::agg::plan::consts::F_FLOAT8_JSONB;
use crate::agg::plan::consts::F_INT2_JSONB;
use crate::agg::plan::consts::F_INT4_JSONB;
use crate::agg::plan::consts::F_INT8_JSONB;

use crate::agg::plan::consts::SVD_ARITH;
use crate::agg::plan::consts::SVD_NUM_EXPR;
use sift_abi::agg::SAGG_AVG_DISTINCT;
use sift_abi::agg::SAGG_SUM_DISTINCT;
const SIFT_VAL_CACHE_MAX_CAP: u32 = VAL_CACHE_MAX_CAP as u32;

/// C-ABI mirror of `SiftValSlot` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftValSlot {
    pub hash: u64,
    pub ikey: i64,
    pub sptr: *const u8,
    pub slen: u32,
    pub isnull: bool,
    pub val: usize,
}

/// C-ABI mirror of `SiftValCache` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftValCache {
    pub cache_cx: *mut HostMemCtx,
    pub slots: *mut CSiftValSlot,
    pub cap: u32,
    pub n_entries: u32,
    pub mem_bytes: usize,
    pub probes: u32,
    pub hits: u32,
    pub is_text: bool,
    pub null_valid: bool,
    pub null_isnull: bool,
    pub null_val: usize,
    pub frozen: bool,
    pub disabled: bool,
}

/// Returns whether `funcid` is a `jsonb -> number` cast (`sift_agg_jsonb_number_cast`).
pub(crate) extern "C" fn sift_agg_jsonb_number_cast(funcid: u32) -> bool {
    matches!(
        funcid,
        F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB | F_FLOAT8_JSONB
    )
}

/// Returns whether `d` has a single fixed vector type across batches (`sift_agg_derive_vec_typed`).
///
/// # Safety
/// `d` must be a valid `CSiftAggDerive` pointer.
pub(crate) unsafe extern "C" fn sift_agg_derive_vec_typed(d: *const CSiftAggDerive) -> bool {
    // SAFETY: `d` is valid.
    let kind = unsafe { (*d).kind };
    kind != SVD_NUM_EXPR && kind != SVD_ARITH
}

/// Checks whether `spec->agg[..]` contains a float4/float8 SUM or AVG (`sift_rs_has_float_sum_avg_native`).
///
/// # Safety
/// `spec` must be a valid `SiftAggSpec` pointer.
pub(crate) unsafe fn sift_rs_has_float_sum_avg_native(spec: *const c_void) -> bool {
    let base = spec.cast::<u8>();
    // SAFETY: `SPEC_OFF_NAGGS` and `SPEC_OFF_AGG` match `SiftAggSpec` layout.
    let (naggs, agg_ptr) = unsafe {
        (
            *base.add(SPEC_OFF_NAGGS).cast::<i32>(),
            *base.add(SPEC_OFF_AGG).cast::<*const u8>(),
        )
    };
    if agg_ptr.is_null() || naggs <= 0 {
        return false;
    }
    for j in 0..naggs as usize {
        // SAFETY: `agg_ptr` has `naggs` `SiftAggCall` elements; offsets match C layout.
        let (kind, typid) = unsafe {
            let call = agg_ptr.add(j * SIFT_AGG_CALL_SIZE);
            (
                *call.add(CALL_OFF_KIND).cast::<u32>(),
                *call.add(CALL_OFF_ARG + COL_OFF_TYPID).cast::<u32>(),
            )
        };
        let base_kind = match kind {
            SAGG_SUM_DISTINCT => SAGG_SUM,
            SAGG_AVG_DISTINCT => SAGG_AVG,
            k => k,
        };
        if (base_kind == SAGG_SUM || base_kind == SAGG_AVG)
            && (typid == FLOAT4OID || typid == FLOAT8OID)
        {
            return true;
        }
    }
    false
}

/// Returns whether COALESCE can directly copy from `sv` into `out` (`sift_rs_coal_can_put_vec`).
///
/// # Safety
/// `sv` must be a valid `CSiftVec` pointer.
pub unsafe extern "C" fn sift_rs_coal_can_put_vec(
    res_native: bool,
    restype: u32,
    sv: *const CSiftVec,
) -> bool {
    // SAFETY: `sv` is valid.
    let v = unsafe { &*sv };
    if !v.nan.is_null() {
        return false;
    }
    if res_native {
        matches!(
            v.r#type,
            SVEC_STRVIEW | SVEC_DICT32 | SVEC_F64 | SVEC_I64 | SVEC_I32 | SVEC_BOOL | SVEC_DATUM
        )
    } else {
        v.r#type == SVEC_DATUM && v.typid == restype
    }
}

#[inline]
unsafe fn scatter_vec<S: Copy, D>(
    v: &CSiftVec,
    out_data: *mut c_void,
    base_r: usize,
    need: usize,
    take: u64,
    conv: impl FnMut(S) -> D,
) {
    // SAFETY: caller guarantees `v.data` and `out_data` cover `need` elements.
    let (s, d) = unsafe {
        (
            opt_slice(v.data.cast::<S>(), need),
            opt_slice_mut(out_data.cast::<D>(), need),
        )
    };
    scatter_masked_slice(s, d, base_r, take, conv);
}

/// Copies native vector lanes selected by bitmask `take` in word `w` into `out_data`.
///
/// # Safety
/// `sv` and `out_data` must be valid for all row indices set in `take` at word `w`.
pub unsafe extern "C" fn sift_rs_coal_put_vec_native(
    sv: *const CSiftVec,
    take: u64,
    w: u16,
    out_data: *mut c_void,
) {
    if take == 0 {
        return;
    }
    // SAFETY: `sv` is valid.
    let v = unsafe { &*sv };
    let base_r = (w as usize) * 64;
    let need = base_r + 64 - take.leading_zeros() as usize;
    // SAFETY: `v.data` and `out_data` cover every set row index `< need`.
    unsafe {
        match v.r#type {
            SVEC_STRVIEW => scatter_vec::<CSiftStrView, _>(v, out_data, base_r, need, take, |x| x),
            SVEC_DICT32 => {
                let d = &*v.dict.cast::<CSiftGranuleDict>();
                scatter_vec::<u32, CSiftStrView>(v, out_data, base_r, need, take, |code| {
                    let c = code as usize;
                    let off0 = *d.off.add(c) as usize;
                    let off1 = *d.off.add(c + 1) as usize;
                    sift_vx_strview(d.bytes.add(off0).cast::<u8>(), (off1 - off0) as u32)
                });
            }
            SVEC_F64 => scatter_vec::<f64, f64>(v, out_data, base_r, need, take, |x| x),
            SVEC_I32 => scatter_vec::<i32, i64>(v, out_data, base_r, need, take, i64::from),
            SVEC_BOOL => scatter_vec::<u8, i64>(v, out_data, base_r, need, take, i64::from),
            SVEC_I64 => scatter_vec::<i64, i64>(v, out_data, base_r, need, take, |x| x),
            _ => {}
        }
    }
}

/// Sets up `out->vec` at the end of `sift_agg_pgexpr_derive*` (`sift_rs_pgexpr_derive_end`).
///
/// # Safety
/// `bs` and `out` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_pgexpr_derive_end(
    native: bool,
    restype: u32,
    res_vec_type: u32,
    res_typlen: i16,
    res_typbyval: bool,
    bs: *const CSiftBatchSel,
    all_valid: bool,
    out: *mut CSiftVxOut,
) {
    // SAFETY: `bs` and `out` are valid.
    let (bsel, o) = unsafe { (&*bs, &mut *out) };
    o.vec = CSiftVec {
        data: o.data,
        valid: o.valid.as_mut_ptr(),
        sel: ptr::null_mut(),
        len: bsel.n_raw,
        all_valid,
        dense: true,
        r#type: if native { res_vec_type } else { SVEC_DATUM },
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: if native { 0 } else { restype },
        typlen: res_typlen,
        typbyval: res_typbyval,
    };
}

/// Computes `SiftValCache` hash for an integer or text key (`sift_rs_val_cache_hash`).
///
/// # Safety
/// When `is_text && slen > 0`, `sptr` must point to `slen` readable bytes.
pub unsafe extern "C" fn sift_rs_val_cache_hash(
    is_text: bool,
    ikey: i64,
    sptr: *const u8,
    slen: u32,
) -> u64 {
    if is_text {
        let p = if slen > 0 { sptr } else { b"".as_ptr() };
        // SAFETY: `p` has `slen` readable bytes.
        unsafe { sift_host_hash_bytes_ext(p, slen as usize, 0) | 1 }
    } else {
        murmurhash64(ikey as u64) | 1
    }
}

/// Extracts a native `SVEC_STRVIEW` or `SVEC_DICT32` key for `ValCache`.
/// Returns `0` (not native — caller must use PG detoast fallback), `1` (too long), or `2` (ok).
///
/// # Safety
/// `v`, `ptr_out`, and `len_out` must be valid pointers; `r < v.len`.
pub unsafe extern "C" fn sift_rs_val_cache_extract_text(
    v: *const CSiftVec,
    r: u16,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) -> i32 {
    // SAFETY: `v` is valid.
    let vec = unsafe { &*v };
    let idx = r as usize;
    let (p, len) = if vec.r#type == SVEC_STRVIEW {
        // SAFETY: `vec.data` holds `CSiftStrView` lanes; `sv` holds `sv.len` bytes.
        let bytes = unsafe { (*vec.data.cast::<CSiftStrView>().add(idx)).as_bytes() };
        (bytes.as_ptr(), bytes.len() as u32)
    } else if vec.r#type == SVEC_DICT32 {
        // SAFETY: `vec.dict`, `vec.data`, `d.off`, and `d.bytes` cover `idx` and `code`.
        unsafe {
            let d = &*vec.dict.cast::<CSiftGranuleDict>();
            let code = *vec.data.cast::<u32>().add(idx) as usize;
            let off0 = *d.off.add(code) as usize;
            let off1 = *d.off.add(code + 1) as usize;
            (d.bytes.add(off0).cast::<u8>(), (off1 - off0) as u32)
        }
    } else {
        return 0;
    };
    // SAFETY: output pointers are valid.
    unsafe {
        *ptr_out = p;
        *len_out = len;
    }
    if (len as usize) <= VAL_CACHE_MAX_KEY_LEN {
        2
    } else {
        1
    }
}

/// Probes `vc` for `(hash, ikey, sptr, slen)`.
///
/// # Safety
/// `vc`, `val_out`, and `isnull_out` must be valid; if `vc.is_text && slen > 0`, `sptr` valid.
pub unsafe extern "C" fn sift_rs_val_cache_lookup(
    vc: *mut CSiftValCache,
    hash: u64,
    ikey: i64,
    sptr: *const u8,
    slen: u32,
    val_out: *mut usize,
    isnull_out: *mut bool,
) -> bool {
    // SAFETY: `vc` is valid; `vc.slots` covers `vc.cap` initialized entries; `sptr` covers `slen`.
    let (c, slots, key_bytes) = unsafe {
        let c = &mut *vc;
        let sl = opt_slice(c.slots, c.cap as usize);
        let kb = if c.is_text {
            opt_slice(sptr, slen as usize)
        } else {
            &[]
        };
        (c, sl, kb)
    };
    let mask = slots.len() - 1;
    let mut idx = (hash as usize) & mask;
    c.probes += 1;
    loop {
        let s = &slots[idx];
        if s.hash == 0 {
            return false;
        }
        let matched = if s.hash != hash {
            false
        } else if c.is_text {
            s.slen == slen
                && (slen == 0
                    // SAFETY: `s.sptr` covers `s.slen` readable bytes when `s.slen > 0`.
                    || unsafe { opt_slice(s.sptr, s.slen as usize) } == key_bytes)
        } else {
            s.ikey == ikey
        };
        if matched {
            // SAFETY: output pointers are valid.
            unsafe {
                *val_out = s.val;
                *isnull_out = s.isnull;
            }
            c.hits += 1;
            return true;
        }
        idx = (idx + 1) & mask;
    }
}

/// Checks whether `vc` can accept a new entry (growing/rehashing via `sift_host_alloc` if needed)
/// and copies a text key into `vc->cache_cx` before evaluation.
///
/// # Safety
/// `vc`, `kcopy_out`, `extra_out`, `can_insert_out`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_val_cache_prepare_insert(
    vc: *mut CSiftValCache,
    sptr: *const u8,
    slen: u32,
    kcopy_out: *mut *const u8,
    extra_out: *mut usize,
    can_insert_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `vc` is valid.
    let c = unsafe { &mut *vc };
    let slot_sz = size_of::<CSiftValSlot>();
    if val_cache_must_freeze(c.n_entries, c.mem_bytes, c.cap, slot_sz) {
        c.frozen = true;
        // SAFETY: `can_insert_out` is valid.
        unsafe { *can_insert_out = false };
        return SiftStatus::Ok;
    }
    if (c.n_entries + 1) * 2 > c.cap && c.cap < SIFT_VAL_CACHE_MAX_CAP {
        let new_cap = c.cap << 1;
        let old_bytes = (c.cap as usize) * slot_sz;
        let new_bytes = (new_cap as usize) * slot_sz;
        // SAFETY: `sift_host_alloc` is `SIFT_HOST_TRY`-wrapped.
        let raw = unsafe { sift_host_alloc(c.cache_cx, ptr::null_mut(), new_bytes, 8, true, err) };
        if raw.is_null() {
            return SiftStatus::ErrOom;
        }
        let new_slots_ptr = raw.cast::<CSiftValSlot>();
        // SAFETY: old and new slot tables cover `c.cap` and `new_cap` entries.
        let (old_slots, new_slots) = unsafe {
            (
                opt_slice(c.slots, c.cap as usize),
                opt_slice_mut(new_slots_ptr, new_cap as usize),
            )
        };
        let mask = new_slots.len() - 1;
        for &old in old_slots {
            if old.hash == 0 {
                continue;
            }
            let mut idx = (old.hash as usize) & mask;
            while new_slots[idx].hash != 0 {
                idx = (idx + 1) & mask;
            }
            new_slots[idx] = old;
        }
        // SAFETY: `c.slots` was allocated in `c.cache_cx`.
        unsafe { sift_host_free(c.slots.cast()) };
        c.slots = new_slots_ptr;
        c.cap = new_cap;
        c.mem_bytes += new_bytes - old_bytes;
    }
    let mut kcopy = ptr::null();
    let mut extra = 0usize;
    if c.is_text {
        let alloc_len = slen as usize + 1;
        // SAFETY: `sift_host_alloc` is `SIFT_HOST_TRY`-wrapped.
        let copy =
            unsafe { sift_host_alloc(c.cache_cx, ptr::null_mut(), alloc_len, 1, false, err) }
                .cast::<u8>();
        if copy.is_null() {
            return SiftStatus::ErrOom;
        }
        // SAFETY: `sptr` has `slen` readable bytes; `copy` has `alloc_len` writable bytes.
        let (src_b, dst_b) = unsafe {
            (
                opt_slice(sptr, slen as usize),
                opt_slice_mut(copy, alloc_len),
            )
        };
        dst_b[..src_b.len()].copy_from_slice(src_b);
        dst_b[src_b.len()] = 0;
        kcopy = copy.cast_const();
        extra = alloc_len;
    }
    // SAFETY: output pointers are valid.
    unsafe {
        *kcopy_out = kcopy;
        *extra_out = extra;
        *can_insert_out = true;
    }
    SiftStatus::Ok
}

/// Inserts an evaluated entry into `vc` after `sift_rs_val_cache_prepare_insert`.
///
/// # Safety
/// `vc` must be a valid `CSiftValCache` pointer.
pub unsafe extern "C" fn sift_rs_val_cache_finish_insert(
    vc: *mut CSiftValCache,
    hash: u64,
    ikey: i64,
    kcopy: *const u8,
    slen: u32,
    val: usize,
    isnull: bool,
    extra: usize,
) {
    // SAFETY: `vc` and `vc.slots[..vc.cap]` are valid.
    let (c, slots) = unsafe {
        let c = &mut *vc;
        let sl = opt_slice_mut(c.slots, c.cap as usize);
        (c, sl)
    };
    let mask = slots.len() - 1;
    let mut idx = (hash as usize) & mask;
    while slots[idx].hash != 0 {
        idx = (idx + 1) & mask;
    }
    slots[idx] = CSiftValSlot {
        hash,
        ikey,
        sptr: kcopy,
        slen,
        isnull,
        val,
    };
    c.n_entries += 1;
    c.mem_bytes += extra;
    c.frozen =
        (c.n_entries as usize) >= VAL_CACHE_MAX_ENTRIES || c.mem_bytes >= VAL_CACHE_MAX_BYTES;
}

/// Updates `vc->disabled` when frozen and hit rate drops below 10% after 4096 probes.
///
/// # Safety
/// `vc` must be a valid `CSiftValCache` pointer.
pub unsafe extern "C" fn sift_rs_val_cache_note_frozen_miss(vc: *mut CSiftValCache) {
    // SAFETY: `vc` is valid.
    let c = unsafe { &mut *vc };
    if val_cache_should_disable(c.probes, c.hits) {
        c.disabled = true;
    }
}

/// Resets scalar metadata fields of `vc` after C resets `cache_cx` and allocates initial slots.
///
/// # Safety
/// `vc` must be a valid `CSiftValCache` pointer.
pub(crate) unsafe fn sift_rs_val_cache_init_fields(
    vc: *mut CSiftValCache,
    slots: *mut CSiftValSlot,
    is_text: bool,
) {
    // SAFETY: `vc` is valid.
    let c = unsafe { &mut *vc };
    c.slots = slots;
    c.cap = VAL_CACHE_INIT_CAP as u32;
    c.n_entries = 0;
    c.mem_bytes = VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>();
    c.probes = 0;
    c.hits = 0;
    c.is_text = is_text;
    c.null_valid = false;
    c.null_isnull = false;
    c.null_val = 0;
    c.frozen = false;
    c.disabled = false;
}
