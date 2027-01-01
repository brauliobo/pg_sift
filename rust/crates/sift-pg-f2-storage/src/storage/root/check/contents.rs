use super::{McxtDeleteGuard, create_mcxt};
use crate::f2::storage::abi::GranuleViewRef;
use crate::f2::storage::abi::granule::{CGranuleView, CStrCell, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW};
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::granule::codes::sift_rs_granule_point_strs;
use crate::f2::storage::granule::core::sift_rs_granule_point_ints;
use crate::f2::storage::part::point_dir::{CPointCol, CPointDir, candidates::read_bucket, sift_rs_point_dir_open};
use crate::f2::storage::part::skip_probe::{CSkipReader, KeyValue, sift_rs_skip_open, skip_keeps};
use sift_abi::HostRel;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_f2_part::point_dir::{
    SIFT_POINT_ROW_BITS, point_bucket, point_hash_bytes, point_hash_combine, point_hash_i64,
};
use sift_host::SiftError;
const SAMPLE_ROWS: usize = 8;
#[derive(Clone, Copy, Default)]
struct SampledCells {
    is_int: bool,
    ints: [i64; SAMPLE_ROWS],
    nulls: [bool; SAMPLE_ROWS],
    texts: [CStrCell; SAMPLE_ROWS],
}
impl SampledCells {
    fn value(&self, i: usize) -> Option<KeyValue<'_>> {
        let text = &self.texts[i];
        if self.is_int {
            (!self.nulls[i]).then(|| KeyValue::Int(self.ints[i]))
        } else {
            // SAFETY: the reader of the cells set the pointer and the length of a string of the open granule.
            (!text.isnull).then(|| {
                KeyValue::Text(unsafe { sift_pg_base::guard::opt_slice(text.p.cast::<u8>(), text.len as usize) })
            })
        }
    }
}
fn point_hash(value: KeyValue<'_>) -> u64 {
    match value {
        KeyValue::Int(v) => point_hash_i64(v),
        KeyValue::Text(s) => point_hash_bytes(s),
    }
}
/// Looks values of each granule up in the skipping indexes and in the point directory of their part, as a scan does.
pub(super) struct ContentCheck<'a> {
    rel: &'a HostRel,
    part: &'a CSiftPart,
    kinds: &'a [i32],
    skip: Option<&'a mut CSkipReader>,
    points: Option<&'a CPointDir>,
    bucket: Vec<u32>,
    _memory: McxtDeleteGuard,
}
impl<'a> ContentCheck<'a> {
    pub(super) unsafe fn open(rel: &'a HostRel, part: &'a CSiftPart, kinds: &'a [i32]) -> Result<Self, SiftError> {
        // SAFETY: both readers live in `memory`, which goes with this value.
        unsafe {
            let memory = create_mcxt(c"sift f2 check contents")?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(memory.0.cast());
            let reader = sift_pg_col::host::types::PartReader::borrow(rel, part)?;
            let skip = sift_rs_skip_open(reader)?.map_or(core::ptr::null_mut(), |r| r.into_raw());
            let points = sift_rs_point_dir_open(reader, memory.0.cast::<sift_abi::HostMemCtx>().as_ref())?
                .map(|dir| dir.into_raw().cast_const());
            Ok(Self {
                rel,
                part,
                kinds,
                skip: skip.as_mut(),
                points: points.and_then(|p| p.as_ref()),
                bucket: Vec::new(),
                _memory: memory,
            })
        }
    }
    fn keys(&self) -> &'a [CPointCol] {
        self.points.map_or(&[], |dir| &dir.cols[..usize::from(dir.hdr.ncols)])
    }
    fn cells(
        &self,
        v: &CGranuleView,
        col: usize,
        rows: &[u16; SAMPLE_ROWS],
    ) -> Result<Option<SampledCells>, SiftError> {
        let apart = GranuleViewRef::from_ref(v)
            .chunk_ref(col + 1)
            .is_none_or(|chunk| chunk.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS) != 0);
        let kind = self.kinds[col];
        let mut cells = SampledCells { is_int: kind == SIFT_CELL_INT as i32, ..Default::default() };
        if apart || !(cells.is_int || kind == SIFT_CELL_STR as i32) {
            return Ok(None);
        }
        let n = SAMPLE_ROWS as u16;
        // SAFETY: `v` is an open granule, `rows` are rows of it, and each output holds one cell for each of them.
        unsafe {
            if cells.is_int {
                let (ints, nulls) = (cells.ints.as_mut_ptr(), cells.nulls.as_mut_ptr());
                sift_rs_granule_point_ints(
                    &*v,
                    col as i32,
                    &rows[..usize::from(n)],
                    sift_pg_base::guard::opt_slice_mut(ints, usize::from(n)),
                    sift_pg_base::guard::opt_slice_mut(nulls, usize::from(n)),
                )?;
            } else {
                sift_rs_granule_point_strs(&*v, col as i32, &rows[..usize::from(n)], &mut cells.texts)?;
            }
        }
        Ok(Some(cells))
    }
    fn lost(&self, what: &str, col: impl core::fmt::Display, g: u32, row: u16) -> SiftError {
        let part_gen = self.part.hdr().part_gen;
        corrupt_err(format!("Part {part_gen}: {what} of column {col} does not find row {row} of granule {g}."))
    }
    pub(super) fn check(&mut self, v: &CGranuleView, g: u32, nrows: u16) -> Result<(), SiftError> {
        if nrows == 0 || (self.skip.is_none() && self.points.is_none()) {
            return Ok(());
        }
        let last = usize::from(nrows) - 1;
        let rows: [u16; SAMPLE_ROWS] = core::array::from_fn(|i| (i * last / (SAMPLE_ROWS - 1)) as u16);
        for col in 0..self.kinds.len() {
            if !self.skip.as_ref().is_some_and(|skip| skip.covers(col as i32)) {
                continue;
            }
            let Some(cells) = self.cells(v, col, &rows)? else { continue };
            for (i, &row) in rows.iter().enumerate() {
                if let (Some(value), Some(skip)) = (cells.value(i), self.skip.as_mut())
                    // SAFETY: the reader was opened on this part, and `g` is one of its granules.
                    && !unsafe { skip_keeps(self.rel, self.part, skip, g, col as i32, value)? }
                {
                    return Err(self.lost("a skipping index", col, g, row));
                }
            }
        }
        for key in self.keys() {
            self.check_key(v, g, key, &rows)?;
        }
        Ok(())
    }
    fn check_key(
        &mut self,
        v: &CGranuleView,
        g: u32,
        key: &CPointCol,
        rows: &[u16; SAMPLE_ROWS],
    ) -> Result<(), SiftError> {
        let leaves = &key.leaves[..usize::from(key.nleaves)];
        let mut hashes = [Some(0u64); SAMPLE_ROWS];
        for (k, &leaf) in leaves.iter().enumerate() {
            let Some(cells) = self.cells(v, usize::from(leaf), rows)? else { return Ok(()) };
            for (i, hash) in hashes.iter_mut().enumerate() {
                let next = cells.value(i).map(point_hash);
                *hash = hash.zip(next).map(|(h, x)| if k == 0 { x } else { point_hash_combine(h, x) });
            }
        }
        let Some(dir) = self.points else { return Ok(()) };
        for (&row, hash) in rows.iter().zip(hashes) {
            let Some(hash) = hash else { continue };
            self.bucket.clear();
            // SAFETY: the directory was opened on this part, and the bucket is below the number of its key.
            unsafe {
                let b = point_bucket(hash, key.log2_buckets);
                read_bucket(self.rel, self.part, dir, key, b, &mut self.bucket)?;
            }
            if !self.bucket.contains(&(g << SIFT_POINT_ROW_BITS | u32::from(row))) {
                return Err(self.lost("the point directory", leaves[0], g, row));
            }
        }
        Ok(())
    }
}
