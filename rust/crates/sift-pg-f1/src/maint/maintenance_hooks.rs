pub(super) use crate::abi::bm::SIFT_COL_FORMAT_PRESENCE;
use crate::abi::bm::{SIFT_SCOPE_MAX, SIFT_SEG_IMMUTABLE};
pub(super) use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_META_FAILURES_MASK,
};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_index_close, sift_cpg_log_maint, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_now_ts,
    sift_cpg_rel_indrelid, sift_cpg_table_close, sift_cpg_table_open, sift_cpg_wt_finish,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::core::SiftColBatchC;
use crate::core::unit_read::{sift_cunit_parse, unit_chunk};
use crate::core::xstamp::{SiftXStampC, SiftXWaitC};
use crate::dml::tomb_dv::{sift_dv_or_bits, sift_dv_rows};
use crate::keycols::report::sift_rs_col_pagg_rewrite;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::maintenance_callbacks::seg_set_xstamp_entry;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{sift_r3_dir_segs, sift_r3_dir_segs_raw_ptr, sift_r3_sw_finish};
use crate::maint::SIFT_COL_UNIT_FLOOR;
use crate::maint::dv_net_orch::{sift_rs_dv_settle_free, sift_rs_dv_settle_new, sift_rs_net_split_extents};
use crate::maint::inspect_orch::ExtRowC;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
pub(super) use crate::seg::SIFT_SEG_NET;
use crate::seg::SiftColSegmentC;
use crate::seg::net_exports::{net_finish, net_pages};
use crate::seg::segment::Segment;
pub(super) use crate::store::eng::SIFT_SEG_XPENDING;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
use crate::table::col::api::SiftColSchema;
use crate::table::col::gorder::StringInfoDataC;
use crate::tomb::iter::TombWalk;
use crate::tomb::tomb::CSiftTomb;
use crate::track::track::{sift_rs_col_track_rearm, sift_rs_col_track_rearmable};
pub(super) use crate::track::{SIFT_TOMB_DELETE, SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
use crate::wbuf::stream::SiftCWbufStreamC;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::range::SiftBound;
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_core::sys::root::extent::SiftExtent;
use std::ffi::{CString, c_char, c_int, c_void};
pub(super) const B2_SEG_ROOTS: u16 = 0x0004;
pub(super) const SIFT_DV_REC_BYTES: usize = 8192;
pub(super) const B2_DIR_WIDE_MAX: usize = 32_768;
#[repr(C)]
pub(crate) struct DirMutArg {
    pub(crate) kind: u32,
    pub(crate) data: *mut u8,
}
impl DirMutArg {
    pub(super) unsafe fn apply(&mut self, index: *mut HostRel, eb: *mut SiftErrBuf) -> SiftStatus {
        unsafe { pg::raw::directory_change(index.cast(), (&raw mut *self).cast(), ptr::null_mut(), 0, 0, false, eb) }.0
    }
}
#[repr(C)]
pub(crate) struct NetStepC {
    pub(crate) entry: *const SiftSegEntry,
    pub(crate) net: *mut StringInfoDataC,
    pub(crate) written: u64,
}
#[repr(C)]
pub(crate) struct ExtRowsC {
    pub(crate) row: *mut ExtRowC,
    pub(crate) n: c_int,
    pub(crate) max: c_int,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct SpaceC {
    pub(crate) used: i64,
    pub(crate) reusable: i64,
    pub(crate) pending: i64,
    pub(crate) largest: i64,
    pub(crate) extents: c_int,
    pub(crate) tail_end: u64,
    pub(crate) tail_gen: u64,
    pub(crate) tail_what: *const c_char,
}
#[repr(C)]
#[derive(Debug)]
pub struct DvSettleC {
    pub(crate) index: *mut HostRel,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) segcx: *mut HostMemCtx,
    pub(crate) rs: *mut c_void,
    pub(crate) rec: *mut u8,
}
pub(super) struct DvWalkState<'a> {
    pub(crate) index: *mut HostRel,
    pub(crate) log: *mut sift_abi::HostF1Log,
    pub(crate) st: *mut DvSettleC,
    pub(crate) walk: TombWalk<'a>,
    /// The record that `dv_walk_next` returned last.
    pub(crate) cur: Vec<CSiftTomb>,
    pub(crate) hz: u32,
}
pub(crate) struct Adopt {
    pub(crate) n: c_int,
    pub(crate) gens: *mut u64,
    pub(crate) neu: *mut SiftSegEntry,
    pub(crate) lo: *mut [u8; 40],
}
pub(crate) struct StampChg {
    pub(crate) seg_gen: u64,
    pub(crate) stamp: SiftXStampC,
}
pub(crate) struct RefillArg {
    pub(crate) old: *const u64,
    pub(crate) nold: c_int,
    pub(crate) neu: *const SiftSegEntry,
    pub(crate) nneu: c_int,
    pub(crate) ents: *const u64,
    pub(crate) nents: c_int,
    pub(crate) mine: *const SiftScopeStampsC,
}
pub(crate) struct RootsG {
    pub(crate) gens: *mut u64,
    pub(crate) n: c_int,
}
pub(super) struct PromoteState {
    pub(crate) index: *mut HostRel,
    pub(crate) s: *const SiftSegEntry,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) track: bool,
    pub(crate) neu: [SiftSegEntry; 1 + SIFT_SCOPE_MAX],
    pub(crate) nneu: c_int,
    pub(crate) nb: c_int,
    pub(crate) records: u64,
    pub(crate) start: i64,
    pub(crate) rw: SiftCPaggSpecC,
    pub(crate) xw: SiftXWaitC,
    pub(crate) stamps: SiftScopeStampsC,
    pub(crate) st: *mut SiftCWbufStreamC,
    pub(crate) ba: *mut SiftColBatchC,
    pub(crate) wt: *mut c_void,
    pub(crate) fill: *mut c_void,
    pub(crate) sf: *mut c_void,
}
pub(crate) unsafe fn maint_adopt_switch_rs(dir: *mut c_void, arg: *mut Adopt) -> Result<(), SiftError> {
    unsafe {
        let a = &*arg;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs_raw_ptr(dir, &mut nsegs);
        let seg_slice = opt_slice(segs, nsegs.max(0) as usize);
        for &g in opt_slice(a.gens, a.n.max(0) as usize) {
            if !seg_slice.iter().any(|s| s.seg_gen == g) {
                return pg::run(|eb| pg::raw::report_invariant(g, eb));
            }
        }
        pg::run(|eb| {
            pg::raw::dir_part_replace(a.gens.cast(), i64::from(a.n), a.neu.cast(), i64::from(a.n), a.lo.cast(), eb)
        })
    }
}
pub(crate) unsafe fn maint_stamp_settled_rs(dir: *mut c_void, arg: *mut StampChg) {
    unsafe {
        let ch = &*arg;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs_raw_ptr(dir, &mut nsegs);
        for e in opt_slice_mut(segs, nsegs.max(0) as usize) {
            if e.seg_gen == ch.seg_gen && (e.flags & SIFT_SEG_XPENDING) != 0 {
                seg_set_xstamp_entry(e, ch.stamp);
            }
        }
    }
}
pub(crate) unsafe fn maint_refill_switch_rs(
    meta: *mut c_void,
    dir: *mut c_void,
    arg: *mut RefillArg,
) -> Result<(), SiftError> {
    unsafe {
        let rf = &*arg;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs_raw_ptr(dir, &mut nsegs);
        let old = opt_slice(rf.old, rf.nold.max(0) as usize);
        let segs_sl = opt_slice_mut(segs, nsegs.max(0) as usize);
        let mut n = 0usize;
        for i in 0..segs_sl.len() {
            let cur = segs_sl[i];
            if !old.contains(&cur.seg_gen) {
                segs_sl[n] = cur;
                n += 1;
            }
        }
        if n + (rf.nneu as usize) > B2_DIR_WIDE_MAX {
            let msg =
                CString::new(format!("the directory has no room for the {} scope segments this refill wrote", rf.nneu))
                    .unwrap_or_default();
            return pg::run(|eb| {
                pg::raw::report(
                    21,
                    0x0200_0054,
                    msg.as_ptr().cast(),
                    ptr::null_mut(),
                    c"Merge the segments first (sift.col_merge()).".as_ptr().cast_mut(),
                    eb,
                )
            });
        }
        crate::scope::floor_sample::sift_scope_floor_raise(meta, dir, rf.mine, rf.ents, rf.nents);
        sift_pg_base::guard::copy_opt(rf.neu, segs.add(n), rf.nneu.max(0) as usize);
        crate::store::types::CSiftF1DirHeader::set_nsegs(dir.cast(), (n + rf.nneu as usize) as u16);
        let mp = meta.cast::<crate::store::types::CSiftF1MetaPage>();
        let flags = &raw mut (*mp).flags;
        ptr::write_unaligned(flags, ptr::read_unaligned(flags) & !SIFT_META_FAILURES_MASK);
        Ok(())
    }
}
pub(crate) unsafe fn maint_set_roots_rs(dir: *mut c_void, arg: *mut RootsG) {
    unsafe {
        let g = &*arg;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs_raw_ptr(dir, &mut nsegs);
        let gens = opt_slice(g.gens, g.n.max(0) as usize);
        for e in opt_slice_mut(segs, nsegs.max(0) as usize) {
            if e.kind == SIFT_SEG_IMMUTABLE && gens.contains(&e.seg_gen) {
                e.flags |= B2_SEG_ROOTS;
            }
        }
    }
}
pub(crate) unsafe fn maint_use_partitions_rs(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot) {
    unsafe {
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let qc = pg::maintenance_settings(ptr::null_mut(), 1, 1);
        crate::maint::merge::orch::sift_rs_maint_use_partitions(
            opt_slice(segs, nsegs.max(0) as usize),
            qc.1,
            qc.4 as c_int,
            qc.0 as usize,
        );
    }
}
pub(crate) unsafe fn maint_floor_rows_rs(relation: &HostRel) -> Result<u32, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let floor = SIFT_COL_UNIT_FLOOR.load(core::sync::atomic::Ordering::Relaxed);
        let qc = crate::leaf::helpers::maintenance_index_info(relation);
        if floor == 0
            || !qc.8
            || qc.9
            || sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < c_int::from(SIFT_COL_FORMAT_PRESENCE)
        {
            return Ok(0);
        }
        let aim = pg::run(|eb| pg::raw::colk_aim_rows(index.cast(), eb))? as u32;
        let fl = floor as u32;
        Ok((if aim > 0 { aim.min(fl) } else { fl }).max(64))
    }
}
pub(crate) unsafe fn dv_settle_begin_rs(relation: &HostRel) -> Result<*mut DvSettleC, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cxt = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cur, c"sift deletion records".as_ptr(), false, out, eb)
        })?;
        let st_p = crate::common::pg_alloc_aligned(cxt, size_of::<DvSettleC>(), 8, true)?.cast::<DvSettleC>();
        let segcx = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cxt, c"sift deletion records segment".as_ptr(), false, out, eb)
        })?;
        let CpgDirRead { segs, nsegs, .. } = {
            let _old_mcxt = PgMcxtGuard::switch(cxt);
            cpg_dir_read(relation)?
        };
        let rs = sift_rs_dv_settle_new(
            relation,
            sift_pg_base::pg::context(cxt),
            sift_pg_base::pg::context(segcx),
            segs,
            nsegs,
        );
        let rec = crate::common::pg_alloc_aligned(cxt, SIFT_DV_REC_BYTES, 8, true)?;
        *st_p = DvSettleC { index, cxt, segcx, rs, rec };
        Ok(st_p)
    }
}
pub(crate) unsafe fn dv_settle_end_rs(st_p: *mut DvSettleC) -> Result<(), SiftError> {
    unsafe {
        let (rs, cxt) = ((*st_p).rs, (*st_p).cxt);
        host_result!(sift_rs_dv_settle_free(rs.cast()))?;
        host_mcxt_delete(cxt)
    }
}
pub(crate) unsafe fn col_net_write_rs(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
) -> Result<u64, SiftError> {
    unsafe {
        let (at, net_pages) = net_pages(Segment::from_raw(seg))?;
        let sr_npages = (&*seg).npages();
        let keep_pages = sr_npages - net_pages;
        net_finish(net, at)?;
        let er = &*entry;
        let sw = pg::sw_begin(wt.cast(), er.seg_gen)?.cast::<c_void>();
        let net_r = &*net;
        host_result!(crate::host::sift_rs_r3_sw_write(sw.cast(), net_r.data.cast(), net_r.len as usize))?;
        let (mut nadd, mut add) = (0, ptr::null_mut());
        host_result!(sift_r3_sw_finish(sw, &mut nadd, &mut add))?;
        let old_hdr = (&*seg).hdr;
        let old_hdr_r = &*old_hdr;
        let old_next = old_hdr_r.nextents as usize;
        const _: () = assert!(core::mem::offset_of!(sift_pg_col::host::types::SiftSegHeaderDataC, _flex_pad) == 132);
        let old_exts = (&raw const old_hdr_r._flex_pad).cast::<SiftExtent>();
        let list_p = crate::common::pg_alloc_aligned(
            ptr::null_mut(),
            (old_next + nadd as usize) * size_of::<SiftExtent>(),
            8,
            false,
        )?;
        let rel_p =
            crate::common::pg_alloc_aligned(ptr::null_mut(), (old_next + 1) * size_of::<SiftExtent>(), 8, false)?;
        let (mut nlist, mut nrel, mut blocks) = (0, 0, 0u64);
        let ok = sift_rs_net_split_extents(
            opt_slice(old_exts.cast(), old_next),
            keep_pages,
            add.cast(),
            nadd,
            list_p.cast(),
            &mut nlist,
            rel_p.cast(),
            &mut nrel,
            &mut blocks,
        );
        if !ok {
            *nextents = nlist;
            return Ok(0);
        }
        let mirror = crate::seg::verify::mirror_for(Segment::from_raw(seg), nlist as usize);
        let mir = if mirror.is_empty() { ptr::null() } else { mirror.as_ptr().cast() };
        let hdr_blk =
            pg::wt_write_seghdr(wt.cast(), old_hdr.cast(), list_p.cast(), nlist as u64, mir, mirror.len() as u64)?
                as u32;
        let mut fresh = *er;
        fresh.header_blk = hdr_blk;
        fresh.flags |= SIFT_SEG_NET;
        fresh.bytes =
            fresh.bytes.wrapping_add(blocks.wrapping_sub(u64::from(sr_npages - keep_pages)).wrapping_mul(8192));
        let rel_exts: *mut SiftExtent = rel_p.cast();
        opt_slice_mut(rel_exts, old_next + 1)[nrel as usize] = SiftExtent { start: er.header_blk, nblocks: 1 };
        nrel += 1;
        host_result!(sift_cpg_wt_finish(wt))?;
        let old_gen = er.seg_gen;
        pg::run(|eb| {
            pg::raw::wt_publish(
                (&raw const old_gen).cast(),
                (&raw mut fresh).cast(),
                wt.cast(),
                rel_p.cast(),
                i64::from(nrel),
                eb,
            )
        })?;
        Ok(blocks + 1)
    }
}
/// The lowest or highest key of a segment, none when it has no row.
pub(crate) unsafe fn segment_bound(seg: *mut SiftColSegmentC, hi: bool) -> Result<Option<SiftBound>, SiftError> {
    let mut bound = SiftBound::default();
    let found = pg::run(|eb| unsafe { pg::raw::colk_segment_bound(seg.cast(), hi, (&raw mut bound).cast(), eb) })?;
    Ok((found != 0).then_some(bound))
}
#[inline]
pub(crate) unsafe fn sift_cpg_mnt_dv_or_bits_cb(rec: *const c_void, mask: *mut u64) -> Result<(), SiftError> {
    if rec.is_null() || mask.is_null() {
        return Ok(());
    }
    // SAFETY: caller passes a live `CSiftDvRec` and writable `mask` covering `row_lo + span + 1` bits.
    unsafe {
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        let max_row = r.desc.row_lo.saturating_add(r.desc.span).saturating_add(1) as usize;
        sift_dv_or_bits(r, sift_pg_base::guard::opt_slice_mut(mask, max_row.div_ceil(64).max(1)))
    }
}
#[inline]
pub(crate) unsafe fn sift_cpg_mnt_dv_rows_cb(rec: *const c_void, rows: *mut u32) -> Result<(), SiftError> {
    if rec.is_null() || rows.is_null() {
        return Ok(());
    }
    // SAFETY: caller passes a live `CSiftDvRec` and writable `rows` buffer for `desc.count` entries.
    unsafe {
        let r = &*rec.cast::<crate::dml::tomb_dv::CSiftDvRec>();
        sift_dv_rows(r, sift_pg_base::guard::opt_slice_mut(rows, r.desc.count as usize))
    }
}
pub(crate) unsafe fn sift_cpg_mnt_net_write_cb(
    idx: &HostRel,
    e: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let idx = idx.as_ptr();
    unsafe {
        let mut step = NetStepC { entry: e, net, written: 0 };
        let start = sift_cpg_now_ts();
        let (st, rc) = pg::raw::run_step(idx.cast(), (&raw mut step).cast(), eb);
        if st != SiftStatus::Ok {
            return st;
        }
        if rc == 1 && step.written > 0 {
            return sift_cpg_log_maint(
                idx,
                c"wrote the net pre-aggregates of".as_ptr(),
                start,
                (&*e).ndocs as i64,
                (step.written * 8192) as i64,
                eb,
            );
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) fn sift_cpg_mnt_is_ov_cb(a: u64, b: u64) -> bool {
    a > 0 && a * 2 < b
}
#[inline]
pub(crate) unsafe fn sift_cpg_mnt_pagg_rewrite_cb(
    idx: &HostRel,
    in_segs: *const SiftSegEntry,
    nin: c_int,
    rw: *mut SiftCPaggSpecC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            sift_rs_col_pagg_rewrite(idx, crate::guard::opt_slice(in_segs, nin as usize), &mut *rw)
        })
    }
}
pub(crate) unsafe fn sift_cpg_mnt_leaves_unit_cb(
    rec: *const u8,
    len: u32,
    sc: *const SiftColSchema,
    ch: *mut i64,
    by: *mut i64,
    ok_out: *mut bool,
) {
    unsafe {
        let mut v = sift_pg_base::zero::FromZeros::new_zeroed();
        if !sift_cunit_parse(rec, len, sc, &mut v) {
            *ok_out = false;
            return;
        }
        let ncols = (&*sc).ncols();
        let (ch_sl, by_sl, clen_sl) =
            (opt_slice_mut(ch, ncols * 5), opt_slice_mut(by, ncols), opt_slice(v.chunk_len, ncols));
        for c_idx in 0..ncols {
            if let Ok(Some(cc)) = unit_chunk(&v, c_idx) {
                let slot = if cc.enc == crate::consts::SIFT_COLENC_ISTR { 4 } else { (cc.enc as usize).min(3) };
                ch_sl[c_idx * 5 + slot] += 1;
                by_sl[c_idx] += i64::from(clen_sl[c_idx]);
            }
        }
        *ok_out = true;
    }
}
struct CloseIndexGuard(*mut HostRel);
impl Drop for CloseIndexGuard {
    fn drop(&mut self) {
        unsafe { sift_cpg_index_close(self.0, ROW_EXCLUSIVE_LOCK) };
    }
}
struct CloseTableGuard(*mut HostRel);
impl Drop for CloseTableGuard {
    fn drop(&mut self) {
        unsafe { sift_cpg_table_close(self.0, 0) };
    }
}
pub(super) unsafe fn rebaseline_step_rs(
    indexoid: u32,
    cx: &HostMemCtx,
    name: *mut *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let heapoid = pg::run(|eb| pg::raw::index_get_relation(u64::from(indexoid), true, eb))? as u32;
        let mut rearmed = false;
        if heapoid != 0 && pg::recovery_in_progress() == 0 {
            if crate::col::track::hear::lock_briefly_impl(heapoid, SHARE_UPDATE_EXCLUSIVE_LOCK)? {
                let index =
                    pg::run(|eb| pg::raw::try_index_open(u64::from(indexoid), i64::from(ROW_EXCLUSIVE_LOCK), eb))?;
                if !index.is_null() {
                    let _idx_guard = CloseIndexGuard(index.cast());
                    let qc = pg::index_state(index);
                    let mut eb = SiftErrBuf::default();
                    let (_, dup) = pg::raw::memory_context_strdup(cx.as_ptr().cast(), qc.3, &mut eb);
                    *name = dup as *const c_char;
                    let ready = qc.1
                        && pg::index_ready(index) != 0
                        && pg::indisvalid(index) != 0
                        && sift_cpg_rel_indrelid(index.cast()) == heapoid;
                    if ready {
                        let start = sift_cpg_now_ts();
                        let heap =
                            host_out(ptr::null_mut(), |h, eb| sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, h, eb))?;
                        let _heap_guard = CloseTableGuard(heap);
                        let mut rable = false;
                        let _ = sift_rs_col_track_rearmable(
                            index.cast::<sift_abi::HostRel>().as_ref(),
                            heap.cast::<sift_abi::HostRel>().as_ref(),
                            &mut rable,
                        );
                        let mut done = false;
                        if rable {
                            let (_, lkc) = pg::raw::conditional_lock_relation_oid(
                                u64::from(heapoid),
                                i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                                &mut eb,
                            );
                            if lkc != 0 {
                                let _ = pg::raw::active_snapshot_set(false, &mut eb);
                                let _ = sift_rs_col_track_rearm(
                                    index.cast::<sift_abi::HostRel>().as_ref(),
                                    heap.cast::<sift_abi::HostRel>().as_ref(),
                                    &mut rearmed,
                                );
                                done = rearmed;
                                let _ = pg::raw::pop_active_snapshot(&mut eb).0;
                                if rearmed {
                                    let _ = sift_cpg_log_maint(
                                        index.cast(),
                                        c"column track triggers enabled again".as_ptr(),
                                        start,
                                        -1,
                                        -1,
                                        &mut eb,
                                    );
                                }
                            }
                        } else {
                            done = super::worker_dispatch::rebaseline_track(&*index.cast(), &*heap, start, &mut eb);
                        }
                        if done {
                            let _ = pg::raw::worker_ok(index, 3, start, &mut eb).0;
                        }
                    }
                }
            }
        }
        pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
        Ok(rearmed)
    }
}
pub(crate) struct WorkerStepArg {
    pub(crate) last: bool,
    pub(crate) worked: bool,
    pub(crate) res: c_int,
}
pub(crate) use super::maintenance_dispatch::run_worker_body_rs;
