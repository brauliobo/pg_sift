//! Granule maps, dictionary code maps and run plans that a part merge derives from its sources.

use sift_abi::ffi::CSiftGranuleState;
use sift_f2_preagg::merge_plan::{
    SIFT_CLNG_GRAN_COL_LINEAGE, SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT, compose_dict_remap,
    kway_merge_dict_order, retain_selected_rows, validate_col_lineage_granules,
};
use sift_f2_preagg::merge_runs_exec::{DerivedRecMeta, LookupState, MergeRunHost, MergeRunPlanOpts, build_gran_runs};
use sift_f2_preagg::spec_parse::{
    build_dict_remap, concat_lineage_gmap, find_missing_corr_dict_strings, mark_remaining_columns,
};
use sift_f2_wire::abi_structs_abi_types::{CSiftCompactLineageGran, CSiftCompactLineageSrc};
use sift_host::SiftError;

fn gran(src_idx: u32, src_granule: u32, flags: u32) -> CSiftCompactLineageGran {
    CSiftCompactLineageGran { src_idx, src_granule, flags, reserved: 0 }
}

#[test]
fn concatenated_sources_map_each_granule_once() {
    let mapped: Vec<_> =
        concat_lineage_gmap(&[2, 3], 5).unwrap().map(|g| (g.src_idx, g.src_granule, g.flags)).collect();
    assert_eq!(mapped, [(0, 0, 1), (0, 1, 1), (1, 0, 1), (1, 1, 1), (1, 2, 1)]);
}

#[test]
fn concatenated_sources_must_fill_the_part_exactly() {
    for counts in [&[2, 2][..], &[3, 3], &[5, 0], &[u32::MAX, 6], &[]] {
        assert!(concat_lineage_gmap(counts, 5).is_none(), "{counts:?}");
    }
    assert!(concat_lineage_gmap(&[], 0).is_none());
}

#[test]
fn untouched_columns_carry_only_from_one_whole_source() {
    const CARRIED: u32 = SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_COL_LINEAGE;
    let good = [gran(1, 0, SIFT_CLNG_GRAN_EXACT), gran(1, 1, CARRIED)];
    let plan =
        |grans: &[_], blooms: &[u64], nsources, spec| validate_col_lineage_granules(grans, blooms, nsources, spec);
    assert_eq!(plan(&good, &[0b01, 0b01], 2, 0b10), Some(1));
    assert_eq!(plan(&good, &[0b01, 0b10], 2, 0b10), None, "a changed column of the index");
    assert_eq!(plan(&good, &[0b01, 0b01], 1, 0b10), None, "an unknown source");
    assert_eq!(plan(&good, &[0b01], 2, 0b10), None, "a missing bloom");
    assert_eq!(plan(&good, &[0, 0], 2, 0), None, "an index without columns");
    assert_eq!(plan(&[], &[], 2, 0b10), None);
    for bad in [
        gran(0, 1, CARRIED),
        gran(1, 2, CARRIED),
        gran(1, 1, SIFT_CLNG_GRAN_COL_LINEAGE),
        gran(1, 1, CARRIED | SIFT_CLNG_GRAN_DV_EXCISED),
        gran(1, 1, SIFT_CLNG_GRAN_EXACT),
    ] {
        assert_eq!(plan(&[good[0], bad], &[0, 0], 2, 0b10), None, "{bad:?}");
    }
}

#[test]
fn code_maps_compose_and_reject_unknown_codes() {
    let composed = compose_dict_remap(&[2, 0, 1], &[10, 11, 12]).unwrap();
    assert_eq!(composed.collect::<Vec<_>>(), [12, 10, 11]);
    assert!(compose_dict_remap(&[3, 0, 1], &[10, 11, 12]).is_none());
}

#[test]
fn merged_dictionaries_keep_every_string_and_its_codes() {
    let sources: [Vec<&[u8]>; 3] = [vec![b"a", b"c"], vec![], vec![b"b", b"c", b"d"]];
    let (order, codes) = kway_merge_dict_order(&sources, 4).unwrap();
    let merged: Vec<&[u8]> = order.iter().map(|&(part, code)| sources[part][code]).collect();
    assert_eq!(merged, [b"a", b"b", b"c", b"d"]);
    assert_eq!(codes, [0, 2, 1, 2, 3]);
    assert!(kway_merge_dict_order(&sources, 3).is_none());
    assert!(kway_merge_dict_order(&[vec![b"b", b"a"]], 4).is_none());
    assert_eq!(build_dict_remap(&sources[2], &merged), Some(vec![1, 2, 3]));
    assert_eq!(build_dict_remap(&merged, &sources[2]), None);
}

#[test]
fn selection_filters_rows_in_order() {
    let mut rows = [1, 4, 9];
    assert_eq!(retain_selected_rows(&mut rows, None), 3);
    assert_eq!(rows, [1, 4, 9]);
    let selected = [true, false, false, false, true];
    assert_eq!(retain_selected_rows(&mut rows, Some(&selected)), 1);
    assert_eq!(rows[0], 4);
}

#[test]
fn remaining_columns_include_the_parents_of_their_groups() {
    let mut rem = [false; 4];
    let (want, pred) = ([true, true, false, true], [true, false, false, false]);
    assert!(mark_remaining_columns(&want, &pred, None, Some(&[-1, 2, -1, -1]), &mut rem));
    assert_eq!(rem, [false, true, true, true]);
    assert!(mark_remaining_columns(&want, &pred, Some(&[false, true, false, false]), None, &mut rem));
    assert_eq!(rem, [false, false, false, true]);
    assert!(!mark_remaining_columns(&want, &want, None, Some(&[1, 1, 1, 1]), &mut rem));
    assert_eq!(rem, [false; 4]);
}

fn corr_row(leaf: u16, s: &[u8]) -> Vec<u8> {
    let mut row = Vec::new();
    row.extend_from_slice(&1u32.to_le_bytes());
    row.extend_from_slice(&(s.len() as u32).to_le_bytes());
    row.extend_from_slice(&leaf.to_le_bytes());
    row.extend_from_slice(&[0, 0]);
    row.extend_from_slice(&(s.len() as u32).to_le_bytes());
    row.extend_from_slice(&0i64.to_le_bytes());
    row.extend_from_slice(s);
    row
}

#[test]
fn corrections_report_strings_that_the_dictionary_lacks() {
    let rows = [corr_row(1, b"new"), corr_row(1, b"old"), corr_row(0, b"other")];
    let mut spans = Vec::new();
    let mut payload = Vec::new();
    for row in &rows {
        spans.push((payload.len() as u32, row.len() as u32));
        payload.extend_from_slice(row);
    }
    let dicts = [None, Some(vec![&b"old"[..]])];
    assert_eq!(find_missing_corr_dict_strings(&spans, &payload, &dicts), [(1, &b"new"[..])]);
}

/// Sources whose granules are all summarized by one record each, except the listed ones.
struct Stored {
    granules: u32,
    missing: Vec<(u64, u32)>,
    /// Rows of the sources were deleted after the records were made.
    deleted: bool,
}

impl MergeRunHost for Stored {
    fn find_record(&mut self, src_gen: u64, sg: u32) -> Result<Option<(usize, DerivedRecMeta)>, SiftError> {
        let rec =
            DerivedRecMeta { part_ngranules: self.granules, range_len: self.granules, ..DerivedRecMeta::default() };
        Ok((!self.missing.contains(&(src_gen, sg))).then_some((src_gen as usize, rec)))
    }
    fn check_dv_aligned(&mut self, _: u32) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn check_lookup_slot(&mut self, _: usize, _: u32) -> Result<LookupState, SiftError> {
        Ok(LookupState::Current)
    }
    fn check_cd_folded(&mut self, _: usize, _: u32, _: u32, _: u32, _: u32, aligned: bool) -> Result<bool, SiftError> {
        Ok(aligned || !self.deleted)
    }
    fn check_dict_remap(&mut self, _: u32) -> Result<Option<bool>, SiftError> {
        Ok(Some(false))
    }
}

fn source(src_gen: u64) -> CSiftCompactLineageSrc {
    CSiftCompactLineageSrc { src_gen, ngranules: 2, ..CSiftCompactLineageSrc::default() }
}

fn plan(host: &mut Stored, gmap: &[CSiftCompactLineageGran]) -> Option<Vec<(u32, u32, bool)>> {
    plan_folded(host, &[source(7), source(8)], gmap, &[])
}

fn plan_folded(
    host: &mut Stored,
    sources: &[CSiftCompactLineageSrc],
    gmap: &[CSiftCompactLineageGran],
    folded: &[CSiftGranuleState],
) -> Option<Vec<(u32, u32, bool)>> {
    let opts = MergeRunPlanOpts {
        has_lookup: false,
        has_corrs_complete: false,
        relevant_fold: false,
        spec_att_bloom: 1,
        write_ceiling: i32::MAX,
    };
    let runs = build_gran_runs(host, sources, gmap, None, folded, opts).unwrap_or_else(|e| panic!("{e:?}"));
    runs.map(|runs| runs.iter().map(|r| (r.out_gran, r.span, r.dirty)).collect())
}

#[test]
fn run_plan_carries_stored_granules_and_builds_the_rest() {
    let gmap: Vec<_> = concat_lineage_gmap(&[2, 2], 4).unwrap().collect();
    let mut host = Stored { granules: 2, missing: Vec::new(), deleted: false };
    assert_eq!(plan(&mut host, &gmap), Some(vec![(0, 2, false), (2, 2, false)]));
    host.missing = vec![(8, 0), (8, 1)];
    assert_eq!(plan(&mut host, &gmap), Some(vec![(0, 2, false), (2, 2, true)]));
    host.missing.extend([(7, 0), (7, 1)]);
    assert_eq!(plan(&mut host, &gmap), None, "nothing to carry");
}

#[test]
fn run_plan_builds_the_granules_whose_deletes_were_merged_away() {
    let gmap: Vec<_> = concat_lineage_gmap(&[2, 2], 4).unwrap().collect();
    let deletes = |src_gen| CSiftCompactLineageSrc { dv_gen: 5, ndead: 1, ..source(src_gen) };
    let states = |slots: &[u32]| -> Vec<_> {
        slots.iter().map(|&slot| CSiftGranuleState { slot, flags: 1, ..Default::default() }).collect()
    };
    let mut host = Stored { granules: 2, missing: Vec::new(), deleted: true };
    let mut runs = |slots: &[u32]| plan_folded(&mut host, &[deletes(7), deletes(8)], &gmap, &states(slots));
    assert_eq!(runs(&[3]), Some(vec![(0, 2, false), (2, 1, false), (3, 1, true)]));
    assert_eq!(runs(&[1, 2]), Some(vec![(0, 1, false), (1, 1, true), (2, 1, true), (3, 1, false)]));
}
