use crate::guard::{opt_slice, opt_slice_mut};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::ledger::{decode_record, ledger_records};
use crate::shared::{SiftDropResult, SiftPartDesc};
use core::ffi::{c_char, c_int};
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_f2_derived::check::{Linked, Recorded, collect_packed_dv_src_gens, ledger_totals, totals_agree};
use sift_f2_derived::retention::{PartAge, newest_xid, positions, vblock_span};
use sift_pg_core::sys::root::col::abi::{SiftColValUnion, SiftColValue};
/// Granules and rows the leading records of `records` hold for source `src_gen`.
pub(crate) fn source_extent(records: &[SiftDerivedRecord], src_gen: u64) -> (u32, u64) {
    let held = records.iter().take_while(|r| r.link.src_gen == src_gen);
    held.fold((0, 0), |(granules, rows), r| {
        let span = decode_record(r).map_or(0, |r| r.granule_span());
        (granules + span, rows + r.part.nrows)
    })
}
/// # Safety
/// As [`ledger_records`].
pub(crate) unsafe fn ledger_totals_agree(
    l: &SiftDerivedLedger,
    meta_rows: u64,
    meta_bytes: u64,
    scope_base_rows: bool,
) -> bool {
    let records = unsafe { ledger_records(l) };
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
pub unsafe fn sift_drop_unique_granules(granules: *mut u32, n: c_int) -> c_int {
    let g = unsafe { opt_slice_mut(granules, n.max(0) as usize) };
    g.sort_unstable();
    let mut kept = 0;
    for i in 0..g.len() {
        if kept == 0 || g[kept - 1] != g[i] {
            g[kept] = g[i];
            kept += 1;
        }
    }
    kept as i32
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
unsafe fn listed<'a>(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) -> (&'a [SiftPartDesc], Vec<usize>) {
    let (parts, gens) = unsafe { (opt_slice(parts, np.max(0) as usize), opt_slice(gens, ngens.max(0) as usize)) };
    (parts, positions(parts.iter().map(|p| p.part_gen), gens))
}
pub unsafe fn sift_drop_flag_parts(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    expired: bool,
    out: *mut SiftPartDesc,
) {
    unsafe {
        let (parts, at) = listed(parts, np, gens, ngens);
        let out = opt_slice_mut(out, ngens.max(0) as usize);
        let mark = sift_abi::format::SIFT_PART_EXT_EXPIRED;
        for (dst, i) in out.iter_mut().zip(at) {
            *dst = parts[i];
            dst.ext_flags = if expired { dst.ext_flags | mark } else { dst.ext_flags & !mark };
        }
    }
}
pub unsafe fn sift_drop_newest_xid(parts: *const SiftPartDesc, np: c_int, gens: *const u64, ngens: c_int) -> u64 {
    let (parts, at) = unsafe { listed(parts, np, gens, ngens) };
    newest_xid(at.into_iter().map(|i| age(&parts[i])))
}
pub use sift_pg_f2_storage::host::SiftVmClearRange;
pub unsafe fn sift_drop_vm_ranges(
    parts: *const SiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    out: *mut SiftVmClearRange,
) -> c_int {
    unsafe {
        let (parts, at) = listed(parts, np, gens, ngens);
        let out = opt_slice_mut(out, ngens.max(0) as usize);
        let spans = at.into_iter().filter_map(|i| vblock_span(age(&parts[i])));
        let mut n = 0;
        for (dst, (lo, hi)) in out.iter_mut().zip(spans) {
            *dst = SiftVmClearRange { lo, hi };
            n += 1;
        }
        n
    }
}
pub unsafe fn sift_drop_add_tally(total: *mut SiftDropResult, part: *const SiftDropResult) {
    let (t, p) = unsafe { (&mut *total, &*part) };
    t.parts_dropped += p.parts_dropped;
    t.rows_dropped += p.rows_dropped;
    t.bytes_reclaimed += p.bytes_reclaimed;
    t.parts_partial += p.parts_partial;
    t.parts_unsettled += p.parts_unsettled;
}
pub(crate) fn sift_derived_refresh_label(refresh: c_int) -> &'static str {
    match refresh {
        2 => "vacuum",
        3 => "manual",
        _ => "async",
    }
}
/// C-ABI mirror of `SiftCell` in `src/col/f2/preagg/v2.h`.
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
pub unsafe extern "C" fn sift_derived_cell_value(cell: *const SiftCell, kind: c_int) -> SiftColValue {
    let cell = unsafe { &*cell };
    let mut value = SiftColValue::zero();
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
/// Lists the base parts whose deletion vector is packed into a summary, and returns how many there are.
pub(crate) fn packed_dv_src_gens(records: &[SiftDerivedRecord], out: &mut [u64]) -> c_int {
    let packed: Vec<_> =
        records.iter().map(|r| (r.link.src_gen, r.link.derived_gen, r.granule, r.link.flags)).collect();
    let gens = collect_packed_dv_src_gens(&packed);
    out[..gens.len()].copy_from_slice(&gens);
    gens.len() as c_int
}
