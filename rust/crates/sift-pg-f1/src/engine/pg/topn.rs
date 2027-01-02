use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::common::key_to_tid;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::gorder_exec::{sift_rs_f1_gwalk_exec, sift_rs_f1_order_scan_rows};
use crate::engine::pg::gorder::{
    BT_EQUAL, GORD_SCAN_MIN, GORD_SCAN_MULT, HeapRowSlot, RowReader, SIFT_CORDER_MAX_ROWS, SiftRowsKeepC, TAG_CONST,
    TAG_OPER_EXPR, TAG_PARAM, TAG_VAR, TEXTOID, WalkShape, Winners, btree_strategy, gord_answered, int_key_type,
    walk_shape_init,
};
use crate::engine::pg::gorder_op::{OrderScan, OrderSource, rows_shape};
use crate::engine::sift_rs_eng_walk_rows_est;
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::leaf::pg;
use crate::store_run::indexed_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_wt::{
    CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow, CSiftTournOps,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, PgMemCtx, RelFields, TableRel};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
/* ---- Public gorder entrypoints + `f1_order_ops` callbacks ---- */
fn pinned_leaf(lay: &SiftSrcLayoutC, q: PgRef<'_, Node>) -> Result<c_int, SiftError> {
    let qi = pg::inspect_node(Some(q)).unwrap_or_default();
    if qi.0 != TAG_OPER_EXPR || qi.args().len() != 2 {
        return Ok(-1);
    }
    let (i0, i1) = crate::engine::pg::preagg_pred::binary_args(qi.args());
    if i0.0 != TAG_VAR || !(i1.0 == TAG_CONST || i1.0 == TAG_PARAM) {
        return Ok(-1);
    }
    if !int_key_type(i0.1) || btree_strategy(qi.1, i0.1)? != BT_EQUAL {
        return Ok(-1);
    }
    Ok(indexed_leaf(lay, i0.8, false).map_or(-1, |(idx, _)| idx))
}
fn gwalk_rows_impl(
    sh: &WalkShape<'_>,
    index: &HostRel,
    indexqual: PgListRef<'_, Node>,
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
        for q in indexqual.iter().flatten() {
            if group >= 0 && pinned_leaf(lay, q)? == group {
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
pub extern "C" fn sift_rs_f1_ord_sorted_by(
    _relid: u32,
    _is_t: bool,
    _atts: Option<PgRef<'_, c_int>>,
    _n: c_int,
) -> bool {
    false
}
pub extern "C" fn sift_rs_f1_ord_lead_att(relid: u32, is_t: bool) -> c_int {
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
            let source = match index.as_ref() {
                Some(index) => OrderSource::Index(index, opt_slice(keys.cast(), nkeys.max(0) as usize)),
                None => OrderSource::Table(&*quals.cast()),
            };
            let order = OrderScan {
                spec: &*spec.cast(),
                rows: &*rows,
                totals: totals.as_ref(),
                star: star.as_ref(),
                heap: &*heap,
                source,
                snap: snap.as_ref(),
                stats: &mut *stats.cast(),
            };
            let next = (!next_chunk.is_null()).then_some(|scan: &mut crate::abi::ws::SiftF1ScanC| {
                let chunk =
                    pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 7, p0: next_chunk.cast_mut(), p1: chunk_arg)
                        .try_run()?;
                scan.bridge = chunk.p2;
                Ok(chunk.b0)
            });
            sift_rs_f1_order_scan_rows(order, next, keep.cast::<SiftRowsKeepC>().as_mut())
        });
    }
}
pub extern "C" fn sift_rs_f1_ord_rows_end(keep: Option<&mut SiftRowsKeepC>) {
    let Some(keep) = keep else { return };
    unsafe {
        pg_global::result(|| {
            let k = keep.state.take().ok_or_else(|| SiftError::invariant("missing ordered scan state"))?;
            let k = k.as_ref();
            if let Some(reader) = k.reader {
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: reader.as_ptr()).try_run()?;
            }
            crate::pg::mcxt::host_mcxt_delete(k.cx.as_ptr())?;
            Ok(())
        });
    }
}
pub extern "C" fn sift_rs_f1_ord_walk_rows(spec: Option<&CSiftAggSpec>, sel: f64) -> f64 {
    let Some(spec) = spec else { return -1.0 };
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
            sh.clauses = PgListRef::from_raw(spec.vqual.cast());
            walked = crate::engine::cube_abi::with_f1_rel(spec.relid, false, |rel| {
                gwalk_rows_impl(&sh, rel, PgListRef::from_raw(spec.indexqual.cast()), sel)
            })?;
            Ok(())
        });
    }
    walked
}
/* ---- Top-N source (`order_topn_open`) ---- */
struct TopNSrc<'a> {
    /// The type and the heap column of each key.
    keys: Vec<(u32, i16)>,
    winners: Winners,
    fetched: u64,
    reader: RowReader<'a>,
    slot: HeapRowSlot,
    _heap: OpenRel<TableRel>,
    _cx: PgMemCtx<'a>,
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
    unsafe { (&*src.cast::<TopNSrc<'_>>()).fetched }
}
unsafe extern "C" fn topn_scan_tramp(src: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pg_global::result(|| {
            let s = &*src.cast::<TopNSrc<'_>>();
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
            let s = &mut *src.cast::<TopNSrc<'_>>();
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
    drop(unsafe { sift_pg_base::guard::take_raw_box(src.cast::<TopNSrc<'_>>()) });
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
                clauses: PgListRef::from_raw(clauses.cast()),
                relid: spec.rti,
            };
            let res_es = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: estate).try_run()?;
            let qcx: *mut HostMemCtx = res_es.p1.cast();
            let snap = res_es.p2.cast::<HostSnap>().as_ref();
            let cx = PgMemCtx::growing(sift_pg_base::pg::context(qcx), c"sift f1 topn")?;
            let index = OpenRel::<IndexRel>::open(spec.indexoid, LockMode::ACCESS_SHARE)?.locked_to_commit();
            let oid = index.indexed_table().ok_or_else(|| SiftError::invariant("index has no table"))?;
            let heap = OpenRel::<TableRel>::open(oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
            let (answered, winners) = sift_rs_f1_gwalk_exec(cx.mcxt(), &sh, &heap, &index, snap, None)?;
            if !answered {
                return Ok(());
            }
            gord_answered(true);
            let keys = sh
                .keys
                .iter()
                .map(|key| {
                    let att = index
                        .index_attno((key.attno - 1) as usize)
                        .ok_or_else(|| SiftError::invariant("missing order key"))?;
                    Ok((key.typid, att))
                })
                .collect::<Result<Vec<_>, SiftError>>()?;
            let (skipped, fetched) = (winners.skipped, winners.fetched);
            let (reader, slot) = (RowReader::open(&heap, snap)?, HeapRowSlot::for_table(&heap)?);
            let s = Box::new(TopNSrc { _cx: cx, _heap: heap, keys, winners, fetched, reader, slot });
            drop(index);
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
