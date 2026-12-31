//! Finds two rows with the same key in rows that come in the order of the key.

use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::l0::uniq::build::order_violation;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;

/// The key of the last row, as [`order_violation`] reads it.
#[derive(Debug)]
pub struct SortedKeys<'a> {
    table: &'a HostRel,
    index: &'a HostRel,
    f: &'a CSiftF2Rel,
    before: Vec<u8>,
    key: Vec<u8>,
}

impl<'a> SortedKeys<'a> {
    pub const fn new(table: &'a HostRel, index: &'a HostRel, f: &'a CSiftF2Rel) -> Self {
        Self { table, index, f, before: Vec::new(), key: Vec::new() }
    }

    /// Adds the row that a cursor of the build is at.
    ///
    /// # Safety
    /// `cursor` is a `CStageSliceCursor` that stands on a row.
    pub unsafe fn visit(&mut self, cursor: *mut u8) -> Result<(), SiftError> {
        let Some(shape) = self.index.index() else { return Ok(()) };
        // SAFETY: the offsets are those of the cursor, and it has its columns.
        unsafe {
            let (row, ndels) = (cursor.add(196).cast::<u32>().read(), cursor.add(240).cast::<u32>().read());
            let (deleted, dels) = (cursor.add(244).cast::<u32>(), cursor.add(248).cast::<*const u8>().read());
            if *deleted < ndels && dels.add(*deleted as usize * 12).cast::<u32>().read_unaligned() == row {
                *deleted += 1;
                return Ok(());
            }
            let (cols, row) = (cursor.add(232).cast::<*const u8>().read(), row as usize);
            let kinds = cursor.add(8).cast::<*const u8>().read().add(8).cast::<*const i32>().read();
            self.key.clear();
            for at in 0..shape.keys {
                let column = cols.add(at * 80);
                let nulls = column.add(8).cast::<*const bool>().read();
                if *column != 0 || (!nulls.is_null() && *nulls.add(row)) {
                    if !shape.nulls_not_distinct {
                        return Ok(());
                    }
                    self.key.extend(u32::MAX.to_ne_bytes());
                } else if *kinds.add(at) == SIFT_CELL_INT as i32 {
                    self.key.extend(8u32.to_ne_bytes());
                    self.key.extend((*column.add(24).cast::<*const i64>().read().add(row)).to_ne_bytes());
                } else {
                    let len = *column.add(48).cast::<*const u32>().read().add(row);
                    self.key.extend(len.to_ne_bytes());
                    let bytes = *column.add(40).cast::<*const *const u8>().read().add(row);
                    self.key.extend_from_slice(opt_slice(bytes, len as usize));
                }
            }
        }
        if !self.before.is_empty() && self.before == self.key {
            return Err(order_violation(self.table, self.index, self.f, &self.key));
        }
        core::mem::swap(&mut self.before, &mut self.key);
        Ok(())
    }
}
