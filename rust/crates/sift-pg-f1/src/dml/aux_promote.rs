use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_PAGE_DATA_OFFSET};
use crate::dml::c_prims::{
    col_off, dir_off, mcxt_create_default, mcxt_create_small, mcxt_delete, mcxt_reset, ptr_at,
    rd_at, rel_off, sift_key_from_tid, sift_key_to_tid, wr_at,
};
use crate::dml::common::sift_col_format_minor;
use crate::dml::core::{
    dir_pressure_rs, maint_lock_rs, read_wbuf_page_copy_rs, rec_tuple_rs, refresh_rs, wbuf_page_rs,
};
use crate::dml::core_orch::sift_tbl_page_rec;
use crate::dml::gcache::{
    CF1BulkPlan, sift_rs_f1_bulk_plan_final_vb, sift_rs_f1_bulk_plan_init,
    sift_rs_f1_bulk_plan_next,
};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblRec, CSiftTblSeg, SIFT_COL_FORMAT_KINDS, SIFT_COL_FORMAT_VERS,
    SIFT_DIR_POLICY_MAX, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE, SIFT_TBL_VBLOCKS_SB, tid_key,
};
use crate::dml::load_exec::{load_publish_c_rs, load_refused_c_rs};
use crate::dml::load_ring::CDirChange;
use crate::dml::maint_orch::CF1MaintOp;
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::promote_gscan::{CF1AuxIo, CF1DirSegMeta, CF1RecMeta, sift_rs_f1_plan_imm_segs};
use crate::dml::seg_layout::{
    CSealWriter, freeze_groups_rs, layout_of_rs, layout_policy_rs, merge_rs, schema_of_rs,
    seal_flush_rs,
};
use crate::host::sift_mem_budget_bytes;
use crate::seg_write::types::sift_colw_full;
use crate::store::space_relocation::sift_maint_switch_segments;
use crate::store::types::CSiftSegEntry;
use crate::table::f2::leaf::{Q_REL_OID, heap_freetuple, pfree, tbl_q};
use crate::tomb::entry::sift_lane_flag_sealed_pages;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BUFFER;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
#[inline]
fn tbl_col_format_rs(vers: bool) -> c_int {
    let minor = unsafe { sift_col_format_minor };
    if vers {
        minor.max(i32::from(SIFT_COL_FORMAT_VERS))
    } else {
        minor
    }
}
#[repr(C)]
struct CSwitchData {
    _pad0: [u8; 16],
    old: *const u64,
    nold: c_int,
    _pad1: u32,
    neu: *const CSiftSegEntry,
    _tail: [u8; 16],
}
#[repr(C)]
struct CBulkPub {
    segs: *const CSiftSegEntry,
    n: c_int,
    _pad: u32,
    next_vblock: u64,
}
unsafe extern "C" fn bulk_pub_cb(
    m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let p = &*arg.cast::<CBulkPub>();
        let mut n: c_int = rd_at(d, 4);
        let segs: *mut CSiftSegEntry = ptr_at(d.cast(), 8).cast();
        let pn = p.n.max(0) as usize;
        let segs_sl = opt_slice_mut(segs, (n as usize) + pn);
        let mut ndocs: u64 = rd_at(m, dir_off::META_NDOCS);
        for &e in opt_slice(p.segs, pn) {
            segs_sl[n as usize] = e;
            n += 1;
            ndocs += e.ndocs;
        }
        wr_at(d, 4, n);
        wr_at(m, dir_off::META_NDOCS, ndocs);
        let cur_vb: u64 = rd_at(m, dir_off::META_NEXT_VB);
        wr_at(m, dir_off::META_NEXT_VB, cur_vb.max(p.next_vblock));
    }
}
pub(crate) fn seg_page_rs(
    rel: *mut sift_abi::HostRel,
    seg: *mut CSiftTblSeg,
    idx: u32,
    copy_buf: *mut u8,
) -> Result<bool, SiftError> {
    let blk = wbuf_page_rs(rel, seg, idx)?;
    let gen_id = unsafe { (&*seg).gen_id };
    read_wbuf_page_copy_rs(rel, blk, gen_id, copy_buf)
}
pub(crate) fn scan_page_recs_rs(copy: *const u8, gen_id: u64, out: *mut CF1RecMeta) -> u32 {
    unsafe {
        let nr: u16 = rd_at(copy, SIFT_PAGE_DATA_OFFSET + 4);
        let out_sl = opt_slice_mut(out, usize::from(nr));
        let mut n = 0u32;
        for off in 1..=u32::from(nr) {
            let rec = sift_tbl_page_rec(copy, gen_id, off).cast::<CSiftTblRec>();
            if !rec.is_null() {
                let r = *rec;
                out_sl[n as usize] = CF1RecMeta {
                    off: off as u16,
                    flags: r.flags,
                    xmin: r.xmin,
                    cmin: r.cmin,
                };
                n += 1;
            }
        }
        n
    }
}
pub(crate) fn dir_seg_metas_vec(dir: *const c_void) -> Vec<CF1DirSegMeta> {
    unsafe {
        let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
        let segs: *const CSiftSegEntry = ptr_at(dir.cast(), dir_off::SEGS).cast();
        let mut v = Vec::with_capacity(nsegs);
        for e in opt_slice(segs, nsegs) {
            v.push(CF1DirSegMeta {
                gen_id: e.generation,
                flags: u32::from(e.flags),
                sb_lo: e.sb_lo,
                sb_hi: e.sb_hi,
                format: u32::from(e.format),
                kind: e.kind,
                _pad: [0; 7],
            });
        }
        v
    }
}
/* ---- Promote & Maint orchestration ---- */
pub(crate) struct PromoteStateRs {
    cx: *mut sift_abi::HostMemCtx,
    guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    rcx: *mut sift_abi::HostMemCtx,
    desc: *mut c_void,
    sw: CSealWriter,
    vals: Vec<usize>,
    isn: Vec<bool>,
}
pub(crate) struct PromoteHostCtxRs {
    pub rel: *mut sift_abi::HostRel,
    pub st: *mut sift_abi::HostTableState,
    pub dir: *mut c_void,
    pub seg: CSiftTblSeg,
    pub copy: [u8; BLCKSZ],
    pub host_state: Option<Box<PromoteStateRs>>,
}
fn deform_to_col_row(
    l: *const c_void,
    desc: *mut c_void,
    tup: *mut c_void,
    tid: CItemPointerData,
    vals: &mut [usize],
    isn: &mut [bool],
    row: &mut [u8; col_off::ROW_SIZE],
) -> Result<(), SiftError> {
    crate::table::f2::tuple::deform_heap(
        tup,
        desc.cast(),
        vals.as_mut_ptr().cast(),
        isn.as_mut_ptr().cast(),
    )?;
    crate::dml::datum_io::row_in_rs(
        l.cast(),
        desc.cast(),
        tid,
        vals.as_ptr(),
        isn.as_ptr(),
        row.as_mut_ptr().cast(),
    )
}
pub(crate) fn aux_io_impl(ctx: *mut c_void, op: c_int, io: &mut CF1AuxIo) -> Result<(), SiftError> {
    unsafe {
        let c = &mut *ctx.cast::<PromoteHostCtxRs>();
        let seg_idx = io.i0.max(0) as usize;
        match op {
            1 => {
                let segs: *const CSiftSegEntry = ptr_at(c.dir.cast(), dir_off::SEGS).cast();
                let e = &opt_slice(segs, seg_idx + 1)[seg_idx];
                c.seg = CSiftTblSeg {
                    gen_id: e.generation,
                    hdr: e.header_blk,
                    vbase: u64::from(e.sb_lo) * u64::from(SIFT_TBL_VBLOCKS_SB),
                    ..Default::default()
                };
                sift_lane_flag_sealed_pages(c.rel, e as *const CSiftSegEntry);
                let _ = wbuf_page_rs(c.rel, &mut c.seg, 0)?;
                io.u0 = c.seg.npages;
            }
            2 => {
                let is_data = seg_page_rs(c.rel, &mut c.seg, io.u0, c.copy.as_mut_ptr())?;
                io.b0 = is_data;
                if is_data {
                    io.u1 = (c.seg.vbase + u64::from(io.u0)) as u32;
                    io.u2 = scan_page_recs_rs(c.copy.as_ptr(), c.seg.gen_id, io.p0.cast());
                }
            }
            3 => {
                let l = layout_of_rs(c.rel, c.st)?;
                let cx = mcxt_create_default(ptr::null_mut())?;
                let guard = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let init_res: Result<Box<PromoteStateRs>, SiftError> = (|| {
                    let rcx = mcxt_create_small(cx, c"sift_table promote row")?;
                    let desc = crate::table::f2::leaf_fast::relation_desc(c.rel.cast());
                    let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
                    let pol = layout_policy_rs(c.rel, l.cast())?;
                    let schema = (&*l).schema;
                    let batch = crate::table::f2::pg::batch_create(cx.cast(), schema.cast())?;
                    let sw = CSealWriter {
                        rel: c.rel,
                        l: l,
                        policy: pol,
                        cxt: cx,
                        batch: batch.cast(),
                        wt: ptr::null_mut(),
                        w: ptr::null_mut(),
                        expect: u64::from(io.u0) * (BLCKSZ as u64),
                        format: tbl_col_format_rs(io.b0),
                        _pad: 0,
                        budget: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2),
                    };
                    Ok(Box::new(PromoteStateRs {
                        cx,
                        guard: Some(guard),
                        rcx,
                        desc,
                        sw,
                        vals: vec![0usize; natts.max(1)],
                        isn: vec![false; natts.max(1)],
                    }))
                })();
                match init_res {
                    Ok(ps) => c.host_state = Some(ps),
                    Err(e) => {
                        let _ = mcxt_delete(cx);
                        return Err(e);
                    }
                }
            }
            4 => {
                let ps = c
                    .host_state
                    .as_mut()
                    .ok_or_else(|| SiftError::invariant("promote state missing"))?;
                let off = (io.u1 >> 16) as u16;
                let rec = sift_tbl_page_rec(c.copy.as_ptr(), c.seg.gen_id, u32::from(off))
                    .cast::<CSiftTblRec>();
                let step: Result<(), SiftError> = (|| {
                    let _rcx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ps.rcx);
                    let tid = CItemPointerData::new(io.u0, off);
                    let key = sift_key_from_tid(&tid);
                    let tup = rec_tuple_rs(ps.sw.rel, rec, c.seg.gen_id, key)?;
                    let mut row = [0u8; col_off::ROW_SIZE];
                    deform_to_col_row(
                        ps.sw.l.cast(),
                        ps.desc,
                        tup,
                        tid,
                        &mut ps.vals,
                        &mut ps.isn,
                        &mut row,
                    )?;
                    if io.b1 {
                        seal_flush_rs(&mut ps.sw)?;
                        let _ = crate::dml::stor_direct::cbatch_reset(
                            ps.sw.batch.cast(),
                            io.p0 as usize as u64,
                        )?;
                    }
                    let xmin = if io.b0 { 0u64 } else { u64::from(io.u2) };
                    crate::table::f2::pg::batch_version(
                        ps.sw.batch.cast(),
                        row.as_mut_ptr().cast(),
                        xmin as u32,
                        io.u3,
                    )?;
                    heap_freetuple(tup.cast());
                    Ok(())
                })();
                let _ = mcxt_reset(ps.rcx);
                step?;
            }
            5 => {
                if let Some(mut ps) = c.host_state.take() {
                    let finish_res: Result<(), SiftError> = (|| {
                        let segs: *const CSiftSegEntry = ptr_at(c.dir.cast(), dir_off::SEGS).cast();
                        let e = &opt_slice(segs, seg_idx + 1)[seg_idx];
                        let mut neu = CSiftSegEntry::default();
                        let mut sd = CSwitchData {
                            _pad0: [0; 16],
                            old: &e.generation,
                            nold: 1,
                            _pad1: 0,
                            neu: ptr::null(),
                            _tail: [0; 16],
                        };
                        seal_flush_rs(&mut ps.sw)?;
                        if !ps.sw.w.is_null() {
                            let _ = crate::dml::stor_direct::colw_finish(
                                ps.sw.w.cast(),
                                (&raw mut neu).cast(),
                            )?;
                            crate::table::f2::pg::write_finish(ps.sw.wt.cast())?;
                            sd.neu = &neu;
                        }
                        let ext_a = crate::table::f2::pg::lane_extents(
                            c.rel,
                            (e as *const CSiftSegEntry)
                                .cast::<sift_abi::handles::SiftSegEntry>()
                                .cast_mut(),
                        )?;
                        let (ext, next) = (ext_a.extents, ext_a.count);
                        let fresh: bool = rd_at(c.st, rel_off::FRESH);
                        let mut ch =
                            CDirChange::new(sift_maint_switch_segments, (&raw mut sd).cast(), 1);
                        ch.release = ext.cast_const().cast();
                        ch.nrelease = next;
                        ch.extra = INVALID_BUFFER;
                        ch.immediate = fresh;
                        crate::table::f2::pg::dir_update(c.rel, (&raw mut ch).cast())?;
                        Ok(())
                    })();
                    ps.guard = None;
                    let _ = mcxt_delete(ps.cx);
                    finish_res?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
pub(crate) fn maint_op_impl(op: c_int, io: &mut CF1MaintOp) -> Result<(), SiftError> {
    unsafe {
        match op {
            1 => {
                let (rel, st) = (io.p0, io.p1);
                let st_dir: *mut c_void = rd_at(st, rel_off::DIR);
                let dir = crate::table::f2::pg::dir_copy(st_dir.cast())?;
                let metas = dir_seg_metas_vec(dir.cast_const().cast());
                let nsegs = metas.len() as c_int;
                let metas_box = Box::into_raw(metas.into_boxed_slice()).cast::<CF1DirSegMeta>();
                let pctx = Box::into_raw(Box::new(PromoteHostCtxRs {
                    rel: rel.cast(),
                    st: st.cast(),
                    dir: dir.cast(),
                    seg: CSiftTblSeg::default(),
                    copy: [0u8; BLCKSZ],
                    host_state: None,
                }));
                io.p0 = pctx.cast();
                io.p1 = metas_box.cast();
                io.i0 = nsegs;
                io.b0 = dir_pressure_rs(st.cast());
            }
            2 => {
                let pctx = io.p2.cast::<PromoteHostCtxRs>();
                io.p2 = ptr::null_mut();
                let metas_ptr =
                    core::ptr::with_exposed_provenance_mut::<CF1DirSegMeta>(io.u64_0 as usize);
                io.u64_0 = 0;
                if let Some(pctx_r) = pctx.as_ref() {
                    let dir = pctx_r.dir;
                    let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                    if !metas_ptr.is_null() {
                        let slice_ptr = core::ptr::slice_from_raw_parts_mut(metas_ptr, nsegs);
                        sift_pg_base::guard::drop_raw_box(slice_ptr);
                    }
                    sift_pg_base::guard::drop_raw_box(pctx);
                    pfree(dir.cast());
                }
                if io.i0 > 0 {
                    refresh_rs(io.p0.cast(), io.p1.cast())?;
                }
            }
            3 => {
                io.b1 = maint_lock_rs(io.p0.cast(), io.p1.cast(), io.b0, io.u32_0)?;
            }
            4 => {
                crate::table::f2::pg::sift_table_pg_maint_unlock(io.p0.cast());
            }
            5 => {
                let _ = freeze_groups_rs(io.p0.cast(), io.p1.cast(), io.u32_0)?;
                for _ in 0..io.i0 {
                    if !dir_pressure_rs(io.p1.cast())
                        || merge_rs(io.p0.cast(), io.p1.cast(), io.u32_0)? == 0
                    {
                        break;
                    }
                    crate::table::f2::leaf_fast::check_interrupts()?;
                }
            }
            6 => {
                io.b0 = load_refused_c_rs(io.p0.cast());
            }
            7 => {
                load_publish_c_rs(io.p0)?;
            }
            _ => {}
        }
        Ok(())
    }
}
/* ---- Bulk rewrite writer ---- */
pub(crate) struct F1BulkWriter {
    pub sw: CSealWriter,
    pub st: *mut sift_abi::HostTableState,
    pub desc: *mut c_void,
    pub rowcx: *mut sift_abi::HostMemCtx,
    pub vals: Vec<usize>,
    pub isn: Vec<bool>,
    pub plan: CF1BulkPlan,
    pub segs: Vec<CSiftSegEntry>,
}
pub(crate) fn bulk_begin_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<Box<F1BulkWriter>, SiftError> {
    unsafe {
        let l = layout_of_rs(rel, st)?;
        refresh_rs(rel, st)?;
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
        let mut plan = CF1BulkPlan::default();
        sift_rs_f1_bulk_plan_init(&mut plan, next_vb);
        let cx = mcxt_create_default(ptr::null_mut())?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let init_res: Result<Box<F1BulkWriter>, SiftError> = (|| {
            let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
            let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
            let pol = layout_policy_rs(rel, l.cast())?;
            let schema = (&*l).schema;
            let batch = crate::table::f2::pg::batch_create(cx.cast(), schema.cast())?;
            crate::dml::stor_direct::cbatch_reset(batch.cast(), u64::from(plan.cur_sb))?;
            let rowcx = mcxt_create_small(cx, c"sift_table rewrite row")?;
            let sw = CSealWriter {
                rel,
                l: l,
                policy: pol,
                cxt: cx,
                batch: batch.cast(),
                wt: ptr::null_mut(),
                w: ptr::null_mut(),
                expect: 0,
                format: tbl_col_format_rs(false),
                _pad: 0,
                budget: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2),
            };
            Ok(Box::new(F1BulkWriter {
                sw,
                st,
                desc,
                rowcx,
                vals: vec![0usize; natts.max(1)],
                isn: vec![false; natts.max(1)],
                plan,
                segs: Vec::new(),
            }))
        })();
        drop(_old_mcxt);
        if init_res.is_err() {
            let _ = mcxt_delete(cx);
        }
        init_res
    }
}
fn bulk_end_seg_rs(b: &mut F1BulkWriter) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.sw.cxt);
        let mut seg = CSiftSegEntry::default();
        let res: Result<(), SiftError> = (|| {
            crate::dml::stor_direct::colw_finish(b.sw.w.cast(), (&raw mut seg).cast())?;
            crate::table::f2::pg::write_finish(b.sw.wt.cast())?;
            b.sw.w = ptr::null_mut();
            Ok(())
        })();
        drop(_old_mcxt);
        res?;
        b.segs.push(seg);
        Ok(())
    }
}
fn bulk_flush_rs(b: &mut F1BulkWriter) -> Result<(), SiftError> {
    seal_flush_rs(&mut b.sw)?;
    if !b.sw.w.is_null() && (b.segs.len() as c_int) < SIFT_DIR_POLICY_MAX - 8 {
        if unsafe { sift_colw_full(b.sw.w.cast()) } {
            bulk_end_seg_rs(b)?;
        }
    }
    Ok(())
}
pub(crate) fn bulk_tuple_rs(b: &mut F1BulkWriter, tup: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let (mut vb, mut off, mut sb) = (0u32, 0u16, 0u32);
        let switched = sift_rs_f1_bulk_plan_next(&mut b.plan, &mut vb, &mut off, &mut sb);
        if switched {
            bulk_flush_rs(b)?;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.rowcx);
        let res: Result<(), SiftError> = (|| {
            let tid = CItemPointerData::new(vb, off);
            let mut row = [0u8; col_off::ROW_SIZE];
            deform_to_col_row(
                b.sw.l.cast(),
                b.desc,
                tup,
                tid,
                &mut b.vals,
                &mut b.isn,
                &mut row,
            )?;
            if switched {
                crate::dml::stor_direct::cbatch_reset(b.sw.batch.cast(), u64::from(sb))?;
            }
            crate::table::f2::pg::batch_add(b.sw.batch.cast(), row.as_mut_ptr().cast())?;
            Ok(())
        })();
        drop(_old_mcxt);
        let _ = mcxt_reset(b.rowcx);
        res
    }
}
pub(crate) fn bulk_copy_rs(
    b: &mut F1BulkWriter,
    old_rel: *mut c_void,
    ost: *mut sift_abi::HostTableState,
    mut keep: impl FnMut(&CSiftTblRowVer) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        refresh_rs(old_rel.cast(), ost)?;
        let odir: *const c_void = rd_at(ost, rel_off::DIR);
        let metas = dir_seg_metas_vec(odir);
        let target_schema: *const c_void = rd_at(b.sw.l, 0);
        let target_hash: u64 = rd_at(target_schema, col_off::SCHEMA_HASH);
        let target_kinds: bool = rd_at(target_schema, col_off::SCHEMA_KINDS);
        let dir_segs: *const CSiftSegEntry = ptr_at(odir.cast(), dir_off::SEGS).cast();
        for (i, m) in metas.iter().enumerate() {
            if m.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg_schema = schema_of_rs(old_rel.cast(), ost, odir, i)?;
            if rd_at::<u64>(seg_schema, col_off::SCHEMA_HASH) != target_hash {
                return Ok(false);
            }
            if !target_kinds || m.format >= SIFT_COL_FORMAT_KINDS as u32 {
                continue;
            }
            let e = dir_segs.add(i);
            let s = crate::dml::stor_direct::cseg_open(old_rel.cast(), e.cast(), b.sw.cxt)?;
            let ex = crate::dml::stor_direct::cseg_kinds_exact(s)? != 0;
            let _ = crate::dml::stor_direct::cseg_close(s);
            if !ex {
                return Ok(false);
            }
        }
        let mut idxs = vec![0i32; metas.len().max(1)];
        let n = sift_rs_f1_plan_imm_segs(
            opt_slice(metas.as_ptr(), (metas.len() as c_int).max(0) as usize),
            metas.len() as c_int,
            true,
            opt_slice_mut(idxs.as_mut_ptr(), (metas.len() as c_int).max(0) as usize),
        ) as usize;
        for &seg_i in &idxs[..n] {
            let cx = mcxt_create_default(ptr::null_mut())?;
            let _prev_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut cseg = ptr::null_mut();
            let step_res: Result<(), SiftError> = (|| {
                let e = dir_segs.add(seg_i as usize);
                cseg = crate::dml::stor_direct::cseg_open(old_rel.cast(), e.cast(), cx)?;
                let sc: *mut c_void = rd_at(cseg, col_off::SEG_SCHEMA);
                let batch = crate::table::f2::pg::batch_create(cx.cast(), sc.cast())?;
                let nsb: u32 = rd_at(cseg, col_off::SEG_NSB);
                for u in 0..nsb {
                    crate::dml::stor_direct::cseg_decode_unit(cseg, batch.cast(), u64::from(u))?;
                    let nrows: u32 = rd_at(batch, col_off::BATCH_NROWS);
                    let hasver: bool = rd_at(batch, col_off::BATCH_HASVER);
                    let keys_p: *const u64 = rd_at(batch, col_off::BATCH_KEYS);
                    let xm_p: *const u32 = rd_at(batch, col_off::BATCH_XMIN);
                    let cm_p: *const u32 = rd_at(batch, col_off::BATCH_CMIN);
                    let keys_sl = opt_slice(keys_p, nrows as usize);
                    let xm_sl = opt_slice(xm_p, nrows as usize);
                    let cm_sl = opt_slice(cm_p, nrows as usize);
                    for (r, &key) in keys_sl.iter().enumerate() {
                        let rv = CSiftTblRowVer {
                            key,
                            wbuf: false,
                            _pad0: [0; 3],
                            xmin: if hasver { xm_sl[r] } else { 0 },
                            cmin: if hasver { cm_sl[r] } else { 0 },
                            flags: 0,
                            _pad1: [0; 2],
                            token: 0,
                            _pad2: 0,
                            tuple: ptr::null_mut(),
                        };
                        if !keep(&rv)? {
                            continue;
                        }
                        let (mut vb, mut off, mut sb) = (0u32, 0u16, 0u32);
                        let switched =
                            sift_rs_f1_bulk_plan_next(&mut b.plan, &mut vb, &mut off, &mut sb);
                        if switched {
                            bulk_flush_rs(b)?;
                        }
                        let mut row = [0u8; col_off::ROW_SIZE];
                        crate::dml::stor_direct::cbatch_row(
                            batch.cast(),
                            row.as_mut_ptr().cast(),
                            r as u64,
                        )?;
                        let tid = CItemPointerData::new(vb, off);
                        wr_at(row.as_mut_ptr(), col_off::ROW_TID, tid);
                        if switched {
                            crate::dml::stor_direct::cbatch_reset(
                                b.sw.batch.cast(),
                                u64::from(sb),
                            )?;
                        }
                        crate::table::f2::pg::batch_add(
                            b.sw.batch.cast(),
                            row.as_mut_ptr().cast(),
                        )?;
                    }
                    crate::table::f2::leaf_fast::check_interrupts()?;
                }
                Ok(())
            })();
            if !cseg.is_null() {
                let _ = crate::dml::stor_direct::cseg_close(cseg);
            }
            drop(_prev_mcxt);
            let _ = mcxt_delete(cx);
            step_res?;
        }
        let nwbuf = rd_at::<c_int>(ost, rel_off::NWBUF).max(0) as usize;
        let wbuf: *mut CSiftTblSeg = rd_at(ost, rel_off::WBUF);
        let relid = tbl_q(Q_REL_OID, old_rel, ptr::null(), 0) as u32;
        let mut copy = [0u8; BLCKSZ];
        for seg in opt_slice_mut(wbuf, nwbuf) {
            seg.npages = 0;
            let _ = wbuf_page_rs(old_rel.cast(), seg, 0)?;
            let (npages, vbase, gen_id) = (seg.npages, seg.vbase, seg.gen_id);
            for p in 0..npages {
                if !seg_page_rs(old_rel.cast(), seg, p, copy.as_mut_ptr())? {
                    continue;
                }
                let mut recs = [CF1RecMeta::default(); 292];
                let cnt = scan_page_recs_rs(copy.as_ptr(), gen_id, recs.as_mut_ptr()) as usize;
                for rm in &recs[..cnt] {
                    let tid = CItemPointerData::new((vbase + u64::from(p)) as u32, rm.off);
                    let rv = CSiftTblRowVer {
                        key: tid_key(tid),
                        wbuf: true,
                        _pad0: [0; 3],
                        xmin: rm.xmin,
                        cmin: rm.cmin,
                        flags: rm.flags,
                        _pad1: [0; 2],
                        token: 0,
                        _pad2: 0,
                        tuple: ptr::null_mut(),
                    };
                    if !keep(&rv)? {
                        continue;
                    }
                    let rec = sift_tbl_page_rec(copy.as_ptr(), gen_id, u32::from(rm.off))
                        .cast::<CSiftTblRec>();
                    let tup = rec_tuple_rs(old_rel.cast(), rec, gen_id, rv.key)?;
                    let mut t_self = CItemPointerData::default();
                    sift_key_to_tid(rv.key, &mut t_self);
                    wr_at(tup, crate::dml::c_prims::scan_off::HTUP_SELF, t_self);
                    wr_at(tup, crate::dml::c_prims::scan_off::HTUP_TABLE_OID, relid);
                    let r = bulk_tuple_rs(b, tup);
                    heap_freetuple(tup.cast());
                    r?;
                }
                crate::table::f2::leaf_fast::check_interrupts()?;
            }
        }
        Ok(true)
    }
}
pub(crate) fn bulk_finish_rs(mut b: Box<F1BulkWriter>) -> Result<(), SiftError> {
    bulk_flush_rs(&mut b)?;
    if !b.sw.w.is_null() {
        bulk_end_seg_rs(&mut b)?;
    }
    let final_vb = sift_rs_f1_bulk_plan_final_vb(&b.plan);
    if !b.segs.is_empty() {
        let mut pub_arg = CBulkPub {
            segs: b.segs.as_ptr(),
            n: b.segs.len() as c_int,
            _pad: 0,
            next_vblock: final_vb,
        };
        let mut ch = CDirChange::new(bulk_pub_cb, (&raw mut pub_arg).cast(), pub_arg.n);
        ch.extra = INVALID_BUFFER;
        crate::table::f2::pg::dir_update(b.sw.rel.cast(), (&raw mut ch).cast())?;
    }
    refresh_rs(b.sw.rel, b.st)?;
    let _ = mcxt_delete(b.sw.cxt);
    Ok(())
}
pub(crate) fn scan_wbuf_page_rows(
    rel: *mut sift_abi::HostRel,
    l: *const crate::dml::leaf::CSiftTblLayout,
    copy: &[u8; BLCKSZ],
    rcx: *mut sift_abi::HostMemCtx,
    gen_id: u64,
    vb: u32,
    mut on_row: impl FnMut(*mut c_void) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
        let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
        let mut vals = vec![0usize; natts.max(1)];
        let mut isn = vec![false; natts.max(1)];
        let nr: u16 = rd_at(copy.as_ptr(), SIFT_PAGE_DATA_OFFSET + 4);
        for off in 1..=u32::from(nr) {
            let rec = sift_tbl_page_rec(copy.as_ptr(), gen_id, off).cast::<CSiftTblRec>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rcx);
            let step: Result<(), SiftError> = (|| {
                if let Some(rec_r) = rec.as_ref()
                    && (rec_r.flags & 1) == 0
                {
                    let tid = CItemPointerData::new(vb, off as u16);
                    let key = sift_key_from_tid(&tid);
                    let tup = rec_tuple_rs(rel, rec, gen_id, key)?;
                    let mut row = [0u8; col_off::ROW_SIZE];
                    deform_to_col_row(l.cast(), desc, tup, tid, &mut vals, &mut isn, &mut row)?;
                    let r = on_row(row.as_mut_ptr().cast());
                    heap_freetuple(tup.cast());
                    r?;
                }
                Ok(())
            })();
            drop(_old_mcxt);
            let _ = mcxt_reset(rcx);
            step?;
        }
        Ok(())
    }
}
pub(crate) fn wbuf_batch_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    segs: *mut CSiftTblSeg,
    nseg: c_int,
    sb: u32,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let l = layout_of_rs(rel, st)?;
        let schema = (&*l).schema;
        let batch = crate::table::f2::pg::batch_create(mcxt.cast(), schema.cast())?;
        crate::dml::stor_direct::cbatch_reset(batch.cast(), u64::from(sb))?;
        let rcx = mcxt_create_small(ptr::null_mut(), c"sift_table batch row")?;
        let mut copy = [0u8; BLCKSZ];
        let res: Result<(), SiftError> = (|| {
            for seg in opt_slice_mut(segs, nseg.max(0) as usize) {
                let (npages, vbase, gen_id) = (seg.npages, seg.vbase, seg.gen_id);
                for p in 0..npages {
                    if (vbase + u64::from(p)) / u64::from(SIFT_SB_PAGES) == u64::from(sb)
                        && seg_page_rs(rel, seg, p, copy.as_mut_ptr())?
                    {
                        scan_wbuf_page_rows(
                            rel,
                            l,
                            &copy,
                            rcx,
                            gen_id,
                            (vbase + u64::from(p)) as u32,
                            |row| {
                                crate::table::f2::pg::batch_add(batch, row.cast())?;
                                Ok(())
                            },
                        )?;
                    }
                }
            }
            Ok(())
        })();
        let _ = mcxt_delete(rcx);
        res?;
        Ok(batch.cast())
    }
}
