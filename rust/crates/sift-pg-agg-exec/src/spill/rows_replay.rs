use crate::abi::vec::CSiftVec;
use crate::group::abi::CSiftAggGroup;
use crate::leaf::spill_stream::{sift_r3_rw_group_finish, sift_r3_rw_update_set};
use crate::shared::exec_abi_vec::CSiftVecParts;
use crate::spill::group::native_group_reset_state;
use crate::spill::key_sort::SpillKeySort;
use crate::spill::rows::{RowFile, rows_of, rows_unlock};
use core::ffi::c_void;
use core::ptr;
use sift_agg_exec::spilled_rows::{ColumnValues, RowBatch};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, check_interrupts};
fn gone() -> SiftError {
    SiftError::invariant("the spilled rows of a group are gone")
}
fn vector(rows: u16, ColumnValues { kind, words, valid, nan }: ColumnValues<'_>) -> Result<CSiftVec, SiftError> {
    // SAFETY: `words`, `valid`, and `nan` come from `RowBatch` and live for the batch.
    unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: words.as_mut_ptr().cast(),
            all_valid: valid.is_none(),
            valid: valid.map_or(ptr::null_mut(), |words| words.as_mut_ptr()),
            sel: ptr::null_mut(),
            len: rows,
            dense: true,
            r#type: kind.vtype,
            scale: kind.scale,
            dict: ptr::null(),
            nan: nan.map_or(ptr::null(), |words| words.as_ptr()),
            typid: kind.typid,
            typlen: kind.typlen,
            typbyval: kind.typbyval,
        })
    }
}
/// Gives the rows of the batch to the groups, as rows of the input.
unsafe fn use_batch(g: *mut CSiftAggGroup, batch: &mut RowBatch) -> Result<(), SiftError> {
    let (set, rows) = (i32::from(batch.set()), batch.rows());
    if rows == 0 {
        return Ok(());
    }
    let address = |long: &[u64]| long.as_ptr().expose_provenance() as u64;
    let columns = batch.columns().iter_mut();
    let mut vectors: Vec<_> = columns
        .map(|column| column.finish(rows, address).map(|values| vector(rows as u16, values)).transpose())
        .collect::<Result<_, _>>()?;
    let columns: Vec<*mut u8> =
        vectors.iter_mut().map(|v| v.as_mut().map_or(ptr::null_mut(), |v| ptr::from_mut(v).cast())).collect();
    // SAFETY: the vectors live until the end of this function. Nobody borrows the spilled rows, which this can add to.
    unsafe {
        let (keys, arguments) = columns.split_at((&*(*g).spec).keys.len().min(columns.len()));
        sift_r3_rw_update_set(g.cast(), set, rows as u16, keys.as_ptr(), arguments.as_ptr())?;
    }
    batch.clear();
    Ok(())
}
unsafe fn use_row(g: *mut CSiftAggGroup, batch: &mut RowBatch, row: &[u8]) -> Result<(), SiftError> {
    if !batch.push(row)? {
        unsafe { use_batch(g, batch)? };
        batch.push(row)?;
    }
    Ok(())
}
unsafe fn use_file(g: *mut CSiftAggGroup, batch: &mut RowBatch, file: &mut RowFile) -> Result<(), SiftError> {
    let rows = file.open()?;
    unsafe {
        while let Some((_, row)) = rows.next()? {
            use_row(g, batch, row)?;
        }
        use_batch(g, batch)
    }
}
unsafe fn sort_file(g: *const CSiftAggGroup, file: &mut RowFile) -> Result<SpillKeySort, SiftError> {
    // SAFETY: the group ends the sort before its memory goes.
    let mut sort = unsafe { SpillKeySort::begin((*g).cx, ((*g).budget / 1024).clamp(64, i32::MAX as u64) as i32)? };
    let rows = file.open()?;
    while let Some((hash, row)) = rows.next()? {
        sort.put(hash, row)?;
    }
    sort.sort()?;
    Ok(sort)
}
/// Uses the rows with the next hash.
unsafe fn use_next_key(g: *mut CSiftAggGroup, batch: &mut RowBatch, sort: &mut SpillKeySort) -> Result<(), SiftError> {
    let mut key = None;
    while let Some((hash, row)) = sort.next()? {
        if *key.get_or_insert(hash) != hash {
            sort.unread();
            break;
        }
        unsafe { use_row(g, batch, row)? };
        check_interrupts()?;
    }
    unsafe { use_batch(g, batch) }
}
/// Reads all rows that wait, for a group whose tables spill.
pub unsafe fn sift_rs_group_rows_drain(g: *mut c_void) -> Result<(), SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let Some(rows) = rows_of(g).filter(|_| (*g).spilled) else { return Ok(()) };
        rows.seal()?;
        let mut batch = core::mem::take(&mut rows.batch);
        while let Some(mut file) = rows_of(g).and_then(|rows| rows.next_file()) {
            use_file(g, &mut batch, &mut file)?;
            rows_of(g).ok_or_else(gone)?.finish_file(file);
        }
        rows_of(g).ok_or_else(gone)?.batch = batch;
        Ok(())
    }
}
/// Fills the tables from the next file, or with the next key of a sorted file. False when no rows are left.
pub unsafe fn sift_rs_group_rows_replay(g: *mut c_void) -> Result<bool, SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let Some(rows) = rows_of(g) else { return Ok(false) };
        rows.seal()?;
        if let Some(sort) = rows.sort.take_if(|sort| sort.is_done()) {
            rows.sorting = false;
            sort.end()?;
        }
        if !rows.has_more() {
            return Ok(false);
        }
        let _in = PgMcxtGuard::switch((*g).cx);
        native_group_reset_state(g, crate::consts::AGG_RESET_RECYCLE as i32)?;
        rows_unlock(g);
        let rows = rows_of(g).ok_or_else(gone)?;
        let (mut batch, mut sort) = (core::mem::take(&mut rows.batch), rows.sort.take());
        if sort.is_none() {
            let mut file = rows.next_file().ok_or_else(gone)?;
            rows.set_input(&file);
            if file.must_sort() {
                rows.sorting = true;
                sort = Some(sort_file(g, &mut file)?);
            } else {
                use_file(g, &mut batch, &mut file)?;
            }
            rows_of(g).ok_or_else(gone)?.finish_file(file);
        }
        if let Some(sort) = &mut sort {
            use_next_key(g, &mut batch, sort)?;
        }
        let rows = rows_of(g).ok_or_else(gone)?;
        (rows.batch, rows.sort) = (batch, sort);
        sift_r3_rw_group_finish(g.cast())?;
        Ok(true)
    }
}
