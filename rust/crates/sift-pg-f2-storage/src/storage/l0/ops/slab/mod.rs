pub mod append;
pub mod read;
pub use self::append::*;
pub use self::read::*;
use crate::c::{sift_host_buf_read, sift_host_buf_release};
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::common::{scope_alloc, scope_free, write_opt};
use crate::f2::storage::granule::part::write::{SiftR3PartWriteRowsArgs, sift_r3_part_write_rows};
use crate::f2::storage::granule::part::write_abi::CPartAdmission;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::hot::{sift_r3_l0_hot_batches, sift_r3_l0_lock_busy, sift_r3_l0_settle};
use crate::f2::storage::l0::ops::href::{
    SIFT_L0_APPENDED, SIFT_L0_GC_MAX_BYTES, SIFT_L0_MOVED, SIFT_L0_NO_ROOM, SIFT_L0_SLAB_FLUSH_ROWS,
};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_l0_slab_request_flush_ex;
use crate::f2::storage::l0::ops::pg::slab::SlabChain;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabWalk, slab_rows, slab_stamp};
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::l0::ops::slab_flush_rows;
use crate::f2::storage::l0::ops::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_L0_GC_APPLIED, SIFT_L0_HOT, SIFT_L0_HOT_MOVED, SIFT_L0_NOT_HOT,
    SIFT_L0_OTHER_KIND, SIFT_L0_REFUSED, SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_WATCHDOG_PAGES,
};
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows;
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_manifest_new_gen_try;
use crate::f2::storage::part::base::format_exports::sift_r3_part_admission_accept;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostBuf, HostRel, SIFT_BUF_LOCK_SHARE, SIFT_RS_BLCKSZ};
use sift_f2_l0::l0_wire::{
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_ROOM, SIFT_L0_SLAB_SEALED, slab_chain_has_room, slab_watchdog_due,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result_out;
const SIFT_L0_SLAB_MAX_PAGES: u32 = 512;
use crate::f2::storage::abi::consts::{SIFT_L0_TO_L1_DIRECT_ROWS, SIFT_TIER_HOT_L0, SIFT_TIER_WARM_L1};
pub mod hooks;
pub use crate::f2::storage::l0::ops::pg::slab::sift_r3_l0c_slab_dropped_refs_conflict_try;
pub use hooks::{sift_r3_l0c_note_direct_l1, sift_r3_l0c_slab_publish_try};
pub(crate) struct BufGuard(pub(crate) HostBuf);
impl BufGuard {
    pub(crate) fn read_share(rel: &HostRel, blk: u32) -> Result<Self, SiftError> {
        let buf = sift_pg_base::guard::host_out(HostBuf::INVALID, |output, eb| unsafe {
            sift_host_buf_read(ptr::from_ref(rel).cast_mut(), blk, SIFT_BUF_LOCK_SHARE, output, eb)
        })?;
        Ok(Self(buf))
    }
    pub(crate) fn page(&self) -> &[u8; SIFT_RS_BLCKSZ] {
        unsafe { &*self.0.page.cast::<[u8; SIFT_RS_BLCKSZ]>() }
    }
    pub(crate) fn page_ptr(&self) -> *const c_char {
        self.0.page.cast::<c_char>()
    }
}
impl Drop for BufGuard {
    fn drop(&mut self) {
        if !self.0.page.is_null() {
            unsafe { sift_host_buf_release(&mut self.0) };
        }
    }
}
/// The chain at `head` as the next batch finds it; one that holds something else than batches is `live`.
pub(crate) fn chain_to_append(rel: &HostRel, part_id: u32, head: u32) -> Result<SlabChain, SiftError> {
    let mut chain = SlabChain { reverse: true, ..SlabChain::EMPTY };
    for page in SlabWalk::new(rel, part_id, head) {
        let page = page?;
        if page.header.is_dir() || page.header.is_heapref() {
            return Ok(SlabChain { live: true, ..SlabChain::EMPTY });
        }
        page.check()?;
        let header = &page.header;
        chain.tail = page.blk;
        chain.sealed = header.flags & SIFT_L0_SLAB_SEALED != 0;
        chain.reverse = header.flags & SIFT_L0_SLAB_REV != 0;
        if chain.reverse {
            (chain.pages, chain.rows) = (c_int::from(header.chain_pages), header.chain_rows);
            break;
        }
        chain.pages += 1;
        chain.rows = chain.rows.saturating_add(u32::from(header.page_rows));
    }
    Ok(chain)
}
fn hot_result_to_append(hot: u32) -> Option<c_int> {
    match hot {
        SIFT_L0_GC_APPLIED => Some(SIFT_L0_APPENDED),
        SIFT_L0_HOT_MOVED => Some(SIFT_L0_MOVED),
        SIFT_L0_OTHER_KIND => Some(SIFT_L0_NO_ROOM),
        _ => None,
    }
}
/// How many pages and rows a slab may grow to before it is sealed.
pub(crate) fn slab_limits() -> (u32, u32) {
    let rows = slab_flush_rows();
    if rows < SIFT_L0_SLAB_FLUSH_ROWS {
        return (SIFT_L0_SLAB_MAX_PAGES, rows);
    }
    if !crate::host::sift_maint_here_available() {
        return (SIFT_L0_SLAB_WATCHDOG_PAGES, SIFT_L0_SLAB_FLUSH_ROWS * 4);
    }
    let scale = match crate::host::sift_maint_active_workers() {
        2.. => 8,
        1 => 4,
        _ => 2,
    };
    let pages = (SIFT_L0_SLAB_MAX_PAGES * scale).min(SIFT_L0_SLAB_ADAPT_MAX_PAGES);
    (pages, SIFT_L0_SLAB_FLUSH_ROWS * scale * 2)
}
pub unsafe fn sift_l0_slab_rows(rel: *mut HostRel, part_id: u64, head: u32) -> u64 {
    unsafe {
        pg_result_out(rel, 0, |rows| {
            *rows = slab_rows(&*rel, part_id as u32, head)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_l0_slab_stamp(rel: *mut HostRel, part_id: u64, head: u32) -> CChainStamp {
    unsafe {
        pg_result_out(rel, CChainStamp::default(), |stamp| {
            *stamp = slab_stamp(&*rel, part_id as u32, head)?;
            Ok(())
        })
    }
}
