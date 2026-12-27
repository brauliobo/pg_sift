//! Rust-owned `UnDictMapState` (`dict_map.c` + `dict_emit.c`).
//!
//! Owns the dictionary-level derivation and LEFT JOIN mapping cache directly in Rust
//! (`Box<UnDictMapState>` stored in `CUnRun.dict_map`), eliminating all `pg_dm_*` hooks
//! and obsolete `sift_rs_udm_*` / `sift_f2_unnest_dict_{reset,drv_active,dim_1key,dim_2key}` exports.

pub mod emit;
pub mod slot;
pub(crate) use slot::{dict_dim_1key, dict_dim_2key, dict_drv_active, dict_fill_slot_inner};

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::f2::scope::unnest::run::abi::*;
use crate::host::sift_f2rs_unnest_dict_map_needs;
use crate::host::sift_f2rs_unnest_dict_use_budget;
use crate::host::sift_gather_width;
use crate::host::sift_rs_star_probe;
use crate::shared::CSiftAggExt;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use crate::shared::SIFT_AGG_MAX_DERIVE;
use sift_abi::agg::SVEC_STRVIEW;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

pub const UDM_PAIR_HT_CAP: usize = 4096;

pub use crate::shared::CUnDictPairSlot;
const _: () = {
    assert!(size_of::<CUnDictPairSlot>() == 24);
};

#[derive(Copy, Clone, Debug)]
pub struct UnDictDrv {
    pub active: bool,
    pub vtype: u32,
    pub width: usize,
    pub typlen: i16,
    pub typbyval: bool,
    pub pg: *mut c_void,
    pub slot: usize,
    pub data: *mut c_void,
    pub valid: *mut u64,
}

impl Default for UnDictDrv {
    fn default() -> Self {
        Self {
            active: false,
            vtype: 0,
            width: 0,
            typlen: 0,
            typbyval: false,
            pg: ptr::null_mut(),
            slot: 0,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
        }
    }
}

pub struct UnDictDim {
    pub active: bool,
    pub dim_1key: bool,
    pub attr_key_idx: c_int,
    pub elem_key_idx: c_int,
    pub attr_slot: c_int,
    pub dim_kexpr: *mut c_void,
    pub dim_kout: [u8; 584],
    pub dim_ktype: u32,
    pub dim_kwidth: usize,
    pub dim_ktyplen: i16,
    pub dim_ktypbyval: bool,
    pub kexpr_data: *mut c_void,
    pub kexpr_valid: *mut u64,
    pub dim_row: *mut u32,
    pub dim_multi: *mut u8,
    pub pair_ht: *mut CUnDictPairSlot,
    pub pair_used: u32,
    pub match_buf: [u32; VEC_LEN],
}

impl Default for UnDictDim {
    fn default() -> Self {
        Self {
            active: false,
            dim_1key: false,
            attr_key_idx: -1,
            elem_key_idx: 0,
            attr_slot: -1,
            dim_kexpr: ptr::null_mut(),
            dim_kout: [0u8; 584],
            dim_ktype: 0,
            dim_kwidth: 0,
            dim_ktyplen: 0,
            dim_ktypbyval: false,
            kexpr_data: ptr::null_mut(),
            kexpr_valid: ptr::null_mut(),
            dim_row: ptr::null_mut(),
            dim_multi: ptr::null_mut(),
            pair_ht: ptr::null_mut(),
            pair_used: 0,
            match_buf: [0u32; VEC_LEN],
        }
    }
}

/// Rust-owned state stored in `CUnRun.dict_map`.
pub struct UnDictMapState {
    pub cx: *mut sift_abi::HostMemCtx,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub dict_gen: u64,
    pub batch_active: bool,
    pub dict: *const CSiftGranuleDict,
    pub codes: *const u32,
    pub valid0: *const u64,
    pub dict_sv: *mut CSiftStrView,
    pub seen: *mut u8,
    pub codes_out: [u32; VEC_LEN],
    pub todo: [u32; VEC_LEN],
    pub need_elem0_sv: bool,
    pub any_drv: bool,
    pub direct_sink: bool,
    pub fact_need: Vec<bool>,
    pub drv: [UnDictDrv; SIFT_AGG_MAX_DERIVE],
    pub dim_mask: u32,
    pub dims: [UnDictDim; UN_STAR_MAX_DIMS],
    pub keep_gen: u64,
    pub gcx_reserved: u64,
    pub dict_keep: *mut u64,
    pub batch_keep: *mut u64,
    pub batch_keep_cap: u32,
}

#[inline]
pub(crate) fn dict_cache_valid(dict: *const CSiftGranuleDict, cached_gen: u64) -> bool {
    if dict.is_null() || cached_gen == 0 {
        return false;
    }
    // SAFETY: `dict` is valid.
    unsafe { (*dict).gcx_gen == cached_gen }
}

pub(super) unsafe fn copy_cell(
    cx: *mut sift_abi::HostMemCtx,
    t: u32,
    typlen: i16,
    typbyval: bool,
    da: *mut CSiftStrView,
    di: usize,
    sa: *const CSiftStrView,
    si: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if t == SVEC_STRVIEW {
            let mut sv = *sa.add(si);
            if sv.len > 12 {
                let buf = u_pg_alloc(cx, ptr::null_mut(), 0, sv.len as usize, 0, false, err);
                if buf.is_null() {
                    return status_from_err(err);
                }
                let src_bytes = sv.as_bytes();
                sift_pg_base::guard::write_slice(buf.cast::<u8>(), src_bytes.as_ref());
                sv = make_str_view(buf.cast::<u8>(), sv.len);
            }
            *da.add(di) = sv;
        } else if t == SVEC_DATUM && !typbyval {
            let src_d = *sa.cast::<usize>().add(si);
            let mut dst_d = 0usize;
            crate::try_status!(u_pg_datum_copy(cx, src_d, false, typlen, &mut dst_d, err));
            *da.cast::<usize>().add(di) = dst_d;
        } else {
            let w = sift_gather_width(t);

            ptr::copy_nonoverlapping(sa.cast::<u8>().add(si * w), da.cast::<u8>().add(di * w), w);
        }
        SiftStatus::Ok
    }
}

fn is_elem0_key(x: &CSiftAggExt, d: usize, k: usize) -> Option<(u32, *mut c_void)> {
    let xd = &x.dim[d];
    if xd.kx[k] == 0 {
        return (xd.fsrc[k] == UN_SRC_ELEM && xd.fslot[k] == 0).then_some((0, ptr::null_mut()));
    }
    // SAFETY: `x.kexpr` is a PG `List`.
    let ke = unsafe { sift_r3_pg_list_nth(x.kexpr.cast(), xd.kx[k] - 1) };
    // SAFETY: checks single Var in `ke`.
    let var_idx = unsafe { u_pg_kexpr_var(ke) };
    if var_idx < 0 || var_idx >= x.nrcol {
        return None;
    }
    let c = &x.rcol[var_idx as usize];
    if c.src != UN_SRC_ELEM || c.slot != 0 || c.derive != 0 {
        return None;
    }
    Some((c.typid, ke))
}

fn is_attr_key(xd: &crate::shared::CSiftAggXDim, k: usize) -> bool {
    let c = unnest_class_of_oid(xd.ftype[k]);
    xd.kx[k] == 0
        && xd.fsrc[k] == UN_SRC_ATTR
        && (c == UN_CLS_I32 || c == UN_CLS_I64 || c == UN_CLS_BOOL)
}

fn dict_dim_keys(u: &CUnRun, d: usize) -> Option<(c_int, c_int)> {
    // SAFETY: `u.x` is valid.
    let x = unsafe { &*u.x };
    let xd = &x.dim[d];
    if xd.nkeys == 1 {
        return is_elem0_key(x, d, 0).map(|_| (0, -1));
    }
    if xd.nkeys == 2 {
        for a in 0..2 {
            if is_attr_key(xd, a) && is_elem0_key(x, d, 1 - a).is_some() {
                return Some(((1 - a) as c_int, a as c_int));
            }
        }
    }
    None
}

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn dict_open_inner(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (x, spec, p) = (&*u.x, &*u.spec, &*u.pipe);
        let fn_id = x.elem.r#fn;
        if fn_id != UN_E_EACH && fn_id != UN_E_EACH_TEXT && fn_id != UN_E_OBJECT_KEYS {
            return SiftStatus::Ok;
        }
        let cx = sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 unnest dict map".as_ptr(), err);
        if cx.is_null() {
            return status_from_err(err);
        }
        let gcx = sift_f2agg_mcxt_create(cx, c"sift f2 unnest dict granule".as_ptr(), err);
        if gcx.is_null() {
            MemoryContextDelete(cx);
            return status_from_err(err);
        }
        let mut dm = Box::new(UnDictMapState {
            cx,
            gcx,
            dict_gen: 0,
            batch_active: false,
            dict: ptr::null(),
            codes: ptr::null(),
            valid0: ptr::null(),
            dict_sv: ptr::null_mut(),
            seen: ptr::null_mut(),
            codes_out: [0u32; VEC_LEN],
            todo: [0u32; VEC_LEN],
            need_elem0_sv: false,
            any_drv: false,
            direct_sink: false,
            fact_need: vec![false; u.ncols.max(1) as usize],
            drv: [UnDictDrv::default(); SIFT_AGG_MAX_DERIVE],
            dim_mask: 0,
            dims: core::array::from_fn(|_| UnDictDim::default()),
            keep_gen: 0,
            gcx_reserved: 0,
            dict_keep: ptr::null_mut(),
            batch_keep: ptr::null_mut(),
            batch_keep_cap: 0,
        });
        for k in 0..(spec.nderive.max(0) as usize) {
            let d = &spec.derive[k];
            if d.kind != UN_SVD_PG_EXPR {
                continue;
            }
            let mut it: Box<CSiftAggPgItem> = Box::new(core::mem::zeroed());
            sift_agg_pgexpr_item(u.spec, d, &mut *it);
            if it.nin == 1
                && it.col[0].src == UN_SRC_ELEM
                && it.col[0].slot == 0
                && it.col[0].derive == 0
            {
                let vt = sift_agg_pgexpr_vec_type(u.spec, d);
                let mut tl = 0i16;
                let mut tbv = false;
                let mut tal: core::ffi::c_char = 0;
                crate::try_status!(u_pg_type_meta(it.restype, &mut tl, &mut tbv, &mut tal, err));
                dm.drv[k] = UnDictDrv {
                    active: true,
                    vtype: vt,
                    width: sift_gather_width(vt),
                    typlen: tl,
                    typbyval: tbv,
                    pg: *u.em.pg.add(k),
                    slot: u.ncols as usize + u.nel as usize + k,
                    data: ptr::null_mut(),
                    valid: ptr::null_mut(),
                };
                dm.any_drv = true;
            }
        }
        if !(x.series.lo > 0 || x.elem.semi || !p.rows.is_null()) {
            for d in 0..(x.ndims.max(0) as usize) {
                let xd = &x.dim[d];
                if xd.mode != UN_J_LEFT_EQUI
                    || xd.first_row
                    || xd.probed
                    || !x.on[d].is_null()
                    || !p.found[d].is_null()
                    || p.nparts[d] != 1
                    || (!p.dim[d].is_null() && !(*p.dim[d]).lazy.is_null())
                {
                    continue;
                }
                let Some((ek, ak)) = dict_dim_keys(u, d) else {
                    continue;
                };
                let dd = &mut dm.dims[d];
                dd.active = true;
                dd.dim_1key = ak < 0;
                dd.elem_key_idx = ek;
                dd.attr_key_idx = ak;
                dd.attr_slot = if ak < 0 { -1 } else { p.fslot[d][ak as usize] };
                if let Some((it, ke)) = is_elem0_key(x, d, ek as usize) {
                    if !ke.is_null() {
                        crate::try_status!(u_pg_kexpr_open(
                            dm.cx,
                            ke,
                            it,
                            &mut dd.dim_kexpr,
                            dd.dim_kout.as_mut_ptr().cast(),
                            &mut dd.dim_ktype,
                            &mut dd.dim_ktyplen,
                            &mut dd.dim_ktypbyval,
                            err,
                        ));
                        dd.dim_kwidth = sift_gather_width(dd.dim_ktype);
                    }
                }
                dm.dim_mask |= 1u32 << d;
            }
        }
        let nvec = spec_nvec(spec);
        let mut direct: Vec<i32> =
            Vec::with_capacity((spec.nkeys as usize) + nvec + (spec.nderive as usize) * 4 + 1);
        for i in 0..(spec.nkeys.max(0) as usize) {
            direct.push(*p.key_slot.add(i));
        }
        for v in 0..nvec {
            direct.push(*p.arg_slot.add(v));
        }
        for k in 0..(spec.nderive.max(0) as usize) {
            if !dm.drv[k].active {
                if spec.derive[k].kind == UN_SVD_PG_EXPR {
                    let mut it: Box<CSiftAggPgItem> = Box::new(core::mem::zeroed());
                    sift_agg_pgexpr_item(u.spec, &spec.derive[k], &mut *it);
                    for c in 0..(it.nin.max(0) as usize) {
                        direct.push(*(*u.em.pgslot.add(k)).add(c));
                    }
                } else {
                    let ar = &*u.em.arith.cast::<CSiftUnArith>().add(k);
                    for c in 0..(ar.nin.max(0) as usize) {
                        direct.push(ar.r#in[c]);
                    }
                }
            }
        }
        let mut fslots = [0i32; UN_STAR_MAX_DIMS * UN_STAR_MAX_KEYS];
        let mut nfslots = 0i32;
        let mut has_on_dim = false;
        let mut other_kx = false;
        for d in 0..(x.ndims.max(0) as usize) {
            has_on_dim |= !x.on[d].is_null();
            if ((dm.dim_mask >> d) & 1) != 0 {
                continue;
            }
            for k in 0..(x.dim[d].nkeys.max(0) as usize) {
                fslots[nfslots as usize] = p.fslot[d][k];
                nfslots += 1;
                other_kx |= x.dim[d].kx[k] != 0;
            }
        }
        dm.need_elem0_sv = sift_f2rs_unnest_dict_map_needs(
            u.ncols,
            u.eused[0],
            !x.resid.is_null() || !x.jexpr.is_null() || x.series.lo != 0 || !p.rows.is_null(),
            !x.resid.is_null() || !x.jexpr.is_null() || other_kx,
            u.em.nan_refused,
            direct.as_ptr(),
            direct.len() as i32,
            fslots.as_ptr(),
            nfslots,
            if has_on_dim {
                p.rslot.as_ptr()
            } else {
                ptr::null()
            },
            if has_on_dim { x.nrcol } else { 0 },
            p.rslot.as_ptr(),
            x.nrcol,
            dm.fact_need.as_mut_ptr(),
        );
        dm.direct_sink = p.ndims == 0
            && p.resid.is_null()
            && p.njoined == 0
            && p.series_lo.is_null()
            && p.rows.is_null()
            && p.semi_slot < 0;
        u.dict_map = Box::into_raw(dm).cast();
        SiftStatus::Ok
    }
}

/// # Safety
/// `u` must be valid.
pub(crate) fn dict_close_inner(u: &mut CUnRun) {
    if u.dict_map.is_null() {
        return;
    }
    // SAFETY: `u.dict_map` was allocated with `Box::into_raw`.
    let mut dm = unsafe { Box::from_raw(u.dict_map.cast::<UnDictMapState>()) };
    u.dict_map = ptr::null_mut();
    let mut m = dm.dim_mask;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        let kexpr = dm.dims[d].dim_kexpr;
        if !kexpr.is_null() {
            // SAFETY: reads `econtext` and `slot` from `SiftAggPgExpr` header.
            let hdr = unsafe { &*kexpr.cast::<CSiftAggPgExprHdr>() };
            unsafe { u_pg_free_exec(ptr::null_mut(), hdr.econtext, hdr.slot, ptr::null_mut()) };
        }
    }
    unsafe {
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);
        dm.gcx_reserved = 0;
        MemoryContextDelete(dm.cx);
    }
    drop(dm);
}

/// # Safety
/// `u` must be valid.
pub(crate) fn dict_reset_inner(u: &mut CUnRun) {
    if u.dict_map.is_null() {
        return;
    }
    // SAFETY: `u.dict_map` is a live `UnDictMapState`.
    let dm = unsafe { &mut *u.dict_map.cast::<UnDictMapState>() };
    unsafe {
        MemoryContextReset(dm.gcx);
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);
    }
    dm.gcx_reserved = 0;
    dm.dict_gen = 0;
    dm.keep_gen = 0;
    dm.batch_active = false;
    dm.dict = ptr::null();
    dm.codes = ptr::null();
    dm.valid0 = ptr::null();
    dm.dict_sv = ptr::null_mut();
    dm.seen = ptr::null_mut();
    dm.dict_keep = ptr::null_mut();
}

/// # Safety
/// `u`, `dm`, `dict`, and `err` must be valid.
pub(crate) unsafe fn use_dict_inner(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    dict: *const CSiftGranuleDict,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if dict_cache_valid(dict, dm.dict_gen) {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let (dref, nd) = (&*dict, (*u.spec).nderive.max(0) as usize);
        let cap = (dref.n + 1) as usize;
        let words = cap.div_ceil(64) + 1;
        let mut drv_w = [0u64; SIFT_AGG_MAX_DERIVE];
        let mut dk_w = [0u64; UN_STAR_MAX_DIMS];
        let mut d1k = [false; UN_STAR_MAX_DIMS];
        let mut ndrv = 0i32;
        let mut ndims = 0i32;
        for k in 0..nd {
            if dm.drv[k].active && (ndrv as usize) < SIFT_AGG_MAX_DERIVE {
                drv_w[ndrv as usize] = dm.drv[k].width as u64;
                ndrv += 1;
            }
        }
        let mut m = dm.dim_mask;
        while m != 0 && (ndims as usize) < UN_STAR_MAX_DIMS {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            dk_w[ndims as usize] = if !dm.dims[d].dim_kexpr.is_null() {
                dm.dims[d].dim_kwidth as u64
            } else {
                0
            };
            d1k[ndims as usize] = dm.dims[d].dim_1key;
            ndims += 1;
        }
        let need = sift_f2rs_unnest_dict_use_budget(
            dref.n,
            size_of::<CSiftStrView>() as u64,
            UN_VEC_PAD as u64,
            size_of::<CUnDictPairSlot>() as u64,
            drv_w.as_ptr(),
            ndrv,
            dk_w.as_ptr(),
            d1k.as_ptr(),
            ndims,
        );

        MemoryContextReset(dm.gcx);
        sift_agg_budget_release(u.budget, UN_AMEM_EXPR, dm.gcx_reserved);

        dm.gcx_reserved = 0;
        if !sift_agg_budget_try_reserve(u.budget, UN_AMEM_EXPR, need) {
            dm.dict_gen = 0;
            dm.keep_gen = 0;
            dm.dict_sv = ptr::null_mut();
            dm.seen = ptr::null_mut();
            dm.dict_keep = ptr::null_mut();
            *ok_out = false;
            return SiftStatus::Ok;
        }
        dm.gcx_reserved = need;
        dm.dict_gen = dref.gcx_gen;
        dm.keep_gen = 0;
        dm.dict_keep = ptr::null_mut();
        let dsv_sz = (dref.n.max(1) as usize) * size_of::<CSiftStrView>() + UN_VEC_PAD;
        dm.dict_sv =
            u_pg_alloc(dm.gcx, ptr::null_mut(), 0, dsv_sz, UN_VEC_ALIGN, false, err).cast();
        if dm.dict_sv.is_null() {
            return status_from_err(err);
        }
        for c in 0..(dref.n as usize) {
            let (o0, o1) = (*dref.off.add(c), *dref.off.add(c + 1));

            *dm.dict_sv.add(c) = make_str_view(dref.bytes.cast::<u8>().add(o0 as usize), o1 - o0);
        }
        dm.seen = u_pg_alloc(dm.gcx, ptr::null_mut(), 0, cap, 0, true, err).cast();
        if dm.seen.is_null() {
            return status_from_err(err);
        }
        for k in 0..nd {
            if dm.drv[k].active {
                dm.drv[k].data = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    cap * dm.drv[k].width + UN_VEC_PAD,
                    UN_VEC_ALIGN,
                    true,
                    err,
                );
                dm.drv[k].valid = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    words * size_of::<u64>(),
                    0,
                    true,
                    err,
                )
                .cast();
                if dm.drv[k].data.is_null() || dm.drv[k].valid.is_null() {
                    return status_from_err(err);
                }
            }
        }
        let mut bm = dm.dim_mask;
        while bm != 0 {
            let d = bm.trailing_zeros() as usize;
            bm &= bm - 1;
            let dd = &mut dm.dims[d];
            if !dd.dim_kexpr.is_null() {
                dd.kexpr_data = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    cap * dd.dim_kwidth + UN_VEC_PAD,
                    UN_VEC_ALIGN,
                    true,
                    err,
                );
                dd.kexpr_valid = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    words * size_of::<u64>(),
                    0,
                    true,
                    err,
                )
                .cast();
                if dd.kexpr_data.is_null() || dd.kexpr_valid.is_null() {
                    return status_from_err(err);
                }
            }
            if dd.dim_1key {
                dd.dim_row = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    cap * size_of::<u32>(),
                    0,
                    true,
                    err,
                )
                .cast();
                dd.dim_multi = u_pg_alloc(dm.gcx, ptr::null_mut(), 0, cap, 0, true, err).cast();
                if dd.dim_row.is_null() || dd.dim_multi.is_null() {
                    return status_from_err(err);
                }
            } else {
                dd.pair_ht = u_pg_alloc(
                    dm.gcx,
                    ptr::null_mut(),
                    0,
                    UDM_PAIR_HT_CAP * size_of::<CUnDictPairSlot>(),
                    0,
                    true,
                    err,
                )
                .cast();
                if dd.pair_ht.is_null() {
                    return status_from_err(err);
                }
                dd.pair_used = 0;
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}

#[repr(C)]
struct CSiftVxOutHdr {
    vec: CSiftVec,
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn eval_expr_on_todo(
    dst_cx: *mut sift_abi::HostMemCtx,
    pg: *mut c_void,
    vtype: u32,
    typlen: i16,
    typbyval: bool,
    dict_sv: *const CSiftStrView,
    dict_n: u32,
    todo: *const u32,
    ntodo: u32,
    dst_data: *mut c_void,
    dst_valid: *mut u64,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut off = 0u32;
    while off < ntodo {
        let cnt = (VEC_LEN as u32).min(ntodo - off) as usize;
        let mut in_sv = [CSiftStrView::empty(); VEC_LEN];
        let mut in_valid = [0u64; VEC_WORDS];
        let mut bs: CSiftBatchSel = unsafe { core::mem::zeroed() };
        bs.n_raw = cnt as u16;
        bs.n_active = cnt as u16;
        bs.all_active = true;
        for i in 0..cnt {
            let code = unsafe { *todo.add(off as usize + i) };
            bs.mask[i >> 6] |= 1u64 << (i & 63);
            if code < dict_n {
                in_sv[i] = unsafe { *dict_sv.add(code as usize) };
                in_valid[i >> 6] |= 1u64 << (i & 63);
            }
        }
        let mut in_v: CSiftVec = unsafe { core::mem::zeroed() };
        in_v.r#type = SVEC_STRVIEW;
        in_v.data = in_sv.as_mut_ptr().cast();
        in_v.valid = in_valid.as_mut_ptr();
        in_v.len = cnt as u16;
        in_v.dense = true;
        let in_p: *const CSiftVec = &in_v;
        crate::try_status!(unsafe { u_pg_pgexpr_derive(pg, &in_p, &bs, out, err) });
        let ovec = unsafe { &(*out.cast::<CSiftVxOutHdr>()).vec };
        for i in 0..cnt {
            let ok = ovec.all_valid
                || ovec.valid.is_null()
                || (unsafe { (*ovec.valid.add(i >> 6) >> (i & 63)) & 1 }) != 0;
            if ok {
                let code = unsafe { *todo.add(off as usize + i) } as usize;
                crate::try_status!(unsafe {
                    copy_cell(
                        dst_cx,
                        vtype,
                        typlen,
                        typbyval,
                        dst_data.cast(),
                        code,
                        ovec.data.cast(),
                        i,
                        err,
                    )
                });
                unsafe { *dst_valid.add(code >> 6) |= 1u64 << (code & 63) };
            }
        }
        off += VEC_LEN as u32;
    }
    SiftStatus::Ok
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn probe_1key_todo(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    d: usize,
    todo: *const u32,
    ntodo: u32,
) {
    let dim_p = unsafe { (*u.pipe).dim[d] };
    let (dim, dref) = unsafe { (&*dim_p, &*dm.dict) };
    let dd = &mut dm.dims[d];
    let mut off = 0u32;
    while off < ntodo {
        let cnt = (VEC_LEN as u32).min(ntodo - off) as usize;
        let mut key_sv = [CSiftStrView::empty(); VEC_LEN];
        let mut key_buf = [0u8; VEC_LEN * 32 + UN_VEC_PAD];
        let mut key_valid = [0u64; VEC_WORDS];
        let mut active = [0u64; VEC_WORDS];
        let mut match_buf = [0u32; VEC_LEN];
        let mut kvec: CSiftVec = unsafe { core::mem::zeroed() };
        if dd.dim_kexpr.is_null() {
            for i in 0..cnt {
                let code = unsafe { *todo.add(off as usize + i) };
                active[i >> 6] |= 1u64 << (i & 63);
                if code < dref.n {
                    key_sv[i] = unsafe { *dm.dict_sv.add(code as usize) };
                    key_valid[i >> 6] |= 1u64 << (i & 63);
                }
            }
            kvec.r#type = SVEC_STRVIEW;
            kvec.data = key_sv.as_mut_ptr().cast();
        } else {
            let dst = if dd.dim_ktype == SVEC_STRVIEW {
                key_sv.as_mut_ptr().cast::<u8>()
            } else {
                key_buf.as_mut_ptr()
            };
            for i in 0..cnt {
                let code = unsafe { *todo.add(off as usize + i) } as usize;
                active[i >> 6] |= 1u64 << (i & 63);
                if (unsafe { (*dd.kexpr_valid.add(code >> 6) >> (code & 63)) & 1 }) != 0 {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            dd.kexpr_data.cast::<u8>().add(code * dd.dim_kwidth),
                            dst.add(i * dd.dim_kwidth),
                            dd.dim_kwidth,
                        );
                    }
                    key_valid[i >> 6] |= 1u64 << (i & 63);
                }
            }
            kvec.r#type = dd.dim_ktype;
            kvec.data = dst.cast();
            if dd.dim_ktype == SVEC_DATUM {
                kvec.typid = unsafe { (*dd.dim_kexpr.cast::<CSiftAggPgExprHdr>()).restype };
            }
            kvec.typlen = dd.dim_ktyplen;
            kvec.typbyval = dd.dim_ktypbyval;
        }
        kvec.valid = key_valid.as_mut_ptr();
        kvec.len = cnt as u16;
        kvec.dense = true;
        let mut pr: crate::shared::CSiftStarProbe = unsafe { core::mem::zeroed() };
        pr.n = cnt as u16;
        pr.active = active.as_ptr();
        pr.key[0] = &raw const kvec;
        unsafe {
            (*u.stats).dim_probes += cnt as u64;
            sift_rs_star_probe(dim_p, &pr, match_buf.as_mut_ptr());
        }
        for i in 0..cnt {
            let code = unsafe { *todo.add(off as usize + i) } as usize;
            let row = match_buf[i];
            unsafe {
                *dd.dim_row.add(code) = row;
                *dd.dim_multi.add(code) = u8::from(
                    !dim.unique_keys && row != 0 && *dim.next.add((row - 1) as usize) != 0,
                );
            }
        }
        off += VEC_LEN as u32;
    }
}

pub(crate) unsafe fn resolve_todo_all(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    ntodo: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (nd, dn) = ((*u.spec).nderive.max(0) as usize, (*dm.dict).n);
        for k in 0..nd {
            if dm.drv[k].active {
                let dr = dm.drv[k];
                let pgout_k = u.em.pgout.byte_add(k * 584);
                crate::try_status!(eval_expr_on_todo(
                    dm.gcx,
                    dr.pg,
                    dr.vtype,
                    dr.typlen,
                    dr.typbyval,
                    dm.dict_sv,
                    dn,
                    dm.todo.as_ptr(),
                    ntodo,
                    dr.data,
                    dr.valid,
                    pgout_k,
                    err,
                ));
            }
        }
        let mut m = dm.dim_mask;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            if !dm.dims[d].dim_kexpr.is_null() {
                let (pg, kt, tl, tbv, kd, kv) = (
                    dm.dims[d].dim_kexpr,
                    dm.dims[d].dim_ktype,
                    dm.dims[d].dim_ktyplen,
                    dm.dims[d].dim_ktypbyval,
                    dm.dims[d].kexpr_data,
                    dm.dims[d].kexpr_valid,
                );
                let kout = dm.dims[d].dim_kout.as_mut_ptr().cast();
                crate::try_status!(eval_expr_on_todo(
                    dm.gcx,
                    pg,
                    kt,
                    tl,
                    tbv,
                    dm.dict_sv,
                    dn,
                    dm.todo.as_ptr(),
                    ntodo,
                    kd,
                    kv,
                    kout,
                    err,
                ));
            }
            if dm.dims[d].dim_1key {
                probe_1key_todo(u, dm, d, dm.todo.as_ptr(), ntodo);
            }
        }
        SiftStatus::Ok
    }
}

/// `u` and `err` must be valid.
pub unsafe fn sift_rs_unnest_dict_open(u: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { dict_open_inner(&mut *u.cast::<CUnRun>(), err) }
}

/// # Safety
/// `u` must be a valid `UnRun *`.
pub unsafe fn sift_f2_unnest_dict_close(u: *mut c_void) {
    if !u.is_null() {
        unsafe { dict_close_inner(&mut *u.cast::<CUnRun>()) };
    }
}

impl core::fmt::Debug for UnDictDim {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnDictDim")
            .field("active", &self.active)
            .field("dim_1key", &self.dim_1key)
            .finish()
    }
}
impl core::fmt::Debug for UnDictMapState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnDictMapState")
            .field("batch_active", &self.batch_active)
            .field("dim_mask", &self.dim_mask)
            .finish()
    }
}
