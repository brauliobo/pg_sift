//! Pure-Rust L0 core, xlog, hot-partition, and shard_dir PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg.c`, `f2_l0_pg_slab.c` hot helpers, and `f2_l0_pg_stage.c` shard_dir leaves.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::manifest::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf_io::CSiftManifestEdit;
use crate::f2::manifest::mf_rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl_pg::{SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op};
use crate::f2::storage::build::du_pg::unit_to_status;
use crate::f2::storage::compact::exec_core::part_io::sift_compact_release_outputs_quiet;
use crate::f2::storage::l0::gc_retire::{sift_l0_dir_release, sift_l0_flush_retire};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_io_init;
use crate::f2::storage::l0::ops::pg_slab::CHrefIo;
use crate::f2::storage::l0::ops::pg_stage::sift_r3_sf_maint_here_available;
use crate::f2::storage::l0::ops::shard_dir::{
    CL0Flush, CL0ShardShm, sift_l0_flush_epoch, sift_r3_l0_flush_publish, sift_r3_l0_flush_seal,
};
use crate::f2::storage::l0::ops::slab::{sift_r3_l0_slab_read_full, sift_r3_l0_slab_write_part};
use crate::f2::storage::l0::ops::{
    SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_WATCHDOG_PAGES, sift_f2_spec_key_sig,
};
use crate::f2::storage::l0::rowbuf::{CRowBuf, sift_r3_rowbuf_new_named, sift_rowbuf_free};
use crate::f2::storage::root::stor_pg::stor_rel_info;
use crate::guard::host_try;

use super::pg_l0::{sift_r3_l0_hot_scan_dir_try, sift_r3_l0_part_lock_acquire_try};
use super::pg_l0_hot::{
    DirFlushStamp, HotFlushCtx, hot_gate, hot_part_lock_release, hot_shm_load_sync, hot_xid_floor,
    requeue_draining_flush, rs_add_flush_stamp, rs_admit_hot_part, rs_flush_anchor,
    rs_flush_publish,
};
unsafe fn hot_flush_commit_clear(rel: *mut c_void, hf: &mut HotFlushCtx) -> Result<(), SiftError> {
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = hf.part_id;
    edit.key_lo = hf.key_lo;
    edit.set_l0_slab = true;
    edit.new_l0_slab_blk = INVALID_BLOCK_NUMBER;
    edit.add_parts = (&raw const hf.part).cast();
    edit.nadd = i32::from(hf.has_part);
    edit.key_sig = hf.key_sig;
    edit.committed = &mut hf.committed;
    commit_many_inner(rel, &edit, 1).map(|_| ())
}

unsafe fn hot_flush_read_write_part(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    spec: *const c_void,
    rb: &mut *mut CRowBuf,
    part: &mut CPartDesc,
    adm_ptr: *const c_void,
    budgeted_gate: bool,
) -> Result<bool, SiftError> {
    host_try(|eb| unsafe {
        sift_r3_rowbuf_new_named(spec.cast(), c"sift f2 rowbuf".as_ptr(), rb, eb)
    })?;
    let mut dummy_ok = false;
    host_try(|eb| unsafe {
        sift_r3_l0_slab_read_full(
            rel,
            part_id,
            anchor,
            (*rb).cast(),
            spec,
            ptr::null_mut(),
            0,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dummy_ok,
            eb,
        )
    })?;
    if budgeted_gate {
        unsafe { hot_gate(1)? };
    }
    let mut adm = false;
    host_try(|eb| unsafe {
        sift_r3_l0_slab_write_part(
            rel,
            part_id,
            spec,
            (*rb).cast(),
            part,
            adm_ptr.cast(),
            &mut adm,
            eb,
        )
    })?;
    Ok(adm)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_hot_flush_body_try(
    t: *mut c_void,
    shm: *mut c_void,
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    anchor: u32,
    started: *const u64,
    admitted_out: *mut bool,
    has_part_out: *mut bool,
    part_out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *admitted_out = false;
        *has_part_out = false;
    }
    let res = (|| -> Result<(), SiftError> {
        let mut hf = HotFlushCtx {
            rel,
            part_id,
            key_lo,
            part: unsafe { core::mem::zeroed() },
            has_part: false,
            seal_committed: false,
            committed: false,
            seal_dir: INVALID_BLOCK_NUMBER,
            key_sig: unsafe { sift_f2_spec_key_sig(spec.cast()) },
            shards: ptr::null_mut(),
            epoch: 0,
            started: if started.is_null() {
                0
            } else {
                unsafe { *started }
            },
            stamp: DirFlushStamp::default(),
        };
        let mut h = CHrefIo::zeroed();
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32) };
        let old_cx = unsafe { sift_r3_mcxt_current() };
        let budgeted = !started.is_null();
        let mut loc = CRelFileLocator::default();
        unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
        let mut rb: *mut CRowBuf = ptr::null_mut();
        if shm.is_null() && !budgeted {
            let run = (|| -> Result<(), SiftError> {
                let adm = unsafe {
                    hot_flush_read_write_part(
                        rel,
                        part_id,
                        anchor,
                        spec,
                        &mut rb,
                        &mut hf.part,
                        ptr::null(),
                        false,
                    )?
                };
                unsafe { *admitted_out = adm };
                if adm {
                    hf.has_part = hf.part.header_blk != INVALID_BLOCK_NUMBER;
                    unsafe { hot_flush_commit_clear(rel, &mut hf)? };
                    unsafe { sift_l0_dir_release((&raw const h.io).cast(), anchor, true) };
                }
                Ok(())
            })();
            if let Err(e) = run {
                unsafe { sift_r3_mcxt_switch(old_cx) };
                if hf.committed {
                    unsafe { sift_l0_dir_release((&raw const h.io).cast(), anchor, true) };
                } else if hf.has_part {
                    unsafe {
                        sift_compact_release_outputs_quiet(
                            rel,
                            part_id,
                            (&raw mut hf.part).cast(),
                            1,
                        )
                    };
                }
                if !rb.is_null() {
                    unsafe { sift_rowbuf_free(rb) };
                }
                unsafe { sift_fsm_note_orphans((&raw const loc).cast()) };
                return Err(e);
            }
            if !rb.is_null() {
                unsafe { sift_rowbuf_free(rb) };
            }
        } else {
            let mut f = CL0Flush {
                io: &raw const h.io,
                gc: t,
                shm: shm.cast(),
                old_dir: anchor,
                active_dir: INVALID_BLOCK_NUMBER,
                replacement: INVALID_BLOCK_NUMBER,
                _pad0: 0,
                floor: 0,
                flush_now_pages: 0,
                _pad1: 0,
            };
            hf.shards = &raw mut f;
            let adm_cfg = crate::f2::storage::granule::part::write_abi::CPartAdmission {
                started: 0,
                before_write: Some(rs_admit_hot_part),
                arg: (&raw mut hf).cast(),
            };
            let run = (|| -> Result<(), SiftError> {
                f.floor = unsafe { hot_xid_floor() };
                if !shm.is_null() {
                    unsafe { hot_shm_load_sync(t, &h.io, shm.cast(), rel, part_id, anchor)? };
                }
                if budgeted {
                    if !shm.is_null() {
                        hf.epoch = unsafe { sift_l0_flush_epoch(&mut f) };
                    } else {
                        host_try(|eb| unsafe {
                            sift_r3_l0_hot_scan_dir_try(
                                rel,
                                part_id,
                                anchor,
                                Some(rs_add_flush_stamp),
                                None,
                                (&raw mut hf.stamp).cast(),
                                eb,
                            )
                        })?;
                    }
                } else {
                    host_try(|eb| unsafe {
                        sift_r3_l0_flush_seal(&mut f, rs_flush_anchor, (&raw mut hf).cast(), eb)
                    })?;
                }
                unsafe { hot_part_lock_release(rel, part_id) };
                if !budgeted {
                    unsafe { hot_gate(0)? };
                }
                let adm = unsafe {
                    hot_flush_read_write_part(
                        rel,
                        part_id,
                        anchor,
                        spec,
                        &mut rb,
                        &mut hf.part,
                        if budgeted {
                            (&raw const adm_cfg).cast()
                        } else {
                            ptr::null()
                        },
                        budgeted,
                    )?
                };
                unsafe { *admitted_out = adm };
                if adm {
                    hf.has_part = hf.part.header_blk != INVALID_BLOCK_NUMBER;
                    if unsafe { bl_dsm_fail(c"l0_hot_flush") } {
                        return Err(SiftError::Limit {
                            msg: "sift test: the part of a hot flush was written and its publication failed (l0_hot_flush)".to_owned(),
                            detail: String::new(),
                            hint: String::new(),
                        });
                    }
                    if !shm.is_null() {
                        let mut got = false;
                        host_try(|eb| unsafe {
                            sift_r3_l0_part_lock_acquire_try(rel, part_id, 0, false, &mut got, eb)
                        })?;
                        f.flush_now_pages = if unsafe { sift_r3_sf_maint_here_available() } {
                            SIFT_L0_SLAB_ADAPT_MAX_PAGES
                        } else {
                            SIFT_L0_SLAB_WATCHDOG_PAGES
                        };
                        let pr = host_try(|eb| unsafe {
                            sift_r3_l0_flush_publish(
                                &mut f,
                                rs_flush_publish,
                                (&raw mut hf).cast(),
                                eb,
                            )
                        });
                        unsafe { hot_part_lock_release(rel, part_id) };
                        pr?;
                        unsafe { sift_l0_flush_retire((&raw mut f).cast()) };
                    } else {
                        let pr = unsafe { hot_flush_commit_clear(rel, &mut hf) };
                        unsafe { hot_part_lock_release(rel, part_id) };
                        pr?;
                        unsafe { sift_l0_dir_release((&raw const h.io).cast(), anchor, true) };
                    }
                }
                unsafe { sift_rowbuf_free(rb) };
                rb = ptr::null_mut();
                Ok(())
            })();
            if let Err(e) = run {
                unsafe { sift_r3_mcxt_switch(old_cx) };
                if hf.has_part && !hf.committed {
                    unsafe {
                        sift_compact_release_outputs_quiet(
                            rel,
                            part_id,
                            (&raw mut hf.part).cast(),
                            1,
                        )
                    };
                }
                if !shm.is_null()
                    && !hf.committed
                    && (hf.seal_committed
                        || unsafe { (*shm.cast::<CL0ShardShm>()).dir_blk.load(Ordering::Relaxed) }
                            == INVALID_BLOCK_NUMBER)
                {
                    let target = if hf.seal_committed {
                        hf.seal_dir
                    } else {
                        anchor
                    };
                    let _ =
                        unsafe { hot_shm_load_sync(t, &h.io, shm.cast(), rel, part_id, target) };
                    if hf.seal_committed {
                        unsafe { requeue_draining_flush(rel, part_id, key_lo, shm.cast()) };
                    }
                }
                if !rb.is_null() {
                    unsafe { sift_rowbuf_free(rb) };
                }
                unsafe { sift_fsm_note_orphans((&raw const loc).cast()) };
                return Err(e);
            }
        }
        unsafe {
            *has_part_out = hf.has_part;
            *part_out = hf.part;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0_hot_flush_post_try(
    rel: *mut c_void,
    part_id: u64,
    has_part: bool,
    part_level: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut qr = crate::f2::storage::build::bl_pg::bl_req(1, 2, rel, ptr::null_mut());
    qr.u64s[0] = part_id;
    unsafe { bl_fast(2, &mut qr) };
    let mut cr = crate::f2::storage::build::bl_pg::bl_req(2, 12, qr.p[1], ptr::null_mut());
    unsafe { bl_fast(2, &mut cr) };
    if has_part {
        return unsafe {
            crate::f2::storage::build::bl_pg::bl_op_call(
                4,
                2,
                4,
                i32::from(part_level),
                rel,
                ptr::null_mut(),
                err,
            )
        };
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_l0_hot_test_fatal_try(part_id: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 5;
    r.u64s[0] = part_id;
    unsafe { bl_op(4, &mut r, err) }
}
