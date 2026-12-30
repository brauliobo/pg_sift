use crate::bm25::{sift_mem_allocset_create, sift_sr_release};
use crate::dispatch::pos_text_slice;
use crate::eval_abi::{CSiftIndexState, CSiftPlan, CSiftQuery};
use crate::eval_api::{
    sift_iter_begin, sift_plan_bind, sift_plan_bind_shared, sift_state_query, sift_state_query_any,
};
use crate::host::pg_mcxt_switch;
use crate::index_access::guarded_status;
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::scan_exec::{CScanHead, SIFT_MODE_RANKED};
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::pg_syms::{
    CreateTemplateTupleDesc, MakeSingleTupleTableSlot, MemoryContextDelete, PredicateLockRelation,
    TIDOID, TupleDescInitEntry, deconstruct_array, palloc, palloc0, pfree, pg_detoast_datum_packed,
    table_slot_create,
};
use crate::seg_abi::{
    CItemPointerData, CSiftAttrBlock, CSiftDocChunk, SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN,
    SIFT_AV_VALUE, SIFT_BLK_PAGES, SIFT_SB_PAGES, SIFT_SB_SHIFT,
};
use crate::seg_api::{sift_seg_attr_ncols, sift_seg_block_attr, sift_seg_docs};
use crate::seg_live_api::sift_seg_page_live;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    pub(crate) fn bm25a_csc_ranked_vis(h: *mut c_void, tid: *mut CItemPointerData) -> bool;
}
use crate::consts::SIFT_BIND_SCORE;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
#[inline]
fn attr_to_datum_rs(typid: u32, v: i64) -> u64 {
    match typid {
        16 => u64::from(v != 0),
        21 => u64::from(v as i16 as u16),
        23 | 1082 => u64::from(v as i32 as u32),
        _ => v as u64,
    }
}
#[inline]
fn attr_get_rs(a: &CSiftAttrBlock, pg: usize, slot: usize, v: &mut i64) -> u8 {
    unsafe {
        if a.norows || a.row[pg].is_null() {
            return SIFT_AV_UNKNOWN;
        }
        if a.width == c_int::from(SIFT_ATTR_RAW) {
            sift_pg_base::guard::copy_opt(
                a.row[pg].add(slot * 8),
                core::ptr::from_mut(v).cast::<u8>(),
                8,
            );
            return *a.row[pg].add((a.nslots[pg] as usize) * 8 + slot);
        }
        let w = a.width as u64;
        let (bit, mut code) = ((slot as u64) * w, 0u64);
        sift_pg_base::guard::copy_opt(
            a.row[pg].add((bit >> 3) as usize),
            (&raw mut code).cast::<u8>(),
            8,
        );
        code = (code >> (bit & 7)) & ((1u64 << w) - 1);
        if code == 0 {
            return SIFT_AV_NULL;
        }
        if code == a.unk {
            return SIFT_AV_UNKNOWN;
        }
        *v = (a.base as u64).wrapping_add(code).wrapping_sub(1) as i64;
        SIFT_AV_VALUE
    }
}
#[repr(C)]
struct RsKeyedPage {
    blk: u32,
    hint: c_int,
    live: [u64; SIFT_OFFMASK_WORDS],
    attrs: *mut CSiftAttrBlock,
    rows: *mut u8,
    kkey: *mut u64,
    knull: *mut bool,
    keyinclude: *const c_int,
    keytype: *const u32,
}
pub(crate) unsafe fn csc_bind_queries_inner(
    pg_handles: *mut CScanHead,
    st: *mut CSiftIndexState,
    mode: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    unsafe {
        let mut eb = SiftErrBuf::zero();
        let mut init =
            sift_pg_base::req!(requests::ScanAction; scan: pg_handles.cast(), state: st.cast());
        init.action = 1;
        init.index = -1;
        check_st(init.call(&mut eb), &eb);
        let n = init.count.max(0) as usize;
        let qs =
            palloc(n.max(1) * core::mem::size_of::<*mut CSiftQuery>()).cast::<*mut CSiftQuery>();
        for i in 0..n {
            let mut ev = sift_pg_base::req!(requests::ScanAction; scan: pg_handles.cast());
            ev.action = 1;
            ev.index = i as i64;
            check_st(ev.call(&mut eb), &eb);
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
                let (es, ns, an) = query_array(d, &mut eb);
                let ts = palloc((an.max(1) as usize) * core::mem::size_of::<*mut c_void>())
                    .cast::<*mut c_void>();
                let mut m = 0usize;
                for j in 0..(an.max(0) as usize) {
                    if !*ns.add(j) {
                        *ts.add(m) = pg_detoast_datum_packed(((*es.add(j)) as *mut u8).cast());
                        m += 1;
                    }
                }
                if m > 0 {
                    sift_state_query_any(st, ts, m as c_int)
                } else {
                    ptr::null_mut()
                }
            };
            if q.is_null() {
                return ptr::null_mut();
            }
            *qs.add(i) = q;
        }
        let fl = if mode == SIFT_MODE_RANKED {
            SIFT_BIND_SCORE
        } else {
            0
        };
        if !shared.is_null() {
            sift_plan_bind_shared(st, qs, n as c_int, fl, shared)
        } else {
            sift_plan_bind(st, qs, n as c_int, fl)
        }
    }
}
fn keyed_page_rs(h: &CScanHead, kc: &mut RsKeyedPage, key: u64) -> c_int {
    unsafe {
        let pl = &*h.plan;
        let blk = (key >> 16) as u32;
        let sb = blk >> SIFT_SB_SHIFT;
        let page = (blk as usize) % SIFT_SB_PAGES;
        let pg = page % SIFT_BLK_PAGES;
        let off = ((key & 0xFFFF) as usize).saturating_sub(1);
        if kc.blk == blk && ((kc.live[off / 64] >> (off % 64)) & 1) != 0 {
            return pg as c_int;
        }
        kc.blk = INVALID_BLOCK_NUMBER;
        let nsegs = pl.nsegs.max(0) as usize;
        let nb = SIFT_OFFMASK_WORDS * 64 * 9 + 8;
        for i in 0..nsegs {
            let s = ((kc.hint as usize) + i) % nsegs;
            let seg = *pl.seg.add(s);
            let hdr = &*(*seg).hdr;
            if sb < hdr.sb_lo || sb > hdr.sb_hi {
                continue;
            }
            let mut dc: CSiftDocChunk = sift_pg_base::zero::FromZeros::new_zeroed();
            if !sift_seg_docs(seg, sb, &mut dc) {
                sift_sr_release((&raw mut (*seg).sr).cast());
                continue;
            }
            sift_seg_page_live(seg, &dc, page as c_int, kc.live.as_mut_ptr());
            if ((kc.live[off / 64] >> (off % 64)) & 1) != 0 {
                let ncols = sift_seg_attr_ncols(seg);
                for k in 0..(h.nkeys.max(0) as usize) {
                    let ab = &mut *kc.attrs.add(k);
                    let col = *kc.keyinclude.add(k);
                    ab.row[pg] = ptr::null();
                    if col < 0 || col >= ncols {
                        continue;
                    }
                    sift_seg_block_attr(
                        &mut *seg,
                        &dc,
                        (page / SIFT_BLK_PAGES) as c_int,
                        1u32 << pg,
                        col,
                        ab,
                    );
                    if !ab.row[pg].is_null() {
                        let row = kc.rows.add(k * nb);
                        let bs = if ab.width == c_int::from(SIFT_ATTR_RAW) {
                            (ab.nslots[pg] as usize) * 9
                        } else {
                            ((ab.nslots[pg] as usize) * (ab.width as usize) + 7) / 8
                        };
                        sift_pg_base::guard::copy_opt(ab.row[pg], row, bs);
                        sift_pg_base::guard::opt_slice_mut(row.add(bs), 8).fill(0);
                        ab.row[pg] = row;
                    }
                }
                kc.blk = blk;
                kc.hint = s as c_int;
            }
            sift_sr_release((&raw mut (*seg).sr).cast());
            if kc.blk == blk {
                return pg as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe fn cscan_keyed_sub_rs(
    op: c_int,
    pg_handles: *mut CScanHead,
    key: u64,
    out_bool: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles;
            let mut eb = SiftErrBuf::default();
            if op == 0 {
                if !h.kcx.is_null() {
                    MemoryContextDelete(h.kcx);
                }
                h.kcx = sift_mem_allocset_create(h.cxt, c"sift keyed".as_ptr()).cast();
                let old = pg_mcxt_switch(h.kcx);
                let mut a =
                    sift_pg_base::req!(requests::KeyAction; action: 0, scan: pg_handles.cast());
                check_st(a.call(&mut eb), &eb);
                h.kfilter = ptr::null_mut();
                h.ktie_in = ptr::null_mut();
                let kc = palloc0(core::mem::size_of::<RsKeyedPage>()).cast::<RsKeyedPage>();
                (*kc).blk = INVALID_BLOCK_NUMBER;
                (*kc).kkey = a.slot.cast();
                (*kc).knull = a.key.cast();
                (*kc).keyinclude = a.data.cast();
                (*kc).keytype = a.output.cast();
                if h.kincluded {
                    let nk = h.nkeys.max(0) as usize;
                    (*kc).attrs = palloc0(nk * core::mem::size_of::<CSiftAttrBlock>()).cast();
                    (*kc).rows = palloc(nk * (SIFT_OFFMASK_WORDS * 64 * 9 + 8)).cast();
                }
                h.kcache_rs = kc.cast();
                h.it = sift_iter_begin(h.plan);
                let _ = pg_mcxt_switch(old);
            } else if op == 1 {
                let kc = &mut *h.kcache_rs.cast::<RsKeyedPage>();
                let pg = if h.kincluded {
                    keyed_page_rs(h, kc, key)
                } else {
                    -1
                };
                let off = ((key & 0xFFFF) as usize).saturating_sub(1);
                for i in 0..(h.nkeys.max(0) as usize) {
                    let mut v = 0i64;
                    let stv = if pg < 0 {
                        SIFT_AV_UNKNOWN
                    } else {
                        attr_get_rs(&*kc.attrs.add(i), pg as usize, off, &mut v)
                    };
                    if stv != SIFT_AV_UNKNOWN {
                        let isn = stv == SIFT_AV_NULL;
                        *kc.knull.add(i) = isn;
                        *kc.kkey.add(i) = if isn {
                            0
                        } else {
                            attr_to_datum_rs(*kc.keytype.add(i), v)
                        };
                    } else {
                        let mut a =
                            sift_pg_base::req!(requests::KeyAction; scan: pg_handles.cast());
                        a.action = 1;
                        a.index = i as i64;
                        check_st(a.call(&mut eb), &eb);
                    }
                }
            } else if op == 14 && h.kincluded && !h.kcache_rs.is_null() {
                let kc = &mut *h.kcache_rs.cast::<RsKeyedPage>();
                pfree(kc.attrs.cast());
                pfree(kc.rows.cast());
                kc.attrs = ptr::null_mut();
                kc.rows = ptr::null_mut();
            } else if op == 15 {
                let mut tid = CItemPointerData::new((key >> 16) as u32, (key & 0xFFFF) as u16);
                *out_bool = bm25a_csc_ranked_vis(pg_handles.cast(), &mut tid);
            }
        })
    }
}
pub(crate) unsafe fn fb_begin_rs(
    node: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
    nclause_out: &mut c_int,
    need_max_out: &mut bool,
    pg_handles_out: &mut *mut CScanHead,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let td = CreateTemplateTupleDesc(1);
            TupleDescInitEntry(td, 1, c"tid".as_ptr(), TIDOID, -1, 0);
            let mut a = sift_pg_base::req!(requests::FallbackInit; action: 0, scan: node.cast(), heap_slot: estate.cast(), load_slot: td.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let (h, heap, ttable, qcxt, snap, min_ops) = (
                a.scan,
                a.heap_slot,
                a.load_slot,
                a.row_slot,
                a.context,
                a.node,
            );
            let heapslot = table_slot_create(heap.cast(), ttable.cast());
            let loadslot = table_slot_create(heap.cast(), ttable.cast());
            let rowslot = MakeSingleTupleTableSlot(td, min_ops.cast());
            let cxt = sift_mem_allocset_create(qcxt.cast(), c"sift score scan".as_ptr());
            let mut b = sift_pg_base::req!(requests::FallbackInit; scan: h.cast(), heap_slot: heapslot.cast(), load_slot: loadslot.cast(), row_slot: rowslot.cast(), context: cxt.cast());
            b.action = 1;
            check_st(b.call(&mut eb), &eb);
            if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
                PredicateLockRelation(heap.cast(), snap.cast());
            }
            *nclause_out = a.count as c_int;
            *need_max_out = a.valid;
            *pg_handles_out = h.cast();
        })
    }
}
pub(super) unsafe fn query_array(
    datum: u64,
    err: &mut SiftErrBuf,
) -> (*mut usize, *mut bool, c_int) {
    let mut request = sift_pg_base::req!(requests::ArrayInfo; datum);
    let (mut values, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
    unsafe {
        check_st(request.call(err), err);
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
