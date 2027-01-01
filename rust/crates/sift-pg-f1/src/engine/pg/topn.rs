use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::common::key_to_tid;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::gorder_exec::{sift_rs_f1_gwalk_exec, sift_rs_f1_order_scan_rows};
use crate::engine::pg::gorder::{
    BT_EQUAL, GORD_SCAN_MIN, GORD_SCAN_MULT, HeapRowSlot, RowReader, SIFT_CORDER_MAX_ROWS, SiftF1GOrdKeepC,
    SiftRowsKeepC, TAG_CONST, TAG_OPER_EXPR, TAG_PARAM, TAG_VAR, TEXTOID, WalkShape, Winners, btree_strategy,
    gord_answered, int_key_type, walk_shape_init,
};
use crate::engine::pg::gorder_op::rows_shape;
use crate::engine::sift_rs_eng_walk_rows_est;
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, index_close, index_open, list_len, mcxt_delete, rel_meta_info, table_close, table_open,
};
use crate::store_run::sift_f1_att_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_wt::{
    CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow, CSiftTournOps,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;
/* ---- Public gorder entrypoints + `f1_order_ops` callbacks ---- */
unsafe fn pinned_leaf(lay: *const SiftSrcLayoutC, q: *mut sift_abi::PgNode) -> Result<c_int, SiftError> {
    let qi = unsafe { pg::inspect_node(q.cast()) }.unwrap_or_default();
    if qi.0 != TAG_OPER_EXPR || unsafe { list_len(qi.3.cast()) } != 2 {
        return Ok(-1);
    }
    let (i0, i1) = crate::engine::pg::preagg_pred::binary_args(unsafe {
        sift_pg_base::pg::borrow::PgListRef::from_raw(qi.3.cast())
    });
    if i0.0 != TAG_VAR || !(i1.0 == TAG_CONST || i1.0 == TAG_PARAM) {
        return Ok(-1);
    }
    if !int_key_type(i0.1) || btree_strategy(qi.1, i0.1)? != BT_EQUAL {
        return Ok(-1);
    }
    let lp = unsafe { sift_f1_att_leaf(lay, i0.8) };
    Ok(if lp.is_null() { -1 } else { unsafe { lp.offset_from((&*lay).leaf) as c_int } })
}
unsafe fn gwalk_rows_impl(
    sh: &WalkShape<'_>,
    index: &HostRel,
    indexqual: *mut sift_abi::PgList,
    sel: f64,
) -> Result<f64, SiftError> {
    unsafe {
        let Some((lay, leaf, _, _)) = walk_shape_init(sh, index)? else {
            return Ok(-1.0);
        };
        let mut st: SiftSrcStatsC = sift_pg_base::zero::FromZeros::new_zeroed();
        let _rs =
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: index.as_ptr(), p3: ptr::from_mut(&mut st), b0: false).try_run()?
    ;
        let group = st.gord_group[leaf as usize];
        let mut pinned = false;
        for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(indexqual.cast()) {
            if group >= 0 && pinned_leaf(lay, q.cast())? == group {
                pinned = true;
            }
        }
        let nd = if group >= 0 { st.ndistinct[group as usize] } else { 0.0 };
        Ok(sift_rs_eng_walk_rows_est(
            pinned,
            st.gord_cover[leaf as usize],
            nd,
            sel,
            sh.rows,
            GORD_SCAN_MIN.max(GORD_SCAN_MULT * sh.rows),
        ))
    }
}
pub unsafe extern "C" fn sift_rs_f1_ord_sorted_by(_relid: u32, _is_t: bool, _atts: *const c_int, _n: c_int) -> bool {
    false
}
pub unsafe extern "C" fn sift_rs_f1_ord_lead_att(relid: u32, is_t: bool) -> c_int {
    if is_t {
        return 0;
    }
    let mut att = 0;
    unsafe {
        pg_global::result(|| {
            att = crate::engine::cube_abi::with_f1_rel(relid, false, |rel| {
                let rkl = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0: rel.as_ptr(), b0: false)
                    .try_run()?;
                let leaf = rkl.i32s_3;
                if leaf < 0 {
                    return Ok(0);
                }
                let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.as_ptr(), b0: false)
                    .try_run()?;
                let lay = &*rlay.p3.cast::<SiftSrcLayoutC>();
                Ok(opt_slice(lay.leaf, lay.nleaves.max(0) as usize)[leaf as usize].attno)
            })?;
            Ok(())
        });
    }
    att
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_ord_scan_rows(
    spec: *const sift_abi::handles::SiftAggSpec,
    rows: *mut sift_abi::handles::SiftAggRows,
    totals: *mut sift_abi::handles::SiftAggGroup,
    star: *mut sift_abi::handles::SiftAggStarRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
    quals: *const sift_abi::handles::SiftStoreQuals,
    snap: *mut HostSnap,
    _router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut sift_abi::handles::SiftRowsKeep,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_order_scan_rows(
                spec.cast(),
                rows.cast(),
                totals.cast(),
                star.cast(),
                heap,
                index,
                keys.cast(),
                nkeys,
                quals.cast(),
                snap,
                stats.cast(),
                next_chunk,
                chunk_arg,
                keep.cast(),
            )
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_ord_rows_end(keep: *mut SiftRowsKeepC) {
    unsafe {
        pg_global::result(|| {
            let k = &*(&*keep).state.cast::<SiftF1GOrdKeepC>();
            if !k.reader.is_null() {
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: k.reader).try_run()?;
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
        || spec.calls.count() > 0
        || spec.nderive > 0
        || !spec.ext.is_null()
        || spec.text_indexoid != 0
        || !spec.jsonqual.is_null()
    {
        return -1.0;
    }
    let mut walked = -1.0;
    unsafe {
        pg_global::result(|| {
            let mut sh = rows_shape(spec)?;
            sh.clauses = spec.vqual.cast();
            walked = crate::engine::cube_abi::with_f1_rel(spec.relid, false, |rel| {
                gwalk_rows_impl(&sh, rel, spec.indexqual.cast(), sel)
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
    /// The type and the heap column of each key.
    keys: Vec<(u32, i16)>,
    winners: Winners,
    fetched: u64,
    reader: RowReader,
    slot: HeapRowSlot,
}
unsafe extern "C" fn topn_seed_tramp(_src: *mut c_void, t: *mut c_void) {
    unsafe {
        pg_global::result(|| {
            let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 4, p0: t, b0: true);
            r.try_call()
        });
    }
}
unsafe extern "C" fn topn_unused_tramp(_src: *mut c_void, _t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_global::result(|| {
            Err(SiftError::invariant("the Top-N source of a Format 1 index has one unit, which is read"))
        });
    }
}
unsafe extern "C" fn topn_fetches_tramp(src: *mut c_void) -> u64 {
    unsafe { (&*src.cast::<TopNSrc>()).fetched }
}
unsafe extern "C" fn topn_scan_tramp(src: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_global::result(|| {
            let s = &*src.cast::<TopNSrc>();
            for (tid, values, nulls) in s.winners.rows(s.keys.len()) {
                let mut row = CSiftTopNWinRow { tid, ..CSiftTopNWinRow::default() };
                for (j, (&value, &null)) in values.iter().zip(nulls).enumerate() {
                    row.nulls |= u8::from(null) << j;
                    if !null {
                        row.key[j] = pg::int_key(s.keys[j].0, value as u64)?;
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
        pg_global::result(|| {
            let s = &mut *src.cast::<TopNSrc>();
            let w = &*w;
            let (n, mut keyed) = (n as usize, 0usize);
            let att_sl = opt_slice(attnos, n);
            let val_sl = opt_slice_mut(values, n);
            let nul_sl = opt_slice_mut(isnull, n);
            for (idx, &a) in att_sl.iter().enumerate() {
                let found = s.keys.iter().position(|&(typid, att)| att == a && typid != TEXTOID);
                let Some(j) = found else { break };
                let nul = ((w.nulls >> j) & 1) != 0;
                nul_sl[idx] = nul;
                val_sl[idx] = if nul { 0 } else { sift_abi::datum::from_int(s.keys[j].0, w.key[j]) as u64 };
                keyed = idx + 1;
            }
            if keyed == n {
                out = true;
                return Ok(());
            }
            if !s.reader.read(&key_to_tid(w.tid), &s.slot)? {
                out = false;
                return Ok(());
            }
            s.fetched += 1;
            for ((&att, value), null) in att_sl.iter().zip(val_sl).zip(nul_sl) {
                let read = s.slot.attribute(att)?;
                (*value, *null) = (read.unwrap_or(0), read.is_none());
            }
            out = true;
            Ok(())
        });
    }
    out
}
unsafe extern "C" fn topn_close_tramp(src: *mut c_void) {
    unsafe {
        pg_global::result(|| {
            let Some(s) = sift_pg_base::guard::take_raw_box(src.cast::<TopNSrc>()) else {
                return Ok(());
            };
            let TopNSrc { cx, heap, reader, slot, .. } = *s;
            drop((reader, slot));
            table_close(heap, NO_LOCK)?;
            mcxt_delete(cx);
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_ord_topn_open(
    estate: *mut sift_abi::PgExecutorState,
    spec_p: *const CSiftAggTopNSpec,
    _in_p: *const sift_abi::handles::SiftAggInput,
    _quals: *const sift_abi::handles::SiftAggVexpr,
    clauses: *mut sift_abi::PgList,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            let spec = &*spec_p;
            let sh = WalkShape {
                keys: &spec.key[..spec.nkeys as usize],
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
            let res_es = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: estate).try_run()?;
            let qcx: *mut HostMemCtx = res_es.p1.cast();
            let snap = res_es.p2;
            let cx = crate::root::pg_callbacks::mcxt_create_mem(qcx, c"sift f1 topn")?;
            let index = index_open(spec.indexoid, ACCESS_SHARE_LOCK)?;
            let im = rel_meta_info(index)?;
            let heap = table_open(im.indrelid, ACCESS_SHARE_LOCK)?;
            let gw_res = sift_rs_f1_gwalk_exec(cx, &sh, &*heap, &*index, snap.cast(), None);
            let Ok((true, winners)) = gw_res else {
                let _ = table_close(heap, NO_LOCK);
                let _ = index_close(index, NO_LOCK);
                mcxt_delete(cx);
                gw_res?;
                ok = false;
                return Ok(());
            };
            gord_answered(true);
            let indkey = opt_slice(im.indkey, im.natts as usize);
            let keys = sh.keys.iter().map(|key| (key.typid, indkey[(key.attno - 1) as usize])).collect();
            let (skipped, fetched) = (winners.skipped, winners.fetched);
            let (reader, slot) = (RowReader::open(&*heap, snap.cast())?, HeapRowSlot::for_table(&*heap)?);
            let s = Box::new(TopNSrc { cx, heap, keys, winners, fetched, reader, slot });
            index_close(index, NO_LOCK)?;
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
