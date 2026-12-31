use crate::c::sift_host_free;
use crate::guard::opt_slice;
use crate::hooks::{sift_ht_destroy, sift_rec_order_key};
use crate::plan::node::OwnedSlot;
use crate::plan::spill::set::{
    PutArg, RsGroupSpill, SIFT_HT_MIN_SLOTS, SIFT_SPILL_MAX_DEPTH, SiftRecPutFn, SortRun, SpillChunk, SpillSet, put_cb,
    rec_hash, rec_len, sift_r3_bsort_begin_raw, sift_r3_bsort_end, sift_r3_bsort_finish, sift_r3_bsort_next_raw,
    sift_r3_bsort_put_raw, sift_r3_rec_distinct_count, sift_r3_rec_flush_ht, sift_r3_rec_merge,
    sift_r3_rec_merge_state, sift_r3_rec_table_init, sift_r3_shape_held, sift_r3_shape_part_begin,
    sift_r3_spill_phase_visit,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::bytes::Record;
use sift_host::SiftError;
use sift_ht::spill_plan::{
    SPILL_FILE_BYTES, SpillHtPeakBytesArgs, SpillOrderKeyCmpArgs, spill_ht_peak_bytes, spill_order_key_cmp,
    spill_split_partitions,
};
use sift_pg_agg_abi::vector::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT, SIFT_HT_NO_EXT,
};
use sift_pg_base::pg::{SpillFile, SpillPos, check_interrupts};
#[derive(Copy, Clone, Debug, Default)]
pub struct SpillPartitionFrame {
    pub next: u32,
}
#[derive(Debug)]
pub struct RsGroupSpillIter {
    pub sp: *mut RsGroupSpill,
    pub owned_slot: *mut OwnedSlot,
    pub budget: u64,
    pub consume: bool,
    pub rec_c: CSiftRecBuf,
    pub rec: Vec<u8>,
    pub chunk: Vec<u8>,
    pub stack: [SpillPartitionFrame; SIFT_SPILL_MAX_DEPTH + 1],
    pub top: i32,
    pub ht: CSiftSaltedHT,
    pub live: bool,
}
#[repr(C)]
struct SortPutArg {
    sort: *mut sift_abi::PgNode,
    err: *mut Option<SiftError>,
}
unsafe extern "C" fn sort_put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    // SAFETY: `arg` points to stack `SortPutArg` and `rec` holds `len` bytes during `rec_flush_ht`.
    unsafe {
        let a = &mut *arg.cast::<SortPutArg>();
        if (*a.err).is_none()
            && let Err(e) = sift_r3_bsort_put_raw(a.sort, hash, opt_slice(rec, len as usize))
        {
            *a.err = Some(e);
        }
    }
}
unsafe extern "C" fn sort_run_cmp(
    a: *const u8,
    _alen: u32,
    ak0: u64,
    b: *const u8,
    _blen: u32,
    bk0: u64,
    arg: *mut c_void,
) -> i32 {
    // SAFETY: `arg` points to live `SortRun` and `a`/`b` are valid serialized spill records.
    unsafe {
        if ak0 != bk0 {
            return if ak0 < bk0 { -1 } else { 1 };
        }
        let run = &*arg.cast::<SortRun>();
        if !run.dist {
            return 0;
        }
        let (ka, kb, a_key, b_key, a_val, b_val) = {
            let ka = sift_rec_order_key(&*run.shape, a);
            let kb = sift_rec_order_key(&*run.shape, b);
            (
                ka,
                kb,
                opt_slice(ka.key, ka.klen as usize),
                opt_slice(kb.key, kb.klen as usize),
                opt_slice(ka.value, ka.vlen as usize),
                opt_slice(kb.value, kb.vlen as usize),
            )
        };
        spill_order_key_cmp(SpillOrderKeyCmpArgs {
            a_nulls: ka.nulls,
            a_key,
            a_kind: ka.kind,
            a_val,
            b_nulls: kb.nulls,
            b_key,
            b_kind: kb.kind,
            b_val,
        })
    }
}
type IndexPage = [SpillChunk; 64];
fn write_index_page(index: &mut Option<SpillFile>, page: &IndexPage) -> Result<(), SiftError> {
    let file = match index {
        Some(file) => file,
        none => none.insert(SpillFile::for_query()?),
    };
    file.write_all(page)?;
    sift_r3_spill_phase_visit(false);
    Ok(())
}
fn read_index_page(index: Option<&SpillFile>, number: u64, page: &mut IndexPage) -> Result<(), SiftError> {
    let file = index.ok_or_else(|| SiftError::invariant("the index of a spilled partition has no file"))?;
    file.seek(SpillPos::after(number * IndexPage::LEN as u64))?;
    file.read_all(page)?;
    sift_r3_spill_phase_visit(true);
    Ok(())
}
impl RsGroupSpillIter {
    pub(crate) fn spill(&self) -> &RsGroupSpill {
        // SAFETY: `self.sp` stays valid for the lifetime of `RsGroupSpillIter`.
        unsafe { &*self.sp }
    }
    pub(crate) fn spill_mut(&mut self) -> &mut RsGroupSpill {
        // SAFETY: `self.sp` stays valid and exclusively accessed through `&mut self`.
        unsafe { &mut *self.sp }
    }
    fn sort_handle(&self) -> *mut sift_abi::PgNode {
        self.spill().run.as_ref().map_or(ptr::null_mut(), |run| run.sort)
    }
    fn set_pending(&mut self, pending: bool) {
        if let Some(run) = self.spill_mut().run.as_mut() {
            run.pending = pending;
        }
    }
    fn over_budget(&self, m: &CSiftRecMerge) -> Result<bool, SiftError> {
        let held = sift_r3_shape_held(self.spill().shape_ref())?;
        let ht_bytes = ht_peak_bytes(&self.ht) + m.dist_bytes + held;
        let lim = self.budget.saturating_sub(self.open_bytes());
        Ok(ht_bytes > lim.max(128 * 1024))
    }
    fn table_init(&mut self) -> Result<(), SiftError> {
        self.values_release()?;
        let shape = self.spill().shape;
        // SAFETY: `shape` stays valid for the lifetime of `self.sp`.
        sift_r3_rec_table_init(&mut self.ht, SIFT_HT_MIN_SLOTS, unsafe { &*shape })
    }
    fn table_drop(&mut self) -> Result<(), SiftError> {
        // SAFETY: `self.ht` is an initialized `CSiftSaltedHT`.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.values_release()
    }
    fn split_table(&mut self, depth: u32, nparts: u32, records: u64, bytes: &mut u64) -> Result<usize, SiftError> {
        let child_depth = (depth + 1) as usize;
        let mut sub = Box::new(SpillSet::new(depth + 1, nparts, 0));
        sub.parent_records = records;
        let sub_ptr: *mut SpillSet = &mut *sub;
        let sp = self.spill_mut();
        sp.open[child_depth] = Some(sub);
        let shape = sp.shape;
        let open_files = &raw mut sp.open_files;
        let mut cb_err = None;
        let mut pa = PutArg { ss: sub_ptr, open_files, bytes, fixed_part: -1, err: &raw mut cb_err };
        // SAFETY: `shape` stays valid for the lifetime of `self.sp`.
        self.flush_and_drop(unsafe { &*shape }, put_cb, &mut pa, &mut cb_err)?;
        Ok(child_depth)
    }
    fn flush_and_drop<T>(
        &mut self,
        shape: &CSiftRadixShape,
        cb: SiftRecPutFn,
        arg: &mut T,
        cb_err: &mut Option<SiftError>,
    ) -> Result<(), SiftError> {
        sift_r3_rec_flush_ht(&self.ht, shape, &mut self.rec_c, cb, arg)?;
        if let Some(e) = cb_err.take() {
            return Err(e);
        }
        self.table_drop()
    }
    fn sort_begin(&mut self) -> Result<(), SiftError> {
        let sort_budget = self.budget.saturating_sub(self.open_bytes()).max(32 * 1024);
        let (cxt, shape, dist) = {
            let sp = self.spill();
            (sp.cxt, sp.shape, sp.shape_ref().ext_dist_off != SIFT_HT_NO_EXT)
        };
        let mut run = Box::new(SortRun { sort: ptr::null_mut(), shape, dist, pending: false });
        let run_ptr: *mut SortRun = &mut *run;
        // SAFETY: `cxt` is the live spill memory context and `run` lives in `sp.run` while sorting.
        let bs = unsafe { sift_r3_bsort_begin_raw(cxt, sort_budget, sort_run_cmp, run_ptr.cast()) }?;
        run.sort = bs;
        self.spill_mut().run = Some(run);
        let mut cb_err = None;
        let mut spa = SortPutArg { sort: bs, err: &raw mut cb_err };
        // SAFETY: `shape` stays valid for the lifetime of `self.sp`.
        self.flush_and_drop(unsafe { &*shape }, sort_put_cb, &mut spa, &mut cb_err)
    }
    pub fn sort_end(&mut self) {
        if let Some(run) = self.spill_mut().run.take()
            && !run.sort.is_null()
        {
            // SAFETY: `run.sort` was created by `bsort_begin_raw`.
            unsafe { sift_r3_bsort_end(run.sort.cast()) };
        }
    }
    fn sort_read(&mut self) -> Result<bool, SiftError> {
        let sort = self.sort_handle();
        // SAFETY: `sort` is a live bsort handle owned by `self.sp.run`.
        let Some((rec_ptr, len)) = (unsafe { sift_r3_bsort_next_raw(sort) })? else {
            return Ok(false);
        };
        self.rec.clear();
        // SAFETY: `rec_ptr` points to `len` valid bytes from `bsort_next_raw`.
        self.rec.extend_from_slice(unsafe { opt_slice(rec_ptr, len as usize) });
        Ok(true)
    }
    fn init_sort_merge(&mut self) -> Result<(*const CSiftRadixShape, CSiftRecMerge), SiftError> {
        self.table_init()?;
        let shape = self.spill().shape;
        Ok((shape, CSiftRecMerge { shape, ht: &mut self.ht, dist_bytes: 0, ext_copy: ptr::null_mut() }))
    }
    pub fn sort_load_distinct(&mut self) -> Result<bool, SiftError> {
        let (shape, mut m) = self.init_sort_merge()?;
        let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
        let (mut key, mut value) = (Vec::<u8>::new(), Vec::<u8>::new());
        let (mut hash, mut nulls, mut count, mut kind) = (0u64, 0u64, 0u64, 0u32);
        let res: Result<(), SiftError> = (|| {
            loop {
                let pending = self.spill().run.as_ref().is_some_and(|r| r.pending);
                if !pending && !self.sort_read()? {
                    break;
                }
                check_interrupts()?;
                let next = rec_hash(&self.rec);
                // SAFETY: `shape` and `self.rec` are valid; `k.key`/`k.value` borrow from `self.rec`.
                let (k, k_bytes) = unsafe {
                    let k = sift_rec_order_key(&*shape, self.rec.as_ptr());
                    let kb = if k.klen > 0 { opt_slice(k.key, k.klen as usize) } else { &[] };
                    (k, kb)
                };
                if !slot.is_null() && (next != hash || k.nulls != nulls || key.as_slice() != k_bytes) {
                    self.set_pending(true);
                    break;
                }
                self.set_pending(false);
                if slot.is_null() {
                    hash = next;
                    nulls = k.nulls;
                    key.clear();
                    key.extend_from_slice(k_bytes);
                }
                if k.value.is_null() {
                    slot = sift_r3_rec_merge_state(&mut m, &self.rec)?;
                } else {
                    // SAFETY: `k.value` holds `k.vlen` bytes inside `self.rec`.
                    let v_bytes = if k.vlen > 0 { unsafe { opt_slice(k.value, k.vlen as usize) } } else { &[] };
                    if kind != k.kind || value.as_slice() != v_bytes {
                        count += 1;
                        kind = k.kind;
                        value.clear();
                        value.extend_from_slice(v_bytes);
                    }
                }
            }
            Ok(())
        })();
        if !m.ext_copy.is_null() {
            // SAFETY: `m.ext_copy` was allocated by `rec_merge_state`.
            unsafe { sift_host_free(m.ext_copy) };
        }
        res?;
        if let Some(slot_ref) = unsafe { slot.as_mut() } {
            if count > 0 {
                sift_r3_rec_distinct_count(&mut m, slot_ref, count)?;
            }
            return Ok(true);
        }
        // SAFETY: `self.ht` was initialized by `init_sort_merge`.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.sort_end();
        Ok(false)
    }
    pub fn sort_load(&mut self) -> Result<bool, SiftError> {
        let (_shape, mut m) = self.init_sort_merge()?;
        let (mut hash, mut n, mut yielded) = (0u64, 0u32, false);
        let res: Result<(), SiftError> = (|| {
            loop {
                let pending = self.spill().run.as_ref().is_some_and(|r| r.pending);
                if !pending && !self.sort_read()? {
                    break;
                }
                let next = rec_hash(&self.rec);
                if n > 0 && next != hash && self.over_budget(&m)? {
                    self.set_pending(true);
                    yielded = true;
                    break;
                }
                self.set_pending(false);
                hash = next;
                sift_r3_rec_merge(&mut m, &self.rec)?;
                n += 1;
                if n.is_multiple_of(64) {
                    check_interrupts()?;
                }
            }
            Ok(())
        })();
        if !m.ext_copy.is_null() {
            // SAFETY: `m.ext_copy` was allocated by `rec_merge`.
            unsafe { sift_host_free(m.ext_copy) };
        }
        res?;
        if yielded || n > 0 {
            return Ok(true);
        }
        // SAFETY: `self.ht` was initialized by `init_sort_merge`.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.sort_end();
        Ok(false)
    }
    fn spill_table(
        &mut self,
        depth: u32,
        records: u64,
        skew: bool,
        sub_depth: &mut Option<usize>,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        let open = self.open_bytes();
        let nparts = self.split_partitions(depth, open);
        if (depth as usize) < SIFT_SPILL_MAX_DEPTH
            && !skew
            && (depth == 0 || open + u64::from(nparts) * SPILL_FILE_BYTES <= self.budget.max(256 * 1024))
        {
            *sub_depth = Some(self.split_table(depth, nparts, records, bytes)?);
            Ok(())
        } else {
            self.sort_begin()
        }
    }
    fn fold_rec(
        &mut self,
        m: &mut CSiftRecMerge,
        depth: u32,
        records: u64,
        skew: bool,
        sub_depth: &mut Option<usize>,
        bytes: &mut u64,
        n: &mut u32,
        rec_bytes: &mut u64,
        rec: &[u8],
    ) -> Result<(), SiftError> {
        *n += 1;
        if n.is_multiple_of(64) {
            check_interrupts()?;
        }
        let run_sort = self.sort_handle();
        if !run_sort.is_null() {
            let h = rec_hash(rec);
            // SAFETY: `run_sort` is a live bsort handle owned by `self.sp.run`.
            return unsafe { sift_r3_bsort_put_raw(run_sort, h, rec) };
        }
        if let Some(sd) = *sub_depth {
            let h = rec_hash(rec);
            let sp = self.spill_mut();
            let sub = sp.open[sd].as_deref_mut().ok_or_else(|| SiftError::invariant("spill child missing"))?;
            return sub.put(h, rec, &mut sp.open_files, bytes);
        }
        sift_r3_rec_merge(m, rec)?;
        *rec_bytes += rec.len() as u64;
        if (n.is_multiple_of(64) || *rec_bytes >= 16 * 1024) && {
            *rec_bytes = 0;
            self.over_budget(m)?
        } {
            return self.spill_table(depth, records, skew, sub_depth, bytes);
        }
        Ok(())
    }
    pub fn iter_load(&mut self, set_depth: usize, part: usize) -> Result<bool, SiftError> {
        let (depth, records, parent_records, per_part, tail_pos) = {
            let set = self.spill().set_at(set_depth)?;
            (u32::from(set.depth), set.records[part], set.parent_records, set.per_part, set.tail[part])
        };
        let no_file = || SiftError::invariant("a spilled partition has no file");
        let shape = self.spill().shape;
        let skew = depth > 0
            && self.spill().shape_ref().ext_dist_off != SIFT_HT_NO_EXT
            && records >= parent_records - parent_records / 4;
        self.table_init()?;
        let mut m = CSiftRecMerge { shape, ht: &mut self.ht, dist_bytes: 0, ext_copy: ptr::null_mut() };
        let mut sub_depth: Option<usize> = None;
        let (mut bytes, mut rec_bytes, mut n) = (0u64, 0u64, 0u32);
        let res: Result<(), SiftError> = (|| {
            if per_part {
                let file_ptr: *const SpillFile =
                    self.spill().set_at(set_depth)?.files[part].as_ref().ok_or_else(no_file)?;
                // SAFETY: `set_at(set_depth)` is never mutated during `iter_load` (splits only touch `set_depth + 1`).
                let file = unsafe { &*file_ptr };
                file.rewind()?;
                let mut head = [0u8; 4];
                while file.read_unless_end(&mut head)? {
                    self.rec.resize(u32::from_ne_bytes(head) as usize, 0);
                    self.rec[..4].copy_from_slice(&head);
                    file.read(&mut self.rec[4..])?;
                    let rec_buf = core::mem::take(&mut self.rec);
                    let fold = self.fold_rec(
                        &mut m,
                        depth,
                        records,
                        skew,
                        &mut sub_depth,
                        &mut bytes,
                        &mut n,
                        &mut rec_bytes,
                        &rec_buf,
                    );
                    self.rec = rec_buf;
                    fold?;
                }
            } else {
                let file_ptr: *const SpillFile = self.spill().set_at(set_depth)?.file.as_ref().ok_or_else(no_file)?;
                // SAFETY: `set_at(set_depth)` is never mutated during `iter_load` (splits only touch `set_depth + 1`).
                let file = unsafe { &*file_ptr };
                let mut index = None;
                let mut next = tail_pos;
                let mut page = [SpillChunk::NONE; 64];
                let (mut pages, mut used) = (0u64, 0usize);
                while let Some(at) = next {
                    if used == page.len() {
                        check_interrupts()?;
                        write_index_page(&mut index, &page)?;
                        pages += 1;
                        used = 0;
                    }
                    file.seek(at)?;
                    let before: SpillChunk = file.read_one()?;
                    page[used] = SpillChunk { part: at.part, len: before.len, at: at.at };
                    used += 1;
                    next = (before.part >= 0).then_some(SpillPos { part: before.part, at: before.at });
                }
                loop {
                    while used > 0 {
                        used -= 1;
                        let chunk = page[used];
                        file.seek(SpillPos { part: chunk.part, at: chunk.at + SpillChunk::LEN as i64 })?;
                        self.chunk.resize(chunk.len as usize, 0);
                        file.read(&mut self.chunk)?;
                        let chunk_buf = core::mem::take(&mut self.chunk);
                        let mut rest = chunk_buf.as_slice();
                        let mut fold_err = Ok(());
                        while !rest.is_empty() {
                            let rlen = rec_len(&rest[..4]) as usize;
                            let (rec, tail) = rest.split_at(rlen);
                            rest = tail;
                            if let Err(e) = self.fold_rec(
                                &mut m,
                                depth,
                                records,
                                skew,
                                &mut sub_depth,
                                &mut bytes,
                                &mut n,
                                &mut rec_bytes,
                                rec,
                            ) {
                                fold_err = Err(e);
                                break;
                            }
                        }
                        self.chunk = chunk_buf;
                        fold_err?;
                    }
                    if pages == 0 {
                        break;
                    }
                    pages -= 1;
                    read_index_page(index.as_ref(), pages, &mut page)?;
                    used = page.len();
                }
            }
            if sub_depth.is_none() && self.spill().run.is_none() && self.over_budget(&m)? {
                self.spill_table(depth, records, skew, &mut sub_depth, &mut bytes)?;
            }
            Ok(())
        })();
        if !m.ext_copy.is_null() {
            // SAFETY: `m.ext_copy` was allocated by `rec_merge`.
            unsafe { sift_host_free(m.ext_copy) };
        }
        res?;
        let run_sort = self.sort_handle();
        if sub_depth.is_none() && run_sort.is_null() {
            return Ok(true);
        }
        if !run_sort.is_null() {
            // SAFETY: `run_sort` is a live bsort handle owned by `self.sp.run`.
            unsafe { sift_r3_bsort_finish(run_sort) }?;
        } else if let Some(sd) = sub_depth {
            let sp = self.spill_mut();
            let sub = sp.open[sd].as_deref_mut().ok_or_else(|| SiftError::invariant("spill child missing"))?;
            sub.seal(&mut sp.open_files, &mut bytes)?;
            self.top += 1;
            self.stack[self.top as usize] = SpillPartitionFrame { next: 0 };
        }
        Ok(false)
    }
    fn open_bytes(&self) -> u64 {
        u64::from(self.spill().open_files) * SPILL_FILE_BYTES
    }
    fn split_partitions(&self, depth: u32, open: u64) -> u32 {
        spill_split_partitions(depth, self.budget, open)
    }
    fn values_release(&self) -> Result<(), SiftError> {
        sift_r3_shape_part_begin(self.spill().shape_ref())
    }
}
fn ht_peak_bytes(ht: &CSiftSaltedHT) -> u64 {
    spill_ht_peak_bytes(SpillHtPeakBytesArgs {
        slot_size: size_of::<CSiftAggSlot64>() as u64,
        capacity: ht.capacity(),
        count: ht.count(),
        grow_at: ht.grow_at(),
        ext_cap: ht.ext_cap(),
        ext_stride: ht.ext_stride(),
        arena_cap: ht.arena_cap(),
        inline_ext: ht.inline_ext(),
    })
}
