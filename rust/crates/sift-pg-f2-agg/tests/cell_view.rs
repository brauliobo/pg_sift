#![cfg(feature = "host-pg")]

use sift_abi::format::{SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_PER_FACT};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_agg::preagg::cells::view::PreaggCells;
use sift_pg_f2_agg::preagg::elem_month::CSiftPreaggCubeDesc;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

const NCELLS: usize = 3;

fn cube() -> CSiftPreaggCubeDesc {
    CSiftPreaggCubeDesc {
        ndims: 1,
        nmeasures: 2,
        ndistinct: 1,
        bin_meas: 1,
        flags: SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM,
        ..FromZeros::new_zeroed()
    }
}
fn with_cells(check: impl FnOnce(PreaggCells<'_>, usize)) {
    let cube = cube();
    let words = cube.cell_size() / 8;
    assert_eq!(cube.cell_size() % 8, 0);
    let mut stored: Vec<u64> = (0..(NCELLS * words) as u64).collect();
    for cell in stored.chunks_exact_mut(words) {
        cell[1] = 0b10;
    }
    let gran = CPreaggGran { ncells: NCELLS as u32, cells: stored.as_mut_ptr().cast(), ..Default::default() };
    // SAFETY: `stored` holds `NCELLS` cells of the size that `cube` gives, and nothing writes them below.
    check(unsafe { PreaggCells::new(&gran, &cube) }, words);
}
fn low(word: usize) -> u32 {
    word as u32
}

#[test]
fn each_part_of_a_cell_is_read_from_its_own_bytes() {
    with_cells(|cells, words| {
        assert_eq!(cells.iter().count(), NCELLS);
        for (i, cell) in cells.iter().enumerate() {
            let first = i * words;
            assert_eq!(cell.row_count, first as u64);
            assert_eq!((cell.is_null(0), cell.is_null(1)), (false, true));
            assert_eq!(cell.keys[0], first as i64 + 2);
            assert_eq!(cell.measure(1).count_nonnull, first as u64 + 18 + 6);
            assert_eq!(cell.bins()[0], low(first + 18 + 12));
            let values = first + (cell.cube().fact_offset() + 8 + 2 * 48 + cell.cube().bins_size()) / 8;
            assert_eq!(cell.values().hash, [0, 1, 2, 3].map(|w| (values + w) as u64));
            assert_eq!(cell.values().rows, [low(values + 4), 0, low(values + 5), 0]);
            assert_eq!(cell.dist(5).off, low(first + words - 1));
        }
    });
}

#[test]
#[should_panic(expected = "a cell past the cells of its granule")]
fn a_cell_past_the_granule_is_refused() {
    with_cells(|cells, _| _ = cells.get(NCELLS as u32));
}

#[test]
#[should_panic(expected = "a measure past the measures of its cube")]
fn a_missing_measure_is_refused() {
    with_cells(|cells, _| _ = cells.get(0).measure(2));
}

#[test]
#[should_panic(expected = "a measure past the measures of its cube")]
fn a_negative_measure_is_refused() {
    with_cells(|cells, _| _ = cells.get(0).measure(-1));
}

#[test]
#[should_panic(expected = "a distinct set past the sets of its cube")]
fn a_missing_distinct_set_is_refused() {
    with_cells(|cells, _| _ = cells.get(0).dist(6));
}

#[test]
#[should_panic(expected = "a field that its cube does not store")]
fn values_that_the_cube_does_not_store_are_refused() {
    with_cells(|cells, _| _ = cells.get(0).values_with_measure());
}
