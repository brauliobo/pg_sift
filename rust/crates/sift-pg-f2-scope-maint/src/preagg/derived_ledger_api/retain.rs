use super::{
    CDerivedOutput, CU64SetPrefix, SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_READY,
    SIFT_DERIVED_RETAINED, SIFT_FSM_QUEUE_CAP, append_record, derived_track_payload_gen,
    record_is_slice, sift_derived_get, sift_derived_ledger_account_part, sift_fsm_release,
    sift_host_derived_u64set_free, sift_host_derived_u64set_new_retain, sift_spool_budget,
    sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_write,
};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::guard::opt_slice;
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::epochs::{SiftDerivedEpoch, SiftDerivedWatermark};
use crate::preagg::derived::ledger::{from_wire_epoch, to_wire_epoch};
use crate::preagg::derived::ops::{SiftExtentC, sift_rs_derived_filter_retained};
use crate::shared::SiftPartDesc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::ledger_ops::{cmp_epoch, epoch_of_part, merge_settled_epochs};
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, is_synthetic_gen};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe extern "C" fn derived_epoch_cmp_qsort(
    a: *const c_void,
    b: *const c_void,
) -> c_int {
    let (ea, eb) = unsafe {
        (
            &*a.cast::<SiftDerivedEpoch>(),
            &*b.cast::<SiftDerivedEpoch>(),
        )
    };
    cmp_epoch(&to_wire_epoch(ea), &to_wire_epoch(eb)) as i32
}
pub(crate) fn derived_epoch_of(part_id: u32, p: &SiftPartDesc) -> SiftDerivedEpoch {
    from_wire_epoch(epoch_of_part(
        part_id, p.part_gen, p.dv_blk, p.dv_gen, p.ndead, p.flags,
    ))
}
pub(crate) unsafe fn derived_epoch_add(
    l: &mut SiftDerivedLedger,
    part_id: u32,
    part: *const SiftPartDesc,
) {
    unsafe {
        l.has_dv |= (*part).dv_blk != sift_abi::pg::INVALID_BLOCK_NUMBER;
        let idx = l.validated.count as usize;
        l.validated.count += 1;
        l.epochs.add(idx).write(derived_epoch_of(part_id, &*part));
    }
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
                let (nprev, nset) = (pr.validated.count as usize, nsettled as usize);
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
pub(crate) unsafe fn derived_retire_push(
    index: *mut sift_abi::HostRel,
    batch: *mut SiftExtentC,
    nbatch: &mut c_int,
    ext: *const SiftExtentC,
    n: c_int,
    horizon: u64,
) {
    unsafe {
        let ext_s = sift_pg_base::guard::opt_slice(ext, (n) as usize);
        for i in 0..n {
            if (*nbatch as usize) == SIFT_FSM_QUEUE_CAP {
                sift_fsm_release(index, batch, *nbatch, horizon);
                *nbatch = 0;
            }
            let at = *nbatch as usize;
            *nbatch += 1;
            batch.add(at).write(ext_s[i as usize]);
        }
    }
}
pub(crate) unsafe fn derived_retain_superseded(
    base_rel: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    pending: *mut c_void,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RETAIN_SUPERSEDED);
    unsafe {
        let previous_ref = &*previous;
        let build_ref = &mut *build;
        if build_ref.checked_missing_prev && !build_ref.has_missing_prev {
            return;
        }
        let retain = sift_host_derived_u64set_new_retain(base_rel, pending);
        if retain.is_null() {
            return;
        }
        let cur = &raw mut build_ref.ledger;
        let cur_ref = &*cur;
        if cur_ref.output.is_null() {
            let cur_n = cur_ref.n.max(0) as usize;
            let prev_n = previous_ref.n.max(0) as usize;
            let cur_gens = if cur_n > 0 {
                host_alloc_array::<u64>(cur_n, false)
            } else {
                ptr::null_mut()
            };
            let prev_gens = if prev_n > 0 {
                host_alloc_array::<u64>(prev_n, false)
            } else {
                ptr::null_mut()
            };
            let rset = &*retain.cast::<CU64SetPrefix>();
            let ret_gens =
                host_alloc_bytes((rset.n as usize).max(1) * size_of::<u64>(), false).cast::<u64>();
            let indices = if prev_n > 0 {
                host_alloc_array::<c_int>(prev_n, false)
            } else {
                ptr::null_mut()
            };
            for k in 0..cur_n {
                cur_gens
                    .add(k)
                    .write((*cur_ref.records.add(k)).link.src_gen);
            }
            let mut b = SiftDerivedRecord::default();
            for k in 0..prev_n {
                let br = sift_derived_get(previous, k as i32, &raw mut b);
                prev_gens.add(k).write((*br).link.src_gen);
            }
            let mut nret: c_int = 0;
            let lim = rset.mask + 1;
            let key_s = sift_pg_base::guard::opt_slice(rset.key, (lim) as usize);
            for s in 0..lim {
                if ((*rset.used.add((s / 64) as usize) >> (s % 64)) & 1) != 0 {
                    ret_gens.add(nret as usize).write(key_s[s as usize]);
                    nret += 1;
                }
            }
            let mut nkept: c_int = 0;
            pg_global::result(|| {
                sift_rs_derived_filter_retained(
                    opt_slice(cur_gens, cur_ref.n.max(0) as usize),
                    opt_slice(prev_gens, previous_ref.n.max(0) as usize),
                    previous_ref.n,
                    opt_slice(ret_gens, nret.max(0) as usize),
                    SIFT_DERIVED_CONTRIB_GEN_BASE,
                    opt_slice_mut(indices, previous_ref.n.max(0) as usize),
                    &mut nkept,
                )
            });
            let indices_s = sift_pg_base::guard::opt_slice(indices, (nkept) as usize);
            for k in 0..nkept {
                let idx = indices_s[k as usize];
                let br = sift_derived_get(previous, idx, &raw mut b);
                (*br).link.flags |= SIFT_DERIVED_RETAINED;
                append_record(build, &*br, true);
            }
            sift_pg_base::guard::free_opt(cur_gens);
            sift_pg_base::guard::free_opt(prev_gens);
            sift_host_free(ret_gens);
            sift_pg_base::guard::free_opt(indices);
            sift_host_derived_u64set_free(retain);
            return;
        }
        let merged = sift_spool_budget(((*build).budget / 16) as usize);
        let out_p = &mut *cur_ref.output.cast::<CDerivedOutput>();
        sift_spool_rewind(out_p.records.cast());
        let mut i: c_int = 0;
        let mut j: c_int = 0;
        let mut out_n: c_int = 0;
        let mut a = SiftDerivedRecord::default();
        let mut b = SiftDerivedRecord::default();
        let (mut have_a, mut have_b, mut skip_gen) = (false, false, 0u64);
        while i < (*cur).n || have_b || j < previous_ref.n {
            if !have_a && i < (*cur).n {
                sift_spool_read(
                    out_p.records.cast(),
                    (&raw mut a).cast(),
                    size_of::<SiftDerivedRecord>(),
                );
                have_a = true;
            }
            while !have_b && j < previous_ref.n {
                let br = sift_derived_get(previous, j, &raw mut b);
                j += 1;
                if !is_synthetic_gen((*br).link.src_gen)
                    && (*br).link.src_gen != skip_gen
                    && crate::f2::preagg::part::u64set_has(retain.cast(), (*br).link.src_gen)
                {
                    (*br).link.flags |= SIFT_DERIVED_RETAINED;
                    have_b = true;
                }
            }
            if have_a && (!have_b || (&a).link.src_gen <= (&b).link.src_gen) {
                skip_gen = (&a).link.src_gen;
                if have_b && (&b).link.src_gen == skip_gen {
                    have_b = false;
                }
                sift_spool_write(
                    merged,
                    (&raw const a).cast(),
                    size_of::<SiftDerivedRecord>(),
                );
                have_a = false;
                i += 1;
                out_n += 1;
            } else if have_b {
                let br = &b;
                sift_spool_write(
                    merged,
                    (&raw const b).cast(),
                    size_of::<SiftDerivedRecord>(),
                );
                if derived_track_payload_gen(build, br.link.derived_gen) {
                    sift_derived_ledger_account_part(cur, br, true);
                }
                out_p.lookup_refs |= (br.link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
                out_p.has_slices |= record_is_slice(br);
                have_b = false;
                out_n += 1;
            }
        }
        sift_spool_close(out_p.records.cast());
        out_p.records = merged.cast();
        (*cur).n = out_n;
        sift_host_derived_u64set_free(retain);
    }
}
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
    unsafe {
        let build = &mut *build;
        if build.has_missing_prev {
            return;
        }
        let mut tail = SiftDerivedRecord::default();
        while pos < (*previous).n {
            let tr = &*(sift_derived_get(previous, pos, &raw mut tail));
            pos += 1;
            if is_synthetic_gen(tr.link.src_gen) {
                break;
            }
            if tr.link.src_gen != last_prev_gen {
                build.has_missing_prev = true;
                break;
            }
        }
    }
}
