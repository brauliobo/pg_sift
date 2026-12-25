//! Direct Rust orchestration replacing `src/col/f2/derived/{ledger.c, ledger_retain.c,
//! ledger_dir_v3.c}` (non-PG parts), backed by `#![forbid(unsafe_code)]` `sift-f2-derived`.

pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_too_many_parts;

#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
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
#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_compact_lineage_source_gens(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_source_gens(rel, part.cast(), out)
    }
}
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops::{
    sift_host_derived_build_guard_cx, sift_host_derived_mem_used, sift_host_derived_ops_kind,
    sift_host_derived_ops_reuse_check, sift_host_derived_repalloc_records,
    sift_host_derived_u64set_add_seen, sift_host_derived_u64set_free, sift_host_derived_u64set_has,
    sift_host_derived_u64set_new_retain,
};
pub(super) use crate::f2c_preagg_derived_ffi::host_try::sift_derived_rec_get_try;
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
pub mod chain_io;
pub mod dir;
pub mod epochs;
pub mod retain;

pub(crate) use retain::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::ledger_ops::{compare_ledger_records, cursor_is_before, payload_slack_bytes};
use sift_f2_derived::record::{SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor as WireResume;

use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use super::derived_budget::sift_derived_budget_hit;
use super::derived_budget::sift_derived_progress_carried;
use super::derived_io_ffi::SiftRecGetTryFn;
use super::derived_io_read_ffi::{
    SiftFinishSourceOutC, sift_rs_derived_finish_source, sift_rs_derived_granule_pos_io,
    sift_rs_derived_ledgers_equal_io, sift_rs_derived_lower_io,
};
use super::derived_ops::SiftExtentC;

const SIFT_DERIVED_MULTI_GEN: u8 = 2;
const SIFT_DERIVED_GRANULE_LINKS: u8 = 3;
pub(super) const SIFT_DERIVED_READY: u8 = 2;
const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1u32 << 4;
pub(super) const SIFT_DERIVED_LOOKUP_REFS: u32 = 128;
pub(super) const SIFT_DERIVED_RETAINED: u32 = 1024;
const SIFT_DERIVED_PAYLOAD_SLICE: u32 = 1u32 << 13;
const SIFT_DERIVED_CONTRIB_NODE: u32 = 1u32 << 14;
const SIFT_AM_PREAGG: c_int = 6;
pub(super) const SIFT_FSM_QUEUE_CAP: usize = 505;

/// C-ABI mirror of `SiftDerivedOutput` (`src/col/f2/derived/ledger_dir.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// C-ABI prefix of `SiftU64Set` (`src/core/u64set.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CU64SetPrefix {
    pub key: *mut u64,
    pub used: *mut u64,
    pub mask: u64,
    pub n: u64,
}

unsafe extern "C" {

    pub(super) fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char)
    -> *mut c_void;
    pub(super) fn MemoryContextDelete(cx: *mut c_void);

}

pub(super) use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind,
    sift_spool_seek, sift_spool_write,
};

#[inline]
pub(crate) fn record_is_slice(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}

#[inline]
pub(crate) fn record_slice_offset(r: &SiftDerivedRecord) -> u32 {
    if record_is_slice(r) {
        r.payload_slice & 0xFFFF
    } else {
        0
    }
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
pub(crate) fn record_range_slice(
    r: &mut SiftDerivedRecord,
    sub_start: u32,
    sub_len: u32,
    prorate_rows: bool,
) -> bool {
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

/// Compares two derived records under `ledger.header.link_mode` (`sift_derived_record_cmp`).
///
/// # Safety
/// `ledger`, `a`, and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_record_cmp(
    ledger: *const SiftDerivedLedger,
    a: *const SiftDerivedRecord,
    b: *const SiftDerivedRecord,
) -> c_int {
    // SAFETY: caller guarantees valid pointers.
    let (lm, ra, rb) = unsafe { ((*ledger).header.link_mode, &*a, &*b) };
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

/// Fetches record `i` from `ledger` (in-memory or spool) into `r` (`sift_derived_get`).
///
/// # Safety
/// `ledger` and `r` must be valid; `0 <= i < ledger.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_get(
    ledger: *const SiftDerivedLedger,
    i: c_int,
    r: *mut SiftDerivedRecord,
) -> *mut SiftDerivedRecord {
    // SAFETY: `ledger` and `r` are valid; `i < ledger.n`.
    unsafe {
        let out_p = (*ledger).output.cast::<CDerivedOutput>();
        let sp = if !out_p.is_null() {
            (*out_p).records
        } else {
            (*ledger).input
        };
        if sp.is_null() {
            r.write(*(*ledger).records.add(i as usize));
        } else {
            sift_spool_seek(sp, (i as u64) * (size_of::<SiftDerivedRecord>() as u64));
            sift_spool_read(sp, r.cast(), size_of::<SiftDerivedRecord>());
        }
        r
    }
}

/// Finds first index `>= target_gen` in `ledger` (`sift_derived_lower`).
///
/// # Safety
/// `ledger` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lower(
    ledger: *const SiftDerivedLedger,
    target_gen: u64,
) -> c_int {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_DER_LOWER);
    let mut pos: c_int = 0;
    let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
    // SAFETY: zero live `Drop` locals; delegates to `sift_rs_derived_lower_io`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_lower_io(ledger.cast_mut(), get_fn, target_gen, &mut pos, eb)
        });
    }
    pos
}

/// Reads next record for `target_gen` at `*pos` and advances `*pos` (`sift_derived_next_record`).
///
/// # Safety
/// `ledger`, `pos`, and `record` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_next_record(
    ledger: *const SiftDerivedLedger,
    target_gen: u64,
    pos: *mut c_int,
    record: *mut SiftDerivedRecord,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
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

unsafe fn record_at(
    ledger: *const SiftDerivedLedger,
    i: c_int,
    src_gen: u64,
) -> *const SiftDerivedRecord {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_RECORD_AT);
    // SAFETY: `ledger` is valid.
    unsafe {
        if i == (*ledger).n {
            return ptr::null();
        }
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        let rec = sift_derived_get(ledger, i, item.as_mut_ptr());
        if (*rec).link.src_gen != src_gen {
            return ptr::null();
        }
        if (*ledger).input.is_null() {
            return (*ledger).records.add(i as usize);
        }
        let copy =
            host_alloc_bytes(size_of::<SiftDerivedRecord>(), false).cast::<SiftDerivedRecord>();
        copy.write(*rec);
        copy
    }
}

/// Looks up first record for `src_gen` in `ledger` (`sift_derived_record`).
///
/// # Safety
/// `ledger` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
) -> *const SiftDerivedRecord {
    // SAFETY: delegates to `sift_derived_lower` + `record_at`.
    unsafe {
        let i = sift_derived_lower(ledger, src_gen);
        record_at(ledger, i, src_gen)
    }
}

/// Looks up granule record covering `(src_gen, g)` in `ledger` (`sift_derived_granule_record`).
///
/// # Safety
/// `ledger` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_granule_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
    g: u32,
) -> *const SiftDerivedRecord {
    // SAFETY: `ledger` is valid.
    unsafe {
        if (*ledger).header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return sift_derived_record(ledger, src_gen);
        }
        let mut lo: c_int = 0;
        let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_granule_pos_io(ledger, get_fn, src_gen, g, &mut lo, eb)
        });
        record_at(ledger, lo, src_gen)
    }
}

/// Accounts payload bytes and slack for one unique derived part (`sift_derived_ledger_account_part`).
///
/// # Safety
/// `ledger` and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ledger_account_part(
    ledger: *mut SiftDerivedLedger,
    r: *const SiftDerivedRecord,
    add: bool,
) {
    // SAFETY: `ledger` and `r` are valid.
    unsafe {
        let l = &mut *ledger;
        let rec = &*r;
        let slack = if l.has_diag {
            payload_slack_bytes(rec.link.derived_gen, rec.part.nbytes)
        } else {
            0
        };
        if add {
            l.header.total_derived_bytes += rec.part.nbytes;
            l.total_slack_bytes += slack;
        } else {
            l.header.total_derived_bytes -= rec.part.nbytes;
            l.total_slack_bytes -= slack;
        }
    }
}

/// Tracks whether `derived_gen` is first seen in `build` (`sift_derived_track_payload_gen`).
///
/// # Safety
/// `build` must be valid.
pub(crate) unsafe fn derived_track_payload_gen(
    build: *mut SiftDerivedBuildPrefix,
    derived_gen: u64,
) -> bool {
    // SAFETY: `build` is valid.
    unsafe {
        if derived_gen == 0 || (*build).ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return true;
        }
        let gcx = sift_host_derived_build_guard_cx(build.cast());
        let cx = if !gcx.is_null() {
            gcx
        } else {
            sift_f2c_current_mem_ctx().cast()
        };
        sift_host_derived_u64set_add_seen(&raw mut (*build).seen_payloads, cx, derived_gen)
    }
}

pub(super) unsafe fn append_record(
    build: *mut SiftDerivedBuildPrefix,
    record: *const SiftDerivedRecord,
    carried: bool,
) {
    // SAFETY: zero live `Drop` locals across PG allocations / spool writes.
    unsafe {
        let l = &mut (*build).ledger;
        let rec = &*record;
        let max_records = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as c_int;
        if !(*build).mem.is_null() {
            sift_host_derived_mem_used((*build).mem);
        }
        if l.n == max_records {
            sift_host_derived_too_many_parts();
        }
        if !l.output.is_null() {
            let out = &mut *l.output.cast::<CDerivedOutput>();
            if l.header.link_mode != SIFT_DERIVED_GRANULE_LINKS && out.last_gen == rec.link.src_gen
            {
                l.header.link_mode = SIFT_DERIVED_MULTI_GEN;
            }
            out.last_gen = rec.link.src_gen;
            out.lookup_refs |= (rec.link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
            out.has_slices |= record_is_slice(rec);
            out.has_contrib_nodes |= (rec.link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0;
            dir::derived_output_put(out, rec);
        } else {
            if l.n == (*build).capacity {
                let old = MemoryContextSwitchTo(sift_host_derived_build_guard_cx(build.cast()));
                let cap = ((*build).capacity * 2).max(16).min(max_records);
                l.records = sift_host_derived_repalloc_records(l.records, cap);
                (*build).capacity = cap;
                MemoryContextSwitchTo(old);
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
        if !l.links_base_rows
            && !is_synthetic_gen(rec.link.src_gen)
            && (rec.link.flags & SIFT_DERIVED_RETAINED) == 0
        {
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

/// Appends a freshly built record to `build` (`sift_derived_append`).
///
/// # Safety
/// `build` and `record` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_append(build: *mut c_void, record: *const SiftDerivedRecord) {
    // SAFETY: delegates to `append_record`.
    unsafe { append_record(build.cast(), record, false) };
}

/// Appends a carried record to `build` (`sift_derived_append_carried`).
///
/// # Safety
/// `build` and `record` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_append_carried(
    build: *mut c_void,
    record: *const SiftDerivedRecord,
) {
    // SAFETY: delegates to `append_record`.
    unsafe { append_record(build.cast(), record, true) };
}

/// Checks whether two ledgers have identical records (`sift_derived_same_records`).
///
/// # Safety
/// `a` and `b` must be valid.
pub(crate) unsafe fn derived_same_records(
    a: *const SiftDerivedLedger,
    b: *const SiftDerivedLedger,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_SAME_RECORDS,
    );
    // SAFETY: `a` and `b` are valid.
    unsafe {
        if (*a).n != (*b).n {
            return false;
        }
        let out_p = (*a).output.cast::<CDerivedOutput>();
        if !out_p.is_null() && !(*out_p).records.is_null() {
            sift_spool_rewind((*out_p).records);
        }
        let mut same = false;
        let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_ledgers_equal_io(a, b, get_fn, false, &mut same, eb)
        });
        same
    }
}

/// Checks whether lookup certification changed between `next` and `prev`.
///
/// # Safety
/// `next` and `prev` must be valid.
pub(crate) unsafe fn derived_cert_changed(
    next: *const SiftDerivedLedger,
    prev: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `next` and `prev` are valid.
    let (nr, pr) = unsafe { (&*next, &*prev) };
    nr.lookup_certified != pr.lookup_certified
        || (nr.lookup_certified && nr.certified_lookup != pr.certified_lookup)
}

/// Evaluates `sift_derived_cursor_before` in safe Rust.
///
/// # Safety
/// `cursor` must be valid.
pub(crate) unsafe fn derived_cursor_before(
    cursor: *const SiftDerivedResumeCursor,
    src_gen: u64,
) -> bool {
    // SAFETY: `cursor` is valid.
    let c = unsafe { &*cursor };
    cursor_is_before(
        &WireResume {
            src_gen: c.src_gen,
            granule: c.granule,
            flags: c.flags,
        },
        src_gen,
    )
}

/// Copies a clean granule prefix `[0, limit)` from `previous` into `build`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn derived_copy_granule_prefix(
    index: *mut c_void,
    ops: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    limit: u32,
    build: *mut SiftDerivedBuildPrefix,
    stale: *mut bool,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_COPY_GRAN_PREFIX,
    );
    // SAFETY: zero live `Drop` locals across PG/ops calls.
    unsafe {
        stale.write(false);
        let src_gen = (*s).part.part_gen;
        let start_pos = if previous.is_null() {
            0
        } else {
            sift_derived_lower(previous, src_gen)
        };
        let mut scan_pos = start_pos;
        let mut rec = MaybeUninit::<SiftDerivedRecord>::zeroed();
        let mut covered = 0u32;
        while covered < limit
            && !previous.is_null()
            && sift_derived_next_record(previous, src_gen, &mut scan_pos, rec.as_mut_ptr())
        {
            let r = rec.assume_init_mut();
            let end = r.granule + record_granule_span(r);
            if r.granule != covered
                || (end > limit && !record_range_slice(r, covered, limit - covered, false))
            {
                return false;
            }
            covered = end.min(limit);
        }
        if covered != limit {
            return false;
        }
        let mut it_pos = start_pos;
        covered = 0;
        while covered < limit
            && !previous.is_null()
            && sift_derived_next_record(previous, src_gen, &mut it_pos, rec.as_mut_ptr())
        {
            let r = rec.assume_init_mut();
            let end = r.granule + record_granule_span(r);
            if end > limit {
                let _ = record_range_slice(r, covered, limit - covered, true);
            }
            if !sift_host_derived_ops_reuse_check(ops, index, s, r, (*previous).verdict) {
                stale.write(true);
            }
            append_record(build, r, true);
            covered = end.min(limit);
        }
        true
    }
}

/// Copies remaining granule suffix `[from, ...)` from `previous` into `build`.
///
/// # Safety
/// `previous` and `build` must be valid.
pub(crate) unsafe fn derived_copy_granule_suffix(
    previous: *const SiftDerivedLedger,
    src_gen: u64,
    from: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_COPY_GRAN_SUFFIX,
    );
    if previous.is_null() {
        return;
    }
    // SAFETY: `previous` and `build` are valid.
    unsafe {
        let mut pos = sift_derived_lower(previous, src_gen);
        let mut rec = MaybeUninit::<SiftDerivedRecord>::zeroed();
        let mut next_g = from;
        while sift_derived_next_record(previous, src_gen, &mut pos, rec.as_mut_ptr()) {
            let r = rec.assume_init_mut();
            let end = r.granule + record_granule_span(r);
            if end <= next_g {
                continue;
            }
            if r.granule > next_g
                || (r.granule < next_g && !record_range_slice(r, next_g, end - next_g, true))
            {
                break;
            }
            append_record(build, r, true);
            next_g = end;
        }
    }
}

/// Carries all records for `s` from `previous` into `build` (`sift_derived_carry_records`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_carry_records(
    previous: *const SiftDerivedLedger,
    s: *const SiftDerivedSourcePart,
    pos: *mut c_int,
    build: *mut c_void,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_CARRY_RECORDS,
    );
    let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        let pgen = (*s).part.part_gen;
        while sift_derived_next_record(previous, pgen, pos, item.as_mut_ptr()) {
            append_record(build.cast(), item.as_ptr(), true);
        }
        if (*s).reuse {
            sift_derived_progress_carried(build.cast(), (*s).part.nrows);
        }
    }
}

/// Finalizes accounting and resume cursor after processing one source part (`sift_derived_finish_source`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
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
    yielded: *mut bool,
    more: *mut bool,
) {
    // SAFETY: zero live `Drop` locals; computes post-source accounting in Rust.
    unsafe {
        let delta_written = (*build).source_written_bytes;
        (*build).source_written_bytes = 0;
        let is_preagg = sift_host_derived_ops_kind(ops) == SIFT_AM_PREAGG;
        let budget_hit = !(*build).yielded && sift_derived_budget_hit(build);
        let mut out = SiftFinishSourceOutC::default();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_finish_source(
                is_preagg,
                (*build).ledger.header.link_mode,
                (*s).part.part_gen,
                (*s).part.nbytes,
                (*s).part.ngranules,
                !old.is_null(),
                (*build).ledger.header.total_derived_bytes - before_bytes,
                delta_written,
                before_scanned,
                (*build).scanned_bytes,
                merged,
                (*build).yielded,
                (*build).yield_granule,
                budget_hit,
                &mut out,
                eb,
            )
        });
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.summary_only_compaction_merges +=
                out.preagg_stat_merges as i64;
            sift_preagg_refresh_stats.summary_granules_reused += out.preagg_stat_granules as i64;
        }
        (*build).scanned_bytes += out.add_scanned_bytes;
        if out.inc_reused_batches {
            (*build).reused_batches += 1;
        } else {
            (*build).rebuilt_batches += 1;
            (*build).written_bytes += out.add_written_bytes;
        }
        if out.copy_suffix {
            derived_copy_granule_suffix(
                previous,
                (*s).part.part_gen,
                (*build).yield_granule,
                build,
            );
        }
        if (*build).yielded {
            (*build).yielded = false;
            (*build).yield_granule = 0;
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
