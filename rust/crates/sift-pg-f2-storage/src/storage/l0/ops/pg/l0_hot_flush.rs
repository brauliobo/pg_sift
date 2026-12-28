use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl::{SiftF2BlReq, bl_dsm_fail, bl_fast};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::compact::runner::part_io::sift_compact_release_outputs_quiet;
use crate::f2::storage::l0::gc_retire::{sift_l0_dir_release, sift_l0_flush_retire};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0h_href_io_init;
use crate::f2::storage::l0::ops::pg::slab::CHrefIo;
use crate::f2::storage::l0::ops::pg::stage::sift_r3_sf_maint_here_available;
use crate::f2::storage::l0::ops::shard_dir::{
    CL0Flush, CL0ShardShm, sift_l0_flush_epoch, sift_r3_l0_flush_publish, sift_r3_l0_flush_seal,
};
use crate::f2::storage::l0::ops::slab::{
    SiftR3L0SlabReadFullArgs, sift_r3_l0_slab_read_full, sift_r3_l0_slab_write_part,
};
use crate::f2::storage::l0::ops::{
    SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_WATCHDOG_PAGES, sift_f2_spec_key_sig,
};
use crate::f2::storage::l0::rowbuf::{CRowBuf, sift_r3_rowbuf_new_named, sift_rowbuf_free};
use crate::f2::storage::root::stor::stor_rel_info;
use crate::storage::l0::ops::pg::l0::{
    sift_r3_l0_hot_scan_dir_try, sift_r3_l0_part_lock_acquire_try,
};
use crate::storage::l0::ops::pg::l0_hot::{
    DirFlushStamp, HotFlushCtx, hot_gate, hot_part_lock_release, hot_shm_load_sync, hot_xid_floor,
    requeue_draining_flush, rs_add_flush_stamp, rs_admit_hot_part, rs_flush_anchor,
    rs_flush_publish,
};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
unsafe fn hot_flush_commit_clear(rel: *mut HostRel, hf: &mut HotFlushCtx) -> Result<(), SiftError> {
    let mut edit = <CSiftManifestEdit as FromZeros>::new_zeroed();
    edit.part_id = hf.part_id;
    edit.key_lo = hf.key_lo;
    edit.set_l0_slab = true;
    edit.new_l0_slab_blk = INVALID_BLOCK_NUMBER;
    edit.add_parts = (&raw const hf.part).cast();
    edit.nadd = i32::from(hf.has_part);
    edit.key_sig = hf.key_sig;
    edit.committed = &mut hf.committed;
    manifest_commit_inner(rel, &edit).map(|_| ())
}
struct HotFlushReadWritePartArgs<'a0, 'a1> {
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    rb: &'a0 mut *mut CRowBuf,
    part: &'a1 mut CPartDesc,
    adm_ptr: *const c_void,
    budgeted_gate: bool,
}
unsafe fn hot_flush_read_write_part(
    HotFlushReadWritePartArgs {
        rel,
        part_id,
        anchor,
        spec,
        rb,
        part,
        adm_ptr,
        budgeted_gate,
    }: HotFlushReadWritePartArgs<'_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_r3_rowbuf_new_named(
            spec.cast(),
            c"sift f2 rowbuf".as_ptr(),
            rb
        ))?;
        let _dummy_ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_l0_slab_read_full(
                rel,
                part_id,
                anchor,
                (*rb).cast(),
                spec,
                ptr::null_mut(),
                SiftR3L0SlabReadFullArgs {
                    tid: 0,
                    want_cols: ptr::null(),
                    pages: ptr::null_mut(),
                    npages: ptr::null_mut(),
                    out: output,
                    err: eb,
                },
            )
        })?;
        if budgeted_gate {
            hot_gate(1)?;
        }
        let mut adm = false;
        sift_r3_l0_slab_write_part(
            rel,
            part_id,
            spec,
            (*rb).cast(),
            part,
            adm_ptr.cast(),
            &mut adm,
        )?;
        Ok(adm)
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotFlushBodyTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub anchor: u32,
    pub started: *const u64,
    pub admitted_out: &'a0 mut bool,
    pub has_part_out: &'a1 mut bool,
    pub part_out: &'a2 mut CPartDesc,
    pub err: &'a3 mut SiftErrBuf,
}
impl<'a0, 'a1, 'a2, 'a3> SiftR3L0HotFlushBodyTryArgs<'a0, 'a1, 'a2, 'a3> {
    #[inline(always)]
    pub fn new(
        anchor: u32,
        started: *const u64,
        admitted_out: &'a0 mut bool,
        has_part_out: &'a1 mut bool,
        part_out: &'a2 mut CPartDesc,
        err: &'a3 mut SiftErrBuf,
    ) -> Self {
        Self {
            anchor,
            started,
            admitted_out,
            has_part_out,
            part_out,
            err,
        }
    }
}

pub unsafe fn sift_r3_l0_hot_flush_body_try(
    t: *mut c_void,
    shm: *mut c_void,
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    SiftR3L0HotFlushBodyTryArgs {
        anchor,
        started,
        admitted_out,
        has_part_out,
        part_out,
        err,
    }: SiftR3L0HotFlushBodyTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *admitted_out = false;
        *has_part_out = false;
        let res = (|| -> Result<(), SiftError> {
            let mut hf = HotFlushCtx {
                rel,
                part_id,
                key_lo,
                part: FromZeros::new_zeroed(),
                has_part: false,
                seal_committed: false,
                committed: false,
                seal_dir: INVALID_BLOCK_NUMBER,
                key_sig: sift_f2_spec_key_sig(spec),
                shards: ptr::null_mut(),
                epoch: 0,
                started: if started.is_null() { 0 } else { *started },
                stamp: DirFlushStamp::default(),
            };
            let mut h = CHrefIo::zero();
            sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, part_id as u32);
            let old_cx = sift_r3_mcxt_current();
            let budgeted = !started.is_null();
            let mut loc = CRelFileLocator::default();
            stor_rel_info(rel, (&raw mut loc).cast());
            let mut rb = ptr::null_mut();
            if shm.is_null() && !budgeted {
                let run = (|| -> Result<(), SiftError> {
                    let adm = hot_flush_read_write_part(HotFlushReadWritePartArgs {
                        rel,
                        part_id,
                        anchor,
                        spec,
                        rb: &mut rb,
                        part: &mut hf.part,
                        adm_ptr: ptr::null(),
                        budgeted_gate: false,
                    })?;
                    *admitted_out = adm;
                    if adm {
                        hf.has_part = hf.part.header_blk != INVALID_BLOCK_NUMBER;
                        hot_flush_commit_clear(rel, &mut hf)?;
                        sift_l0_dir_release((&raw const h.io).cast(), anchor, true);
                    }
                    Ok(())
                })();
                if let Err(e) = run {
                    sift_r3_mcxt_switch(old_cx);
                    if hf.committed {
                        sift_l0_dir_release((&raw const h.io).cast(), anchor, true);
                    } else if hf.has_part {
                        sift_compact_release_outputs_quiet(
                            rel,
                            part_id,
                            (&raw mut hf.part).cast(),
                            1,
                        );
                    }
                    if !rb.is_null() {
                        sift_rowbuf_free(rb);
                    }
                    sift_fsm_note_orphans((&raw const loc));
                    return Err(e);
                }
                if !rb.is_null() {
                    sift_rowbuf_free(rb);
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
                    f.floor = hot_xid_floor();
                    if !shm.is_null() {
                        hot_shm_load_sync(t, &h.io, shm.cast(), rel, part_id, anchor)?;
                    }
                    if budgeted {
                        if !shm.is_null() {
                            hf.epoch = sift_l0_flush_epoch(&mut f);
                        } else {
                            sift_r3_l0_hot_scan_dir_try(
                                rel,
                                part_id,
                                anchor,
                                Some(rs_add_flush_stamp),
                                None,
                                (&raw mut hf.stamp).cast(),
                            )?;
                        }
                    } else {
                        sift_r3_l0_flush_seal(&mut f, rs_flush_anchor, (&raw mut hf).cast())?;
                    }
                    hot_part_lock_release(rel, part_id);
                    if !budgeted {
                        hot_gate(0)?;
                    }
                    let adm = hot_flush_read_write_part(HotFlushReadWritePartArgs {
                        rel,
                        part_id,
                        anchor,
                        spec,
                        rb: &mut rb,
                        part: &mut hf.part,
                        adm_ptr: if budgeted {
                            (&raw const adm_cfg).cast()
                        } else {
                            ptr::null()
                        },
                        budgeted_gate: budgeted,
                    })?;
                    *admitted_out = adm;
                    if adm {
                        hf.has_part = hf.part.header_blk != INVALID_BLOCK_NUMBER;
                        if bl_dsm_fail(c"l0_hot_flush") {
                            return Err(SiftError::limit(
                                "sift test: the part of a hot flush was written and its publication failed (l0_hot_flush)",
                                "Reset sift.test_dsm_fail.",
                            ));
                        }
                        if !shm.is_null() {
                            let _got = sift_pg_base::guard::host_out(false, |output, eb| {
                                sift_r3_l0_part_lock_acquire_try(rel, part_id, 0, false, output, eb)
                            })?;
                            f.flush_now_pages = if sift_r3_sf_maint_here_available() {
                                SIFT_L0_SLAB_ADAPT_MAX_PAGES
                            } else {
                                SIFT_L0_SLAB_WATCHDOG_PAGES
                            };
                            let pr = sift_r3_l0_flush_publish(
                                &mut f,
                                rs_flush_publish,
                                (&raw mut hf).cast(),
                            );
                            hot_part_lock_release(rel, part_id);
                            pr?;
                            sift_l0_flush_retire((&raw mut f).cast());
                        } else {
                            let pr = hot_flush_commit_clear(rel, &mut hf);
                            hot_part_lock_release(rel, part_id);
                            pr?;
                            sift_l0_dir_release((&raw const h.io).cast(), anchor, true);
                        }
                    }
                    sift_rowbuf_free(rb);
                    rb = ptr::null_mut();
                    Ok(())
                })();
                if let Err(e) = run {
                    sift_r3_mcxt_switch(old_cx);
                    if hf.has_part && !hf.committed {
                        sift_compact_release_outputs_quiet(
                            rel,
                            part_id,
                            (&raw mut hf.part).cast(),
                            1,
                        );
                    }
                    if !shm.is_null()
                        && !hf.committed
                        && (hf.seal_committed
                            || (*shm.cast::<CL0ShardShm>()).dir_blk.load(Ordering::Relaxed)
                                == INVALID_BLOCK_NUMBER)
                    {
                        let target = if hf.seal_committed {
                            hf.seal_dir
                        } else {
                            anchor
                        };
                        let _ = hot_shm_load_sync(t, &h.io, shm.cast(), rel, part_id, target);
                        if hf.seal_committed {
                            requeue_draining_flush(
                                rel,
                                part_id,
                                key_lo,
                                &*shm.cast::<CL0ShardShm>(),
                            );
                        }
                    }
                    if !rb.is_null() {
                        sift_rowbuf_free(rb);
                    }
                    sift_fsm_note_orphans((&raw const loc));
                    return Err(e);
                }
            }
            *has_part_out = hf.has_part;
            *part_out = hf.part;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_l0_hot_flush_post_try(
    rel: *mut HostRel,
    part_id: u64,
    has_part: bool,
    part_level: u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut qr = crate::f2::storage::build::bl::bl_req(1, 2, rel.cast(), ptr::null_mut());
    qr.u64s[0] = part_id;
    unsafe { bl_fast(2, &mut qr) };
    let mut cr = crate::f2::storage::build::bl::bl_req(2, 12, qr.p[1], ptr::null_mut());
    unsafe { bl_fast(2, &mut cr) };
    if has_part {
        return unsafe {
            crate::f2::storage::build::bl::bl_op_call(
                4,
                2,
                4,
                i32::from(part_level),
                rel.cast(),
                ptr::null_mut(),
                err,
            )
        };
    }
    SiftStatus::Ok
}
pub unsafe fn sift_r3_l0_hot_test_fatal_try(part_id: u64) -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 5])
        .with_u64s([part_id]);
    unsafe { crate::storage::build::bl::bl_op_res(4, &mut r) }
}
