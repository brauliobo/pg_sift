pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
pub(crate) use crate::f2::preagg::derived_ledger_api::dir::sift_fsm_release;
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_build_guard_cx, sift_host_derived_mem_used, sift_host_derived_ops_has_merge,
    sift_host_derived_ops_kind, sift_host_derived_ops_reuse_check, sift_host_derived_repalloc_records,
    sift_host_derived_u64set_add_seen, sift_host_derived_u64set_free, sift_host_derived_u64set_new_retain,
};
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_too_many_parts;
use sift_pg_base::pg::frame::global as pg_global;
pub mod chain_io;
pub mod dir;
pub mod epochs;
pub mod retain;
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::{sift_derived_budget_hit, sift_derived_progress_carried};
use crate::preagg::derived::io_read::{
    sift_rs_derived_granule_pos_io, sift_rs_derived_ledgers_equal_io, sift_rs_derived_lower_io,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use retain::*;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::host_io::ledger_queries::{ComputeFinishSourceArgs, compute_finish_source};
use sift_f2_derived::ledger_ops::{compare_ledger_records, payload_slack_bytes};
use sift_f2_derived::parallel::PartDisp;
use sift_f2_derived::record::{SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen};
const SIFT_DERIVED_MULTI_GEN: u8 = 2;
use crate::f2::consts::{SIFT_DERIVED_CONTRIB_NODE, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PAYLOAD_SLICE};
use crate::f2::preagg::common::SIFT_DERIVED_GLOBAL_MEMBER;
use crate::f2::preagg::common::{SIFT_AM_PREAGG, SIFT_DERIVED_GRANULE_LINKS};
pub(super) use crate::f2::preagg::common::{
    SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED, SIFT_FSM_QUEUE_CAP,
};
use sift_f2_preagg::merge_plan::SIFT_DERIVED_UNSETTLED_DV;
/// C-ABI mirror of `SiftDerivedOutput` (`src/col/f2/preagg/ffi.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedOutput {
    pub records: *mut c_void,
    pub sort: *mut c_void,
    pub pending: *mut c_void,
    pub written: c_int,
    pub _pad0: u32,
    pub last_gen: u64,
    pub lookup_refs: bool,
    pub has_slices: bool,
    pub has_contrib_nodes: bool,
    pub _pad1: [u8; 5],
}
const _: () = assert!(size_of::<CDerivedOutput>() == 48);
/// C-ABI prefix of `SiftU64Set` (`src/core/runtime.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CU64SetPrefix {
    pub key: *mut u64,
    pub used: *mut u64,
    pub mask: u64,
    pub n: u64,
}
pub(super) use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_seek, sift_spool_write,
};
#[inline]
pub(crate) fn record_is_slice(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}
#[inline]
pub(crate) fn record_slice_offset(r: &SiftDerivedRecord) -> u32 {
    if record_is_slice(r) { r.payload_slice & 0xFFFF } else { 0 }
}
#[inline]
pub(crate) fn record_granule_span(r: &SiftDerivedRecord) -> u32 {
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        1
    } else if record_is_slice(r) {
        r.payload_slice >> 16
    } else {
        r.part.ngranules
    }
}
#[inline]
pub fn record_range_slice(r: &mut SiftDerivedRecord, sub_start: u32, sub_len: u32, prorate_rows: bool) -> bool {
    let log_start = r.granule;
    let phys_start = record_slice_offset(r);
    let cur_len = record_granule_span(r);
    if sub_len == 0
        || sub_start < log_start
        || u64::from(sub_start) + u64::from(sub_len) > u64::from(log_start) + u64::from(cur_len)
    {
        return false;
    }
    if sub_start == log_start && sub_len == cur_len {
        return true;
    }
    let new_phys = phys_start + (sub_start - log_start);
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0
        || r.link.derived_gen == 0
        || new_phys > u32::from(u16::MAX)
        || sub_len > u32::from(u16::MAX)
        || u64::from(new_phys) + u64::from(sub_len) > u64::from(r.part.ngranules)
    {
        return false;
    }
    if prorate_rows {
        r.part.nrows = (r.part.nrows * u64::from(sub_len)) / u64::from(cur_len);
    }
    r.part.ndead = 0;
    r.granule = sub_start;
    r.link.flags |= SIFT_DERIVED_PAYLOAD_SLICE;
    r.payload_slice = (sub_len << 16) | (new_phys & 0xFFFF);
    true
}
pub(crate) fn sift_derived_record_cmp(
    ledger: &SiftDerivedLedger,
    a: &SiftDerivedRecord,
    b: &SiftDerivedRecord,
) -> c_int {
    let (lm, ra, rb) = (ledger.header.link_mode, a, &*b);
    compare_ledger_records(
        lm,
        ra.link.src_gen,
        ra.link.derived_gen,
        ra.granule,
        rb.link.src_gen,
        rb.link.derived_gen,
        rb.granule,
    )
}
pub unsafe extern "C" fn sift_derived_get(
    ledger: *const SiftDerivedLedger,
    i: c_int,
    r: *mut SiftDerivedRecord,
) -> *mut SiftDerivedRecord {
    unsafe {
        let ledger = &*ledger;
        let out_p = ledger.output.cast::<CDerivedOutput>();
        let sp = if !out_p.is_null() { (*out_p).records } else { ledger.input };
        if sp.is_null() {
            r.write(*ledger.records.add(i as usize));
        } else {
            sift_spool_seek(sp.cast(), (i as u64) * (size_of::<SiftDerivedRecord>() as u64));
            sift_spool_read(sp.cast(), r.cast(), size_of::<SiftDerivedRecord>());
        }
        r
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lower(ledger: *const SiftDerivedLedger, target_gen: u64) -> c_int {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_LOWER);
    unsafe {
        let ledger = &*ledger;
        if ledger.output.is_null() && ledger.input.is_null() && !ledger.records.is_null() {
            let n = ledger.n.max(0) as usize;
            return crate::guard::opt_slice(ledger.records, n).partition_point(|r| r.link.src_gen < target_gen)
                as c_int;
        }
    }
    let mut pos: c_int = 0;
    unsafe {
        pg_global::result(|| {
            pos = sift_rs_derived_lower_io(ledger.cast_mut(), target_gen)?;
            Ok(())
        });
    }
    pos
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_next_record(
    ledger: *const SiftDerivedLedger,
    target_gen: u64,
    pos: *mut c_int,
    record: *mut SiftDerivedRecord,
) -> bool {
    unsafe {
        let idx = *pos;
        if idx >= (*ledger).n {
            return false;
        }
        let rec = sift_derived_get(ledger, idx, record);
        if (*rec).link.src_gen != target_gen {
            return false;
        }
        *pos = idx + 1;
        true
    }
}
unsafe fn record_at(ledger: *const SiftDerivedLedger, i: c_int, src_gen: u64) -> *const SiftDerivedRecord {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RECORD_AT);
    unsafe {
        let ledger_ref = &*ledger;
        if i == ledger_ref.n {
            return ptr::null();
        }
        let mut item = SiftDerivedRecord::default();
        let rec = sift_derived_get(ledger, i, &raw mut item);
        if (*rec).link.src_gen != src_gen {
            return ptr::null();
        }
        if ledger_ref.input.is_null() {
            return ledger_ref.records.add(i as usize);
        }
        let copy = host_alloc_array::<SiftDerivedRecord>(1, false);
        copy.write(*rec);
        copy
    }
}
pub unsafe extern "C" fn sift_derived_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
) -> *const SiftDerivedRecord {
    unsafe {
        let i = sift_derived_lower(ledger, src_gen);
        record_at(ledger, i, src_gen)
    }
}
pub unsafe fn sift_derived_granule_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
    g: u32,
) -> *const SiftDerivedRecord {
    unsafe {
        if (*ledger).header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return sift_derived_record(ledger, src_gen);
        }
        let mut lo: c_int = 0;
        pg_global::result(|| {
            lo = sift_rs_derived_granule_pos_io(ledger, src_gen, g)?;
            Ok(())
        });
        record_at(ledger, lo, src_gen)
    }
}
pub(crate) unsafe fn sift_derived_ledger_account_part(
    ledger: *mut SiftDerivedLedger,
    r: *const SiftDerivedRecord,
    add: bool,
) {
    unsafe {
        let l = &mut *ledger;
        let rec = &*r;
        let slack = if l.has_diag { payload_slack_bytes(rec.link.derived_gen, rec.part.nbytes) } else { 0 };
        if add {
            l.header.total_derived_bytes += rec.part.nbytes;
            l.total_slack_bytes += slack;
        } else {
            l.header.total_derived_bytes -= rec.part.nbytes;
            l.total_slack_bytes -= slack;
        }
    }
}
pub(crate) unsafe fn derived_track_payload_gen(build: *mut SiftDerivedBuildPrefix, derived_gen: u64) -> bool {
    unsafe {
        if derived_gen == 0 || (*build).ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return true;
        }
        let gcx = sift_host_derived_build_guard_cx(build.cast());
        let cx = if !gcx.is_null() { gcx } else { sift_f2c_current_mem_ctx() };
        sift_host_derived_u64set_add_seen(&raw mut (*build).seen_payloads, cx, derived_gen)
    }
}
pub(super) unsafe fn append_record(build: *mut SiftDerivedBuildPrefix, rec: &SiftDerivedRecord, carried: bool) {
    unsafe {
        let build_ref = &mut *build;
        let l = &mut build_ref.ledger;
        let max_records = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as i32;
        if !build_ref.mem.is_null() {
            sift_host_derived_mem_used(build_ref.mem.cast());
        }
        if l.n == max_records {
            sift_host_derived_too_many_parts();
        }
        if !l.output.is_null() {
            let out = &mut *l.output.cast::<CDerivedOutput>();
            if l.header.link_mode != SIFT_DERIVED_GRANULE_LINKS && out.last_gen == rec.link.src_gen {
                l.header.link_mode = SIFT_DERIVED_MULTI_GEN;
            }
            out.last_gen = rec.link.src_gen;
            out.lookup_refs |= (rec.link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
            out.has_slices |= record_is_slice(rec);
            out.has_contrib_nodes |= (rec.link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0;
            dir::derived_output_put(out, rec);
        } else {
            if l.n == (*build).capacity {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_host_derived_build_guard_cx(build.cast()));
                let build_ref = &mut *build;
                let cap = (build_ref.capacity * 2).max(16).min(max_records);
                l.records = sift_host_derived_repalloc_records(l.records, cap);
                build_ref.capacity = cap;
                drop(_mcxt);
            }
            if l.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
                && l.n > 0
                && (*l.records.add((l.n - 1) as usize)).link.src_gen == rec.link.src_gen
            {
                l.header.link_mode = SIFT_DERIVED_MULTI_GEN;
            }
            l.records.add(l.n as usize).write(*rec);
        }
        l.n += 1;
        if !l.links_base_rows && !is_synthetic_gen(rec.link.src_gen) && (rec.link.flags & SIFT_DERIVED_RETAINED) == 0 {
            l.header.total_linked_rows += rec.part.nrows;
        } else if rec.link.src_gen == SIFT_DERIVED_GLOBAL_GEN {
            for (i, slot) in l.header.global_derived_bytes.iter_mut().enumerate() {
                *slot = (rec.part.nbytes >> (8 * i)) as u8;
            }
        }
        let unique_payload = derived_track_payload_gen(build, rec.link.derived_gen);
        l.has_diag = true;
        if unique_payload {
            sift_derived_ledger_account_part(l, rec, true);
        }
        if !carried && unique_payload && rec.link.derived_gen != 0 {
            (*build).source_written_bytes += rec.part.nbytes;
        }
    }
}
pub unsafe fn sift_derived_append(build: *mut c_void, record: *const SiftDerivedRecord) {
    unsafe { append_record(build.cast(), &*record, false) };
}
pub unsafe fn sift_derived_append_carried(build: *mut c_void, record: *const SiftDerivedRecord) {
    unsafe { append_record(build.cast(), &*record, true) };
}
pub(crate) unsafe fn derived_same_records(a: &SiftDerivedLedger, b: *const SiftDerivedLedger) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_SAME_RECORDS);
    unsafe {
        if (*a).n != (*b).n {
            return false;
        }
        let out_p = (*a).output.cast::<CDerivedOutput>();
        if !out_p.is_null() && !(*out_p).records.is_null() {
            sift_spool_rewind((*out_p).records.cast());
        }
        let mut same = false;
        pg_global::result(|| sift_rs_derived_ledgers_equal_io(a, b, false, &mut same));
        same
    }
}
pub(crate) fn derived_cert_changed(next: &SiftDerivedLedger, prev: &SiftDerivedLedger) -> bool {
    let (nr, pr) = (&*next, prev);
    nr.lookup_certified != pr.lookup_certified || (nr.lookup_certified && nr.certified_lookup != pr.certified_lookup)
}
pub(crate) unsafe fn derived_copy_granule_prefix(
    index: *mut sift_abi::HostRel,
    ops: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    limit: u32,
    build: *mut SiftDerivedBuildPrefix,
    stale: *mut bool,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_COPY_GRAN_PREFIX);
    unsafe {
        stale.write(false);
        let src_gen = (*s).part.part_gen;
        let start_pos = if previous.is_null() { 0 } else { sift_derived_lower(previous, src_gen) };
        let mut scan_pos = start_pos;
        let mut rec = SiftDerivedRecord::default();
        let mut covered = 0u32;
        while covered != limit
            && !previous.is_null()
            && sift_derived_next_record(previous, src_gen, &mut scan_pos, &raw mut rec)
        {
            let r = &mut rec;
            let end = r.granule + record_granule_span(r);
            if r.granule != covered || (end > limit && !record_range_slice(r, covered, limit - covered, false)) {
                return false;
            }
            covered = end.min(limit);
        }
        if covered != limit {
            return false;
        }
        let mut it_pos = start_pos;
        covered = 0;
        while covered != limit
            && !previous.is_null()
            && sift_derived_next_record(previous, src_gen, &mut it_pos, &raw mut rec)
        {
            let r = &mut rec;
            let end = r.granule + record_granule_span(r);
            if end > limit {
                let _ = record_range_slice(r, covered, limit - covered, true);
            }
            if !sift_host_derived_ops_reuse_check(ops, index, s, r, (*previous).verdict) {
                stale.write(true);
            }
            append_record(build, &*r, true);
            covered = end.min(limit);
        }
        true
    }
}
pub(crate) unsafe fn derived_copy_granule_suffix(
    previous: *const SiftDerivedLedger,
    src_gen: u64,
    from: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_COPY_GRAN_SUFFIX);
    if previous.is_null() {
        return;
    }
    unsafe {
        let mut pos = sift_derived_lower(previous, src_gen);
        let mut rec = SiftDerivedRecord::default();
        let mut next_g = from;
        while sift_derived_next_record(previous, src_gen, &mut pos, &raw mut rec) {
            let r = &mut rec;
            let end = r.granule + record_granule_span(r);
            if end <= next_g {
                continue;
            }
            if r.granule > next_g || (r.granule < next_g && !record_range_slice(r, next_g, end - next_g, true)) {
                break;
            }
            append_record(build, &*r, true);
            next_g = end;
        }
    }
}
pub unsafe fn sift_derived_carry_records(
    previous: *const SiftDerivedLedger,
    s: *const SiftDerivedSourcePart,
    pos: *mut c_int,
    build: *mut c_void,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_CARRY_RECORDS);
    let mut item = SiftDerivedRecord::default();
    unsafe {
        let s = &*s;
        let pgen = s.part.part_gen;
        while sift_derived_next_record(previous, pgen, pos, &raw mut item) {
            append_record(build.cast(), &item, true);
        }
        if s.reuse {
            sift_derived_progress_carried(build.cast(), s.part.nrows);
        }
    }
}
/// Keeps the summaries of a source part this refresh does not rebuild, or queues the part in `pending`.
pub(crate) unsafe fn carry_source(
    disp: PartDisp,
    ops: *const c_void,
    previous: *const SiftDerivedLedger,
    s: *const SiftDerivedSourcePart,
    old: *const SiftDerivedRecord,
    by_granule: bool,
    pos: Option<&mut c_int>,
    build: *mut SiftDerivedBuildPrefix,
    pending: &mut *mut c_void,
) {
    unsafe {
        let part = (*s).part;
        match disp {
            PartDisp::UnsettledCarry => {
                if !old.is_null() && ((*old).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                    (*build).global_member_invalidated = true;
                }
                let mut at = sift_derived_lower(previous, part.part_gen);
                let mut kept = SiftDerivedRecord::default();
                while sift_derived_next_record(previous, part.part_gen, &mut at, &raw mut kept) {
                    kept.link.src_dv_gen = part.dv_gen;
                    kept.link.src_ndead = 0;
                    kept.link.flags = SIFT_DERIVED_UNSETTLED_DV | (kept.link.flags & !SIFT_DERIVED_GLOBAL_MEMBER);
                    append_record(build, &kept, true);
                    if !by_granule {
                        break;
                    }
                }
                sift_derived_progress_carried(build, part.nrows);
                note_reused_source(build, part.ngranules, true);
            }
            PartDisp::CleanCarry | PartDisp::DeferredCarry => {
                let mut first;
                let pos = match pos {
                    Some(pos) => pos,
                    None => {
                        first = sift_derived_lower(previous, part.part_gen);
                        &mut first
                    }
                };
                if disp == PartDisp::CleanCarry {
                    let preagg = sift_host_derived_ops_kind(ops.cast()) == SIFT_AM_PREAGG;
                    note_reused_source(build, part.ngranules, preagg);
                }
                sift_derived_carry_records(previous, s, pos, build.cast());
            }
            PartDisp::DeferredPending => {
                if previous.is_null() || (*previous).n <= 0 || !sift_host_derived_ops_has_merge(ops.cast()) {
                    return;
                }
                if pending.is_null() {
                    *pending = sift_spool_budget(((*build).budget / 16) as usize).cast();
                }
                sift_spool_write((*pending).cast(), s.cast(), size_of::<SiftDerivedSourcePart>());
            }
            PartDisp::Lineage | PartDisp::Rebuild => {}
        }
    }
}
#[cfg_attr(not(feature = "testing"), expect(unused_variables))]
unsafe fn note_reused_source(build: *mut SiftDerivedBuildPrefix, ngranules: u32, preagg: bool) {
    unsafe {
        (*build).reused_batches += 1;
        #[cfg(feature = "testing")]
        if preagg {
            sift_preagg_refresh_stats.summary_granules_reused += i64::from(ngranules);
        }
    }
}
pub(crate) unsafe fn derived_finish_source(
    ops: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    old: *const SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
    before_bytes: u64,
    before_scanned: u64,
    merged: bool,
    next_cursor: *mut SiftDerivedResumeCursor,
    yielded: &mut bool,
    more: &mut bool,
) {
    unsafe {
        let s = &*s;
        let delta_written = (*build).source_written_bytes;
        (*build).source_written_bytes = 0;
        let is_preagg = sift_host_derived_ops_kind(ops.cast()) == SIFT_AM_PREAGG;
        let budget_hit = !(*build).yielded && sift_derived_budget_hit(build);
        let build_ref = &*build;
        let out = compute_finish_source(ComputeFinishSourceArgs {
            is_preagg,
            link_mode: build_ref.ledger.header.link_mode,
            src_gen: s.part.part_gen,
            src_nbytes: s.part.nbytes,
            src_ngranules: s.part.ngranules,
            has_old: !old.is_null(),
            delta_bytes: build_ref.ledger.header.total_derived_bytes - before_bytes,
            delta_written,
            before_scanned,
            cur_scanned: build_ref.scanned_bytes,
            merged,
            build_yielded: build_ref.yielded,
            yield_granule: build_ref.yield_granule,
            budget_hit,
        });
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.summary_only_compaction_merges += out.preagg_stat_merges as i64;
            sift_preagg_refresh_stats.summary_granules_reused += out.preagg_stat_granules as i64;
        }
        let build_ref = &mut *build;
        build_ref.scanned_bytes += out.add_scanned_bytes;
        if out.inc_reused_batches {
            build_ref.reused_batches += 1;
        } else {
            build_ref.rebuilt_batches += 1;
            build_ref.written_bytes += out.add_written_bytes;
        }
        if out.copy_suffix {
            derived_copy_granule_suffix(previous, s.part.part_gen, (*build).yield_granule, build);
        }
        let build_ref = &mut *build;
        if build_ref.yielded {
            build_ref.yielded = false;
            build_ref.yield_granule = 0;
        }
        next_cursor.write(SiftDerivedResumeCursor {
            src_gen: out.next_cursor_gen,
            granule: out.next_cursor_granule,
            flags: 0,
        });
        *yielded |= out.set_yielded;
        *more |= out.set_more;
    }
}
