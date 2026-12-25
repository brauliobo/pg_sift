//! C-ABI exports backing `src/col/f2/derived/{check,eval,ddl}.c` and
//! `src/col/f2/drop/parts.c` (`sift-f2-derived::{check, retention}`).

use core::ffi::{c_char, c_int};
use sift_abi::agg::SIFT_CELL_F8;
use sift_abi::agg::SIFT_CELL_INT;

use sift_f2_derived::check::{
    Linked, Recorded, collect_packed_dv_src_gens, dv_base_identity_matches, granules_agree,
    is_packed_dv_root, ledger_totals, missing_base_part_is_corrupt, plan_dv_check_extent,
    totals_agree,
};
use sift_f2_derived::retention::{PartAge, newest_xid, positions, vblock_span};

use super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use super::derived_ops::decode_c_record;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_derived_compact_ffi::compact::SiftDropResult;
use crate::flip7_core_root::col_abi::{SiftColValUnion, SiftColValue};
use crate::guard::{opt_slice, opt_slice_mut};

/// Sums the granules and rows of the records of `src_gen` starting at `from`.
///
/// # Safety
/// `records` covers `n` entries; `granules` and `rows` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_source_extent(
    records: *const SiftDerivedRecord,
    n: c_int,
    from: c_int,
    src_gen: u64,
    granules: *mut u32,
    rows: *mut u64,
) {
    // SAFETY: `records` covers `n` entries per the caller contract.
    let records = unsafe { opt_slice(records, n.max(0) as usize) };
    let rest = records.get(from.max(0) as usize..).unwrap_or_default();
    let (mut spans, mut held) = (0u32, 0u64);
    for r in rest.iter().take_while(|r| r.link.src_gen == src_gen) {
        spans += decode_c_record(r).map_or(0, |r| r.granule_span());
        held += r.part.nrows;
    }
    // SAFETY: both outputs are writable per the caller contract.
    unsafe {
        *granules = spans;
        *rows = held;
    }
}

/// # Safety
/// `ledger` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_granules_agree(
    base: u32,
    packed: u32,
    gen_: u64,
    ledger: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `ledger` is readable per the caller contract.
    let l = unsafe { &*ledger };
    let resumed = (l.resume.src_gen == gen_).then_some(l.resume.granule);
    granules_agree(base, packed, l.header.synced_base_manifest_version, resumed)
}

/// Whether the ledger, its header and the meta page agree on rows, bytes and slack.
///
/// # Safety
/// `ledger` is readable and its `records` cover `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_totals_agree(
    ledger: *const SiftDerivedLedger,
    meta_rows: u64,
    meta_bytes: u64,
    scope_base_rows: bool,
) -> bool {
    // SAFETY: `ledger` and its records are readable per the caller contract.
    let (l, records) = unsafe {
        let l = &*ledger;
        (l, opt_slice(l.records, l.n.max(0) as usize))
    };
    let mut seen = std::collections::HashSet::with_capacity(records.len());
    let found = ledger_totals(records.iter().map(|r| {
        let linked = Linked {
            src_gen: r.link.src_gen,
            derived_gen: r.link.derived_gen,
            flags: r.link.flags,
            nrows: r.part.nrows,
            nbytes: r.part.nbytes,
        };
        (linked, seen.insert(r.link.derived_gen))
    }));
    let recorded = Recorded {
        linked_rows: l.header.total_linked_rows,
        meta_rows,
        header_bytes: l.header.total_derived_bytes,
        meta_bytes,
        slack: l.has_diag.then_some(l.total_slack_bytes),
        scope_base_rows,
    };
    totals_agree(found, recorded)
}

/// Sorts granule numbers and drops the repeats, returning how many are left.
///
/// # Safety
/// `granules` covers `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_unique_granules(granules: *mut u32, n: c_int) -> c_int {
    // SAFETY: `granules` covers `n` entries per the caller contract.
    let g = unsafe { opt_slice_mut(granules, n.max(0) as usize) };
    g.sort_unstable();
    let mut kept = 0;
    for i in 0..g.len() {
        if kept == 0 || g[kept - 1] != g[i] {
            g[kept] = g[i];
            kept += 1;
        }
    }
    kept as c_int
}

const fn age(p: &SiftPartDesc) -> PartAge {
    PartAge {
        part_gen: p.part_gen,
        flags: p.flags,
        tid_min: p.tid_min,
        tid_max: p.tid_max,
        dv_max_xid: p.dv_max_xid,
        max_xid: p.max_xid,
    }
}

/// # Safety
/// `parts` covers `np` descriptors and `gens` covers `ngens` generations among them.
unsafe fn listed<'a>(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) -> (&'a [SiftPartDesc], Vec<usize>) {
    // SAFETY: both arrays cover the stated lengths per the caller contract.
    let (parts, gens) = unsafe {
        (
            opt_slice(parts, np.max(0) as usize),
            opt_slice(gens, ngens.max(0) as usize),
        )
    };
    (parts, positions(parts.iter().map(|p| p.part_gen), gens))
}

/// Copies the listed descriptors into `out` with their expiry mark set or cleared.
///
/// # Safety
/// As `listed`; `out` has room for `ngens` descriptors.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_flag_parts(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    expired: bool,
    out: *mut SiftPartDesc,
) {
    // SAFETY: the arrays cover the stated lengths per the caller contract.
    let (parts, at) = unsafe { listed(parts, np, gens, ngens) };
    // SAFETY: `out` has room for `ngens` descriptors.
    let out = unsafe { opt_slice_mut(out, ngens.max(0) as usize) };
    let mark = sift_abi::format::SIFT_PART_EXT_EXPIRED;
    for (dst, i) in out.iter_mut().zip(at) {
        *dst = parts[i];
        dst.ext_flags = if expired {
            dst.ext_flags | mark
        } else {
            dst.ext_flags & !mark
        };
    }
}

/// # Safety
/// As `listed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_newest_xid(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) -> u64 {
    // SAFETY: the arrays cover the stated lengths per the caller contract.
    let (parts, at) = unsafe { listed(parts, np, gens, ngens) };
    newest_xid(at.into_iter().map(|i| age(&parts[i])))
}

/// C-ABI mirror of `SiftVmClearRange` in `src/table/f2/vm/vm.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}

/// Stores the vblock ranges the listed parts had rows in.
///
/// # Safety
/// As `listed`; `out` has room for `ngens` ranges.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_vm_ranges(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    out: *mut SiftVmClearRange,
) -> c_int {
    // SAFETY: the arrays cover the stated lengths per the caller contract.
    let (parts, at) = unsafe { listed(parts, np, gens, ngens) };
    // SAFETY: `out` has room for `ngens` ranges.
    let out = unsafe { opt_slice_mut(out, ngens.max(0) as usize) };
    let spans = at.into_iter().filter_map(|i| vblock_span(age(&parts[i])));
    let mut n = 0;
    for (dst, (lo, hi)) in out.iter_mut().zip(spans) {
        *dst = SiftVmClearRange { lo, hi };
        n += 1;
    }
    n
}

/// Adds the counts of one partition to the result of the call.
///
/// # Safety
/// `total` is writable and `part` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_add_tally(
    total: *mut SiftDropResult,
    part: *const SiftDropResult,
) {
    // SAFETY: both pointers are valid per the caller contract.
    let (t, p) = unsafe { (&mut *total, &*part) };
    t.parts_dropped += p.parts_dropped;
    t.rows_dropped += p.rows_dropped;
    t.bytes_reclaimed += p.bytes_reclaimed;
    t.parts_partial += p.parts_partial;
    t.parts_unsettled += p.parts_unsettled;
}

/// The `refresh` reloption value of a policy.
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_refresh_label(refresh: c_int) -> *const c_char {
    match refresh {
        2 => c"vacuum".as_ptr(),
        3 => c"manual".as_ptr(),
        _ => c"async".as_ptr(),
    }
}

/// C-ABI mirror of `SiftCell` in `src/col/f2/rowbuf/rowbuf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCell {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub xp: *const c_char,
    pub xplen: u32,
}

/// The column value a predicate reads out of a cell of `kind`.
///
/// # Safety
/// `cell` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cell_value(
    cell: *const SiftCell,
    kind: c_int,
) -> SiftColValue {
    // SAFETY: `cell` is readable per the caller contract.
    let cell = unsafe { &*cell };
    let mut value = SiftColValue::zeroed();
    value.isnull = cell.isnull;
    value.tag = cell.tag;
    value.len = cell.slen;
    value.v = match kind as u32 {
        SIFT_CELL_INT => SiftColValUnion { i: cell.i },
        SIFT_CELL_F8 => SiftColValUnion { f: cell.f },
        _ => SiftColValUnion { s: cell.s },
    };
    value
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_is_packed_dv_root(
    derived_gen: u64,
    granule: u32,
    flags: u32,
) -> bool {
    is_packed_dv_root(derived_gen, granule, flags)
}

/// Collects sorted unique base `src_gen`s of packed DV roots (`read_base_parts` in `check.c`).
///
/// # Safety
/// `records` covers `n`; `out_gens` covers `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_packed_dv_src_gens(
    records: *const SiftDerivedRecord,
    n: c_int,
    out_gens: *mut u64,
) -> c_int {
    let nu = n.max(0) as usize;
    // SAFETY: `records` covers `nu`.
    let recs = unsafe { opt_slice(records, nu) };
    let tuples: Vec<(u64, u64, u32, u32)> = recs
        .iter()
        .map(|r| (r.link.src_gen, r.link.derived_gen, r.granule, r.link.flags))
        .collect();
    let gens = collect_packed_dv_src_gens(&tuples);
    if !gens.is_empty() {
        // SAFETY: `out_gens` covers `nu >= gens.len()`.
        unsafe { opt_slice_mut(out_gens, gens.len()).copy_from_slice(&gens) };
    }
    gens.len() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_dv_base_matches(
    has_rel: bool,
    rel_number: u32,
    spc_oid: u32,
    hdr_rel_number: u32,
    hdr_spc_oid: u32,
) -> bool {
    dv_base_identity_matches(has_rel, rel_number, spc_oid, hdr_rel_number, hdr_spc_oid)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_missing_base_corrupt(
    base_manifest_version: u64,
    synced_version: u64,
) -> bool {
    missing_base_part_is_corrupt(base_manifest_version, synced_version)
}

/// Computes `(ngranules, nrows, base_ng)` for packed/batch-DV verification (`check.c`).
///
/// # Safety
/// Output pointers are writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_derived_plan_dv_check_extent(
    batch_dv: bool,
    has_delvec_sec: bool,
    dv_base_matches: bool,
    part_ngranules: u32,
    part_nrows: u64,
    rec_span: u32,
    rest_granules: u32,
    rest_rows: u64,
    full_source_granules: u32,
    ngranules_out: *mut u32,
    nrows_out: *mut u64,
    base_ng_out: *mut u32,
) {
    let e = plan_dv_check_extent(
        batch_dv,
        has_delvec_sec,
        dv_base_matches,
        part_ngranules,
        part_nrows,
        rec_span,
        rest_granules,
        rest_rows,
        full_source_granules,
    );
    // SAFETY: output pointers are writable.
    unsafe {
        *ngranules_out = e.ngranules;
        *nrows_out = e.nrows;
        *base_ng_out = e.base_ng;
    }
}
