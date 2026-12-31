use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs, slot_store_tuple_rs};
use crate::dml::c_prims::{dir_off, mcxt_reset, ptr_at, rd_at, scan_off, wr_at};
use crate::dml::core::{
    fetch_row_rs, free_row_rs, nvblocks_rs, read_wbuf_page_copy_rs, rec_row, rec_version, store_tuple_free_rs,
    wbuf_page_rs,
};
use crate::dml::gscan_exec::{GscanState, gscan_block_rs, gscan_plain_rs, gscan_range_rs};
use crate::dml::leaf::{CSiftTblScanSeg, CSiftTblSeg, SIFT_TBL_MAX_OFF, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
use crate::dml::scan::CF1ScanIo;
use crate::dml::scan::exec::{ensure_scan_gscan_rs, scan_copy, scan_store_rs, seg_map_rs};
use crate::dml::scan::orch::CF1ScanHostOp;
use crate::dml::scan::reader::{
    sift_rs_f1_analyze_group_block, sift_rs_f1_analyze_group_vblock, sift_rs_f1_scan_find_vblock_seg,
    sift_rs_f1_scan_resolve_ordinal,
};
use crate::dml::scan::sift_rs_f1_scan_in_range;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::store::pages::f1_pages;
use crate::table::common::{TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err};
use crate::table::f2::leaf::{Q_REL_OID, heap_freetuple, tbl_q};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostSnap;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_table_f1::read_plan::{analyze_plan, analyze_thin_mask};
use sift_table_f1::wbuf::{page_nrows, page_rec};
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
            sift_pg_base::guard::drop_raw_box(p.cast::<[u64; 25]>());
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
            let rowcxt: *mut c_void = unsafe { rd_at(io.p0, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            io.p1 = rowcxt;
            io.p2 = push_errctx_box(rel);
        }
        4 => {
            pop_errctx_box(io.p1.cast());
        }
        5 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(io.p0, scan_off::BASE_RS_RD) };
            io.p2 = push_errctx_box(rel);
        }
        _ => {}
    }
    Ok(())
}
pub(crate) fn scan_io_impl(ctx: *mut c_void, op: c_int, io: &mut CF1ScanIo) -> Result<(), SiftError> {
    match op {
        1 => {}
        2 => {
            let par: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_PAR)) };
            let next_p = unsafe { ptr_at(par.cast(), scan_off::par(scan_off::PAR_NEXT)).cast::<AtomicU64>() };
            io.a = unsafe { (*next_p).fetch_add(1, Ordering::Relaxed) };
        }
        3 => {
            let segs: *const CSiftTblScanSeg = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let cur_p = unsafe { ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_CURSOR)) };
            let (mut si, mut pi) = (0i32, 0u32);
            let mut ok = false;
            if unsafe {
                sift_rs_f1_scan_resolve_ordinal(
                    opt_slice(segs, nseg.max(0) as usize),
                    nseg,
                    cur_p.cast(),
                    io.u0,
                    &mut si,
                    &mut pi,
                )
            } {
                let seg = unsafe { &*segs.add(si as usize) };
                let rs: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_RS)) };
                if unsafe { sift_rs_f1_scan_in_range(rs.cast(), (seg.vbase + u64::from(pi)) as u32) } {
                    let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                    let reqs: u64 = unsafe { rd_at(cur_p, 16) };
                    unsafe { wr_at(cur_p, 16, reqs + 1) };
                    let map =
                        unsafe { &mut *ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_MAP)).cast::<CSiftTblSeg>() };
                    let m = seg_map_rs(map, seg);
                    // SAFETY: the scan keeps `rel` open and owns the page copy.
                    let (pages, copy) = unsafe { (f1_pages(rel), scan_copy(ctx)) };
                    let blk = wbuf_page_rs(&pages, m, pi)?;
                    if read_wbuf_page_copy_rs(&pages, blk, seg.generation, copy)? {
                        let nr = page_nrows(copy);
                        let curv = (seg.vbase + u64::from(pi)) as u32;
                        unsafe {
                            wr_at(ctx, scan_off::scan(scan_off::SCAN_CUR), seg as *const CSiftTblScanSeg);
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
            // SAFETY: the scan owns its group scan, and nothing else holds it during the step.
            unsafe { &mut *g }.seek_end()?;
        }
        6 => {
            let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            // SAFETY: the scan owns its group scan, and nothing else holds it during the step.
            let row = unsafe { &mut *g }.step(io.b1)?;
            io.b0 = row.is_some();
            if let Some(row) = row {
                io.rv = row;
            }
        }
        7 => {
            let g: *mut GscanState = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_G)) };
            io.b0 = gscan_plain_rs(g);
        }
        8 => {
            let cur: *const CSiftTblScanSeg = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            // SAFETY: the scan owns the page copy and the segment it read it from.
            let (copy, generation) = unsafe { (scan_copy(ctx), (*cur).generation) };
            let tid = CItemPointerData::new(io.u0, io.u1 as u16);
            if let Some(rec) = page_rec(copy, generation, tid.ip_posid)? {
                io.rv = rec_version(tid, &rec.head);
                io.b0 = true;
            }
        }
        9 => {
            // SAFETY: the scan holds its table and its snapshot.
            let snap = unsafe { &*scan_snapshot(ctx, io.b1, &raw const SnapshotSelfData) };
            io.b0 = unsafe { scan_table(ctx) }.sees(snap, unsafe { &*(&raw const io.rv) })?;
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
            let segs: *const CSiftTblScanSeg = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let idx = unsafe { sift_rs_f1_scan_find_vblock_seg(opt_slice(segs, nseg.max(0) as usize), nseg, io.u0) };
            if idx >= 0 {
                let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
                let map = unsafe { &mut *ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_MAP)).cast::<CSiftTblSeg>() };
                let m = seg_map_rs(map, unsafe { &*segs.add(idx as usize) });
                let copy: *mut c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_COPY)) };
                let ld = crate::table::f2::pg::load_vblock(rel, (m as *mut CSiftTblSeg).cast(), copy.cast(), io.u0, 1)?;
                io.b0 = ld.ok;
                io.a = ld.generation;
            } else {
                io.b0 = false;
                io.a = 0;
            }
        }
        14 => {
            // SAFETY: the scan holds its table and its snapshot, and owns the page copy.
            let (mut table, snap) = unsafe { (scan_table(ctx), &*scan_snapshot(ctx, false, ptr::null())) };
            let (pages, copy) = unsafe { (f1_pages(table.rel()), scan_copy(ctx)) };
            let tid = CItemPointerData::new(io.u0, io.u1 as u16);
            if let Some(rec) = page_rec(copy, io.a, tid.ip_posid)? {
                let rv = rec_version(tid, &rec.head);
                let hot_skip = io.b1 && table.log().hot_pred(rv.key)?.is_some();
                if !hot_skip && table.sees(snap, &rv)? {
                    io.p0 = rec_row(&pages, tid, &rec, io.a)?.tuple.cast();
                }
            }
        }
        15 => {
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            io.a = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
        }
        16 => {
            let mut table = unsafe { scan_table(ctx) };
            let rel = table.host();
            table.log().hot_offsets(rel, io.u0, None, &mut io.mask)?;
        }
        17 => io.b0 = unsafe { scan_table(ctx) }.log().hot_pred(io.a)?.is_some(),
        18 => {
            let del = unsafe { scan_table(ctx) }.deletion(io.a)?;
            (io.b0, io.b) = (del.hot, del.succ);
        }
        19 => {
            // SAFETY: the scan holds its table and its snapshot.
            let (mut table, snap) = unsafe { (scan_table(ctx), &*scan_snapshot(ctx, false, ptr::null())) };
            io.b = table.chain_skip(snap, io.a)?.0;
        }
        20 => {
            // SAFETY: as above.
            let (mut table, snap) = unsafe { (scan_table(ctx), &*scan_snapshot(ctx, false, ptr::null())) };
            let mut rv = CSiftTblRowVer::default();
            if fetch_row_rs(table.rel(), table.state(), key_tid(io.a), &mut rv)? {
                if table.sees(snap, &rv)? {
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
                gscan_block_rs(g, io.u0, mask, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), io.p0.cast())?
            } else {
                gscan_block_rs(g, io.u0, mask, io.p0.cast(), io.p1.cast(), io.p2.cast(), ptr::null_mut())?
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
                let mut rv = CSiftTblRowVer::default();
                if fetch_row_rs(rel, st, tid, &mut rv)? {
                    store_tuple_free_rs(io.p0.cast(), rv.tuple.cast())?;
                    io.b0 = true;
                }
            }
        }
        26 => {
            // SAFETY: the scan holds its table and its snapshot, and the caller its slot.
            let snap = unsafe { &*scan_snapshot(ctx, io.b1, &raw const SnapshotAnyData) };
            let (mut table, slot) = unsafe { (scan_table(ctx), &*io.p0.cast()) };
            (io.b0, _) = table.fetch_visible(key_tid(io.a), snap, slot, true, false)?;
        }
        27 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let chunk_cx = crate::table::f2::pg::chunk_context(ctx)?;
            let _prev_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast()) };
            let res: Result<u32, SiftError> = (|| {
                let nb = nvblocks_rs(rel)? as u32;
                let nxt = crate::table::f2::pg::sample_block(io.p0.cast(), nb, io.u0)?;
                Ok(if nxt >= nb { u32::MAX } else { nxt })
            })();
            drop(_prev_mcxt);
            io.u1 = res?;
        }
        28 => {
            let rowcxt: *mut sift_abi::HostMemCtx = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_ROWCXT)) };
            mcxt_reset(rowcxt)?;
        }
        29 => {
            io.u2 = crate::table::f2::pg::sample_tuple(io.p0.cast(), io.u0, io.u1 as u16)? as u32;
        }
        30 => slot_store_tuple_rs(io.p0.cast(), io.p1)?,
        31 => {
            let rel: *mut sift_abi::HostRel = unsafe { rd_at(ctx, scan_off::BASE_RS_RD) };
            let dir: *const c_void = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_DIR)) };
            let segs: *const CSiftTblScanSeg = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_SEG)) };
            let nseg: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_NSEG)) };
            let dst = unsafe { default_statistics_target };
            let an_p = crate::table::f2::pg::blocks(rel)? as u64;
            let an_m = an_p.min(300 * (dst as u64));
            let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
            let ndocs: u64 = unsafe { rd_at(dir, dir_off::META_NDOCS) };
            // SAFETY: the scan holds `nseg` segments.
            let segs = unsafe { opt_slice(segs, nseg.max(0) as usize) };
            let plan = analyze_plan(segs, next_vb, ndocs, dst);
            let (an_v, an_keep) = (plan.total, plan.keep);
            let ranges = pg_alloc_in(ptr::null_mut(), size_of_val(&plan.ranges[..]).max(1), false)?.cast::<[u64; 2]>();
            unsafe {
                sift_pg_base::guard::copy_opt(plan.ranges.as_ptr(), ranges, plan.ranges.len());
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_P), an_p);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_M), an_m);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_V), an_v);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_KEEP), an_keep);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_RANGES), ranges);
                wr_at(ctx, scan_off::scan(scan_off::SCAN_AN_NRANGES), plan.ranges.len() as c_int);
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
            sift_rs_f1_analyze_group_block(an_p, ndpages, an_m, an_v, cur, &mut cur, &mut end, &mut w);
            io.a = cur;
            io.b = end;
            io.f0 = w;
        }
        33 => {
            let ranges: *const u64 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_RANGES)) };
            let nranges: c_int = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_NRANGES)) };
            let an_keep: u32 = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_AN_KEEP)) };
            let mut vb = 0u32;
            if !unsafe {
                sift_rs_f1_analyze_group_vblock(
                    opt_slice(ranges, (nranges.max(0) as usize) * 2),
                    nranges,
                    io.a,
                    &mut vb,
                )
            } {
                return Err(raise_pg_err(
                    TABLE_ERR_INTERNAL,
                    &format!("sift_table: vblock {} of the column groups is out of range", io.a),
                    None,
                    None,
                ));
            }
            let keep = if an_keep > 1 {
                let mask = unsafe { ptr_at(ctx.cast(), scan_off::scan(scan_off::SCAN_AN_MASK)).cast::<u64>() };
                let words = (SIFT_TBL_MAX_OFF as usize).div_ceil(64);
                // SAFETY: the scan embeds a mask of one bit for each row of a page.
                analyze_thin_mask(vb, an_keep, SIFT_TBL_MAX_OFF, unsafe { opt_slice_mut(mask, words) });
                mask.cast_const()
            } else {
                ptr::null()
            };
            let snap_self = (&raw const SnapshotSelfData).cast_mut();
            let g = ensure_scan_gscan_rs(ctx, snap_self.cast())?;
            io.i0 = gscan_block_rs(g, vb, keep, io.p0.cast(), io.p1.cast(), io.p2.cast(), ptr::null_mut())?;
        }
        34 => {
            let mut table = unsafe { scan_table(ctx) };
            let cur: *const CSiftTblScanSeg = unsafe { rd_at(ctx, scan_off::scan(scan_off::SCAN_CUR)) };
            // SAFETY: the scan keeps its table open, and owns the page copy and the segment it read it from.
            let (pages, copy, generation) = unsafe { (f1_pages(table.rel()), scan_copy(ctx), (*cur).generation) };
            let tid = CItemPointerData::new(io.u0, io.u1 as u16);
            if let Some(rec) = page_rec(copy, generation, tid.ip_posid)? {
                io.b0 = true;
                // SAFETY: the snapshot is static.
                let snap_self = unsafe { &*(&raw const SnapshotSelfData).cast::<HostSnap>() };
                if table.sees(snap_self, &rec_version(tid, &rec.head))? {
                    io.p0 = rec_row(&pages, tid, &rec, generation)?.tuple.cast();
                }
            }
        }
        _ => {}
    }
    Ok(())
}
unsafe fn scan_relation(ctx: *mut c_void) -> (*mut sift_abi::HostRel, *mut sift_abi::HostTableState) {
    unsafe { (rd_at(ctx, scan_off::BASE_RS_RD), rd_at(ctx, scan_off::scan(scan_off::SCAN_ST))) }
}
/// # Safety
/// `ctx` is a scan, and nothing else uses its table while the value lives.
unsafe fn scan_table<'a>(ctx: *mut c_void) -> F1Table<'a> {
    // SAFETY: the scan holds its relation and its state.
    unsafe { F1Table::with_state(rd_at(ctx, scan_off::BASE_RS_RD), rd_at(ctx, scan_off::scan(scan_off::SCAN_ST))) }
}
unsafe fn scan_snapshot(ctx: *mut c_void, use_override: bool, snapshot: *const c_void) -> *mut sift_abi::HostSnap {
    if use_override {
        snapshot.cast::<sift_abi::HostSnap>().cast_mut()
    } else {
        unsafe { rd_at(ctx, scan_off::BASE_RS_SNAPSHOT) }
    }
}
