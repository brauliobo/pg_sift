//! Rust migration of `src/col/f2/agg/source.c` (part 1):
//! store-scan batch source types, callbacks, `sift_f2_agg_source_open`,
//! and `sift_rs_agg_source_par_plan`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::agg::{SVEC_I32, SVEC_STRVIEW};
use sift_abi::pg::{NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::source_merge::cover_zone_update_minmax;
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::bridge::{
    CF2MorselCursor, CSiftAggVexpr, CSiftSourceParState, CSiftVexprMaskIn, SIFT_AGG_MAX_COLS,
    SIFT_AGG_MAX_MASKS,
};
use super::source_run::{batch_fill, par_batch_fill};
use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    CF2ScanRelMeta, get_typlenbyval_pg, mcxt_switch, pg_estate_info, pg_exec_simple, pg_rel_close,
    pg_rel_open, sift_f2agg_mcxt_create, sift_host_pg_mcxt_delete, sift_pg_scan_exec_op,
    sift_pg_scan_rel_meta, sift_pg_src_store_op,
};
use crate::f2e_f2agg_ffi::scan_fill_ffi::scan_setup::f2_type_bare_bytes;
use crate::f2e_f2agg_ffi::scan_fill_ffi::{CSiftF2Batch, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
use crate::flip5_agg_exec::vexpr_eval::sift_rs_vexpr_ctx_new;
use crate::flip7_core_root::zoneoff::zone_cover;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::vet::CSiftAggVet;
use crate::r3_aex_ffi::win_partsort::{CSiftAggBatch, CSiftAggSource};
use crate::r3_apv_ffi::vexpr_plan_ffi::CSiftAggInput;
use crate::r3_f2_fm_ffi::core_ext_vis::{CSiftVisF2Guard, sift_rs_vis_f2_manifest_now};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::proj_host_store::sift_r3_rs_f2_store_par_plan;
use crate::r3_f2as_ffi::store_schema_ops::sift_f2_store_attr_leaves;
use crate::r3_f2as_ffi::{err_failed, err_status};

/// C-ABI mirror of `SiftStoreScanOpts` (`src/col/f2/store/scan.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftStoreScanOpts {
    pub rel: *mut c_void,
    pub store: *mut CSiftF2Store,
    pub snap: *mut c_void,
    pub scan: *mut c_void,
    pub preds: *const c_void,
    pub npreds: c_int,
    pub leaves: *const c_int,
    pub nan_leaves: *const bool,
    pub nleaves: c_int,
    pub _mid: [u8; 136],
    pub zones: *const CSiftColPrune,
    pub nzones: c_int,
    pub _tail: [u8; 60],
}

const _: () = {
    assert!(size_of::<CSiftStoreScanOpts>() == 280);
    assert!(offset_of!(CSiftStoreScanOpts, leaves) == 48);
    assert!(offset_of!(CSiftStoreScanOpts, nleaves) == 64);
    assert!(offset_of!(CSiftStoreScanOpts, zones) == 208);
    assert!(offset_of!(CSiftStoreScanOpts, nzones) == 216);
};

#[repr(C)]
pub(super) struct HeapVet {
    pub vet: CSiftAggVet,
    pub manifest_ver: u64,
}

#[repr(C)]
pub(super) struct Cursor {
    pub part: *mut c_void,
    pub b: CSiftF2Batch,
    pub row: c_int,
    pub guard: CSiftVisF2Guard,
    pub vm_blk: u32,
    pub vm_visible: bool,
}

#[repr(C)]
pub(super) struct SrcCols {
    pub data: [*mut c_void; SIFT_AGG_MAX_COLS],
    pub valid: [*mut u64; SIFT_AGG_MAX_COLS],
    pub nan: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub mbits: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mvalid: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub cx: *mut c_void,
}

#[repr(C)]
pub(super) struct JoinSrc {
    pub base: CSiftAggSource,
    pub cx: *mut c_void,
    pub run_cx: *mut c_void,
    pub rel: *mut c_void,
    pub heap: *mut c_void,
    pub store: *mut CSiftF2Store,
    pub snap: *mut c_void,
    pub in_r: CSiftAggInput,
    pub leaf: *mut c_int,
    pub mask_leaf: *mut c_int,
    pub sorted: bool,
    pub opts: CSiftStoreScanOpts,
    pub sip_zone: CSiftColPrune,
    pub scan: *mut c_void,
    pub run: *mut c_void,
    pub next_part: c_int,
    pub heap_of: *mut *mut Cursor,
    pub nheap: c_int,
    pub vet: *mut HeapVet,
    pub fslot: *mut c_void,
    pub quals: CSiftAggVexpr,
    pub has_quals: bool,
    pub vctx: *mut c_void,
    pub vec: [CSiftVec; SIFT_AGG_MAX_COLS],
    pub out: SrcCols,
    pub typlen: [i16; SIFT_AGG_MAX_COLS],
    pub typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub bare: [bool; SIFT_AGG_MAX_COLS],
    pub masks: [CSiftVexprMaskIn; SIFT_AGG_MAX_MASKS],
    pub mask: [u64; VEC_WORDS],
    pub tag: [u64; VEC_LEN],
    pub par: *const CSiftSourceParState,
    pub par_cur: CF2MorselCursor,
    pub gran: SrcCols,
    pub par_tag: *mut u64,
    pub par_nrows: c_int,
    pub par_pos: c_int,
}

#[inline]
pub(super) const fn src_col_width(t: u32) -> usize {
    match t {
        SVEC_I32 => size_of::<i32>(),
        SVEC_STRVIEW => size_of::<CSiftStrView>(),
        _ => size_of::<i64>(),
    }
}

unsafe extern "C" fn src_next_cb(base: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    let mut got = false;
    // SAFETY: `base` is `JoinSrc*`.
    unsafe {
        let s = base.cast::<JoinSrc>();
        pg_rs_call(ptr::null_mut(), |eb| {
            loop {
                let n = if !(*s).par.is_null() {
                    par_batch_fill(s, eb)
                } else {
                    batch_fill(s, eb)
                };
                if err_failed(eb) || n <= 0 {
                    break;
                }
                *out = CSiftAggBatch {
                    n: n as u16,
                    col: (*s).vec.as_ptr(),
                    masks: (*s).masks.as_ptr().cast(),
                    mask: ptr::null(),
                    tag: (*s).tag.as_ptr(),
                    raises: ptr::null(),
                };
                if !(*s).has_quals {
                    got = true;
                    break;
                }
                if !(*s).quals.zone.is_null() {
                    let mut lo = i64::MAX;
                    let mut hi = i64::MIN;
                    let nu = n as usize;
                    for i in 0..((*s).in_r.ncols.max(0) as usize) {
                        let ty = (*s).in_r.col[i].typid;
                        if ty == TIMESTAMPTZOID || ty == TIMESTAMPOID {
                            cover_zone_update_minmax(
                                opt_slice((*s).out.valid[i], nu.div_ceil(64)),
                                opt_slice((*s).out.data[i].cast::<i64>(), nu),
                                nu,
                                &mut lo,
                                &mut hi,
                            );
                        }
                    }
                    if lo <= hi {
                        zone_cover((*s).quals.zone.cast(), lo, hi);
                    }
                }
                let left = sift_pg_src_store_op(
                    10,
                    (*s).vctx,
                    false,
                    ptr::addr_of_mut!((*s).quals).cast(),
                    0,
                    0,
                    out.cast(),
                    (*s).mask.as_mut_ptr().cast(),
                    eb,
                ) as usize;
                if err_failed(eb) {
                    break;
                }
                if left > 0 {
                    (*out).mask = (*s).mask.as_ptr();
                    got = true;
                    break;
                }
            }
            err_status(eb)
        });
    }
    got
}

unsafe extern "C" fn src_fetch_cb(
    base: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    let mut ok = false;
    // SAFETY: `base` is `JoinSrc*`.
    unsafe {
        let s = base.cast::<JoinSrc>();
        let args: [usize; 4] = [
            tag as usize,
            attnos as usize,
            values as usize,
            isnull as usize,
        ];
        pg_rs_call(ptr::null_mut(), |eb| {
            ok = !sift_pg_src_store_op(
                12,
                (*s).heap,
                false,
                (*s).snap,
                0,
                n.max(0) as u32,
                args.as_ptr().cast(),
                (*s).fslot,
                eb,
            )
            .is_null();
            err_status(eb)
        });
    }
    ok
}

unsafe extern "C" fn src_close_cb(base: *mut CSiftAggSource) {
    // SAFETY: `base` is `JoinSrc*`.
    unsafe {
        let s = base.cast::<JoinSrc>();
        pg_rs_call(ptr::null_mut(), |eb| {
            let _ = sift_pg_src_store_op(
                5,
                (*s).scan,
                false,
                ptr::null_mut(),
                0,
                0,
                ptr::null(),
                ptr::null_mut(),
                eb,
            );
            let _ = sift_pg_src_store_op(
                7,
                (*s).fslot,
                false,
                ptr::null_mut(),
                0,
                0,
                ptr::null(),
                ptr::null_mut(),
                eb,
            );
            if !(*s).vet.is_null() {
                pg_exec_simple(2, ptr::addr_of_mut!((*(*s).vet).vet).cast(), eb);
            }
            if (*s).heap != (*s).rel {
                pg_rel_close(10, (*s).heap, eb);
            }
            pg_rel_close(12, (*s).rel, eb);
            let _ = sift_host_pg_mcxt_delete((*s).cx, eb);
            err_status(eb)
        });
    }
}

#[inline]
unsafe fn leaf_of(st: &CSiftF2Store, attno: i16) -> c_int {
    // SAFETY: `attno` is validated against `st.natts`.
    unsafe {
        let _n = if attno >= 1 && c_int::from(attno) <= st.natts {
            sift_f2_store_attr_leaves(ptr::from_ref(st).cast(), c_int::from(attno))
        } else {
            0
        };
        *st.att_first.add(attno as usize)
    }
}

/// Direct C-ABI export of `sift_f2_agg_source_open` (called by `f2as_store_hooks.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_source_open` in `col/f2/agg/format.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_source_open(
    estate: *mut c_void,
    in_p: *const CSiftAggInput,
    quals: *const CSiftAggVexpr,
    sorted: bool,
) -> *mut CSiftAggSource {
    let mut out = ptr::null_mut();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let (qcx, snap) = pg_estate_info(estate, eb);
            let cx = sift_f2agg_mcxt_create(qcx, c"sift agg source".as_ptr(), eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let hcx = cx.cast::<HostMemCtx>();
            let s = host_alloc_in(hcx, size_of::<JoinSrc>(), 8, true).cast::<JoinSrc>();
            let old = mcxt_switch(cx, eb);
            (*s).cx = cx;
            (*s).run_cx = sift_f2agg_mcxt_create(cx, c"sift agg source run".as_ptr(), eb);
            (*s).out.cx = sift_f2agg_mcxt_create(cx, c"sift agg source strings".as_ptr(), eb);
            (*s).in_r = *in_p;
            (*s).sorted = sorted;
            (*s).snap = snap;
            (*s).rel = pg_rel_open(if (*in_p).is_table { 7 } else { 8 }, (*in_p).indexoid, eb);
            if err_failed(eb) {
                let _ = mcxt_switch(old, eb);
                return err_status(eb);
            }
            let mut meta = CF2ScanRelMeta::default();
            let _ = sift_pg_scan_rel_meta((*s).rel, true, &mut meta, eb);
            if !(*in_p).is_table && !err_failed(eb) {
                let mut imeta = CF2ScanRelMeta::default();
                let _ = sift_pg_scan_rel_meta((*s).rel, false, &mut imeta, eb);
                meta.indrelid = imeta.indrelid;
            }
            if err_failed(eb) {
                let _ = mcxt_switch(old, eb);
                return err_status(eb);
            }
            (*s).heap = if (*in_p).is_table {
                (*s).rel
            } else {
                pg_rel_open(7, meta.indrelid, eb)
            };
            (*s).store = meta.store.cast();
            if err_failed(eb) {
                let _ = mcxt_switch(old, eb);
                return err_status(eb);
            }
            let st = &*(*s).store;
            let nc = (*in_p).ncols.max(0) as usize;
            let nm = (*in_p).nmasks.max(0) as usize;
            (*s).leaf = host_alloc_in(hcx, nc.max(1) * size_of::<c_int>(), 4, false).cast();
            (*s).mask_leaf = host_alloc_in(hcx, nm.max(1) * size_of::<c_int>(), 4, false).cast();
            (*s).opts = core::mem::zeroed();
            (*s).opts.rel = (*s).rel;
            (*s).opts.store = (*s).store;
            (*s).opts.snap = (*s).snap;
            let nk = if sorted { st.nkey.max(0) as usize } else { 0 };
            let leaves = host_alloc_in(hcx, (nc + nm + nk).max(1) * size_of::<c_int>(), 4, false)
                .cast::<c_int>();
            let mut nl = 0usize;
            let mut push_leaf = |dst: *mut c_int, idx: usize, attno: i16| {
                let lf = leaf_of(st, attno);
                *dst.add(idx) = lf;
                *leaves.add(nl) = lf;
                nl += 1;
            };
            for i in 0..nc {
                push_leaf((*s).leaf, i, (*in_p).col[i].attno);
            }
            for m in 0..nm {
                push_leaf((*s).mask_leaf, m, (*in_p).mask[m].attno);
            }
            for k in 0..nk {
                *leaves.add(nl) = c_int::from(st.key_cols[k]);
                nl += 1;
            }
            (*s).opts.leaves = leaves;
            (*s).opts.nleaves = nl as c_int;
            for i in 0..nc {
                let typid = (*in_p).col[i].typid;
                get_typlenbyval_pg(typid, &mut (*s).typlen[i], &mut (*s).typbyval[i], eb);
                (*s).bare[i] = st.headerless && f2_type_bare_bytes(typid);
            }
            let nan_leaves = host_alloc_in(hcx, st.ncols.max(1) as usize, 1, true).cast::<bool>();
            for i in 0..nc {
                *nan_leaves.add(*(*s).leaf.add(i) as usize) = (*in_p).col[i].typid == NUMERICOID;
            }
            (*s).opts.nan_leaves = nan_leaves;
            if !(*in_p).sip.is_null() && (*in_p).sip_slot >= 0 && ((*in_p).sip_slot as usize) < nc {
                (*s).sip_zone = core::mem::zeroed();
                (*s).sip_zone.sip = (*in_p).sip;
                (*s).sip_zone.key_col = *(*s).leaf.add((*in_p).sip_slot as usize);
                (*s).sip_zone.sip_stats = (*in_p).sip_stats;
                (*s).opts.zones = ptr::addr_of!((*s).sip_zone);
                (*s).opts.nzones = 1;
            }
            if !(*in_p).is_table {
                let v = host_alloc_in(hcx, size_of::<HeapVet>(), 8, true).cast::<HeapVet>();
                sift_pg_scan_exec_op(
                    1,
                    ptr::addr_of_mut!((*v).vet).cast(),
                    (*s).heap,
                    (*s).snap,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    eb,
                );
                let _ =
                    sift_rs_vis_f2_manifest_now((*s).rel, ptr::addr_of_mut!((*v).manifest_ver), eb);
                (*s).vet = v;
            }
            if !err_failed(eb) {
                (*s).fslot = sift_pg_src_store_op(
                    6,
                    (*s).heap,
                    false,
                    ptr::null_mut(),
                    0,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    eb,
                );
            }
            (*s).has_quals = !quals.is_null();
            if !quals.is_null() {
                ptr::copy_nonoverlapping(quals, ptr::addr_of_mut!((*s).quals), 1);
            }
            if !err_failed(eb) {
                let mut vctx = ptr::null_mut();
                let _ = sift_rs_vexpr_ctx_new(hcx, &mut vctx, eb);
                (*s).vctx = vctx.cast();
            }
            let bm_bytes = VEC_WORDS * size_of::<u64>();
            for i in 0..nc {
                let w = src_col_width((*in_p).col[i].r#type);
                (*s).out.data[i] =
                    host_alloc_in(hcx, (VEC_LEN + SIFT_VEC_PAD) * w, SIFT_VEC_ALIGN, true);
                (*s).out.valid[i] = host_alloc_in(hcx, bm_bytes, SIFT_VEC_ALIGN, true).cast();
                (*s).out.nan[i] = host_alloc_in(hcx, bm_bytes, SIFT_VEC_ALIGN, true).cast();
            }
            for m in 0..nm {
                (*s).out.mbits[m] = host_alloc_in(hcx, bm_bytes, 8, true).cast();
                (*s).out.mvalid[m] = host_alloc_in(hcx, bm_bytes, 8, true).cast();
                (*s).masks[m] = CSiftVexprMaskIn {
                    bits: (*s).out.mbits[m],
                    valid: (*s).out.mvalid[m],
                };
            }
            if !err_failed(eb) {
                (*s).scan = sift_pg_src_store_op(
                    0,
                    ptr::addr_of_mut!((*s).opts).cast(),
                    false,
                    ptr::null_mut(),
                    0,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    eb,
                );
            }
            if !err_failed(eb) && !(*in_p).par.is_null() {
                let par = (*in_p).par.cast::<CSiftSourceParState>();
                (*s).par = par;
                (*s).gran.cx = sift_f2agg_mcxt_create(cx, c"sift agg source par gran".as_ptr(), eb);
                let _ = sift_pg_src_store_op(
                    3,
                    (*s).scan,
                    false,
                    (*par).staged_dead.cast_mut().cast(),
                    0,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    eb,
                );
            }
            let _ = mcxt_switch(old, eb);
            if !err_failed(eb) {
                (*s).base = CSiftAggSource {
                    next: Some(src_next_cb),
                    skip: None,
                    fetch: Some(src_fetch_cb),
                    close: Some(src_close_cb),
                    _pad: [0; 2],
                };
                out = ptr::addr_of_mut!((*s).base);
            }
            err_status(eb)
        });
    }
    out
}

/// Rust entrypoint for `sift_f2_agg_source_par_plan` (via 1-line `SIFT_RS_CALL` in `f2_agg_pg_scan.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_source_par_plan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_source_par_plan(
    estate: *mut c_void,
    in_p: *const CSiftAggInput,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = crate::ffi_guard!(err, {
        // SAFETY: `estate`, `in_p`, `out` are valid.
        unsafe {
            if (*in_p).is_table {
                let rel = pg_rel_open(7, (*in_p).indexoid, err);
                if err_failed(err) {
                    return Ok(());
                }
                let mut meta = CF2ScanRelMeta::default();
                let _ = sift_pg_scan_rel_meta(rel, true, &mut meta, err);
                let (_qcx, snap) = pg_estate_info(estate, err);
                let mut opts: CSiftStoreScanOpts = core::mem::zeroed();
                opts.rel = rel;
                opts.store = meta.store.cast();
                opts.snap = snap;
                let scan = sift_pg_src_store_op(
                    0,
                    ptr::addr_of_mut!(opts).cast(),
                    false,
                    ptr::null_mut(),
                    0,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    err,
                );
                if !err_failed(err) {
                    let _ = sift_r3_rs_f2_store_par_plan(scan, out, err);
                    let _ = sift_pg_src_store_op(
                        5,
                        scan,
                        false,
                        ptr::null_mut(),
                        0,
                        0,
                        ptr::null(),
                        ptr::null_mut(),
                        err,
                    );
                }
                pg_rel_close(10, rel, err);
            } else {
                let irel = pg_rel_open(8, (*in_p).indexoid, err);
                if err_failed(err) {
                    return Ok(());
                }
                let mut meta = CF2ScanRelMeta::default();
                let _ = sift_pg_scan_rel_meta(irel, false, &mut meta, err);
                let heap = pg_rel_open(7, meta.indrelid, err);
                if !err_failed(err) {
                    let _ =
                        sift_pg_src_store_op(9, irel, false, heap, 0, 0, out.cast(), estate, err);
                }
                pg_rel_close(10, heap, err);
                pg_rel_close(11, irel, err);
            }
        }
        Ok(())
    });
    err_status(err)
}
