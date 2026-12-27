//! Epoch tracking, retirement queue, and superseded-lineage retention (`ledger.c`, `ledger_retain.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::guard::opt_slice;
use sift_f2_derived::ledger_ops::{cmp_epoch, epoch_of_part, merge_settled_epochs};
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, is_synthetic_gen};

use crate::c::sift_host_free;
use crate::host::host_alloc_bytes;
use crate::shared::SiftPartDesc;

use super::{
    CDerivedOutput, CU64SetPrefix, SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_READY,
    SIFT_DERIVED_RETAINED, SIFT_FSM_QUEUE_CAP, append_record, derived_track_payload_gen,
    record_is_slice, sift_derived_get, sift_derived_ledger_account_part, sift_fsm_release,
    sift_host_derived_u64set_free, sift_host_derived_u64set_has,
    sift_host_derived_u64set_new_retain, sift_spool_budget, sift_spool_close, sift_spool_read,
    sift_spool_rewind, sift_spool_write,
};
use crate::preagg::derived::abi::SiftDerivedBuildPrefix;
use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use crate::preagg::derived::epochs::SiftDerivedWatermark;
use crate::preagg::derived::ledger::from_wire_epoch;
use crate::preagg::derived::ledger::to_wire_epoch;
use crate::preagg::derived::ops::SiftExtentC;
use crate::preagg::derived::ops::sift_rs_derived_filter_retained;

/// Canonical `qsort` comparator for `SiftDerivedEpoch` (`sift_derived_epoch_cmp`).
///
/// # Safety
/// `a` and `b` must point to valid `SiftDerivedEpoch`s.
pub(crate) unsafe extern "C" fn derived_epoch_cmp_qsort(
    a: *const c_void,
    b: *const c_void,
) -> c_int {
    // SAFETY: `a` and `b` point to `SiftDerivedEpoch`.
    let (ea, eb) = unsafe {
        (
            &*a.cast::<SiftDerivedEpoch>(),
            &*b.cast::<SiftDerivedEpoch>(),
        )
    };
    cmp_epoch(&to_wire_epoch(ea), &to_wire_epoch(eb)) as c_int
}

/// Constructs a `SiftDerivedEpoch` from `(part_id, part)` (`sift_derived_epoch_of`).
///
/// # Safety
/// `part` must be valid.
pub(crate) unsafe fn derived_epoch_of(part_id: u32, part: *const SiftPartDesc) -> SiftDerivedEpoch {
    // SAFETY: `part` is valid.
    let p = unsafe { &*part };
    from_wire_epoch(epoch_of_part(
        part_id, p.part_gen, p.dv_blk, p.dv_gen, p.ndead, p.flags,
    ))
}

/// Appends one epoch to `ledger.epochs` (`sift_derived_epoch_add`).
///
/// # Safety
/// `ledger` and `part` must be valid.
pub(crate) unsafe fn derived_epoch_add(
    ledger: *mut SiftDerivedLedger,
    part_id: u32,
    part: *const SiftPartDesc,
) {
    // SAFETY: `ledger` and `part` are valid.
    unsafe {
        let l = &mut *ledger;
        l.has_dv |= (*part).dv_blk != sift_abi::pg::INVALID_BLOCK_NUMBER;
        let idx = l.validated.count as usize;
        l.validated.count += 1;
        l.epochs.add(idx).write(derived_epoch_of(part_id, part));
    }
}

/// Preserves validated epochs across partial resume steps (`sift_derived_preserve_validated`).
///
/// # Safety
/// `next` and `previous` must be valid.
pub(crate) unsafe fn derived_preserve_validated(
    next: &mut SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    same: bool,
    settled: *mut SiftDerivedEpoch,
    nsettled: u32,
) {
    // SAFETY: zero live `Drop` locals across PG allocations.
    unsafe {
        let nr = &mut *next;
        let pr = &*previous;
        if nr.header.synced_base_manifest_version != 0
            && nr.header.derived_state == SIFT_DERIVED_READY
        {
            return;
        }
        if same
            && nr.header.derived_state == SIFT_DERIVED_READY
            && pr.v3
            && pr.validated.part_gen != 0
            && nr.resume.src_gen != 0
        {
            nr.validated = pr.validated;
            nr.has_dv = pr.has_dv;
            nr.epochs = pr.epochs;
            if nsettled > 0 {
                let nprev = pr.validated.count as usize;
                let nset = nsettled as usize;
                let (out_ptr, merged_n, has_dv) = {
                    let prev_sl = opt_slice(pr.epochs, nprev);
                    let set_sl = opt_slice(settled, nset);
                    let pw: Vec<_> = prev_sl.iter().map(to_wire_epoch).collect();
                    let sw: Vec<_> = set_sl.iter().map(to_wire_epoch).collect();
                    crate::f2::preagg::common::f2c_phase_visit(
                        crate::f2::consts::F2C_PV_MERGE_SETTLED_EPOCHS,
                    );
                    let (merged, hdv) = merge_settled_epochs(&pw, &sw);
                    let p = host_alloc_bytes(
                        merged.len().max(1) * size_of::<SiftDerivedEpoch>(),
                        false,
                    )
                    .cast::<SiftDerivedEpoch>();
                    for (i, e) in merged.iter().enumerate() {
                        p.add(i).write(from_wire_epoch(*e));
                    }
                    (p, merged.len() as u32, hdv)
                };
                nr.has_dv |= has_dv;
                nr.epochs = out_ptr;
                nr.validated.count = merged_n;
            }
        } else {
            nr.validated = SiftDerivedWatermark::default();
            nr.epochs = ptr::null_mut();
            nr.has_dv = false;
        }
    }
}

/// Batches extent releases without coalescing (`sift_derived_retire_push`).
///
/// # Safety
/// `batch` holds `SIFT_FSM_QUEUE_CAP` entries; `ext` holds `n` entries.
pub(crate) unsafe fn derived_retire_push(
    index: *mut sift_abi::HostRel,
    batch: *mut SiftExtentC,
    nbatch: &mut c_int,
    ext: *const SiftExtentC,
    n: c_int,
    horizon: u64,
) {
    // SAFETY: `batch`, `nbatch`, and `ext` are valid.
    unsafe {
        for i in 0..n {
            if (*nbatch as usize) == SIFT_FSM_QUEUE_CAP {
                sift_fsm_release(index, batch, *nbatch, horizon);
                *nbatch = 0;
            }
            let at = *nbatch as usize;
            *nbatch += 1;
            batch.add(at).write(*ext.add(i as usize));
        }
    }
}

/// Retains superseded source generation links referenced by pending compaction lineage (`sift_derived_retain_superseded`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_retain_superseded(
    base_rel: *mut c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    pending: *mut c_void,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETAIN_SUPERSEDED);
    // SAFETY: zero live `Drop` locals across PG spool / lineage calls.
    unsafe {
        if (*build).checked_missing_prev && !(*build).has_missing_prev {
            return;
        }
        let retain = sift_host_derived_u64set_new_retain(base_rel, pending);
        if retain.is_null() {
            return;
        }
        let cur = &raw mut (*build).ledger;
        if (*cur).output.is_null() {
            let cur_n = (*cur).n.max(0) as usize;
            let prev_n = (*previous).n.max(0) as usize;
            let cur_gens = if cur_n > 0 {
                host_alloc_bytes(cur_n * size_of::<u64>(), false).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let prev_gens = if prev_n > 0 {
                host_alloc_bytes(prev_n * size_of::<u64>(), false).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let rset = &*retain.cast::<CU64SetPrefix>();
            let ret_gens =
                host_alloc_bytes((rset.n as usize).max(1) * size_of::<u64>(), false).cast::<u64>();
            let indices = if prev_n > 0 {
                host_alloc_bytes(prev_n * size_of::<c_int>(), false).cast::<c_int>()
            } else {
                ptr::null_mut()
            };
            for k in 0..cur_n {
                cur_gens.add(k).write((*(*cur).records.add(k)).link.src_gen);
            }
            let mut b = MaybeUninit::<SiftDerivedRecord>::zeroed();
            for k in 0..prev_n {
                let br = sift_derived_get(previous, k as c_int, b.as_mut_ptr());
                prev_gens.add(k).write((*br).link.src_gen);
            }
            let mut nret: c_int = 0;
            let lim = rset.mask + 1;
            for s in 0..lim {
                if ((*rset.used.add((s / 64) as usize) >> (s % 64)) & 1) != 0 {
                    ret_gens.add(nret as usize).write(*rset.key.add(s as usize));
                    nret += 1;
                }
            }
            let mut nkept: c_int = 0;
            crate::pg_result(ptr::null_mut(), || {
                sift_rs_derived_filter_retained(
                    cur_gens,
                    (*cur).n,
                    prev_gens,
                    (*previous).n,
                    ret_gens,
                    nret,
                    SIFT_DERIVED_CONTRIB_GEN_BASE,
                    indices,
                    &mut nkept,
                )
            });
            for k in 0..nkept {
                let idx = *indices.add(k as usize);
                let br = sift_derived_get(previous, idx, b.as_mut_ptr());
                (*br).link.flags |= SIFT_DERIVED_RETAINED;
                append_record(build, br, true);
            }
            sift_pg_base::guard::free_opt(cur_gens);
            sift_pg_base::guard::free_opt(prev_gens);
            sift_host_free(ret_gens);
            sift_pg_base::guard::free_opt(indices);
            sift_host_derived_u64set_free(retain);
            return;
        }
        let merged = sift_spool_budget(((*build).budget / 16) as usize);
        let out_p = &mut *(*cur).output.cast::<CDerivedOutput>();
        sift_spool_rewind(out_p.records);
        let mut i: c_int = 0;
        let mut j: c_int = 0;
        let mut out_n: c_int = 0;
        let mut a = MaybeUninit::<SiftDerivedRecord>::zeroed();
        let mut b = MaybeUninit::<SiftDerivedRecord>::zeroed();
        let mut have_a = false;
        let mut have_b = false;
        let mut skip_gen = 0u64;
        while i < (*cur).n || have_b || j < (*previous).n {
            if !have_a && i < (*cur).n {
                sift_spool_read(
                    out_p.records,
                    a.as_mut_ptr().cast(),
                    size_of::<SiftDerivedRecord>(),
                );
                have_a = true;
            }
            while !have_b && j < (*previous).n {
                let br = sift_derived_get(previous, j, b.as_mut_ptr());
                j += 1;
                if !is_synthetic_gen((*br).link.src_gen)
                    && (*br).link.src_gen != skip_gen
                    && sift_host_derived_u64set_has(retain, (*br).link.src_gen)
                {
                    (*br).link.flags |= SIFT_DERIVED_RETAINED;
                    have_b = true;
                }
            }
            if have_a
                && (!have_b || a.assume_init_ref().link.src_gen <= b.assume_init_ref().link.src_gen)
            {
                skip_gen = a.assume_init_ref().link.src_gen;
                if have_b && b.assume_init_ref().link.src_gen == skip_gen {
                    have_b = false;
                }
                sift_spool_write(merged, a.as_ptr().cast(), size_of::<SiftDerivedRecord>());
                have_a = false;
                i += 1;
                out_n += 1;
            } else if have_b {
                let br = b.assume_init_ref();
                sift_spool_write(merged, b.as_ptr().cast(), size_of::<SiftDerivedRecord>());
                if derived_track_payload_gen(build, br.link.derived_gen) {
                    sift_derived_ledger_account_part(cur, br, true);
                }
                out_p.lookup_refs |= (br.link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
                out_p.has_slices |= record_is_slice(br);
                have_b = false;
                out_n += 1;
            }
        }
        sift_spool_close(out_p.records);
        out_p.records = merged;
        (*cur).n = out_n;
        sift_host_derived_u64set_free(retain);
    }
}

/// Checks if any non-synthetic previous records remain past `pos` (`sift_derived_note_prev_tail`).
///
/// # Safety
/// `previous` (when non-null) and `build` must be valid.
pub(crate) unsafe fn derived_note_prev_tail(
    previous: *const SiftDerivedLedger,
    mut pos: c_int,
    last_prev_gen: u64,
    build: *mut SiftDerivedBuildPrefix,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_NOTE_PREV_TAIL);
    if previous.is_null() {
        return;
    }
    // SAFETY: `previous` and `build` are valid.
    unsafe {
        if (*build).has_missing_prev {
            return;
        }
        let mut tail = MaybeUninit::<SiftDerivedRecord>::zeroed();
        while pos < (*previous).n {
            let tr = sift_derived_get(previous, pos, tail.as_mut_ptr());
            pos += 1;
            if is_synthetic_gen((*tr).link.src_gen) {
                break;
            }
            if (*tr).link.src_gen != last_prev_gen {
                (*build).has_missing_prev = true;
                break;
            }
        }
    }
}
