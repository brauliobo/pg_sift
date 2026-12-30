use crate::abi::bridges::sift_rs_topn_sort_win_ord;
use crate::abi::entry::sift_agg_rows_next;
use crate::abi::par::{
    SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP, SAGG_OUT_KEY, SAGG_OUT_TOTAL, SIFT_WIN_BATCH_CAP,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    ExecDropSingleTupleTableSlot, ExecStoreMinimalTuple, MakeSingleTupleTableSlot,
    TTSOpsMinimalTuple, c_try, datum_copy_try, exprType, fast_clear, fast_relation, fast_store,
    fast_tuple, invariant_check, list_len, list_nth_ptr, mcxt_parent, node_fields, p_u64, pg_op,
    pg_type_len_byval, plan_op, pwt_pg_entry, sift_agg_spec_source_attno, table_open,
    table_slot_create, u64_p,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use crate::abi::win_topn::{
    CSiftAggScanSrc, CSiftAggTopNSource, CSiftTopNWinBatch, CSiftTopNWinRow,
};
use crate::host::sift_mem_allocset_create;
use crate::pg::externs::{MemoryContextReset, table_close};
use crate::topn::rows::sift_agg_rows_key;
use crate::topn::tourn::sift_tourn_next;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel};
use sift_agg_exec::unnest::plan::WinOrdItem;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
/* ---- 2. SiftTopNWinBatch ---- */
pub unsafe fn sift_topn_win_batch_init(b: *mut CSiftTopNWinBatch, parent: *mut HostMemCtx) {
    unsafe {
        pwt_pg_entry(|| {
            sift_pg_base::guard::opt_slice_mut(b.cast::<u8>(), size_of::<CSiftTopNWinBatch>())
                .fill(0);
            (*b).mcx =
                c_try(|| sift_mem_allocset_create(parent, c"sift topn win batch".as_ptr()))?.cast();
            Ok(())
        });
    }
}
pub unsafe fn sift_topn_win_batch_reset(b: *mut CSiftTopNWinBatch) {
    unsafe {
        pwt_pg_entry(|| {
            if !(*b).mcx.is_null() {
                let cx = (*b).mcx;
                c_try(|| MemoryContextReset(cx))?;
            }
            (*b).count = 0;
            (*b).at = 0;
            (*b).eof = false;
            Ok(())
        });
    }
}
pub unsafe fn sift_topn_win_batch_end(b: *mut CSiftTopNWinBatch) {
    unsafe {
        pwt_pg_entry(|| {
            if !(*b).min_slot.is_null() {
                let ms = (*b).min_slot;
                c_try(|| ExecDropSingleTupleTableSlot(ms.cast()))?;
            }
            if !(*b).mcx.is_null() {
                let cx = (*b).mcx;
                c_try(|| MemoryContextDelete(cx))?;
            }
            sift_pg_base::guard::opt_slice_mut(b.cast::<u8>(), size_of::<CSiftTopNWinBatch>())
                .fill(0);
            Ok(())
        });
    }
}
pub unsafe fn sift_topn_win_batch_next(
    b: *mut CSiftTopNWinBatch,
    tourn: *mut c_void,
    src: *const CSiftAggTopNSource,
    attnos: *const i16,
    nattrs: c_int,
    indexoid: u32,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            if (*b).at >= (*b).count {
                if (*b).eof {
                    return Ok(false);
                }
                c_try(|| MemoryContextReset((*b).mcx))?;
                (*b).count = 0;
                (*b).at = 0;
                let mut wins = [CSiftTopNWinRow::default(); SIFT_WIN_BATCH_CAP];
                let mut ord = [WinOrdItem::default(); SIFT_WIN_BATCH_CAP];
                let mut n = 0usize;
                while n < SIFT_WIN_BATCH_CAP
                    && c_try(|| sift_tourn_next(tourn.cast(), (&raw mut wins[n]).cast()))?
                {
                    ord[n] = WinOrdItem {
                        src: 0,
                        tid: wins[n].tid,
                        pos: n as i32,
                    };
                    n += 1;
                }
                if n < SIFT_WIN_BATCH_CAP {
                    (*b).eof = true;
                }
                if n == 0 {
                    return Ok(false);
                }
                let mut tsf = [0u64; 4];
                fast_tuple(opaque(slot), opaque(tsf.as_mut_ptr()));
                let vals: *mut u64 = u64_p(tsf[0]);
                let nulls: *mut bool = u64_p(tsf[1]);
                let td: *mut u8 = u64_p(tsf[2]);
                let fetch_fn = (*src).fetch.unwrap_or_else(|| unreachable!());
                if n == 1 {
                    let fetched = c_try(|| {
                        fetch_fn(
                            (*src).src.cast(),
                            &raw const wins[0],
                            attnos,
                            nattrs,
                            vals,
                            nulls,
                        )
                    })?;
                    invariant_check(
                        fetched,
                        &format!(
                            "a winner of the Top-N scan of index {} has no row",
                            indexoid
                        ),
                    )?;
                    fast_store(opaque(slot));
                    return Ok(true);
                }
                if (*b).min_slot.is_null() {
                    let parent = mcxt_parent((*b).mcx);
                    let _oldp_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(parent);
                    let ms = c_try(|| {
                        MakeSingleTupleTableSlot(td.cast(), &raw const TTSOpsMinimalTuple)
                    });
                    drop(_oldp_mcxt);
                    (*b).min_slot = ms?.cast();
                }
                let _ = sift_rs_topn_sort_win_ord(ord.as_mut_ptr(), n as i32);
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*b).mcx);
                let fill_res = (|| -> Result<(), SiftError> {
                    for item in ord.iter().take(n) {
                        let p = item.pos as usize;
                        fast_clear(opaque(slot));
                        let fetched = c_try(|| {
                            fetch_fn(
                                (*src).src.cast(),
                                &raw const wins[p],
                                attnos,
                                nattrs,
                                vals,
                                nulls,
                            )
                        })?;
                        invariant_check(
                            fetched,
                            &format!(
                                "a winner of the Top-N scan of index {} has no row",
                                indexoid
                            ),
                        )?;
                        fast_store(opaque(slot));
                        (*b).tups[p] = u64_p(pg_op(6, &[1, p_u64(slot)])?[0]);
                    }
                    Ok(())
                })();
                drop(_old_mcxt);
                fill_res?;
                (*b).count = n as i32;
            }
            let at = (*b).at as usize;
            (*b).at += 1;
            let tup = (*b).tups[at];
            let ms = (*b).min_slot;
            c_try(|| {
                let _ = ExecStoreMinimalTuple(tup.cast(), ms.cast(), false);
            })?;
            let _ = pg_op(6, &[0, p_u64(slot), p_u64(ms)])?;
            Ok(true)
        })
    }
}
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
        Self {
            heap: ptr::null_mut(),
            slot: ptr::null_mut(),
            key_idx: -1,
            is_heap: false,
        }
    }
}
#[derive(Debug)]
pub struct CSiftAggRowBatch {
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
pub unsafe extern "C" fn sift_agg_row_batch_new(
    parent: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    tlist: *const sift_abi::PgList,
    estate: *mut sift_abi::PgExecutorState,
) -> *mut CSiftAggRowBatch {
    unsafe {
        pwt_pg_entry(|| {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(parent);
            let res = (|| -> Result<*mut CSiftAggRowBatch, SiftError> {
                let mcx =
                    c_try(|| sift_mem_allocset_create(parent, c"sift agg row batch".as_ptr()))?;
                let nout = (*spec).nout.max(0) as usize;
                let ndims = if !(*spec).ext.is_null() {
                    (*(*spec).ext).ndims.max(0) as usize
                } else {
                    0
                };
                let mut typlen = vec![0i16; nout];
                let mut typbyval = vec![false; nout];
                let mut attno = vec![0i16; nout];
                let mut dim_of_out = vec![-1i32; nout];
                let mut dims = [DimFetchState::default(); SIFT_STAR_MAX_DIMS];
                let (mut has_fact_heap, mut has_dim_heap) = (false, false);
                let ntl = list_len(tlist) as usize;
                for i in 0..ntl {
                    let te = list_nth_ptr(tlist, i as i32);
                    let expr: *mut u8 = u64_p(node_fields(8, te)?[0]);
                    let et = c_try(|| exprType(expr.cast()))?;
                    let (tl, bv) = pg_type_len_byval(et)?;
                    typlen[i] = tl;
                    typbyval[i] = bv;
                    let out = &*(*spec).out.add(i);
                    if out.from == SAGG_OUT_HEAP {
                        has_fact_heap = true;
                        attno[i] = node_fields(0, expr.cast())?[1] as i64 as i16;
                    } else if out.from == SAGG_OUT_DIM_HEAP {
                        let vf = node_fields(0, expr.cast())?;
                        let d = (*(*spec).key.add(out.at as usize)).dim as usize;
                        has_dim_heap = true;
                        attno[i] = vf[1] as i64 as i16;
                        dim_of_out[i] = d as i32;
                        if dims[d].heap.is_null() {
                            let rte = plan_op(2, &[0, p_u64(estate), vf[0], 0])?;
                            let relid = rte[0] as u32;
                            let heap = c_try(|| {
                                table_open(relid, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
                            })?;
                            let mut rinfo = [0u64; 4];
                            fast_relation(opaque(heap), opaque(rinfo.as_mut_ptr()));
                            let sl = c_try(|| table_slot_create(heap, ptr::null_mut()))?;
                            dims[d] = DimFetchState {
                                heap,
                                slot: sl,
                                key_idx: out.at,
                                is_heap: rinfo[3] != 0,
                            };
                        }
                    }
                }
                let b = Box::new(CSiftAggRowBatch {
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
                });
                Ok(Box::into_raw(b))
            })();
            drop(_old_mcxt);
            res
        })
    }
}
pub unsafe extern "C" fn sift_agg_row_batch_end(b: *mut CSiftAggRowBatch) {
    if b.is_null() {
        return;
    }
    unsafe {
        pwt_pg_entry(|| {
            let Some(bx) = sift_pg_base::guard::take_raw_box(b) else {
                return Ok(());
            };
            for d in 0..bx.ndims {
                if !bx.dims[d].slot.is_null() {
                    let sl = bx.dims[d].slot;
                    c_try(|| ExecDropSingleTupleTableSlot(sl))?;
                }
                if !bx.dims[d].heap.is_null() {
                    let hp = bx.dims[d].heap;
                    c_try(|| table_close(hp, sift_pg_base::pg::LockMode::NO_LOCK.as_raw()))?;
                }
            }
            if !bx.mcx.is_null() {
                c_try(|| MemoryContextDelete(bx.mcx))?;
            }
            Ok(())
        });
    }
}
unsafe fn fill_dim_batch(
    b: &mut CSiftAggRowBatch,
    d: usize,
    n: usize,
    tids: &[u64; SIFT_WIN_BATCH_CAP],
    nulls: &[bool; SIFT_WIN_BATCH_CAP],
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    let mut dord = [WinOrdItem::default(); SIFT_WIN_BATCH_CAP];
    let mut dn = 0usize;
    for p in 0..n {
        if !nulls[p] && dn < SIFT_WIN_BATCH_CAP {
            dord[dn] = WinOrdItem {
                src: 0,
                tid: tids[p],
                pos: p as i32,
            };
            dn += 1;
        }
    }
    unsafe {
        let _ = sift_rs_topn_sort_win_ord(dord.as_mut_ptr(), dn as i32);
        let mut last_tid = u64::MAX;
        let mut buf: i32 = INVALID_BUFFER;
        let mut cur_blk: u32 = INVALID_BLOCK_NUMBER;
        let dim = b.dims[d];
        let res = (|| -> Result<(), SiftError> {
            for item in dord.iter().take(dn) {
                let p = item.pos as usize;
                if item.tid != last_tid {
                    let valid = pg_op(
                        7,
                        &[
                            p_u64(dim.heap),
                            p_u64(dim.slot),
                            item.tid,
                            p_u64(snap),
                            p_u64(&raw mut buf),
                            p_u64(&raw mut cur_blk),
                            u64::from(dim.is_heap),
                        ],
                    )?[0]
                        != 0;
                    invariant_check(valid, "a dimension row the scan kept is not in the heap")?;
                    last_tid = item.tid;
                }
                for i in 0..b.nout {
                    if b.dim_of_out[i] == d as i32 {
                        let g = pg_op(6, &[2, p_u64(dim.slot), i64::from(b.attno[i]) as u64])?;
                        let isnull = g[1] != 0;
                        b.nulls[p][i] = isnull;
                        b.vals[p][i] = if isnull {
                            0
                        } else {
                            let bv = b.typbyval[i];
                            let tl = i32::from(b.typlen[i]);
                            datum_copy_try(g[0], bv, tl)?
                        };
                    }
                }
            }
            Ok(())
        })();
        if buf != INVALID_BUFFER {
            let _ = pg_op(7, &[0, p_u64(dim.slot), 0, 0, p_u64(&raw mut buf), 0, 3]);
        }
        res
    }
}
unsafe fn fill_row_batch(
    b: &mut CSiftAggRowBatch,
    rows: *mut c_void,
    spec: *const CSiftAggSpec,
    sources: *mut CSiftAggScanSrc,
    totals: *const u64,
    totals_null: *const bool,
    snap: *mut sift_abi::HostSnap,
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
            let mut n = 0usize;
            while n < SIFT_WIN_BATCH_CAP {
                let (mut source, mut addr) = (0u32, 0u64);
                if !c_try(|| sift_agg_rows_next(rows.cast(), &raw mut source, &raw mut addr))? {
                    b.eof = true;
                    break;
                }
                fact_ord[n] = WinOrdItem {
                    src: source,
                    tid: addr,
                    pos: n as i32,
                };
                for i in 0..b.nout {
                    let out = &*(*spec).out.add(i);
                    if out.from == SAGG_OUT_KEY {
                        let mut isnull = false;
                        let d = sift_agg_rows_key(rows.cast(), out.at, &raw mut isnull);
                        b.nulls[n][i] = isnull;
                        b.vals[n][i] = if isnull {
                            0
                        } else {
                            let bv = b.typbyval[i];
                            let tl = i32::from(b.typlen[i]);
                            datum_copy_try(d, bv, tl)?
                        };
                    } else if out.from == SAGG_OUT_TOTAL {
                        b.vals[n][i] = *totals.add(out.at as usize);
                        b.nulls[n][i] = *totals_null.add(out.at as usize);
                    } else {
                        b.vals[n][i] = 0;
                        b.nulls[n][i] = true;
                    }
                }
                for d in 0..b.ndims {
                    if !b.dims[d].heap.is_null() {
                        let mut isnull = false;
                        let v = sift_agg_rows_key(rows.cast(), b.dims[d].key_idx, &raw mut isnull);
                        dim_nulls[d][n] = isnull;
                        dim_tids[d][n] = if isnull { 0 } else { v };
                    }
                }
                n += 1;
            }
            if n == 0 {
                return Ok(0);
            }
            if b.has_fact_heap {
                let _ = sift_rs_topn_sort_win_ord(fact_ord.as_mut_ptr(), n as i32);
                for item in fact_ord.iter().take(n) {
                    let (p, source) = (item.pos as usize, item.src);
                    let src = &*sources.add(source as usize);
                    if !src.fetch.is_null() {
                        let ok = pg_op(
                            7,
                            &[
                                p_u64(src.fetch),
                                p_u64(src.fetch_slot),
                                item.tid,
                                p_u64(snap),
                                0,
                                0,
                                2,
                            ],
                        )?[0]
                            != 0;
                        invariant_check(ok, "a row the scan kept is not in the heap")?;
                        if stats.global_order_reads > 0 {
                            stats.global_order_fetches += 1;
                        }
                    }
                    for i in 0..b.nout {
                        if (*(*spec).out.add(i)).from == SAGG_OUT_HEAP {
                            let att = sift_agg_spec_source_attno(&*spec, source as i32, b.attno[i]);
                            let g = pg_op(6, &[2, p_u64(src.fetch_slot), i64::from(att) as u64])?;
                            let isnull = g[1] != 0;
                            b.nulls[p][i] = isnull;
                            b.vals[p][i] = if isnull {
                                0
                            } else {
                                let bv = b.typbyval[i];
                                let tl = i32::from(b.typlen[i]);
                                datum_copy_try(g[0], bv, tl)?
                            };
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
pub unsafe extern "C" fn sift_agg_row_batch_next(
    b: *mut CSiftAggRowBatch,
    rows: *mut sift_abi::handles::SiftAggRows,
    spec: *const CSiftAggSpec,
    sources: *mut CSiftAggScanSrc,
    totals: *const u64,
    totals_null: *const bool,
    _tlist: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let bx = &mut *b;
            if bx.at >= bx.count {
                if bx.eof {
                    return Ok(false);
                }
                fill_row_batch(
                    bx,
                    rows.cast(),
                    spec,
                    sources,
                    totals,
                    totals_null,
                    snap,
                    &mut *(stats),
                )?;
                if bx.count == 0 {
                    return Ok(false);
                }
            }
            let mut tsf = [0u64; 4];
            fast_tuple(opaque(slot), opaque(tsf.as_mut_ptr()));
            let vals: *mut u64 = u64_p(tsf[0]);
            let nulls: *mut bool = u64_p(tsf[1]);
            sift_pg_base::guard::copy_opt(bx.vals[bx.at].as_ptr(), vals, bx.nout);
            sift_pg_base::guard::copy_opt(bx.nulls[bx.at].as_ptr(), nulls, bx.nout);
            bx.at += 1;
            Ok(true)
        })
    }
}
