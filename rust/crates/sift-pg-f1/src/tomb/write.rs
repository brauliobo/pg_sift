use crate::lane::lane::{blocks_to_extents, lane_block_list};
use crate::store::host::StoreCallback;
use crate::store::ops::{Directory, try_dir_reload};
use crate::store::shims::{sift_f1tw_lock_try, sift_f1tw_unlock};
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::TombWalk;
use crate::tomb::rewrite::{Rewrite, drain_and_publish};
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, tomb_reset, tomb_segment};
use crate::tomb::tomb::CSiftTomb;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_CAP, tomb_chan_same};
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg_leaf;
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
    mut keep: impl FnMut(&mut [CSiftTomb]) -> Result<bool, SiftError>,
) -> Result<u64, SiftError> {
    let dir_slot = t.directory_slot()?.get();
    loop {
        sift_f1tw_lock_try(rel, false)?;
        unsafe { try_dir_reload(rel, &mut *dir_slot, t.context()?) }?;
        let dir = unsafe { &*dir_slot }.as_ref().map(Directory::header);
        let Some(&old) = tomb_segment(dir) else {
            sift_f1tw_unlock(rel, false);
            crate::tomb::ops::tomb_corrupt_rs(rel, "There is no tombstone segment.")?;
            return Err(SiftError::corrupt_index("There is no tombstone segment."));
        };
        let old_gen = old.generation;
        tomb_reset(t, None);
        sift_rs_f1_tomb_sync(rel, t, dir, true)?;
        let generation = crate::store::store::try_store_new_gen(rel)?;
        let mut rewrite = Rewrite::new(rel, generation, t.keys.lineage != 0)?;
        let mut walk = TombWalk::new(Some(t))?;
        let mut page_ents = Vec::<CSiftTomb>::with_capacity(SIFT_TOMB_CAP);
        let mut kept = 0u64;
        loop {
            let record = walk.next_record()?;
            if record.is_empty() {
                break;
            }
            if !keep(record)? {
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
        let mut blocks = lane_block_list(rel, &old)?;
        if t.last == INVALID_BLOCK_NUMBER {
            blocks.clear();
        } else if let Some(pos) = blocks.iter().position(|&block| block == t.last) {
            blocks.truncate(pos + 1);
        }
        let built = blocks_to_extents(blocks, old.header_blk);
        sift_f1tw_unlock(rel, false);
        sift_f1tw_lock_try(rel, true)?;
        unsafe { try_dir_reload(rel, &mut *dir_slot, t.context()?) }?;
        let dir = unsafe { &*dir_slot }.as_ref().map(Directory::header);
        let Some(&old2) = tomb_segment(dir) else {
            sift_f1tw_unlock(rel, true);
            crate::tomb::ops::tomb_corrupt_rs(rel, "There is no tombstone segment.")?;
            return Err(SiftError::corrupt_index("There is no tombstone segment."));
        };
        if old2.generation != old_gen {
            sift_f1tw_unlock(rel, true);
            continue;
        }
        return drain_and_publish(rel, t, &old2, &fresh, &built, kept);
    }
}
pub extern "C" fn sift_tomb_rewrite_dv(
    rel: &sift_abi::HostRel,
    t: &mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) -> u64 {
    let arg = arg.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |out| {
            *out = rewrite_dv_inner(rel, t, |record| {
                let a = pg_leaf!(StoreCallback;
                    n0: 8, n1: record.len() as u32, p0: keep as *mut u8,
                    p1: keep_dv.map_or(ptr::null_mut(), |f| f as *mut u8), p2: record.as_mut_ptr(), p3: arg
                )
                .try_run()?;
                Ok(a.b0)
            })?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_tomb_rewrite(
    rel: &sift_abi::HostRel,
    t: &mut CSiftTombLog,
    keep: TombKeepFn,
    arg: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) -> u64 {
    sift_tomb_rewrite_dv(rel, t, keep, None, arg)
}
