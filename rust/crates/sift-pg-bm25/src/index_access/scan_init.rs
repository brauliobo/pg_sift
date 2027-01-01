use crate::bm25::{sift_mem_allocset_create, sift_sr_release};
use crate::dispatch::pos_text_slice;
use crate::eval_abi::{CSiftIndexState, CSiftPlan, CSiftQuery};
use crate::eval_api::{sift_iter_begin, sift_plan_bind, sift_plan_bind_shared, sift_state_query, sift_state_query_any};
use crate::index_access::requests::Request;
use crate::index_access::scan_exec::{CScanHead, SIFT_MODE_RANKED, ScanHandles};
use crate::index_access::{guarded_call, requests};
use crate::liveness::seg_page_live_rs;
use crate::planner_maintenance::pg_syms::{
    MakeSingleTupleTableSlot, MemoryContextDelete, PredicateLockRelation, TIDOID, TupleDescInitEntry,
    deconstruct_array, palloc, palloc0, pfree, pg_detoast_datum_packed, table_slot_create,
};
use crate::seg_abi::OffsetMask;
use crate::seg_abi::{
    CItemPointerData, CSiftAttrBlock, CSiftDocChunk, SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_AV_VALUE,
    SIFT_BLK_PAGES, SIFT_SB_PAGES, SIFT_SB_SHIFT,
};
use crate::segment::{attr_ncols, block_attr, seg_docs_rs};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
unsafe extern "C" {
    pub(crate) fn bm25a_csc_ranked_vis(h: *mut c_void, tid: *mut CItemPointerData) -> bool;
}
use crate::consts::SIFT_BIND_SCORE;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const KEYED_ROW_BYTES: usize = SIFT_OFFMASK_WORDS * 64 * 9 + 8;

#[inline]
fn attr_get_rs(a: &CSiftAttrBlock, row: &[u8], pg: usize, slot: usize, v: &mut i64) -> u8 {
    if a.norows || a.row.get(pg).is_none_or(|p| p.is_null()) {
        return SIFT_AV_UNKNOWN;
    }
    if a.width == c_int::from(SIFT_ATTR_RAW) {
        let (Some(val), Some(&tag)) =
            (sift_abi::bytes::try_i64_at(row, slot * 8), row.get((a.nslots[pg] as usize) * 8 + slot))
        else {
            return SIFT_AV_UNKNOWN;
        };
        *v = val;
        return tag;
    }
    let w = a.width as u64;
    let bit = (slot as u64) * w;
    let Some(raw) = (1..64).contains(&w).then(|| sift_abi::bytes::try_u64_at(row, (bit >> 3) as usize)).flatten()
    else {
        return SIFT_AV_UNKNOWN;
    };
    let code = (raw >> (bit & 7)) & ((1u64 << w) - 1);
    if code == 0 {
        return SIFT_AV_NULL;
    }
    if code == a.unk {
        return SIFT_AV_UNKNOWN;
    }
    *v = (a.base as u64).wrapping_add(code).wrapping_sub(1) as i64;
    SIFT_AV_VALUE
}
#[repr(C)]
struct RsKeyedPage {
    blk: u32,
    hint: c_int,
    live: OffsetMask,
    attrs: *mut CSiftAttrBlock,
    rows: *mut u8,
    kkey: *mut u64,
    knull: *mut bool,
    keyinclude: *const c_int,
    keytype: *const u32,
}
pub(crate) unsafe fn csc_bind_queries_inner(
    pg_handles: &ScanHandles,
    st: *mut CSiftIndexState,
    mode: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    unsafe {
        let init = requests::ScanAction::run_checked(|r| {
            r.action = 1;
            r.index = -1;
            r.scan = pg_handles.as_ptr().cast();
            r.state = st.cast();
        });
        let n = init.count.max(0) as usize;
        let qs = palloc(n.max(1) * core::mem::size_of::<*mut CSiftQuery>()).cast::<*mut CSiftQuery>();
        let qs_sl = opt_slice_mut(qs, n);
        for (i, q_slot) in qs_sl.iter_mut().enumerate() {
            let ev = requests::ScanAction::run_checked(|r| {
                r.action = 1;
                r.index = i as i64;
                r.scan = pg_handles.as_ptr().cast();
            });
            if ev.is_null {
                return ptr::null_mut();
            }
            let d = ev.value;
            let q = if !ev.is_array {
                let t = pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(d as usize));
                let (mut p, mut l) = (ptr::null(), 0i32);
                pos_text_slice(t.cast(), &mut p, &mut l);
                sift_state_query(st, p, l)
            } else {
                let (es, ns, an) = query_array(d);
                let an_u = an.max(0) as usize;
                let ts = palloc(an_u.max(1) * core::mem::size_of::<*mut c_void>()).cast::<*mut c_void>();
                let ts_sl = opt_slice_mut(ts, an_u);
                let mut m = 0usize;
                for (&elem, &is_null) in opt_slice(es, an_u).iter().zip(opt_slice(ns, an_u).iter()) {
                    if !is_null {
                        ts_sl[m] = pg_detoast_datum_packed((elem as *mut u8).cast());
                        m += 1;
                    }
                }
                if m > 0 { sift_state_query_any(st, ts, m as c_int) } else { ptr::null_mut() }
            };
            if q.is_null() {
                return ptr::null_mut();
            }
            *q_slot = q;
        }
        let fl = if mode == SIFT_MODE_RANKED { SIFT_BIND_SCORE } else { 0 };
        if !shared.is_null() {
            sift_plan_bind_shared(st, qs, n as c_int, fl, shared)
        } else {
            sift_plan_bind(st, qs, n as c_int, fl)
        }
    }
}
/// # Safety
/// `h.plan` and the slices pointed to by `kc` must be live for `h.nkeys` keys.
unsafe fn keyed_page_rs(h: &CScanHead, kc: &mut RsKeyedPage, key: u64) -> c_int {
    // SAFETY: the caller guarantees `h.plan` and `kc` buffers are live.
    unsafe {
        let pl = &mut *h.plan;
        let blk = (key >> 16) as u32;
        let sb = blk >> SIFT_SB_SHIFT;
        let page = (blk as usize) % SIFT_SB_PAGES;
        let pg = page % SIFT_BLK_PAGES;
        let off = ((key & 0xFFFF) as usize).saturating_sub(1);
        if kc.blk == blk && ((kc.live[off / 64] >> (off % 64)) & 1) != 0 {
            return pg as c_int;
        }
        kc.blk = INVALID_BLOCK_NUMBER;
        let nsegs = pl.segments.len();

        let nkeys = h.nkeys.max(0) as usize;
        let attrs_sl = opt_slice_mut(kc.attrs, nkeys);
        let keyinclude_sl = opt_slice(kc.keyinclude, nkeys);
        let rows_sl = opt_slice_mut(kc.rows, nkeys * KEYED_ROW_BYTES);
        for i in 0..nsegs {
            let s = ((kc.hint as usize) + i) % nsegs;
            let seg = pl.segments.get_mut(s);
            let hdr = seg.header();
            if sb < hdr.sb_lo || sb > hdr.sb_hi {
                continue;
            }
            let mut dc: CSiftDocChunk = sift_pg_base::zero::FromZeros::new_zeroed();
            if !crate::host::unwrap_or_raise(seg_docs_rs(seg, sb, &mut dc)) {
                sift_sr_release((&raw mut seg.sr).cast());
                continue;
            }
            crate::host::unwrap_or_raise(seg_page_live_rs(seg, &dc, page as usize, &mut kc.live));
            if ((kc.live[off / 64] >> (off % 64)) & 1) != 0 {
                let ncols = crate::host::unwrap_or_raise(attr_ncols(seg));
                for (k, (ab, &col)) in attrs_sl.iter_mut().zip(keyinclude_sl.iter()).enumerate() {
                    ab.row[pg] = ptr::null();
                    if col < 0 || col >= ncols {
                        continue;
                    }
                    crate::host::unwrap_or_raise(block_attr(
                        seg,
                        &dc,
                        (page / SIFT_BLK_PAGES) as c_int,
                        1u32 << pg,
                        col,
                        ab,
                    ));
                    if !ab.row[pg].is_null() {
                        let row_chunk = &mut rows_sl[k * KEYED_ROW_BYTES..(k + 1) * KEYED_ROW_BYTES];
                        let bs = if ab.width == c_int::from(SIFT_ATTR_RAW) {
                            (ab.nslots[pg] as usize) * 9
                        } else {
                            ((ab.nslots[pg] as usize) * (ab.width as usize) + 7) / 8
                        };
                        sift_pg_base::guard::copy_opt(ab.row[pg], row_chunk.as_mut_ptr(), bs);
                        row_chunk[bs..bs + 8].fill(0);
                        ab.row[pg] = row_chunk.as_ptr();
                    }
                }
                kc.blk = blk;
                kc.hint = s as c_int;
            }
            sift_sr_release((&raw mut seg.sr).cast());
            if kc.blk == blk {
                return pg as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe fn cscan_keyed_sub_rs(
    op: c_int,
    pg_handles: &ScanHandles,
    key: u64,
    out_bool: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = pg_handles.as_ptr();
            if op == 0 {
                if !(*h).kcx.is_null() {
                    let old_kcx = (*h).kcx;
                    (*h).kcx = ptr::null_mut();
                    MemoryContextDelete(old_kcx);
                }
                (*h).kcx = sift_mem_allocset_create((*h).cxt, c"sift keyed".as_ptr()).cast();
                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch((*h).kcx);
                let a = requests::KeyAction::run_checked(|r| {
                    r.action = 0;
                    r.scan = pg_handles.as_ptr().cast();
                });
                (*h).kfilter = ptr::null_mut();
                (*h).ktie_in = ptr::null_mut();
                let kc_ptr = palloc0(core::mem::size_of::<RsKeyedPage>()).cast::<RsKeyedPage>();
                let kc = &mut *kc_ptr;
                kc.blk = INVALID_BLOCK_NUMBER;
                kc.kkey = a.slot.cast();
                kc.knull = a.key.cast();
                kc.keyinclude = a.data.cast();
                kc.keytype = a.output.cast();
                if (*h).kincluded {
                    let nk = (*h).nkeys.max(0) as usize;
                    kc.attrs = palloc0(nk * core::mem::size_of::<CSiftAttrBlock>()).cast();
                    kc.rows = palloc(nk * KEYED_ROW_BYTES).cast();
                }
                (*h).kcache_rs = kc_ptr.cast();
                (*h).it = sift_iter_begin((*h).plan);
                drop(_old_mcxt);
            } else if op == 1 {
                let kc = &mut *(*h).kcache_rs.cast::<RsKeyedPage>();
                let pg = if (*h).kincluded { keyed_page_rs(&*h, kc, key) } else { -1 };
                let off = ((key & 0xFFFF) as usize).saturating_sub(1);
                let nk = (*h).nkeys.max(0) as usize;
                let attrs_sl = opt_slice(kc.attrs, nk);
                let rows_sl = opt_slice(kc.rows, nk * KEYED_ROW_BYTES);
                let knull_sl = opt_slice_mut(kc.knull, nk);
                let kkey_sl = opt_slice_mut(kc.kkey, nk);
                let keytype_sl = opt_slice(kc.keytype, nk);
                for i in 0..nk {
                    let mut v = 0i64;
                    let stv = if pg < 0 || rows_sl.is_empty() {
                        SIFT_AV_UNKNOWN
                    } else {
                        let row = &rows_sl[i * KEYED_ROW_BYTES..(i + 1) * KEYED_ROW_BYTES];
                        attr_get_rs(&attrs_sl[i], row, pg as usize, off, &mut v)
                    };
                    if stv != SIFT_AV_UNKNOWN {
                        let isn = stv == SIFT_AV_NULL;
                        knull_sl[i] = isn;
                        kkey_sl[i] = if isn { 0 } else { sift_abi::datum::from_int(keytype_sl[i], v) as u64 };
                    } else {
                        requests::KeyAction::run_checked(|r| {
                            r.action = 1;
                            r.index = i as i64;
                            r.scan = pg_handles.as_ptr().cast();
                        });
                    }
                }
            } else if op == 14 && (*h).kincluded && !(*h).kcache_rs.is_null() {
                let kc = &mut *(*h).kcache_rs.cast::<RsKeyedPage>();
                pfree(kc.attrs.cast());
                pfree(kc.rows.cast());
                kc.attrs = ptr::null_mut();
                kc.rows = ptr::null_mut();
            } else if op == 15 {
                let mut tid = CItemPointerData::new((key >> 16) as u32, (key & 0xFFFF) as u16);
                *out_bool = bm25a_csc_ranked_vis(pg_handles.as_ptr().cast(), &mut tid);
            }
        })
    }
}
/// # Safety
/// `node` and `estate` must be live PostgreSQL custom scan and executor state pointers.
pub(crate) unsafe fn fb_begin_rs(
    node: *mut sift_abi::PgNode,
    estate: &sift_abi::PgExecutorState,
    eflags: c_int,
) -> Result<(usize, bool, ScanHandles), SiftError> {
    // SAFETY: the caller supplies live PostgreSQL scan and executor pointers.
    let (nclause, need_max, raw) = unsafe {
        guarded_call(|| {
            let td = sift_pg_sys::pg::tuple_desc(1, |td| {
                TupleDescInitEntry(td.cast(), 1, c"tid".as_ptr(), TIDOID, -1, 0);
            });
            let a = requests::FallbackInit::run_checked(|r| {
                r.action = 0;
                r.scan = node.cast();
                r.heap_slot = estate.as_ptr().cast();
            });
            let (h, heap, ttable, qcxt, snap, min_ops) =
                (a.scan, a.heap_slot, a.load_slot, a.row_slot, a.context, a.node);
            let heapslot = table_slot_create(heap.cast(), ttable.cast());
            let loadslot = table_slot_create(heap.cast(), ttable.cast());
            let rowslot = MakeSingleTupleTableSlot(td.cast(), min_ops.cast());
            let cxt = sift_mem_allocset_create(qcxt.cast(), c"sift score scan".as_ptr());
            requests::FallbackInit::run_checked(|r| {
                r.action = 1;
                r.scan = h.cast();
                r.heap_slot = heapslot.cast();
                r.load_slot = loadslot.cast();
                r.row_slot = rowslot.cast();
                r.context = cxt.cast();
            });
            if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
                PredicateLockRelation(heap.cast(), snap.cast());
            }
            (a.count.max(0) as usize, a.valid, h.cast::<CScanHead>())
        })
    }?;
    let handles = ScanHandles::new(raw)?;
    Ok((nclause, need_max, handles))
}
pub(super) unsafe fn query_array(datum: u64) -> (*mut usize, *mut bool, c_int) {
    let request = unsafe { requests::ArrayInfo::run_checked(|r| r.datum = datum) };
    let (mut values, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
    unsafe {
        deconstruct_array(
            request.array.cast(),
            request.element as u32,
            -1,
            false,
            b'i' as c_char,
            &mut values,
            &mut nulls,
            &mut count,
        );
    }
    (values, nulls, count)
}
