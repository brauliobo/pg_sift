use super::rows::sift_rs_agg_rows_next;
use crate::abi::bridges::sift_rs_topn_sort_win_ord;
use crate::abi::par::{SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP, SAGG_OUT_KEY, SAGG_OUT_TOTAL, SIFT_WIN_BATCH_CAP};
use crate::abi::pg_leaves::{
    ExecDropSingleTupleTableSlot, c_try, datum_copy_try, exprType, invariant_check, list_iter_ptr, node_fields,
    pg_type_len_byval, plan_rte, pwt_pg_entry, sift_pwt_buffer_fetch, sift_pwt_fetch, sift_pwt_index_fetch, table_open,
    table_slot_create, u64_p,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use crate::abi::win_topn::CSiftAggScanSrc;
use crate::host::sift_mem_allocset_create;
use crate::pg::externs::{MemoryContextReset, sift_rs_owned_drop, table_close};
use crate::topn::rows::CSiftAggRows;
use core::ptr;
use sift_abi::PgList;
use sift_abi::handles::SiftRsOwned;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel};
use sift_agg_exec::unnest::plan::WinOrdItem;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg;
/* ---- 3. SiftAggRowBatch ---- */
#[derive(Copy, Clone, Debug)]
struct DimFetchState {
    heap: *mut HostRel,
    slot: *mut sift_abi::HostSlot,
    key_idx: i32,
    is_heap: bool,
}
impl Default for DimFetchState {
    fn default() -> Self {
        Self { heap: ptr::null_mut(), slot: ptr::null_mut(), key_idx: -1, is_heap: false }
    }
}
#[derive(Debug)]
pub struct CSiftAggRowBatch {
    own: *mut SiftRsOwned,
    mcx: *mut HostMemCtx,
    nout: usize,
    has_fact_heap: bool,
    has_dim_heap: bool,
    typlen: Vec<i16>,
    typbyval: Vec<bool>,
    attno: Vec<i16>,
    dim_of_out: Vec<i32>,
    dims: [DimFetchState; SIFT_STAR_MAX_DIMS],
    ndims: usize,
    vals: Vec<Vec<u64>>,
    nulls: Vec<Vec<bool>>,
    count: usize,
    at: usize,
    eof: bool,
}
pub extern "C" fn sift_agg_row_batch_new(
    parent: Option<PgRef<'_, HostMemCtx>>,
    spec: Option<&CSiftAggSpec>,
    tlist: Option<PgRef<'_, PgList>>,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
) -> *mut CSiftAggRowBatch {
    let (parent, tlist, estate) = (parent.as_ptr(), tlist.as_ptr(), estate.as_ptr());
    unsafe {
        pwt_pg_entry(|| {
            let spec = spec.ok_or_else(|| SiftError::invariant("missing row batch spec"))?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(parent);
            let res = (|| -> Result<*mut CSiftAggRowBatch, SiftError> {
                let mcx = c_try(|| sift_mem_allocset_create(parent, c"sift agg row batch".as_ptr()))?;
                let nout = spec.nout.max(0) as usize;
                let ndims = if !spec.ext.is_null() { (*spec.ext).ndims.max(0) as usize } else { 0 };
                let mut typlen = vec![0i16; nout];
                let mut typbyval = vec![false; nout];
                let mut attno = vec![0i16; nout];
                let mut dim_of_out = vec![-1i32; nout];
                let mut dims = [DimFetchState::default(); SIFT_STAR_MAX_DIMS];
                let (mut has_fact_heap, mut has_dim_heap) = (false, false);
                let spec_out = sift_pg_base::guard::opt_slice(spec.out, nout);
                for (i, te) in list_iter_ptr::<u8>(tlist.cast()).enumerate() {
                    let expr: *mut u8 = u64_p(node_fields::target(live(te)?)[0]);
                    let et = c_try(|| exprType(expr.cast()))?;
                    let (tl, bv) = pg_type_len_byval(et)?;
                    typlen[i] = tl;
                    typbyval[i] = bv;
                    let out = &spec_out[i];
                    if out.from == SAGG_OUT_HEAP {
                        has_fact_heap = true;
                        attno[i] = node_fields::var(live(expr)?)[1] as i64 as i16;
                    } else if out.from == SAGG_OUT_DIM_HEAP {
                        let vf = node_fields::var(live(expr)?);
                        let d = spec.keys[out.at as usize].dim as usize;
                        has_dim_heap = true;
                        attno[i] = vf[1] as i64 as i16;
                        dim_of_out[i] = d as i32;
                        if dims[d].heap.is_null() {
                            let rte =
                                plan_rte(None, estate.cast::<sift_abi::PgExecutorState>().as_ref(), vf[0] as u32, 0)?;
                            let relid = rte[0] as u32;
                            let heap = c_try(|| table_open(relid, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?;
                            let is_heap =
                                (*heap.cast::<pg::RelationData>()).rd_tableam == pg::GetHeapamTableAmRoutine();
                            let sl = c_try(|| table_slot_create(heap, ptr::null_mut()))?;
                            dims[d] = DimFetchState { heap, slot: sl, key_idx: out.at, is_heap };
                        }
                    }
                }
                let batch = CSiftAggRowBatch {
                    own: ptr::null_mut(),
                    mcx: mcx.cast(),
                    nout,
                    has_fact_heap,
                    has_dim_heap,
                    typlen,
                    typbyval,
                    attno,
                    dim_of_out,
                    dims,
                    ndims,
                    vals: (0..SIFT_WIN_BATCH_CAP).map(|_| vec![0u64; nout]).collect(),
                    nulls: (0..SIFT_WIN_BATCH_CAP).map(|_| vec![true; nout]).collect(),
                    count: 0,
                    at: 0,
                    eof: false,
                };
                let (batch, own) = pg_own_box(parent, batch)?;
                (*batch).own = own;
                Ok(batch)
            })();
            drop(_old_mcxt);
            res
        })
    }
}
pub extern "C" fn sift_agg_row_batch_end(b: Option<&mut CSiftAggRowBatch>) {
    let Some(b) = b else {
        return;
    };
    unsafe {
        pwt_pg_entry(|| {
            let (own, mcx, dims) = (b.own, b.mcx, b.dims);
            for dim in dims.iter().filter(|dim| !dim.heap.is_null()) {
                c_try(|| ExecDropSingleTupleTableSlot(dim.slot))?;
                c_try(|| table_close(dim.heap, sift_pg_base::pg::LockMode::NO_LOCK.as_raw()))?;
            }
            c_try(|| MemoryContextDelete(mcx))?;
            sift_rs_owned_drop(own);
            Ok(())
        });
    }
}
#[inline]
fn copy_slot_attr(
    b: &mut CSiftAggRowBatch,
    p: usize,
    i: usize,
    slot: &sift_abi::HostSlot,
    att: i16,
) -> Result<(), SiftError> {
    let val = slot.value((att - 1) as usize)?;
    b.nulls[p][i] = val.is_none();
    b.vals[p][i] = match val {
        None => 0,
        Some(v) => datum_copy_try(v as u64, b.typbyval[i], i32::from(b.typlen[i]))?,
    };
    Ok(())
}
fn fill_dim_batch(
    b: &mut CSiftAggRowBatch,
    d: usize,
    n: usize,
    tids: &[u64; SIFT_WIN_BATCH_CAP],
    nulls: &[bool; SIFT_WIN_BATCH_CAP],
    snap: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostSnap>>,
) -> Result<(), SiftError> {
    let snap = snap.map_or(core::ptr::null_mut(), |s| s.as_ptr());
    let mut dord = [WinOrdItem::default(); SIFT_WIN_BATCH_CAP];
    let mut dn = 0usize;
    for p in 0..n {
        if !nulls[p] && dn < SIFT_WIN_BATCH_CAP {
            dord[dn] = WinOrdItem { src: 0, tid: tids[p], pos: p as i32 };
            dn += 1;
        }
    }
    unsafe {
        sift_rs_topn_sort_win_ord(&mut dord[..dn]);
        let mut last_tid = u64::MAX;
        let mut buf: i32 = INVALID_BUFFER;
        let mut cur_blk: u32 = INVALID_BLOCK_NUMBER;
        let dim = b.dims[d];
        let res = (|| -> Result<(), SiftError> {
            for item in dord.iter().take(dn) {
                let p = item.pos as usize;
                if item.tid != last_tid {
                    let valid = if dim.is_heap {
                        c_try(|| {
                            sift_pwt_buffer_fetch(dim.heap, dim.slot, item.tid, snap, &raw mut buf, &raw mut cur_blk)
                        })?
                    } else {
                        c_try(|| sift_pwt_fetch(dim.heap, dim.slot, item.tid, snap))?
                    };
                    invariant_check(valid, "a dimension row the scan kept is not in the heap")?;
                    last_tid = item.tid;
                }
                for i in 0..b.nout {
                    if b.dim_of_out[i] == d as i32 {
                        copy_slot_attr(b, p, i, &*dim.slot, b.attno[i])?;
                    }
                }
            }
            Ok(())
        })();
        let mut res = res;
        if buf != INVALID_BUFFER {
            res = res.and((&*dim.slot).clear().map_err(SiftError::from));
            res = res.and(c_try(|| sift_pg_base::pg::buf::release_buffer(buf)));
        }
        res
    }
}
fn fill_row_batch<'a>(
    b: &mut CSiftAggRowBatch,
    rows: &mut CSiftAggRows,
    spec: &CSiftAggSpec,
    sources: impl Fn(usize) -> &'a CSiftAggScanSrc,
    total: impl Fn(usize) -> (u64, bool),
    snap: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostSnap>>,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| MemoryContextReset(b.mcx))?;
        b.count = 0;
        b.at = 0;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.mcx);
        let res = (|| -> Result<usize, SiftError> {
            let mut fact_ord = [WinOrdItem::default(); SIFT_WIN_BATCH_CAP];
            let mut dim_tids = [[0u64; SIFT_WIN_BATCH_CAP]; SIFT_STAR_MAX_DIMS];
            let mut dim_nulls = [[true; SIFT_WIN_BATCH_CAP]; SIFT_STAR_MAX_DIMS];
            let spec_out = sift_pg_base::guard::opt_slice(spec.out, b.nout);
            let mut n = 0usize;
            for idx in 0..SIFT_WIN_BATCH_CAP {
                let Some((source, addr)) = sift_rs_agg_rows_next(rows)? else {
                    b.eof = true;
                    break;
                };
                fact_ord[idx] = WinOrdItem { src: source, tid: addr, pos: idx as i32 };
                for (i, out) in spec_out.iter().enumerate() {
                    if out.from == SAGG_OUT_KEY {
                        let (d, isnull) = rows.key(out.at);
                        b.nulls[idx][i] = isnull;
                        b.vals[idx][i] = if isnull {
                            0
                        } else {
                            let bv = b.typbyval[i];
                            let tl = i32::from(b.typlen[i]);
                            datum_copy_try(d, bv, tl)?
                        };
                    } else if out.from == SAGG_OUT_TOTAL {
                        (b.vals[idx][i], b.nulls[idx][i]) = total(out.at as usize);
                    } else {
                        b.vals[idx][i] = 0;
                        b.nulls[idx][i] = true;
                    }
                }
                for d in 0..b.ndims {
                    if !b.dims[d].heap.is_null() {
                        let (v, isnull) = rows.key(b.dims[d].key_idx);
                        dim_nulls[d][idx] = isnull;
                        dim_tids[d][idx] = if isnull { 0 } else { v };
                    }
                }
                n = idx + 1;
            }
            if n == 0 {
                return Ok(0);
            }
            if b.has_fact_heap {
                sift_rs_topn_sort_win_ord(&mut fact_ord[..n]);
                for item in fact_ord.iter().take(n) {
                    let (p, source) = (item.pos as usize, item.src);
                    let src = sources(source as usize);
                    if !src.fetch.is_null() {
                        let ok = c_try(|| {
                            sift_pwt_index_fetch(
                                src.fetch.cast(),
                                src.fetch_slot,
                                item.tid,
                                snap.map_or(core::ptr::null_mut(), |s| s.as_ptr()),
                            )
                        })?;
                        invariant_check(ok, "a row the scan kept is not in the heap")?;
                        if stats.global_order_reads > 0 {
                            stats.global_order_fetches += 1;
                        }
                    }
                    for (i, out) in spec_out.iter().enumerate() {
                        if out.from == SAGG_OUT_HEAP {
                            let att = spec.source_attno(source as usize, b.attno[i]);
                            copy_slot_attr(b, p, i, &*src.fetch_slot, att)?;
                        }
                    }
                }
            }
            if b.has_dim_heap {
                for d in 0..b.ndims {
                    if !b.dims[d].heap.is_null() {
                        fill_dim_batch(b, d, n, &dim_tids[d], &dim_nulls[d], snap)?;
                    }
                }
            }
            Ok(n)
        })();
        drop(_old_mcxt);
        b.count = res?;
        Ok(())
    }
}
pub extern "C" fn sift_agg_row_batch_next(
    b: Option<&mut CSiftAggRowBatch>,
    rows: Option<PgRef<'_, sift_abi::handles::SiftAggRows>>,
    spec: Option<PgRef<'_, CSiftAggSpec>>,
    sources: Option<PgRef<'_, CSiftAggScanSrc>>,
    totals: Option<PgRef<'_, u64>>,
    totals_null: Option<PgRef<'_, bool>>,
    _tlist: Option<PgRef<'_, PgList>>,
    snap: Option<PgRef<'_, sift_abi::HostSnap>>,
    stats: Option<PgRef<'_, CSiftAggScanStats>>,
    slot: Option<PgRef<'_, sift_abi::HostSlot>>,
) -> bool {
    let (rows, spec, sources, totals) = (rows.as_ptr(), spec.as_ptr(), sources.as_ptr(), totals.as_ptr());
    let (totals_null, snap, stats, slot) = (totals_null.as_ptr(), snap.as_ptr(), stats.as_ptr(), slot.as_ptr());
    unsafe {
        pwt_pg_entry(|| {
            let bx = b.ok_or_else(|| SiftError::invariant("missing row batch"))?;
            if bx.at >= bx.count {
                if bx.eof {
                    return Ok(false);
                }
                fill_row_batch(
                    bx,
                    &mut *rows.cast(),
                    &*spec,
                    |i| &*sources.add(i),
                    |i| (*totals.add(i), *totals_null.add(i)),
                    sift_pg_base::pg::borrow::PgRef::from_raw(snap),
                    &mut *stats,
                )?;
                if bx.count == 0 {
                    return Ok(false);
                }
            }
            let vals = sift_pg_base::pg::exec::slot_values(slot.cast()).cast::<u64>();
            let nulls = sift_pg_base::pg::exec::slot_isnull(slot.cast());
            sift_pg_base::guard::copy_opt(bx.vals[bx.at].as_ptr(), vals, bx.nout);
            sift_pg_base::guard::copy_opt(bx.nulls[bx.at].as_ptr(), nulls, bx.nout);
            bx.at += 1;
            Ok(true)
        })
    }
}
