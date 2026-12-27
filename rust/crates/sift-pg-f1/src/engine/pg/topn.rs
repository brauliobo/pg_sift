//! Public Format 1 gorder/Top-N entrypoints and `f1_order_ops` vtable callbacks.

use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootMemory, RootPage};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::amscan::key_to_tid_d;

use crate::common::check_host_st;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::gorder::GWalkWinnersOut;
use crate::engine::gorder_exec::{sift_rs_f1_gwalk_exec, sift_rs_f1_order_scan_rows};
use crate::engine::pg::gorder::BT_EQUAL;
use crate::engine::pg::gorder::GORD_SCAN_MIN;
use crate::engine::pg::gorder::GORD_SCAN_MULT;
use crate::engine::pg::gorder::SIFT_CORDER_MAX_ROWS;
use crate::engine::pg::gorder::SIFT_TOURN_MAX_KEYS;
use crate::engine::pg::gorder::SiftF1GOrdKeepC;
use crate::engine::pg::gorder::SiftF1GWalkShapeC;
use crate::engine::pg::gorder::SiftF1GWinnersC;
use crate::engine::pg::gorder::SiftRowsKeepC;
use crate::engine::pg::gorder::TAG_CONST;
use crate::engine::pg::gorder::TAG_OPER_EXPR;
use crate::engine::pg::gorder::TAG_PARAM;
use crate::engine::pg::gorder::TAG_VAR;
use crate::engine::pg::gorder::TEXTOID;
use crate::engine::pg::gorder::btree_strategy;
use crate::engine::pg::gorder::gord_answered;
use crate::engine::pg::gorder::int_key_type;
use crate::engine::pg::gorder::key_datum;
use crate::engine::pg::gorder::walk_shape_init;
use crate::engine::pg::gorder_op::rows_shape;
use crate::engine::sift_rs_eng_walk_rows_est;
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, index_close, index_open, list_len, list_nth_ptr, mcxt_delete,
    rel_meta_info, table_close, table_open,
};
use crate::store_run::sift_f1_att_leaf;
use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_wt::{
    CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow, CSiftTournOps,
};

/* ---- Public gorder entrypoints + `f1_order_ops` callbacks ---- */

unsafe fn pinned_leaf(lay: *const SiftSrcLayoutC, q: *mut c_void) -> Result<c_int, SiftError> {
    let qi = unsafe { pg::inspect_node(q) }.unwrap_or_default();
    if qi.0 != TAG_OPER_EXPR || unsafe { list_len(qi.3.cast()) } != 2 {
        return Ok(-1);
    }
    let (i0, i1) = unsafe { crate::engine::pg::preagg_pred::binary_args(qi.3.cast()) };
    if i0.0 != TAG_VAR || !(i1.0 == TAG_CONST || i1.0 == TAG_PARAM) {
        return Ok(-1);
    }
    if !int_key_type(i0.1) || btree_strategy(qi.1, i0.1)? != BT_EQUAL {
        return Ok(-1);
    }
    let lp = unsafe { sift_f1_att_leaf(lay, i0.8) };
    Ok(if lp.is_null() {
        -1
    } else {
        unsafe { lp.offset_from((*lay).leaf) as c_int }
    })
}

unsafe fn gwalk_rows_impl(
    sh: &SiftF1GWalkShapeC,
    index: *mut HostRel,
    indexqual: *mut c_void,
    sel: f64,
) -> Result<f64, SiftError> {
    let Some((lay, leaf, _, _)) = (unsafe { walk_shape_init(sh, index)? }) else {
        return Ok(-1.0);
    };
    let mut st: SiftSrcStatsC = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: caller upholds PG leaf call invariants.
    let _rs = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: index, p3: ptr::from_mut(&mut st), b0: false).try_run()?
    };
    let group = st.gord_group[leaf as usize];
    let mut pinned = false;
    let nq = unsafe { list_len(indexqual.cast()) };
    for i in 0..nq {
        let q = unsafe { list_nth_ptr(indexqual.cast(), i) };
        if group >= 0 && unsafe { pinned_leaf(lay, q)? } == group {
            pinned = true;
        }
    }
    let nd = if group >= 0 {
        st.ndistinct[group as usize]
    } else {
        0.0
    };
    Ok(sift_rs_eng_walk_rows_est(
        pinned,
        st.gord_cover[leaf as usize],
        nd,
        sel,
        sh.rows,
        GORD_SCAN_MIN.max(GORD_SCAN_MULT * sh.rows),
    ))
}

pub unsafe extern "C" fn sift_rs_f1_ord_sorted_by(
    _relid: u32,
    _is_t: bool,
    _atts: *const c_int,
    _n: c_int,
) -> bool {
    false
}

pub unsafe extern "C" fn sift_rs_f1_ord_lead_att(relid: u32, is_t: bool) -> c_int {
    if is_t {
        return 0;
    }
    let mut att = 0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            att = crate::engine::cube_abi::with_f1_rel(relid, false, |rel| {
                let rkl = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0: rel.rel, b0: false).try_run()?;
                let leaf = rkl.i32s_3;
                if leaf < 0 {
                    return Ok(0);
                }
                let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel, b0: false).try_run()?;
                let lay = rlay.p3.cast::<SiftSrcLayoutC>();
                Ok((*(*lay).leaf.add(leaf as usize)).attno)
            })?;
            Ok(())
        });
    }
    att
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_ord_scan_rows(
    spec: *const c_void,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut HostSnap,
    _router: *const c_void,
    stats: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_order_scan_rows(
                spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats, next_chunk,
                chunk_arg, keep,
            )
        });
    }
}

pub unsafe extern "C" fn sift_rs_f1_ord_rows_end(keep: *mut SiftRowsKeepC) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let k = &*(*keep).state.cast::<SiftF1GOrdKeepC>();
            if !k.reader.is_null() {
                let mut rcl =
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: k.reader);
                rcl.try_call()?;
            }
            mcxt_delete(k.cx);
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_rs_f1_ord_walk_rows(spec_p: *const CSiftAggSpec, sel: f64) -> f64 {
    let spec = unsafe { &*spec_p };
    if spec.is_table
        || (spec.rows_unbounded && !spec.vqual.is_null())
        || spec.naggs > 0
        || spec.nderive > 0
        || !spec.ext.is_null()
        || spec.text_indexoid != 0
        || !spec.jsonqual.is_null()
    {
        return -1.0;
    }
    let mut walked = -1.0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut sh = rows_shape(spec)?;
            sh.clauses = spec.vqual.cast();
            walked = crate::engine::cube_abi::with_f1_rel(spec.relid, false, |rel| {
                gwalk_rows_impl(&sh, rel.rel, spec.indexqual, sel)
            })?;
            Ok(())
        });
    }
    walked
}

/* ---- Top-N source (`order_topn_open`) ---- */

struct TopNSrc {
    cx: *mut HostMemCtx,
    heap: *mut HostRel,
    snapshot: *mut HostSnap,
    nkeys: usize,
    typid: [u32; SIFT_TOURN_MAX_KEYS],
    att: [i16; SIFT_TOURN_MAX_KEYS],
    w: SiftF1GWinnersC,
    fetched: u64,
    fetch: *mut c_void,
    slot: *mut c_void,
}

unsafe extern "C" fn topn_seed_tramp(_src: *mut c_void, t: *mut c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 4, p0: t, b0: true);
            r.try_call()
        });
    }
}

unsafe extern "C" fn topn_unused_tramp(_src: *mut c_void, _t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            Err(SiftError::Invariant {
                msg: "the Top-N source of a Format 1 index has one unit, which is read".into(),
            })
        });
    }
}

unsafe extern "C" fn topn_fetches_tramp(src: *mut c_void) -> u64 {
    unsafe { (*src.cast::<TopNSrc>()).fetched }
}

unsafe extern "C" fn topn_scan_tramp(src: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &*src.cast::<TopNSrc>();
            let nk = s.w.nkeys as usize;
            for i in 0..s.w.n as usize {
                let mut row: CSiftTopNWinRow = MaybeUninit::zeroed().assume_init();
                row.tid = *s.w.tid.add(i);
                for j in 0..nk {
                    let at = i * nk + j;
                    let nul = *s.w.nul.add(at);
                    row.nulls |= u8::from(nul) << j;
                    if !nul {
                        let rik = pg::int_key(s.typid[j], *s.w.val.add(at) as u64)?;
                        row.key[j] = rik;
                    }
                }
                let _ro = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 4, p0: t, p1: ptr::from_ref(&row).cast_mut(), b0: false).try_run()?;
            }
            Ok(())
        });
    }
}

unsafe extern "C" fn topn_fetch_tramp(
    src: *mut c_void,
    w: *const CSiftTopNWinRow,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &mut *src.cast::<TopNSrc>();
            let w = &*w;
            let n = n as usize;
            let mut keyed = 0usize;
            while keyed < n {
                let a = *attnos.add(keyed);
                let found_j = (0..s.nkeys).find(|&j| s.att[j] == a && s.typid[j] != TEXTOID);
                let Some(j) = found_j else { break };
                let nul = ((w.nulls >> j) & 1) != 0;
                *isnull.add(keyed) = nul;
                *values.add(keyed) = if nul {
                    0
                } else {
                    key_datum(s.typid[j], w.key[j]) as u64
                };
                keyed += 1;
            }
            if keyed == n {
                out = true;
                return Ok(());
            }
            let td = key_to_tid_d(w.tid);
            let blk = (u32::from(td.bi_hi) << 16) | u32::from(td.bi_lo);
            let rf = pg_leaf!(RootPage; i32s_0: 9, p0: s.fetch, p1: s.snapshot, p2: s.slot, u32s_0: blk, u32s_1: u32::from(td.ip_posid)).try_run()?;
            if !rf.b0 {
                out = false;
                return Ok(());
            }
            s.fetched += 1;
            for i in 0..n {
                let mut rg =
                    pg_leaf!(RootPage; i32s_0: 10, p0: s.slot, i32s_2: i32::from(*attnos.add(i)));
                rg.try_call()?;
                *values.add(i) = rg.u64s_0;
                *isnull.add(i) = rg.b0;
            }
            out = true;
            Ok(())
        });
    }
    out
}

unsafe extern "C" fn topn_close_tramp(src: *mut c_void) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = Box::from_raw(src.cast::<TopNSrc>());
            let mut rfe = pg_leaf!(RootPage; i32s_0: 7, p0: s.fetch, b0: true);
            let mut rsl = pg_leaf!(RootPage; i32s_0: 7, p0: s.slot, b1: true);
            let _ = rfe.try_call();
            let _ = rsl.try_call();
            table_close(s.heap, NO_LOCK)?;
            mcxt_delete(s.cx);
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_rs_f1_ord_topn_open(
    estate: *mut sift_abi::PgExecutorState,
    spec_p: *const CSiftAggTopNSpec,
    _in_p: *const c_void,
    _quals: *const c_void,
    clauses: *mut sift_abi::PgList,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let spec = &*spec_p;
            let sh = SiftF1GWalkShapeC {
                nkeys: spec.nkeys,
                key: spec.key.as_ptr(),
                lead: 0,
                collid: spec.collation[0],
                desc: spec.order[0].desc,
                nulls_first: spec.order[0].nulls_first,
                ties: spec.nkeys > 1 || spec.with_ties,
                rows: spec.rows.min(u64::from(SIFT_CORDER_MAX_ROWS) + 1),
                skip: spec.skip,
                clauses,
                relid: spec.rti,
            };
            // Read `estate->es_query_cxt` & `estate->es_snapshot` via `f1_pg_root_hooks.c`?
            // Wait: in PG `EState`, `es_snapshot` is at offset 16 and `es_query_cxt` at offset 40,
            // OR we use `sift_cpg_active_snap` / `cur_mcxt`? Wait: better to read exact `estate->es_query_cxt`
            // and `estate->es_snapshot` via a 2-line op in `f1_pg_parallel_build.c` (we have 45 lines free in `f1_pg_parallel_build.c`!).
            let res_es =
                pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: estate).try_run()?;
            let qcx: *mut HostMemCtx = res_es.p1.cast();
            let snap = res_es.p2;
            let rmc = pg_leaf!(RootMemory; i32s_0: 0, p0: qcx, p1: c"sift f1 topn".as_ptr().cast_mut(), b1: true).try_run()?;
            let cx: *mut HostMemCtx = rmc.p2.cast();
            let index = index_open(spec.indexoid, ACCESS_SHARE_LOCK)?;
            let im = rel_meta_info(index)?;
            let heap = table_open(im.indrelid, ACCESS_SHARE_LOCK)?;
            let mut w_out = GWalkWinnersOut::default();
            let mut answered = false;
            let mut eb2 = SiftErrBuf::zeroed();
            let st = crate::guard::run_ffi(&mut eb2, || {
                sift_rs_f1_gwalk_exec(
                    cx,
                    ptr::from_ref(&sh).cast(),
                    heap,
                    index,
                    snap.cast(),
                    ptr::null_mut(),
                    &mut w_out,
                    &mut answered,
                )
            });
            if st != SiftStatus::Ok || !answered {
                let _ = table_close(heap, NO_LOCK);
                let _ = index_close(index, NO_LOCK);
                mcxt_delete(cx);
                check_host_st(st, &eb2)?;
                ok = false;
                return Ok(());
            }
            gord_answered(true);
            let mut s = Box::new(TopNSrc {
                cx,
                heap,
                snapshot: snap.cast(),
                nkeys: spec.nkeys as usize,
                typid: [0; SIFT_TOURN_MAX_KEYS],
                att: [0; SIFT_TOURN_MAX_KEYS],
                w: SiftF1GWinnersC {
                    nkeys: sh.nkeys,
                    n: w_out.n,
                    room: w_out.room,
                    skipped: w_out.skipped,
                    val: w_out.val,
                    nul: w_out.nul,
                    tid: w_out.tid,
                    examined: w_out.examined,
                    fetched: w_out.fetched,
                },
                fetched: w_out.fetched,
                fetch: ptr::null_mut(),
                slot: ptr::null_mut(),
            });
            for j in 0..s.nkeys {
                s.typid[j] = spec.key[j].typid;
                s.att[j] = *im.indkey.add((spec.key[j].attno - 1) as usize);
            }
            let mut rft = pg_leaf!(RootPage; i32s_0: 8, p0: heap);
            let mut rsl = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true);
            rft.try_call()?;
            rsl.try_call()?;
            s.fetch = rft.p1;
            s.slot = rsl.p1;
            index_close(index, NO_LOCK)?;
            let skipped = s.w.skipped;
            let raw = Box::into_raw(s);
            *dst = CSiftAggTopNSource {
                ops: CSiftTournOps {
                    expand: Some(topn_unused_tramp),
                    frontier_next: Some(topn_unused_tramp),
                    scan: Some(topn_scan_tramp),
                },
                src: raw.cast(),
                device: None,
                seed: Some(topn_seed_tramp),
                fetch: Some(topn_fetch_tramp),
                close: Some(topn_close_tramp),
                fetches: Some(topn_fetches_tramp),
                skips: ptr::null(),
                skipped,
                unsorted_f2: false,
                global_order: true,
                _pad: [0; 6],
            };
            ok = true;
            Ok(())
        });
    }
    ok
}
