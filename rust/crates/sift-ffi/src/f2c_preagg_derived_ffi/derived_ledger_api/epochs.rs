//! Epoch chain/tree I/O, ledger read/write/retire paths (`ledger_epochs.c`, `ledger.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::{
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_SCOPE,
};
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c_host::{sift_host_colz_available, sift_host_free};
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_apc_ffi::bsort::sift_bsort_end;
use crate::r3_f2_gp_ffi::granule_abi::SIFT_CC_ALG_LZ4;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{
    DerivedBranchEntry, DirShape, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use super::super::derived_epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use super::super::derived_io_ffi::{
    SiftRecGetTryFn, SiftRecNextTryFn, sift_rs_derived_dir_touched_pages,
    sift_rs_derived_read_epoch_tree_io, sift_rs_derived_read_epochs_io,
    sift_rs_derived_v2_v3_dir_write, sift_rs_derived_write_epoch_tree_io,
    sift_rs_derived_write_epochs_io,
};
use super::super::derived_io_read_ffi::{
    SiftRetirePutFn, sift_rs_derived_ledgers_equal_io, sift_rs_derived_retirement_diff_io,
};
use super::super::derived_ops::{
    SiftExtentC, sift_rs_derived_v3_branch_summary, sift_rs_derived_v3_check_branch,
};
use super::super::derived_v4::sift_derived_dir_wants_v4;
use super::super::derived_v4_api::sift_derived_v4_dir_write;
use super::dir::{
    CDerivedMetaInfo, CERT_BRANCH_CAP, CERT_ROOT_LEAF_CAP, DERIVED_DIR_V3_MAGIC,
    DERIVED_ROOT_V3_SIZE, MemoryContextDelete, MemoryContextReset, MemoryContextSwitchTo,
    SIFT_F24_SCOPE_ABSORBED, SIFT_FSM_QUEUE_CAP, SIFT_ROCOMPAT_SCOPE_BASE_ROWS,
    SiftDerivedPgIoCtxC, entry_count, shape_of, sift_bsort_finish, sift_bsort_next_raw,
    sift_derived_bsort_next_try, sift_derived_dir_read, sift_derived_io_host_make,
    sift_derived_read_root_branches_raw, sift_derived_rec_get_try, sift_f2c_current_mem_ctx,
    sift_fsm_release, sift_host_derived_bsort_begin, sift_host_derived_chain_read_first,
    sift_host_derived_chain_read_full, sift_host_derived_corrupt, sift_host_derived_corrupt_blk,
    sift_host_derived_ledger_write_below_pg, sift_host_derived_maint_budget_div,
    sift_host_derived_meta_info, sift_host_derived_part_blocks,
    sift_host_derived_part_extents_cost, sift_host_derived_preagg_verdict,
    sift_host_derived_preagg_verdict_certify, sift_host_derived_retire_put_try,
    sift_maint_page_write_cost, sift_mem_allocset_create, sift_spool_budget,
};
#[cfg(feature = "testing")]
use super::dir::{
    sift_host_derived_test_track_retired, sift_link_reused, sift_test_epoch_pages_read,
};
use super::{CDerivedOutput, CU64SetPrefix, derived_retire_push};

/// Validates V3 branch entries (`sift_derived_v3_check_branch`).
///
/// # Safety
/// `index` and `entries[..n]` must be valid.
#[allow(dead_code)]
pub(crate) unsafe fn derived_v3_check_branch(
    index: *mut c_void,
    blk: u32,
    entries: *const DerivedBranchEntry,
    n: c_int,
    root: bool,
    total_records: c_int,
) {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: `entries` covers `n` items.
    let st = unsafe { sift_rs_derived_v3_check_branch(entries, n, root, total_records, &mut eb) };
    if st != sift_abi::SiftStatus::Ok {
        // SAFETY: `eb.msg` is NUL-terminated.
        unsafe { sift_host_derived_corrupt_blk(index, blk, eb.msg.as_ptr().cast()) };
    }
}

/// Builds a V3 branch summary entry (`sift_derived_v3_branch_summary`).
///
/// # Safety
/// `children[..n]` must be valid (`n > 0`).
#[allow(dead_code)]
pub(crate) unsafe fn derived_v3_branch_summary(
    children: *const DerivedBranchEntry,
    n: c_int,
    blk: u32,
) -> DerivedBranchEntry {
    let mut out = DerivedBranchEntry::default();
    // SAFETY: delegates to `sift_rs_derived_v3_branch_summary`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_v3_branch_summary(children, n, blk, &mut out, eb)
        });
    }
    out
}

/// Reads legacy epoch chain (`sift_derived_read_epochs`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_read_epochs(
    index: *mut c_void,
    mark: *const SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_READ_EPOCHS,
    );
    let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
    let mut same = true;
    let mut pages_read = 0u64;
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, ptr::null_mut());
        pg_rs_call(index, |eb| {
            sift_rs_derived_read_epochs_io(
                &host,
                mark,
                check,
                ledger,
                &mut same,
                &mut pages_read,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_test_epoch_pages_read += pages_read;
        }
    }
    same
}

/// Reads Format 2.5 epoch tree (`sift_derived_read_epoch_tree`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_read_epoch_tree(
    index: *mut c_void,
    mark: *const SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
) -> bool {
    let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
    let mut same = true;
    let mut pages_read = 0u64;
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, ptr::null_mut());
        pg_rs_call(index, |eb| {
            sift_rs_derived_read_epoch_tree_io(
                &host,
                mark,
                levels,
                expected_pages,
                check,
                ledger,
                &mut same,
                &mut pages_read,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_test_epoch_pages_read += pages_read;
        }
    }
    same
}

/// Checks whether `previous`'s stored epochs match `check` (`sift_derived_epochs_current`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_epochs_current(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    check: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `previous` and `check` are valid.
    unsafe {
        let pr = &*previous;
        let cr = &*check;
        if pr.validated.count != cr.validated.count || pr.has_dv != cr.has_dv {
            return false;
        }
        if pr.validated.count == 0 {
            return true;
        }
        if !pr.epochs.is_null() {
            let n = pr.validated.count as usize;
            let a = core::slice::from_raw_parts(
                pr.epochs.cast::<u8>(),
                n * size_of::<SiftDerivedEpoch>(),
            );
            let b = core::slice::from_raw_parts(
                cr.epochs.cast::<u8>(),
                n * size_of::<SiftDerivedEpoch>(),
            );
            return a == b;
        }
        if pr.epoch_levels != 0 {
            derived_read_epoch_tree(
                index,
                &pr.validated,
                pr.epoch_levels,
                pr.epoch_pages,
                cr.epochs,
                ptr::null_mut(),
            )
        } else {
            derived_read_epochs(index, &pr.validated, cr.epochs, ptr::null_mut())
        }
    }
}

/// Writes legacy epoch chain (`sift_derived_write_epochs`).
///
/// # Safety
/// All pointers must be valid.
#[allow(dead_code)]
pub(crate) unsafe fn derived_write_epochs(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    old: *const SiftDerivedLedger,
    pgen: u64,
    guard: *mut c_void,
    pages: *mut u32,
    below: u32,
) -> u32 {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_WRITE_EPOCHS,
    );
    let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
    let mut head = INVALID_BLOCK_NUMBER;
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, guard);
        pg_rs_call(index, |eb| {
            sift_rs_derived_write_epochs_io(&host, ledger, old, pgen, below, pages, &mut head, eb)
        });
    }
    head
}

/// Writes Format 2.5 epoch tree (`sift_derived_write_epoch_tree`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) unsafe fn derived_write_epoch_tree(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    old: *const SiftDerivedLedger,
    pgen: u64,
    guard: *mut c_void,
    pages: *mut u32,
    below: u32,
    levels_out: *mut u16,
    npages_out: *mut u32,
) -> u32 {
    let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
    let mut head = INVALID_BLOCK_NUMBER;
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, guard);
        let allow_lz4 = sift_host_colz_available(SIFT_CC_ALG_LZ4);
        pg_rs_call(index, |eb| {
            sift_rs_derived_write_epoch_tree_io(
                &host, ledger, old, pgen, below, allow_lz4, pages, levels_out, npages_out,
                &mut head, eb,
            )
        });
    }
    head
}

/// Reads first record and header of a derived ledger (`sift_derived_ledger_first`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ledger_first(
    index: *mut c_void,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    first: *mut SiftDerivedRecord,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        header.write(SiftDerivedLinkHeader::default());
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return false;
        }
        if mi.has_dir {
            let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
            sift_derived_dir_read(index, meta, &mut ledger, true, first);
            header.write(ledger.header);
            return mi.derived_links > 0;
        }
        sift_host_derived_chain_read_first(index, meta, header, first)
    }
}

/// Reads and validates the scope root record (`sift_derived_scope_root`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_scope_root(
    index: *mut c_void,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    root: *mut SiftDerivedRecord,
) -> bool {
    // SAFETY: `index`, `meta`, `header`, `root` are valid.
    unsafe {
        if !sift_derived_ledger_first(index, meta, header, root) {
            return false;
        }
        let rr = &*root;
        if rr.link.src_gen != 1
            || rr.link.derived_gen == 0
            || rr.link.derived_gen != rr.part.part_gen
            || (rr.part.flags & (SIFT_PART_FLAG_SCOPE as u16)) == 0
        {
            sift_host_derived_corrupt(
                index,
                c"The derived scope ledger has an invalid summary root.".as_ptr(),
            );
        }
        true
    }
}

unsafe fn read_ledger(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
    stream: bool,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_READ_LEDGER,
    );
    // SAFETY: zero live `Drop` locals across PG allocations / I/O.
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        ptr::write_bytes(ledger, 0, 1);
        (*ledger).links_base_rows = (mi.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
        (*ledger).scope_absorbed = (mi.compat_flags & SIFT_F24_SCOPE_ABSORBED) != 0;
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return;
        }
        if header_only && !mi.has_dir {
            let _ =
                sift_derived_ledger_first(index, meta, &raw mut (*ledger).header, ptr::null_mut());
            return;
        }
        if stream {
            (*ledger).input = sift_spool_budget(sift_host_derived_maint_budget_div(2));
        }
        if !header_only && mi.is_preagg {
            (*ledger).verdict = sift_host_derived_preagg_verdict(index);
        }
        if mi.has_dir {
            sift_derived_dir_read(index, meta, ledger, header_only, ptr::null_mut());
            if !(*ledger).verdict.is_null() {
                sift_host_derived_preagg_verdict_certify(
                    (*ledger).verdict,
                    (*ledger).lookup_certified,
                    (*ledger).certified_lookup.as_ptr(),
                );
            }
            return;
        }
        sift_host_derived_chain_read_full(index, meta, ledger, stream);
    }
}

/// Reads a derived ledger (`sift_derived_ledger_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ledger_read(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
) {
    // SAFETY: delegates to `read_ledger`.
    unsafe { read_ledger(index, meta, ledger, header_only, false) };
}

/// Reads previous derived ledger (streaming for non-scope indexes) (`sift_derived_previous`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_previous(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
) {
    // SAFETY: `index` and `meta` are valid.
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        read_ledger(index, meta, ledger, false, !mi.is_scope);
    }
}

/// Computes retirement diff `SiftBlockSort` between `ledger` and `previous` (called by PG publish shim).
///
/// # Safety
/// `ledger` and `previous` must be valid.
pub unsafe extern "C" fn sift_rs_derived_retirement_diff_build(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> *mut c_void {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_RETIREMENT_DIFF,
    );
    // SAFETY: zero live `Drop` locals across PG bsort calls.
    unsafe {
        if previous.is_null()
            || (*previous).n == 0
            || (!(*ledger).input.is_null() && (*ledger).input == (*previous).input)
        {
            return ptr::null_mut();
        }
        let sort = sift_host_derived_bsort_begin(sift_host_derived_maint_budget_div(8));
        let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
        let put_fn: SiftRetirePutFn = sift_host_derived_retire_put_try;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_retirement_diff_io(ledger, previous, get_fn, sort, put_fn, eb)
        });
        sift_bsort_finish(sort);
        sort
    }
}

/// Retires superseded parts and directory blocks (called by PG publish shim).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_derived_retire_records(
    index: *mut c_void,
    sort: *mut c_void,
    previous: *const SiftDerivedLedger,
    horizon: u64,
    blocks: *mut u32,
    nblocks: c_int,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_RETIRE_RECORDS,
    );
    // SAFETY: zero live `Drop` locals across PG allocations / FSM releases.
    unsafe {
        let part_cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift derived retirement".as_ptr(),
        );
        let mut batch = [SiftExtentC {
            start: 0,
            nblocks: 0,
        }; SIFT_FSM_QUEUE_CAP];
        let mut nbatch: c_int = 0;
        let mut seen = 0u64;
        #[cfg(feature = "testing")]
        let live = host_alloc_bytes(size_of::<u64>(), true).cast::<u64>();
        let mut data: *const u8 = ptr::null();
        let mut len: u32 = 0;
        while !sort.is_null() && sift_bsort_next_raw(sort, &mut data, &mut len) {
            if (len as usize) == size_of::<u64>() {
                ptr::copy_nonoverlapping(data, (&raw mut seen).cast::<u8>(), size_of::<u64>());
                continue;
            }
            let mut desc = MaybeUninit::<crate::f2_derived_compact_ffi::SiftPartDesc>::zeroed();
            ptr::copy_nonoverlapping(
                data,
                desc.as_mut_ptr().cast::<u8>(),
                size_of::<crate::f2_derived_compact_ffi::SiftPartDesc>(),
            );
            let desc = desc.assume_init();
            if desc.part_gen == seen {
                continue;
            }
            seen = desc.part_gen;
            if (desc.flags & (SIFT_PART_FLAG_INLINE_STREAM as u16)) != 0
                && (desc.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
                && (desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            {
                let one = SiftExtentC {
                    start: desc.header_blk,
                    nblocks: 1,
                };
                derived_retire_push(index, batch.as_mut_ptr(), &mut nbatch, &one, 1, horizon);
                continue;
            }
            let outer = MemoryContextSwitchTo(part_cx);
            #[cfg(feature = "testing")]
            sift_host_derived_test_track_retired(part_cx, live);
            let mut n: c_int = 0;
            let ext = sift_host_derived_part_blocks(index, &desc, &mut n);
            derived_retire_push(index, batch.as_mut_ptr(), &mut nbatch, ext, n, horizon);
            MemoryContextSwitchTo(outer);
            MemoryContextReset(part_cx);
        }
        MemoryContextDelete(part_cx);
        if !sort.is_null() {
            sift_bsort_end(sort.cast());
        }
        if nblocks > 0 && !blocks.is_null() {
            let bsl = core::slice::from_raw_parts_mut(blocks, nblocks as usize);
            bsl.sort_unstable();
        }
        let sorted_blks = if nblocks > 0 && !blocks.is_null() {
            core::slice::from_raw_parts(blocks, nblocks as usize)
        } else {
            &[]
        };
        for i in 0..((*previous).nblocks as usize) {
            let blk = *(*previous).blocks.add(i);
            if sorted_blks.binary_search(&blk).is_err() {
                let one = SiftExtentC {
                    start: blk,
                    nblocks: 1,
                };
                derived_retire_push(index, batch.as_mut_ptr(), &mut nbatch, &one, 1, horizon);
            }
        }
        if nbatch > 0 {
            sift_fsm_release(index, batch.as_ptr(), nbatch, horizon);
        }
    }
}

/// Estimates WAL/page write cost of publishing a scope ledger (`sift_derived_ledger_write_cost`).
///
/// # Safety
/// `index` and `previous` must be valid.
pub(crate) unsafe fn derived_ledger_write_cost(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
) -> u64 {
    const LINK_CAP: u64 = 23;
    // SAFETY: `index` and `previous` are valid.
    unsafe {
        let mut extents = (*previous).nblocks as u64;
        for i in 0..((*previous).n as usize) {
            let r = &*(*previous).records.add(i);
            if r.link.derived_gen != 0 {
                extents += sift_host_derived_part_extents_cost(index, &r.part);
            }
        }
        let chain_pages = (((*previous).n as u64).max(1) + 1 + LINK_CAP - 1) / LINK_CAP;
        let releases = (extents + (SIFT_FSM_QUEUE_CAP as u64) - 1) / (SIFT_FSM_QUEUE_CAP as u64);
        sift_maint_page_write_cost(index, 4 + chain_pages + 5 * releases)
    }
}

/// Writes and publishes a derived ledger with pages allocated below `below` (`sift_derived_ledger_write_below`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ledger_write_below(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut c_void,
    below: u32,
) {
    // SAFETY: computes `reuse_syn` in Rust and delegates atomic WAL/metapage publish to PG shim.
    unsafe {
        let mut reuse_syn = false;
        if !previous.is_null()
            && (*ledger).n == (*previous).n
            && (*ledger).n > 0
            && (*ledger).header.link_mode == (*previous).header.link_mode
            && (*ledger).header.total_linked_rows == (*previous).header.total_linked_rows
            && (*ledger).header.total_derived_bytes == (*previous).header.total_derived_bytes
        {
            let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_derived_ledgers_equal_io(ledger, previous, get_fn, true, &mut reuse_syn, eb)
            });
        }
        sift_host_derived_ledger_write_below_pg(index, ledger, previous, parts, below, reuse_syn);
    }
}

/// Writes and publishes a derived ledger (`sift_derived_ledger_write`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ledger_write(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut c_void,
) {
    // SAFETY: delegates with `INVALID_BLOCK_NUMBER`.
    unsafe {
        sift_derived_ledger_write_below(index, ledger, previous, parts, INVALID_BLOCK_NUMBER)
    };
}

/// Counts directory pages rewritten by CoW below `below` (`sift_derived_dir_touched_pages`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_dir_touched_pages(
    previous: *const SiftDerivedLedger,
    records: *const SiftDerivedRecord,
    moved_gens: *const CU64SetPrefix,
    below: u32,
) -> u32 {
    // SAFETY: zero live `Drop` locals across PG allocations.
    unsafe {
        let mut gens: *mut u64 = ptr::null_mut();
        let mut nmoved: c_int = 0;
        if !moved_gens.is_null() && (*moved_gens).n > 0 {
            let rset = &*moved_gens;
            gens = host_alloc_bytes((rset.n as usize) * size_of::<u64>(), false).cast::<u64>();
            let lim = rset.mask + 1;
            for s in 0..lim {
                if ((*rset.used.add((s >> 6) as usize) >> (s & 63)) & 1) != 0 {
                    gens.add(nmoved as usize).write(*rset.key.add(s as usize));
                    nmoved += 1;
                }
            }
        }
        let mut touched: u32 = 1;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_dir_touched_pages(
                previous,
                records,
                gens,
                nmoved,
                below,
                &mut touched,
                eb,
            )
        });
        if !gens.is_null() {
            sift_host_free(gens.cast());
        }
        touched
    }
}

/// Writes a derived directory (V2/V3/V4) (`sift_derived_dir_write`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dir_write(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    pgen: u64,
    guard: *mut c_void,
    blocks: *mut *mut u32,
    nblocks: *mut c_int,
    below: u32,
) -> u32 {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_DIR_WRITE,
    );
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_LAYOUT);
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_FILL_NODE);
    // SAFETY: zero live `Drop` locals across PG I/O.
    unsafe {
        let want_v4 = sift_derived_dir_wants_v4(ledger, previous);
        #[cfg(feature = "testing")]
        let (v4, v3, legacy_21) = {
            let leg = (*ledger).legacy;
            (
                leg == 25 || (leg == 0 && want_v4),
                leg == 0 || leg == 23 || leg == 25,
                leg == 21,
            )
        };
        #[cfg(not(feature = "testing"))]
        let (v4, v3, legacy_21) = (want_v4, true, false);
        if v4 {
            return sift_derived_v4_dir_write(
                index, ledger, previous, pgen, guard, blocks, nblocks, below,
            );
        }
        let mut io = MaybeUninit::<SiftDerivedPgIoCtxC>::zeroed();
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, guard);
        let has_old =
            !previous.is_null() && (*previous).keyed && !(*previous).v4 && (*previous).nleaves > 0;
        let old = if has_old {
            shape_of(
                (*previous).n,
                (*previous).nleaves,
                (*previous).leaf_end,
                true,
                (*previous).lookup_certified,
                (*previous).v3,
                (*previous).v4,
            )
        } else {
            MaybeUninit::<DirShape>::zeroed().assume_init()
        };
        let validate = below == INVALID_BLOCK_NUMBER
            && old.levels != 0
            && old.v3 == v3
            && !(*ledger).input.is_null()
            && !previous.is_null()
            && (*ledger).input == (*previous).input
            && (v3
                || (((*ledger).lookup_certified == (*previous).lookup_certified
                    || (*previous).nleaves <= (CERT_BRANCH_CAP as c_int))
                    && !((*ledger).lookup_certified
                        && old.levels == 1
                        && (*ledger).n > CERT_ROOT_LEAF_CAP)));
        let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
        let mut nroot: c_int = 0;
        let out_p = (*ledger).output.cast::<CDerivedOutput>();
        let (stream_ctx, stream_next): (*mut c_void, Option<SiftRecNextTryFn>) =
            if !out_p.is_null() && (*out_p).records.is_null() {
                ((*out_p).sort, Some(sift_derived_bsort_next_try))
            } else {
                (ptr::null_mut(), None)
            };
        if validate && v3 && old.levels > 1 {
            nroot = entry_count(&old, old.levels - 1, 0);
            root_branches =
                host_alloc_bytes((nroot as usize) * size_of::<DerivedBranchEntry>(), false)
                    .cast::<DerivedBranchEntry>();
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(
                crate::f2c_preagg_derived_ffi::F2C_PV_V3_READ_ROOT_BRANCHES,
            );
            sift_derived_read_root_branches_raw(
                index,
                (*previous).root_blk,
                0,
                DERIVED_DIR_V3_MAGIC,
                DERIVED_ROOT_V3_SIZE,
                root_branches,
                nroot,
            );
        }
        let mut reused = 0u64;
        let mut root = INVALID_BLOCK_NUMBER;
        let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
        let prev_get: Option<SiftRecGetTryFn> = if previous.is_null() {
            None
        } else {
            Some(sift_derived_rec_get_try)
        };
        pg_rs_call(index, |eb| {
            sift_rs_derived_v2_v3_dir_write(
                &host,
                ledger,
                previous,
                ledger.cast_mut().cast(),
                get_fn,
                stream_ctx,
                stream_next,
                previous.cast_mut().cast(),
                prev_get,
                v3,
                legacy_21,
                validate,
                root_branches,
                nroot,
                pgen,
                below,
                blocks,
                nblocks,
                &mut reused,
                &mut root,
                eb,
            )
        });
        if !root_branches.is_null() {
            sift_host_free(root_branches.cast());
        }
        #[cfg(feature = "testing")]
        {
            sift_link_reused += reused;
        }
        root
    }
}
