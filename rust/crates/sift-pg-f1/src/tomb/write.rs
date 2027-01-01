use crate::c::sift_host_free;
use crate::guard::{opt_slice, run_ffi};
use crate::lane::lane::sift_rs_f1_blocks_to_extents;
use crate::store::ops::{CSiftDirSnapshot, try_dir_reload};
use crate::store::shims::{sift_f1tw_lock_try, sift_f1tw_unlock};
use crate::store::types::CSiftExtent;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::TombWalk;
use crate::tomb::rewrite::{Rewrite, drain_and_publish, rewrite_keep};
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, tomb_reset, tomb_segment};
use crate::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_CAP, tomb_chan_same};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::pg_rs_call;
/// C-ABI `SiftTombChan` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTombChan {
    pub flags: u32,
    pub base_xid: u32,
    pub witness: [u32; 2],
}
const _: () = assert!(size_of::<CSiftTombChan>() == 16);
pub(crate) fn sift_rs_f1_tomb_chan_same(old: &CSiftTombChan, new: &CSiftTombChan) -> bool {
    tomb_chan_same(old.flags, old.base_xid, old.witness, new.flags, new.base_xid, new.witness)
}
pub(crate) type TombKeepFn = unsafe extern "C" fn(*mut CSiftTomb, *mut c_void) -> bool;
pub(crate) type TombKeepDvFn = unsafe extern "C" fn(*mut CSiftTomb, u32, *mut c_void) -> bool;
fn rewrite_dv_inner(
    rel: &sift_abi::HostRel,
    t: &mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> Result<u64, SiftError> {
    loop {
        host_result!(sift_f1tw_lock_try(rel, false))?;
        let (dir_slot, cxt) = (t.dir, t.cxt);
        unsafe { try_dir_reload(rel, &mut *dir_slot.cast(), &*cxt) }?;
        let Some(&old) = (unsafe { tomb_segment((*dir_slot).cast::<CSiftDirSnapshot>().as_ref()) }) else {
            sift_f1tw_unlock(rel, false);
            crate::tomb::ops::tomb_corrupt_rs(rel, "There is no tombstone segment.")?;
            return Err(SiftError::corrupt_index("There is no tombstone segment."));
        };
        let old_gen = old.generation;
        tomb_reset(t, None);
        unsafe { sift_rs_f1_tomb_sync(rel, t, (*dir_slot).cast(), true) }?;
        let generation = crate::store::store::try_store_new_gen(rel)?;
        let mut rewrite = Rewrite::new(rel, generation, t.keys.lineage != 0)?;
        // SAFETY: the log is live and does not change until the walk is dropped.
        let mut walk = unsafe { TombWalk::new(t) }?;
        let mut page_ents = Vec::<CSiftTomb>::with_capacity(SIFT_TOMB_CAP);
        let mut kept = 0u64;
        loop {
            let record = walk.next_record()?;
            if record.is_empty() {
                break;
            }
            if !unsafe { rewrite_keep(keep, keep_dv, record, arg)? } {
                continue;
            }
            if page_ents.len() + record.len() > SIFT_TOMB_CAP {
                rewrite.flush(&page_ents)?;
                page_ents.clear();
            }
            page_ents.extend_from_slice(record);
            kept += record.len() as u64;
        }
        drop(walk);
        let fresh = rewrite.finish(t, &old, kept, &page_ents)?;
        let (mut nb2, bl) = unsafe { crate::lane::lane::try_lane_blocks(rel.as_ptr(), &old)? };
        let last_seen = t.last;
        if last_seen == INVALID_BLOCK_NUMBER {
            nb2 = 0;
        } else if !bl.is_null() && nb2 > 0 {
            let bsl = unsafe { opt_slice(bl, nb2.max(0) as usize) };
            if let Some(pos) = bsl.iter().position(|&b| b == last_seen) {
                nb2 = (pos + 1) as i32;
            }
        }
        let mut nbuilt: c_int = 0;
        let built: *mut CSiftExtent = sift_pg_base::guard::result_out(ptr::null_mut(), |output| unsafe {
            sift_rs_f1_blocks_to_extents(bl, nb2, old.header_blk, &mut nbuilt, output)
        })?;
        struct BuiltDrop(*mut CSiftExtent);
        impl Drop for BuiltDrop {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { sift_host_free(self.0) };
                }
            }
        }
        let _bd = BuiltDrop(built);
        sift_f1tw_unlock(rel, false);
        host_result!(sift_f1tw_lock_try(rel, true))?;
        unsafe { try_dir_reload(rel, &mut *dir_slot.cast(), &*cxt) }?;
        let Some(&old2) = (unsafe { tomb_segment((*dir_slot).cast::<CSiftDirSnapshot>().as_ref()) }) else {
            sift_f1tw_unlock(rel, true);
            crate::tomb::ops::tomb_corrupt_rs(rel, "There is no tombstone segment.")?;
            return Err(SiftError::corrupt_index("There is no tombstone segment."));
        };
        if old2.generation != old_gen {
            sift_f1tw_unlock(rel, true);
            continue;
        }
        let extents = unsafe { opt_slice(built, nbuilt as usize) };
        return drain_and_publish(rel, t, &old2, &fresh, extents, kept);
    }
}
fn call_rewrite_dv(
    rel: &sift_abi::HostRel,
    t: &mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(rel.as_ptr(), |eb| {
            run_ffi(eb, || {
                out = rewrite_dv_inner(rel, t, keep, keep_dv, arg)?;
                Ok(())
            })
        })
    };
    out
}
pub unsafe extern "C" fn sift_tomb_rewrite_dv(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> u64 {
    call_rewrite_dv(unsafe { &*rel }, unsafe { &mut *t }, keep, keep_dv, arg)
}
pub unsafe extern "C" fn sift_tomb_rewrite(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    arg: *mut c_void,
) -> u64 {
    call_rewrite_dv(unsafe { &*rel }, unsafe { &mut *t }, keep, None, arg)
}
