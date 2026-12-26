//! Rust orchestration for BM25 CScan query binding and Keyed page attribute
//! reading, keeping `src/host_pg/bm25_pg_c.c` thin and `scan_exec_b.rs` well
//! under the 1,000-line file limit.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval_abi::{CSiftIndexState, CSiftPlan, CSiftQuery};
use crate::bm25::eval_api::{
    sift_iter_begin, sift_plan_bind, sift_plan_bind_shared, sift_state_query, sift_state_query_any,
};
use crate::bm25::host::r3_host_mcxt_switch;
use crate::bm25::host_ops::r3_pos_text_slice;
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::Bm25aCall;
use crate::bm25::pg_a::host_doc::bm25a_leaf_doc;
use crate::bm25::pg_a::host_ext_a::{bm25a_leaf_cscan, bm25a_leaf_fb};
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_a::scan_exec::{CScanHead, SIFT_MODE_RANKED};
use crate::bm25::pg_b::pg_syms::{
    CreateTemplateTupleDesc, MakeSingleTupleTableSlot, MemoryContextDelete, PredicateLockRelation,
    TIDOID, TupleDescInitEntry, deconstruct_array, palloc, palloc0, pfree, pg_detoast_datum_packed,
    table_slot_create,
};
use crate::bm25::seg_abi::{
    CItemPointerData, CSiftAttrBlock, CSiftDocChunk, SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN,
    SIFT_AV_VALUE, SIFT_BLK_PAGES, SIFT_SB_PAGES, SIFT_SB_SHIFT,
};
use crate::bm25::seg_api::{sift_seg_attr_ncols, sift_seg_block_attr, sift_seg_docs};
use crate::bm25::seg_live_api::sift_seg_page_live;
use crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create;
use crate::r3_core_ffi::reader::sift_sr_release;

unsafe extern "C" {
    pub(crate) fn bm25a_csc_ranked_vis(h: *mut c_void, tid: *mut CItemPointerData) -> bool;
}

use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::bm25::consts::SIFT_BIND_SCORE;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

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
unsafe fn attr_get_rs(a: &CSiftAttrBlock, pg: usize, slot: usize, v: &mut i64) -> u8 {
    if a.norows || a.row[pg].is_null() {
        return SIFT_AV_UNKNOWN;
    }
    if a.width == c_int::from(SIFT_ATTR_RAW) {
        unsafe {
            ptr::copy_nonoverlapping(a.row[pg].add(slot * 8), (v as *mut i64).cast::<u8>(), 8);
            return *a.row[pg].add((a.nslots[pg] as usize) * 8 + slot);
        }
    }
    let w = a.width as u64;
    let bit = (slot as u64) * w;
    let mut code = 0u64;
    unsafe {
        ptr::copy_nonoverlapping(
            a.row[pg].add((bit >> 3) as usize),
            (&raw mut code).cast::<u8>(),
            8,
        );
    }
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
    pg_handles: *mut c_void,
    st: *mut CSiftIndexState,
    mode: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut init = Bm25aCall::default();
        init.p[0] = pg_handles;
        init.p[1] = st.cast();
        init.i = [1, -1, 0, 0, 0, 0];
        check_st(bm25a_leaf_cscan(20, &mut init, &mut eb), &eb);
        let n = init.i[2].max(0) as usize;
        let qs =
            palloc(n.max(1) * core::mem::size_of::<*mut CSiftQuery>()).cast::<*mut CSiftQuery>();
        for i in 0..n {
            let mut ev = Bm25aCall::default();
            ev.p[0] = pg_handles;
            ev.i = [1, i as i64, 0, 0, 0, 0];
            check_st(bm25a_leaf_cscan(20, &mut ev, &mut eb), &eb);
            if ev.b[0] {
                return ptr::null_mut();
            }
            let d = ev.u[0];
            let q = if !ev.b[1] {
                let t = pg_detoast_datum_packed(d as usize as *mut c_void);
                let (mut p, mut l) = (ptr::null(), 0i32);
                r3_pos_text_slice(t, &mut p, &mut l);
                sift_state_query(st, p, l)
            } else {
                let mut aa = Bm25aCall::default();
                aa.u[0] = d;
                check_st(bm25a_leaf_doc(6, &mut aa, &mut eb), &eb);
                let (mut es, mut ns, mut an) = (ptr::null_mut(), ptr::null_mut(), 0i32);
                deconstruct_array(
                    aa.p[0],
                    aa.u[1] as u32,
                    -1,
                    false,
                    b'i' as c_char,
                    &mut es,
                    &mut ns,
                    &mut an,
                );
                let ts = palloc((an.max(1) as usize) * core::mem::size_of::<*mut c_void>())
                    .cast::<*mut c_void>();
                let mut m = 0usize;
                for j in 0..(an.max(0) as usize) {
                    if !*ns.add(j) {
                        *ts.add(m) = pg_detoast_datum_packed((*es.add(j)) as *mut c_void);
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

unsafe fn keyed_page_rs(h: &CScanHead, kc: &mut RsKeyedPage, key: u64) -> c_int {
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
            let mut dc = core::mem::zeroed::<CSiftDocChunk>();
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
                        seg,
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
                        ptr::copy_nonoverlapping(ab.row[pg], row, bs);
                        ptr::write_bytes(row.add(bs), 0, 8);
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
    pg_handles: *mut c_void,
    key: u64,
    out_bool: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &mut *pg_handles.cast::<CScanHead>();
            let mut eb = SiftErrBuf::zeroed();
            if op == 0 {
                if !h.kcx.is_null() {
                    MemoryContextDelete(h.kcx);
                }
                h.kcx = sift_mem_allocset_create(h.cxt, c"sift keyed".as_ptr());
                let old = r3_host_mcxt_switch(h.kcx);
                let mut a = Bm25aCall::default();
                a.p[0] = pg_handles;
                a.i[0] = 0;
                check_st(bm25a_leaf_fb(21, &mut a, &mut eb), &eb);
                h.kfilter = ptr::null_mut();
                h.ktie_in = ptr::null_mut();
                let kc = palloc0(core::mem::size_of::<RsKeyedPage>()).cast::<RsKeyedPage>();
                (*kc).blk = INVALID_BLOCK_NUMBER;
                (*kc).kkey = a.p[1].cast();
                (*kc).knull = a.p[2].cast();
                (*kc).keyinclude = a.p[3].cast();
                (*kc).keytype = a.p[4].cast();
                if h.kincluded {
                    let nk = h.nkeys.max(0) as usize;
                    (*kc).attrs = palloc0(nk * core::mem::size_of::<CSiftAttrBlock>()).cast();
                    (*kc).rows = palloc(nk * (SIFT_OFFMASK_WORDS * 64 * 9 + 8)).cast();
                }
                h.kcache_rs = kc.cast();
                h.it = sift_iter_begin(h.plan);
                let _ = r3_host_mcxt_switch(old);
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
                        let mut a = Bm25aCall::default();
                        a.p[0] = pg_handles;
                        a.i = [1, i as i64, 0, 0, 0, 0];
                        check_st(bm25a_leaf_fb(21, &mut a, &mut eb), &eb);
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
                *out_bool = bm25a_csc_ranked_vis(pg_handles, &mut tid);
            }
        })
    }
}

pub(crate) unsafe fn fb_begin_rs(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
    nclause_out: *mut c_int,
    need_max_out: *mut bool,
    pg_handles_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let td = CreateTemplateTupleDesc(1);
            TupleDescInitEntry(td, 1, c"tid".as_ptr(), TIDOID, -1, 0);
            let mut a = Bm25aCall::default();
            a.p[0] = node;
            a.p[1] = estate;
            a.p[2] = td;
            a.i[0] = 0;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_fb(24, &mut a, &mut eb), &eb);
            let (h, heap, ttable, qcxt, snap, min_ops) =
                (a.p[0], a.p[1], a.p[2], a.p[3], a.p[4], a.p[5]);
            let heapslot = table_slot_create(heap, ttable.cast());
            let loadslot = table_slot_create(heap, ttable.cast());
            let rowslot = MakeSingleTupleTableSlot(td, min_ops);
            let cxt = sift_mem_allocset_create(qcxt, c"sift score scan".as_ptr());
            let mut b = Bm25aCall::default();
            b.p = [
                h,
                heapslot,
                loadslot,
                rowslot,
                cxt,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            b.i[0] = 1;
            check_st(bm25a_leaf_fb(24, &mut b, &mut eb), &eb);
            if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
                PredicateLockRelation(heap, snap);
            }
            *nclause_out = a.i[1] as c_int;
            *need_max_out = a.b[0];
            *pg_handles_out = h;
        })
    }
}
