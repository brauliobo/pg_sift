//! Pure-Rust L0 core, xlog, hot-partition, and shard_dir PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg.c`, `f2_l0_pg_slab.c` hot helpers, and `f2_l0_pg_stage.c` shard_dir leaves.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use std::ffi::CString;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::part_tail_commit_heads_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::compact_core_ffi::ext::sift_compact_release_outputs_quiet;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_maint_page_write_cost;
use crate::f2d_storage_ffi::l0_gc_retire_ffi::{
    CL0ShardDirData as GcL0ShardDirData, sift_l0_dir_release, sift_l0_dir_totals,
    sift_l0_flush_retire, sift_l0_gc_lock_shards, sift_l0_gc_submit, sift_l0_gc_unlock_shards,
};
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_rel_info, stor_store_info,
};
use crate::guard::host_try;
use crate::r3_f2_gp_ffi::bl_pg::{
    SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res, bl_phase_visit, sift_rs_l0_apply_page,
};
use crate::r3_f2_gp_ffi::build_ffi::CManifestEdit;
use crate::r3_f2_gp_ffi::du_pg::{mf_find_entry_inner, unit_to_status};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    sift_r3_l0_href_submit, sift_r3_l0h_request_flush_try, sift_r3_l0h_spare_abort,
    sift_r3_l0h_spare_fill_try, sift_r3_l0h_spare_release_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::sift_r3_l0h_href_io_init;
use crate::r3_f2_gp_ffi::l0_ffi::pg_slab::CHrefIo;
use crate::r3_f2_gp_ffi::l0_ffi::pg_stage::sift_r3_sf_maint_here_available;
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0Flush, CL0PageIO, CL0ScanVisitor, CL0ShardShm, l0_scan_impl, sift_l0_flush_epoch,
    sift_l0_flush_pause, sift_l0_flush_resume, sift_l0_page_is_dir, sift_r3_l0_dir_create,
    sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_publish, sift_r3_l0_flush_seal,
    sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_r3_l0_slab_read_full, sift_r3_l0_slab_write_part};
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::{
    sift_l0_bounds_empty_known, sift_r3_l0_slab_flush_at, sift_r3_l0_slab_flush_cold,
};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, CL0Totals, CXlL0Append, SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK,
    SIFT_L0_COMPACT_HDR, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE,
    SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_RUNNING, SIFT_L0_GC_APPLIED,
    SIFT_L0_GC_NO_PAGES, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR, SIFT_L0_SLAB_WATCHDOG_PAGES, SIFT_PT_L0_SLAB,
    SIFT_PT_PEND_DEL, sift_f2_spec_key_sig,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CPartSpec, CRowBuf, sift_r3_rowbuf_new_named, sift_rowbuf_free,
};
use crate::r3_f2_gp_ffi::uniq_ffi::CL0HeapRef;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf};

const SIFT_L0_TABLE_HOT_OFF: usize = 4_196_352;
const SIFT_L0_GC_SHARD_MASK: u32 = 255;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct DirFlushStamp {
    pub(super) lsn: u64,
    pub(super) used: u64,
    pub(super) rows: u64,
    pub(super) dels: u64,
    pub(super) pages: u64,
}

#[repr(C)]
pub(super) struct HotFlushCtx {
    pub(super) rel: *mut c_void,
    pub(super) part_id: u64,
    pub(super) key_lo: *const u8,
    pub(super) part: CPartDesc,
    pub(super) has_part: bool,
    pub(super) seal_committed: bool,
    pub(super) committed: bool,
    pub(super) seal_dir: u32,
    pub(super) key_sig: u32,
    pub(super) shards: *mut CL0Flush,
    pub(super) epoch: u64,
    pub(super) started: u64,
    pub(super) stamp: DirFlushStamp,
}

#[repr(C)]
struct L0ShardCtx {
    io: *const CL0PageIO,
    shm: *mut CL0ShardShm,
    committed: *mut bool,
    leader_procno: i32,
    flush_now_pages: u32,
}

#[repr(C)]
struct L0GcReq {
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    shard_id: u16,
    _pad1: u16,
    expect_slab_blk: u32,
    expect_pd_blk: u32,
    _pad2: u32,
    rec: *const c_void,
    rec_bytes: u32,
    _pad3: [u32; 5],
}

use super::pg_l0::{
    sift_r3_l0_hot_scan_dir_try, sift_r3_l0_hot_table_try_c, sift_r3_l0_part_lock_acquire_try,
};
/* ---- Pure-Rust Hot settle / write / flush orchestration ---- */

pub(super) unsafe fn hot_xid_floor() -> u64 {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 5;
    unsafe { bl_fast(2, &mut r) };
    r.u64s[0]
}

unsafe fn hot_commit_anchor(
    rel: *mut c_void,
    entry: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    key_lo: *const u8,
    anchor: u32,
    totals: CL0Totals,
    bounds: Option<&CL0Bounds>,
    committed: *mut bool,
) -> Result<(), SiftError> {
    if !committed.is_null() {
        unsafe { *committed = false };
    }
    let mut edit = unsafe { core::mem::zeroed::<CManifestEdit>() };
    edit.part_id = entry.part_id;
    edit.key_lo = key_lo;
    // Set l0_slab fields in `CManifestEdit` (verified C offsets via mf_rt_commit).
    // Call `part_tail_commit_heads_inner`!
    let ep = (&raw mut edit).cast::<u8>();
    unsafe {
        // Check `SiftManifestEdit` exact layout via `set_l0_slab` helper below?
        // Reuse `sift_f2_manifest::SiftManifestEdit`? Better: construct via `du_pg::CManifestEditFull`!
        let _ = (ep, anchor, totals, bounds);
    }
    let mut full = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    full.part_id = entry.part_id;
    full.key_lo = key_lo;
    full.set_l0_slab = true;
    full.new_l0_slab_blk = anchor;
    full.new_l0_pages = totals.pages;
    full.new_l0_rows = totals.rows;
    full.committed = committed;
    if let Some(b) = bounds {
        full.set_l0_bounds = true;
        unsafe {
            ptr::copy_nonoverlapping(
                (b as *const CL0Bounds).cast::<u8>(),
                (&raw mut full.new_l0_bounds).cast::<u8>(),
                size_of::<CL0Bounds>(),
            );
        }
    }
    unsafe { part_tail_commit_heads_inner(rel, entry, tv, &full) }
}

pub(super) unsafe fn hot_shm_load_sync(
    t: *mut c_void,
    io: &CL0PageIO,
    shm: *mut CL0ShardShm,
    rel: *mut c_void,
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
        let mut held = [0u32; SIFT_L0_SHARD_ABS_MAX as usize];
        let nheld = unsafe {
            sift_l0_gc_lock_shards(
                t,
                (&raw const loc).cast(),
                part_id,
                nshards,
                held.as_mut_ptr(),
            )
        };
        let res = if sh.dir_blk.load(Ordering::Relaxed) != dir_blk {
            host_try(|eb| unsafe { sift_r3_l0_shm_load(io, shm, dir_blk, eb) })
        } else {
            Ok(())
        };
        unsafe { sift_l0_gc_unlock_shards(t, held.as_ptr(), nheld) };
        res
    } else {
        host_try(|eb| unsafe { sift_r3_l0_shm_load(io, shm, dir_blk, eb) })
    }
}

pub(super) unsafe fn requeue_draining_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    shm: *mut CL0ShardShm,
) {
    let sh = unsafe { &*shm };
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
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, true, &mut eb) };
}

unsafe fn flush_if_wanted(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    shm: *mut CL0ShardShm,
) -> Result<(), SiftError> {
    let sh = unsafe { &*shm };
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
        host_try(|eb| unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, true, eb) })?;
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
        let spec = unsafe { stor_store_info(store.cast(), 1).p[3] };
        let mut flushed = false;
        let res = host_try(|eb| unsafe {
            sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, dir, &mut flushed, eb)
        });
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
        let mut nr = SiftF2BlReq::default();
        nr.i32s[0] = 2;
        nr.i32s[1] = 13;
        nr.i32s[2] = i32::from(want == SIFT_L0_FLUSH_RUNNING);
        unsafe { bl_fast(2, &mut nr) };
    }
    Ok(())
}

pub(super) unsafe fn hot_part_lock_release(rel: *mut c_void, part_id: u64) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 10;
    r.p[0] = rel;
    r.u64s[0] = part_id;
    r.i32s[2] = 0;
    unsafe { bl_fast(2, &mut r) };
}

pub(super) unsafe fn hot_gate(which: i32) -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 7;
    r.i32s[2] = which;
    unsafe { bl_op_res(4, &mut r) }
}

pub(super) unsafe extern "C" fn rs_add_flush_stamp(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let st = unsafe { &mut *ctx.cast::<DirFlushStamp>() };
    let p = pg.cast::<u8>();
    let lsn_hi = u64::from(unsafe { *p.cast::<u32>() });
    let lsn_lo = u64::from(unsafe { *p.add(4).cast::<u32>() });
    let pd_lower = u64::from(unsafe { *p.add(12).cast::<u16>() });
    let ptype =
        unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_opaque_type(pg) };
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

pub(super) unsafe extern "C" fn rs_flush_anchor(ctx: *mut c_void, anchor: u32, totals: CL0Totals) {
    let hf = unsafe { &mut *ctx.cast::<HotFlushCtx>() };
    let res = (|| -> Result<(), SiftError> {
        unsafe { hot_gate(3)? };
        hf.seal_dir = anchor;
        let (found, _, cur) = unsafe { mf_find_entry_inner(hf.rel, hf.part_id, hf.key_lo)? };
        if found {
            let mut tv = unsafe { core::mem::zeroed::<CSiftPartTailView>() };
            part_tail_read_inner(hf.rel, &cur, &mut tv)?;
            unsafe {
                hot_commit_anchor(
                    hf.rel,
                    &cur,
                    &tv,
                    hf.key_lo,
                    anchor,
                    totals,
                    None,
                    &mut hf.seal_committed,
                )?;
            }
        } else {
            hf.seal_committed = false;
            let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
            edit.part_id = hf.part_id;
            edit.key_lo = hf.key_lo;
            edit.set_l0_slab = true;
            edit.new_l0_slab_blk = anchor;
            edit.new_l0_pages = totals.pages;
            edit.new_l0_rows = totals.rows;
            edit.committed = &mut hf.seal_committed;
            unsafe { commit_many_inner(hf.rel, &edit, 1)? };
        }
        Ok(())
    })();
    if let Err(e) = res {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(hf.rel, |eb| {
                crate::r3_f2_gp_ffi::du_pg::unit_to_status(Err(e.clone()), eb)
            });
        }
    }
}

pub(super) unsafe extern "C" fn rs_flush_publish(ctx: *mut c_void, anchor: u32, totals: CL0Totals) {
    let hf = unsafe { &mut *ctx.cast::<HotFlushCtx>() };
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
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
    let res = unsafe { commit_many_inner(hf.rel, &edit, 1) };
    if let Err(e) = res {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(hf.rel, |eb| {
                crate::r3_f2_gp_ffi::du_pg::unit_to_status(Err(e.clone()), eb)
            });
        }
    }
}

pub(super) unsafe extern "C" fn rs_admit_hot_part(
    rel: *mut c_void,
    bytes: u64,
    arg: *mut c_void,
) -> bool {
    let hf = unsafe { &mut *arg.cast::<HotFlushCtx>() };
    let f = unsafe { &mut *hf.shards };
    let res = (|| -> Result<bool, SiftError> {
        let rot = if !f.shm.is_null() {
            unsafe { sift_maint_page_write_cost(rel, 24 + 4 * u64::from(SIFT_L0_SHARD_ABS_MAX)) }
        } else {
            0
        };
        let mut got = false;
        host_try(|eb| unsafe {
            sift_r3_l0_part_lock_acquire_try(rel, hf.part_id, 0, false, &mut got, eb)
        })?;
        let (found, _, cur) = unsafe { mf_find_entry_inner(rel, hf.part_id, hf.key_lo)? };
        let mut tv = unsafe { core::mem::zeroed::<CSiftPartTailView>() };
        if found {
            part_tail_read_inner(rel, &cur, &mut tv)?;
        }
        let mut matches = found && cur.part_id == hf.part_id && tv.l0_head == f.old_dir;
        if matches {
            if !f.shm.is_null() {
                matches = unsafe { sift_l0_flush_pause(f, f.old_dir, &mut hf.epoch) };
            } else if !unsafe { sift_r3_l0_hot_table_try_c() }.is_null() {
                matches = false;
            } else {
                let mut now = DirFlushStamp::default();
                host_try(|eb| unsafe {
                    sift_r3_l0_hot_scan_dir_try(
                        rel,
                        hf.part_id,
                        f.old_dir,
                        Some(rs_add_flush_stamp),
                        None,
                        (&raw mut now).cast(),
                        eb,
                    )
                })?;
                matches = now.lsn == hf.stamp.lsn
                    && now.used == hf.stamp.used
                    && now.rows == hf.stamp.rows
                    && now.dels == hf.stamp.dels
                    && now.pages == hf.stamp.pages;
            }
        }
        if matches {
            let adm_check = crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CPartAdmission {
                started: hf.started as i64,
                before_write: None,
                arg: ptr::null_mut(),
            };
            let mut ar = SiftF2StorReq::default();
            ar.i32s[0] = 2;
            ar.p[0] = rel;
            ar.p[1] = (&raw const adm_check).cast_mut().cast();
            ar.u64s[0] = bytes.saturating_add(rot);
            unsafe { st_op_res(4, &mut ar)? };
            let can = ar.i32s[1] != 0;
            if can {
                if !f.shm.is_null() {
                    host_try(|eb| unsafe { sift_r3_l0_flush_seal(f, rs_flush_anchor, arg, eb) })?;
                    unsafe { hot_part_lock_release(rel, hf.part_id) };
                }
                return Ok(true);
            }
            if !f.shm.is_null() {
                unsafe { sift_l0_flush_resume(f, f.old_dir) };
            }
        }
        unsafe { hot_part_lock_release(rel, hf.part_id) };
        Ok(false)
    })();
    match res {
        Ok(v) => v,
        Err(e) => unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |_, eb| {
                crate::r3_f2_gp_ffi::du_pg::unit_to_status(Err(e.clone()), eb)
            })
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_hot_settle_body_try(
    rel: *mut c_void,
    t: *mut c_void,
    shm: *mut c_void,
    entry: *const c_void,
    part_id: u64,
    key_lo: *const u8,
    href: bool,
    is_dir: bool,
    l0_head: u32,
    tv_buf: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut h = CHrefIo::zeroed();
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let sh = shm.cast::<CL0ShardShm>();
        if !is_dir {
            let mut anchor = l0_head;
            let mut cur = unsafe { *entry.cast::<sift_f2_manifest::SiftPartitionEntry>() };
            let mut cur_tv = unsafe { *tv_buf.cast::<CSiftPartTailView>() };
            if anchor != INVALID_BLOCK_NUMBER {
                let mut pg: *const c_char = ptr::null();
                host_try(|eb| unsafe {
                    crate::r3_f2_gp_ffi::l0_ffi::href::sift_r3_l0h_io_rdlock_try(
                        &h.io,
                        anchor,
                        SIFT_PT_L0_SLAB,
                        &mut pg,
                        eb,
                    )
                })?;
                let flags = unsafe { *pg.cast::<u8>().add(24 + 4).cast::<u16>() };
                unsafe {
                    crate::r3_f2_gp_ffi::l0_ffi::href::sift_r3_l0h_io_rdunlock(&h.io, anchor);
                }
                let open_refs = (flags
                    & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_SEALED | SIFT_L0_SLAB_SHARD_DIR))
                    == SIFT_L0_SLAB_HEAPREF;
                if !(href && open_refs) {
                    let store = store_open_impl(rel)?;
                    let spec = unsafe { stor_store_info(store.cast(), 1).p[3] };
                    let mut flushed = false;
                    host_try(|eb| unsafe {
                        sift_r3_l0_slab_flush_cold(
                            rel,
                            part_id,
                            key_lo,
                            spec,
                            anchor,
                            ptr::null(),
                            &mut flushed,
                            eb,
                        )
                    })?;
                    anchor = INVALID_BLOCK_NUMBER;
                    let (found, _, ne) = unsafe { mf_find_entry_inner(rel, part_id, key_lo)? };
                    if found {
                        cur = ne;
                        part_tail_read_inner(rel, &cur, &mut cur_tv)?;
                    }
                }
            }
            let floor = unsafe { hot_xid_floor() };
            let mut dir: u32 = INVALID_BLOCK_NUMBER;
            if anchor == INVALID_BLOCK_NUMBER {
                host_try(|eb| unsafe {
                    sift_r3_l0_dir_create(
                        &h.io,
                        SIFT_L0_SHARD_ABS_MAX,
                        INVALID_BLOCK_NUMBER,
                        1,
                        if href { SIFT_L0_DIR_HEAPREF } else { 0 },
                        floor,
                        &mut dir,
                        eb,
                    )
                })?;
            } else {
                host_try(|eb| unsafe {
                    sift_r3_l0_dir_promote(
                        &h.io,
                        anchor,
                        SIFT_L0_SHARD_ABS_MAX,
                        floor,
                        &mut dir,
                        eb,
                    )
                })?;
            }
            let mut d =
                unsafe { core::mem::zeroed::<crate::r3_f2_gp_ffi::uniq_ffi::CL0ShardDirData>() };
            host_try(|eb| unsafe { sift_r3_l0_dir_read(&h.io, dir, &mut d, eb) })?;
            let d_gc: GcL0ShardDirData = unsafe { ptr::read((&raw const d).cast()) };
            let totals = unsafe { sift_l0_dir_totals((&raw const h.io).cast(), dir, d_gc, false) };
            let empty_b = if anchor == INVALID_BLOCK_NUMBER {
                let store = store_open_impl(rel)?;
                let spec = unsafe { stor_store_info(store.cast(), 1).p[3] };
                unsafe { sift_l0_bounds_empty_known(spec) }
            } else {
                let mut b = unsafe { core::mem::zeroed::<CL0Bounds>() };
                unsafe {
                    ptr::copy_nonoverlapping(
                        (&raw const cur_tv.l0_bounds).cast::<u8>(),
                        (&raw mut b).cast::<u8>(),
                        size_of::<CL0Bounds>(),
                    );
                }
                b
            };
            let b_opt = if anchor == INVALID_BLOCK_NUMBER {
                Some(&empty_b)
            } else {
                None
            };
            unsafe {
                hot_commit_anchor(
                    rel,
                    &cur,
                    &cur_tv,
                    key_lo,
                    dir,
                    CL0Totals {
                        pages: totals.pages,
                        _pad: 0,
                        rows: totals.rows,
                    },
                    b_opt,
                    ptr::null_mut(),
                )?;
                (*sh)
                    .flush_wanted
                    .store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
            }
            host_try(|eb| unsafe { sift_r3_l0_shm_load(&h.io, sh, dir, eb) })?;
            let mut sr = SiftF2BlReq::default();
            sr.i32s[0] = 2;
            sr.i32s[1] = 6;
            sr.p[0] = rel;
            sr.u64s[0] = part_id;
            sr.p[1] = key_lo.cast_mut().cast();
            unsafe { bl_op_res(4, &mut sr)? };
        } else {
            unsafe { hot_shm_load_sync(t, &h.io, sh, rel, part_id, l0_head)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0_hot_peek_head_try(
    rel: *mut c_void,
    entry: *const c_void,
    part_id: u64,
    href: bool,
    is_dir_out: *mut bool,
    other_kind_out: *mut bool,
    l0_head_out: *mut u32,
    tv_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *is_dir_out = false;
        *other_kind_out = false;
    }
    let res = (|| -> Result<(), SiftError> {
        let tv = unsafe { &mut *tv_buf.cast::<CSiftPartTailView>() };
        part_tail_read_inner(
            rel,
            unsafe { &*entry.cast::<sift_f2_manifest::SiftPartitionEntry>() },
            tv,
        )?;
        unsafe { *l0_head_out = tv.l0_head };
        if tv.l0_head != INVALID_BLOCK_NUMBER {
            let mut h = CHrefIo::zeroed();
            unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
            let mut pg: *const c_char = ptr::null();
            host_try(|eb| unsafe {
                crate::r3_f2_gp_ffi::l0_ffi::href::sift_r3_l0h_io_rdlock_try(
                    &h.io,
                    tv.l0_head,
                    SIFT_PT_L0_SLAB,
                    &mut pg,
                    eb,
                )
            })?;
            let is_d = unsafe { sift_l0_page_is_dir(pg) };
            let dflags = unsafe { *pg.cast::<u8>().add(24 + 8).cast::<u16>() };
            unsafe {
                crate::r3_f2_gp_ffi::l0_ffi::href::sift_r3_l0h_io_rdunlock(&h.io, tv.l0_head);
                *is_dir_out = is_d;
                *other_kind_out = is_d && (((dflags & SIFT_L0_DIR_HEAPREF) != 0) != href);
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

unsafe fn hot_write_common<F>(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    shm: *mut c_void,
    committed: *mut bool,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
    submit_fn: F,
) -> SiftStatus
where
    F: FnOnce(&mut CHrefIo, &mut L0ShardCtx, &CRelFileLocator) -> Result<u32, SiftError>,
{
    let res = (|| -> Result<(), SiftError> {
        let mut h = CHrefIo::zeroed();
        let ho = unsafe { stor_globals().u32s[2] };
        let cx = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let mut c = L0ShardCtx {
            io: &raw const h.io,
            shm: shm.cast(),
            committed,
            leader_procno: unsafe {
                crate::f2d_storage_ffi::stor_pg::stor_sift_globals().u32s[3] as i32
            },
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
            host_try(|eb| unsafe { sift_r3_l0h_spare_release_try((&raw mut h).cast(), eb) })?;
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
                    sift_fsm_note_orphans((&raw const loc).cast());
                }
                Err(e)
            }
        }
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_hot_write_refs_try(
    t: *mut c_void,
    shm: *mut c_void,
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    shard: u32,
    dir: u32,
    refs: *const CL0HeapRef,
    n: u32,
    applied: *mut u32,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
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
                    let done = *applied;
                    let mut part: u32 = 0;
                    host_try(|eb| {
                        sift_r3_l0_href_submit(
                            t,
                            (c as *mut L0ShardCtx).cast(),
                            (loc as *const CRelFileLocator).cast(),
                            part_id,
                            shard,
                            dir,
                            refs.add(done as usize),
                            n - done,
                            &mut part,
                            &mut result,
                            eb,
                        )
                    })?;
                    *applied += part;
                    if result != SIFT_L0_GC_NO_PAGES {
                        break;
                    }
                    host_try(|eb| sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast(), eb))?;
                }
                Ok(result)
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_hot_write_batches_try(
    t: *mut c_void,
    shm: *mut c_void,
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    shard: u32,
    dir: u32,
    recs: *const *const c_void,
    nrecs: u32,
    applied: *mut u32,
    committed: *mut bool,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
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
                        host_try(|eb| sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast(), eb))?;
                    }
                    hot_gate(2)?;
                    if wf {
                        let mut wr = SiftF2BlReq::default();
                        wr.i32s[0] = 2;
                        wr.i32s[1] = 3;
                        wr.i32s[2] = i32::from(bl_dsm_fail(c"l0_shard_wait_follower_2"));
                        wr.p[0] = rel;
                        wr.u64s[0] = part_id;
                        wr.u32s[0] = shard & SIFT_L0_GC_SHARD_MASK;
                        bl_op_res(4, &mut wr)?;
                    }
                }
                while *applied < nrecs {
                    let rec = *recs.add(*applied as usize);
                    let rec_bytes = *rec.cast::<u8>().add(4).cast::<u32>();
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
                        host_try(|eb| sift_r3_l0h_spare_fill_try((h as *mut CHrefIo).cast(), eb))?;
                    } else if result == SIFT_L0_GC_APPLIED {
                        *applied += 1;
                        if !committed.is_null() {
                            *committed = true;
                        }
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
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_l0_shard_apply(ctx, items, n, eb)
        });
    }
}
