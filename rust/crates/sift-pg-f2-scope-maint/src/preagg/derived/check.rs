use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::ledger::decode_record;
use core::ffi::{c_char, c_int};
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_f2_derived::check::{Linked, Recorded, collect_packed_dv_src_gens, ledger_totals, totals_agree};
use sift_pg_core::sys::root::col::abi::{SiftColValUnion, SiftColValue};
/// Granules and rows the leading records of `records` hold for source `src_gen`.
pub(crate) fn source_extent(records: &[SiftDerivedRecord], src_gen: u64) -> (u32, u64) {
    let held = records.iter().take_while(|r| r.link.src_gen == src_gen);
    held.fold((0, 0), |(granules, rows), r| {
        let span = decode_record(r).map_or(0, |r| r.granule_span());
        (granules + span, rows + r.part.nrows)
    })
}
pub(crate) fn ledger_totals_agree(
    l: &SiftDerivedLedger,
    meta_rows: u64,
    meta_bytes: u64,
    scope_base_rows: bool,
) -> bool {
    let records = &l.records[..];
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
