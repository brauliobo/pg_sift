//! A column of outer keys in the form that the fold of the outer query reads.

use super::codes::Codes;
use super::outer_shape::Literals;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two_plan::t_pg_detoast_str;
use crate::shared::{CSiftStrView, CSiftVec};
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

/// The codes whose text was looked up last, by their lowest bits.
const RECENT: usize = 64;

enum Cells {
    I32(Vec<i32>),
    Bool(Vec<u8>),
    I64(Vec<i64>),
    Text(Vec<CSiftStrView>),
    Datum(Vec<usize>),
}

pub(crate) struct MergeColumn {
    typid: u32,
    cells: Cells,
    valid: [u64; VEC_WORDS],
}

fn put<T: Copy>(
    cells: &mut Vec<T>,
    valid: &mut [u64; VEC_WORDS],
    words: impl Iterator<Item = Option<i64>>,
    null: T,
    mut cell: impl FnMut(i64) -> Result<T, SiftError>,
) -> Result<*mut u8, SiftError> {
    cells.clear();
    *valid = [0; _];
    for (at, word) in words.enumerate() {
        valid[at >> 6] |= u64::from(word.is_some()) << (at & 63);
        cells.push(word.map_or(Ok(null), &mut cell)?);
    }
    Ok(cells.as_mut_ptr().cast())
}

fn unknown(word: i64) -> SiftError {
    SiftError::invariant(format!("the word {word} of an outer key has no value"))
}

impl MergeColumn {
    pub(crate) fn new(typid: u32) -> Self {
        let cells = match vec_type_of_oid(typid) {
            SVEC_I32 => Cells::I32(Vec::with_capacity(VEC_LEN)),
            SVEC_BOOL => Cells::Bool(Vec::with_capacity(VEC_LEN)),
            SVEC_STRVIEW => Cells::Text(Vec::with_capacity(VEC_LEN)),
            SVEC_DATUM => Cells::Datum(Vec::with_capacity(VEC_LEN)),
            _ => Cells::I64(Vec::with_capacity(VEC_LEN)),
        };
        Self { typid, cells, valid: [0; _] }
    }

    /// Fills the column. The view is good until the column is filled again.
    pub(crate) fn fill(
        &mut self,
        words: impl Iterator<Item = Option<i64>>,
        literals: &Literals,
        source: Option<(Codes<'_>, usize)>,
    ) -> Result<CSiftVec, SiftError> {
        let valid = &mut self.valid;
        let coded = |word| source.map(|(codes, key)| codes.datum(key, word)).ok_or_else(|| unknown(word));
        let data = match &mut self.cells {
            Cells::I32(cells) => put(cells, valid, words, 0, |word| Ok(word as i32)),
            Cells::Bool(cells) => put(cells, valid, words, 0, |word| Ok(u8::from(word != 0))),
            Cells::I64(cells) => put(cells, valid, words, 0, Ok),
            Cells::Datum(cells) => put(cells, valid, words, 0, |word| {
                if word < 0 { literals.datum(word).ok_or_else(|| unknown(word)) } else { coded(word) }
            }),
            Cells::Text(cells) => {
                let mut recent = [(-1, CSiftStrView::empty()); RECENT];
                put(cells, valid, words, CSiftStrView::empty(), |word| {
                    if word < 0 {
                        let text = literals.text(word).ok_or_else(|| unknown(word))?;
                        return Ok(make_str_view(text.as_ptr(), text.len() as u32));
                    }
                    let slot = &mut recent[word as usize % RECENT];
                    if slot.0 != word {
                        let (mut text, mut len) = (ptr::null(), 0);
                        // SAFETY: the dictionary of a text key holds texts.
                        unsafe { t_pg_detoast_str(coded(word)?, &mut text, &mut len) }?;
                        *slot = (word, make_str_view(text.cast(), len));
                    }
                    Ok(slot.1)
                })
            }
        }?;
        let len = match &self.cells {
            Cells::I32(cells) => cells.len(),
            Cells::Bool(cells) => cells.len(),
            Cells::I64(cells) => cells.len(),
            Cells::Text(cells) => cells.len(),
            Cells::Datum(cells) => cells.len(),
        };
        let all_valid = self.valid.iter().map(|word| word.count_ones() as usize).sum::<usize>() == len;
        let mut vec = CSiftVec::empty_typed(vec_type_of_oid(self.typid)).parts();
        (vec.data, vec.len, vec.all_valid, vec.typbyval) = (data, len as u16, all_valid, false);
        vec.valid = if all_valid { ptr::null_mut() } else { self.valid.as_mut_ptr() };
        if matches!(self.cells, Cells::Datum(_)) {
            (vec.typid, vec.typlen) = (self.typid, -1);
        }
        unsafe { CSiftVec::from_parts(vec) }
    }
}
