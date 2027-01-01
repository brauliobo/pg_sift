pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::pdl::derived_run::{
    sift_derived_read_root_branches_raw, sift_host_derived_corrupt, sift_host_derived_corrupt_blk,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2::preagg::pdl::test_sql::{
    sift_host_derived_test_add_pages_records, sift_host_derived_test_track_retired,
};
pub(crate) use crate::host::sift_maint_page_write_cost;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) unsafe fn sift_bsort_next_raw(
    sort: *mut sift_abi::handles::SiftBlockSort,
    data: *mut *const u8,
    len: *mut u32,
) -> bool {
    unsafe { crate::host::sift_bsort_next_raw(sort.cast(), data, len) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_finish(sort: *mut sift_abi::handles::SiftBlockSort) {
    unsafe { crate::host::sift_bsort_finish(sort.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_fsm_release(rel: *mut sift_abi::HostRel, ext: *const CSiftExtent, n: c_int, horizon: u64) {
    unsafe { crate::host::sift_fsm_release(&*rel, ext.cast(), n, horizon) }
}
use super::SIFT_DERIVED_GRANULE_LINKS;
pub(crate) use super::epochs::{
    derived_epochs_current, derived_ledger_write_cost, sift_derived_ledger_first, sift_derived_ledger_read,
    sift_derived_ledger_write, sift_derived_ledger_write_below, sift_derived_previous,
};
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_bsort_begin, sift_host_derived_maint_budget_div, sift_host_derived_part_blocks,
    sift_host_derived_part_extents_cost, sift_host_derived_preagg_verdict, sift_host_derived_preagg_verdict_certify,
};
pub(super) use crate::host::sift_bsort_end;
use crate::host::{host_alloc_bytes, sift_fsm_release_part_quiet};
use crate::preagg::derived::abi::{
    DerivedBranchEntry, DirShape, GRANULE_DIR_LEVELS, SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord,
};
use crate::preagg::derived::io_read::{
    SiftCursorNodeOutC, sift_rs_derived_cursor_read_node_io, sift_rs_derived_dir_read_io,
};
use crate::preagg::derived::pages::DirPages;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
use sift_abi::ffi::CSiftExtent;
use sift_abi::handles::{SiftBlockSort, SiftColMetaPageData};
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::dir_codec::{compute_tree_shape_levels, fence_compare, v3_branch_bsearch};
use sift_host::SiftError;
pub(super) const LEAF_CAP: usize = 21;
pub(super) const V4_LEAF_LZ4_CAP: usize = 576;
pub use sift_f2_preagg::derived_ledger_api_dir_records::CDerivedMetaInfo;
use sift_f2_preagg::derived_ledger_api_dir_records::LeafFence;
pub(super) use sift_f2_preagg::derived_ledger_api_dir_records::{
    BRANCH_CAP, CERT_BRANCH_CAP, CERT_ROOT_LEAF_CAP, DERIVED_ROOT_V3_SIZE, KEYED_BRANCH_CAP, SIFT_F24_SCOPE_ABSORBED,
};
pub(super) const V3_BRANCH_CAP: usize = 333;
pub(super) use crate::f2::consts::V4_BRANCH_CAP;
pub(super) const DERIVED_DIR_V3_MAGIC: u32 = 0x5047_4433;
pub(super) use crate::f2::preagg::common::{
    SIFT_F21_PREAGG_GRANULE_RANGES, SIFT_F23_DERIVED_DIR_V3, SIFT_F24_DERIVED_PAYLOAD_SLICES,
};
pub(super) use crate::f2::preagg::common::{
    SIFT_F25_DERIVED_EPOCH_TREE, SIFT_FSM_QUEUE_CAP, SIFT_ROCOMPAT_SCOPE_BASE_ROWS,
};
const _: () = assert!(size_of::<LeafFence>() == 40);
#[repr(C)]
union CursorBranchUnion {
    v2: [[u32; BRANCH_CAP]; GRANULE_DIR_LEVELS - 1],
    v3: [[DerivedBranchEntry; V3_BRANCH_CAP]; GRANULE_DIR_LEVELS - 1],
}
/// C-ABI mirror of `struct SiftDerivedCursor` (`src/col/f2/preagg/ffi.h`, 27736 B prefix).
#[repr(C)]
pub struct CSiftDerivedCursor {
    index: *mut sift_abi::HostRel,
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
        f.debug_struct("CSiftDerivedCursor").field("generation", &self.generation).finish()
    }
}
const _: () = assert!(size_of::<CSiftDerivedCursor>() == 27736);
const _: () = assert!(offset_of!(CSiftDerivedCursor, shape) == 16);
const _: () = assert!(offset_of!(CSiftDerivedCursor, branch) == 128);
const _: () = assert!(offset_of!(CSiftDerivedCursor, fence) == 24392);
const _: () = assert!(offset_of!(CSiftDerivedCursor, result) == 26968);
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) static mut sift_link_reused: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_test_full_ledger_walks: u64;
    #[cfg(feature = "testing")]
    pub(super) static mut sift_test_epoch_pages_read: u64;
}
pub(super) use super::chain_io::{
    sift_host_derived_chain_read_first, sift_host_derived_chain_read_full, sift_host_derived_ledger_write_below_pg,
    sift_host_derived_meta_info,
};
pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;
pub(super) use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
#[inline]
unsafe fn cursor_leaf_ptr(cursor: *mut CSiftDerivedCursor) -> *mut SiftDerivedRecord {
    unsafe { cursor.add(1).cast::<SiftDerivedRecord>() }
}
#[inline]
fn record_end(ledger: &SiftDerivedLedger, r: &SiftDerivedRecord) -> u64 {
    if ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        u64::from(r.granule) + u64::from(r.granule_span())
    } else {
        1
    }
}
/// Pages per level, the first page of each level, the level count and the page count of a directory.
pub(crate) fn dir_levels(
    fan: c_int,
    leaves: c_int,
) -> ([c_int; GRANULE_DIR_LEVELS], [c_int; GRANULE_DIR_LEVELS], c_int, c_int) {
    let mut found = Default::default();
    unsafe {
        pg_global::result(|| {
            let (count, offset, levels, npages) = compute_tree_shape_levels(fan, GRANULE_DIR_LEVELS, leaves)?;
            found = ([0; GRANULE_DIR_LEVELS], [0; GRANULE_DIR_LEVELS], levels, npages);
            found.0.copy_from_slice(&count);
            found.1.copy_from_slice(&offset);
            Ok(())
        });
    }
    found
}
pub(super) fn shape_of(
    n: c_int,
    leaf_ends: CountedArray<c_int>,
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
    } as i32;
    let (count, offset, levels, npages) = dir_levels(fan, leaf_ends.count());
    DirShape {
        nrecords: n,
        fan,
        keyed: keyed || v3 || v4,
        v3: v3 || v4,
        v4,
        leaf_ends,
        prior: ptr::null_mut(),
        levels,
        npages,
        count,
        offset,
    }
}
pub(super) fn entry_count(shape: &DirShape, level: c_int, at: c_int) -> c_int {
    if level != 0 {
        shape.fan.min(shape.count[(level - 1) as usize] - at * shape.fan)
    } else if shape.leaf_ends.is_empty() {
        (LEAF_CAP as i32).min(shape.nrecords - at * (LEAF_CAP as i32))
    } else {
        let at = at as usize;
        shape.leaf_ends[at] - if at == 0 { 0 } else { shape.leaf_ends[at - 1] }
    }
}
unsafe fn cursor_leaf_bsearch(
    cursor: *const CSiftDerivedCursor,
    ledger: &SiftDerivedLedger,
    pgen: u64,
    granule: u32,
    result: *mut SiftDerivedRecord,
) -> *const SiftDerivedRecord {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CURSOR_LEAF_BSEARCH);
    unsafe {
        let leaves = opt_slice(cursor_leaf_ptr(cursor.cast_mut()), (*cursor).count.max(0) as usize);
        let idx = leaves.partition_point(|r| {
            r.link.src_gen < pgen || (r.link.src_gen == pgen && record_end(ledger, r) <= u64::from(granule))
        });
        if let Some(r) = leaves.get(idx)
            && r.link.src_gen == pgen
            && r.granule <= granule
            && record_end(ledger, r) > u64::from(granule)
        {
            result.write(*r);
            return result;
        }
        ptr::null()
    }
}
unsafe fn read_cursor_node(
    index: &sift_abi::HostRel,
    blk: u32,
    pgen: u64,
    shape: *mut DirShape,
    ledger: &mut SiftDerivedLedger,
    level: c_int,
    at: c_int,
    cursor: *mut CSiftDerivedCursor,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_READ_NODE);
    if level == 0 {
        crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_PROBE_LEAF);
    }
    unsafe {
        let mut out = SiftCursorNodeOutC::default();
        let slot_lvl = if level > 0 { (level - 1) as usize } else { 0 };
        #[cfg(feature = "testing")]
        sift_host_derived_test_add_pages_records(1, 0);
        let v3_ptr = (*cursor).branch.v3[slot_lvl].as_mut_ptr();
        let v2_ptr = (*cursor).branch.v2[slot_lvl].as_mut_ptr();
        let leaf_ptr = cursor_leaf_ptr(cursor);
        crate::pg_result(index.as_ptr(), || {
            sift_rs_derived_cursor_read_node_io(
                &mut DirPages::reading(&*index.as_ptr()),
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
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_test_epoch_pages_read += out.epoch_pages_read;
        }
        let v3 = (*shape).v3;
        let cursor = &mut *cursor;
        if level < 0 && out.level > 0 && ((out.level - 1) as usize) != slot_lvl {
            let dst_lvl = (out.level - 1) as usize;
            if v3 {
                sift_pg_base::guard::copy_opt(
                    cursor.branch.v3[0].as_ptr(),
                    cursor.branch.v3[dst_lvl].as_mut_ptr(),
                    out.count.max(0) as usize,
                );
            } else {
                sift_pg_base::guard::copy_opt(
                    cursor.branch.v2[0].as_ptr(),
                    cursor.branch.v2[dst_lvl].as_mut_ptr(),
                    out.count.max(0) as usize,
                );
            }
        }
        if out.level > 0 {
            cursor.ordinal[out.level as usize] = at;
            cursor.branch_n[(out.level - 1) as usize] = out.count;
        } else if out.count > 0 || out.fence_first_gen != 0 {
            cursor.fence[(at as usize) % 64] = LeafFence {
                ordinal: at + 1,
                _pad0: 0,
                first: out.fence_first_gen,
                start: out.fence_first_gran,
                _pad1: 0,
                pgen: out.fence_last_gen,
                end: out.fence_last_end,
            };
            if out.store_leaf {
                cursor.ordinal[0] = at;
                cursor.count = out.count;
                #[cfg(feature = "testing")]
                sift_host_derived_test_add_pages_records(0, out.count as u64);
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cursor_open(
    index: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    ledger: *mut SiftDerivedLedger,
) -> *mut CSiftDerivedCursor {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_CURSOR_OPEN);
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index.cast::<sift_abi::HostRel>().as_ref(), meta.cast(), &mut mi);
        let v4 = (mi.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE) != 0;
        let leaf_cap = if v4 { V4_LEAF_LZ4_CAP } else { LEAF_CAP };
        let alloc_sz = size_of::<CSiftDerivedCursor>() + leaf_cap * size_of::<SiftDerivedRecord>();
        let cursor = host_alloc_bytes(alloc_sz, true).cast::<CSiftDerivedCursor>();
        *ledger = sift_pg_base::zero::FromZeros::new_zeroed();
        let cursor_ref = &mut *cursor;
        cursor_ref.index = index;
        cursor_ref.generation = mi.derived_link_gen;
        cursor_ref.packed = (mi.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
        cursor_ref.slices = (mi.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
        if (mi.derived_links as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(index, c"The preaggregate granule directory has too many records.".as_ptr());
        }
        cursor_ref.shape.nrecords = mi.derived_links as i32;
        cursor_ref.shape.v4 = v4;
        cursor_ref.shape.v3 = v4 || (mi.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
        cursor_ref.ordinal = [-1; GRANULE_DIR_LEVELS];
        read_cursor_node(
            &*index,
            mi.derived_link_blk,
            mi.derived_link_gen,
            &raw mut (*cursor).shape,
            &mut *ledger,
            -1,
            0,
            cursor,
        );
        cursor
    }
}
unsafe fn seek_node(cursor: *mut CSiftDerivedCursor, ledger: &SiftDerivedLedger, level: c_int, at: c_int) {
    unsafe {
        let cursor_ref = &*cursor;
        if cursor_ref.ordinal[level as usize] == at
            && (level != 0 || cursor_ref.fence[(at as usize) % 64].ordinal == at + 1)
        {
            return;
        }
        let fan = cursor_ref.shape.fan;
        seek_node(cursor, ledger, level + 1, at / fan);
        let blk = (*cursor).branch.v2[level as usize][(at % fan) as usize];
        let mut page = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
        page.header = ledger.header;
        read_cursor_node(
            sift_pg_base::pg::held((*cursor).index),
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
pub unsafe extern "C" fn sift_derived_cursor_find(
    cursor: *mut CSiftDerivedCursor,
    ledger: *const SiftDerivedLedger,
    pgen: u64,
    mut granule: u32,
    baseline: bool,
) -> *const SiftDerivedRecord {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_CURSOR_FIND);
    unsafe {
        let lr = &*ledger;
        let cursor_ref = &mut *cursor;
        if cursor_ref.shape.nrecords == 0 {
            return ptr::null();
        }
        if lr.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            granule = 0;
        }
        let result = &raw mut cursor_ref.result[usize::from(baseline)];
        if (*result).link.src_gen == pgen
            && (*result).granule <= granule
            && record_end(lr, &*result) > u64::from(granule)
        {
            return result;
        }
        cursor_ref.wanted = pgen;
        cursor_ref.granule = granule;
        if (*cursor).shape.v3 {
            crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_V3_CURSOR_FIND);
            let mut at: c_int = 0;
            let levels = (*cursor).shape.levels;
            for level in (1..levels).rev() {
                let cursor_ref = &*cursor;
                let entries = cursor_ref.branch.v3[(level - 1) as usize].as_ptr();
                let n = cursor_ref.branch_n[(level - 1) as usize];
                let entries = opt_slice(entries, n.max(0) as usize);
                let Some(lo) = v3_branch_bsearch(entries, pgen, granule) else {
                    return ptr::null();
                };
                at = at * cursor_ref.shape.fan + lo as c_int;
                if (*cursor).ordinal[(level - 1) as usize] != at {
                    let child_blk = entries[lo].child_blk;
                    let mut page = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
                    page.header = lr.header;
                    read_cursor_node(
                        &*((*cursor).index),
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
        let Ok(at) = sift_host::sort::binary_search_usize(0, (*cursor).shape.count[0] as usize, |at| {
            let at = at as i32;
            let f = &(*cursor).fence[(at as usize) % 64];
            if f.ordinal != at + 1 {
                seek_node(cursor, lr, 0, at);
            }
            0.cmp(&fence_compare(f.first, f.start, f.pgen, f.end, pgen, granule))
        }) else {
            return ptr::null();
        };
        seek_node(cursor, lr, 0, at as i32);
        cursor_leaf_bsearch(cursor, lr, pgen, granule, result)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dir_read(
    index: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
    first: *mut SiftDerivedRecord,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_READ_NODE);
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index.cast::<sift_abi::HostRel>().as_ref(), meta.cast(), &mut mi);
        let n = mi.derived_links;
        if (n as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>() {
            sift_host_derived_corrupt(index, c"The preaggregate granule directory has too many records.".as_ptr());
        }
        if !header_only {
            #[cfg(feature = "testing")]
            {
                sift_test_full_ledger_walks += 1;
            }
            let ledger_ref = &mut *ledger;
            ledger_ref.directory = true;
        }
        let packed = (mi.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
        let slices = (mi.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
        let v4 = (mi.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE) != 0;
        let v3 = v4 || (mi.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
        let (mut pg_read, mut ep_read) = (0u64, 0u64);
        crate::pg_result(index, || {
            sift_rs_derived_dir_read_io(
                &mut DirPages::reading(&*index),
                mi.derived_link_blk,
                mi.derived_link_gen,
                n,
                packed,
                slices,
                v3,
                v4,
                header_only,
                first,
                &mut *ledger,
                &mut pg_read,
                &mut ep_read,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_host_derived_test_add_pages_records(pg_read, if header_only { 0 } else { u64::from(n) });
            sift_test_epoch_pages_read += ep_read;
        }
    }
}
/// Copies `record` into `sort`, which orders records by their source.
///
/// # Safety
/// The sort is live and of records.
pub unsafe fn sift_derived_sort_put(sort: NonNull<SiftBlockSort>, record: &SiftDerivedRecord) -> Result<(), SiftError> {
    // SAFETY: the caller upholds the same contract, and the record has the length that is given.
    unsafe {
        let handle = sift_pg_base::pg::borrow::PgRef::from_raw(sort.as_ptr().cast());
        let bytes = sift_pg_base::guard::opt_slice(ptr::from_ref(record).cast(), size_of::<SiftDerivedRecord>());
        sift_pg_agg_plan::plan::order::bsort::bsort_mut(handle)?.put_raw(record.link.src_gen, bytes)
    }
}
/// Ends the output of a build. When the build was not published its payloads give back their blocks.
pub(crate) unsafe fn sift_derived_output_end(build: *mut SiftDerivedBuild<'_>) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_OUTPUT_END);
    unsafe {
        let guard = &(*build).guard;
        let out = core::mem::take(&mut (*build).ledger.output);
        if let Some(pending) = out.pending {
            if guard.is_armed() {
                let cleanup =
                    sift_mem_allocset_create(sift_f2c_current_mem_ctx(), c"sift unpublished granule".as_ptr());
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cleanup.cast());
                pg_global::result(|| pending.rewind());
                for _ in 0..pending.count() {
                    let part = crate::pg_result_val(None, || pending.read());
                    sift_fsm_release_part_quiet(guard.relation().as_ref(), part.block, part.pgen, 1);
                    MemoryContextReset(cleanup.cast());
                }
                drop(_mcxt);
                MemoryContextDelete(cleanup.cast());
            }
            pending.close();
        }
        if let Some(records) = out.records {
            records.close();
        }
        if let Some(sort) = out.sort {
            sift_bsort_end(sort.raw().as_ptr().cast());
        }
    }
}
