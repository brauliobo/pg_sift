//! Rust orchestration for Format 1 maintenance ops (`sift_cpg_mnt_op`,
//! `sift_cpg_mnt_*` callbacks, `sift_col_dv_settle_*`, `sift_col_net_write`,
//! `r3_rebaseline_step`, `sift_rs_maint_worker_step`) moved out of `f1_pg_maint.c`
//! and `f1_pg_maint_fold.c`.

use crate::leaf::helpers::cpg_out;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use core::mem::size_of;
use core::ptr;
use std::ffi::{CString, c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::bm::{SIFT_SCOPE_MAX, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_index_close, sift_cpg_log_maint, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_rel_indrelid,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_wt_finish, sift_host_pg_mcxt_delete,
};
use crate::core::SiftColBatchC;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk};
use crate::core::xstamp::{SiftXStampC, SiftXWaitC};
use crate::dml::tomb_dv::{sift_dv_or_bits, sift_dv_rows};
use crate::keycols::report::sift_rs_col_pagg_rewrite;
use crate::leaf::maintenance_callbacks::seg_set_xstamp_entry;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_dir_segs_raw_ptr, sift_r3_sw_begin, sift_r3_sw_finish,
    sift_r3_sw_write, sift_r3_wt_write_seghdr,
};
use crate::maint::dv_net_orch::{
    sift_rs_dv_settle_free, sift_rs_dv_settle_new, sift_rs_net_split_extents,
};
use crate::maint::inspect_orch::R3ExtRowC;
use crate::maint::sift_col_unit_floor;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
use crate::seg::SiftColSegmentC;
use crate::seg::net_exports::{sift_rs_cseg_net_finish, sift_rs_cseg_net_pages};
use crate::table::col::api::SiftColSchema;
use crate::table::col::gorder::StringInfoDataC;
use crate::track::SiftTombC;
use crate::track::track::{
    sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline,
};
use crate::wbuf::stream::SiftCWbufStreamC;
use sift_pg_core::sys::root::extent::SiftExtent;

pub(super) use crate::abi::bm::SIFT_COL_FORMAT_PRESENCE;
pub(super) use crate::abi::consts::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
    SIFT_META_FAILURES_MASK,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
pub(super) use crate::seg::SIFT_SEG_NET;
pub(super) use crate::store::eng::SIFT_SEG_XPENDING;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
pub(super) use crate::track::{SIFT_TOMB_DELETE, SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
pub(super) const B2_SEG_ROOTS: u16 = 0x0004;
pub(super) const B2_TOMB_CAP: usize = 254;
pub(super) const SIFT_DV_REC_BYTES: usize = 8192;
pub(super) const SIFT_TOMB_WALK_BYTES: usize = 256;
pub(super) const B2_DIR_WIDE_MAX: usize = 32_768;

#[repr(C)]
pub(crate) struct R3DirMutArg {
    pub(crate) kind: u32,
    pub(crate) data: *mut c_void,
}

impl R3DirMutArg {
    pub(super) unsafe fn apply(&mut self, index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            pg::raw::directory_change(
                index,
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
pub(crate) struct R3NetStepC {
    pub(crate) entry: *const SiftSegEntry,
    pub(crate) net: *mut StringInfoDataC,
    pub(crate) written: u64,
}

#[repr(C)]
pub(crate) struct ExtRowsC {
    pub(crate) row: *mut R3ExtRowC,
    pub(crate) n: c_int,
    pub(crate) max: c_int,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct R3SpaceC {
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
    pub(crate) index: *mut c_void,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) segcx: *mut HostMemCtx,
    pub(crate) rs: *mut c_void,
    pub(crate) rec: *mut u8,
}

pub(super) struct R3DvWalkState {
    pub(crate) index: *mut c_void,
    pub(crate) log: *mut c_void,
    pub(crate) st: *mut DvSettleC,
    pub(crate) walk: [u64; SIFT_TOMB_WALK_BYTES / 8],
    pub(crate) buf: [SiftTombC; B2_TOMB_CAP],
    pub(crate) cur: *mut SiftTombC,
    pub(crate) cur_n: u32,
    pub(crate) hz: u32,
}

pub(super) struct R3Adopt {
    pub(crate) n: c_int,
    pub(crate) gens: *mut u64,
    pub(crate) neu: *mut SiftSegEntry,
    pub(crate) lo: *mut [u8; 40],
}

pub(super) struct R3StampChg {
    pub(crate) seg_gen: u64,
    pub(crate) stamp: SiftXStampC,
}

pub(crate) struct R3RefillArg {
    pub(crate) old: *const u64,
    pub(crate) nold: c_int,
    pub(crate) neu: *const SiftSegEntry,
    pub(crate) nneu: c_int,
    pub(crate) ents: *const u64,
    pub(crate) nents: c_int,
    pub(crate) mine: *const SiftScopeStampsC,
}

pub(super) struct R3RootsG {
    pub(crate) gens: *mut u64,
    pub(crate) n: c_int,
}

pub(super) struct PromoteState {
    pub(crate) index: *mut c_void,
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
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let a = unsafe { &*arg.cast::<R3Adopt>() };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for &g in unsafe { sift_pg_base::guard::opt_slice(a.gens, a.n as usize) } {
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

pub(crate) unsafe fn maint_stamp_settled_rs(dir: *mut c_void, arg: *mut c_void) -> SiftStatus {
    let ch = unsafe { &*arg.cast::<R3StampChg>() };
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
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let rf = unsafe { &*arg.cast::<R3RefillArg>() };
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
        ptr::copy_nonoverlapping(rf.neu, segs.add(n), rf.nneu as usize);
        ptr::write_unaligned(
            dir.cast::<u8>().add(4).cast::<u16>(),
            (n + rf.nneu as usize) as u16,
        );
        let flags = meta.cast::<u8>().add(20).cast::<u32>();
        *flags &= !SIFT_META_FAILURES_MASK;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn maint_set_roots_rs(dir: *mut c_void, arg: *mut c_void) -> SiftStatus {
    let g = unsafe { &*arg.cast::<R3RootsG>() };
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

pub(crate) unsafe fn maint_use_partitions_rs(snap: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    let qc = unsafe { pg::maintenance_settings(core::ptr::null_mut(), 1, 1) };
    let budget = qc.0 as usize;
    let cap = qc.1;
    let lim = qc.4 as c_int;
    unsafe {
        crate::maint::merge_orch::sift_rs_maint_use_partitions(segs, nsegs, cap, lim, budget);
    }
    let _ = eb;
    SiftStatus::Ok
}

pub(crate) unsafe fn maint_floor_rows_rs(
    index: *mut c_void,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let floor = sift_col_unit_floor.load(core::sync::atomic::Ordering::Relaxed);
    let qc = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
    if floor == 0
        || !qc.8
        || qc.9
        || sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            < c_int::from(SIFT_COL_FORMAT_PRESENCE)
    {
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    let ac = crate::pg_value!(unsafe { pg::raw::colk_aim_rows(index, eb) });
    let aim = ac as u32;
    let fl = floor as u32;
    unsafe { *out = (if aim > 0 { aim.min(fl) } else { fl }).max(64) };
    SiftStatus::Ok
}

// ---- `sift_col_dv_settle_*` ----

pub(crate) unsafe fn dv_settle_begin_rs(
    index: *mut c_void,
    out: *mut *mut DvSettleC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cur = unsafe { sift_cpg_mcxt_current() };
    let mut cxt = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_mcxt_create(cur, c"sift deletion records".as_ptr(), false, &mut cxt, eb)
    });
    let mut raw = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_palloc(cxt, size_of::<DvSettleC>(), true, &mut raw, eb) });
    let st_p = raw.cast::<DvSettleC>();
    let mut segcx = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_mcxt_create(
            cxt,
            c"sift deletion records segment".as_ptr(),
            true,
            &mut segcx,
            eb,
        )
    });
    let old = unsafe { sift_cpg_mcxt_switch(cxt) };
    let dir = unsafe { cpg_dir_read(index, eb) };
    unsafe { sift_cpg_mcxt_switch(old) };
    let CpgDirRead { segs, nsegs, .. } = match dir {
        Ok(d) => d,
        Err(st) => return st,
    };
    let rs = unsafe { sift_rs_dv_settle_new(index, segcx, segs, nsegs) };
    let mut rec = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_palloc(cxt, SIFT_DV_REC_BYTES, false, &mut rec, eb) });
    unsafe {
        *st_p = DvSettleC {
            index,
            cxt,
            segcx,
            rs,
            rec: rec.cast(),
        };
        *out = st_p;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn dv_settle_end_rs(st_p: *mut DvSettleC, eb: *mut SiftErrBuf) -> SiftStatus {
    let (rs, cxt) = unsafe { ((*st_p).rs, (*st_p).cxt) };
    crate::try_status!(unsafe { sift_rs_dv_settle_free(rs, eb) });
    unsafe { sift_host_pg_mcxt_delete(cxt, eb) }
}

pub(crate) unsafe fn col_net_write_rs(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
    out_blocks: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut at = 0u64;
    let mut net_pages = 0u32;
    crate::try_status!(unsafe { sift_rs_cseg_net_pages(seg, &mut at, &mut net_pages, eb) });
    let sr_npages = unsafe { *(&raw const (*seg).sr).cast::<u8>().add(120).cast::<u32>() };
    let keep_pages = sr_npages - net_pages;
    crate::try_status!(unsafe { sift_rs_cseg_net_finish(net, at, eb) });
    let mut sw = ptr::null_mut();
    crate::try_status!(unsafe { sift_r3_sw_begin(wt, (*entry).seg_gen, &mut sw, eb) });
    crate::try_status!(unsafe {
        sift_r3_sw_write(sw, (*net).data.cast(), (*net).len as usize, eb)
    });
    let (mut nadd, mut add) = (0, ptr::null_mut());
    crate::try_status!(unsafe { sift_r3_sw_finish(sw, &mut nadd, &mut add, eb) });
    let old_hdr = unsafe { (*seg).hdr };
    let old_next = unsafe { (*old_hdr).nextents } as usize;
    let old_exts = unsafe { old_hdr.cast::<u8>().add(132).cast::<SiftExtent>() };
    let (mut list_p, mut rel_p) = (ptr::null_mut(), ptr::null_mut());
    crate::try_status!(unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            (old_next + nadd as usize) * size_of::<SiftExtent>(),
            false,
            &mut list_p,
            eb,
        )
    });
    crate::try_status!(unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            (old_next + 1) * size_of::<SiftExtent>(),
            false,
            &mut rel_p,
            eb,
        )
    });
    let (mut nlist, mut nrel, mut blocks) = (0, 0, 0u64);
    let ok = unsafe {
        sift_rs_net_split_extents(
            old_exts.cast(),
            old_next as u32,
            keep_pages,
            add.cast(),
            nadd,
            list_p.cast(),
            &mut nlist,
            rel_p.cast(),
            &mut nrel,
            &mut blocks,
        )
    };
    if !ok {
        unsafe {
            *nextents = nlist;
            *out_blocks = 0;
        }
        return SiftStatus::Ok;
    }
    let mc =
        crate::pg_value!(unsafe { pg::raw::cseg_mirror_for(seg.cast(), i64::from(nlist), eb) });
    let mir = mc.0 as usize as *const c_void;
    let mlen = mc.1 as u32;
    let mut hdr_blk = 0u32;
    crate::try_status!(unsafe {
        sift_r3_wt_write_seghdr(
            wt,
            old_hdr,
            list_p.cast(),
            nlist as u32,
            mir,
            mlen,
            &mut hdr_blk,
            eb,
        )
    });
    let mut fresh = unsafe { *entry };
    fresh.header_blk = hdr_blk;
    fresh.flags |= SIFT_SEG_NET;
    fresh.bytes = fresh
        .bytes
        .wrapping_add(blocks.wrapping_sub(u64::from(sr_npages - keep_pages)) * 8192);
    unsafe {
        *rel_p.cast::<SiftExtent>().add(nrel as usize) = SiftExtent {
            start: (*entry).header_blk,
            nblocks: 1,
        };
    }
    nrel += 1;
    crate::try_status!(unsafe { sift_cpg_wt_finish(wt, eb) });
    let old_gen = unsafe { (*entry).seg_gen };
    let call = unsafe {
        pg::raw::wt_publish(
            (&raw const old_gen).cast_mut().cast(),
            (&raw mut fresh).cast(),
            wt,
            rel_p,
            i64::from(nrel),
            eb,
        )
    };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out_blocks, |_| blocks + 1) }
}

// ---- `sift_cpg_mnt_*` callbacks ----

pub(crate) unsafe extern "C" fn sift_cpg_mnt_seg_bound_cb(
    seg: *mut SiftColSegmentC,
    hi: bool,
    b: *mut sift_col_am::range::SiftBound,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::colk_segment_bound(seg.cast(), hi, b.cast(), eb) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, ok, |c| c != 0) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_cpg_mnt_dv_or_bits_cb(rec: *const c_void, mask: *mut u64) {
    unsafe { sift_dv_or_bits(rec.cast(), mask) };
}

#[inline]
pub(crate) unsafe extern "C" fn sift_cpg_mnt_dv_rows_cb(rec: *const c_void, rows: *mut u32) {
    unsafe { sift_dv_rows(rec.cast(), rows) };
}

pub(crate) unsafe extern "C" fn sift_cpg_mnt_net_write_cb(
    idx: *mut c_void,
    e: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut step = R3NetStepC {
        entry: e,
        net,
        written: 0,
    };
    let start = unsafe { sift_cpg_now_ts() };
    let rc = crate::pg_value!(unsafe { pg::raw::run_step(idx, (&raw mut step).cast(), eb) });
    if rc == 1 && step.written > 0 {
        return unsafe {
            sift_cpg_log_maint(
                idx,
                c"wrote the net pre-aggregates of".as_ptr(),
                start,
                (*e).ndocs as i64,
                (step.written * 8192) as i64,
                eb,
            )
        };
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe extern "C" fn sift_cpg_mnt_is_ov_cb(a: u64, b: u64) -> bool {
    a > 0 && a * 2 < b
}

#[inline]
pub(crate) unsafe extern "C" fn sift_cpg_mnt_pagg_rewrite_cb(
    idx: *mut c_void,
    in_segs: *const SiftSegEntry,
    nin: c_int,
    rw: *mut SiftCPaggSpecC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_col_pagg_rewrite(idx, in_segs, nin, rw, eb) }
}

pub(crate) unsafe extern "C" fn sift_cpg_mnt_repair_gate_cb(g: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { pg::raw::repair_gate(i64::from(g), &mut eb).0 };
}

pub(crate) unsafe extern "C" fn sift_cpg_mnt_leaves_unit_cb(
    rec: *const u8,
    len: u32,
    sc: *const SiftColSchema,
    ch: *mut i64,
    by: *mut i64,
    ok_out: *mut bool,
) {
    let mut v = unsafe { core::mem::zeroed() };
    if !unsafe { sift_cunit_parse(rec, len, sc, &mut v) } {
        unsafe { *ok_out = false };
        return;
    }
    let ncols = unsafe { (*sc).ncols.max(0) as usize };
    for c_idx in 0..ncols {
        let mut cc = unsafe { core::mem::zeroed() };
        let mut ok = false;
        let mut eb = SiftErrBuf::zeroed();
        if unsafe {
            sift_rs_cunit_chunk(&v, c_idx as c_int, &mut cc, &mut ok, &mut eb) == SiftStatus::Ok
                && ok
        } {
            let slot = if cc.enc == 4 {
                4
            } else {
                (cc.enc as usize).min(3)
            };
            unsafe {
                *ch.add(c_idx * 5 + slot) += 1;
                *by.add(c_idx) += i64::from({ *v.chunk_len.add(c_idx) });
            }
        }
    }
    unsafe { *ok_out = true };
}

// ---- `r3_rebaseline_step` & worker PG_TRY body ----

pub(super) unsafe fn rebaseline_step_rs(
    indexoid: u32,
    cx: *mut HostMemCtx,
    name: *mut *const c_char,
    rearmed_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rearmed_out = false };
    crate::pg_value!(unsafe { pg::raw::set_current_statement_start_timestamp(eb) });
    let hc =
        crate::pg_value!(unsafe { pg::raw::index_get_relation(u64::from(indexoid), true, eb) });
    let heapoid = hc as u32;
    let mut rearmed = false;

    let in_rec = unsafe { pg::recovery_in_progress() != 0 };
    if heapoid != 0 && !in_rec {
        let mut locked = false;
        crate::try_status!(unsafe {
            crate::col::track::hear::sift_rs_col_hear_lock_briefly(
                heapoid,
                SHARE_UPDATE_EXCLUSIVE_LOCK,
                &mut locked,
                eb,
            )
        });
        if locked {
            let oc = crate::pg_value!(unsafe {
                pg::raw::try_index_open(u64::from(indexoid), i64::from(ROW_EXCLUSIVE_LOCK), eb)
            });
            let index = oc;
            if !index.is_null() {
                let qc = unsafe { pg::index_state(index) };
                let (_, dup) = unsafe { pg::raw::memory_context_strdup(cx.cast(), qc.3, eb) };
                unsafe { *name = dup as *const c_char };
                let ready = qc.1
                    && unsafe {
                        pg::index_ready(index) != 0
                            && pg::indisvalid(index) != 0
                            && sift_cpg_rel_indrelid(index) == heapoid
                    };
                if ready {
                    let start = unsafe { sift_cpg_now_ts() };
                    let mut heap = ptr::null_mut();
                    let st =
                        unsafe { sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb) };
                    if st != SiftStatus::Ok {
                        unsafe { sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK) };
                        return st;
                    }
                    let mut rable = false;
                    let _ = unsafe { sift_rs_col_track_rearmable(index, heap, &mut rable, eb) };
                    let mut done = false;
                    if rable {
                        let (_, lkc) = unsafe {
                            pg::raw::conditional_lock_relation_oid(
                                u64::from(heapoid),
                                i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                                eb,
                            )
                        };
                        if lkc != 0 {
                            let _ = unsafe { pg::raw::active_snapshot_set(false, eb) };
                            let _ =
                                unsafe { sift_rs_col_track_rearm(index, heap, &mut rearmed, eb) };
                            done = rearmed;
                            let _ = unsafe { pg::raw::pop_active_snapshot(eb) }.0;
                            if rearmed {
                                let _ = unsafe {
                                    sift_cpg_log_maint(
                                        index,
                                        c"column track triggers enabled again".as_ptr(),
                                        start,
                                        -1,
                                        -1,
                                        eb,
                                    )
                                };
                            }
                        }
                    } else {
                        let _ = unsafe { sift_rs_col_track_rebaseline(index, heap, &mut done, eb) };
                        if done {
                            let _ = unsafe {
                                sift_cpg_log_maint(
                                    index,
                                    c"column track re-baseline finished".as_ptr(),
                                    start,
                                    -1,
                                    -1,
                                    eb,
                                )
                            };
                        }
                    }
                    if done {
                        // SIFT_JOB_TRACK

                        let _ = unsafe { pg::raw::worker_ok(index, 3, start, eb).0 };
                    }
                    unsafe { sift_cpg_table_close(heap, 0) };
                }
                unsafe { sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK) };
            }
        }
    }
    let call = unsafe { pg::raw::commit_transaction_command(eb) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, rearmed_out, |_| rearmed) }
}

pub(super) struct WorkerStepArg {
    pub(crate) last: bool,
    pub(crate) worked: bool,
    pub(crate) res: c_int,
}

// ---- `run_worker_body_rs` & `sift_cpg_mnt_op` (cases 1..34 moved from `f1_pg_maint.c`) ----

pub(crate) use super::maintenance_dispatch::{run_worker_body_rs, sift_cpg_mnt_op};
