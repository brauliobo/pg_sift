use crate::plan::node::OwnedSlot;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::bytes::Record;
use sift_host::SiftError;
use sift_ht::spill_plan::{
    SPILL_DEPTH_MAX, SPILL_FILE_BYTES, SPILL_PARTS_MAX, spill_part_of, spill_rec_hash, spill_rec_len,
    spill_root_partitions, spill_stage_cap_bytes,
};
use sift_pg_agg_abi::vector::{CSiftRadixShape, CSiftRecBuf, CSiftSaltedHT};
use sift_pg_base::pg::{SpillFile, SpillPos};
pub const SIFT_SPILL_PARTS: usize = SPILL_PARTS_MAX;
pub const SIFT_SPILL_MAX_DEPTH: usize = SPILL_DEPTH_MAX;
pub use sift_abi::pg::BLCKSZ;
pub use sift_pg_agg_exec::consts::SIFT_HT_MIN_SLOTS;
pub type SiftRecPutFn = unsafe extern "C" fn(*mut c_void, u64, *const u8, u32);
pub type BsortCmpFn = unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> i32;
pub use crate::plan::order::bsort::sift_bsort_end as sift_r3_bsort_end;
pub use crate::plan::spill::ht::{
    bsort_begin_raw as sift_r3_bsort_begin_raw, bsort_finish as sift_r3_bsort_finish,
    bsort_next_raw as sift_r3_bsort_next_raw, bsort_put_raw as sift_r3_bsort_put_raw,
    rec_distinct_count as sift_r3_rec_distinct_count, rec_flush_ht as sift_r3_rec_flush_ht,
    rec_merge as sift_r3_rec_merge, rec_merge_state as sift_r3_rec_merge_state,
    rec_table_init as sift_r3_rec_table_init, shape_held as sift_r3_shape_held,
    shape_part_begin as sift_r3_shape_part_begin, spill_phase_visit as sift_r3_spill_phase_visit,
};
#[inline]
const fn spill_partitions(budget: u64) -> u32 {
    spill_root_partitions(budget)
}
#[inline]
const fn spill_stage_cap(budget: u64, nparts: u32) -> u32 {
    spill_stage_cap_bytes(budget, nparts)
}
use self::spill_part_of as part_of;
/// A piece of a partition: where it starts and its length. The place of the piece before it is written in front of it.
#[derive(Copy, Clone, Debug, Default)]
pub struct SpillChunk {
    pub part: i32,
    pub len: u32,
    pub at: i64,
}
sift_abi::record!(SpillChunk { part: i32, len: u32, at: i64 });
impl SpillChunk {
    pub const NONE: Self = Self { part: -1, len: 0, at: 0 };
}
/// The file at `slot`. Makes it at the first call.
fn file_at<'a>(slot: &'a mut Option<SpillFile>, open_files: &mut u32) -> Result<&'a SpillFile, SiftError> {
    Ok(match slot {
        Some(file) => file,
        none => {
            let file = SpillFile::for_query()?;
            *open_files += 1;
            none.insert(file)
        }
    })
}
#[derive(Debug)]
pub struct SpillSet {
    pub depth: u8,
    pub nparts: u32,
    pub stage_cap: usize,
    pub parent_records: u64,
    pub per_part: bool,
    pub file: Option<SpillFile>,
    pub files: Vec<Option<SpillFile>>,
    pub records: [u64; SIFT_SPILL_PARTS],
    pub tail: [Option<SpillPos>; SIFT_SPILL_PARTS],
    pub stage: Vec<Vec<u8>>,
    pub sealed: bool,
}
impl SpillSet {
    pub fn new(depth: u32, nparts: u32, stage_cap: u32) -> Self {
        let per_part = nparts <= 32;
        Self {
            depth: depth as u8,
            nparts,
            stage_cap: stage_cap as usize,
            parent_records: 0,
            per_part,
            file: None,
            files: core::iter::repeat_with(|| None).take(if per_part { nparts as usize } else { 0 }).collect(),
            records: [0u64; SIFT_SPILL_PARTS],
            tail: [None; SIFT_SPILL_PARTS],
            stage: if per_part { Vec::new() } else { (0..nparts as usize).map(|_| Vec::new()).collect() },
            sealed: false,
        }
    }
    pub fn write_chunk(
        &mut self,
        p: usize,
        data: &[u8],
        open_files: &mut u32,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        let file = file_at(&mut self.file, open_files)?;
        let at = file.position()?;
        let before = self.tail[p].map_or(SpillChunk::NONE, |tail| SpillChunk { part: tail.part, len: 0, at: tail.at });
        file.write_all(&[SpillChunk { len: data.len() as u32, ..before }])?;
        file.write(data)?;
        self.tail[p] = Some(at);
        *bytes += (SpillChunk::LEN + data.len()) as u64;
        Ok(())
    }
    pub fn stage_flush(&mut self, p: usize, open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        if self.per_part || self.stage[p].is_empty() {
            return Ok(());
        }
        let mut buf = core::mem::take(&mut self.stage[p]);
        let res = self.write_chunk(p, &buf, open_files, bytes);
        buf.clear();
        self.stage[p] = buf;
        res
    }
    pub fn put_part(&mut self, p: usize, rec: &[u8], open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        self.records[p] += 1;
        if self.per_part {
            file_at(&mut self.files[p], open_files)?.write(rec)?;
            *bytes += rec.len() as u64;
            return Ok(());
        }
        if rec.len() > self.stage_cap {
            self.stage_flush(p, open_files, bytes)?;
            return self.write_chunk(p, rec, open_files, bytes);
        }
        if self.stage[p].len() + rec.len() > self.stage_cap {
            self.stage_flush(p, open_files, bytes)?;
        }
        if self.stage[p].capacity() < self.stage_cap {
            let need = self.stage_cap - self.stage[p].len();
            self.stage[p].reserve_exact(need);
        }
        self.stage[p].extend_from_slice(rec);
        Ok(())
    }
    pub fn put(&mut self, hash: u64, rec: &[u8], open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        let p = part_of(hash, self.depth, self.nparts);
        self.put_part(p, rec, open_files, bytes)
    }
    pub fn flush(&mut self, open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        for p in 0..self.nparts as usize {
            self.stage_flush(p, open_files, bytes)?;
            if !self.per_part {
                self.stage[p] = Vec::new();
            }
        }
        Ok(())
    }
    pub fn seal(&mut self, open_files: &mut u32, bytes: &mut u64) -> Result<(), SiftError> {
        self.flush(open_files, bytes)?;
        self.sealed = true;
        Ok(())
    }
    pub fn close_files(&mut self, open_files: &mut u32) {
        let closed = self.files.drain(..).chain([self.file.take()]).flatten().count();
        *open_files = open_files.saturating_sub(closed as u32);
        self.stage.clear();
    }
}
#[derive(Debug)]
pub struct SortRun {
    pub sort: *mut sift_abi::PgNode,
    pub shape: *const CSiftRadixShape,
    pub dist: bool,
    pub pending: bool,
}
#[derive(Debug)]
pub struct RsGroupSpill {
    pub shape: *const CSiftRadixShape,
    pub cxt: *mut HostMemCtx,
    pub owned_slot: *mut OwnedSlot,
    pub top: Box<SpillSet>,
    pub open: [Option<Box<SpillSet>>; SIFT_SPILL_MAX_DEPTH + 1],
    pub run: Option<Box<SortRun>>,
    pub rec: CSiftRecBuf,
    pub bytes: u64,
    pub puts: u32,
    pub open_files: u32,
}
impl RsGroupSpill {
    pub fn new(shape: *const CSiftRadixShape, cxt: *mut HostMemCtx, buffer_budget: u64) -> Box<Self> {
        let nparts = spill_partitions(buffer_budget);
        let stage_cap = spill_stage_cap(buffer_budget, nparts);
        Box::new(Self {
            shape,
            cxt,
            owned_slot: ptr::null_mut(),
            top: Box::new(SpillSet::new(0, nparts, stage_cap)),
            open: [const { None }; SIFT_SPILL_MAX_DEPTH + 1],
            run: None,
            rec: CSiftRecBuf { p: ptr::null_mut(), cap: 0 },
            bytes: 0,
            puts: 0,
            open_files: 0,
        })
    }
    pub fn set_owned(&mut self, slot: *mut OwnedSlot) {
        self.owned_slot = slot;
    }
    pub fn cxt(&self) -> *mut HostMemCtx {
        self.cxt
    }
    pub fn owned(&self) -> *mut OwnedSlot {
        self.owned_slot
    }
    pub fn shape_ref(&self) -> &CSiftRadixShape {
        // SAFETY: `self.shape` stays valid for the lifetime of `RsGroupSpill`.
        unsafe { &*self.shape }
    }
    pub fn set_at(&self, depth: usize) -> Result<&SpillSet, SiftError> {
        if depth == 0 {
            Ok(&self.top)
        } else {
            self.open[depth].as_deref().ok_or_else(|| SiftError::invariant("spilled partition depth missing"))
        }
    }
    pub fn set_at_mut(&mut self, depth: usize) -> Result<&mut SpillSet, SiftError> {
        if depth == 0 {
            Ok(&mut self.top)
        } else {
            self.open[depth].as_deref_mut().ok_or_else(|| SiftError::invariant("spilled partition depth missing"))
        }
    }
    pub fn close(&mut self) {
        if let Some(run) = self.run.take()
            && !run.sort.is_null()
        {
            // SAFETY: `run.sort` was created by `bsort_begin_raw` and is owned by `self.run`.
            unsafe { sift_r3_bsort_end(run.sort.cast()) };
        }
        for sub in &mut self.open {
            if let Some(ss) = sub.as_mut() {
                ss.close_files(&mut self.open_files);
            }
            *sub = None;
        }
        self.top.close_files(&mut self.open_files);
    }
    fn flush_ht_into_spill(&mut self, ht: &CSiftSaltedHT, fixed_part: i32) -> Result<(), SiftError> {
        let mut cb_err = None;
        let shape = self.shape;
        let mut pa = PutArg {
            ss: &mut *self.top,
            open_files: &mut self.open_files,
            bytes: &mut self.bytes,
            fixed_part,
            err: &raw mut cb_err,
        };
        // SAFETY: `shape` stays valid for the lifetime of `self`.
        sift_r3_rec_flush_ht(ht, unsafe { &*shape }, &mut self.rec, put_cb, &mut pa)?;
        if let Some(e) = cb_err {
            return Err(e);
        }
        Ok(())
    }
    pub fn put_ht(&mut self, ht: &CSiftSaltedHT) -> Result<(), SiftError> {
        self.flush_ht_into_spill(ht, -1)?;
        self.puts += 1;
        Ok(())
    }
    pub fn put_bucket_ht(&mut self, bucket: u32, ht: &CSiftSaltedHT) -> Result<(), SiftError> {
        let part = (bucket & (self.top.nparts - 1)) as usize;
        self.flush_ht_into_spill(ht, part as i32)?;
        self.top.stage_flush(part, &mut self.open_files, &mut self.bytes)?;
        if !self.top.per_part {
            self.top.stage[part] = Vec::new();
        }
        self.puts += 1;
        Ok(())
    }
    pub fn flush(&mut self) -> Result<(), SiftError> {
        self.top.flush(&mut self.open_files, &mut self.bytes)
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct PutArg {
    pub ss: *mut SpillSet,
    pub open_files: *mut u32,
    pub bytes: *mut u64,
    pub fixed_part: i32,
    pub err: *mut Option<SiftError>,
}
pub unsafe extern "C" fn put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    // SAFETY: `arg` points to a stack `PutArg` and `rec` holds `len` bytes during `rec_flush_ht`.
    unsafe {
        let a = &mut *arg.cast::<PutArg>();
        if (*a.err).is_some() {
            return;
        }
        let slice = sift_pg_base::guard::opt_slice(rec, len as usize);
        let (ss, open_files, bytes) = (&mut *a.ss, &mut *a.open_files, &mut *a.bytes);
        let res = if a.fixed_part >= 0 {
            ss.put_part(a.fixed_part as usize, slice, open_files, bytes)
        } else {
            ss.put(hash, slice, open_files, bytes)
        };
        if let Err(e) = res {
            *a.err = Some(e);
        }
    }
}
pub fn sift_gspill_buffer_bytes(budget: u64) -> u64 {
    let nparts = spill_partitions(budget);
    if nparts <= 32 {
        u64::from(nparts) * SPILL_FILE_BYTES
    } else {
        u64::from(nparts) * u64::from(spill_stage_cap(budget, nparts)) + SPILL_FILE_BYTES
    }
}
pub unsafe fn gspill_drop_mem_inner(p: *mut RsGroupSpill) {
    // SAFETY: `p` was created via `Box::into_raw` in `sift_gspill_new`.
    unsafe { sift_pg_base::guard::drop_raw_box(p) };
}
pub unsafe extern "C" fn sift_gspill_nparts(sp: *const sift_abi::handles::SiftGroupSpill) -> u32 {
    // SAFETY: caller passes a live `SiftGroupSpill` pointer.
    unsafe { (*sp.cast::<RsGroupSpill>()).top.nparts }
}
pub fn rec_hash(rec: &[u8]) -> u64 {
    spill_rec_hash(rec)
}
pub fn rec_len(rec: &[u8]) -> u32 {
    spill_rec_len(rec)
}
pub unsafe fn sift_gspill_bytes(sp: *const sift_abi::handles::SiftGroupSpill) -> u64 {
    // SAFETY: caller passes a live `SiftGroupSpill` pointer.
    unsafe { (*sp.cast::<RsGroupSpill>()).bytes }
}
pub unsafe fn sift_gspill_puts(sp: *const sift_abi::handles::SiftGroupSpill) -> u32 {
    // SAFETY: caller passes a live `SiftGroupSpill` pointer.
    unsafe { (*sp.cast::<RsGroupSpill>()).puts }
}
