use crate::c::{sift_host_alloc, sift_host_free, sift_host_hash_bytes_ext};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::consts::{
    F_FLOAT8_JSONB, F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, SVD_ARITH, SVD_NUM_EXPR,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_SUM};
use sift_abi::agg::{SAGG_AVG_DISTINCT, SAGG_SUM_DISTINCT};
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ext::{
    murmurhash64, scatter_masked_slice, val_cache_must_freeze, val_cache_should_disable,
};
use sift_agg_vexpr::{
    VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES,
    VAL_CACHE_MAX_KEY_LEN,
};
use sift_pg_agg_abi::core_expr_str::{CSiftAggDerive, CSiftVxOut};
pub use sift_pg_agg_abi::expr_coalesce::{CSiftValCache, CSiftValSlot};
use sift_pg_agg_abi::vector::make_strview;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec};
use sift_pg_agg_exec::consts::{
    CALL_OFF_ARG, CALL_OFF_KIND, COL_OFF_TYPID, SIFT_AGG_CALL_SIZE, SPEC_OFF_AGG, SPEC_OFF_NAGGS,
};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const SIFT_VAL_CACHE_MAX_CAP: u32 = VAL_CACHE_MAX_CAP as u32;
pub fn sift_agg_jsonb_number_cast(funcid: u32) -> bool {
    matches!(
        funcid,
        F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB | F_FLOAT8_JSONB
    )
}
pub unsafe extern "C" fn sift_agg_derive_vec_typed(d: *const CSiftAggDerive) -> bool {
    let kind = unsafe { (*d).kind };
    kind != SVD_NUM_EXPR && kind != SVD_ARITH
}
pub unsafe fn sift_rs_has_float_sum_avg_native(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> bool {
    unsafe {
        let base = spec.cast::<u8>();
        let (naggs, agg_ptr) = (
            core::ptr::read_unaligned(base.add(SPEC_OFF_NAGGS).cast::<i32>()),
            core::ptr::read_unaligned(base.add(SPEC_OFF_AGG).cast::<*const u8>()),
        );
        if agg_ptr.is_null() || naggs <= 0 {
            return false;
        }
        for j in 0..naggs as usize {
            let (kind, typid) = {
                let call = agg_ptr.add(j * SIFT_AGG_CALL_SIZE);
                (
                    core::ptr::read_unaligned(call.add(CALL_OFF_KIND).cast::<u32>()),
                    core::ptr::read_unaligned(call.add(CALL_OFF_ARG + COL_OFF_TYPID).cast::<u32>()),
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
}
pub fn sift_rs_coal_can_put_vec(res_native: bool, restype: u32, v: &CSiftVec) -> bool {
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
    out_data: *mut sift_abi::PgNode,
    base_r: usize,
    need: usize,
    take: u64,
    conv: impl FnMut(S) -> D,
) {
    let (s, d) = unsafe {
        (
            {
                let ptr: *const S = v.data.cast();
                opt_slice(ptr, need)
            },
            {
                let ptr: *mut D = out_data.cast();
                opt_slice_mut(ptr, need)
            },
        )
    };
    scatter_masked_slice(s, d, base_r, take, conv);
}
pub unsafe fn sift_rs_coal_put_vec_native(
    sv: *const CSiftVec,
    take: u64,
    w: u16,
    out_data: *mut sift_abi::PgNode,
) {
    if take == 0 {
        return;
    }
    let v = unsafe { &*sv };
    let base_r = (w as usize) * 64;
    let need = base_r + 64 - take.leading_zeros() as usize;
    unsafe {
        match v.r#type {
            SVEC_STRVIEW => scatter_vec::<CSiftStrView, _>(v, out_data, base_r, need, take, |x| x),
            SVEC_DICT32 => {
                let d = &*v.dict.cast::<CSiftGranuleDict>();
                scatter_vec::<u32, CSiftStrView>(v, out_data, base_r, need, take, |code| {
                    make_strview(d.value(code))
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
#[derive(Debug)]
pub struct SiftRsPgexprDeriveEndArgs {
    pub native: bool,
    pub restype: u32,
    pub res_vec_type: u32,
    pub res_typlen: i16,
    pub res_typbyval: bool,
    pub bs: *const CSiftBatchSel,
    pub all_valid: bool,
    pub out: *mut CSiftVxOut,
}
pub unsafe fn sift_rs_pgexpr_derive_end(
    SiftRsPgexprDeriveEndArgs {
        native,
        restype,
        res_vec_type,
        res_typlen,
        res_typbyval,
        bs,
        all_valid,
        out,
    }: SiftRsPgexprDeriveEndArgs,
) {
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
pub unsafe fn sift_rs_val_cache_hash(is_text: bool, ikey: i64, sptr: *const u8, slen: u32) -> u64 {
    if is_text {
        let p = if slen > 0 { sptr } else { b"".as_ptr() };
        unsafe { sift_host_hash_bytes_ext(p, slen as usize, 0) | 1 }
    } else {
        murmurhash64(ikey as u64) | 1
    }
}
pub unsafe fn sift_rs_val_cache_extract_text(
    vec: &CSiftVec,
    r: u16,
    ptr_out: &mut *const u8,
    len_out: &mut u32,
) -> i32 {
    unsafe {
        let idx = r as usize;
        let bytes = match vec.r#type {
            SVEC_STRVIEW => (*vec.data.cast::<CSiftStrView>().add(idx)).as_bytes(),
            SVEC_DICT32 => {
                let d = &*vec.dict.cast::<CSiftGranuleDict>();
                d.value(core::ptr::read_unaligned(vec.data.cast::<u32>().add(idx)))
            }
            _ => return 0,
        };
        *ptr_out = bytes.as_ptr();
        *len_out = bytes.len() as u32;
        if bytes.len() <= VAL_CACHE_MAX_KEY_LEN {
            2
        } else {
            1
        }
    }
}
pub unsafe fn sift_rs_val_cache_lookup(
    vc: &mut CSiftValCache,
    hash: u64,
    ikey: i64,
    sptr: *const u8,
    slen: u32,
    val_out: &mut usize,
    isnull_out: &mut bool,
) -> bool {
    unsafe {
        let (c, slots, key_bytes) = {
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
                s.slen == slen && (slen == 0 || opt_slice(s.sptr, s.slen as usize) == key_bytes)
            } else {
                s.ikey == ikey
            };
            if matched {
                *val_out = s.val;
                *isnull_out = s.isnull;
                c.hits += 1;
                return true;
            }
            idx = (idx + 1) & mask;
        }
    }
}
pub unsafe fn sift_rs_val_cache_prepare_insert(
    vc: *mut CSiftValCache,
    sptr: *const u8,
    slen: u32,
    kcopy_out: &mut *const u8,
    extra_out: &mut usize,
    can_insert_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = &mut *vc;
        let slot_sz = size_of::<CSiftValSlot>();
        if val_cache_must_freeze(c.n_entries, c.mem_bytes, c.cap, slot_sz) {
            c.frozen = true;
            *can_insert_out = false;
            return SiftStatus::Ok;
        }
        if (c.n_entries + 1) * 2 > c.cap && c.cap < SIFT_VAL_CACHE_MAX_CAP {
            let new_cap = c.cap << 1;
            let old_bytes = (c.cap as usize) * slot_sz;
            let new_bytes = (new_cap as usize) * slot_sz;
            let raw = sift_host_alloc(c.cache_cx, ptr::null_mut(), new_bytes, 8, true, err);
            if raw.is_null() {
                return SiftStatus::ErrOom;
            }
            let new_slots_ptr = raw.cast::<CSiftValSlot>();
            let (old_slots, new_slots) = (
                opt_slice(c.slots, c.cap as usize),
                opt_slice_mut(new_slots_ptr, new_cap as usize),
            );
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
            sift_host_free(c.slots);
            c.slots = new_slots_ptr;
            c.cap = new_cap;
            c.mem_bytes += new_bytes - old_bytes;
        }
        let mut kcopy = ptr::null();
        let mut extra = 0usize;
        if c.is_text {
            let alloc_len = slen as usize + 1;
            let copy =
                sift_host_alloc(c.cache_cx, ptr::null_mut(), alloc_len, 1, false, err).cast::<u8>();
            if copy.is_null() {
                return SiftStatus::ErrOom;
            }
            let (src_b, dst_b) = (
                opt_slice(sptr, slen as usize),
                opt_slice_mut(copy, alloc_len),
            );
            dst_b[..src_b.len()].copy_from_slice(src_b);
            dst_b[src_b.len()] = 0;
            kcopy = copy.cast_const();
            extra = alloc_len;
        }
        *kcopy_out = kcopy;
        *extra_out = extra;
        *can_insert_out = true;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsValCacheFinishInsertArgs {
    pub vc: *mut CSiftValCache,
    pub hash: u64,
    pub ikey: i64,
    pub kcopy: *const u8,
    pub slen: u32,
    pub val: usize,
    pub isnull: bool,
    pub extra: usize,
}
pub unsafe fn sift_rs_val_cache_finish_insert(
    SiftRsValCacheFinishInsertArgs {
        vc,
        hash,
        ikey,
        kcopy,
        slen,
        val,
        isnull,
        extra,
    }: SiftRsValCacheFinishInsertArgs,
) {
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
pub fn sift_rs_val_cache_note_frozen_miss(c: &mut CSiftValCache) {
    if val_cache_should_disable(c.probes, c.hits) {
        c.disabled = true;
    }
}
pub unsafe fn sift_rs_val_cache_init_fields(
    c: &mut CSiftValCache,
    slots: *mut CSiftValSlot,
    is_text: bool,
) {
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
