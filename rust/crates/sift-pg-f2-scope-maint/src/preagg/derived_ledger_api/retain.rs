use super::{
    SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED, SIFT_FSM_QUEUE_CAP, sift_fsm_release,
};
use crate::f2::preagg::common::sift_part_open_desc;
use crate::guard::opt_slice;
use crate::host::sift_compact_lineage_source_gens;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedSourcePart};
use crate::preagg::derived::epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use crate::shared::SiftPartDesc;
use core::ffi::c_int;
use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_f2_derived::dir_codec::filter_retained_previous_gens;
use sift_f2_derived::ledger_ops::{cmp_epoch, epoch_of_part, merge_settled_epochs};
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, is_synthetic_gen};
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_core::sys::runtime::spool::RecordSpool;
/// # Safety
/// Nothing reads the epochs through a copy of the ledger during the call.
pub(crate) unsafe fn sort_epochs(l: &mut SiftDerivedLedger) {
    let epochs = unsafe { l.epochs.as_mut_slice() };
    sift_host::sort::sort_unstable_by(epochs, &mut |a, b| cmp_epoch(a, b));
}
pub(crate) const fn derived_epoch_of(part_id: u32, p: &SiftPartDesc) -> SiftDerivedEpoch {
    epoch_of_part(part_id, p.part_gen, p.dv_blk, p.dv_gen, p.ndead, p.flags)
}
/// # Safety
/// `cx` lives for as long as the ledger, whose epochs come from this function and have no other reader.
pub(crate) unsafe fn derived_epoch_add(
    l: &mut SiftDerivedLedger,
    cx: McxtRef<'_>,
    part_id: u32,
    part: &SiftPartDesc,
) -> Result<(), SiftError> {
    l.has_dv |= part.dv_blk != sift_abi::pg::INVALID_BLOCK_NUMBER;
    l.validated.count += 1;
    // SAFETY: the caller upholds the same contract.
    unsafe { l.epochs.push_sole(cx, derived_epoch_of(part_id, part)) }
}
pub(crate) unsafe fn derived_preserve_validated(
    next: &mut SiftDerivedLedger,
    pr: &SiftDerivedLedger,
    same: bool,
    settled: *mut SiftDerivedEpoch,
    nsettled: u32,
) {
    unsafe {
        let nr = &mut *next;
        if nr.header.synced_base_manifest_version != 0 && nr.header.derived_state == SIFT_DERIVED_READY {
            return;
        }
        if same
            && nr.header.derived_state == SIFT_DERIVED_READY
            && pr.v3
            && pr.validated.version != 0
            && nr.resume.src_gen != 0
        {
            nr.validated = pr.validated;
            nr.has_dv = pr.has_dv;
            nr.epochs = pr.epochs;
            if nsettled > 0 {
                crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_MERGE_SETTLED_EPOCHS);
                pg_global::result(|| {
                    let (merged, has_dv) = merge_settled_epochs(&pr.epochs, opt_slice(settled, nsettled as usize));
                    nr.epochs = CountedArray::copy_in(McxtRef::from_raw(ptr::null_mut()), &merged)?;
                    nr.has_dv |= has_dv;
                    nr.validated.count = merged.len() as u32;
                    Ok(())
                });
            }
        } else {
            nr.validated = SiftDerivedWatermark::default();
            nr.epochs = CountedArray::default();
            nr.has_dv = false;
        }
    }
}
pub(crate) unsafe fn derived_retire_push(
    index: Option<&sift_abi::HostRel>,
    batch: *mut CSiftExtent,
    nbatch: &mut c_int,
    ext: *const CSiftExtent,
    n: c_int,
    horizon: u64,
) {
    unsafe {
        let ext_s = sift_pg_base::guard::opt_slice(ext, (n) as usize);
        for i in 0..n {
            if (*nbatch as usize) == SIFT_FSM_QUEUE_CAP {
                sift_fsm_release(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), batch, *nbatch, horizon);
                *nbatch = 0;
            }
            let at = *nbatch as usize;
            *nbatch += 1;
            batch.add(at).write(ext_s[i as usize]);
        }
    }
}
/// The generations, sorted, that the sources in `pending` were made from.
///
/// # Safety
/// `base_rel` is open, and the sources are parts of it.
unsafe fn retained_gens(
    base_rel: &sift_abi::HostRel,
    pending: RecordSpool<SiftDerivedSourcePart>,
) -> Result<Vec<u64>, SiftError> {
    let mut gens = Vec::new();
    pending.rewind()?;
    for _ in 0..pending.count() {
        let source = pending.read()?;
        // SAFETY: the part and its lineage live in a context of their own, which nothing uses after it is gone.
        unsafe {
            let cx = McxtRef::from_raw(ptr::null_mut()).child(c"sift retain lineage")?;
            let made_from = cx.switch(|| {
                let part = guard(|| sift_part_open_desc(base_rel.as_ptr(), &source.part, source.part_id))?;
                sift_compact_lineage_source_gens(
                    base_rel,
                    sift_pg_col::host::types::OpenPart::borrow(part)
                        .ok()
                        .map(sift_pg_f2_storage::storage::abi::PartViewRef::from)
                        .ok_or_else(|| SiftError::invariant("missing source part"))?,
                )
            });
            pg_mcxt_delete(cx.as_ptr());
            gens.extend(made_from?);
        }
    }
    gens.sort_unstable();
    gens.dedup();
    Ok(gens)
}
/// Keeps the records of sources that a pending source replaces, until that one has its own.
///
/// # Safety
/// `base_rel` is open, the sources are parts of it, and nothing else uses the build.
pub(super) unsafe fn derived_retain_superseded(
    base_rel: &sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    build: &mut SiftDerivedBuild<'_>,
    pending: RecordSpool<SiftDerivedSourcePart>,
) -> Result<(), SiftError> {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETAIN_SUPERSEDED);
    if build.checked_missing_prev && !build.has_missing_prev {
        return Ok(());
    }
    // SAFETY: the caller upholds the same contract.
    let retain = unsafe { retained_gens(base_rel, pending)? };
    if retain.is_empty() {
        return Ok(());
    }
    if build.ledger.output.open {
        return merge_retained(previous, build, &retain);
    }
    let current: Vec<u64> = build.ledger.records.iter().map(|record| record.link.src_gen).collect();
    let prior: Vec<u64> =
        (0..previous.len()).map(|at| Ok(previous.record(at)?.link.src_gen)).collect::<Result<_, SiftError>>()?;
    for at in filter_retained_previous_gens(&current, &prior, &retain, SIFT_DERIVED_CONTRIB_GEN_BASE) {
        let mut record = previous.record(at)?;
        record.link.flags |= SIFT_DERIVED_RETAINED;
        build.append(&record, true)?;
    }
    Ok(())
}
/// Puts the superseded records whose sources are in `retain` between the new ones, in the order of their sources.
fn merge_retained(
    previous: &SiftDerivedLedger,
    build: &mut SiftDerivedBuild<'_>,
    retain: &[u64],
) -> Result<(), SiftError> {
    let Some(records) = build.ledger.output.records else { return Ok(()) };
    // SAFETY: the current context is the one of the build, like for the spool that this one replaces.
    let merged = unsafe { RecordSpool::begin((build.budget / 16) as usize)? };
    let (mut next, mut kept) = (None, None);
    let (mut read, mut at, mut skip_gen) = (0, 0, 0);
    records.rewind()?;
    loop {
        if next.is_none() && read < build.ledger.len() {
            next = Some(records.read()?);
            read += 1;
        }
        while kept.is_none() && at < previous.len() {
            let mut record = previous.record(at)?;
            let src_gen = record.link.src_gen;
            at += 1;
            if !is_synthetic_gen(src_gen) && src_gen != skip_gen && retain.binary_search(&src_gen).is_ok() {
                record.link.flags |= SIFT_DERIVED_RETAINED;
                kept = Some(record);
            }
        }
        match (next, kept) {
            (None, None) => break,
            (Some(record), other) if other.is_none_or(|other| record.link.src_gen <= other.link.src_gen) => {
                skip_gen = record.link.src_gen;
                kept = other.filter(|other| other.link.src_gen != skip_gen);
                merged.push(&record)?;
                next = None;
            }
            (_, Some(record)) => {
                merged.push(&record)?;
                build.count_payload_once(&record)?;
                build.ledger.output.lookup_refs |= record.link.flags & SIFT_DERIVED_LOOKUP_REFS != 0;
                build.ledger.output.has_slices |= record.is_slice();
                kept = None;
            }
            (Some(_), None) => {}
        }
    }
    build.ledger.n = merged.count() as c_int;
    build.ledger.output.records = Some(merged);
    // SAFETY: the output had the only copy in use.
    unsafe { records.close() };
    Ok(())
}
