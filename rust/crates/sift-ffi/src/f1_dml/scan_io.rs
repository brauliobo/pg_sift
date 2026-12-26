//! Pure Rust replacements for `sift_f1_scan_io_try` + `sift_pg_f1_scan_host_op`
//! — zero legacy `OP_F1_SCAN_EXEC` / `Q_F1_SCAN_FIELDS`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_maint::tomb_ops::SNAPSHOT_DIRTY;
use sift_maint::tomb_ops::SNAPSHOT_SELF;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::abi::consts::{SIFT_PAGE_DATA_OFFSET, SIFT_TOMB_UPDATE};
use crate::f1_dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs, slot_store_tuple_rs};
use crate::f1_dml::c_prims::{
    MemoryContextSwitchTo, dir_off, f1_buf, f1_stor_a, f1_tup, mcxt_reset, ptr_at, rd_at, rel_off,
    scan_off, wr_at,
};
use crate::f1_dml::core_ops::{
    fetch_lazy_rs, fetch_row_rs, free_row_rs, nvblocks_rs, read_wbuf_page_copy_rs, refresh_rs,
    rowver_init, rowver_tuple_rs, store_tuple_free_rs, wbuf_page_rs,
};
use crate::f1_dml::core_orch::{sift_tbl_page_rec, tbl_rel_impl, zero_row_ver};
use crate::f1_dml::gscan_exec::{gscan_block_rs, gscan_plain_rs, gscan_range_rs};
use crate::f1_dml::leaf::{
    CSiftTblRec, CSiftTblScanSeg, CSiftTblSeg, Q_F1_XID_OP, SIFT_TBL_MAX_OFF, key_tid,
};
use crate::f1_dml::scan::{CF1ScanIo, CSiftTblRowVer as ScanRowVer, sift_rs_f1_scan_in_range};
use crate::f1_dml::scan_exec::{
    F1BuildCtxRs, F1FetchCtxRs, ensure_scan_gscan_rs, fetch_version_rs, fetch_visible_rs,
    scan_store_rs, seg_map_rs,
};
use crate::f1_dml::scan_orch::{
    CF1ScanHostOp, sift_tbl_gscan_next, sift_tbl_gscan_prev, sift_tbl_gscan_seek_end,
};
use crate::guard::host_try;
use crate::pg::externs::XidInMVCCSnapshot;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_has_hot;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{
    sift_tomb_find, sift_tomb_hot_offsets, sift_tomb_hot_pred, sift_tomb_sync,
};
use crate::r3_f1_ct_ffi::tbl_mvcc::{
    CSiftTblDel, CSiftTblRowVer, sift_tbl_chain_skip, sift_tbl_del_state, sift_tbl_hot_next,
    sift_tbl_visible,
};
use crate::r3_f1_ct_ffi::tbl_scan_reader::{
    sift_rs_f1_analyze_group_block, sift_rs_f1_analyze_group_vblock, sift_rs_f1_analyze_plan,
    sift_rs_f1_analyze_thin_mask, sift_rs_f1_build_verdict, sift_rs_f1_fetch_chain_dead,
    sift_rs_f1_scan_find_vblock_seg, sift_rs_f1_scan_resolve_ordinal,
};
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, heap_freetuple, tbl_q};
use crate::r3_tbl2_ffi::{R3_ERR_INTERNAL, pg_alloc_in, raise_pg_err};

const SIFT_TBL_DEL_NONE: c_int = 0;

unsafe extern "C" {
    static default_statistics_target: c_int;
    static SnapshotSelfData: c_void;
    static SnapshotAnyData: c_void;
}

fn push_errctx_box(rel: *mut c_void) -> *mut c_void {
    let ctx = Box::into_raw(Box::new([0u64; 25]));
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    unsafe { sift_errctx_push(ctx.cast(), relid) };
    ctx.cast()
}

fn pop_errctx_box(p: *mut c_void) {
    if !p.is_null() {
        unsafe {
            sift_errctx_pop(p.cast());
            drop(Box::from_raw(p.cast::<[u64; 25]>()));
        }
    }
}

pub(crate) fn scan_host_op_impl(op: c_int, io: &mut CF1ScanHostOp) -> Result<(), SiftError> {
    match op {
        1 => {
            let rel: *mut c_void = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let desc: *mut c_void = unsafe { rd_at(io.p1, scan_off::SLOT_DESC) };
            unsafe { wr_at(io.p0, scan_off::scan(scan_off::SCAN_DESC), desc) };
            io.p2 = push_errctx_box(rel);
        }
        2 => pop_errctx_box(io.p0),
        3 => {
            let rel: *mut c_void = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let rowcxt: *mut c_void =
                unsafe { rd_at(io.p0, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            io.p1 = unsafe { MemoryContextSwitchTo(rowcxt) };
            io.p2 = push_errctx_box(rel);
        }
        4 => {
            pop_errctx_box(io.p1);
            unsafe { MemoryContextSwitchTo(io.p0) };
        }
        5 => {
            let rel: *mut c_void = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            io.p2 = push_errctx_box(rel);
        }
        6 => {
            let rel: *mut c_void = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let snap: *mut c_void = unsafe { rd_at(io.p0, scan_off::BASE_RS_SNAPSHOT) };
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st)?;
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            unsafe { sift_tomb_sync(rel, tomb_ptr.cast()) };
            let fc = Box::into_raw(Box::new(F1FetchCtxRs {
                rel,
                st,
                snap,
                slot: ptr::null_mut(),
                sync: false,
            }));
            io.p1 = fc.cast();
        }
        7 => unsafe {
            *io.p0.cast::<CItemPointerData>() = key_tid(io.u64_0);
            if !io.p1.is_null() {
                drop(Box::from_raw(io.p1.cast::<F1FetchCtxRs>()));
            }
        },
        _ => {}
    }
    Ok(())
}

pub(crate) fn scan_io_impl(
    ctx: *mut c_void,
    op: c_int,
    io: &mut CF1ScanIo,
) -> Result<(), SiftError> {
    match op {
        1 => {}
        2 => {
            let par: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_PAR)) };
            let next_p =
                unsafe { ptr_at(par, scan_off::par(scan_off::PAR_NEXT)).cast::<AtomicU64>() };
            io.a = unsafe { (*next_p).fetch_add(1, Ordering::Relaxed) };
        }
        3 => {
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let cur_p = unsafe { ptr_at(ctx, scan_off::scan(scan_off::SCAN_CURSOR)) };
            let (mut si, mut pi) = (0i32, 0u32);
            let mut ok = false;
            if unsafe {
                sift_rs_f1_scan_resolve_ordinal(
                    segs.cast(),
                    nseg,
                    cur_p.cast(),
                    io.u0,
                    &mut si,
                    &mut pi,
                )
            } {
                let seg = unsafe { &*segs.add(si as usize) };
                let rs: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_RS)) };
                if unsafe { sift_rs_f1_scan_in_range(rs, (seg.vbase + u64::from(pi)) as u32) } {
                    let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                    let reqs: u64 = unsafe { rd_at(cur_p, 16) };
                    unsafe { wr_at(cur_p, 16, reqs + 1) };
                    let map = unsafe {
                        &mut *ptr_at(ctx, scan_off::scan(scan_off::SCAN_MAP)).cast::<CSiftTblSeg>()
                    };
                    let m = seg_map_rs(map, seg);
                    let blk = wbuf_page_rs(rel, m, pi)?;
                    let copy: *mut u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
                    if read_wbuf_page_copy_rs(rel, blk, seg.gen_id, copy)? {
                        let nr: u16 = unsafe { rd_at(copy.cast(), SIFT_PAGE_DATA_OFFSET + 4) };
                        let curv = (seg.vbase + u64::from(pi)) as u32;
                        unsafe {
                            wr_at(
                                ctx,
                                scan_off::scan(scan_off::SCAN_CUR),
                                seg as *const CSiftTblScanSeg,
                            );
                            wr_at(ctx, scan_off::scan(scan_off::SCAN_CURV), curv);
                            wr_at(ctx, scan_off::scan(scan_off::SCAN_NROWS), u32::from(nr));
                        }
                        ok = true;
                    }
                }
            }
            io.b0 = ok;
            io.u1 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CURV)) };
            io.u2 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NROWS)) };
        }
        4 => {
            let snap: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let g = ensure_scan_gscan_rs(ctx, snap)?;
            gscan_range_rs(g, io.u0, io.u1);
            io.b0 = true;
        }
        5 => {
            let g: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            unsafe { sift_tbl_gscan_seek_end(g) };
        }
        6 => {
            let g: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            io.b0 = unsafe {
                if io.b1 {
                    sift_tbl_gscan_next(g, (&raw mut io.rv).cast())
                } else {
                    sift_tbl_gscan_prev(g, (&raw mut io.rv).cast())
                }
            };
        }
        7 => {
            let g: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            io.b0 = gscan_plain_rs(g);
        }
        8 => {
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let cur: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            let cur_gen = unsafe { (*cur).gen_id };
            let rec = unsafe { sift_tbl_page_rec(copy, cur_gen, io.u1) }.cast::<CSiftTblRec>();
            unsafe { wr_at(ctx, scan_off::scan(scan_off::SCAN_REC), rec) };
            if !rec.is_null() {
                let mut rv = zero_row_ver();
                rowver_init(
                    &mut rv,
                    CItemPointerData::new(io.u0, io.u1 as u16),
                    unsafe { &*rec },
                );
                unsafe {
                    ptr::copy_nonoverlapping(
                        (&raw const rv).cast::<u8>(),
                        (&raw mut io.rv).cast::<u8>(),
                        size_of::<ScanRowVer>(),
                    );
                }
                io.b0 = true;
            }
        }
        9 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let snap: *mut c_void = if io.b1 {
                (&raw const SnapshotSelfData).cast_mut()
            } else {
                unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) }
            };
            io.b0 = unsafe { sift_tbl_visible(rel, st, snap, (&raw const io.rv).cast()) };
        }
        10 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let rv = unsafe { &mut *(&raw mut io.rv).cast::<CSiftTblRowVer>() };
            scan_store_rs(rel, ctx, rv, io.p0)?;
        }
        11 => {
            let _ = f1_tup(0, &[io.p0], &[], 0, 0)?;
        }
        12 => {
            let cur_p = unsafe { ptr_at(ctx, scan_off::scan(scan_off::SCAN_CURSOR)) };
            unsafe {
                wr_at::<c_int>(cur_p, 0, io.i0);
                wr_at::<u32>(cur_p, 4, io.u0);
            }
        }
        13 => {
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let idx = unsafe { sift_rs_f1_scan_find_vblock_seg(segs.cast(), nseg, io.u0) };
            if idx >= 0 {
                let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                let map = unsafe {
                    &mut *ptr_at(ctx, scan_off::scan(scan_off::SCAN_MAP)).cast::<CSiftTblSeg>()
                };
                let m = seg_map_rs(map, unsafe { &*segs.add(idx as usize) });
                let copy: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
                let ld = f1_stor_a(
                    37,
                    &[rel, (m as *mut CSiftTblSeg).cast(), copy],
                    &[u64::from(io.u0)],
                    1,
                )?;
                io.b0 = ld.u[0] != 0;
                io.a = ld.u[1];
            } else {
                io.b0 = false;
                io.a = 0;
            }
        }
        14 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let snap: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let rec = unsafe { sift_tbl_page_rec(copy, io.a, io.u1) }.cast::<CSiftTblRec>();
            if !rec.is_null() {
                let tid = CItemPointerData::new(io.u0, io.u1 as u16);
                let mut rv = zero_row_ver();
                rowver_init(&mut rv, tid, unsafe { &*rec });
                let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
                let hot_skip =
                    io.b1 && unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), rv.key, &mut 0u64) };
                if !hot_skip && unsafe { sift_tbl_visible(rel, st, snap, &rv) } {
                    rowver_tuple_rs(rel, &mut rv, rec, io.a, tid)?;
                    io.p0 = rv.tuple;
                }
            }
        }
        15 => {
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            io.a = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
        }
        16 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            unsafe {
                sift_tomb_hot_offsets(
                    rel,
                    tomb_ptr.cast(),
                    io.u0,
                    ptr::null_mut(),
                    io.mask.as_mut_ptr(),
                )
            };
        }
        17 => {
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
            io.b0 = unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), io.a, &mut 0u64) };
        }
        18 => {
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            io.b0 = unsafe { sift_tbl_hot_next(st, io.a, &mut io.b) };
        }
        19 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let snap: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            io.b = unsafe { sift_tbl_chain_skip(rel, st, snap, io.a, ptr::null_mut()) };
        }
        20 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let snap: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let mut rv = zero_row_ver();
            if fetch_row_rs(rel, st, key_tid(io.a), &mut rv)? {
                if unsafe { sift_tbl_visible(rel, st, snap, &rv) } {
                    io.p0 = rv.tuple;
                } else {
                    free_row_rs(&mut rv);
                }
            }
        }
        21 | 22 => {
            let snap: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let g = ensure_scan_gscan_rs(ctx, snap)?;
            let mask = if io.b1 { io.mask.as_ptr() } else { ptr::null() };
            io.i0 = if op == 21 {
                gscan_block_rs(
                    g,
                    io.u0,
                    mask,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    io.p0.cast(),
                )?
            } else {
                gscan_block_rs(
                    g,
                    io.u0,
                    mask,
                    io.p0.cast(),
                    io.p1.cast(),
                    io.p2.cast(),
                    ptr::null_mut(),
                )?
            };
        }
        23 => unsafe { heap_freetuple(io.p0) },
        24 => store_tuple_free_rs(io.p0, io.p1)?,
        25 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let tid = key_tid(io.a);
            if slot_is_lazy_rs(io.p0) {
                let g: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
                slot_store_group_rs(io.p0, rel, tid, g, io.u0, io.u1)?;
                io.b0 = true;
            } else {
                let mut rv = zero_row_ver();
                if fetch_row_rs(rel, st, tid, &mut rv)? {
                    store_tuple_free_rs(io.p0, rv.tuple)?;
                    io.b0 = true;
                }
            }
        }
        26 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let snap: *mut c_void = if io.b1 {
                (&raw const SnapshotAnyData).cast_mut()
            } else {
                unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) }
            };
            io.b0 = fetch_visible_rs(
                rel,
                st,
                key_tid(io.a),
                snap,
                io.p0,
                ptr::null_mut(),
                false,
                true,
            )?;
        }
        27 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let chunk_cx = f1_tup(47, &[ctx], &[], 0, 0)?.u[0] as usize as *mut c_void;
            let prev = unsafe { MemoryContextSwitchTo(chunk_cx) };
            let res: Result<u32, SiftError> = (|| {
                let nb = nvblocks_rs(rel)? as u32;
                let nxt =
                    f1_tup(54, &[io.p0], &[u64::from(nb), u64::from(io.u0)], 2, 0)?.u[0] as u32;
                Ok(if nxt >= nb { u32::MAX } else { nxt })
            })();
            unsafe { MemoryContextSwitchTo(prev) };
            io.u1 = res?;
        }
        28 => {
            let rowcxt: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            mcxt_reset(rowcxt)?;
        }
        29 => {
            io.u2 = f1_tup(54, &[io.p0], &[u64::from(io.u0), u64::from(io.u1)], 3, 0)?.u[0] as u32;
        }
        30 => slot_store_tuple_rs(io.p0, io.p1)?,
        31 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let dst = unsafe { default_statistics_target };
            let an_p = f1_buf(5, &[rel], &[], 0)?.u[0];
            let an_m = an_p.min(300 * (dst as u64));
            let ranges = pg_alloc_in(
                ptr::null_mut(),
                ((nseg.max(0) as usize) + 1) * 2 * size_of::<u64>(),
                false,
            )?
            .cast::<u64>();
            let mut nranges: c_int = 0;
            let mut an_v: u64 = 0;
            let mut an_keep: u32 = 0;
            let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
            let ndocs: u64 = unsafe { rd_at(dir, dir_off::META_NDOCS) };
            unsafe {
                sift_rs_f1_analyze_plan(
                    segs.cast(),
                    nseg,
                    next_vb,
                    ndocs,
                    dst,
                    ranges,
                    &mut nranges,
                    &mut an_v,
                    &mut an_keep,
                );
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_P), an_p);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_M), an_m);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_V), an_v);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_KEEP), an_keep);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_RANGES), ranges);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_NRANGES), nranges);
            }
            io.a = an_p;
            io.b = an_m;
            io.c = an_v;
            io.u0 = an_keep;
        }
        32 => {
            let (an_p, ndpages, an_m, an_v): (u64, u32, u64, u64) = unsafe {
                (
                    rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_P)),
                    rd_at(ctx, scan_off::scan(scan_off::SCAN_NDPAGES)),
                    rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_M)),
                    rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_V)),
                )
            };
            let mut cur = io.a;
            let mut end = 0u64;
            let mut w = 0.0f64;
            unsafe {
                sift_rs_f1_analyze_group_block(
                    an_p, ndpages, an_m, an_v, cur, &mut cur, &mut end, &mut w,
                )
            };
            io.a = cur;
            io.b = end;
            io.f0 = w;
        }
        33 => {
            let ranges: *const u64 =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_RANGES)) };
            let nranges: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_NRANGES)) };
            let an_keep: u32 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_KEEP)) };
            let mut vb = 0u32;
            if !unsafe { sift_rs_f1_analyze_group_vblock(ranges, nranges, io.a, &mut vb) } {
                return Err(raise_pg_err(
                    R3_ERR_INTERNAL,
                    &format!(
                        "sift_table: vblock {} of the column groups is out of range",
                        io.a
                    ),
                    None,
                    None,
                ));
            }
            let keep = if an_keep > 1 {
                let mask =
                    unsafe { ptr_at(ctx, scan_off::scan(scan_off::SCAN_AN_MASK)).cast::<u64>() };
                unsafe { sift_rs_f1_analyze_thin_mask(vb, an_keep, SIFT_TBL_MAX_OFF, mask) };
                mask.cast_const()
            } else {
                ptr::null()
            };
            let snap_self = (&raw const SnapshotSelfData).cast_mut();
            let g = ensure_scan_gscan_rs(ctx, snap_self)?;
            io.i0 = gscan_block_rs(
                g,
                vb,
                keep,
                io.p0.cast(),
                io.p1.cast(),
                io.p2.cast(),
                ptr::null_mut(),
            )?;
        }
        34 => {
            let rel: *mut c_void = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let cur: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            let cur_gen = unsafe { (*cur).gen_id };
            let rec = unsafe { sift_tbl_page_rec(copy, cur_gen, io.u1) }.cast::<CSiftTblRec>();
            if !rec.is_null() {
                let tid = CItemPointerData::new(io.u0, io.u1 as u16);
                let mut rv = zero_row_ver();
                io.b0 = true;
                rowver_init(&mut rv, tid, unsafe { &*rec });
                let snap_self = (&raw const SnapshotSelfData).cast_mut();
                if unsafe { sift_tbl_visible(rel, st, snap_self, &rv) } {
                    rowver_tuple_rs(rel, &mut rv, rec, cur_gen, tid)?;
                    io.p0 = rv.tuple;
                }
            }
        }
        35 => {
            let fc = unsafe { &*ctx.cast::<F1FetchCtxRs>() };
            let mut del = CSiftTblDel::default();
            let mut xid = 0u32;
            unsafe { sift_tbl_del_state(fc.st, io.a, &mut del) };
            if unsafe {
                sift_rs_f1_fetch_chain_dead(fc.rel, fc.st, (&raw const del).cast(), &mut xid)
            } {
                io.b0 = true;
                io.u0 = xid;
            } else if !io.b1 && del.state == SIFT_TBL_DEL_NONE {
                let mut rv = zero_row_ver();
                if !fetch_lazy_rs(fc.rel, fc.st, key_tid(io.a), &mut rv)? {
                    io.b0 = true;
                } else {
                    free_row_rs(&mut rv);
                }
            }
        }
        36 => {
            let fc = unsafe { &*ctx.cast::<F1FetchCtxRs>() };
            let mut rv = zero_row_ver();
            if fetch_lazy_rs(fc.rel, fc.st, key_tid(io.a), &mut rv)? {
                free_row_rs(&mut rv);
                let tomb_ptr = unsafe { ptr_at(fc.st, rel_off::TOMB) };
                let mut n = 0;
                let e = unsafe { sift_tomb_find(tomb_ptr.cast(), rv.key, &mut n) };
                let mut succ = 0u64;
                if !e.is_null() {
                    for i in 0..n as usize {
                        let ent = unsafe { &*e.add(i) };
                        if ent.kind == SIFT_TOMB_UPDATE {
                            let is_cur = tbl_q(
                                Q_F1_XID_OP,
                                ptr::null(),
                                ptr::null(),
                                (i64::from(ent.xid) << 4) | 6,
                            ) != 0;
                            let vis_commit = is_cur
                                || (!unsafe { XidInMVCCSnapshot(ent.xid, fc.snap) }
                                    && tbl_q(
                                        Q_F1_XID_OP,
                                        ptr::null(),
                                        ptr::null(),
                                        (i64::from(ent.xid) << 4) | 8,
                                    ) != 0);
                            if vis_commit {
                                succ = ent.succ;
                            }
                        }
                    }
                }
                io.b0 = succ != 0;
                io.b = succ;
            }
        }
        37 => {
            let fc = unsafe { &*ctx.cast::<F1FetchCtxRs>() };
            let stype: c_int = unsafe { rd_at(fc.snap, 0) };
            if fc.sync && (stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_SELF) {
                refresh_rs(fc.rel, fc.st)?;
                let tomb_ptr = unsafe { ptr_at(fc.st, rel_off::TOMB) };
                unsafe { sift_tomb_sync(fc.rel, tomb_ptr.cast()) };
            }
            let mut key = io.a;
            let mut skip_dead = true;
            if io.b1 {
                key = unsafe { sift_tbl_chain_skip(fc.rel, fc.st, fc.snap, key, &mut skip_dead) };
            }
            let (found, this_dead) =
                fetch_version_rs(fc.rel, fc.st, key_tid(key), fc.snap, fc.slot)?;
            io.b0 = found;
            io.b1 = skip_dead && this_dead;
            let mut succ = 0u64;
            io.b = if !found && unsafe { sift_tbl_hot_next(fc.st, key, &mut succ) } {
                succ
            } else {
                0
            };
        }
        38 => {
            let bc = unsafe { &*ctx.cast::<F1BuildCtxRs>() };
            let tomb_ptr = unsafe { ptr_at(bc.st, rel_off::TOMB) };
            let mut root = io.a;
            let mut next = 0u64;
            if !unsafe { sift_tomb_has_hot(tomb_ptr.cast()) } {
                io.i0 = 0;
            } else if unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), io.a, &mut root) } {
                let mut prv = zero_row_ver();
                if fetch_lazy_rs(bc.rel, bc.st, key_tid(root), &mut prv)? {
                    free_row_rs(&mut prv);
                    io.i0 = 1;
                } else {
                    let mut pred = 0u64;
                    while unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), root, &mut pred) } {
                        root = pred;
                    }
                    io.i0 = 2;
                    io.b = root;
                }
            } else if !unsafe { sift_tbl_hot_next(bc.st, io.a, &mut next) } {
                io.i0 = 0;
            } else {
                io.i0 = 2;
                io.b = root;
            }
        }
        39 => {
            let bc = unsafe { &*ctx.cast::<F1BuildCtxRs>() };
            let mut cur = unsafe { *bc.rv };
            let have = if !io.b1 {
                fetch_lazy_rs(bc.rel, bc.st, key_tid(io.a), &mut cur)?
            } else {
                true
            };
            if have {
                let mut v = 0;
                host_try(|eb| unsafe {
                    sift_rs_f1_build_verdict(
                        bc.rel,
                        bc.st,
                        (&raw const cur).cast(),
                        bc.oldest,
                        bc.anyvisible,
                        bc.mvcc,
                        bc.snap,
                        &mut v,
                        eb,
                    )
                })?;
                if !io.b1 {
                    free_row_rs(&mut cur);
                }
                io.i0 = v;
            }
            let mut next = 0u64;
            io.b0 = unsafe { sift_tbl_hot_next(bc.st, io.a, &mut next) };
            io.b = next;
        }
        _ => {}
    }
    Ok(())
}
