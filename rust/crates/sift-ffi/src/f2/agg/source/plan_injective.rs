//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/scan_plan.c`
//! - `src/col/f2/agg/preagg_injective.c`

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::router_is_sparse;
use sift_f2_agg::two_preagg::{InjKeyCell, InjKeySet, common_grouping_key_mask};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_core::exec::CSiftGranuleDict;
use crate::agg_core::exec::{
    CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW,
};
use crate::f2_source::pg_leaf::{
    rd_off, sift_f2as_pg_agg_scan_plan_op, sift_f2as_pg_inj_elem_eval_batch,
    sift_f2as_pg_inj_pgexpr_inputs, sift_f2as_pg_inj_run_derive, sift_f2as_pg_mcxt_delete,
    sift_f2as_pg_phase, sift_r3_pg_mcxt_create, sift_r3_pg_mcxt_switch, wr_off,
};
use crate::f2_source::{err_failed, err_status, finish_out};

// Verified offsets in `SiftAggScan` (sizeof == 6208) and `SiftScopeRouter` (mask.n=0, mask.kept=16).
const OFF_AS_SCAN: usize = 5384;
use crate::agg_core::consts::{SAGG_SRC_ELEM, SVD_PG_EXPR};
use crate::f2_source::consts::{
    OFF_AS_STORE_SCAN, OFF_AS_UNSAT, OFF_BS_ALL_ACT, OFF_BS_MASK, OFF_BS_NACT, OFF_BS_NRAW,
    OFF_EM_OUT,
};
const OFF_ROUTER_N: usize = 0;
const OFF_ROUTER_KEPT: usize = 16;

// Verified offsets in `SiftAggSpec` (sizeof == 26552).
const OFF_SPEC_NKEYS: usize = 104;
const OFF_SPEC_KEY: usize = 112;
const OFF_SPEC_NSETS: usize = 136;
const OFF_SPEC_SET_MASK: usize = 144;
const OFF_SPEC_NDERIVE: usize = 6936;
const OFF_SPEC_DERIVE: usize = 6944;

const AGG_COL_SIZE: usize = 44;
const OFF_ACOL_SRC: usize = 24;
const OFF_ACOL_SLOT: usize = 32;
const OFF_ACOL_DERIVE: usize = 36;

const AGG_DERIVE_SIZE: usize = 296;
const OFF_DRV_KIND: usize = 0;
const OFF_DRV_SRC: usize = 4;
const OFF_DRV_NCOND: usize = 56;
const OFF_DRV_COND: usize = 60;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_AGG_MAX_KEYS;
const SIFT_AGG_MAX_DERIVE: usize = 64;

// Verified offsets in `SiftUnEmit` (216B), `SiftAggPipe` (2720B), `SiftBatchSel` (4416B).
const OFF_EM_OBS: usize = 32;
const OFF_EM_NCOLS: usize = 40;
const OFF_EM_OUT_VALID: usize = 152;
const OFF_EM_OUT_DATA: usize = 168;
const OFF_EM_OUTV: usize = 176;
const OFF_PIPE_KEY_SLOT: usize = 2336;

use crate::f2::agg::compat::f2_source::preagg_ord::{
    sift_r3_pg_preagg_cover_parts, sift_r3_pg_two_preagg_ctx_finish, sift_r3_pg_two_preagg_ctx_init,
};

use crate::unnest_pg::test_eval::sift_agg_elem_eval_cols;

#[inline]
unsafe fn sift_agg_col_only_elem_slot0(
    spec: *const c_void,
    col: *const c_void,
    allow_dim: bool,
) -> bool {
    unsafe {
        crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_col_only_elem_slot0(
            spec.cast(),
            col.cast(),
            allow_dim,
        )
    }
}

#[inline]
unsafe fn vstr_make_inline(p: *const c_char, len: u32) -> CSiftStrView {
    let mut raw = [0u8; 16];
    raw[0..4].copy_from_slice(&len.to_ne_bytes());
    if len > 12 {
        unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), raw.as_mut_ptr().add(4), 4) };
        raw[8..16].copy_from_slice(&(p as usize as u64).to_ne_bytes());
    } else if len > 0 {
        unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), raw.as_mut_ptr().add(4), len as usize) };
    }
    unsafe { ptr::read(raw.as_ptr().cast::<CSiftStrView>()) }
}

#[inline]
unsafe fn vstr_bytes_inline(sv: &CSiftStrView) -> *const u8 {
    let base = ptr::from_ref(sv).cast::<u8>();
    if sv.len <= 12 {
        unsafe { base.add(4) }
    } else {
        let p = unsafe { ptr::read(base.add(8).cast::<*const u8>()) };
        p
    }
}

#[inline]
fn distinct_f64_bits(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}

// ---- agg/scan_plan.c cutover ----

unsafe fn prepare_index_plan_checked(
    s: *mut c_void,
    router: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let sparse = if !router.is_null() {
        let kept = unsafe { rd_off::<u64>(router, OFF_ROUTER_KEPT) } as u32;
        let n = unsafe { rd_off::<u32>(router, OFF_ROUTER_N) };
        router_is_sparse(kept, n)
    } else {
        false
    };
    unsafe {
        sift_f2as_pg_agg_scan_plan_op(
            0,
            s,
            router,
            usize::from(sparse),
            ptr::null(),
            ptr::null_mut(),
            err,
        );
    }
    !err_failed(err)
}

/// # Safety
/// `s`, `router`, `emit`, `arg`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_plan_stream(
    s: *mut c_void,
    router: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(0);
        let scan: *mut c_void = rd_off(s, OFF_AS_SCAN);
        if !scan.is_null() {
            if prepare_index_plan_checked(s, router, err) {
                sift_f2as_pg_agg_scan_plan_op(1, s, ptr::null(), bytes, emit, arg, err);
            }
        } else if !rd_off::<bool>(s, OFF_AS_UNSAT) {
            let store_scan: *mut c_void = rd_off(s, OFF_AS_STORE_SCAN);
            sift_f2as_pg_agg_scan_plan_op(2, store_scan, ptr::null(), bytes, emit, arg, err);
        }
    }
    err_status(err)
}

/// # Safety
/// `s`, `lookup`, `arg`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_morsel_stream(
    s: *mut c_void,
    lookup: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(1);
        let scan: *mut c_void = rd_off(s, OFF_AS_SCAN);
        if !scan.is_null() {
            sift_f2as_pg_agg_scan_plan_op(3, s, ptr::null(), 0, lookup, arg, err);
        } else {
            let store_scan: *mut c_void = rd_off(s, OFF_AS_STORE_SCAN);
            sift_f2as_pg_agg_scan_plan_op(4, store_scan, ptr::null(), 0, lookup, arg, err);
        }
    }
    err_status(err)
}

/// # Safety
/// `s`, `read_fn`, `arg`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_morsel_set_cdview(
    s: *mut c_void,
    read_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(2);
        let is_index = !rd_off::<*mut c_void>(s, OFF_AS_SCAN).is_null();
        sift_f2as_pg_agg_scan_plan_op(5, s, ptr::null(), usize::from(is_index), read_fn, arg, err);
    }
    err_status(err)
}

/// # Safety
/// `s`, `router`, `out`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_plan(
    s: *mut c_void,
    router: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(3);
        let scan: *mut c_void = rd_off(s, OFF_AS_SCAN);
        if !scan.is_null() {
            if prepare_index_plan_checked(s, router, err) {
                sift_f2as_pg_agg_scan_plan_op(6, s, ptr::null(), 0, ptr::null(), out, err);
            }
        } else if rd_off::<bool>(s, OFF_AS_UNSAT) {
            sift_f2as_pg_agg_scan_plan_op(6, s, ptr::null(), 1, ptr::null(), out, err);
        } else {
            sift_f2as_pg_agg_scan_plan_op(6, s, ptr::null(), 2, ptr::null(), out, err);
        }
    }
    err_status(err)
}

/// # Safety
/// `s`, `staged_dead`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_morsel_begin(
    s: *mut c_void,
    staged_dead: *const u64,
    nstaged: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(4);
        let scan: *mut c_void = rd_off(s, OFF_AS_SCAN);
        if !scan.is_null() {
            sift_f2as_pg_agg_scan_plan_op(
                3,
                s,
                staged_dead.cast(),
                nstaged as usize,
                ptr::null(),
                ptr::null_mut(),
                err,
            );
        } else {
            let store_scan: *mut c_void = rd_off(s, OFF_AS_STORE_SCAN);
            sift_f2as_pg_agg_scan_plan_op(
                7,
                store_scan,
                staged_dead.cast(),
                0,
                ptr::null(),
                ptr::null_mut(),
                err,
            );
        }
    }
    err_status(err)
}

// ---- agg/preagg_injective.c cutover ----

unsafe fn mark_slot0_derives(
    spec: *const c_void,
    col: *const c_void,
    need: &mut [bool; SIFT_AGG_MAX_DERIVE],
    err: *mut SiftErrBuf,
) {
    let derive: c_int = unsafe { rd_off(col, OFF_ACOL_DERIVE) };
    if derive == 0 {
        return;
    }
    let k = (derive - 1) as usize;
    if k >= SIFT_AGG_MAX_DERIVE || need[k] {
        return;
    }
    need[k] = true;
    let drv = unsafe {
        spec.cast::<u8>()
            .add(OFF_SPEC_DERIVE + k * AGG_DERIVE_SIZE)
            .cast::<c_void>()
    };
    let kind: u32 = unsafe { rd_off(drv, OFF_DRV_KIND) };
    if kind != SVD_PG_EXPR {
        let ncond: c_int = unsafe { rd_off(drv, OFF_DRV_NCOND) };
        for i in 0..ncond {
            let cond = unsafe {
                drv.cast::<u8>()
                    .add(OFF_DRV_COND + (i as usize) * AGG_COL_SIZE)
                    .cast::<c_void>()
            };
            unsafe { mark_slot0_derives(spec, cond, need, err) };
            if err_failed(err) {
                return;
            }
        }
        let src = unsafe { drv.cast::<u8>().add(OFF_DRV_SRC).cast::<c_void>() };
        unsafe { mark_slot0_derives(spec, src, need, err) };
    } else {
        let mut buf = [0u8; 32 * AGG_COL_SIZE];
        let mut nin = 0;
        unsafe { sift_f2as_pg_inj_pgexpr_inputs(spec, drv, buf.as_mut_ptr(), &mut nin, err) };
        if err_failed(err) {
            return;
        }
        for i in 0..nin {
            let cptr = unsafe {
                buf.as_ptr()
                    .add((i as usize) * AGG_COL_SIZE)
                    .cast::<c_void>()
            };
            unsafe { mark_slot0_derives(spec, cptr, need, err) };
            if err_failed(err) {
                return;
            }
        }
    }
}

/// Rust cutover for `sift_agg_preagg_map_injective`.
///
/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_preagg_map_injective(
    spec: *const c_void,
    em: *mut c_void,
    eev: *mut c_void,
    pipe: *const c_void,
    dict_ptr: *const CSiftGranuleDict,
    pcx: *mut HostMemCtx,
    keep: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let nsets: c_int = unsafe { rd_off(spec, OFF_SPEC_NSETS) };
        let common_mask = if nsets > 0 {
            let masks_ptr: *const u32 = unsafe { rd_off(spec, OFF_SPEC_SET_MASK) };
            let masks = unsafe { slice::from_raw_parts(masks_ptr, nsets as usize) };
            common_grouping_key_mask(masks)
        } else {
            !0u32
        };

        let nkeys: c_int = unsafe { rd_off(spec, OFF_SPEC_NKEYS) };
        let keys_base: *const u8 = unsafe { rd_off(spec, OFF_SPEC_KEY) };
        let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
        let mut nk = 0usize;
        let mut need_drv = [false; SIFT_AGG_MAX_DERIVE];

        for i in 0..(nkeys as usize) {
            if nsets != 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            let kptr = unsafe { keys_base.add(i * AGG_COL_SIZE).cast::<c_void>() };
            let drv: c_int = unsafe { rd_off(kptr, OFF_ACOL_DERIVE) };
            let src: u32 = unsafe { rd_off(kptr, OFF_ACOL_SRC) };
            let slot: c_int = unsafe { rd_off(kptr, OFF_ACOL_SLOT) };
            if drv == 0 && src == SAGG_SRC_ELEM && slot == 0 {
                break 'body true;
            }
            if unsafe { sift_agg_col_only_elem_slot0(spec, kptr, false) } {
                kidx[nk] = i;
                nk += 1;
                unsafe { mark_slot0_derives(spec, kptr, &mut need_drv, err) };
                if err_failed(err) {
                    break 'body false;
                }
            }
        }

        let dict = unsafe { &*dict_ptr };
        let dict_n = dict.n;
        if dict_n <= 1 {
            break 'body true;
        }
        let filter_dict = !eev.is_null() && (unsafe { sift_agg_elem_eval_cols(eev) } & !1u64) == 0;
        if nk == 0 && !filter_dict {
            break 'body false;
        }

        let cx = unsafe { sift_r3_pg_mcxt_create(pcx, c"sift map preagg inject".as_ptr(), err) };
        if err_failed(err) {
            break 'body false;
        }
        let old_cx = unsafe { sift_r3_pg_mcxt_switch(cx) };

        let mut key_set = if nk > 0 {
            Some(InjKeySet::with_capacity(dict_n as usize, nk))
        } else {
            None
        };
        let mut row_cells: Vec<InjKeyCell> = Vec::with_capacity(nk);
        let mut surv_seen = 0u32;
        let mut inj = true;

        let slot0: usize = unsafe { rd_off::<c_int>(em, OFF_EM_NCOLS) } as usize;
        let out_arr: *mut *mut CSiftVec = unsafe { rd_off(em, OFF_EM_OUT) };
        let outv_arr: *mut CSiftVec = unsafe { rd_off(em, OFF_EM_OUTV) };
        let out_data_arr: *mut *mut c_void = unsafe { rd_off(em, OFF_EM_OUT_DATA) };
        let out_valid_arr: *mut *mut u64 = unsafe { rd_off(em, OFF_EM_OUT_VALID) };
        let bs: *mut c_void = unsafe { rd_off(em, OFF_EM_OBS) };
        let key_slot_arr: *const c_int = unsafe { rd_off(pipe, OFF_PIPE_KEY_SLOT) };
        let nderive: c_int = unsafe { rd_off(spec, OFF_SPEC_NDERIVE) };

        let mut base = 0u32;
        while base < dict_n && inj {
            let cnt = (VEC_LEN as u32).min(dict_n - base);
            let sv0 = unsafe { (*out_data_arr.add(slot0)).cast::<CSiftStrView>() };
            let valid0 = unsafe { *out_valid_arr.add(slot0) };
            unsafe {
                *out_arr.add(slot0) = outv_arr.add(slot0);
                ptr::write_bytes(valid0, 0xff, VEC_WORDS);
            }
            for r in 0..(cnt as usize) {
                let off0 = unsafe { *dict.off.add(base as usize + r) };
                let off1 = unsafe { *dict.off.add(base as usize + r + 1) };
                let sptr = unsafe { dict.bytes.add(off0 as usize) };
                unsafe { *sv0.add(r) = vstr_make_inline(sptr, off1 - off0) };
            }
            let mut v0: CSiftVec = unsafe { core::mem::zeroed() };
            v0.data = sv0.cast();
            v0.valid = valid0;
            v0.len = cnt as u16;
            v0.all_valid = true;
            v0.dense = true;
            v0.r#type = SVEC_STRVIEW;
            unsafe {
                ptr::write(outv_arr.add(slot0), v0);
                ptr::write_bytes(keep, 0, VEC_WORDS + 1);
            }
            if filter_dict {
                unsafe { sift_f2as_pg_inj_elem_eval_batch(eev, &v0, cnt, keep, err) };
                if err_failed(err) {
                    break;
                }
            } else {
                for r in 0..(cnt as usize) {
                    unsafe { *keep.add(r >> 6) |= 1u64 << (r & 63) };
                }
            }
            let nwords = (cnt as usize).div_ceil(64);
            let mut nact = 0u32;
            unsafe {
                ptr::write_bytes(bs, 0, 4416);
                wr_off(bs, OFF_BS_NRAW, cnt as u16);
            }
            let bs_mask = unsafe { bs.cast::<u8>().add(OFF_BS_MASK).cast::<u64>() };
            for w in 0..nwords {
                let kw = unsafe { *keep.add(w) };
                unsafe { *bs_mask.add(w) = kw };
                nact += kw.count_ones();
            }
            unsafe {
                wr_off(bs, OFF_BS_NACT, nact as u16);
                wr_off(bs, OFF_BS_ALL_ACT, nact == cnt);
            }
            if nact == 0 {
                base += VEC_LEN as u32;
                continue;
            }
            if nk == 0 {
                surv_seen += nact;
                inj = surv_seen <= 1;
                base += VEC_LEN as u32;
                continue;
            }
            for (k, &need) in need_drv.iter().enumerate().take(nderive as usize) {
                if need {
                    unsafe { sift_f2as_pg_inj_run_derive(spec, em, k as c_int, cnt, err) };
                    if err_failed(err) {
                        break;
                    }
                }
            }
            if err_failed(err) {
                break;
            }
            for &ki in kidx.iter().take(nk) {
                let ks = unsafe { *key_slot_arr.add(ki) } as usize;
                let v = unsafe { &*(*out_arr.add(ks)) };
                if v.r#type == SVEC_DATUM {
                    inj = false;
                    break;
                }
            }
            if let Some(ref mut set) = key_set {
                for w in 0..nwords {
                    if !inj {
                        break;
                    }
                    let mut bits = unsafe { *bs_mask.add(w) };
                    while bits != 0 && inj {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        row_cells.clear();
                        for &ki in kidx.iter().take(nk) {
                            let ks = unsafe { *key_slot_arr.add(ki) } as usize;
                            let v = unsafe { &*(*out_arr.add(ks)) };
                            let ok = v.all_valid
                                || ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0;
                            if !ok {
                                row_cells.push(InjKeyCell::Null);
                            } else if v.r#type == SVEC_STRVIEW {
                                let sv = unsafe { *v.data.cast::<CSiftStrView>().add(r) };
                                let ptr_b = unsafe { vstr_bytes_inline(&sv) };
                                let bytes = if sv.len == 0 {
                                    &[]
                                } else {
                                    unsafe { slice::from_raw_parts(ptr_b, sv.len as usize) }
                                };
                                row_cells.push(InjKeyCell::Bytes(bytes.to_vec()));
                            } else {
                                let val = if v.r#type == SVEC_F64 {
                                    distinct_f64_bits(unsafe { *v.data.cast::<f64>().add(r) })
                                } else if v.r#type == SVEC_I32 {
                                    i64::from(unsafe { *v.data.cast::<i32>().add(r) }) as u64
                                } else if v.r#type == SVEC_BOOL {
                                    u64::from(unsafe { *v.data.cast::<u8>().add(r) })
                                } else {
                                    unsafe { *v.data.cast::<u64>().add(r) }
                                };
                                row_cells.push(InjKeyCell::Scalar(val));
                            }
                        }
                        if !set.insert(&row_cells) {
                            inj = false;
                        }
                    }
                }
            }
            base += VEC_LEN as u32;
        }

        unsafe {
            sift_r3_pg_mcxt_switch(old_cx);
            sift_f2as_pg_mcxt_delete(cx, err);
        }
        inj
    };
    unsafe { finish_out(out, err, _res) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_preagg_cover_parts(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    router: *const c_void,
    stored: *mut c_void,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        *skip_out = ptr::null();
        *nskip_out = 0;
        if stored.is_null() {
            ptr::null()
        } else {
            sift_r3_pg_preagg_cover_parts(
                heap, base, snap, router, stored, skip_out, nskip_out, fold_fn, arg, err,
            )
        }
    };
    unsafe { finish_out(out, err, res) }
}

pub unsafe extern "C" fn sift_r3_rs_two_preagg_ctx_finish(
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_two_preagg_ctx_finish(ctx, err) };
    err_status(err)
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_two_preagg_ctx_init(
    ctx: *mut c_void,
    u: *mut c_void,
    outer_spec: *const c_void,
    outer_group: *mut c_void,
    plan: *const c_void,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        sift_r3_pg_two_preagg_ctx_init(
            ctx,
            u,
            outer_spec,
            outer_group,
            plan,
            ext,
            inner_spec,
            inner_group,
            heap,
            index,
            keys,
            nkeys,
            snap,
            router,
            stats,
            star,
            shared_stored,
            shared,
            err,
        )
    };
    unsafe { finish_out(out, err, res) }
}
