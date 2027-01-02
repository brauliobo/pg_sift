use super::derived_retire_push;
use super::dir::{
    CDerivedMetaInfo, CERT_BRANCH_CAP, CERT_ROOT_LEAF_CAP, DERIVED_DIR_V3_MAGIC, DERIVED_ROOT_V3_SIZE,
    MemoryContextDelete, MemoryContextReset, SIFT_F24_SCOPE_ABSORBED, SIFT_FSM_QUEUE_CAP,
    SIFT_ROCOMPAT_SCOPE_BASE_ROWS, entry_count, shape_of, sift_bsort_finish, sift_bsort_next_raw,
    sift_derived_dir_read, sift_derived_read_root_branches_raw, sift_f2c_current_mem_ctx, sift_fsm_release,
    sift_host_derived_bsort_begin, sift_host_derived_chain_read_first, sift_host_derived_chain_read_full,
    sift_host_derived_corrupt, sift_host_derived_ledger_write_below_pg, sift_host_derived_maint_budget_div,
    sift_host_derived_meta_info, sift_host_derived_part_blocks, sift_host_derived_part_extents_cost,
    sift_maint_page_write_cost, sift_mem_allocset_create,
};
#[cfg(feature = "testing")]
use super::dir::{sift_host_derived_test_track_retired, sift_link_reused, sift_test_epoch_pages_read};
use crate::c::CAbiHost;
use crate::f2::preagg::common::host_alloc_array;
use crate::host::{UncommittedGuard, sift_bsort_end};
use crate::preagg::derived::abi::{
    DerivedBranchEntry, DirShape, RecordSort, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::preagg::derived::io::sift_rs_derived_v2_v3_dir_write;
use crate::preagg::derived::io_read::{ledgers_equal, retirement_diff};
use crate::preagg::derived::pages::DirPages;
use crate::preagg::derived::v4::sift_derived_dir_wants_v4;
use crate::preagg::derived::v4_api::sift_derived_v4_dir_write;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::{
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_SCOPE,
};
use sift_abi::handles::SiftColMetaPageData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::host_io::epochs::{read_epoch_chain_io, read_epoch_tree_io};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::spool::RecordSpool;
pub(crate) fn derived_epochs_current(
    index: Option<&sift_abi::HostRel>,
    pr: &SiftDerivedLedger,
    cr: &SiftDerivedLedger,
) -> bool {
    let Some(index) = index else {
        return false;
    };
    unsafe {
        if pr.validated.count != cr.validated.count || pr.has_dv != cr.has_dv {
            return false;
        }
        if pr.validated.count == 0 {
            return true;
        }
        if !pr.epochs.is_empty() {
            return pr.epochs[..] == cr.epochs[..];
        }
        let check = (!cr.epochs.is_empty()).then_some(&cr.epochs[..]);
        let mut same = true;
        crate::pg_result(index.as_ptr(), || {
            let pages = &mut DirPages::reading(index);
            let pages_read;
            (same, pages_read) = if pr.epoch_levels != 0 {
                let levels = pr.epoch_levels;
                let read = read_epoch_tree_io(pages, &CAbiHost, &pr.validated, levels, pr.epoch_pages, check, false)?;
                (read.same, read.pages_read)
            } else {
                let read = read_epoch_chain_io(pages, &pr.validated, check, false)?;
                (read.same, read.pages_read)
            };
            #[cfg(feature = "testing")]
            {
                sift_test_epoch_pages_read += pages_read;
            }
            #[cfg(not(feature = "testing"))]
            let _: u64 = pages_read;
            Ok(())
        });
        same
    }
}
pub(crate) unsafe fn sift_derived_ledger_first(
    index: Option<&sift_abi::HostRel>,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    first: *mut SiftDerivedRecord,
) -> bool {
    unsafe {
        header.write(SiftDerivedLinkHeader::default());
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, &*meta.cast(), &mut mi);
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return false;
        }
        if mi.has_dir {
            let mut ledger = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
            sift_derived_dir_read(
                index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                meta.cast(),
                &mut ledger,
                true,
                first,
            );
            header.write(ledger.header);
            return mi.derived_links > 0;
        }
        sift_host_derived_chain_read_first(index, &*meta.cast(), &mut *header, first.as_mut())
    }
}
pub(crate) unsafe fn sift_derived_scope_root(
    index: &sift_abi::HostRel,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    root: *mut SiftDerivedRecord,
) -> bool {
    unsafe {
        if !sift_derived_ledger_first(Some(index), meta, header, root) {
            return false;
        }
        let rr = &*root;
        if rr.link.src_gen != 1
            || rr.link.derived_gen == 0
            || rr.link.derived_gen != rr.part.part_gen
            || (rr.part.flags & (SIFT_PART_FLAG_SCOPE as u16)) == 0
        {
            sift_host_derived_corrupt(
                index.as_ptr(),
                c"The derived scope ledger has an invalid summary root.".as_ptr(),
            );
        }
        true
    }
}
#[inline]
const fn derived_ledger_should_spool(nrecords: u64, record_bytes: u64, budget_bytes: u64) -> bool {
    if nrecords == 0 || record_bytes == 0 {
        return false;
    }
    match nrecords.checked_mul(record_bytes) {
        Some(total) => total > budget_bytes,
        None => true,
    }
}

fn read_ledger(
    index: Option<&sift_abi::HostRel>,
    meta: &crate::preagg::api::abi::CColMetaPageData,
    ledger: &mut SiftDerivedLedger,
    header_only: bool,
    stream: bool,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_READ_LEDGER);
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        *ledger = sift_pg_base::zero::FromZeros::new_zeroed();
        ledger.links_base_rows = (mi.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
        ledger.scope_absorbed = (mi.compat_flags & SIFT_F24_SCOPE_ABSORBED) != 0;
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return;
        }
        if header_only && !mi.has_dir {
            let _ =
                sift_derived_ledger_first(index, ptr::from_ref(meta).cast(), &raw mut ledger.header, ptr::null_mut());
            return;
        }
        let spool_budget = sift_host_derived_maint_budget_div(2);
        let use_spool = stream
            && !header_only
            && derived_ledger_should_spool(
                u64::from(mi.derived_links),
                size_of::<SiftDerivedRecord>() as u64,
                spool_budget as u64,
            );
        if use_spool {
            ledger.input = Some(crate::pg_result_val(index, || RecordSpool::begin(spool_budget)));
        }
        if !header_only && mi.is_preagg {
            ledger.verdict = crate::preagg::pdl::preagg::sift_preagg_verdict(index).cast();
        }
        if mi.has_dir {
            sift_derived_dir_read(
                index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                ptr::from_ref(meta).cast(),
                ledger,
                header_only,
                ptr::null_mut(),
            );
            if let Some(verdict) = ledger.verdict.cast::<sift_pg_f2_storage::host::SiftJournalVerdict>().as_mut() {
                crate::preagg::pdl::preagg::sift_preagg_verdict_certify(
                    verdict,
                    ledger.lookup_certified.then_some(&ledger.certified_lookup),
                );
            }
            return;
        }
        sift_host_derived_chain_read_full(index, meta, ledger);
    }
}
pub unsafe extern "C" fn sift_derived_ledger_read(
    index: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
) {
    unsafe { read_ledger(index.cast::<sift_abi::HostRel>().as_ref(), &*meta.cast(), &mut *ledger, header_only, false) };
}
pub(crate) fn sift_derived_previous(
    index: Option<&sift_abi::HostRel>,
    meta: &crate::preagg::api::abi::CColMetaPageData,
    ledger: &mut SiftDerivedLedger,
) {
    {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta, &mut mi);
        read_ledger(index, meta, ledger, false, !mi.is_scope);
    }
}
pub unsafe fn sift_rs_derived_retirement_diff_build(
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
) -> *mut c_void {
    use sift_f2_derived::ledger_ops::compare_ledger_records;
    use std::collections::{HashMap, HashSet};

    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETIREMENT_DIFF);
    unsafe {
        let Some(previous) = previous.filter(|p| p.n != 0 && !ledger.shares_records(p)) else {
            return ptr::null_mut();
        };
        let budget = sift_host_derived_maint_budget_div(8);
        let cur_n = ledger.len();
        let prev_n = previous.len();
        let link_mode = ledger.header.link_mode;
        let live_cap = (budget / 32).max(4096);
        let retired_cap = (budget / 512).max(256);

        // Single-pass O(N) sorted merge-diff in memory bounded by `budget`.
        // Only genuinely retired parts are inserted into `bsort`; if the
        // in-memory sets exceed `budget`, falls back to the full `bsort` path.
        let mut live_gens: HashSet<u64> = HashSet::new();
        let mut retired: HashMap<u64, crate::shared::SiftPartDesc> = HashMap::new();
        let mut spilled = false;

        let merge_res: Result<(), sift_host::SiftError> = (|| {
            let mut i = 0usize;
            let mut next_rec = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
            let mut have_next = false;
            let mut last_live_gen = 0u64;
            let mut last_retired_gen = 0u64;
            let mut record_live = |ndg: u64| -> bool {
                if ndg != 0 && ndg != last_live_gen {
                    last_live_gen = ndg;
                    live_gens.insert(ndg);
                    if live_gens.len() >= live_cap {
                        spilled = true;
                        return true;
                    }
                }
                false
            };

            for j in 0..prev_n {
                let old = previous.record(j)?;
                let old_sg = old.link.src_gen;
                let old_dg = old.link.derived_gen;

                for cur in i..cur_n {
                    if !have_next {
                        next_rec = ledger.record(cur)?;
                        have_next = true;
                    }
                    if compare_ledger_records(
                        link_mode,
                        next_rec.link.src_gen,
                        next_rec.link.derived_gen,
                        next_rec.granule,
                        old_sg,
                        old_dg,
                        old.granule,
                    ) >= 0
                    {
                        break;
                    }
                    if record_live(next_rec.link.derived_gen) {
                        return Ok(());
                    }
                    i = cur + 1;
                    have_next = false;
                }

                if i < cur_n {
                    if !have_next {
                        next_rec = ledger.record(i)?;
                        have_next = true;
                    }
                    let nsg = next_rec.link.src_gen;
                    let ndg = next_rec.link.derived_gen;
                    if nsg == old_sg && ndg == old_dg && (link_mode == 0 || next_rec.granule == old.granule) {
                        if record_live(ndg) {
                            return Ok(());
                        }
                        i += 1;
                        have_next = false;
                        continue;
                    }
                }

                if old_dg != 0 && old_dg != last_retired_gen {
                    last_retired_gen = old_dg;
                    retired.entry(old_dg).or_insert(old.part);
                    if retired.len() >= retired_cap {
                        spilled = true;
                        return Ok(());
                    }
                }
            }

            for cur in i..cur_n {
                let r = if have_next {
                    have_next = false;
                    next_rec
                } else {
                    ledger.record(cur)?
                };
                if record_live(r.link.derived_gen) {
                    return Ok(());
                }
            }
            Ok(())
        })();

        if merge_res.is_err() {
            drop(live_gens);
            drop(retired);
            pg_global::result(|| merge_res);
            return ptr::null_mut();
        }

        if !spilled {
            if retired.is_empty() {
                return ptr::null_mut();
            }
            retired.retain(|dg, _| !live_gens.contains(dg));
            drop(live_gens);
            if retired.is_empty() {
                return ptr::null_mut();
            }
            let sort = sift_host_derived_bsort_begin(budget);
            let put_res: Result<(), sift_host::SiftError> = (|| {
                for (dg, part) in &retired {
                    sift_pg_base::pg::pg_try_call(|| {
                        crate::f2::preagg::common::sift_bsort_put_raw(
                            sort.cast(),
                            *dg,
                            ptr::from_ref(part).cast::<u8>(),
                            size_of::<crate::shared::SiftPartDesc>() as u32,
                        );
                    })?;
                }
                Ok(())
            })();
            drop(retired);
            if put_res.is_err() {
                sift_bsort_end(sort.cast());
                pg_global::result(|| put_res);
            }
            sift_bsort_finish(sort.cast());
            return sort;
        }

        drop(live_gens);
        drop(retired);
        let sort = sift_host_derived_bsort_begin(budget);
        pg_global::result(|| retirement_diff(ledger, previous, NonNull::new_unchecked(sort.cast())));
        sift_bsort_finish(sort.cast());
        sort
    }
}
pub unsafe fn sift_rs_derived_retire_records(
    index: Option<&sift_abi::HostRel>,
    sort: *mut c_void,
    previous: &SiftDerivedLedger,
    horizon: u64,
    blocks: *mut u32,
    nblocks: c_int,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETIRE_RECORDS);
    unsafe {
        let part_cx = sift_mem_allocset_create(sift_f2c_current_mem_ctx(), c"sift derived retirement".as_ptr());
        let mut batch = [CSiftExtent { start: 0, nblocks: 0 }; SIFT_FSM_QUEUE_CAP];
        let mut nbatch: c_int = 0;
        let mut seen = 0u64;
        #[cfg(feature = "testing")]
        let live = host_alloc_array::<u64>(1, true);
        let mut data = ptr::null();
        let mut len: u32 = 0;
        while !sort.is_null() && sift_bsort_next_raw(sort.cast(), &mut data, &mut len) {
            if (len as usize) == size_of::<u64>() {
                sift_pg_base::guard::copy_opt(data, (&raw mut seen).cast::<u8>(), size_of::<u64>());
                continue;
            }
            if len as usize != size_of::<crate::shared::SiftPartDesc>() {
                crate::preagg::pdl::derived_run::derived_damage(index, "unexpected retirement record size");
            }
            let desc = data.cast::<crate::shared::SiftPartDesc>().read_unaligned();
            if desc.part_gen == seen {
                continue;
            }
            seen = desc.part_gen;
            if (desc.flags & (SIFT_PART_FLAG_INLINE_STREAM as u16)) != 0
                && (desc.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
                && (desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            {
                let one = CSiftExtent { start: desc.header_blk, nblocks: 1 };
                derived_retire_push(index, &mut batch, &mut nbatch, &[one], horizon);
                continue;
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
            #[cfg(feature = "testing")]
            sift_host_derived_test_track_retired(sift_pg_base::pg::context(part_cx.cast()), &mut *live);
            let mut n: c_int = 0;
            let ext = sift_host_derived_part_blocks(index, &desc, &mut n);
            derived_retire_push(
                index,
                &mut batch,
                &mut nbatch,
                sift_pg_base::guard::opt_slice(ext, n.max(0) as usize),
                horizon,
            );
            drop(_mcxt);
            MemoryContextReset(part_cx.cast());
        }
        MemoryContextDelete(part_cx.cast());
        if !sort.is_null() {
            sift_bsort_end(sort.cast());
        }
        if nblocks > 0 && !blocks.is_null() {
            let bsl = sift_pg_base::guard::opt_slice_mut(blocks, nblocks.max(0) as usize);
            bsl.sort_unstable();
        }
        let sorted_blks = if nblocks > 0 && !blocks.is_null() {
            sift_pg_base::guard::opt_slice(blocks, nblocks.max(0) as usize)
        } else {
            &[]
        };
        for &blk in &previous.blocks[..] {
            if sorted_blks.binary_search(&blk).is_err() {
                let one = CSiftExtent { start: blk, nblocks: 1 };
                derived_retire_push(index, &mut batch, &mut nbatch, &[one], horizon);
            }
        }
        if nbatch > 0 {
            sift_fsm_release(index, &batch[..nbatch.max(0) as usize], horizon);
        }
    }
}
pub(crate) fn derived_ledger_write_cost(index: &sift_abi::HostRel, previous: &SiftDerivedLedger) -> u64 {
    use crate::f2::consts::LINK_CAP;
    unsafe {
        let mut extents = previous.blocks.len() as u64;
        for r in &previous.records[..] {
            if r.link.derived_gen != 0 {
                extents += sift_host_derived_part_extents_cost(index, &r.part);
            }
        }
        let chain_pages = ((previous.n as u64).max(1) + 1 + LINK_CAP as u64 - 1) / LINK_CAP as u64;
        let releases = (extents + (SIFT_FSM_QUEUE_CAP as u64) - 1) / (SIFT_FSM_QUEUE_CAP as u64);
        sift_maint_page_write_cost(Some(index), 4 + chain_pages + 5 * releases)
    }
}
pub(crate) fn sift_derived_ledger_write_below(
    index: &sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    parts: &mut UncommittedGuard,
    below: u32,
) {
    unsafe {
        let mut reuse_syn = false;
        if let Some(prev) = previous
            && ledger.n == prev.n
            && ledger.n > 0
            && ledger.header.link_mode == prev.header.link_mode
            && ledger.header.total_linked_rows == prev.header.total_linked_rows
            && ledger.header.total_derived_bytes == prev.header.total_derived_bytes
        {
            reuse_syn = crate::pg_result_val(Some(index), || ledgers_equal(ledger, prev, true));
        }
        sift_host_derived_ledger_write_below_pg(index, ledger, previous, parts, below, reuse_syn);
    }
}
pub unsafe extern "C" fn sift_derived_ledger_write(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: &mut UncommittedGuard,
) {
    unsafe { sift_derived_ledger_write_below(&*index, &*ledger, previous.as_ref(), parts, INVALID_BLOCK_NUMBER) };
}
pub(crate) unsafe fn sift_derived_dir_write(
    index: *mut sift_abi::HostRel,
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
    pgen: u64,
    guard: &mut UncommittedGuard,
    blocks: &mut *mut u32,
    nblocks: &mut c_int,
    below: u32,
) -> u32 {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_DIR_WRITE);
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_LAYOUT);
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_FILL_NODE);
    unsafe {
        let want_v4 = sift_derived_dir_wants_v4(ledger, previous);
        #[cfg(feature = "testing")]
        let (v4, v3, legacy_21) = {
            let leg = ledger.legacy;
            (leg == 25 || (leg == 0 && want_v4), leg == 0 || leg == 23 || leg == 25, leg == 21)
        };
        #[cfg(not(feature = "testing"))]
        let (v4, v3, legacy_21) = (want_v4, true, false);
        if v4 {
            return sift_derived_v4_dir_write(&*index, ledger, previous, pgen, guard, blocks, nblocks, below);
        }
        let mut pages = DirPages::writing(&*index, guard);
        let prev_old = previous.filter(|prev| prev.keyed && !prev.v4 && !prev.leaf_ends.is_empty());
        let old = if let Some(previous_ref) = prev_old {
            shape_of(
                previous_ref.n,
                previous_ref.leaf_ends,
                true,
                previous_ref.lookup_certified,
                previous_ref.v3,
                previous_ref.v4,
            )
        } else {
            <DirShape as FromZeros>::new_zeroed()
        };
        let same_backing = previous.is_some_and(|prev| ledger.shares_records(prev));
        let validate = below == INVALID_BLOCK_NUMBER
            && old.levels != 0
            && old.v3 == v3
            && same_backing
            && (v3
                || previous.is_some_and(|prev| {
                    (ledger.lookup_certified == prev.lookup_certified
                        || prev.leaf_ends.len() <= CERT_BRANCH_CAP as usize)
                        && !(ledger.lookup_certified && old.levels == 1 && ledger.n > CERT_ROOT_LEAF_CAP)
                }));
        let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
        let mut nroot: c_int = 0;
        if let Some(prev) = prev_old.filter(|_| validate && v3 && old.levels > 1) {
            nroot = entry_count(&old, old.levels - 1, 0);
            root_branches = host_alloc_array::<DerivedBranchEntry>(nroot as usize, false);
            crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_V3_READ_ROOT_BRANCHES);
            sift_derived_read_root_branches_raw(
                index.cast::<sift_abi::HostRel>().as_ref(),
                prev.root_blk,
                0,
                DERIVED_DIR_V3_MAGIC,
                DERIVED_ROOT_V3_SIZE,
                sift_pg_base::guard::opt_slice_mut(root_branches, nroot.max(0) as usize),
            );
        }
        let mut reused = 0u64;
        let mut root = INVALID_BLOCK_NUMBER;
        crate::pg_result(index, || {
            sift_rs_derived_v2_v3_dir_write(
                &mut pages,
                ledger,
                previous,
                ledger.output.sort.map(RecordSort::raw),
                v3,
                legacy_21,
                validate,
                sift_pg_base::guard::opt_slice(root_branches, nroot.max(0) as usize),
                pgen,
                below,
                blocks,
                nblocks,
                &mut reused,
                &mut root,
            )
        });
        sift_pg_base::guard::free_opt(root_branches);
        #[cfg(feature = "testing")]
        {
            sift_link_reused += reused;
        }
        root
    }
}
