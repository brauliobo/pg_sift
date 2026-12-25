//! Direct Rust orchestration replacing `src/col/f2/derived/{ledger_dir.c,
//! ledger_dir_v3.c, ledger_epochs.c}` and the read/write/retire paths of `ledger.c`.

pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_derived_read_root_branches_raw;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_corrupt;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_corrupt_blk;
#[cfg(feature = "testing")]
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::test_sql::sift_host_derived_test_add_pages_records;
#[cfg(feature = "testing")]
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::test_sql::sift_host_derived_test_track_retired;

#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
pub(crate) use crate::maint_pg_ffi::runtime_loops::sift_maint_page_write_cost;

#[inline]
pub(crate) unsafe fn sift_bsort_put_raw(
    sort: *mut c_void,
    key: u64,
    data: *const c_void,
    len: u32,
) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_put_raw(sort.cast(), key, data, len) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_next_raw(
    sort: *mut c_void,
    data: *mut *const u8,
    len: *mut u32,
) -> bool {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_next_raw(sort.cast(), data, len) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_finish(sort: *mut c_void) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_finish(sort.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_fsm_release(
    rel: *mut c_void,
    ext: *const SiftExtentC,
    n: c_int,
    horizon: u64,
) {
    unsafe {
        crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_release(rel, ext.cast(), n, horizon)
    }
}
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops::{
    sift_host_derived_bsort_begin, sift_host_derived_maint_budget_div,
    sift_host_derived_output_guard_armed, sift_host_derived_part_blocks,
    sift_host_derived_part_extents_cost, sift_host_derived_preagg_verdict,
    sift_host_derived_preagg_verdict_certify,
};
pub(super) use crate::f2c_preagg_derived_ffi::host_try::{
    sift_derived_bsort_next_try, sift_derived_rec_get_try, sift_host_derived_dir_spool_put_try,
    sift_host_derived_retire_put_try,
};
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

pub(super) use crate::r3_apc_ffi::bsort::sift_bsort_end;
use crate::r3_f2_fm_ffi::fsm_release_guard::sift_fsm_release_part_quiet;
use sift_abi::HostMemCtx;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{
    DerivedBranchEntry, DirShape, GRANULE_DIR_LEVELS, SiftDerivedBuildPrefix, SiftDerivedLedger,
    SiftDerivedRecord,
};
use super::super::derived_io_ffi::SiftDerivedIoHostC;
use super::super::derived_io_read_ffi::{
    SiftCursorNodeOutC, SiftRecPutTryFn, sift_rs_derived_cursor_read_node_io,
    sift_rs_derived_dir_read_io,
};
use super::super::derived_ops::{
    SiftExtentC, sift_rs_derived_fence_compare, sift_rs_derived_tree_shape_levels,
    sift_rs_derived_v3_branch_bsearch,
};
pub(crate) use super::epochs::{
    derived_dir_touched_pages, derived_epochs_current, derived_ledger_write_cost,
    sift_derived_ledger_first, sift_derived_ledger_read, sift_derived_ledger_write,
    sift_derived_ledger_write_below, sift_derived_previous,
};
use super::{CDerivedOutput, SIFT_DERIVED_GRANULE_LINKS, record_granule_span};

pub(super) const LEAF_CAP: usize = 21;
pub(super) const V4_LEAF_LZ4_CAP: usize = 576;
pub(super) const BRANCH_CAP: usize = 2022;
pub(super) const KEYED_BRANCH_CAP: usize = 2018;
pub(super) const CERT_BRANCH_CAP: usize = 2010;
pub(super) const CERT_ROOT_LEAF_CAP: c_int = 20;
pub(super) const V3_BRANCH_CAP: usize = 333;
pub(super) const V4_BRANCH_CAP: usize = 332;
pub(super) const DERIVED_DIR_V3_MAGIC: u32 = 0x5047_4433;
pub(super) const DERIVED_ROOT_V3_SIZE: usize = 96;
pub(super) const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 131_072;
pub(super) const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1_048_576;
pub(super) const SIFT_F23_DERIVED_DIR_V3: u64 = 1_073_741_824;
pub(super) const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 137_438_953_472;
pub(super) const SIFT_F24_SCOPE_ABSORBED: u64 = 18_014_398_509_481_984;
pub(super) const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 576_460_752_303_423_488;
pub(super) const SIFT_ROCOMPAT_SCOPE_BASE_ROWS: u64 = 1024;
pub(super) const SIFT_FSM_QUEUE_CAP: usize = 505;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftDerivedPgIoCtxC {
    index: *mut c_void,
    guard: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct LeafFence {
    ordinal: c_int,
    _pad0: u32,
    first: u64,
    start: u32,
    _pad1: u32,
    pgen: u64,
    end: u64,
}

const _: () = assert!(size_of::<LeafFence>() == 40);

#[repr(C)]
union CursorBranchUnion {
    v2: [[u32; BRANCH_CAP]; GRANULE_DIR_LEVELS - 1],
    v3: [[DerivedBranchEntry; V3_BRANCH_CAP]; GRANULE_DIR_LEVELS - 1],
}

/// C-ABI mirror of `struct SiftDerivedCursor` (`src/col/f2/derived/ledger_dir_int.h`, 27728 B prefix).
#[repr(C)]
pub struct CSiftDerivedCursor {
    index: *mut c_void,
    generation: u64,
    pub(crate) shape: DirShape,
    packed: bool,
    slices: bool,
    _pad0: [u8; 2],
    ordinal: [c_int; GRANULE_DIR_LEVELS],
    branch_n: [c_int; GRANULE_DIR_LEVELS - 1],
    branch: CursorBranchUnion,
    fence: [LeafFence; 64],
    wanted: u64,
    granule: u32,
    count: c_int,
    result: [SiftDerivedRecord; 2],
}

impl core::fmt::Debug for CSiftDerivedCursor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CSiftDerivedCursor")
            .field("generation", &self.generation)
            .finish()
    }
}

const _: () = assert!(size_of::<CSiftDerivedCursor>() == 27728);
const _: () = assert!(offset_of!(CSiftDerivedCursor, shape) == 16);
const _: () = assert!(offset_of!(CSiftDerivedCursor, branch) == 120);
const _: () = assert!(offset_of!(CSiftDerivedCursor, fence) == 24384);
const _: () = assert!(offset_of!(CSiftDerivedCursor, result) == 26960);

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct PendingPart {
    pgen: u64,
    block: u32,
}

/// Compact metadata extracted from `SiftColMetaPageData` by `sift_host_derived_meta_info`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedMetaInfo {
    pub derived_link_blk: u32,
    pub derived_links: u32,
    pub derived_link_gen: u64,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub has_dir: bool,
    pub is_scope: bool,
    pub is_preagg: bool,
    pub _pad0: [u8; 5],
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) static mut sift_link_reused: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_link_streamed: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_retired_peak: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_test_full_ledger_walks: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_test_epoch_pages_read: u64;

    pub(super) fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char)
    -> *mut c_void;
    pub(super) fn MemoryContextReset(cx: *mut c_void);
    pub(super) fn MemoryContextDelete(cx: *mut c_void);
    pub(super) fn sift_derived_io_host_make(
        ctx: *mut SiftDerivedPgIoCtxC,
        index: *mut c_void,
        guard: *mut c_void,
    ) -> SiftDerivedIoHostC;

}

pub(super) use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_write,
};

pub(super) use super::chain_io::{
    sift_host_derived_chain_read_first, sift_host_derived_chain_read_full,
    sift_host_derived_ledger_write_below_pg, sift_host_derived_meta_info,
};

#[inline]
unsafe fn cursor_leaf_ptr(cursor: *mut CSiftDerivedCursor) -> *mut SiftDerivedRecord {
    // SAFETY: `leaf[]` immediately follows `CSiftDerivedCursor`.
    unsafe { cursor.add(1).cast::<SiftDerivedRecord>() }
}

#[inline]
fn record_end(ledger: &SiftDerivedLedger, r: &SiftDerivedRecord) -> u64 {
    if ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        u64::from(r.granule) + u64::from(record_granule_span(r))
    } else {
        1
    }
}

/// Computes derived tree shape levels (`sift_derived_tree_shape_levels`).
///
/// # Safety
/// Output pointers must be valid.
pub(crate) unsafe fn derived_tree_shape_levels(
    fan: c_int,
    max_levels: c_int,
    leaves: c_int,
    count: *mut c_int,
    offset: *mut c_int,
    levels_out: *mut c_int,
    npages_out: *mut c_int,
) {
    // SAFETY: delegates to `sift_rs_derived_tree_shape_levels`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_tree_shape_levels(
                fan, max_levels, leaves, count, offset, levels_out, npages_out, eb,
            )
        });
    }
}

pub(super) fn shape_of(
    n: c_int,
    leaves: c_int,
    end: *mut c_int,
    keyed: bool,
    certified: bool,
    v3: bool,
    v4: bool,
) -> DirShape {
    let fan = if v4 {
        V4_BRANCH_CAP
    } else if v3 {
        V3_BRANCH_CAP
    } else if certified {
        CERT_BRANCH_CAP
    } else if keyed {
        KEYED_BRANCH_CAP
    } else {
        BRANCH_CAP
    } as c_int;
    let mut shape = DirShape {
        nrecords: n,
        fan,
        keyed: keyed || v3 || v4,
        v3: v3 || v4,
        v4,
        end,
        prior: ptr::null_mut(),
        levels: 0,
        npages: 0,
        count: [0; GRANULE_DIR_LEVELS],
        offset: [0; GRANULE_DIR_LEVELS],
    };
    // SAFETY: `shape` fields are stack-owned writable storage.
    unsafe {
        derived_tree_shape_levels(
            fan,
            GRANULE_DIR_LEVELS as c_int,
            leaves,
            shape.count.as_mut_ptr(),
            shape.offset.as_mut_ptr(),
            &mut shape.levels,
            &mut shape.npages,
        );
    }
    shape
}

pub(super) fn entry_count(shape: &DirShape, level: c_int, at: c_int) -> c_int {
    if level == 0 && !shape.end.is_null() {
        // SAFETY: `shape.end` covers `at`.
        let cur = unsafe { *shape.end.add(at as usize) };
        let prev = if at == 0 {
            0
        } else {
            // SAFETY: `at > 0`.
            unsafe { *shape.end.add((at - 1) as usize) }
        };
        return cur - prev;
    }
    if level == 0 {
        (LEAF_CAP as c_int).min(shape.nrecords - at * (LEAF_CAP as c_int))
    } else {
        shape
            .fan
            .min(shape.count[(level - 1) as usize] - at * shape.fan)
    }
}

unsafe fn cursor_leaf_bsearch(
    cursor: *const CSiftDerivedCursor,
    ledger: &SiftDerivedLedger,
    pgen: u64,
    granule: u32,
    result: *mut SiftDerivedRecord,
) -> *const SiftDerivedRecord {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CURSOR_LEAF_BSEARCH,
    );
    // SAFETY: `cursor` and `cursor.leaf[..count]` are valid.
    unsafe {
        let leaf = cursor_leaf_ptr(cursor.cast_mut());
        let cnt = (*cursor).count;
        let mut lo = 0;
        let mut hi = cnt;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let r = &*leaf.add(mid as usize);
            if r.link.src_gen < pgen
                || (r.link.src_gen == pgen && record_end(ledger, r) <= u64::from(granule))
            {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < cnt {
            let r = &*leaf.add(lo as usize);
            if r.link.src_gen == pgen
                && r.granule <= granule
                && record_end(ledger, r) > u64::from(granule)
            {
                result.write(*r);
                return result;
            }
        }
        ptr::null()
    }
}

unsafe fn read_cursor_node(
    index: *mut c_void,
    blk: u32,
    pgen: u64,
    shape: *mut DirShape,
    ledger: *mut SiftDerivedLedger,
    level: c_int,
    at: c_int,
    cursor: *mut CSiftDerivedCursor,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_READ_NODE);
    if level == 0 {
        crate::f2c_preagg_derived_ffi::f2c_phase_visit(
            crate::f2c_preagg_derived_ffi::F2C_PV_PROBE_LEAF,
        );
    }
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, ptr::null_mut());
        let mut out = SiftCursorNodeOutC::default();
        let slot_lvl = if level > 0 { (level - 1) as usize } else { 0 };
        #[cfg(feature = "testing")]
        sift_host_derived_test_add_pages_records(1, 0);
        let v3_ptr = (*cursor).branch.v3[slot_lvl].as_mut_ptr();
        let v2_ptr = (*cursor).branch.v2[slot_lvl].as_mut_ptr();
        let leaf_ptr = cursor_leaf_ptr(cursor);
        pg_rs_call(index, |eb| {
            sift_rs_derived_cursor_read_node_io(
                &host,
                blk,
                pgen,
                shape,
                ledger,
                (*cursor).packed,
                (*cursor).slices,
                level,
                at,
                (*cursor).wanted,
                (*cursor).granule,
                v3_ptr,
                v2_ptr,
                leaf_ptr,
                &mut out,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_test_epoch_pages_read += out.epoch_pages_read;
        }
        if level < 0 && out.level > 0 && ((out.level - 1) as usize) != slot_lvl {
            let dst_lvl = (out.level - 1) as usize;
            if (*shape).v3 {
                ptr::copy_nonoverlapping(
                    (*cursor).branch.v3[0].as_ptr(),
                    (*cursor).branch.v3[dst_lvl].as_mut_ptr(),
                    out.count as usize,
                );
            } else {
                ptr::copy_nonoverlapping(
                    (*cursor).branch.v2[0].as_ptr(),
                    (*cursor).branch.v2[dst_lvl].as_mut_ptr(),
                    out.count as usize,
                );
            }
        }
        if out.level > 0 {
            (*cursor).ordinal[out.level as usize] = at;
            (*cursor).branch_n[(out.level - 1) as usize] = out.count;
        } else if out.count > 0 || out.fence_first_gen != 0 {
            (*cursor).fence[(at as usize) % 64] = LeafFence {
                ordinal: at + 1,
                _pad0: 0,
                first: out.fence_first_gen,
                start: out.fence_first_gran,
                _pad1: 0,
                pgen: out.fence_last_gen,
                end: out.fence_last_end,
            };
            if out.store_leaf {
                (*cursor).ordinal[0] = at;
                (*cursor).count = out.count;
                #[cfg(feature = "testing")]
                sift_host_derived_test_add_pages_records(0, out.count as u64);
            }
        }
    }
}

/// Opens a random-access derived directory cursor (`sift_derived_cursor_open`).
///
/// # Safety
/// `index`, `meta`, and `ledger` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cursor_open(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
) -> *mut CSiftDerivedCursor {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_CURSOR_OPEN,
    );
    // SAFETY: zero live `Drop` locals across PG allocations / I/O.
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        let v4 = (mi.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE) != 0;
        let leaf_cap = if v4 { V4_LEAF_LZ4_CAP } else { LEAF_CAP };
        let alloc_sz = size_of::<CSiftDerivedCursor>() + leaf_cap * size_of::<SiftDerivedRecord>();
        let cursor = host_alloc_bytes(alloc_sz, true).cast::<CSiftDerivedCursor>();
        ptr::write_bytes(ledger, 0, 1);
        (*cursor).index = index;
        (*cursor).generation = mi.derived_link_gen;
        (*cursor).packed = (mi.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
        (*cursor).slices = (mi.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
        if (mi.derived_links as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(
                index,
                c"The preaggregate granule directory has too many records.".as_ptr(),
            );
        }
        (*cursor).shape.nrecords = mi.derived_links as c_int;
        (*cursor).shape.v4 = v4;
        (*cursor).shape.v3 = v4 || (mi.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
        (*cursor).ordinal = [-1; GRANULE_DIR_LEVELS];
        read_cursor_node(
            index,
            mi.derived_link_blk,
            mi.derived_link_gen,
            &raw mut (*cursor).shape,
            ledger,
            -1,
            0,
            cursor,
        );
        cursor
    }
}

unsafe fn seek_node(
    cursor: *mut CSiftDerivedCursor,
    ledger: &SiftDerivedLedger,
    level: c_int,
    at: c_int,
) {
    // SAFETY: `cursor` is valid.
    unsafe {
        if (*cursor).ordinal[level as usize] == at
            && (level != 0 || (*cursor).fence[(at as usize) % 64].ordinal == at + 1)
        {
            return;
        }
        let fan = (*cursor).shape.fan;
        seek_node(cursor, ledger, level + 1, at / fan);
        let blk = (*cursor).branch.v2[level as usize][(at % fan) as usize];
        let mut page = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        page.header = ledger.header;
        read_cursor_node(
            (*cursor).index,
            blk,
            (*cursor).generation,
            &raw mut (*cursor).shape,
            &mut page,
            level,
            at,
            cursor,
        );
    }
}

/// Seeks `(pgen, granule)` in a derived directory cursor (`sift_derived_cursor_find`).
///
/// # Safety
/// `cursor` and `ledger` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cursor_find(
    cursor: *mut CSiftDerivedCursor,
    ledger: *const SiftDerivedLedger,
    pgen: u64,
    mut granule: u32,
    baseline: bool,
) -> *const SiftDerivedRecord {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_CURSOR_FIND,
    );
    // SAFETY: `cursor` and `ledger` are valid.
    unsafe {
        let lr = &*ledger;
        if (*cursor).shape.nrecords == 0 {
            return ptr::null();
        }
        if lr.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            granule = 0;
        }
        let result = &raw mut (*cursor).result[usize::from(baseline)];
        if (*result).link.src_gen == pgen
            && (*result).granule <= granule
            && record_end(lr, &*result) > u64::from(granule)
        {
            return result;
        }
        (*cursor).wanted = pgen;
        (*cursor).granule = granule;
        if (*cursor).shape.v3 {
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(
                crate::f2c_preagg_derived_ffi::F2C_PV_V3_CURSOR_FIND,
            );
            let mut at: c_int = 0;
            let levels = (*cursor).shape.levels;
            for level in (1..levels).rev() {
                let entries = (*cursor).branch.v3[(level - 1) as usize].as_ptr();
                let n = (*cursor).branch_n[(level - 1) as usize];
                let mut lo: c_int = -1;
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_derived_v3_branch_bsearch(entries, n, pgen, granule, &mut lo, eb)
                });
                if lo < 0 {
                    return ptr::null();
                }
                at = at * (*cursor).shape.fan + lo;
                if (*cursor).ordinal[(level - 1) as usize] != at {
                    let child_blk = (*entries.add(lo as usize)).child_blk;
                    let mut page = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
                    page.header = lr.header;
                    read_cursor_node(
                        (*cursor).index,
                        child_blk,
                        (*cursor).generation,
                        &raw mut (*cursor).shape,
                        &mut page,
                        level - 1,
                        at,
                        cursor,
                    );
                }
            }
            return cursor_leaf_bsearch(cursor, lr, pgen, granule, result);
        }
        let mut lo = 0;
        let mut hi = (*cursor).shape.count[0];
        while lo < hi {
            let at = lo + (hi - lo) / 2;
            let f = &raw mut (*cursor).fence[(at as usize) % 64];
            if (*f).ordinal != at + 1 {
                seek_node(cursor, lr, 0, at);
            }
            let mut cmp: c_int = 0;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_derived_fence_compare(
                    (*f).first,
                    (*f).start,
                    (*f).pgen,
                    (*f).end,
                    pgen,
                    granule,
                    &mut cmp,
                    eb,
                )
            });
            if cmp == 0 {
                seek_node(cursor, lr, 0, at);
                break;
            }
            if cmp > 0 {
                lo = at + 1;
            } else {
                hi = at;
            }
        }
        if lo == hi {
            return ptr::null();
        }
        cursor_leaf_bsearch(cursor, lr, pgen, granule, result)
    }
}

/// Reads a derived directory into `ledger` (`sift_derived_dir_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dir_read(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
    first: *mut SiftDerivedRecord,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_READ_NODE);
    // SAFETY: zero live `Drop` locals across PG allocations / I/O.
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        let n = mi.derived_links;
        if (n as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(
                index,
                c"The preaggregate granule directory has too many records.".as_ptr(),
            );
        }
        if !header_only {
            #[cfg(feature = "testing")]
            {
                sift_test_full_ledger_walks += 1;
            }
            (*ledger).directory = true;
            if (*ledger).input.is_null() {
                (*ledger).records =
                    host_alloc_bytes((n as usize).max(1) * size_of::<SiftDerivedRecord>(), false)
                        .cast::<SiftDerivedRecord>();
            }
        }
        let packed = (mi.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
        let slices = (mi.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
        let v4 = (mi.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE) != 0;
        let v3 = v4 || (mi.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
        let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, ptr::null_mut());
        let mut pg_read = 0u64;
        let mut ep_read = 0u64;
        let sink_put: Option<SiftRecPutTryFn> = if (*ledger).input.is_null() {
            None
        } else {
            Some(sift_host_derived_dir_spool_put_try)
        };
        pg_rs_call(index, |eb| {
            sift_rs_derived_dir_read_io(
                &host,
                mi.derived_link_blk,
                mi.derived_link_gen,
                n,
                packed,
                slices,
                v3,
                v4,
                header_only,
                first,
                (*ledger).input,
                sink_put,
                ledger,
                &mut pg_read,
                &mut ep_read,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_host_derived_test_add_pages_records(
                pg_read,
                if header_only { 0 } else { u64::from(n) },
            );
            sift_test_epoch_pages_read += ep_read;
        }
        if !header_only && !(*ledger).input.is_null() {
            sift_spool_rewind((*ledger).input);
        }
    }
}

/// Appends a record to a streaming `SiftDerivedOutput` (`sift_derived_output_put`).
///
/// # Safety
/// `out` and `r` must be valid.
pub(crate) unsafe fn derived_output_put(out: *mut CDerivedOutput, r: *const SiftDerivedRecord) {
    // SAFETY: `out` and `r` are valid.
    unsafe {
        #[cfg(feature = "testing")]
        {
            sift_link_streamed += 1;
        }
        if !(*out).pending.is_null() && (*r).link.derived_gen != 0 {
            let part = PendingPart {
                pgen: (*r).part.part_gen,
                block: (*r).part.header_blk,
            };
            sift_spool_write(
                (*out).pending,
                (&raw const part).cast(),
                size_of::<PendingPart>(),
            );
            (*out).written += 1;
        }
        if !(*out).records.is_null() {
            sift_spool_write((*out).records, r.cast(), size_of::<SiftDerivedRecord>());
        } else {
            sift_bsort_put_raw(
                (*out).sort,
                (*r).link.src_gen,
                r.cast(),
                size_of::<SiftDerivedRecord>() as u32,
            );
        }
    }
}

/// Closes and cleans up a streaming `SiftDerivedOutput` (`sift_derived_output_end`).
///
/// # Safety
/// `build` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_output_end(build: *mut SiftDerivedBuildPrefix) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_OUTPUT_END,
    );
    // SAFETY: zero live `Drop` locals across PG spool / FSM calls.
    unsafe {
        let out = &mut *(*build).ledger.output.cast::<CDerivedOutput>();
        let mut guard_rel: *mut c_void = ptr::null_mut();
        if !out.pending.is_null()
            && sift_host_derived_output_guard_armed(build.cast(), &mut guard_rel)
        {
            let cleanup = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift unpublished granule".as_ptr(),
            );
            let old = MemoryContextSwitchTo(cleanup);
            sift_spool_rewind(out.pending);
            for _ in 0..out.written {
                let mut part = MaybeUninit::<PendingPart>::zeroed();
                sift_spool_read(
                    out.pending,
                    part.as_mut_ptr().cast(),
                    size_of::<PendingPart>(),
                );
                let p = part.assume_init();
                sift_fsm_release_part_quiet(guard_rel, p.block, p.pgen, 1);
                MemoryContextReset(cleanup);
            }
            MemoryContextSwitchTo(old);
            MemoryContextDelete(cleanup);
        }
        if !out.pending.is_null() {
            sift_spool_close(out.pending);
        }
        if !out.records.is_null() {
            sift_spool_close(out.records);
        }
        if !out.sort.is_null() {
            sift_bsort_end(out.sort.cast());
        }
    }
}
