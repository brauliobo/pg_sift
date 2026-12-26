//! `SIFT_HOST_TRY`-guarded Format 1 hybrid scan/fold and scope ops adapters
//! (`f1_hybrid_ops`, `sift_f1_scope_ops`, `sift_cpg_hyb_*`, `sift_cpg_scope_*`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_core::plan::hybrid_state::CSiftHybridScan;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_vec;
use crate::plan_pg_ffi::agg2_scope_keymap::{sift_scope_key_code, sift_scope_key_datum};
use crate::plan_pg_ffi::sift_agg_class;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_integer_type;
use crate::r3_f1_bm_ffi::f1_engine::misc_driver::{
    HybFoldSetupC, HybScanSetupC, SiftAggFoldColC, SiftHybridBatchC, SiftScopePairC,
    sift_rs_f1_hyb_fold_batch, sift_rs_f1_hyb_fold_begin, sift_rs_f1_hyb_fold_end,
    sift_rs_f1_hybrid_scan, sift_rs_f1_scope_key_members,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::SiftSrcFoldArgsC;
use crate::r3_f1_bm_ffi::f1_engine::pg_gorder::SiftStoreQualsC;
use crate::r3_f1_bm_ffi::f1_engine::{
    SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{call3, palloc_cur, rel_meta_info};
use crate::r3_f1_ws_ffi::abi::SiftAggBatchC;
use crate::r3_f1_ws_ffi::abi::{SIFT_AGG_SCORE_ATTNO, SiftF1RelC};
use crate::r3_f1_ws_ffi::abi_src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, status_from_res};
use crate::r3_f1_ws_ffi::scan::point_scope::sift_rs_scope_key_pairs;
use crate::r3_f1_ws_ffi::store_ops::{sift_f1_att_leaf, sift_rs_f1_att_typid};

use sift_abi::format::SIFT_GRANULE_ROWS;

use crate::abi::consts::RELKIND_INDEX;

#[repr(C)]
struct SiftScopeSpecHeadC {
    key_name: *const core::ffi::c_char,
    fk: *const core::ffi::c_char,
}

#[repr(C)]
struct SiftScopeSpecsHeadC {
    n: c_int,
    s: [*const SiftScopeSpecHeadC; 4],
}

#[inline]
fn hyb_vtype(cls: c_int) -> c_int {
    let cu = cls as u32;
    (if cu == SAGG_C_F64 {
        SVEC_F64
    } else if cu == SAGG_C_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    }) as c_int
}

pub(crate) unsafe fn sift_cpg_hyb_setup(
    s_p: *const c_void,
    cx: *mut HostMemCtx,
    out: *mut HybScanSetupC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let s = unsafe { &*s_p.cast::<CSiftHybridScan>() };
            let out = unsafe { &mut *out };
            let is_table = s.index.is_null();
            let host = if is_table { s.heap } else { s.index };
            let hm = unsafe { rel_meta_info(host)? };
            let rp = unsafe { palloc_cur(size_of::<SiftF1RelC>(), true)? }.cast::<SiftF1RelC>();
            let mut rop = SiftF1APgReq::sub(1)
                .i(1, 2)
                .p(0, rp.cast())
                .u(0, hm.oid)
                .b(0, true)
                .b(1, is_table);
            unsafe { f1a2_try(2, &mut rop)? };
            let rel_ptr = unsafe { (*rp).rel };
            let mut rlay = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 1)
                .p(0, rel_ptr)
                .b(0, is_table);
            unsafe { f1a2_try(2, &mut rlay)? };
            let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
            let in_p =
                unsafe { palloc_cur(size_of::<SiftAggInputC>(), true)? }.cast::<SiftAggInputC>();
            let quals_p = unsafe { palloc_cur(4096, true)? }.cast::<c_void>();
            let mut rini = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 5)
                .p(0, in_p.cast())
                .p(1, host)
                .b(0, is_table)
                .b(1, !is_table);
            unsafe { f1a2_try(3, &mut rini)? };
            out.rel_handle = rp.cast();
            out.bridge = s.bridge;
            out.hot = if is_table {
                let mut rch = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 22)
                    .p(0, rel_ptr)
                    .b(0, true);
                unsafe { f1a2_try(2, &mut rch)? };
                rch.p[2]
            } else {
                ptr::null()
            };
            out.heap_decides = s.n_ext_preds > 0;
            let mut rops = SiftF1APgReq::sub(0)
                .i(1, 4)
                .i(2, 0)
                .u(0, hm.oid)
                .b(0, is_table);
            unsafe { f1a2_try(3, &mut rops)? };
            let ops = rops.p[2];
            let inp = unsafe { &mut *in_p };
            for i in 0..s.nleaves as usize {
                let leaf = unsafe { *s.leaves.add(i) };
                let att = unsafe { (*(*lay).leaf.add(leaf as usize)).attno };
                let mut typid = 0u32;
                let mut eb2 = SiftErrBuf::zeroed();
                let st = unsafe { sift_rs_f1_att_typid(lay, att, &mut typid, &mut eb2) };
                crate::r3_f1_bm_ffi::check_host_st(st, &eb2)?;
                let cls = unsafe { sift_agg_class(typid) };
                let mut slot = -1;
                out.col_leaf[out.ncols as usize] = leaf;
                out.nviews = out.nviews.max(leaf + 1);
                if cls as u32 != SAGG_C_NONE {
                    let mut rlh = SiftF1APgReq::sub(1)
                        .i(1, 1)
                        .i(2, 23)
                        .p(0, ops)
                        .u(0, hm.oid)
                        .b(1, true)
                        .b(2, is_table)
                        .i(3, att)
                        .i(4, cls);
                    unsafe { f1a2_try(2, &mut rlh)? };
                    if rlh.b[0] {
                        for k in 0..inp.ncols as usize {
                            if i32::from(inp.col[k].attno) == att {
                                slot = k as c_int;
                                break;
                            }
                        }
                        if slot < 0 {
                            slot = inp.ncols;
                            let nc = inp.ncols as usize;
                            inp.col[nc] = unsafe { MaybeUninit::zeroed().assume_init() };
                            inp.col[nc].attno = att as i16;
                            inp.col[nc].typid = typid;
                            inp.col[nc].r#type = hyb_vtype(cls);
                            inp.ncols += 1;
                        }
                    }
                }
                out.col_slot[out.ncols as usize] = slot;
                out.ncols += 1;
            }
            let clauses = if !is_table {
                let mut rsq = SiftF1APgReq::sub(0)
                    .i(1, 3)
                    .i(2, 3)
                    .p(0, s.index)
                    .p(1, s.keys)
                    .i(3, s.nkeys)
                    .b(0, true);
                unsafe { f1a2_try(3, &mut rsq)? };
                rsq.p[2]
            } else if !s.quals.is_null() {
                unsafe { (*s.quals.cast::<SiftStoreQualsC>()).clauses }
            } else {
                ptr::null_mut()
            };
            let estate = if !s.quals.is_null() {
                unsafe { (*s.quals.cast::<SiftStoreQualsC>()).estate }
            } else {
                ptr::null_mut()
            };
            if !estate.is_null() {
                let mut rb = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 5)
                    .p(0, in_p.cast())
                    .p(1, estate);
                unsafe { f1a2_try(3, &mut rb)? };
            }
            let mut source_quals = false;
            if !clauses.is_null() {
                let mut rvq = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 4)
                    .p(0, cx.cast())
                    .p(1, clauses)
                    .p(2, estate)
                    .p(3, in_p.cast())
                    .p(4, quals_p);
                unsafe { f1a2_try(3, &mut rvq)? };
                source_quals = rvq.b[0];
                out.heap_decides |= !source_quals;
            }
            let mut rso = SiftF1APgReq::sub(0)
                .i(1, 1)
                .i(2, 4)
                .p(0, cx.cast())
                .p(1, s.snap)
                .p(2, in_p.cast())
                .p(
                    3,
                    if source_quals {
                        quals_p
                    } else {
                        ptr::null_mut()
                    },
                )
                .p(4, ptr::null_mut());
            unsafe { f1a2_try(3, &mut rso)? };
            out.src = rso.p[2];
            Ok(())
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_hyb_teardown(
    src: *mut c_void,
    rel_handle: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            if !src.is_null() {
                let mut r = SiftF1APgReq::sub(0).i(1, 1).i(2, 5).p(0, src).b(1, true);
                unsafe { f1a2_try(3, &mut r)? };
            }
            if !rel_handle.is_null() {
                let mut r = SiftF1APgReq::sub(1).i(1, 2).p(0, rel_handle).b(0, false);
                unsafe { f1a2_try(2, &mut r)? };
            }
            Ok(())
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_hyb_next(
    src: *mut c_void,
    n_out: *mut c_int,
    mask_out: *mut *const u64,
    tag_out: *mut *const u64,
    cols_out: *mut *const SiftVecC,
    has_next: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b: SiftAggBatchC = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 5)
        .p(0, src)
        .p(1, ptr::from_mut(&mut b).cast())
        .b(0, true);
    let res = unsafe { f1a2_try(3, &mut r) };
    if res.is_ok() {
        unsafe {
            *has_next = r.b[1];
            if r.b[1] {
                *n_out = c_int::from(b.n);
                *mask_out = b.mask;
                *tag_out = b.tag;
                *cols_out = b.col.cast();
            }
        }
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_hyb_hot_roots(
    hot: *const c_void,
    tag: *const u64,
    n: c_int,
    root: *mut u64,
) -> *const u64 {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 22)
        .p(0, hot.cast_mut())
        .p(1, tag.cast_mut().cast())
        .i(3, n)
        .p(3, root.cast())
        .b(1, true);
    let _ = unsafe { f1a2_try(2, &mut r) };
    r.p[2].cast()
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_hyb_bridge_probe(
    bridge: *const c_void,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    kept: *mut u64,
    score: *mut f32,
    out_kept: *mut c_int,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_kept = sift_tidbridge_probe_vec(bridge.cast(), tid, live, n, kept, score);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_cpg_hyb_call_sink(
    sink: *const c_void,
    arg: *mut c_void,
    hb: *const SiftHybridBatchC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 3)
        .i(2, 6)
        .p(0, sink.cast_mut())
        .p(1, arg)
        .p(2, hb.cast_mut().cast());
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_hyb_fold_setup(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut HybFoldSetupC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };
            let hm = unsafe { rel_meta_info(host)? };
            let mut rel = SiftF1RelC {
                rel: ptr::null_mut(),
                heap: ptr::null_mut(),
            };
            let mut rop = SiftF1APgReq::sub(1)
                .i(1, 2)
                .p(0, ptr::from_mut(&mut rel).cast())
                .u(0, hm.oid)
                .b(0, true)
                .b(1, is_table);
            unsafe { f1a2_try(2, &mut rop)? };
            let body = (|| -> Result<(), SiftError> {
                let mut rlay = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 1)
                    .p(0, rel.rel)
                    .b(0, is_table);
                unsafe { f1a2_try(2, &mut rlay)? };
                let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
                let mut a = SiftSrcFoldArgsC {
                    spec,
                    group: g,
                    stats,
                    star: ptr::null_mut(),
                    rows: ptr::null_mut(),
                    gate: ptr::null(),
                    emit: None,
                    emit_arg: ptr::null_mut(),
                    host,
                    is_table,
                    quals: ptr::null_mut(),
                    estate: ptr::null_mut(),
                };
                let mut rfcx = SiftF1APgReq::sub(0)
                    .p(0, cx.cast())
                    .p(1, c"sift f1 fold".as_ptr().cast_mut().cast())
                    .b(1, true);
                unsafe { call3(10, &mut rfcx)? };
                let mut rfn = SiftF1APgReq::sub(0)
                    .i(1, 3)
                    .i(2, 0)
                    .p(0, ptr::from_mut(&mut a).cast())
                    .p(1, rfcx.p[2]);
                unsafe { f1a2_try(3, &mut rfn)? };
                let fold = rfn.p[2];
                let mut rin = SiftF1APgReq::sub(0).i(1, 3).i(2, 3).p(0, fold);
                unsafe { f1a2_try(3, &mut rin)? };
                let inp = unsafe { &*rin.p[2].cast::<SiftAggInputC>() };
                let out = unsafe { &mut *out };
                out.fold = fold;
                out.ncols = inp.ncols;
                out.npub = 0;
                for i in 0..inp.ncols as usize {
                    let c: &SiftAggInColC = &inp.col[i];
                    let catt = c_int::from(c.attno);
                    let l = if catt == SIFT_AGG_SCORE_ATTNO {
                        ptr::null()
                    } else {
                        unsafe { sift_f1_att_leaf(lay, catt) }
                    };
                    out.attno[i] = catt;
                    out.leaf[i] = if !l.is_null() { unsafe { (*l).id } } else { -1 };
                    out.scale[i] = if !l.is_null() {
                        unsafe { (*l).scale }
                    } else {
                        0
                    };
                    out.vtype[i] = c.r#type;
                    out.typid[i] = c.typid;
                    if catt != SIFT_AGG_SCORE_ATTNO {
                        if l.is_null() {
                            return Err(SiftError::Invariant {
                                msg: format!(
                                    "the aggregate over the rows of relation {} reads attribute {}, which no leaf of its layout holds",
                                    hm.oid, catt
                                ),
                            });
                        }
                        let np = out.npub as usize;
                        out.pub_cols[np] = SiftAggFoldColC {
                            attno: catt,
                            leaf: unsafe { (*l).id },
                            cls: unsafe { sift_agg_class(c.typid) },
                            scale: c_int::from(c.scale),
                        };
                        out.npub += 1;
                    }
                }
                Ok(())
            })();
            let mut rcl = SiftF1APgReq::sub(1)
                .i(1, 2)
                .p(0, ptr::from_mut(&mut rel).cast())
                .b(0, false);
            let _ = unsafe { f1a2_try(2, &mut rcl) };
            body
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_hyb_scaled_numeric(
    x: i64,
    scale: c_int,
    out: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1).i(1, 0).i(2, 6).i64v(0, x).i(3, scale);
    let res = unsafe { f1a2_try(3, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.u64s[0] as usize };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_hyb_fold_batch(
    fold: *mut c_void,
    stats: *mut c_void,
    n: c_int,
    vecs: *mut SiftVecC,
    mask: *const u64,
    tags: *const u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b: SiftAggBatchC = unsafe { MaybeUninit::zeroed().assume_init() };
    b.n = n as u16;
    b.col = vecs.cast();
    b.mask = mask;
    b.tag = tags;
    unsafe { (*stats.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggScanStats>()).rows += n as u64 };
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 3)
        .i(2, 2)
        .p(0, fold)
        .p(1, ptr::from_mut(&mut b).cast())
        .b(0, false);
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

/* ---- `f1_hybrid_ops` vtable callbacks ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_scan_entry(
    s: *const c_void,
    sink: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_hybrid_scan(s, sink, arg, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_survey_entry(s_p: *const CSiftHybridScan) -> u64 {
    let mut out = 1u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &*s_p;
                let is_t = s.index.is_null();
                let host = if is_t { s.heap } else { s.index };
                let hm = rel_meta_info(host)?;
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, hm.oid)
                    .b(0, true)
                    .b(1, is_t);
                f1a2_try(2, &mut rop)?;
                let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                let mut rst = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 2)
                    .p(0, rel.rel)
                    .p(3, ptr::from_mut(&mut st).cast())
                    .b(0, is_t);
                let r = f1a2_try(2, &mut rst);
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                r?;
                out = (st.nrows as u64 / SIFT_GRANULE_ROWS as u64).max(1);
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_table_has_preds(q: *const c_void) -> bool {
    !q.is_null() && !unsafe { (*q.cast::<SiftStoreQualsC>()).clauses.is_null() }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_begin_entry(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    _snap: *mut c_void,
    stats: *mut c_void,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_hyb_fold_begin(
                spec,
                g,
                heap,
                index,
                stats,
                recheck,
                recheck_arg,
                &mut out,
                eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_batch_entry(
    f: *mut c_void,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const c_void,
    score: *const f32,
    total: c_int,
    _vm_trusted: *const c_void,
    _vm_arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_hyb_fold_batch(f, tid, live, maybe, views.cast(), score, total, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_end_entry(f: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f1_hyb_fold_end(f, eb)) };
}

/* ---- Scope helpers & `sift_f1_scope_ops` callbacks ---- */

pub(crate) unsafe fn sift_cpg_scope_key_code(
    typid: u32,
    d: usize,
    out: *mut i64,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_scope_key_code(typid, ptr::null_mut(), d) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_cpg_scope_key_datum(
    typid: u32,
    code: i64,
    out: *mut usize,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_scope_key_datum(typid, ptr::null_mut(), code) };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_scope_key_pairs(
    heap: *mut c_void,
    rel: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    codes: *const i64,
    ncodes: c_int,
    pairs_out: *mut *const SiftScopePairC,
    n_out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, rel);
            unsafe { call1(2, &mut rsp)? };
            let sp = unsafe { &*rsp.p[3].cast::<SiftScopeSpecsHeadC>() };
            let kname = unsafe { (*sp.s[ord as usize]).key_name };
            let mut eb2 = SiftErrBuf::zeroed();
            let st = unsafe {
                sift_rs_scope_key_pairs(
                    heap,
                    rel,
                    kname,
                    ptr::null_mut(),
                    snap,
                    codes,
                    ncodes,
                    n_out,
                    pairs_out.cast(),
                    &mut eb2,
                )
            };
            crate::r3_f1_bm_ffi::check_host_st(st, &eb2)
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_scope_alloc_members(
    n: u32,
    mem_out: *mut *mut usize,
    nk_out: *mut *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let cnt = n.max(1) as usize;
            unsafe {
                *mem_out = palloc_cur(cnt * size_of::<usize>(), false)?.cast();
                *nk_out = palloc_cur(cnt * size_of::<u32>(), false)?.cast();
            }
            Ok(())
        })(),
        eb,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_scp_readable(rel: *mut c_void) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let rm = rel_meta_info(rel)?;
                if rm.relkind == RELKIND_INDEX as i8 {
                    let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, rel);
                    call1(2, &mut rsp)?;
                    out = !rsp.p[3].is_null();
                }
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_scp_count(rel: *mut c_void) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, rel);
                call1(2, &mut rsp)?;
                out = (*rsp.p[3].cast::<SiftScopeSpecsHeadC>()).n;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_scp_layout(
    rel: *mut c_void,
    ord: c_int,
    out: *mut c_int,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let rm = rel_meta_info(rel)?;
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, rel);
                call1(2, &mut rsp)?;
                let sp = &*rsp.p[3].cast::<SiftScopeSpecsHeadC>();
                let fk_nm = (*sp.s[ord as usize]).fk;
                let mut ran = SiftF1APgReq::sub(10)
                    .u(0, rm.indrelid)
                    .p(0, fk_nm.cast_mut().cast());
                call3(2, &mut ran)?;
                let fk = ran.i32s[2] as i16;
                let mut col = 0;
                for i in 0..rm.natts as usize {
                    if *rm.indkey.add(i) == fk {
                        let mut rtd = SiftF1APgReq::sub((i + 1) as i32).p(0, rel);
                        call3(4, &mut rtd)?;
                        col = if sift_conn_integer_type(rtd.u32s[0]) {
                            (i + 1) as c_int
                        } else {
                            0
                        };
                        break;
                    }
                }
                *out = col;
                ok = col > 0;
                Ok(())
            })
        });
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_scp_key_codes(kt: u32, t: u32) -> bool {
    sift_conn_integer_type(kt) && sift_conn_integer_type(t)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_scp_key_members_entry(
    heap: *mut c_void,
    rel: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    kt: u32,
    ks: *const usize,
    nk: c_int,
    mt: u32,
    _q: *const c_void,
    _nq: c_int,
    _cx: *mut HostMemCtx,
    bk: bool,
    out: *mut c_void,
    rt: *mut *const c_void,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_scope_key_members(
                heap,
                rel,
                ord,
                snap,
                kt,
                ks,
                nk,
                mt,
                bk,
                out.cast(),
                rt,
                eb,
            )
        });
    }
}
