//! Shared C-ABI types and thin PG leaf primitive imports for `f2_tail_ffi`.

use core::ffi::{c_int, c_void};

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tail_pass::rehome::Stats as RehomeStats;
use sift_f2_wire::tail_pass::relocate::Cursor as TailCursor;
use sift_f2_wire::tail_plan::{Extent, Part, Span};

use crate::f2d_storage_ffi::abi::{CExtent, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
pub(crate) use crate::f2d_storage_ffi::f2_check_ffi::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_chk_part_open_try as sift_f2s3_tail_part_open_desc_try,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
pub(crate) use crate::f2d_storage_ffi::f2_tail_ffi::stream_ops::{
    sift_f2s3_tail_mf_relist_try, sift_f2s3_tail_mf_stream_partlist_try,
};
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::CPartMove;

pub const SIFT_TAIL_MOVE_HOLDERS: usize = 32;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TAIL_MOVE_BLOCKS;
pub const SIFT_TAIL_LIST_PAGES: c_int = (SIFT_TAIL_MOVE_BLOCKS / 64) as c_int;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TAIL_MAX_PIECES;
pub const HEADER_ONLY: u32 = u32::MAX - 1;

pub const TAIL_PART: u32 = 0;
pub const TAIL_SCOPE: u32 = 1;
pub const TAIL_SCOPE_CHUNK: u32 = 2;

pub const PIECES_MOVED: c_int = 0;
pub const PIECES_NO_ROOM: c_int = 1;
pub const PIECES_SKIPPED: c_int = 2;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPEREF_ACTIVE;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPEREF_LIVE;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPEREF_PREBUILT;
pub use crate::f2::storage::abi::consts::SIFT_SCOPEREF_LINEAGE;
pub use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
pub const SIFT_SCOPEREF_HELD: u8 =
    SIFT_SCOPEREF_ACTIVE | SIFT_SCOPEREF_PREBUILT | SIFT_SCOPEREF_LINEAGE;
pub use crate::f2::storage::abi::consts::SIFT_SCOPE_LINEAGE_ORD;
pub const SIFT_FSM_NCLASSES: u64 = 11;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_FSM_MAX_EXTENT;
pub const SIFT_FSM_REHOME_SLACK: u32 = 4;
pub use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;

/// C-ABI mirror of `TailItem` (`src/col/f2/tail_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailItem {
    pub entry: *const CSiftPartitionEntry,
    pub packed: bool,
    pub level: u16,
    pub generation: u64,
    pub scope_ord: c_int,
    pub scope_header: u32,
    pub inline_extents: u32,
    pub scope_slot: u32,
    pub scope_root_blocks: u64,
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

/// C-ABI mirror of `SiftTailPart` (`src/col/f2/tail_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailPart {
    pub stream: *const Extent,
    pub nstream: c_int,
    pub meta_hi: u32,
    pub dv_hi: u32,
    pub dv_blocks: u32,
}

impl Default for CTailPart {
    fn default() -> Self {
        Self {
            stream: core::ptr::null(),
            nstream: 0,
            meta_hi: 0,
            dv_hi: 0,
            dv_blocks: 0,
        }
    }
}

impl CTailPart {
    /// # Safety
    /// `stream` must hold `nstream` readable extents for `'t`.
    pub(crate) unsafe fn as_part<'t>(&self) -> Part<'t> {
        let n = usize::try_from(self.nstream).unwrap_or(0);
        Part {
            // SAFETY: caller upholds stream lifetime.
            stream: unsafe { opt_slice(self.stream, n) },
            meta_hi: self.meta_hi,
            dv_hi: self.dv_hi,
            dv_blocks: self.dv_blocks,
        }
    }
}

/// C-ABI mirror of `TailResume` (`src/col/f2/tail_int.h`).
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

/// C-ABI mirror of `TailList` (`src/col/f2/tail_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailList {
    pub entry: CSiftPartitionEntry,
    pub path_hi: u32,
    pub highest: u32,
    pub parts: *mut CSiftPartDesc,
    pub nparts: c_int,
}

/// C-ABI mirror of `Tail` (`src/col/f2/tail_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTail {
    pub resume: *mut CTailResume,
    pub lists: *mut CTailList,
    pub nlists: c_int,
    pub complete: bool,
    pub cx: *mut c_void,
    pub scan: *mut c_void,
    pub high_water: u32,
    pub slab_lo: u32,
    pub slab_pins: bool,
    pub span: *mut Span,
    pub item: *mut CTailItem,
    pub part: *mut CTailPart,
    pub n: c_int,
    pub cap: c_int,
}

/// C-ABI mirror of `ScopeChunkExtent` (`src/col/f2/scope/chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeChunkExtent {
    pub chunk_gen: u64,
    pub len: u64,
    pub header_blk: u32,
    pub extent_count: u32,
}

/// Snapshot of relation meta, FSM space, and flags read in one C primitive.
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

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTailIoSnap {
    pub hits: i64,
    pub reads: i64,
    pub dirtied: i64,
    pub written: i64,
    pub wal: u64,
    pub temp_read: i64,
    pub temp_written: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTailOwnerCounters {
    pub list_pages: u64,
    pub page_writes: u64,
    pub owner_writes: u64,
    pub owner_peak: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTailLockRes {
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}

#[inline]
pub fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32 {
    if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
        e.pend_del_blk
    } else {
        sift_abi::pg::INVALID_BLOCK_NUMBER
    }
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

pub unsafe fn sift_f2s3_tail_stats_ptr() -> *mut RehomeStats {
    let mut c = F2rCall::new();
    unsafe { c.jt_void(80) };
    c.p[0].cast()
}

pub unsafe fn sift_f2s3_tail_visit(tag: c_int) {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(tag);
    unsafe { c.jt_void(81) };
}

pub unsafe fn sift_f2s3_tail_meta_hw(meta: *const c_void) -> u32 {
    unsafe { (*(meta.cast::<sift_f2_manifest::wire::SiftColMetaPageData>())).high_water }
}

pub unsafe fn sift_f2s3_tail_mcxt_alloc_in_try(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let p = crate::r3_f2_fm_ffi::r3_alloc(cx.cast(), bytes, zero, false)?;
            *out = p.cast();
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mcxt_bytes(cx: *mut c_void, recurse: bool) -> usize {
    unsafe { crate::r3_core_ffi::cachebudget::sift_r3_host_mcxt_allocated(cx, recurse) }
}

pub unsafe fn sift_f2s3_tail_mcxt_current() -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_current_mcxt().cast() }
}

pub unsafe fn sift_f2s3_tail_rel_snap_try(
    rel: *mut c_void,
    store: *const c_void,
    need_fsm_stats: bool,
    out: *mut CTailRelSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::prims::sift_f2s3_meta_read_direct_try(
            rel, &mut m, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut reusable = 0u64;
    let st = unsafe {
        crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_reusable_blocks(
            rel.cast(),
            &mut reusable,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut fs = crate::f2_fsm_manifest_ffi::CSiftFsmStats::default();
    if need_fsm_stats {
        let st = unsafe {
            crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_stats_fast(rel.cast(), &mut fs, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = store.cast_mut();
    let st = unsafe { c.jt(86, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let flags = c.i[0];
    let am_derived = m.common.am_kind == 3 || m.common.am_kind == 4;
    unsafe {
        *out = CTailRelSnap {
            high_water: m.high_water,
            partdir_level: m.partdir_level,
            nscopes: m.nscopes as c_int,
            manifest_version: m.manifest_version,
            next_gen: m.next_gen,
            nblocks: c.u[0] as u32,
            reusable,
            quarantine: fs.quarantine_blocks,
            struct_pending: fs.struct_pending_blocks,
            meta_free: fs.meta_free,
            relid: c.u[1] as u32,
            locator: c.loc(2),
            relhasindex: c.b[0],
            standby_blocks_tail: c.b[1],
            xid_unassignable: c.b[2],
            step_active: c.b[3],
            step_spent: (flags & 8) != 0,
            scoped: !store.is_null() && !am_derived && (flags & 4) != 0,
            scanned_here: (flags & 1) != 0,
            paced_keeps_dead: (flags & 2) != 0,
        };
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2s3_tail_io_snap(out: *mut CTailIoSnap) {
    let mut c = F2rCall::new();
    unsafe {
        c.jt_void(87);
        *out = CTailIoSnap {
            hits: c.i[0],
            reads: c.i[1],
            dirtied: c.i[2],
            written: c.i[3],
            wal: c.u[0],
            temp_read: c.i[4],
            temp_written: c.i[5],
        };
    }
}

pub unsafe fn sift_f2s3_tail_owner_counters(out: *mut CTailOwnerCounters) {
    let mut c = F2rCall::new();
    unsafe {
        c.jt_void(87);
        let os = &raw const crate::f2_fsm_manifest_ffi::mf_io::sift_owner_stats;
        *out = CTailOwnerCounters {
            list_pages: (*os).list_pages,
            page_writes: c.u[1],
            owner_writes: (*os).writes,
            owner_peak: (*os).peak,
        };
    }
}

pub unsafe fn sift_f2s3_tail_cursor_get_try(
    rel: *mut c_void,
    out: *mut TailCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = out.cast();
    unsafe { c.jt(89, err) }
}

pub unsafe fn sift_f2s3_tail_cursor_set_try(
    rel: *mut c_void,
    cur: *const TailCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = cur.cast_mut().cast();
    unsafe { c.jt(90, err) }
}

pub unsafe fn sift_f2s3_tail_fsm_is_meta_try(
    rel: *mut c_void,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_is_meta_block(rel.cast(), blk, out, err)
    }
}

pub unsafe fn sift_f2s3_tail_fsm_alloc_below_try(
    rel: *mut c_void,
    want: u64,
    cut: u32,
    exact: bool,
    out: *mut CExtent,
    max: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let n = crate::f2_fsm_manifest_ffi::fsm_rt_core::alloc_below_inner(
                rel,
                want,
                cut,
                exact,
                out.cast(),
                max,
            )?;
            *n_out = n;
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_fsm_release_try(
    rel: *mut c_void,
    exts: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let sl = if n > 0 && !exts.is_null() {
                core::slice::from_raw_parts(exts.cast(), n as usize)
            } else {
                &[]
            };
            crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner(rel, sl, 0)
        })
    }
}

pub unsafe fn sift_f2s3_tail_fsm_move_meta_below_try(
    rel: *mut c_void,
    below: u32,
    pages: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_rs_fsm_move_meta_below(
            rel, below, pages, ok_out, err,
        )
    }
}

pub unsafe fn sift_f2s3_tail_fsm_action_try(
    rel: *mut c_void,
    action: c_int,
    a: u64,
    b: u64,
    out_u64: *mut u64,
    out_lock: *mut CTailLockRes,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::fsm_check as fc;
    use crate::f2_fsm_manifest_ffi::fsm_rt_release as fr;
    use crate::r3_f2_fm_ffi::fsm_rehome_coalesce as frc;
    use crate::r3_f2_fm_ffi::fsm_shrink as fs;
    let mut v = 0u64;
    let st = unsafe {
        match action {
            1 => {
                let mut r = crate::r3_f2_fm_ffi::fsm_shrink::CSiftTailShrinkResult::default();
                fs::sift_rs_fsm_tail_shrink(rel, a != 0, &mut r, err)
            }
            2 => {
                crate::guard::run_ffi(err, || fr::reclaim_rel_inner(rel, false, false).map(|_| ()))
            }
            3 => crate::guard::run_ffi(err, || fr::reclaim_rel_inner(rel, true, true).map(|_| ())),
            4 => crate::guard::run_ffi(err, || {
                fr::meta_pool_drain_inner(rel)?;
                fr::reclaim_rel_inner(rel, true, true).map(|_| ())
            }),
            6 | 7 | 8 | 9 | 13 => {
                let mut u = 0u32;
                let s = match action {
                    6 => {
                        fc::sift_rs_fsm_meta_short_below(rel.cast(), a as u32, b != 0, &mut u, err)
                    }
                    7 => fc::sift_rs_fsm_meta_used_from(rel.cast(), a as u32, &mut u, err),
                    8 => fc::sift_rs_fsm_slab_rehome_start(rel.cast(), a as u32, &mut u, err),
                    9 => {
                        sift_f2s3_tail_visit(8);
                        fc::sift_rs_fsm_rehome_cut(rel.cast(), a as u32, b as u32, &mut u, err)
                    }
                    _ => frc::sift_rs_fsm_rehome_lists(rel, a as u32, &mut u, err),
                };
                v = u64::from(u);
                s
            }
            10 | 11 => {
                let mut ok = false;
                let s = if action == 10 {
                    fc::sift_rs_fsm_rehome_ready(rel.cast(), a as u32, b as u32, &mut ok, err)
                } else {
                    frc::sift_rs_fsm_slab_room_below(rel, a as u32, &mut ok, err)
                };
                v = u64::from(ok);
                s
            }
            12 => {
                let mut blk = 0u64;
                fs::sift_rs_fsm_suffix_blocks(rel, a as u32, &mut v, &mut blk, err)
            }
            14 => {
                let mut r = crate::r3_f2_fm_ffi::fsm_shrink::CSiftTailShrinkResult::default();
                let s = fs::sift_rs_fsm_tail_lock(rel, false, &mut r, err);
                if !out_lock.is_null() {
                    *out_lock = CTailLockRes {
                        lock_skipped: r.lock_skipped,
                        standby_skipped: r.standby_skipped,
                    };
                }
                s
            }
            _ => SiftStatus::Ok,
        }
    };
    if !out_u64.is_null() {
        unsafe { *out_u64 = v };
    }
    st
}

pub unsafe fn sift_f2s3_tail_unlock_rel(rel: *mut c_void) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    unsafe { c.jt_void(96) };
}

pub unsafe fn sift_f2s3_tail_note_orphans(rel: *mut c_void) {
    unsafe {
        let loc = crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_rel_locator(rel);
        crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans(loc);
    }
}

pub unsafe fn sift_f2s3_tail_mf_leaf_from_try(
    rel: *mut c_void,
    key: *const u8,
    out: *mut CSiftManifestRead,
    path_hi_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let r = crate::f2_fsm_manifest_ffi::mf_rt_read::read_leaf_from_inner(rel, key)?;
            core::ptr::copy_nonoverlapping((&raw const r).cast::<CSiftManifestRead>(), out, 1);
            *path_hi_out = r.path_hi;
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_parts_bounded_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
    left_inout: *mut c_int,
    highest_out: *mut u32,
    parts_out: *mut *mut CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let p = crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_bounded_inner(
                rel,
                e.cast(),
                np_out,
                left_inout,
                highest_out,
            )?;
            *parts_out = p.cast();
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_scopes_try(
    rel: *mut c_void,
    _high_water: u32,
    nscopes_out: *mut c_int,
    refs_out: *mut *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::prims::sift_f2s3_meta_read_direct_try(
            rel, &mut m, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut refs = core::ptr::null_mut();
            let mut n = 0i32;
            crate::f2_fsm_manifest_ffi::mf_rt_aux::read_scopes_inner(rel, &m, &mut refs, &mut n)?;
            *nscopes_out = n;
            *refs_out = refs.cast();
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_commit_flag_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    relist: bool,
    relist_scopes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let edit = crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit {
                part_id,
                key_lo,
                relist,
                relist_scopes,
                ..Default::default()
            };
            crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_inner(rel, &edit).map(|_| ())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_rehome_owners_try(
    rel: *mut c_void,
    cut: u32,
    cursor_inout: *mut u64,
    moved_out: *mut c_int,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let done = crate::f2_fsm_manifest_ffi::mf_rt_owners::rehome_owners_inner(
                rel,
                cut,
                cursor_inout,
                moved_out,
            )?;
            *done_out = done;
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_scopedir_from_try(
    rel: *mut c_void,
    lo: u32,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2_fsm_manifest_ffi::manifest_aux::sift_rs_scopedir_from(
            rel.cast(),
            lo,
            has_out,
            err,
        )
    }
}

pub unsafe fn sift_f2s3_tail_part_move_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    mv_out: *mut CPartMove,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_move_tail_guarded(
            rel,
            part.cast(),
            cut,
            to,
            nto,
            core::ptr::null_mut(),
            mv_out,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    #[cfg(feature = "testing")]
    {
        let mut c = F2rCall::new();
        let st2 = unsafe { c.jt(106, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2s3_tail_dv_copy_try(
    rel: *mut c_void,
    from: *const CExtent,
    to: *const CExtent,
    n: c_int,
    dv_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::f2_tail_ffi::stream_ops::tail_dv_copy_rs(
            rel, from, to, n, dv_gen, err,
        )
    }
}

pub unsafe fn sift_f2s3_tail_scope_root_read_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    root_sec: *const c_void,
    chunks_out: *mut *mut CScopeChunkExtent,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = part.cast_mut().cast();
    c.p[2] = root_sec.cast_mut();
    let st = unsafe { c.jt(108, err) };
    unsafe {
        *chunks_out = c.p[3].cast();
        *count_out = c.u[0] as u32;
    }
    st
}

pub use super::prims_tail::*;
