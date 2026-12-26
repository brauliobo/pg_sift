//! Public Format 1 gorder/Top-N entrypoints and `f1_order_ops` vtable callbacks.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_pwt_ffi::abi_wt::{
    CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow, CSiftTournOps,
};
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::gorder::GWalkWinnersOut;
use crate::r3_f1_bm_ffi::f1_engine::gorder_exec::{
    sift_rs_f1_gwalk_exec, sift_rs_f1_order_scan_rows,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_gorder::{
    BT_EQUAL, GORD_SCAN_MIN, GORD_SCAN_MULT, SIFT_CORDER_MAX_ROWS, SIFT_TOURN_MAX_KEYS,
    SiftF1GOrdKeepC, SiftF1GWalkShapeC, SiftF1GWinnersC, SiftF1RelC, SiftRowsKeepC, TAG_CONST,
    TAG_OP_EXPR, TAG_PARAM, TAG_VAR, TEXTOID, btree_strategy, gord_answered, int_key_type,
    key_datum, walk_shape_init,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_gorder_op::rows_shape;
use crate::r3_f1_bm_ffi::f1_engine::sift_rs_eng_walk_rows_est;
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, index_close, index_open, list_len,
    list_nth_ptr, mcxt_delete, rel_meta_info, table_close, table_open,
};
use crate::r3_f1_ws_ffi::amscan::key_to_tid_d;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible};
use crate::r3_f1_ws_ffi::store_ops::sift_f1_att_leaf;

/* ---- Public gorder entrypoints + `f1_order_ops` callbacks ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_gwalk(
    cx: *mut HostMemCtx,
    sh: *const SiftF1GWalkShapeC,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    keep: *mut c_void,
    w: *mut SiftF1GWinnersC,
) -> bool {
    let mut out = GWalkWinnersOut {
        n: 0,
        room: 0,
        skipped: 0,
        val: ptr::null_mut(),
        nul: ptr::null_mut(),
        tid: ptr::null_mut(),
        examined: 0,
        fetched: 0,
    };
    let mut ok = false;
    unsafe {
        *w = SiftF1GWinnersC {
            nkeys: (*sh).nkeys,
            ..SiftF1GWinnersC::default()
        };
        pg_rs_call(index, |eb| {
            sift_rs_f1_gwalk_exec(
                cx,
                sh.cast(),
                heap,
                index,
                snap,
                keep,
                &mut out,
                &mut ok,
                eb,
            )
        });
        (*w).n = out.n;
        (*w).room = out.room;
        (*w).skipped = out.skipped;
        (*w).val = out.val;
        (*w).nul = out.nul;
        (*w).tid = out.tid;
        (*w).examined = out.examined;
        (*w).fetched = out.fetched;
    }
    ok
}

unsafe fn pinned_leaf(lay: *const SiftSrcLayoutC, q: *mut c_void) -> Result<c_int, SiftError> {
    let mut qi = SiftF1APgReq::sub(1).i(1, 0).p(0, q);
    unsafe { call1_infallible(1, &mut qi) };
    if qi.i32s[2] != TAG_OP_EXPR || unsafe { list_len(qi.p[1]) } != 2 {
        return Ok(-1);
    }
    let a0 = unsafe { list_nth_ptr(qi.p[1], 0) };
    let a1 = unsafe { list_nth_ptr(qi.p[1], 1) };
    let mut i0 = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
    let mut i1 = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
    unsafe {
        call1_infallible(1, &mut i0);
        call1_infallible(1, &mut i1);
    }
    if i0.i32s[2] != TAG_VAR || !(i1.i32s[2] == TAG_CONST || i1.i32s[2] == TAG_PARAM) {
        return Ok(-1);
    }
    if !int_key_type(i0.u32s[0]) || unsafe { btree_strategy(qi.u32s[0], i0.u32s[0])? } != BT_EQUAL {
        return Ok(-1);
    }
    let lp = unsafe { sift_f1_att_leaf(lay, i0.i32s[4]) };
    Ok(if lp.is_null() {
        -1
    } else {
        unsafe { lp.offset_from((*lay).leaf) as c_int }
    })
}

unsafe fn gwalk_rows_impl(
    sh: &SiftF1GWalkShapeC,
    index: *mut c_void,
    indexqual: *mut c_void,
    sel: f64,
) -> Result<f64, SiftError> {
    let Some((lay, leaf, _, _)) = (unsafe { walk_shape_init(sh, index)? }) else {
        return Ok(-1.0);
    };
    let mut st: SiftSrcStatsC = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut rs = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 2)
        .p(0, index)
        .p(3, ptr::from_mut(&mut st).cast())
        .b(0, false);
    unsafe { f1a2_try(2, &mut rs)? };
    let group = st.gord_group[leaf as usize];
    let mut pinned = false;
    let nq = unsafe { list_len(indexqual) };
    for i in 0..nq {
        let q = unsafe { list_nth_ptr(indexqual, i) };
        if group >= 0 && unsafe { pinned_leaf(lay, q)? } == group {
            pinned = true;
        }
    }
    let nd = if group >= 0 {
        st.ndistinct[group as usize]
    } else {
        0.0
    };
    Ok(unsafe {
        sift_rs_eng_walk_rows_est(
            pinned,
            st.gord_cover[leaf as usize],
            nd,
            sel,
            sh.rows,
            GORD_SCAN_MIN.max(GORD_SCAN_MULT * sh.rows),
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_gwalk_rows(
    sh: *const SiftF1GWalkShapeC,
    _heap: *mut c_void,
    index: *mut c_void,
    indexqual: *mut c_void,
    sel: f64,
) -> f64 {
    let mut out = -1.0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = gwalk_rows_impl(&*sh, index, indexqual, sel)?;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_ord_sorted_by(
    _relid: u32,
    _is_t: bool,
    _atts: *const c_int,
    _n: c_int,
) -> bool {
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_ord_lead_att(relid: u32, is_t: bool) -> c_int {
    if is_t {
        return 0;
    }
    let mut att = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, false);
                f1a2_try(2, &mut rop)?;
                let res = (|| -> Result<c_int, SiftError> {
                    let mut rkl = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 4)
                        .p(0, rel.rel)
                        .b(0, false);
                    f1a2_try(2, &mut rkl)?;
                    let leaf = rkl.i32s[3];
                    if leaf < 0 {
                        return Ok(0);
                    }
                    let mut rlay = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 1)
                        .p(0, rel.rel)
                        .b(0, false);
                    f1a2_try(2, &mut rlay)?;
                    let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
                    Ok((*(*lay).leaf.add(leaf as usize)).attno)
                })();
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                att = res?;
                Ok(())
            })
        });
    }
    att
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_ord_scan_rows(
    spec: *const c_void,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut c_void,
    _router: *const c_void,
    stats: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_order_scan_rows(
                spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats, next_chunk,
                chunk_arg, keep, eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_ord_rows_end(keep: *mut SiftRowsKeepC) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let k = &*(*keep).state.cast::<SiftF1GOrdKeepC>();
                if !k.reader.is_null() {
                    let mut rcl = SiftF1APgReq::sub(1).i(1, 0).i(2, 6).p(0, k.reader);
                    f1a2_try(2, &mut rcl)?;
                }
                mcxt_delete(k.cx);
                Ok(())
            })
        });
    }
}

#[unsafe(no_mangle)]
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut sh = rows_shape(spec)?;
                sh.clauses = spec.vqual;
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, spec.relid)
                    .b(0, true)
                    .b(1, false);
                f1a2_try(2, &mut rop)?;
                let r = gwalk_rows_impl(&sh, rel.rel, spec.indexqual, sel);
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                walked = r?;
                Ok(())
            })
        });
    }
    walked
}

/* ---- Top-N source (`order_topn_open`) ---- */

struct TopNSrc {
    cx: *mut HostMemCtx,
    heap: *mut c_void,
    snapshot: *mut c_void,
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r = SiftF1APgReq::sub(0).i(1, 4).i(2, 4).p(0, t).b(0, true);
                f1a2_try(3, &mut r)
            })
        });
    }
}

unsafe extern "C" fn topn_unused_tramp(_src: *mut c_void, _t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                Err(SiftError::Invariant {
                    msg: "the Top-N source of a Format 1 index has one unit, which is read".into(),
                })
            })
        });
    }
}

unsafe extern "C" fn topn_fetches_tramp(src: *mut c_void) -> u64 {
    unsafe { (*src.cast::<TopNSrc>()).fetched }
}

unsafe extern "C" fn topn_scan_tramp(src: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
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
                            let mut rik = SiftF1APgReq::sub(2)
                                .i(1, 4)
                                .i(2, 2)
                                .u(0, s.typid[j])
                                .u64v(0, *s.w.val.add(at) as u64);
                            call1(0, &mut rik)?;
                            row.key[j] = rik.i64s[0];
                        }
                    }
                    let mut ro = SiftF1APgReq::sub(0)
                        .i(1, 4)
                        .i(2, 4)
                        .p(0, t)
                        .p(1, ptr::from_ref(&row).cast_mut().cast())
                        .b(0, false);
                    f1a2_try(3, &mut ro)?;
                }
                Ok(())
            })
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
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
                let mut rf = SiftF1APgReq::sub(9)
                    .p(0, s.fetch)
                    .p(1, s.snapshot)
                    .p(2, s.slot)
                    .u(0, blk)
                    .u(1, u32::from(td.ip_posid));
                call3(20, &mut rf)?;
                if !rf.b[0] {
                    out = false;
                    return Ok(());
                }
                s.fetched += 1;
                for i in 0..n {
                    let mut rg = SiftF1APgReq::sub(10)
                        .p(0, s.slot)
                        .i(2, i32::from(*attnos.add(i)));
                    call3(20, &mut rg)?;
                    *values.add(i) = rg.u64s[0];
                    *isnull.add(i) = rg.b[0];
                }
                out = true;
                Ok(())
            })
        });
    }
    out
}

unsafe extern "C" fn topn_close_tramp(src: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = Box::from_raw(src.cast::<TopNSrc>());
                let mut rfe = SiftF1APgReq::sub(7).p(0, s.fetch).b(0, true);
                let mut rsl = SiftF1APgReq::sub(7).p(0, s.slot).b(1, true);
                call3_infallible(20, &mut rfe);
                call3_infallible(20, &mut rsl);
                table_close(s.heap, NO_LOCK)?;
                mcxt_delete(s.cx);
                Ok(())
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_ord_topn_open(
    estate: *mut c_void,
    spec_p: *const CSiftAggTopNSpec,
    _in_p: *const c_void,
    _quals: *const c_void,
    clauses: *mut c_void,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let spec = &*spec_p;
                let sh = SiftF1GWalkShapeC {
                    nkeys: spec.nkeys,
                    key: spec.key.as_ptr().cast(),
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
                // Read `estate->es_query_cxt` & `estate->es_snapshot` via `f1_leaf_a3.c`?
                // Wait: in PG `EState`, `es_snapshot` is at offset 16 and `es_query_cxt` at offset 40,
                // OR we use `sift_cpg_active_snap` / `cur_mcxt`? Wait: better to read exact `estate->es_query_cxt`
                // and `estate->es_snapshot` via a 2-line op in `f1_leaf_a2.c` (we have 45 lines free in `f1_leaf_a2.c`!).
                let mut res_es = SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, estate);
                f1a2_try(2, &mut res_es)?;
                let qcx: *mut HostMemCtx = res_es.p[1].cast();
                let snap = res_es.p[2];
                let mut rmc = SiftF1APgReq::sub(0)
                    .p(0, qcx.cast())
                    .p(1, c"sift f1 topn".as_ptr().cast_mut().cast())
                    .b(1, true);
                call3(10, &mut rmc)?;
                let cx: *mut HostMemCtx = rmc.p[2].cast();
                let index = index_open(spec.indexoid, ACCESS_SHARE_LOCK)?;
                let im = rel_meta_info(index)?;
                let heap = table_open(im.indrelid, ACCESS_SHARE_LOCK)?;
                let mut w_out = GWalkWinnersOut {
                    n: 0,
                    room: 0,
                    skipped: 0,
                    val: ptr::null_mut(),
                    nul: ptr::null_mut(),
                    tid: ptr::null_mut(),
                    examined: 0,
                    fetched: 0,
                };
                let mut answered = false;
                let mut eb2 = SiftErrBuf::zeroed();
                let st = sift_rs_f1_gwalk_exec(
                    cx,
                    ptr::from_ref(&sh).cast(),
                    heap,
                    index,
                    snap,
                    ptr::null_mut(),
                    &mut w_out,
                    &mut answered,
                    &mut eb2,
                );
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
                    snapshot: snap,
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
                let mut rft = SiftF1APgReq::sub(8).p(0, heap);
                let mut rsl = SiftF1APgReq::sub(8).p(0, heap).b(1, true);
                call3(20, &mut rft)?;
                call3(20, &mut rsl)?;
                s.fetch = rft.p[1];
                s.slot = rsl.p[1];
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
            })
        });
    }
    ok
}
