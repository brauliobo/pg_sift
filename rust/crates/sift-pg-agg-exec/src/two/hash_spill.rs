use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::leaf::{
    sift_r3_th_call_emit, sift_r3_th_restore_spilled_row, sift_r3_th_spill_level_part, sift_r3_th_store_min_tup,
};
use crate::spill::set::SpillPartitions;
use crate::two::hash::{
    CTwoHash, HashRow, TWO_HASH_MAX_LEVEL, build_buckets, sift_r3_mcxt_reset, sift_r3_th_store_slot, take_spill_set,
    two_hash_next, two_hash_probe, two_spill_nparts,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;

type TwoPairFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

struct SpilledJoin<'a> {
    h: &'a mut CTwoHash,
    cell_slot: *mut HostSlot,
    none_slot: *mut HostSlot,
    emit: TwoPairFn,
    arg: *mut c_void,
    /// The record that a slot points to. Words, because PostgreSQL reads a tuple at an aligned place.
    tuple: Vec<u64>,
}

fn copy_to_words(words: &mut Vec<u64>, bytes: &[u8]) {
    words.clear();
    words.extend(bytes.chunks(size_of::<u64>()).map(|chunk| {
        let mut word = [0; size_of::<u64>()];
        word[..chunk.len()].copy_from_slice(chunk);
        u64::from_ne_bytes(word)
    }));
}

fn repartition(
    from: &mut SpillPartitions,
    part: u32,
    to: &mut SpillPartitions,
    level: u32,
    wanted: impl Fn(u32) -> bool,
) -> Result<(), SiftError> {
    from.read(part)?;
    while let Some((hash, record)) = from.next()? {
        let sub = sift_r3_th_spill_level_part(hash, level + 1, to.nparts());
        if wanted(sub) {
            to.put(sub, hash, record)?;
        }
    }
    from.drop_part(part);
    Ok(())
}

impl SpilledJoin<'_> {
    fn key_bytes(&self) -> usize {
        self.h.nkeys as usize * (size_of::<u64>() + size_of::<bool>()) + 4 * size_of::<i64>()
    }

    fn memory_of(&self, rows: &SpillPartitions, part: u32) -> u64 {
        rows.bytes(part) + rows.records(part) * (size_of::<HashRow>() + self.key_bytes()) as u64
    }

    unsafe fn store(&mut self, record: &[u8], slot: *mut HostSlot) {
        copy_to_words(&mut self.tuple, record);
        unsafe { sift_r3_th_store_min_tup(self.tuple.as_ptr().cast(), slot) };
    }

    unsafe fn emit(&self, cell: *mut HostSlot, row: *mut HostSlot) -> Result<(), SiftError> {
        unsafe { sift_r3_th_call_emit(self.emit, self.arg.cast(), cell.cast(), row.cast()) }
    }

    /// Loads the rows of the spine that come next and fit the budget. False when there are no more.
    unsafe fn load_chunk(&mut self, rows: &mut SpillPartitions) -> Result<bool, SiftError> {
        let (per_row, mut cap) = (size_of::<HashRow>() + self.key_bytes(), 64i64);
        let h = &mut *self.h;
        unsafe {
            h.row = pg_alloc_bytes(h.rows_cx, cap as usize * size_of::<HashRow>(), 8, false)?.cast();
            (h.nrows, h.bytes, h.bucket) = (0, 0, ptr::null_mut());
            while let Some((hash, record)) = rows.next()? {
                let bytes = per_row + record.len();
                let grow = if h.nrows == cap { cap as usize * size_of::<HashRow>() } else { 0 };
                if h.nrows > 0 && (h.bytes + bytes + grow) as u64 > h.budget {
                    rows.unread();
                    break;
                }
                if h.nrows == cap {
                    cap *= 2;
                    h.row = pg_realloc_bytes(h.row.cast(), cap as usize * size_of::<HashRow>())?.cast();
                }
                sift_r3_th_restore_spilled_row(h, hash, record, h.row.add(h.nrows as usize))?;
                h.nrows += 1;
                h.bytes += bytes;
            }
            if h.nrows > 0 {
                build_buckets(h)?;
            }
        }
        Ok(h.nrows > 0)
    }

    unsafe fn emit_unmatched_part(&mut self, rows: &mut SpillPartitions, part: u32) -> Result<(), SiftError> {
        if self.h.left {
            rows.read(part)?;
            while let Some((_, record)) = rows.next()? {
                unsafe {
                    self.store(record, self.h.slot);
                    self.emit(self.none_slot, self.h.slot)?;
                }
            }
        }
        rows.drop_part(part);
        Ok(())
    }

    unsafe fn emit_unmatched_chunk(&mut self) -> Result<(), SiftError> {
        for i in 0..self.h.nrows {
            unsafe {
                let row = &*self.h.row.add(i as usize);
                if !row.matched {
                    let slot = sift_r3_th_store_slot(self.h, row.tuple.cast());
                    self.emit(self.none_slot, slot.cast())?;
                }
            }
        }
        Ok(())
    }

    unsafe fn join_part(
        &mut self,
        rows: &mut SpillPartitions,
        cells: &mut SpillPartitions,
        part: u32,
    ) -> Result<(), SiftError> {
        unsafe {
            rows.read(part)?;
            while self.load_chunk(rows)? {
                cells.read(part)?;
                while let Some((_, record)) = cells.next()? {
                    check_interrupts()?;
                    self.store(record, self.cell_slot);
                    two_hash_probe(self.h, self.cell_slot.cast())?;
                    loop {
                        let row = two_hash_next(self.h)?;
                        if row.is_null() {
                            break;
                        }
                        self.emit(self.cell_slot, row.cast())?;
                    }
                }
                if self.h.left {
                    self.emit_unmatched_chunk()?;
                }
                sift_r3_mcxt_reset(self.h.rows_cx);
                (self.h.row, self.h.bucket) = (ptr::null_mut(), ptr::null_mut());
                (self.h.nrows, self.h.bytes) = (0, 0);
            }
        }
        rows.drop_part(part);
        cells.drop_part(part);
        Ok(())
    }

    unsafe fn split_part(
        &mut self,
        rows: &mut SpillPartitions,
        cells: &mut SpillPartitions,
        part: u32,
        level: u32,
        memory: u64,
    ) -> Result<(), SiftError> {
        let nparts = two_spill_nparts(memory, self.h.budget);
        let (mut sub_rows, mut sub_cells) = (SpillPartitions::new(nparts)?, SpillPartitions::new(nparts)?);
        repartition(rows, part, &mut sub_rows, level, |_| true)?;
        repartition(cells, part, &mut sub_cells, level, |sub| sub_rows.records(sub) > 0)?;
        let mut filled = (0..nparts).filter(|&sub| sub_rows.records(sub) > 0);
        unsafe {
            match (filled.next(), filled.next()) {
                (None, _) => Ok(()),
                (Some(only), None) if sub_cells.records(only) == 0 => self.emit_unmatched_part(&mut sub_rows, only),
                (Some(only), None) => self.join_part(&mut sub_rows, &mut sub_cells, only),
                _ => self.join_set(&mut sub_rows, Some(&mut sub_cells), level + 1),
            }
        }
    }

    unsafe fn join_set(
        &mut self,
        rows: &mut SpillPartitions,
        mut cells: Option<&mut SpillPartitions>,
        level: u32,
    ) -> Result<(), SiftError> {
        for part in 0..rows.nparts() {
            check_interrupts()?;
            let nrows = rows.records(part);
            match &mut cells {
                Some(cells) if nrows > 0 && cells.records(part) > 0 => {
                    let memory = self.memory_of(rows, part);
                    unsafe {
                        if level < TWO_HASH_MAX_LEVEL && nrows > 1 && memory > self.h.budget {
                            self.split_part(rows, cells, part, level, memory)?;
                        } else {
                            self.join_part(rows, cells, part)?;
                        }
                    }
                }
                _ => {
                    unsafe { self.emit_unmatched_part(rows, part)? };
                    if let Some(cells) = &mut cells {
                        cells.drop_part(part);
                    }
                }
            }
        }
        Ok(())
    }
}

pub unsafe extern "C" fn sift_rs_two_hash_join_spilled(
    h: *mut CTwoHash,
    cell_slot: *mut HostSlot,
    none_slot: *mut HostSlot,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *h;
        let (rows, mut cells) = (take_spill_set(h.spill), take_spill_set(h.cell_spill));
        let mut join = SpilledJoin { h, cell_slot, none_slot, emit, arg, tuple: Vec::new() };
        crate::common::status(rows.map_or(Ok(()), |mut rows| join.join_set(&mut rows, cells.as_mut(), 0)), err)
    }
}
