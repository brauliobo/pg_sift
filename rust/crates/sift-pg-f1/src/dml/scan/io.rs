use crate::abi::consts::{SIFT_PAGE_DATA_OFFSET, SIFT_TOMB_UPDATE};
use crate::common::host_out;
use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs, slot_store_tuple_rs};
use crate::dml::c_prims::{
    MemoryContextSwitchTo, dir_off, mcxt_reset, ptr_at, rd_at, rel_off, scan_off, wr_at,
};
use crate::dml::core::{
    fetch_lazy_rs, fetch_row_rs, free_row_rs, nvblocks_rs, read_wbuf_page_copy_rs, refresh_rs,
    rowver_init, rowver_tuple_rs, store_tuple_free_rs, wbuf_page_rs,
};
use crate::dml::core_orch::{sift_tbl_page_rec, tbl_rel_impl, zero_row_ver};
use crate::dml::gscan_exec::{GscanState, gscan_block_rs, gscan_plain_rs, gscan_range_rs};
use crate::dml::leaf::{
    CSiftTblRec, CSiftTblScanSeg, CSiftTblSeg, Q_F1_XID_OP, SIFT_TBL_MAX_OFF, key_tid,
};
use crate::dml::mvcc::{
    CSiftTblDel, sift_tbl_chain_skip, sift_tbl_del_state, sift_tbl_hot_next, sift_tbl_visible,
};
use crate::dml::scan::CF1ScanIo;
use crate::dml::scan::CSiftTblRowVer as ScanRowVer;
use crate::dml::scan::exec::{
    F1BuildCtxRs, F1FetchCtxRs, FetchVisibleRsArgs, ensure_scan_gscan_rs, fetch_version_rs,
    fetch_visible_rs, scan_store_rs, seg_map_rs,
};
use crate::dml::scan::orch::{
    CF1ScanHostOp, sift_tbl_gscan_next, sift_tbl_gscan_prev, sift_tbl_gscan_seek_end,
};
use crate::dml::scan::reader::{
    SiftRsF1AnalyzeGroupBlockArgs, SiftRsF1AnalyzePlanArgs, SiftRsF1BuildVerdictArgs,
    sift_rs_f1_analyze_group_block, sift_rs_f1_analyze_group_vblock, sift_rs_f1_analyze_plan,
    sift_rs_f1_analyze_thin_mask, sift_rs_f1_build_verdict, sift_rs_f1_fetch_chain_dead,
    sift_rs_f1_scan_find_vblock_seg, sift_rs_f1_scan_resolve_ordinal,
};
use crate::dml::scan::sift_rs_f1_scan_in_range;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::pg::externs::XidInMVCCSnapshot;
use crate::table::common::{TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err};
use crate::table::f2::leaf::{Q_REL_OID, heap_freetuple, tbl_q};
use crate::tomb::entry::{
    sift_tomb_find, sift_tomb_hot_offsets, sift_tomb_hot_pred, sift_tomb_sync,
};
use crate::tomb::runtime::sift_tomb_has_hot;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_maint::tomb::{SNAPSHOT_DIRTY, SNAPSHOT_SELF};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
const SIFT_TBL_DEL_NONE: c_int = 0;
unsafe extern "C" {
    static default_statistics_target: c_int;
    static SnapshotSelfData: c_void;
    static SnapshotAnyData: c_void;
}
fn push_errctx_box(rel: *mut sift_abi::HostRel) -> *mut c_void {
    let ctx = Box::into_raw(Box::new([0u64; 25]));
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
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
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let desc: *mut c_void = unsafe { rd_at(io.p1, scan_off::SLOT_DESC) };
            unsafe { wr_at(io.p0, scan_off::scan(scan_off::SCAN_DESC), desc) };
            io.p2 = push_errctx_box(rel);
        }
        2 => pop_errctx_box(io.p0.cast()),
        3 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let rowcxt: *mut c_void =
                unsafe { rd_at(io.p0, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            io.p1 = unsafe { MemoryContextSwitchTo(rowcxt.cast()).cast() };
            io.p2 = push_errctx_box(rel);
        }
        4 => {
            pop_errctx_box(io.p1.cast());
            unsafe { MemoryContextSwitchTo(io.p0.cast()) };
        }
        5 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            io.p2 = push_errctx_box(rel);
        }
        6 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(io.p0, scan_off::BASE_RS_SNAPSHOT) };
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
            unsafe { sift_tomb_sync(rel, tomb_ptr.cast()) };
            let fc = Box::into_raw(Box::new(F1FetchCtxRs {
                rel,
                st: st.cast(),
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
            let next_p = unsafe {
                ptr_at(par.cast(), scan_off::par(scan_off::PAR_NEXT)).cast::<AtomicU64>()
            };
            io.a = unsafe { (*next_p).fetch_add(1, Ordering::Relaxed) };
        }
        3 => {
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let cur_p = unsafe { ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_CURSOR)) };
            let (mut si, mut pi) = (0i32, 0u32);
            let mut ok = false;
            if unsafe {
                sift_rs_f1_scan_resolve_ordinal(
                    opt_slice(segs, nseg as usize),
                    nseg,
                    cur_p.cast(),
                    io.u0,
                    &mut si,
                    &mut pi,
                )
            } {
                let seg = unsafe { &*segs.add(si as usize) };
                let rs: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_RS)) };
                if unsafe {
                    sift_rs_f1_scan_in_range(rs.cast(), (seg.vbase + u64::from(pi)) as u32)
                } {
                    let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                    let reqs: u64 = unsafe { rd_at(cur_p, 16) };
                    unsafe { wr_at(cur_p, 16, reqs + 1) };
                    let map = unsafe {
                        &mut *ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_MAP))
                            .cast::<CSiftTblSeg>()
                    };
                    let m = seg_map_rs(map, seg);
                    let blk = wbuf_page_rs(rel, m, pi)?;
                    let copy: *mut u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
                    if read_wbuf_page_copy_rs(rel, blk, seg.generation, copy)? {
                        let nr: u16 = unsafe { rd_at(copy, SIFT_PAGE_DATA_OFFSET + 4) };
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
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let g = ensure_scan_gscan_rs(ctx, snap)?;
            gscan_range_rs(g, io.u0, io.u1);
            io.b0 = true;
        }
        5 => {
            let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            unsafe { sift_tbl_gscan_seek_end(g) };
        }
        6 => {
            let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            io.b0 = unsafe {
                if io.b1 {
                    sift_tbl_gscan_next(g, (&raw mut io.rv).cast())
                } else {
                    sift_tbl_gscan_prev(g, (&raw mut io.rv).cast())
                }
            };
        }
        7 => {
            let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            io.b0 = gscan_plain_rs(g);
        }
        8 => {
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let cur: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            let cur_gen = unsafe { (*cur).generation };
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
            let (rel, st) = unsafe { scan_relation(ctx) };
            let snap: *mut sift_abi::HostSnap = if io.b1 {
                (&raw const SnapshotSelfData).cast_mut().cast()
            } else {
                unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) }
            };
            io.b0 = unsafe { sift_tbl_visible(rel, st, snap, (&raw const io.rv)) };
        }
        10 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let rv = unsafe { &mut *(&raw mut io.rv) };
            scan_store_rs(rel, ctx, rv, io.p0.cast())?;
        }
        11 => {
            crate::table::f2::pg::clear_slot(io.p0.cast())?;
        }
        12 => {
            let cur_p = unsafe { ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_CURSOR)) };
            unsafe {
                wr_at::<c_int>(cur_p, 0, io.i0);
                wr_at::<u32>(cur_p, 4, io.u0);
            }
        }
        13 => {
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let idx = unsafe {
                sift_rs_f1_scan_find_vblock_seg(opt_slice(segs, nseg as usize), nseg, io.u0)
            };
            if idx >= 0 {
                let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                let map = unsafe {
                    &mut *ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_MAP))
                        .cast::<CSiftTblSeg>()
                };
                let m = seg_map_rs(map, unsafe { &*segs.add(idx as usize) });
                let copy: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
                let ld = crate::table::f2::pg::load_vblock(
                    rel,
                    (m as *mut CSiftTblSeg).cast(),
                    copy.cast(),
                    io.u0,
                    1,
                )?;
                io.b0 = ld.ok;
                io.a = ld.generation;
            } else {
                io.b0 = false;
                io.a = 0;
            }
        }
        14 => {
            let (rel, st) = unsafe { scan_relation(ctx) };
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let rec = unsafe { sift_tbl_page_rec(copy, io.a, io.u1) }.cast::<CSiftTblRec>();
            if !rec.is_null() {
                let tid = CItemPointerData::new(io.u0, io.u1 as u16);
                let mut rv = zero_row_ver();
                rowver_init(&mut rv, tid, unsafe { &*rec });
                let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
                let hot_skip =
                    io.b1 && unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), rv.key, &mut 0u64) };
                if !hot_skip && unsafe { sift_tbl_visible(rel, st, snap, &rv) } {
                    rowver_tuple_rs(rel, &mut rv, rec, io.a, tid)?;
                    io.p0 = rv.tuple.cast();
                }
            }
        }
        15 => {
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            io.a = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
        }
        16 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let st: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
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
            let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
            io.b0 = unsafe { sift_tomb_hot_pred(tomb_ptr.cast(), io.a, &mut 0u64) };
        }
        18 => {
            let st: *mut sift_abi::HostTableState =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)) };
            io.b0 = unsafe { sift_tbl_hot_next(st, io.a, &mut io.b) };
        }
        19 => {
            let (rel, st) = unsafe { scan_relation(ctx) };
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            io.b = unsafe { sift_tbl_chain_skip(rel, st, snap, io.a, ptr::null_mut()) };
        }
        20 => {
            let (rel, st) = unsafe { scan_relation(ctx) };
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
            let mut rv = zero_row_ver();
            if fetch_row_rs(rel, st, key_tid(io.a), &mut rv)? {
                if unsafe { sift_tbl_visible(rel, st, snap, &rv) } {
                    io.p0 = rv.tuple.cast();
                } else {
                    free_row_rs(&mut rv);
                }
            }
        }
        21 | 22 => {
            let snap: *mut sift_abi::HostSnap = unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) };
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
        23 => unsafe { heap_freetuple(io.p0.cast()) },
        24 => store_tuple_free_rs(io.p0.cast(), io.p1)?,
        25 => {
            let (rel, st) = unsafe { scan_relation(ctx) };
            let tid = key_tid(io.a);
            if slot_is_lazy_rs(io.p0.cast()) {
                let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
                slot_store_group_rs(io.p0.cast(), rel, tid, g, io.u0, io.u1)?;
                io.b0 = true;
            } else {
                let mut rv = zero_row_ver();
                if fetch_row_rs(rel, st, tid, &mut rv)? {
                    store_tuple_free_rs(io.p0.cast(), rv.tuple.cast())?;
                    io.b0 = true;
                }
            }
        }
        26 => {
            let (rel, st) = unsafe { scan_relation(ctx) };
            let snap: *mut sift_abi::HostSnap = if io.b1 {
                (&raw const SnapshotAnyData).cast_mut().cast()
            } else {
                unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) }
            };
            io.b0 = fetch_visible_rs(FetchVisibleRsArgs {
                rel,
                st,
                tid: key_tid(io.a),
                snap,
                slot: io.p0.cast(),
                all_dead: ptr::null_mut(),
                sync: false,
                chain: true,
            })?;
        }
        27 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let chunk_cx = crate::table::f2::pg::chunk_context(ctx)?;
            let prev = unsafe { MemoryContextSwitchTo(chunk_cx.cast()) };
            let res: Result<u32, SiftError> = (|| {
                let nb = nvblocks_rs(rel)? as u32;
                let nxt = crate::table::f2::pg::sample_block(io.p0.cast(), nb, io.u0)?;
                Ok(if nxt >= nb { u32::MAX } else { nxt })
            })();
            unsafe { MemoryContextSwitchTo(prev) };
            io.u1 = res?;
        }
        28 => {
            let rowcxt: *mut sift_abi::HostMemCtx =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            mcxt_reset(rowcxt)?;
        }
        29 => {
            io.u2 = crate::table::f2::pg::sample_tuple(io.p0.cast(), io.u0, io.u1 as u16)? as u32;
        }
        30 => slot_store_tuple_rs(io.p0.cast(), io.p1)?,
        31 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            let segs: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let dst = unsafe { default_statistics_target };
            let an_p = crate::table::f2::pg::blocks(rel)? as u64;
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
                sift_rs_f1_analyze_plan(SiftRsF1AnalyzePlanArgs {
                    segs,
                    nseg,
                    next_vblock: next_vb,
                    ndocs,
                    stat_target: dst,
                    ranges_out: opt_slice_mut(ranges, ((nseg.max(0) as usize) + 1) * 2),
                    nranges_out: &mut nranges,
                    total_v_out: &mut an_v,
                    keep_out: &mut an_keep,
                });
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
            sift_rs_f1_analyze_group_block(SiftRsF1AnalyzeGroupBlockArgs {
                an_p,
                ndpages,
                an_m,
                an_v,
                c: cur,
                cur_out: &mut cur,
                end_out: &mut end,
                weight_out: &mut w,
            });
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
            if !unsafe {
                sift_rs_f1_analyze_group_vblock(
                    opt_slice(ranges, (nranges as usize) * 2),
                    nranges,
                    io.a,
                    &mut vb,
                )
            } {
                return Err(raise_pg_err(
                    TABLE_ERR_INTERNAL,
                    &format!(
                        "sift_table: vblock {} of the column groups is out of range",
                        io.a
                    ),
                    None,
                    None,
                ));
            }
            let keep = if an_keep > 1 {
                let mask = unsafe {
                    ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_AN_MASK)).cast::<u64>()
                };
                unsafe { sift_rs_f1_analyze_thin_mask(vb, an_keep, SIFT_TBL_MAX_OFF, mask) };
                mask.cast_const()
            } else {
                ptr::null()
            };
            let snap_self = (&raw const SnapshotSelfData).cast_mut();
            let g = ensure_scan_gscan_rs(ctx, snap_self.cast())?;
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
            let (rel, st) = unsafe { scan_relation(ctx) };
            let copy: *const u8 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
            let cur: *const CSiftTblScanSeg =
                unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            let cur_gen = unsafe { (*cur).generation };
            let rec = unsafe { sift_tbl_page_rec(copy, cur_gen, io.u1) }.cast::<CSiftTblRec>();
            if !rec.is_null() {
                let tid = CItemPointerData::new(io.u0, io.u1 as u16);
                let mut rv = zero_row_ver();
                io.b0 = true;
                rowver_init(&mut rv, tid, unsafe { &*rec });
                let snap_self = (&raw const SnapshotSelfData).cast_mut();
                if unsafe { sift_tbl_visible(rel, st, snap_self.cast(), &rv) } {
                    rowver_tuple_rs(rel, &mut rv, rec, cur_gen, tid)?;
                    io.p0 = rv.tuple.cast();
                }
            }
        }
        35 => {
            let fc = unsafe { &*ctx.cast::<F1FetchCtxRs>() };
            let mut del = CSiftTblDel::default();
            let mut xid = 0u32;
            unsafe { sift_tbl_del_state(fc.st, io.a, &mut del) };
            if unsafe { sift_rs_f1_fetch_chain_dead(fc.rel, fc.st, &del, &mut xid) } {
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
                let tomb_ptr = unsafe { ptr_at(fc.st.cast(), rel_off::TOMB) };
                let mut n = 0;
                let e = unsafe { sift_tomb_find(tomb_ptr.cast(), rv.key, &mut n) };
                let mut succ = 0u64;
                if !e.is_null() {
                    for ent in unsafe { opt_slice(e, n as usize) } {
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
                let tomb_ptr = unsafe { ptr_at(fc.st.cast(), rel_off::TOMB) };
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
            let tomb_ptr = unsafe { ptr_at(bc.st.cast(), rel_off::TOMB) };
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
                let v = host_out(0, |output, err| unsafe {
                    sift_rs_f1_build_verdict(SiftRsF1BuildVerdictArgs {
                        rel: bc.rel,
                        st: bc.st,
                        rv: (&raw const cur),
                        oldest: bc.oldest,
                        anyvisible: bc.anyvisible,
                        mvcc: bc.mvcc,
                        snap: bc.snap,
                        verdict_out: output,
                        err,
                    })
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
unsafe fn scan_relation(
    ctx: *mut c_void,
) -> (*mut sift_abi::HostRel, *mut sift_abi::HostTableState) {
    unsafe {
        (
            rd_at(ctx, scan_off::BASE_RS_RD),
            rd_at(ctx, scan_off::scan(scan_off::SCAN_ST)),
        )
    }
}
