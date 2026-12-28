use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::consts::SIFT_L0_GC_SHARD_MASK;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl::{SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op_res};
use crate::f2::storage::build::core::CManifestEdit;
use crate::f2::storage::build::du::{mf_find_entry_inner, unit_to_status};
use crate::f2::storage::compact::runner::vac::maint_api::sift_maint_page_write_cost;
use crate::f2::storage::l0::gc_retire::{
    CL0ShardDirData as GcL0ShardDirData, sift_l0_dir_totals, sift_l0_gc_lock_shards,
    sift_l0_gc_submit, sift_l0_gc_unlock_shards,
};
use crate::f2::storage::l0::ops::href::{
    SiftR3L0HrefSubmitArgs, sift_r3_l0_href_submit, sift_r3_l0h_request_flush_try,
    sift_r3_l0h_spare_abort, sift_r3_l0h_spare_fill_try, sift_r3_l0h_spare_release_try,
};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_io_init;
pub(crate) use crate::f2::storage::l0::ops::pg::l0::{DirFlushStamp, HotFlushCtx};
use crate::f2::storage::l0::ops::pg::l0::{L0GcReq, L0ShardCtx};
use crate::f2::storage::l0::ops::pg::slab::CHrefIo;
use crate::f2::storage::l0::ops::pg::stage::sift_r3_sf_maint_here_available;
use crate::f2::storage::l0::ops::shard_dir::{
    CL0PageIO, CL0ShardShm, sift_l0_flush_pause, sift_l0_flush_resume, sift_l0_page_is_dir,
    sift_r3_l0_dir_create, sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_seal,
    sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};
use crate::f2::storage::l0::ops::slab_flush::{
    sift_l0_bounds_empty_known, sift_r3_l0_slab_flush_at, sift_r3_l0_slab_flush_cold,
};
use crate::f2::storage::l0::ops::{
    CL0Bounds, CL0Totals, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE,
    SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_RUNNING, SIFT_L0_GC_APPLIED,
    SIFT_L0_GC_NO_PAGES, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR, SIFT_L0_SLAB_WATCHDOG_PAGES, SIFT_PT_L0_SLAB,
    SIFT_PT_PEND_DEL,
};
use crate::f2::storage::l0::uniq::CL0HeapRef;
use crate::f2::storage::root::stor::{
    SiftF2StorReq, st_op_res, stor_globals, stor_rel_info, stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::storage::l0::ops::pg::l0::{
    sift_r3_l0_hot_scan_dir_try, sift_r3_l0_hot_table_try_c, sift_r3_l0_part_lock_acquire_try,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
/* ---- Pure-Rust Hot settle / write / flush orchestration ---- */
pub(crate) fn hot_xid_floor() -> u64 {
    let mut r = SiftF2BlReq::default().with_i32s([0, 5]);
    unsafe { bl_fast(2, &mut r) };
    r.u64s[0]
}
struct HotCommitAnchorArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    entry: &'a0 sift_f2_manifest::SiftPartitionEntry,
    tv: &'a1 CSiftPartTailView,
    key_lo: *const u8,
    anchor: u32,
    totals: CL0Totals,
    bounds: Option<&'a2 CL0Bounds>,
    committed: *mut bool,
}
unsafe fn hot_commit_anchor(
    HotCommitAnchorArgs {
        rel,
        entry,
        tv,
        key_lo,
        anchor,
        totals,
        bounds,
        committed,
    }: HotCommitAnchorArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(committed, false);
        let mut edit = <CManifestEdit as FromZeros>::new_zeroed();
        edit.part_id = entry.part_id;
        edit.key_lo = key_lo;
        let ep = (&raw mut edit).cast::<u8>();
        {
            let _ = (ep, anchor, totals, bounds);
        }
        let mut full = <CSiftManifestEdit as FromZeros>::new_zeroed();
        full.part_id = entry.part_id;
        full.key_lo = key_lo;
        full.set_l0_slab = true;
        full.new_l0_slab_blk = anchor;
        full.new_l0_pages = totals.pages;
        full.new_l0_rows = totals.rows;
        full.committed = committed;
        if let Some(b) = bounds {
            full.set_l0_bounds = true;
            ptr::copy_nonoverlapping(
                (b as *const CL0Bounds).cast::<u8>(),
                (&raw mut full.new_l0_bounds).cast::<u8>(),
                size_of::<CL0Bounds>(),
            );
        }
        part_tail_commit_heads_inner(rel, entry, tv, &full)
    }
}
pub(crate) unsafe fn hot_shm_load_sync(
    t: *mut c_void,
    io: &CL0PageIO,
    shm: *mut CL0ShardShm,
    rel: *mut HostRel,
    part_id: u64,
    dir_blk: u32,
) -> Result<(), SiftError> {
    let sh = unsafe { &*shm };
    if sh.dir_blk.load(Ordering::Relaxed) == dir_blk {
        return Ok(());
    }
    if sh.dir_blk.load(Ordering::Relaxed) != INVALID_BLOCK_NUMBER {
        fence(Ordering::Acquire);
        let nshards = sh.nshards.load(Ordering::Relaxed);
        let mut loc = CRelFileLocator::default();
        unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
        let mut held = [0u32; SIFT_L0_SHARD_ABS_MAX];
        let nheld = unsafe {
            sift_l0_gc_lock_shards(t, (&raw const loc), part_id, nshards, held.as_mut_ptr())
        };
        let res = if sh.dir_blk.load(Ordering::Relaxed) != dir_blk {
            unsafe { sift_r3_l0_shm_load(io, shm, dir_blk) }
        } else {
            Ok(())
        };
        unsafe { sift_l0_gc_unlock_shards(t, held.as_ptr(), nheld) };
        res
    } else {
        unsafe { sift_r3_l0_shm_load(io, shm, dir_blk) }
    }
}
pub(crate) unsafe fn requeue_draining_flush(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    shm: &CL0ShardShm,
) {
    let sh = shm;
    let mut cur = sh.flush_wanted.load(Ordering::Relaxed);
    while cur < SIFT_L0_FLUSH_ASYNC {
        match sh.flush_wanted.compare_exchange_weak(
            cur,
            SIFT_L0_FLUSH_ASYNC,
            Ordering::SeqCst,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(v) => cur = v,
        }
    }
    if cur == SIFT_L0_FLUSH_QUEUED {
        let _ = sh.flush_wanted.compare_exchange(
            cur,
            SIFT_L0_FLUSH_ASYNC,
            Ordering::SeqCst,
            Ordering::Relaxed,
        );
    }
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, true, &mut eb) };
}
unsafe fn flush_if_wanted(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    shm: *mut CL0ShardShm,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &*shm;
        let dir = sh.dir_blk.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let want = sh.flush_wanted.load(Ordering::Relaxed);
        if want == SIFT_L0_FLUSH_ASYNC
            && sh
                .flush_wanted
                .compare_exchange(
                    want,
                    SIFT_L0_FLUSH_QUEUED,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            host_result!(sift_r3_l0h_request_flush_try(rel, part_id, key_lo, true))?;
        } else if want == SIFT_L0_FLUSH_NOW
            && dir != INVALID_BLOCK_NUMBER
            && sh
                .flush_wanted
                .compare_exchange(
                    want,
                    SIFT_L0_FLUSH_RUNNING,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            let store = store_open_impl(rel)?;
            let spec = stor_store_info(store, 1).p[3];
            let mut flushed = false;
            let res =
                sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec.cast(), dir, &mut flushed);
            if !flushed {
                let _ = sh.flush_wanted.compare_exchange(
                    SIFT_L0_FLUSH_RUNNING,
                    SIFT_L0_FLUSH_NOW,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                );
            }
            res?;
        } else {
            let mut nr =
                SiftF2BlReq::default().with_i32s([2, 13, i32::from(want == SIFT_L0_FLUSH_RUNNING)]);
            bl_fast(2, &mut nr);
        }
        Ok(())
    }
}
pub(crate) use crate::f2::storage::l0::ops::pg::href_append::part_change_unlock_l0 as hot_part_lock_release;
pub(crate) fn hot_gate(which: i32) -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default().with_i32s([2, 7, which]);
    unsafe { bl_op_res(4, &mut r) }
}
pub(crate) unsafe extern "C" fn rs_add_flush_stamp(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let st = unsafe { &mut *ctx.cast::<DirFlushStamp>() };
    let p = pg.cast::<u8>();
    let lsn_hi = u64::from(unsafe { *p.cast::<u32>() });
    let lsn_lo = u64::from(unsafe { *p.add(4).cast::<u32>() });
    let pd_lower = u64::from(unsafe { *p.add(12).cast::<u16>() });
    let ptype =
        unsafe { crate::f2::storage::part::base::format_abi::sift_r3_pf_page_opaque_type(pg) };
    st.lsn = st.lsn.wrapping_add((lsn_hi << 32) | lsn_lo);
    st.used = st.used.wrapping_add(pd_lower);
    st.pages += 1;
    if ptype == SIFT_PT_L0_SLAB && !unsafe { sift_l0_page_is_dir(pg) } {
        let pr = unsafe { *p.add(24 + 16).cast::<u16>() };
        st.rows += u64::from(pr);
    } else if ptype == SIFT_PT_PEND_DEL {
        let nr = unsafe { *p.add(24 + 6).cast::<u16>() };
        st.dels += u64::from(nr);
    }
}
pub(crate) unsafe extern "C" fn rs_flush_anchor(ctx: *mut c_void, anchor: u32, totals: CL0Totals) {
    unsafe {
        let hf = &mut *ctx.cast::<HotFlushCtx>();
        let res = (|| -> Result<(), SiftError> {
            hot_gate(3)?;
            hf.seal_dir = anchor;
            let (found, _, cur) = mf_find_entry_inner(hf.rel, hf.part_id, hf.key_lo)?;
            if found {
                let mut tv = <CSiftPartTailView as FromZeros>::new_zeroed();
                part_tail_read_inner(hf.rel, &cur, &mut tv)?;
                hot_commit_anchor(HotCommitAnchorArgs {
                    rel: hf.rel,
                    entry: &cur,
                    tv: &tv,
                    key_lo: hf.key_lo,
                    anchor,
                    totals,
                    bounds: None,
                    committed: &mut hf.seal_committed,
                })?;
            } else {
                hf.seal_committed = false;
                let mut edit = <CSiftManifestEdit as FromZeros>::new_zeroed();
                edit.part_id = hf.part_id;
                edit.key_lo = hf.key_lo;
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = anchor;
                edit.new_l0_pages = totals.pages;
                edit.new_l0_rows = totals.rows;
                edit.committed = &mut hf.seal_committed;
                manifest_commit_inner(hf.rel, &edit)?;
            }
            Ok(())
        })();
        if let Err(e) = res {
            crate::f2::storage::common::pg_rs_call(hf.rel, |eb| {
                crate::f2::storage::build::du::unit_to_status(Err(e.clone()), eb)
            });
        }
    }
}
pub(crate) unsafe extern "C" fn rs_flush_publish(ctx: *mut c_void, anchor: u32, totals: CL0Totals) {
    let hf = unsafe { &mut *ctx.cast::<HotFlushCtx>() };
    let mut edit = <CSiftManifestEdit as FromZeros>::new_zeroed();
    edit.part_id = hf.part_id;
    edit.key_lo = hf.key_lo;
    edit.set_l0_slab = true;
    edit.new_l0_slab_blk = anchor;
    edit.new_l0_pages = totals.pages;
    edit.new_l0_rows = totals.rows;
    edit.add_parts = (&raw const hf.part).cast();
    edit.nadd = i32::from(hf.has_part);
    edit.key_sig = hf.key_sig;
    edit.committed = &mut hf.committed;
    let res = manifest_commit_inner(hf.rel, &edit);
    if let Err(e) = res {
        unsafe {
            crate::f2::storage::common::pg_rs_call(hf.rel, |eb| {
                crate::f2::storage::build::du::unit_to_status(Err(e.clone()), eb)
            });
        }
    }
}
pub(crate) unsafe extern "C" fn rs_admit_hot_part(
    rel: *mut HostRel,
    bytes: u64,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let hf = &mut *arg.cast::<HotFlushCtx>();
        let f = &mut *hf.shards;
        let res = (|| -> Result<bool, SiftError> {
            let rot = if !f.shm.is_null() {
                sift_maint_page_write_cost(rel, 24 + 4 * SIFT_L0_SHARD_ABS_MAX as u64)
            } else {
                0
            };
            let _got = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_l0_part_lock_acquire_try(rel, hf.part_id, 0, false, output, eb)
            })?;
            let (found, _, cur) = mf_find_entry_inner(rel, hf.part_id, hf.key_lo)?;
            let mut tv = <CSiftPartTailView as FromZeros>::new_zeroed();
            if found {
                part_tail_read_inner(rel, &cur, &mut tv)?;
            }
            let mut matches = found && cur.part_id == hf.part_id && tv.l0_head == f.old_dir;
            if matches {
                if !f.shm.is_null() {
                    matches = sift_l0_flush_pause(f, f.old_dir, &mut hf.epoch);
                } else if !sift_r3_l0_hot_table_try_c().is_null() {
                    matches = false;
                } else {
                    let mut now = DirFlushStamp::default();
                    sift_r3_l0_hot_scan_dir_try(
                        rel,
                        hf.part_id,
                        f.old_dir,
                        Some(rs_add_flush_stamp),
                        None,
                        (&raw mut now).cast(),
                    )?;
                    matches = now.lsn == hf.stamp.lsn
                        && now.used == hf.stamp.used
                        && now.rows == hf.stamp.rows
                        && now.dels == hf.stamp.dels
                        && now.pages == hf.stamp.pages;
                }
            }
            if matches {
                let adm_check = crate::f2::storage::granule::part::write_abi::CPartAdmission {
                    started: hf.started as i64,
                    before_write: None,
                    arg: ptr::null_mut(),
                };
                let mut ar = SiftF2StorReq::default()
                    .with_i32s([2])
                    .ptrs((rel, (&raw const adm_check).cast_mut()))
                    .with_u64s([bytes.saturating_add(rot)]);
                st_op_res(4, &mut ar)?;
                let can = ar.i32s[1] != 0;
                if can {
                    if !f.shm.is_null() {
                        sift_r3_l0_flush_seal(f, rs_flush_anchor, arg)?;
                        hot_part_lock_release(rel, hf.part_id);
                    }
                    return Ok(true);
                }
                if !f.shm.is_null() {
                    sift_l0_flush_resume(f, f.old_dir);
                }
            }
            hot_part_lock_release(rel, hf.part_id);
            Ok(false)
        })();
        match res {
            Ok(v) => v,
            Err(e) => crate::f2::storage::common::pg_rs_call_out(rel, false, |_, eb| {
                crate::f2::storage::build::du::unit_to_status(Err(e.clone()), eb)
            }),
        }
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotSettleBodyTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub t: *mut c_void,
    pub shm: *mut c_void,
    pub entry: *const c_void,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub href: bool,
    pub is_dir: bool,
    pub l0_head: u32,
    pub tv_buf: *const c_void,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0_hot_settle_body_try(
    SiftR3L0HotSettleBodyTryArgs {
        rel,
        t,
        shm,
        entry,
        part_id,
        key_lo,
        href,
        is_dir,
        l0_head,
        tv_buf,
        err,
    }: SiftR3L0HotSettleBodyTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut h = CHrefIo::zero();
            sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32);
            let sh = shm.cast::<CL0ShardShm>();
            if !is_dir {
                let mut anchor = l0_head;
                let mut cur = *entry.cast::<sift_f2_manifest::SiftPartitionEntry>();
                let mut cur_tv = *tv_buf.cast::<CSiftPartTailView>();
                if anchor != INVALID_BLOCK_NUMBER {
                    let pg = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                        crate::f2::storage::l0::ops::href::sift_r3_l0h_io_rdlock_try(
                            &h.io,
                            anchor,
                            SIFT_PT_L0_SLAB,
                            output,
                            eb,
                        )
                    })?;
                    let flags = *pg.byte_add(24 + 4).cast::<u16>();
                    crate::f2::storage::l0::ops::href::sift_r3_l0h_io_rdunlock(&h.io, anchor);
                    let open_refs = (flags
                        & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_SEALED | SIFT_L0_SLAB_SHARD_DIR))
                        == SIFT_L0_SLAB_HEAPREF;
                    if !(href && open_refs) {
                        let store = store_open_impl(rel)?;
                        let spec = stor_store_info(store, 1).p[3];
                        let mut flushed = false;
                        sift_r3_l0_slab_flush_cold(
                            rel,
                            part_id,
                            key_lo,
                            spec.cast(),
                            anchor,
                            ptr::null(),
                            &mut flushed,
                        )?;
                        anchor = INVALID_BLOCK_NUMBER;
                        let (found, _, ne) = mf_find_entry_inner(rel, part_id, key_lo)?;
                        if found {
                            cur = ne;
                            part_tail_read_inner(rel, &cur, &mut cur_tv)?;
                        }
                    }
                }
                let floor = hot_xid_floor();
                let mut dir: u32 = INVALID_BLOCK_NUMBER;
                if anchor == INVALID_BLOCK_NUMBER {
                    sift_r3_l0_dir_create(
                        &h.io,
                        SIFT_L0_SHARD_ABS_MAX as u32,
                        INVALID_BLOCK_NUMBER,
                        1,
                        if href { SIFT_L0_DIR_HEAPREF } else { 0 },
                        floor,
                        &mut dir,
                    )?;
                } else {
                    sift_r3_l0_dir_promote(
                        &h.io,
                        anchor,
                        SIFT_L0_SHARD_ABS_MAX as u32,
                        floor,
                        &mut dir,
                    )?;
                }
                let mut d =
                    <crate::f2::storage::l0::uniq::CL0ShardDirData as FromZeros>::new_zeroed();
                sift_r3_l0_dir_read(&h.io, dir, &mut d)?;
                let d_gc: GcL0ShardDirData = ptr::read((&raw const d));
                let totals = sift_l0_dir_totals((&raw const h.io).cast(), dir, d_gc, false);
                let empty_b = if anchor == INVALID_BLOCK_NUMBER {
                    let store = store_open_impl(rel)?;
                    let spec = stor_store_info(store, 1).p[3];
                    sift_l0_bounds_empty_known(spec.cast())
                } else {
                    let mut b = <CL0Bounds as FromZeros>::new_zeroed();
                    ptr::copy_nonoverlapping(
                        (&raw const cur_tv.l0_bounds).cast::<u8>(),
                        (&raw mut b).cast::<u8>(),
                        size_of::<CL0Bounds>(),
                    );
                    b
                };
                let b_opt = if anchor == INVALID_BLOCK_NUMBER {
                    Some(&empty_b)
                } else {
                    None
                };
                hot_commit_anchor(HotCommitAnchorArgs {
                    rel,
                    entry: &cur,
                    tv: &cur_tv,
                    key_lo,
                    anchor: dir,
                    totals: CL0Totals {
                        pages: totals.pages,
                        pd_pages: 0,
                        rows: totals.rows,
                    },
                    bounds: b_opt,
                    committed: ptr::null_mut(),
                })?;
                (*sh)
                    .flush_wanted
                    .store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
                sift_r3_l0_shm_load(&h.io, sh, dir)?;
                let mut sr = SiftF2BlReq::default();
                sr.i32s[0] = 2;
                sr.i32s[1] = 6;
                sr.p[0] = rel.cast();
                sr.u64s[0] = part_id;
                sr.p[1] = key_lo.cast_mut().cast();
                bl_op_res(4, &mut sr)?;
            } else {
                hot_shm_load_sync(t, &h.io, sh, rel, part_id, l0_head)?;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotPeekHeadTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub entry: *const c_void,
    pub part_id: u64,
    pub href: bool,
    pub is_dir_out: &'a0 mut bool,
    pub other_kind_out: &'a1 mut bool,
    pub l0_head_out: &'a2 mut u32,
    pub tv_buf: *mut c_void,
}
pub unsafe fn sift_r3_l0_hot_peek_head_try(
    SiftR3L0HotPeekHeadTryArgs {
        rel,
        entry,
        part_id,
        href,
        is_dir_out,
        other_kind_out,
        l0_head_out,
        tv_buf,
    }: SiftR3L0HotPeekHeadTryArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        *is_dir_out = false;
        *other_kind_out = false;
        (|| -> Result<(), SiftError> {
            let tv = &mut *tv_buf.cast::<CSiftPartTailView>();
            part_tail_read_inner(
                rel,
                &*entry.cast::<sift_f2_manifest::SiftPartitionEntry>(),
                tv,
            )?;
            *l0_head_out = tv.l0_head;
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let mut h = CHrefIo::zero();
                sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32);
                let pg = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                    crate::f2::storage::l0::ops::href::sift_r3_l0h_io_rdlock_try(
                        &h.io,
                        tv.l0_head,
                        SIFT_PT_L0_SLAB,
                        output,
                        eb,
                    )
                })?;
                let is_d = sift_l0_page_is_dir(pg);
                let dflags = *pg
                    .byte_add(24 + crate::f2::storage::l0::ops::SIZEOF_L0_SLAB_HDR as usize + 6)
                    .cast::<u16>();
                crate::f2::storage::l0::ops::href::sift_r3_l0h_io_rdunlock(&h.io, tv.l0_head);
                *is_dir_out = is_d;
                *other_kind_out = is_d && (((dflags & SIFT_L0_DIR_HEAPREF) != 0) != href);
            }
            Ok(())
        })()
    }
}
unsafe fn hot_write_common<F>(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    shm: *mut c_void,
    committed: *mut bool,
    res_out: *mut u32,
    err: &mut SiftErrBuf,
    submit_fn: F,
) -> SiftStatus
where
    F: FnOnce(&mut CHrefIo, &mut L0ShardCtx, &CRelFileLocator) -> Result<u32, SiftError>,
{
    let res = (|| -> Result<(), SiftError> {
        let mut h = CHrefIo::zero();
        let ho = stor_globals().u32s[2];
        let cx = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let mut c = L0ShardCtx {
            io: &raw const h.io,
            shm: shm.cast(),
            committed,
            leader_procno: crate::f2::storage::root::stor::stor_sift_globals().u32s[3] as i32,
            flush_now_pages: if unsafe { sift_r3_sf_maint_here_available() } {
                SIFT_L0_SLAB_ADAPT_MAX_PAGES
            } else {
                SIFT_L0_SLAB_WATCHDOG_PAGES
            },
        };
        let mut loc = CRelFileLocator::default();
        unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
        let run = (|| -> Result<u32, SiftError> {
            let result = submit_fn(&mut h, &mut c, &loc)?;
            unsafe { sift_r3_l0h_spare_release_try((&raw mut h).cast()) }?;
            if result == SIFT_L0_GC_APPLIED {
                unsafe { flush_if_wanted(rel, part_id, key_lo, shm.cast())? };
            }
            Ok(result)
        })();
        match run {
            Ok(rv) => {
                unsafe { *res_out = rv };
                Ok(())
            }
            Err(e) => {
                unsafe {
                    sift_r3_mcxt_switch(cx);
                    sift_r3_l0h_spare_abort((&raw mut h).cast(), ho);
                    sift_fsm_note_orphans((&raw const loc));
                }
                Err(e)
            }
        }
    })();
    unsafe { unit_to_status(res, err) }
}
#[derive(Debug)]
pub struct SiftR3L0HotWriteRefsTryArgs<'a0> {
    pub t: *mut c_void,
    pub shm: *mut c_void,
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub shard: u32,
    pub dir: u32,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub applied: *mut u32,
    pub res_out: *mut u32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0_hot_write_refs_try(
    SiftR3L0HotWriteRefsTryArgs {
        t,
        shm,
        rel,
        part_id,
        key_lo,
        shard,
        dir,
        refs,
        n,
        applied,
        res_out,
        err,
    }: SiftR3L0HotWriteRefsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        hot_write_common(
            rel,
            part_id,
            key_lo,
            shm,
            ptr::null_mut(),
            res_out,
            err,
            |h, c, loc| {
                let mut result: u32 = SIFT_L0_GC_APPLIED;
                loop {
                    let (done, mut part) = (*applied, 0u32);
                    sift_r3_l0_href_submit(SiftR3L0HrefSubmitArgs {
                        gc: t,
                        ctx: (c as *mut L0ShardCtx).cast(),
                        loc: loc as *const CRelFileLocator,
                        part_id,
                        shard,
                        anchor: dir,
                        refs: refs.add(done as usize),
                        n: n - done,
                        applied: &mut part,
                        out: &mut result,
                    })?;
                    *applied += part;
                    if result != SIFT_L0_GC_NO_PAGES {
                        break;
                    }
                    sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast())?;
                }
                Ok(result)
            },
        )
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotWriteBatchesTryArgs<'a0> {
    pub t: *mut c_void,
    pub shm: *mut c_void,
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub shard: u32,
    pub dir: u32,
    pub recs: *const *const c_void,
    pub nrecs: u32,
    pub applied: *mut u32,
    pub committed: *mut bool,
    pub res_out: *mut u32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0_hot_write_batches_try(
    SiftR3L0HotWriteBatchesTryArgs {
        t,
        shm,
        rel,
        part_id,
        key_lo,
        shard,
        dir,
        recs,
        nrecs,
        applied,
        committed,
        res_out,
        err,
    }: SiftR3L0HotWriteBatchesTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        hot_write_common(
            rel,
            part_id,
            key_lo,
            shm,
            committed,
            res_out,
            err,
            |h, c, loc| {
                let mut result: u32 = SIFT_L0_GC_APPLIED;
                let wl = bl_dsm_fail(c"l0_shard_wait_leader");
                let wf = bl_dsm_fail(c"l0_shard_wait_follower");
                if wl || wf {
                    if wl {
                        sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast())?;
                    }
                    hot_gate(2)?;
                    if wf {
                        let mut wr = SiftF2BlReq::default()
                            .with_i32s([2, 3, i32::from(bl_dsm_fail(c"l0_shard_wait_follower_2"))])
                            .p(0, rel)
                            .with_u64s([part_id])
                            .with_u32s([shard & SIFT_L0_GC_SHARD_MASK as u32]);
                        bl_op_res(4, &mut wr)?;
                    }
                }
                while *applied < nrecs {
                    let rec = *recs.add(*applied as usize);
                    let rec_bytes = *rec.byte_add(4).cast::<u32>();
                    let req = L0GcReq {
                        locator: *loc,
                        _pad0: 0,
                        part_id,
                        shard_id: shard as u16,
                        _pad1: 0,
                        expect_slab_blk: dir,
                        expect_pd_blk: INVALID_BLOCK_NUMBER,
                        _pad2: 0,
                        rec,
                        rec_bytes,
                        _pad3: [0; 5],
                    };
                    result = sift_l0_gc_submit(
                        t,
                        (&raw const req).cast(),
                        sift_l0_shard_apply_cb as *const c_void,
                        (c as *mut L0ShardCtx).cast(),
                    );
                    if result == SIFT_L0_GC_NO_PAGES {
                        sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast())?;
                    } else if result == SIFT_L0_GC_APPLIED {
                        *applied += 1;
                        sift_pg_base::guard::write_opt(committed, true);
                    } else {
                        break;
                    }
                }
                Ok(result)
            },
        )
    }
}
unsafe extern "C" fn sift_l0_shard_apply_cb(ctx: *mut c_void, items: *const *mut c_void, n: u32) {
    unsafe { pg_global::result(|| sift_r3_l0_shard_apply(ctx, items, n)) };
}
