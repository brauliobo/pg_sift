//! An SQL function that lets three workers see rows and tells which codecs all of them get.

use std::rc::Rc;

use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::SIFT_COLTAG_OBJECT;
use sift_alloc::Budget;
use sift_f2_l0::rows::{Cell, CellRow, Kind, Layout, Limits, RowHead, Rows, Value};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{SqlCall, pg_entry};
use sift_pg_base::zero::FromZeros;

use super::{
    CBuildSharedCodecs, CF2Rel, CP1WorkerSummary, sift_p1_summary_free, sift_r3_p1_build_shared_codecs,
    sift_r3_p1_summary_begin, sift_r3_p1_summary_observe, sift_r3_p1_summary_serialize,
    sift_r3_shared_codecs_deserialize, sift_r3_shared_codecs_serialize, sift_shared_codecs_free,
};
use crate::f2::storage::abi::consts::SIFT_TIER_HOT_L0;
use crate::f2::storage::codec::p1::merge::WorkerSummary;
use crate::f2::storage::codec::p1::wire::shared_dict_code_impl;

sift_pg_base::from_zeros!(CF2Rel);

const FEW: usize = 0;
const MANY: usize = 1;
const TEXT_COL: usize = 2;
const KEY: usize = 3;
const NAMED: usize = 4;
const COLS: usize = 5;

const KINDS: [i32; COLS] =
    [SIFT_CELL_INT as i32, SIFT_CELL_INT as i32, SIFT_CELL_STR as i32, SIFT_CELL_INT as i32, SIFT_CELL_STR as i32];
const SPARSE: [i64; 5] = [-500, 10, 42, 1000, 99999];
const NO_PARENT: [i16; COLS] = [-1; COLS];
const IS_KEY: [bool; COLS] = [false, false, false, true, false];

/// So little that a column has a dictionary of at most 128 entries.
const BUDGET: usize = 32 * 1024;

struct SampleRow {
    few: i64,
    many: i64,
    word: &'static str,
    word_tag: u8,
    has_key: bool,
    name: String,
}

fn row_of_first(at: usize) -> SampleRow {
    let word = if at < 25 { "beta" } else { "alpha" };
    SampleRow { few: SPARSE[at % 3], many: at as i64 % 20, word, word_tag: 0, has_key: true, name: "k0".into() }
}

fn row_without_key(at: usize) -> SampleRow {
    let word = if at < 10 { "gamma" } else { "alpha" };
    let word_tag = if at == 7 { SIFT_COLTAG_OBJECT } else { 0 };
    SampleRow { few: SPARSE[2 + at % 3], many: 15 + at as i64 % 25, word, word_tag, has_key: false, name: "k1".into() }
}

fn row_with_own_name(at: usize) -> SampleRow {
    SampleRow { few: 10, many: 0, word: "delta", word_tag: 0, has_key: true, name: format!("uniq_{at:04}") }
}

fn summary(
    rel: &CF2Rel,
    seed: u64,
    count: usize,
    row: fn(usize) -> SampleRow,
) -> Result<*mut CP1WorkerSummary, SiftError> {
    let kinds = vec![Kind::Int, Kind::Int, Kind::Text, Kind::Int, Kind::Text];
    let mut rows = Rows::new(Rc::new(Layout::new(kinds, vec![], vec![])), Limits::default(), Budget::new(1 << 24))?;
    for row in (0..count).map(row) {
        let mut cells = [
            Cell::new(Value::Int(row.few)),
            Cell::new(Value::Int(row.many)),
            Cell::new(Value::Text(row.word.as_bytes())),
            Cell { value: row.has_key.then_some(Value::Int(1)), tag: 0, payload: &[] },
            Cell::new(Value::Text(row.name.as_bytes())),
        ];
        cells[TEXT_COL].tag = row.word_tag;
        rows.push(RowHead::default(), [0; 40], &CellRow::<Vec<Cell<'_>>> { cells: &cells, elems: &[] })?;
    }
    // SAFETY: the relation outlives its summaries, and the summary is new.
    unsafe {
        let summary = sift_r3_p1_summary_begin(rel, BUDGET, seed)?;
        sift_r3_p1_summary_observe(&mut *summary, &rows)?;
        Ok(summary)
    }
}

/// What `codecs` tell about the columns.
///
/// # Safety
/// `codecs` must be of a relation with `COLS` columns.
unsafe fn facts_of(codecs: &CBuildSharedCodecs) -> Vec<i64> {
    // SAFETY: codecs have each of these for every column, and the word column has as many entries as it tells.
    unsafe {
        let cols = opt_slice(codecs.scope_cols, COLS);
        let dicts = opt_slice(codecs.dicts, COLS);
        let (few, many, word, key, name) = (&cols[FEW], &cols[MANY], &cols[TEXT_COL], &cols[KEY], &cols[NAMED]);
        let mut facts = vec![
            codecs.total_rows as i64,
            i64::from(few.has_int_range && !few.int_overflow),
            i64::from(few.int_ndist),
            few.int_min,
            few.int_max,
            *codecs.non_null.add(FEW) as i64,
            i64::from(many.has_int_range && many.int_overflow),
            many.int_min,
            many.int_max,
            i64::from(word.has_exc && !word.dict_overflow),
            i64::from(!dicts[TEXT_COL].is_null()),
            i64::from(key.any_key_present && key.any_key_absent && !key.has_exc),
            i64::from(name.dict_overflow && name.dict_n == 0 && dicts[NAMED].is_null()),
        ];
        facts.extend(opt_slice(word.dict_freq, word.dict_n as usize).iter().map(|&rows| rows as i64));
        facts
    }
}

/// The facts about the codecs of three workers, then those that a copy of the codecs keeps.
fn facts() -> Result<Vec<i64>, SiftError> {
    let mut rel = CF2Rel::new_zeroed();
    rel.ncols = COLS as i32;
    (rel.kinds, rel.parent, rel.key_leaf) = (KINDS.as_ptr(), NO_PARENT.as_ptr(), IS_KEY.as_ptr());
    rel.spec.ncols = COLS as i32;
    let first = summary(&rel, 1, 40, row_of_first)?;
    let others = [summary(&rel, 2, 50, row_without_key)?, summary(&rel, 3, 200, row_with_own_name)?];
    // SAFETY: the summaries are live.
    let [second, third] = unsafe { others.map(|summary| sift_r3_p1_summary_serialize(&*summary)) };
    let ((second, second_len), (third, third_len)) = (second?, third?);
    // SAFETY: each worker has a summary or a stored one, and all that is freed is live and not used again.
    unsafe {
        let workers = [
            WorkerSummary::Local(&*first),
            WorkerSummary::Serialized(opt_slice(second.cast_const(), second_len)),
            WorkerSummary::Serialized(opt_slice(third.cast_const(), third_len)),
        ];
        let codecs = sift_r3_p1_build_shared_codecs(&rel, SIFT_TIER_HOT_L0, workers)?;
        let mut facts = facts_of(&*codecs);
        let (blob, len) = sift_r3_shared_codecs_serialize(&*codecs)?;
        let copy = sift_r3_shared_codecs_deserialize(&rel, opt_slice(blob.cast_const(), len))?;
        let dicts = opt_slice((*copy).dicts, COLS);
        facts.extend([i64::from((*dicts[TEXT_COL]).n), i64::from(dicts[NAMED].is_null())]);
        facts.push(i64::from(shared_dict_code_impl(&*copy, TEXT_COL, b"gamma")?));
        sift_shared_codecs_free(copy);
        sift_shared_codecs_free(codecs);
        sift_p1_summary_free(first);
        others.into_iter().for_each(|summary| sift_p1_summary_free(summary));
        Ok(facts)
    }
}

/// The `n`th fact, from 1 on.
#[pg_entry(sql)]
pub fn sift_test_build_codecs(call: SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    let at = call.arg::<i32>(0).unwrap_or_default();
    Ok(facts()?.get((at - 1) as usize).copied())
}
