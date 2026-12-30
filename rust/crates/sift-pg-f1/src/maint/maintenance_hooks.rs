pub(super) use crate::abi::bm::SIFT_COL_FORMAT_PRESENCE;
use crate::abi::bm::{SIFT_SCOPE_MAX, SIFT_SEG_IMMUTABLE};
pub(super) use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
    SIFT_META_FAILURES_MASK,
};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_index_close, sift_cpg_log_maint, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_now_ts, sift_cpg_rel_indrelid, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_wt_finish, sift_host_pg_mcxt_delete,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::core::SiftColBatchC;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk};
use crate::core::xstamp::{SiftXStampC, SiftXWaitC};
use crate::dml::tomb_dv::{sift_dv_or_bits, sift_dv_rows};
use crate::keycols::report::sift_rs_col_pagg_rewrite;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read, cpg_out};
use crate::leaf::maintenance_callbacks::seg_set_xstamp_entry;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_dir_segs_raw_ptr, sift_r3_sw_begin, sift_r3_sw_finish,
    sift_r3_wt_write_seghdr,
};
use crate::maint::SIFT_COL_UNIT_FLOOR;
use crate::maint::dv_net_orch::{
    sift_rs_dv_settle_free, sift_rs_dv_settle_new, sift_rs_net_split_extents,
};
use crate::maint::inspect_orch::ExtRowC;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
pub(super) use crate::seg::SIFT_SEG_NET;
use crate::seg::SiftColSegmentC;
use crate::seg::net_exports::{sift_rs_cseg_net_finish, sift_rs_cseg_net_pages};
pub(super) use crate::store::eng::SIFT_SEG_XPENDING;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
use crate::table::col::api::SiftColSchema;
use crate::table::col::gorder::StringInfoDataC;
use crate::track::SiftTombC;
use crate::track::track::{sift_rs_col_track_rearm, sift_rs_col_track_rearmable};
pub(super) use crate::track::{SIFT_TOMB_DELETE, SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
use crate::wbuf::stream::SiftCWbufStreamC;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::root::extent::SiftExtent;
use std::ffi::{CString, c_char, c_int, c_void};
pub(super) const B2_SEG_ROOTS: u16 = 0x0004;
pub(super) const B2_TOMB_CAP: usize = 254;
pub(super) const SIFT_DV_REC_BYTES: usize = 8192;
pub(super) const SIFT_TOMB_WALK_BYTES: usize = 256;
pub(super) const B2_DIR_WIDE_MAX: usize = 32_768;
#[repr(C)]
pub(crate) struct DirMutArg {
    pub(crate) kind: u32,
    pub(crate) data: *mut u8,
}
impl DirMutArg {
    pub(super) unsafe fn apply(&mut self, index: *mut HostRel, eb: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            pg::raw::directory_change(
                index.cast(),
                (&raw mut *self).cast(),
                core::ptr::null_mut(),
                0,
                0,
                false,
                eb,
            )
        }
        .0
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
pub(super) struct DvWalkState {
    pub(crate) index: *mut HostRel,
    pub(crate) log: *mut sift_abi::HostF1Log,
    pub(crate) st: *mut DvSettleC,
    pub(crate) walk: [u64; SIFT_TOMB_WALK_BYTES / 8],
    pub(crate) buf: [SiftTombC; B2_TOMB_CAP],
    pub(crate) cur: *mut SiftTombC,
    pub(crate) cur_n: u32,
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
pub(crate) unsafe fn maint_adopt_switch_rs(
    dir: *mut c_void,
    arg: *mut Adopt,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let a = unsafe { &*arg.cast::<Adopt>() };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for &g in unsafe { sift_pg_base::guard::opt_slice(a.gens, a.n.max(0) as usize) } {
        let mut found = false;
        for i in 0..(nsegs as usize) {
            if unsafe { (*segs.add(i)).seg_gen } == g {
                found = true;
                break;
            }
        }
        if !found {
            return unsafe { pg::raw::report_invariant(g, eb).0 };
        }
    }
    unsafe {
        pg::raw::dir_part_replace(
            a.gens.cast(),
            i64::from(a.n),
            a.neu.cast(),
            i64::from(a.n),
            a.lo.cast(),
            eb,
        )
    }
    .0
}
pub(crate) unsafe fn maint_stamp_settled_rs(dir: *mut c_void, arg: *mut StampChg) -> SiftStatus {
    let ch = unsafe { &*arg.cast::<StampChg>() };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for i in 0..(nsegs as usize) {
        let e = unsafe { &mut *segs.add(i) };
        if e.seg_gen == ch.seg_gen && (e.flags & SIFT_SEG_XPENDING) != 0 {
            seg_set_xstamp_entry(e, ch.stamp);
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn maint_refill_switch_rs(
    meta: *mut c_void,
    dir: *mut c_void,
    arg: *mut RefillArg,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let rf = unsafe { &*arg.cast::<RefillArg>() };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    let mut n = 0usize;
    for i in 0..(nsegs as usize) {
        let cur = unsafe { *segs.add(i) };
        let mut drop_it = false;
        for k in 0..(rf.nold as usize) {
            if unsafe { *rf.old.add(k) } == cur.seg_gen {
                drop_it = true;
                break;
            }
        }
        if !drop_it {
            unsafe { *segs.add(n) = cur };
            n += 1;
        }
    }
    if n + (rf.nneu as usize) > B2_DIR_WIDE_MAX {
        let msg = CString::new(format!(
            "the directory has no room for the {} scope segments this refill wrote",
            rf.nneu
        ))
        .unwrap_or_default();
        return unsafe {
            pg::raw::report(
                21,
                0x0200_0054,
                msg.as_ptr().cast_mut().cast(),
                core::ptr::null_mut(),
                c"Merge the segments first (sift.col_merge())."
                    .as_ptr()
                    .cast_mut()
                    .cast(),
                eb,
            )
            .0
        };
    }
    unsafe {
        crate::scope::floor_sample::sift_scope_floor_raise(meta, dir, rf.mine, rf.ents, rf.nents);
        sift_pg_base::guard::copy_opt(rf.neu, segs.add(n), rf.nneu.max(0) as usize);
        crate::store::types::CSiftF1DirHeader::set_nsegs(dir.cast(), (n + rf.nneu as usize) as u16);
        let mp = meta.cast::<crate::store::types::CSiftF1MetaPage>();
        let flags = &raw mut (*mp).flags;
        ptr::write_unaligned(flags, ptr::read_unaligned(flags) & !SIFT_META_FAILURES_MASK);
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn maint_set_roots_rs(dir: *mut c_void, arg: *mut RootsG) -> SiftStatus {
    let g = unsafe { &*arg.cast::<RootsG>() };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for i in 0..(nsegs as usize) {
        let e = unsafe { &mut *segs.add(i) };
        if e.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        for k in 0..(g.n as usize) {
            if e.seg_gen == unsafe { *g.gens.add(k) } {
                e.flags |= B2_SEG_ROOTS;
            }
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn maint_use_partitions_rs(
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
) {
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(snap.cast(), &mut nsegs) };
    let qc = unsafe { pg::maintenance_settings(core::ptr::null_mut(), 1, 1) };
    let budget = qc.0 as usize;
    let cap = qc.1;
    let lim = qc.4 as c_int;
    unsafe {
        crate::maint::merge::orch::sift_rs_maint_use_partitions(
            opt_slice(segs, nsegs.max(0) as usize),
            cap,
            lim,
            budget,
        );
    }
}
pub(crate) unsafe fn maint_floor_rows_rs(index: *mut HostRel) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let floor = SIFT_COL_UNIT_FLOOR.load(core::sync::atomic::Ordering::Relaxed);
        let qc = crate::leaf::helpers::maintenance_index_info(index);
        if floor == 0
            || !qc.8
            || qc.9
            || sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
                < c_int::from(SIFT_COL_FORMAT_PRESENCE)
        {
            return Ok(0);
        }
        let ac = pg::run(|eb| pg::raw::colk_aim_rows(index.cast(), eb))?;
        let (aim, fl) = (ac as u32, floor as u32);
        Ok((if aim > 0 { aim.min(fl) } else { fl }).max(64))
    }
}
pub(crate) unsafe fn dv_settle_begin_rs(
    index: *mut HostRel,
) -> Result<*mut DvSettleC, sift_host::SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cxt = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cur, c"sift deletion records".as_ptr(), false, out, eb)
        })?;
        let st_p = crate::common::pg_alloc_aligned(cxt, size_of::<DvSettleC>(), 8, true)?
            .cast::<DvSettleC>();
        let segcx = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(
                cxt,
                c"sift deletion records segment".as_ptr(),
                false,
                out,
                eb,
            )
        })?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cxt);
        let mut eb = SiftErrBuf::default();
        let dir = cpg_dir_read(index, &mut eb);
        drop(_old_mcxt);
        let CpgDirRead { segs, nsegs, .. } =
            dir.map_err(|st| crate::guard::err_from_buf(st, &eb))?;
        let rs = sift_rs_dv_settle_new(index, cxt, segcx, segs, nsegs);
        let rec = crate::common::pg_alloc_aligned(cxt, SIFT_DV_REC_BYTES, 8, false)?;
        *st_p = DvSettleC {
            index,
            cxt,
            segcx,
            rs,
            rec,
        };
        Ok(st_p)
    }
}
pub(crate) unsafe fn dv_settle_end_rs(st_p: *mut DvSettleC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (rs, cxt) = ((*st_p).rs, (*st_p).cxt);
        sift_pg_base::host_result!(sift_rs_dv_settle_free(rs.cast()))?;
        sift_pg_base::host_result!(sift_host_pg_mcxt_delete(cxt))
    }
}
pub(crate) unsafe fn col_net_write_rs(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let mut at = 0u64;
        let mut net_pages = 0u32;
        sift_rs_cseg_net_pages(seg, &mut at, &mut net_pages)?;
        let sr_npages = (*seg).sr.npages;
        let keep_pages = sr_npages - net_pages;
        sift_pg_base::host_result!(sift_rs_cseg_net_finish(net, at))?;
        let sw = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            sift_r3_sw_begin(wt, (*entry).seg_gen, out, eb)
        })?;
        sift_pg_base::host_result!(crate::host::sift_rs_r3_sw_write(
            sw.cast(),
            (*net).data.cast(),
            (*net).len as usize
        ))?;
        let (mut nadd, mut add) = (0, ptr::null_mut());
        sift_pg_base::host_result!(sift_r3_sw_finish(sw, &mut nadd, &mut add))?;
        let old_hdr = (*seg).hdr;
        let old_next = (*old_hdr).nextents as usize;
        const _: () = assert!(
            core::mem::offset_of!(sift_pg_col::host::types::SiftSegHeaderDataC, _flex_pad) == 132
        );
        let old_exts = (&raw const (*old_hdr)._flex_pad).cast::<SiftExtent>();
        let list_p = crate::common::pg_alloc_aligned(
            ptr::null_mut(),
            (old_next + nadd as usize) * size_of::<SiftExtent>(),
            8,
            false,
        )?;
        let rel_p = crate::common::pg_alloc_aligned(
            ptr::null_mut(),
            (old_next + 1) * size_of::<SiftExtent>(),
            8,
            false,
        )?;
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
        let mc = pg::run(|eb| pg::raw::cseg_mirror_for(seg.cast(), i64::from(nlist), eb))?;
        let mir = core::ptr::with_exposed_provenance(mc.0 as usize);
        let mlen = mc.1 as u32;
        let hdr_blk = sift_pg_base::guard::host_out(0u32, |out, eb| {
            sift_r3_wt_write_seghdr(wt, old_hdr, list_p.cast(), nlist as u32, mir, mlen, out, eb)
        })?;
        let mut fresh = *entry;
        fresh.header_blk = hdr_blk;
        fresh.flags |= SIFT_SEG_NET;
        fresh.bytes = fresh
            .bytes
            .wrapping_add(blocks.wrapping_sub(u64::from(sr_npages - keep_pages)) * 8192);
        *rel_p.cast::<SiftExtent>().add(nrel as usize) = SiftExtent {
            start: (*entry).header_blk,
            nblocks: 1,
        };
        nrel += 1;
        sift_pg_base::host_result!(sift_cpg_wt_finish(wt))?;
        let old_gen = (*entry).seg_gen;
        pg::run(|eb| {
            pg::raw::wt_publish(
                (&raw const old_gen).cast_mut().cast(),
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
pub(crate) unsafe fn sift_cpg_mnt_seg_bound_cb(
    seg: *mut SiftColSegmentC,
    hi: bool,
    b: *mut sift_col_am::range::SiftBound,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let call = pg::raw::colk_segment_bound(seg.cast(), hi, b.cast(), eb);
        cpg_out(call, ok, |c| c != 0)
    }
}
#[inline]
pub(crate) unsafe fn sift_cpg_mnt_dv_or_bits_cb(rec: *const c_void, mask: *mut u64) {
    unsafe { sift_dv_or_bits(rec.cast(), mask) };
}
#[inline]
pub(crate) unsafe fn sift_cpg_mnt_dv_rows_cb(rec: *const c_void, rows: *mut u32) {
    unsafe { sift_dv_rows(rec.cast(), rows) };
}
pub(crate) unsafe fn sift_cpg_mnt_net_write_cb(
    idx: *mut HostRel,
    e: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut step = NetStepC {
            entry: e,
            net,
            written: 0,
        };
        let start = sift_cpg_now_ts();
        let rc = crate::pg_value!(pg::raw::run_step(idx.cast(), (&raw mut step).cast(), eb));
        if rc == 1 && step.written > 0 {
            return sift_cpg_log_maint(
                idx,
                c"wrote the net pre-aggregates of".as_ptr(),
                start,
                (*e).ndocs as i64,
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
    idx: *mut HostRel,
    in_segs: *const SiftSegEntry,
    nin: c_int,
    rw: *mut SiftCPaggSpecC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(eb, || sift_rs_col_pagg_rewrite(idx, in_segs, nin, rw)) }
}
pub(crate) unsafe fn sift_cpg_mnt_repair_gate_cb(g: c_int) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { pg::raw::repair_gate(i64::from(g), &mut eb).0 };
}
pub(crate) unsafe fn sift_cpg_mnt_leaves_unit_cb(
    rec: *const u8,
    len: u32,
    sc: *const SiftColSchema,
    ch: *mut i64,
    by: *mut i64,
    ok_out: *mut bool,
) {
    let mut v = sift_pg_base::zero::FromZeros::new_zeroed();
    if !unsafe { sift_cunit_parse(rec, len, sc, &mut v) } {
        unsafe { *ok_out = false };
        return;
    }
    let ncols = unsafe { (*sc).ncols.max(0) as usize };
    for c_idx in 0..ncols {
        let mut cc = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        if unsafe {
            sift_rs_cunit_chunk(&v, c_idx as c_int, &mut cc, &mut ok, &mut eb) == SiftStatus::Ok
                && ok
        } {
            let slot = if cc.enc == crate::consts::SIFT_COLENC_ISTR {
                4
            } else {
                (cc.enc as usize).min(3)
            };
            unsafe {
                *ch.add(c_idx * 5 + slot) += 1;
                *by.add(c_idx) += i64::from(*v.chunk_len.add(c_idx));
            }
        }
    }
    unsafe { *ok_out = true };
}
pub(super) unsafe fn rebaseline_step_rs(
    indexoid: u32,
    cx: *mut HostMemCtx,
    name: *mut *const c_char,
    rearmed_out: &mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rearmed_out = false;
        crate::pg_value!(pg::raw::set_current_statement_start_timestamp(eb));
        let hc = crate::pg_value!(pg::raw::index_get_relation(u64::from(indexoid), true, eb));
        let (heapoid, mut rearmed) = (hc as u32, false);
        let in_rec = pg::recovery_in_progress() != 0;
        if heapoid != 0 && !in_rec {
            let mut locked = false;
            crate::try_status!(crate::guard::run_ffi(eb, || {
                crate::col::track::hear::sift_rs_col_hear_lock_briefly(
                    heapoid,
                    SHARE_UPDATE_EXCLUSIVE_LOCK,
                    &mut locked,
                )
            }));
            if locked {
                let oc = crate::pg_value!(pg::raw::try_index_open(
                    u64::from(indexoid),
                    i64::from(ROW_EXCLUSIVE_LOCK),
                    eb
                ));
                let index = oc;
                if !index.is_null() {
                    let qc = pg::index_state(index);
                    let (_, dup) = pg::raw::memory_context_strdup(cx.cast(), qc.3, eb);

                    *name = dup as *const c_char;
                    let ready = qc.1
                        && pg::index_ready(index) != 0
                        && pg::indisvalid(index) != 0
                        && sift_cpg_rel_indrelid(index.cast()) == heapoid;
                    if ready {
                        let start = sift_cpg_now_ts();
                        let mut heap = ptr::null_mut();
                        let st = sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb);
                        if st != SiftStatus::Ok {
                            sift_cpg_index_close(index.cast(), ROW_EXCLUSIVE_LOCK);
                            return st;
                        }
                        let mut rable = false;
                        let _ = crate::guard::run_ffi(eb, || {
                            sift_rs_col_track_rearmable(index.cast(), heap, &mut rable)
                        });
                        let mut done = false;
                        if rable {
                            let (_, lkc) = pg::raw::conditional_lock_relation_oid(
                                u64::from(heapoid),
                                i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                                eb,
                            );
                            if lkc != 0 {
                                let _ = pg::raw::active_snapshot_set(false, eb);
                                let _ = crate::guard::run_ffi(eb, || {
                                    sift_rs_col_track_rearm(index.cast(), heap, &mut rearmed)
                                });
                                done = rearmed;
                                let _ = pg::raw::pop_active_snapshot(eb).0;
                                if rearmed {
                                    let _ = sift_cpg_log_maint(
                                        index.cast(),
                                        c"column track triggers enabled again".as_ptr(),
                                        start,
                                        -1,
                                        -1,
                                        eb,
                                    );
                                }
                            }
                        } else {
                            done = super::worker_dispatch::rebaseline_track(
                                index.cast(),
                                heap,
                                start,
                                eb,
                            );
                        }
                        if done {
                            let _ = pg::raw::worker_ok(index, 3, start, eb).0;
                        }
                        sift_cpg_table_close(heap, 0);
                    }
                    sift_cpg_index_close(index.cast(), ROW_EXCLUSIVE_LOCK);
                }
            }
        }
        let call = pg::raw::commit_transaction_command(eb);
        cpg_out(call, rearmed_out, |_| rearmed)
    }
}
pub(crate) struct WorkerStepArg {
    pub(crate) last: bool,
    pub(crate) worked: bool,
    pub(crate) res: c_int,
}
pub(crate) use super::maintenance_dispatch::run_worker_body_rs;
