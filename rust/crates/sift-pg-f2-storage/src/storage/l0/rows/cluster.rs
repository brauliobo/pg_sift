use core::ptr;

use sift_f2_l0::rows::{Cell, ClusterGate, ClusterHost, ClusterPolicy, Clustered, Rows, Value};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

use sift_pg_table::rows::kind_code;

use super::lend::{TextArrays, describe};
use crate::abi::sift_types::CSiftPartSpec;
use crate::c::{sift_host_hash_bytes, sift_host_hash_u32_ext};
use crate::f2::storage::abi::granule::{CChunkOpts, CChunkRef, CStringInfoData};
use crate::f2::storage::abi::granule_gp::{SIFT_CELL_STR, SIFT_CHINT_UUID, SIFT_TIER_WARM_L1, tier_is_cold};
use crate::f2::storage::granule::enc::{chunk_put_impl, sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{SIFT_CHINT_ASTEXT, sift_r3_rb_chunk_put_tids_try, sift_r3_rb_granule_rows};

struct PartEncoder<'a>(&'a CSiftPartSpec);

impl PartEncoder<'_> {
    fn encode(&self, rows: &Rows, cols: &[usize], picks: &[usize], to: &mut CStringInfoData) -> Result<(), SiftError> {
        let options = CChunkOpts {
            tier: SIFT_TIER_WARM_L1,
            alg: self.0.compress_alg,
            dict: ptr::null(),
            fsst: ptr::null(),
            cdict: ptr::null(),
            framed: false,
            framed_large: false,
            _pad: [0; 6],
        };
        let (count, mut chunk) = (picks.len() as i32, CChunkRef::default());
        let tids: Vec<u64> = picks.iter().map(|&row| rows.tids()[row]).collect();
        // SAFETY: `tids` holds `count` addresses.
        unsafe { sift_r3_rb_chunk_put_tids_try(to, tids.as_ptr(), count, &mut chunk, &options)? };
        cols.iter().try_for_each(|&col| {
            let cells = || picks.iter().map(|&row| rows.cell(col, row));
            let nulls: Vec<bool> = cells().map(|cell| cell.value.is_none()).collect();
            let ints: Vec<i64> = cells().map(|cell| cell.int().unwrap_or(0)).collect();
            let float = |cell: Cell<'_>| if let Some(Value::Float(value)) = cell.value { value } else { 0.0 };
            let floats: Vec<f64> = cells().map(float).collect();
            let texts = cells().map(|cell| if let Some(Value::Text(text)) = cell.value { Some(text) } else { None });
            let texts = TextArrays::collect(rows, picks.len(), texts)?;
            let mut column = describe(self.0, col, kind_code(rows.layout().kinds()[col]));
            (column.i, column.f, column.isnull) = (ints.as_ptr(), floats.as_ptr(), nulls.as_ptr());
            (column.s, column.slen) = (texts.at.as_ptr(), texts.len.as_ptr());
            chunk_put_impl(to, &column, count, &mut chunk, &options)
        })
    }
}

impl ClusterHost for PartEncoder<'_> {
    fn hash_text(&self, text: &[u8]) -> u32 {
        // SAFETY: the bytes are those of `text`.
        unsafe { sift_host_hash_bytes(text.as_ptr(), text.len()) }
    }

    fn hash_number(&self, low: u32, high: u64) -> u64 {
        // SAFETY: it only computes.
        unsafe { sift_host_hash_u32_ext(low, high) }
    }

    fn encoded_bytes(&self, rows: &Rows, cols: &[usize], picks: &[usize]) -> Result<u64, SiftError> {
        let mut to = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
        sb_init(&mut to)?;
        let encoded = self.encode(rows, cols, picks, &mut to);
        let bytes = to.len as u64;
        sb_free(&mut to);
        encoded.map(|()| bytes)
    }
}

/// Orders sorted rows for a part of `tier` by more than their sort columns where that pays. `kinds` are the kinds of
/// the columns before codes of a dictionary took the place of texts.
pub fn cluster(
    rows: &mut Rows,
    spec: &CSiftPartSpec,
    tier: i32,
    kinds: Option<&[i32]>,
    prune: bool,
    gate: Option<&mut ClusterGate>,
) -> Result<Clustered, SiftError> {
    let ncols = rows.layout().ncols();
    // SAFETY: the hints of a spec are one per column, and the granule size is read on the backend thread.
    let (hints, granule_rows) =
        unsafe { (spec.hints.as_ref().map(|first| opt_slice(first, ncols)), sift_r3_rb_granule_rows() as usize) };
    let is_random = |&col: &usize| hints.is_some_and(|hints| hints[col] & !SIFT_CHINT_ASTEXT == SIFT_CHINT_UUID);
    let is_coded = |&col: &usize| kinds.is_some_and(|kinds| kinds[col] == SIFT_CELL_STR as i32);
    let policy = ClusterPolicy {
        granule_rows,
        time_col: usize::try_from(spec.time_col - 1).ok(),
        random: &(0..ncols).filter(is_random).collect::<Vec<_>>(),
        coded: &(0..ncols).filter(is_coded).collect::<Vec<_>>(),
        prune,
    };
    if !tier_is_cold(tier) {
        return Ok(Clustered::default());
    }
    rows.cluster(&PartEncoder(spec), &policy, gate)
}
