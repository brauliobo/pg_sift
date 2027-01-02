pub use crate::f2::consts::SIFT_TAIL_MOVE_BLOCKS;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CExtent, CRelFileLocator};
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::part::base::format_abi::CPartMove;
pub use crate::f2::storage::root::check::prims::sift_f2s3_chk_mcxt_create_try;
pub(crate) use crate::f2::storage::root::check::prims::sift_f2s3_chk_part_open_try as sift_f2s3_tail_part_open_desc_try;
pub use crate::f2::storage::root::tail::stream::{sift_f2s3_tail_mf_relist_try, sift_f2s3_tail_mf_stream_partlist_try};
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftManifestScopeRef;
pub use sift_f2_wire::root_tail_prims_abi_types::{
    CScopeChunkExtent, CTailIoSnap, CTailOwnerCounters, PIECES_MOVED, PIECES_NO_ROOM, PIECES_SKIPPED,
    SIFT_FSM_REHOME_SLACK, SIFT_TAIL_MOVE_HOLDERS, TAIL_PART, TAIL_SCOPE, TAIL_SCOPE_CHUNK,
};
use sift_f2_wire::tail_pass::rehome::Stats as RehomeStats;
use sift_f2_wire::tail_pass::relocate::Cursor as TailCursor;
use sift_f2_wire::tail_plan::{Extent, Part, Span};
pub const SIFT_TAIL_LIST_PAGES: c_int = (SIFT_TAIL_MOVE_BLOCKS / 64) as i32;
pub use crate::f2::consts::SIFT_TAIL_MAX_PIECES;
pub const HEADER_ONLY: u32 = u32::MAX - 1;
pub use crate::f2::consts::{
    SIFT_FSM_MAX_EXTENT, SIFT_FSM_NCLASSES, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_HELD, SIFT_SCOPEREF_LIVE,
    SIFT_SCOPEREF_PREBUILT,
};
pub use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
pub use crate::f2::storage::abi::consts::{SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_LINEAGE};
pub use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
/// C-ABI mirror of `TailItem` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailItem {
    pub(super) entry: *const CSiftPartitionEntry,
    pub(super) packed: bool,
    pub(super) level: u16,
    pub(super) generation: u64,
    pub(super) scope_ord: c_int,
    pub(super) scope_header: u32,
    pub(super) inline_extents: u32,
    pub(super) scope_slot: u32,
    pub(super) scope_root_blocks: u64,
}
impl Default for CTailItem {
    fn default() -> Self {
        Self {
            entry: core::ptr::null(),
            packed: false,
            level: 0,
            generation: 0,
            scope_ord: 0,
            scope_header: 0,
            inline_extents: 0,
            scope_slot: 0,
            scope_root_blocks: 0,
        }
    }
}
/// C-ABI mirror of `SiftTailPart` (`src/col/f2/portable.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailPart {
    pub(super) stream: *const Extent,
    pub(super) nstream: c_int,
    pub(super) meta_hi: u32,
    pub(super) dv_hi: u32,
    pub(super) dv_blocks: u32,
}
impl Default for CTailPart {
    fn default() -> Self {
        Self { stream: core::ptr::null(), nstream: 0, meta_hi: 0, dv_hi: 0, dv_blocks: 0 }
    }
}
impl CTailPart {
    pub(crate) fn as_part<'t>(&self) -> Part<'t> {
        let n = usize::try_from(self.nstream).unwrap_or(0);
        Part {
            stream: unsafe { opt_slice(self.stream, n) },
            meta_hi: self.meta_hi,
            dv_hi: self.dv_hi,
            dv_blocks: self.dv_blocks,
        }
    }
}
/// C-ABI mirror of `TailResume` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailResume {
    pub key: [u8; SIFT_BOUND_BYTES],
    pub offset: c_int,
    pub scope: c_int,
    pub chunk: u32,
    pub limit: c_int,
    pub blocks: u64,
    pub budget: usize,
    pub peak: usize,
    pub directory_done: bool,
    pub incomplete: bool,
    pub checkpoint: CSiftPartitionEntry,
    pub prepared: u64,
}
sift_pg_base::from_zeros!(CTailResume);
/// C-ABI mirror of `TailList` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailList {
    pub entry: CSiftPartitionEntry,
    pub path_hi: u32,
    pub highest: u32,
    pub parts: *mut CSiftPartDesc,
    pub nparts: c_int,
}
/// C-ABI mirror of `Tail` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTail {
    pub(in crate::storage::root) resume: *mut CTailResume,
    pub(in crate::storage::root) lists: *mut CTailList,
    pub(in crate::storage::root) nlists: c_int,
    pub(in crate::storage::root) complete: bool,
    pub(in crate::storage::root) cx: *mut sift_abi::HostMemCtx,
    pub(in crate::storage::root) scan: *mut sift_abi::HostMemCtx,
    pub(in crate::storage::root) high_water: u32,
    pub(in crate::storage::root) slab_lo: u32,
    pub(in crate::storage::root) slab_pins: bool,
    pub(in crate::storage::root) span: *mut Span,
    pub(in crate::storage::root) item: *mut CTailItem,
    pub(in crate::storage::root) part: *mut CTailPart,
    pub(in crate::storage::root) n: c_int,
    pub(in crate::storage::root) cap: c_int,
}
sift_pg_base::from_zeros!(CTail);
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTailRelSnap {
    pub high_water: u32,
    pub partdir_level: u32,
    pub nscopes: c_int,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub nblocks: u32,
    pub reusable: u64,
    pub quarantine: u64,
    pub struct_pending: u64,
    pub meta_free: u64,
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub relhasindex: bool,
    pub standby_blocks_tail: bool,
    pub xid_unassignable: bool,
    pub step_active: bool,
    pub step_spent: bool,
    pub scoped: bool,
    pub scanned_here: bool,
    pub paced_keeps_dead: bool,
}
#[inline]
pub fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32 {
    if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 { e.pend_del_blk } else { sift_abi::pg::INVALID_BLOCK_NUMBER }
}
#[inline]
pub fn tail_blocks_from(ext: &[Extent], cut: u32) -> u64 {
    let mut blocks = 0u64;
    for e in ext {
        let end = u64::from(e.start) + u64::from(e.nblocks);
        if end > u64::from(cut) {
            blocks += end - u64::from(e.start.max(cut));
        }
    }
    blocks
}
pub use crate::f2::storage::build::metadata_hooks::sift_f2d_current_mcxt as sift_f2s3_tail_mcxt_current;
pub use sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated as sift_f2s3_tail_mcxt_bytes;
pub fn sift_f2s3_tail_rel_snap_try(
    rel: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    need_fsm_stats: bool,
) -> Result<CTailRelSnap, sift_host::SiftError> {
    unsafe {
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        let reusable = crate::f2::manifest::fsm::check::sift_rs_fsm_reusable_blocks(rel)?;
        let fsm_shrink =
            need_fsm_stats.then(|| crate::f2::manifest::fsm::check::stats_fast(rel)).transpose()?.unwrap_or_default();
        let am_derived = m.common.am_kind == 3 || m.common.am_kind == 4;
        let mut out = CTailRelSnap {
            high_water: m.high_water,
            partdir_level: m.partdir_level,
            nscopes: m.nscopes as i32,
            manifest_version: m.manifest_version,
            next_gen: m.next_gen,
            reusable,
            quarantine: fsm_shrink.quarantine_blocks,
            struct_pending: fsm_shrink.struct_pending_blocks,
            meta_free: fsm_shrink.meta_free,
            ..CTailRelSnap::default()
        };
        sift_pg_base::host_result!(sift_tail_rel_info(
            rel.as_ptr(),
            store.map_or(core::ptr::null(), core::ptr::from_ref),
            am_derived,
            &mut out
        ))?;
        Ok(out)
    }
}
pub fn sift_f2s3_tail_owner_counters(out: &mut CTailOwnerCounters) {
    unsafe {
        let os = &raw const crate::f2::manifest::mf::io::sift_owner_stats;
        *out = CTailOwnerCounters {
            list_pages: (*os).list_pages,
            page_writes: sift_xlog_pages_written,
            owner_writes: (*os).writes,
            owner_peak: (*os).peak,
        };
    }
}
pub fn sift_f2s3_tail_mf_leaf_from_try(
    rel: &HostRel,
    key: &sift_f2_manifest::bounds::BoundBytes,
) -> Result<CSiftManifestRead, sift_host::SiftError> {
    crate::f2::manifest::mf::rt_read::read_leaf_from_inner(rel, key)
}
pub fn sift_f2s3_tail_mf_parts_bounded_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    left: &mut c_int,
    list: &mut CTailList,
) -> Result<(), sift_host::SiftError> {
    let mut blocks = Vec::new();
    let entry = unsafe { &*core::ptr::from_ref(e).cast() };
    let parts = crate::manifest::mf::rt_parts::read_parts_vec(rel, entry, Some(left), Some(&mut blocks), None, None)?;
    list.highest = blocks.into_iter().max().unwrap_or(0);
    list.parts = if let Some(parts) = parts {
        list.nparts = parts.len() as i32;
        let cx = unsafe { &*sift_pg_base::pg::mcxt_current() };
        crate::manifest::mf::state::palloc_copy(cx, &parts, true)?.into_raw().cast()
    } else {
        core::ptr::null_mut()
    };
    Ok(())
}
pub fn sift_f2s3_tail_mf_scopes_try(rel: &HostRel) -> Result<Vec<SiftManifestScopeRef>, sift_host::SiftError> {
    let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
    crate::f2::manifest::mf::rt_parts::read_scopes_inner(rel, &m)
}
pub fn sift_f2s3_tail_mf_commit_flag_try(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::bounds::BoundBytes,
    relist: bool,
    relist_scopes: bool,
) -> Result<(), sift_host::SiftError> {
    let edit = crate::f2::manifest::mf::io::CSiftManifestEdit {
        part_id,
        key_lo: key_lo.as_ptr(),
        relist,
        relist_scopes,
        ..Default::default()
    };
    crate::f2::manifest::mf::rt_write::manifest_commit_inner(rel, &edit).map(|_| ())
}
pub fn sift_f2s3_tail_mf_rehome_owners_try(
    rel: &HostRel,
    cut: u32,
    cursor_inout: &mut u64,
    moved_out: &mut c_int,
    done_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let done = crate::f2::manifest::mf::rt_owners::rehome_owners_inner(rel, cut, cursor_inout, moved_out)?;
    *done_out = done;
    Ok(())
}
pub use crate::f2::manifest::aux::sift_rs_scopedir_from as sift_f2s3_tail_mf_scopedir_from_try;
pub fn sift_f2s3_tail_part_move_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    cut: u32,
    to: &[CExtent],
) -> Result<CPartMove, sift_host::SiftError> {
    unsafe {
        let mv = crate::f2::storage::part::base::format_exports::sift_r3_part_move_tail_guarded(
            rel,
            &*part.open().raw().as_ptr(),
            cut,
            to,
            None,
        )?;
        #[cfg(feature = "testing")]
        sift_pg_base::host_result!(sift_tail_test_move())?;
        Ok(mv)
    }
}
pub use super::prims_tail::*;
pub use crate::f2::storage::root::tail::stream::tail_dv_copy_rs as sift_f2s3_tail_dv_copy_try;
pub fn sift_f2s3_tail_visit(tag: c_int) {
    #[cfg(feature = "testing")]
    {
        const TAIL_VISITS: [&[u8]; 8] = [
            b"tail_slab_run_start.visits",
            b"tail_collect.visits",
            b"admit_list.visits",
            b"tail_relist.visits",
            b"tail_rehome_manifest.visits",
            b"rehome_begin.visits",
            b"rehome_run.visits",
            b"fsm_rehome_cut.visits",
        ];
        static MAP: std::sync::OnceLock<[usize; 8]> = std::sync::OnceLock::new();
        let map = MAP.get_or_init(|| {
            core::array::from_fn(|i| {
                (crate::host::bindings().crt.sift_resolve_resource_id)(b"col.tail.rehome", TAIL_VISITS[i])
                    .unwrap_or(usize::MAX)
            })
        });
        if let Some(&rid) = usize::try_from(tag - 1).ok().and_then(|i| map.get(i)).filter(|&&r| r != usize::MAX) {
            (crate::host::bindings().crt.sift_inc_resource_visit)(rid);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = tag;
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2s3_tail_io_snap(out: *mut CTailIoSnap) -> () => {
        let b = (&raw const sift_pg_base::pg::externs::pgBufferUsage).read();
        let w = (&raw const sift_pg_base::pg::externs::pgWalUsage).read();
        out.write(CTailIoSnap {
            hits: b.shared_blks_hit,
            reads: b.shared_blks_read,
            dirtied: b.shared_blks_dirtied,
            written: b.shared_blks_written,
            wal: w.wal_bytes,
            temp_read: b.temp_blks_read,
            temp_written: b.temp_blks_written,
        });
    };
}
unsafe extern "C" {
    pub fn sift_f2s3_tail_stats_ptr() -> *mut RehomeStats;
    static mut sift_xlog_pages_written: u64;
    pub fn sift_tail_cursor_get(rel: *mut HostRel, out: *mut TailCursor);
    pub fn sift_tail_cursor_set(rel: *mut HostRel, out: *const TailCursor);
    #[cfg(feature = "testing")]
    fn sift_tail_test_move(err: *mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_status! {
    fn sift_tail_rel_info(rel: *mut HostRel, store: *const sift_pg_table::types::CSiftF2Store, derived: bool, out: *mut CTailRelSnap);
    pub fn sift_f2s3_tail_scope_root_read_try(rel: *mut HostRel, part: *const CSiftPart, root_sec: *const c_void, chunks_out: *mut *mut CScopeChunkExtent, count_out: *mut u32);
}
