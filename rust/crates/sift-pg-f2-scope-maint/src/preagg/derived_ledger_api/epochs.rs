use super::dir::{
    CDerivedMetaInfo, CERT_BRANCH_CAP, CERT_ROOT_LEAF_CAP, DERIVED_DIR_V3_MAGIC,
    DERIVED_ROOT_V3_SIZE, MemoryContextDelete, MemoryContextReset, SIFT_F24_SCOPE_ABSORBED,
    SIFT_FSM_QUEUE_CAP, SIFT_ROCOMPAT_SCOPE_BASE_ROWS, SiftDerivedPgIoCtxC, entry_count, shape_of,
    sift_bsort_finish, sift_bsort_next_raw, sift_derived_dir_read, sift_derived_io_host_make,
    sift_derived_read_root_branches_raw, sift_f2c_current_mem_ctx, sift_fsm_release,
    sift_host_derived_bsort_begin, sift_host_derived_chain_read_first,
    sift_host_derived_chain_read_full, sift_host_derived_corrupt,
    sift_host_derived_ledger_write_below_pg, sift_host_derived_maint_budget_div,
    sift_host_derived_meta_info, sift_host_derived_part_blocks,
    sift_host_derived_part_extents_cost, sift_host_derived_preagg_verdict,
    sift_host_derived_preagg_verdict_certify, sift_maint_page_write_cost, sift_mem_allocset_create,
    sift_spool_budget,
};
#[cfg(feature = "testing")]
use super::dir::{
    sift_host_derived_test_track_retired, sift_link_reused, sift_test_epoch_pages_read,
};
use super::{CDerivedOutput, CU64SetPrefix, derived_retire_push};
use crate::f2::preagg::common::host_alloc_array;
use crate::host::sift_bsort_end;
use crate::preagg::derived::abi::{
    DerivedBranchEntry, DirShape, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::preagg::derived::epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use crate::preagg::derived::io::{
    sift_rs_derived_dir_touched_pages, sift_rs_derived_read_epoch_tree_io,
    sift_rs_derived_read_epochs_io, sift_rs_derived_v2_v3_dir_write,
};
use crate::preagg::derived::io_read::{
    sift_rs_derived_ledgers_equal_io, sift_rs_derived_retirement_diff_io,
};
use crate::preagg::derived::ops::SiftExtentC;
use crate::preagg::derived::v4::sift_derived_dir_wants_v4;
use crate::preagg::derived::v4_api::sift_derived_v4_dir_write;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::{
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_SCOPE,
};
use sift_abi::handles::SiftColMetaPageData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
unsafe fn read_epochs(
    index: *mut sift_abi::HostRel,
    read: impl FnOnce(
        &crate::preagg::derived::io::SiftDerivedIoHostC,
        &mut bool,
        &mut u64,
    ) -> Result<(), sift_host::SiftError>,
) -> bool {
    let mut io = SiftDerivedPgIoCtxC::default();
    let mut same = true;
    let mut pages_read = 0u64;
    unsafe {
        let host = sift_derived_io_host_make(&raw mut io, index, ptr::null_mut());
        crate::pg_result(index, || read(&host, &mut same, &mut pages_read));
        #[cfg(feature = "testing")]
        {
            sift_test_epoch_pages_read += pages_read;
        }
    }
    same
}
pub(crate) unsafe fn derived_read_epochs(
    index: *mut sift_abi::HostRel,
    mark: &SiftDerivedWatermark,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
) -> bool {
    unsafe {
        read_epochs(index, |host, same, pages_read| {
            sift_rs_derived_read_epochs_io(&*host, mark, check, ledger, same, pages_read)
        })
    }
}
pub(crate) unsafe fn derived_read_epoch_tree(
    index: *mut sift_abi::HostRel,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    check: *const SiftDerivedEpoch,
    ledger: *mut SiftDerivedLedger,
) -> bool {
    unsafe {
        read_epochs(index, |host, same, pages_read| {
            sift_rs_derived_read_epoch_tree_io(
                &*host,
                mark,
                levels,
                expected_pages,
                check,
                ledger,
                same,
                pages_read,
            )
        })
    }
}
pub(crate) unsafe fn derived_epochs_current(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    check: *const SiftDerivedLedger,
) -> bool {
    unsafe {
        let (pr, cr) = (&*previous, &*check);
        if pr.validated.count != cr.validated.count || pr.has_dv != cr.has_dv {
            return false;
        }
        if pr.validated.count == 0 {
            return true;
        }
        if !pr.epochs.is_null() {
            let n = pr.validated.count as usize;
            let a = sift_pg_base::guard::opt_slice(
                pr.epochs.cast::<u8>(),
                n * size_of::<SiftDerivedEpoch>(),
            );
            let b = sift_pg_base::guard::opt_slice(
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
pub(crate) unsafe fn sift_derived_ledger_first(
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    first: *mut SiftDerivedRecord,
) -> bool {
    unsafe {
        header.write(SiftDerivedLinkHeader::default());
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta.cast(), &mut mi);
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return false;
        }
        if mi.has_dir {
            let mut ledger = <SiftDerivedLedger as sift_pg_base::zero::FromZeros>::new_zeroed();
            sift_derived_dir_read(index, meta.cast(), &mut ledger, true, first);
            header.write(ledger.header);
            return mi.derived_links > 0;
        }
        sift_host_derived_chain_read_first(index, meta.cast(), header, first)
    }
}
pub(crate) unsafe fn sift_derived_scope_root(
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    header: *mut SiftDerivedLinkHeader,
    root: *mut SiftDerivedRecord,
) -> bool {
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

unsafe fn read_ledger(
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
    stream: bool,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_READ_LEDGER);
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta.cast(), &mut mi);
        *ledger = sift_pg_base::zero::FromZeros::new_zeroed();
        let ledger_ref = &mut *ledger;
        ledger_ref.links_base_rows = (mi.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
        ledger_ref.scope_absorbed = (mi.compat_flags & SIFT_F24_SCOPE_ABSORBED) != 0;
        if mi.derived_link_blk == INVALID_BLOCK_NUMBER {
            return;
        }
        if header_only && !mi.has_dir {
            let _ =
                sift_derived_ledger_first(index, meta, &raw mut ledger_ref.header, ptr::null_mut());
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
            ledger_ref.input = sift_spool_budget(spool_budget).cast();
        }
        if !header_only && mi.is_preagg {
            ledger_ref.verdict = sift_host_derived_preagg_verdict(index);
        }
        if mi.has_dir {
            sift_derived_dir_read(index, meta.cast(), ledger, header_only, ptr::null_mut());
            let ledger_ref = &*ledger;
            if !ledger_ref.verdict.is_null() {
                sift_host_derived_preagg_verdict_certify(
                    ledger_ref.verdict,
                    ledger_ref.lookup_certified,
                    ledger_ref.certified_lookup.as_ptr(),
                );
            }
            return;
        }
        sift_host_derived_chain_read_full(index, meta.cast(), ledger, use_spool);
    }
}
pub unsafe extern "C" fn sift_derived_ledger_read(
    index: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    ledger: *mut SiftDerivedLedger,
    header_only: bool,
) {
    unsafe { read_ledger(index, meta.cast(), ledger, header_only, false) };
}
pub(crate) unsafe fn sift_derived_previous(
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    ledger: &mut SiftDerivedLedger,
) {
    unsafe {
        let mut mi = CDerivedMetaInfo::default();
        sift_host_derived_meta_info(index, meta.cast(), &mut mi);
        read_ledger(index, meta, ledger, false, !mi.is_scope);
    }
}
unsafe fn read_ledger_rec(
    led: *const SiftDerivedLedger,
    idx: usize,
) -> Result<SiftDerivedRecord, sift_host::SiftError> {
    unsafe {
        let led_ref = &*led;
        if !led_ref.records.is_null() {
            return Ok(*led_ref.records.add(idx));
        }
        sift_pg_base::pg::pg_try_call(|| {
            let mut rec = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
            super::sift_derived_get(led.cast_mut(), idx as c_int, &mut rec);
            rec
        })
    }
}

pub unsafe fn sift_rs_derived_retirement_diff_build(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> *mut c_void {
    use sift_f2_derived::ledger_ops::compare_ledger_records;
    use std::collections::{HashMap, HashSet};

    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETIREMENT_DIFF);
    unsafe {
        let ledger_ref = &*ledger;
        if previous.is_null()
            || (*previous).n == 0
            || (!ledger_ref.input.is_null() && ledger_ref.input == (*previous).input)
            || (!ledger_ref.records.is_null() && ledger_ref.records == (*previous).records)
        {
            return ptr::null_mut();
        }
        let budget = sift_host_derived_maint_budget_div(8);
        let cur_n = ledger_ref.n.max(0) as usize;
        let prev_n = (*previous).n.max(0) as usize;
        let link_mode = ledger_ref.header.link_mode;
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
                let old = read_ledger_rec(previous, j)?;
                let old_sg = old.link.src_gen;
                let old_dg = old.link.derived_gen;

                for cur in i..cur_n {
                    if !have_next {
                        next_rec = read_ledger_rec(ledger, cur)?;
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
                        next_rec = read_ledger_rec(ledger, i)?;
                        have_next = true;
                    }
                    let nsg = next_rec.link.src_gen;
                    let ndg = next_rec.link.derived_gen;
                    if nsg == old_sg
                        && ndg == old_dg
                        && (link_mode == 0 || next_rec.granule == old.granule)
                    {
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
                    read_ledger_rec(ledger, cur)?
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
        pg_global::result(|| sift_rs_derived_retirement_diff_io(ledger, previous, sort));
        sift_bsort_finish(sort.cast());
        sort
    }
}
pub unsafe fn sift_rs_derived_retire_records(
    index: *mut sift_abi::HostRel,
    sort: *mut c_void,
    previous: *const SiftDerivedLedger,
    horizon: u64,
    blocks: *mut u32,
    nblocks: c_int,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETIRE_RECORDS);
    unsafe {
        let previous = &*previous;
        let part_cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived retirement".as_ptr(),
        );
        let mut batch = [SiftExtentC {
            start: 0,
            nblocks: 0,
        }; SIFT_FSM_QUEUE_CAP];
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
            let mut desc: crate::shared::SiftPartDesc = FromZeros::new_zeroed();
            sift_pg_base::guard::copy_opt(
                data,
                (&raw mut desc).cast::<u8>(),
                size_of::<crate::shared::SiftPartDesc>(),
            );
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
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
            #[cfg(feature = "testing")]
            sift_host_derived_test_track_retired(part_cx.cast(), live);
            let mut n: c_int = 0;
            let ext = sift_host_derived_part_blocks(index, &desc, &mut n);
            derived_retire_push(index, batch.as_mut_ptr(), &mut nbatch, ext, n, horizon);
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
        let blocks_s = sift_pg_base::guard::opt_slice(previous.blocks, previous.nblocks as usize);
        for i in 0..(previous.nblocks as usize) {
            let blk = blocks_s[i];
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
pub(crate) unsafe fn derived_ledger_write_cost(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
) -> u64 {
    use crate::f2::consts::LINK_CAP;
    unsafe {
        let previous = &*previous;
        let mut extents = previous.nblocks as u64;
        let records_s = sift_pg_base::guard::opt_slice(previous.records, previous.n as usize);
        for i in 0..(previous.n as usize) {
            let r = &records_s[i];
            if r.link.derived_gen != 0 {
                extents += sift_host_derived_part_extents_cost(index, &r.part);
            }
        }
        let chain_pages = ((previous.n as u64).max(1) + 1 + LINK_CAP as u64 - 1) / LINK_CAP as u64;
        let releases = (extents + (SIFT_FSM_QUEUE_CAP as u64) - 1) / (SIFT_FSM_QUEUE_CAP as u64);
        sift_maint_page_write_cost(index, 4 + chain_pages + 5 * releases)
    }
}
pub(crate) unsafe fn sift_derived_ledger_write_below(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut sift_abi::HostBuildGuard,
    below: u32,
) {
    unsafe {
        let ledger_ref = &*ledger;
        let mut reuse_syn = false;
        if !previous.is_null()
            && ledger_ref.n == (*previous).n
            && ledger_ref.n > 0
            && ledger_ref.header.link_mode == (*previous).header.link_mode
            && ledger_ref.header.total_linked_rows == (*previous).header.total_linked_rows
            && ledger_ref.header.total_derived_bytes == (*previous).header.total_derived_bytes
        {
            pg_global::result(|| {
                sift_rs_derived_ledgers_equal_io(ledger, previous, true, &mut reuse_syn)
            });
        }
        sift_host_derived_ledger_write_below_pg(index, ledger, previous, parts, below, reuse_syn);
    }
}
pub unsafe extern "C" fn sift_derived_ledger_write(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    parts: *mut sift_abi::HostBuildGuard,
) {
    unsafe {
        sift_derived_ledger_write_below(index, ledger, previous, parts, INVALID_BLOCK_NUMBER)
    };
}
pub(crate) unsafe fn derived_dir_touched_pages(
    previous: *const SiftDerivedLedger,
    records: *const SiftDerivedRecord,
    moved_gens: *const CU64SetPrefix,
    below: u32,
) -> u32 {
    unsafe {
        let mut gens: *mut u64 = ptr::null_mut();
        let mut nmoved: c_int = 0;
        if !moved_gens.is_null() && (*moved_gens).n > 0 {
            let rset = &*moved_gens;
            gens = host_alloc_array::<u64>(rset.n as usize, false);
            let lim = rset.mask + 1;
            let key_s = sift_pg_base::guard::opt_slice(rset.key, (lim) as usize);
            for s in 0..lim {
                if ((*rset.used.add((s >> 6) as usize) >> (s & 63)) & 1) != 0 {
                    gens.add(nmoved as usize).write(key_s[s as usize]);
                    nmoved += 1;
                }
            }
        }
        let mut touched = 1u32;
        pg_global::result(|| {
            sift_rs_derived_dir_touched_pages(previous, records, gens, nmoved, below, &mut touched)
        });
        sift_pg_base::guard::free_opt(gens);
        touched
    }
}
pub(crate) unsafe fn sift_derived_dir_write(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    pgen: u64,
    guard: *mut c_void,
    blocks: &mut *mut u32,
    nblocks: &mut c_int,
    below: u32,
) -> u32 {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_DIR_WRITE);
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_LAYOUT);
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_FILL_NODE);
    unsafe {
        let mut ledger_adj = *ledger;
        let orig_out_p = ledger_adj.output.cast::<CDerivedOutput>();
        if !orig_out_p.is_null() && (*orig_out_p).records.is_null() && (*orig_out_p).sort.is_null()
        {
            // Fast-current watermark updates attach CDerivedOutput only for flag metadata;
            // when previous records are in RAM, clear output so writers read `records` directly.
            ledger_adj.output = ptr::null_mut();
        }
        let ledger = &raw const ledger_adj;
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
        let host = sift_derived_io_host_make(io.as_mut_ptr(), index, guard.cast());
        let has_old =
            !previous.is_null() && (*previous).keyed && !(*previous).v4 && (*previous).nleaves > 0;
        let old = if has_old {
            let previous_ref = &*previous;
            shape_of(
                previous_ref.n,
                previous_ref.nleaves,
                previous_ref.leaf_end,
                true,
                previous_ref.lookup_certified,
                previous_ref.v3,
                previous_ref.v4,
            )
        } else {
            <DirShape as FromZeros>::new_zeroed()
        };
        let same_backing = !previous.is_null()
            && ((!(*ledger).input.is_null() && (*ledger).input == (*previous).input)
                || (!(*ledger).records.is_null() && (*ledger).records == (*previous).records));
        let validate = below == INVALID_BLOCK_NUMBER
            && old.levels != 0
            && old.v3 == v3
            && same_backing
            && (v3
                || (((*ledger).lookup_certified == (*previous).lookup_certified
                    || (*previous).nleaves <= (CERT_BRANCH_CAP as i32))
                    && !((*ledger).lookup_certified
                        && old.levels == 1
                        && (*ledger).n > CERT_ROOT_LEAF_CAP)));
        let mut root_branches: *mut DerivedBranchEntry = ptr::null_mut();
        let mut nroot: c_int = 0;
        let out_p = (*ledger).output.cast::<CDerivedOutput>();
        let stream_ctx = if !out_p.is_null() && (*out_p).records.is_null() {
            (*out_p).sort
        } else {
            ptr::null_mut()
        };
        if validate && v3 && old.levels > 1 {
            nroot = entry_count(&old, old.levels - 1, 0);
            root_branches = host_alloc_array::<DerivedBranchEntry>(nroot as usize, false);
            crate::f2::preagg::common::f2c_phase_visit(
                crate::f2::consts::F2C_PV_V3_READ_ROOT_BRANCHES,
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
        crate::pg_result(index, || {
            sift_rs_derived_v2_v3_dir_write(
                &host,
                &*ledger,
                previous,
                stream_ctx,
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
