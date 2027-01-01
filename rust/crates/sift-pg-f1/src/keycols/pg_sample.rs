use crate::keycols::cube::{ArrCandResC, CUBE_STRETCH_BLOCKS, CUBE_STRETCHES, CubeCandC, RowsPairC};
use crate::keycols::pg::*;
use crate::leaf::pg;
use core::ffi::{CStr, c_char};
use core::ops::{ControlFlow, Range};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_f1_col::sample_sets::{arr_set_insert, cube_set_insert, rows_pair_count_cells};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftColSample;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{McxtOps, McxtRef, Pg, PgError, PgMemCtx, TableRow, TableRows, guard};
use sift_pg_col::shred::pg::sift_shred_array_elem_ok;
use sift_pg_col::types::sift_flip7_types_is_array;
use sift_pg_sys::pg::{InvalidOid, get_element_type, quote_identifier};
const CUBE_SET_SLOTS: usize = 1024;
const ROWS_CAP: usize = 1 << 16;
const ROWS_CELLS_LIM: u32 = 4096;
const ROWS_SLOTS: usize = 4 * (ROWS_CELLS_LIM as usize);
const ARR_SET_SLOTS: usize = 1 << 19;
const ARR_SAMPLE_ROWS: usize = 4096;
const ARR_SAMPLE_ELEMS: u64 = 200_000;
const ARR_COLUMNS: usize = 16;

/// The runs of blocks that a sample reads, spread evenly over the heap.
pub(crate) unsafe fn heap_stretches(heap: &HostRel) -> Result<Vec<Range<u32>>, SiftError> {
    let blocks = unsafe { sift_r3_kc_heap_nblocks(heap)? };
    let count = CUBE_STRETCHES.min(blocks.div_ceil(CUBE_STRETCH_BLOCKS) as usize) as u32;
    let start = |at: u32| (u64::from(at) * u64::from(blocks) / u64::from(count)) as u32;
    Ok((0..count).map(|at| start(at)..start(at) + CUBE_STRETCH_BLOCKS.min(blocks / count)).collect())
}
/// Reads rows of the heap into sets of hashes. Values are unpacked in a context that each row empties.
struct HeapSample<'a> {
    table: TableRows<'a>,
    row: PgMemCtx<'a>,
}
impl HeapSample<'_> {
    unsafe fn new(heap: &HostRel, name: &'static CStr) -> Result<Self, PgError> {
        // SAFETY: the caller holds the heap open and locked, and its context outlives the sample.
        unsafe {
            Ok(Self {
                table: TableRows::new(heap.as_ptr().cast(), ptr::null_mut()),
                row: PgMemCtx::small(McxtRef::from_raw(ptr::null_mut()), name)?,
            })
        }
    }
    /// Reads up to `limit` rows of `blocks` and returns how many there were.
    unsafe fn read(
        &mut self,
        blocks: &Range<u32>,
        limit: usize,
        mut each: impl FnMut(Pg<'_>, TableRow<'_>),
    ) -> Result<usize, PgError> {
        let mut rows = 0;
        // SAFETY: `each` follows the contract of the token.
        unsafe {
            self.table.scan(Some(blocks.clone()), |token, row| {
                self.row.scratch(token, || each(token, row));
                rows += 1;
                if rows < limit { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            })?;
        }
        Ok(rows)
    }
}
fn value_hash(token: Pg<'_>, row: TableRow<'_>, attribute: i16) -> u64 {
    row.value(token, attribute).map_or(1, |value| value.hash(token) | 2)
}
/// Counts the distinct values of each candidate in each stretch, and returns the stretches.
pub(crate) unsafe fn cube_sample(heap: &HostRel, cands: &mut [CubeCandC]) -> Result<Vec<Range<u32>>, SiftError> {
    let stretches = unsafe { heap_stretches(heap)? };
    let limit = unsafe { pg::cube_group_limit() } as u32;
    let mut sets = vec![[0u64; CUBE_SET_SLOTS]; cands.len()];
    let mut seen = vec![0u32; cands.len()];
    let mut sample = unsafe { HeapSample::new(heap, c"sift cube ranking row")? };
    for blocks in &stretches {
        sets.fill([0; CUBE_SET_SLOTS]);
        seen.fill(0);
        // SAFETY: the closure owns no value.
        unsafe {
            sample.read(blocks, usize::MAX, |token, row| {
                for ((set, seen), cand) in sets.iter_mut().zip(&mut seen).zip(&*cands) {
                    if *seen <= limit {
                        cube_set_insert(set, seen, value_hash(token, row, cand.hatt));
                    }
                }
            })?;
        }
        for (cand, seen) in cands.iter_mut().zip(&seen) {
            cand.fit += u32::from(*seen <= limit);
            cand.groups += u64::from(*seen);
        }
    }
    Ok(stretches)
}
/// Counts the distinct pairs of values of two candidates in each stretch. The pair `x`, `y` is at
/// `x * cands.len() + y`.
pub(crate) unsafe fn rows_sample(
    heap: &HostRel,
    stretches: &[Range<u32>],
    cands: &[CubeCandC],
) -> Result<Vec<RowsPairC>, SiftError> {
    let mut pairs = vec![RowsPairC::default(); cands.len() * cands.len()];
    let mut keys = vec![vec![0u64; ROWS_CAP]; cands.len()];
    let mut cells = vec![0u64; ROWS_SLOTS];
    let mut sample = unsafe { HeapSample::new(heap, c"sift rows rollup row")? };
    for blocks in stretches {
        let mut at = 0;
        // SAFETY: the closure owns no value.
        let rows = unsafe {
            sample.read(blocks, ROWS_CAP, |token, row| {
                for (keys, cand) in keys.iter_mut().zip(cands) {
                    keys[at] = value_hash(token, row, cand.hatt);
                }
                at += 1;
            })?
        };
        let limit = (rows as u32 / 10).min(ROWS_CELLS_LIM);
        for x in 0..cands.len() {
            for y in (x + 1)..cands.len() {
                if let Some(count) = rows_pair_count_cells(&keys[x][..rows], &keys[y][..rows], limit, &mut cells) {
                    let pair = &mut pairs[x * cands.len() + y];
                    pair.ok += 1;
                    pair.cells += u64::from(count);
                }
            }
        }
    }
    Ok(pairs)
}
/// An array column and the hashes of the arrays and elements that the sample saw in it.
struct ArrayColumn {
    found: ArrCandResC,
    arrays: Vec<u64>,
    elements: Vec<u64>,
}
impl ArrayColumn {
    fn add(&mut self, token: Pg<'_>, row: TableRow<'_>) {
        let Self { found, arrays, elements } = self;
        found.seen += 1;
        let Some(value) = row.value(token, found.hatt) else { return };
        value.read_array(token, |array| {
            found.rows += 1;
            found.bytes += array.size() as u64;
            arr_set_insert(arrays, &mut found.distinct_arrs, array.hash());
            if found.distinct_els >= ARR_SAMPLE_ELEMS {
                return;
            }
            array.elements(token, |element| {
                found.elems += 1;
                if let Some(element) = element {
                    arr_set_insert(elements, &mut found.distinct_els, element.hash(token));
                }
                if found.distinct_els < ARR_SAMPLE_ELEMS { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            });
        });
    }
}
unsafe fn array_columns(index: &HostRel) -> Result<Vec<ArrayColumn>, SiftError> {
    let mut columns = Vec::new();
    unsafe {
        let (_, first) = crate::leaf::helpers::index_attribute(index, 0);
        for idx in 0..first.7 as i32 {
            let (type_id, attribute) = crate::leaf::helpers::index_attribute(index, i64::from(idx));
            let hatt = attribute.1 as i16;
            if hatt == 0 || columns.len() == ARR_COLUMNS {
                continue;
            }
            let name = attribute.4.cast::<c_char>();
            let element = guard(|| {
                if !sift_flip7_types_is_array(type_id) || cstr_bytes(quote_identifier(name)) != cstr_bytes(name) {
                    return InvalidOid;
                }
                get_element_type(type_id)
            })?;
            if !sift_shred_array_elem_ok(element) {
                continue;
            }
            let (is_int, elem_type) = match element {
                INT2OID => (true, "int2"),
                INT4OID => (true, "int4"),
                INT8OID => (true, "int8"),
                _ => (false, "text"),
            };
            columns.push(ArrayColumn {
                found: ArrCandResC { idx, hatt, is_int, elem_type, ..ArrCandResC::default() },
                arrays: vec![0; ARR_SET_SLOTS],
                elements: vec![0; ARR_SET_SLOTS],
            });
        }
    }
    Ok(columns)
}
/// Measures the array columns of an index over the rows of `sample`, or over the stretches without one.
pub(crate) unsafe fn array_sample(
    heap: &HostRel,
    index: &HostRel,
    stretches: &[Range<u32>],
    sample: Option<&CSiftColSample>,
) -> Result<Vec<ArrCandResC>, SiftError> {
    let mut columns = unsafe { array_columns(index)? };
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let mut reader = unsafe { HeapSample::new(heap, c"sift array sample row")? };
    // SAFETY: a sample holds live rows of this heap, and the closures own no value.
    unsafe {
        if let Some(sample) = sample {
            let stored = opt_slice(sample.rows, sample.nrows.max(0) as usize);
            let rows = stored.len().min(ARR_SAMPLE_ROWS);
            let tuples = (0..rows).map(|row| stored[row * stored.len() / rows].tuple.cast());
            reader.table.stored(tuples, |token, row| {
                reader.row.scratch(token, || columns.iter_mut().for_each(|column| column.add(token, row)));
            })?;
        } else {
            for blocks in stretches {
                reader.read(blocks, ARR_SAMPLE_ROWS / stretches.len(), |token, row| {
                    columns.iter_mut().for_each(|column| column.add(token, row));
                })?;
            }
        }
    }
    Ok(columns.into_iter().map(|column| column.found).collect())
}
pub unsafe extern "C" fn keycols_col_stats(
    heap: *mut HostRel,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            if let Some((nd, c, w)) = sift_r3_kc_col_stats(&*heap, hatt)? {
                *ndistinct = nd;
                *corr = c;
                *width = w;
                *ok = true;
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_auto_paths(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const sift_abi::handles::SiftColSample,
) {
    unsafe {
        pg_result(index, || {
            crate::keycols::cube::sift_rs_col_auto_paths(&*heap, &*index, sample.cast::<CSiftColSample>().as_ref())
        })
    };
}
