use crate::abi::consts::SEEK_SET;
use crate::c::{sift_host_buffile_close, sift_host_free};
use crate::guard::opt_slice;
use crate::hooks::{sift_ht_destroy, sift_rec_order_key};
use crate::plan::spill::set::{
    BLCKSZ, PutArg, RsGroupSpill, SIFT_HT_MIN_SLOTS, SIFT_SPILL_MAX_DEPTH, SiftRecPutFn, SortRun,
    SpillChunk, SpillSet, bf_create_temp, bf_write, put_cb, rec_hash, rec_len,
    sift_r3_bsort_begin_raw, sift_r3_bsort_end, sift_r3_bsort_finish, sift_r3_bsort_next_raw,
    sift_r3_bsort_put_raw, sift_r3_buffile_read_maybe_eof, sift_r3_buffile_seek_block,
    sift_r3_rec_distinct_count, sift_r3_rec_flush_ht, sift_r3_rec_merge, sift_r3_rec_merge_state,
    sift_r3_rec_table_init, sift_r3_shape_held, sift_r3_shape_part_begin,
    sift_r3_spill_phase_visit,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::HostBufFile;
use sift_abi::pg::SEEK_CUR;
use sift_host::SiftError;
use sift_ht::spill_plan::{
    SPILL_FILE_BYTES, SpillHtPeakBytesArgs, SpillOrderKeyCmpArgs, spill_ht_peak_bytes,
    spill_order_key_cmp, spill_split_partitions,
};
use sift_pg_agg_abi::vector::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT, SIFT_HT_NO_EXT,
};
use sift_pg_base::pg::{check_interrupts, pg_try_call, server};
#[inline]
fn bf_seek(f: *mut HostBufFile, fileno: i32, offset: i64, whence: c_int) -> Result<(), SiftError> {
    let rc = unsafe { pg_try_call(|| server::BufFileSeek(f, fileno, offset, whence)) }?;
    if rc != 0 {
        return Err(SiftError::invariant("BufFileSeek failed"));
    }
    Ok(())
}
#[inline]
fn bf_read_exact(f: *mut HostBufFile, dst: *mut u8, len: usize) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| server::BufFileReadExact(f, dst, len)) }
}
#[derive(Copy, Clone, Debug)]
pub struct SpillPartitionFrame {
    pub set: *mut SpillSet,
    pub next: u32,
}
#[derive(Debug)]
pub struct RsGroupSpillIter {
    pub sp: *mut RsGroupSpill,
    pub owned_slot: *mut sift_abi::PgNode,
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
    sort: *mut c_void,
    err: *mut Option<SiftError>,
}
unsafe extern "C" fn sort_put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    unsafe {
        let a = &mut *arg.cast::<SortPutArg>();
        if (*a.err).is_none()
            && let Err(e) = sift_r3_bsort_put_raw(a.sort.cast(), hash, rec, len)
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
fn write_index_page(index: &mut *mut HostBufFile, page: &[SpillChunk]) -> Result<(), SiftError> {
    if index.is_null() {
        *index = bf_create_temp()?;
    }
    bf_write(*index, page.as_ptr().cast::<u8>(), size_of_val(page))?;
    sift_r3_spill_phase_visit(false);
    Ok(())
}
fn read_index_page(
    index: *mut HostBufFile,
    pages: i64,
    pages_per_block: i64,
    page: &mut [SpillChunk],
) -> Result<(), SiftError> {
    unsafe { sift_r3_buffile_seek_block(index, pages / pages_per_block) }?;
    let page_off = (pages % pages_per_block) * size_of_val(page) as i64;
    bf_seek(index, 0, page_off, SEEK_CUR)?;
    bf_read_exact(index, page.as_mut_ptr().cast::<u8>(), size_of_val(page))?;
    sift_r3_spill_phase_visit(true);
    Ok(())
}
fn ht_peak_bytes(ht: &CSiftSaltedHT) -> u64 {
    spill_ht_peak_bytes(SpillHtPeakBytesArgs {
        slot_size: size_of::<CSiftAggSlot64>() as u64,
        capacity: ht.capacity,
        count: ht.count,
        grow_at: ht.grow_at,
        ext_cap: ht.ext_cap,
        ext_stride: ht.ext_stride,
        arena_cap: ht.arena_cap,
        inline_ext: ht.inline_ext,
    })
}
impl RsGroupSpillIter {
    #[inline]
    fn open_bytes(&self) -> u64 {
        u64::from(unsafe { (*self.sp).open_files }) * SPILL_FILE_BYTES
    }
    fn split_partitions(&self, depth: u32, open: u64) -> u32 {
        spill_split_partitions(depth, self.budget, open)
    }
    fn over_budget(&self, m: &CSiftRecMerge) -> Result<bool, SiftError> {
        let held = unsafe { sift_r3_shape_held(m.shape) }?;
        let ht_bytes = ht_peak_bytes(unsafe { &*m.ht }) + m.dist_bytes + held;
        let lim = self.budget.saturating_sub(self.open_bytes());
        Ok(ht_bytes > lim.max(128 * 1024))
    }
    fn values_release(&self) -> Result<(), SiftError> {
        unsafe { sift_r3_shape_part_begin((*self.sp).shape) }
    }
    fn table_init(&mut self) -> Result<(), SiftError> {
        self.values_release()?;
        unsafe { sift_r3_rec_table_init(&mut self.ht, SIFT_HT_MIN_SLOTS, (*self.sp).shape) }
    }
    fn table_drop(&mut self) -> Result<(), SiftError> {
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.values_release()
    }
    fn split_table(
        &mut self,
        depth: u32,
        nparts: u32,
        records: u64,
        bytes: &mut u64,
    ) -> Result<*mut SpillSet, SiftError> {
        let mut sub = Box::new(SpillSet::new(depth + 1, nparts, 0));
        sub.parent_records = records;
        let sub_ptr: *mut SpillSet = &mut *sub;
        let sp = unsafe { &mut *self.sp };
        sp.open[(depth + 1) as usize] = Some(sub);
        let mut cb_err = None;
        let mut pa = PutArg {
            ss: sub_ptr,
            open_files: &mut sp.open_files,
            bytes,
            fixed_part: -1,
            err: &raw mut cb_err,
        };
        self.flush_and_drop(sp.shape, put_cb, (&raw mut pa).cast(), &mut cb_err)?;
        Ok(sub_ptr)
    }
    fn flush_and_drop(
        &mut self,
        shape: *const CSiftRadixShape,
        cb: SiftRecPutFn,
        arg: *mut sift_abi::PgNode,
        cb_err: &mut Option<SiftError>,
    ) -> Result<(), SiftError> {
        unsafe { sift_r3_rec_flush_ht(&self.ht, shape, &mut self.rec_c, cb, arg) }?;
        if let Some(e) = cb_err.take() {
            return Err(e);
        }
        self.table_drop()
    }
    fn sort_begin(&mut self) -> Result<(), SiftError> {
        unsafe {
            let sort_budget = self.budget.saturating_sub(self.open_bytes()).max(32 * 1024);
            let sp = &mut *self.sp;
            let dist = (*sp.shape).ext_dist_off != SIFT_HT_NO_EXT;
            let mut run = Box::new(SortRun {
                sort: ptr::null_mut(),
                shape: sp.shape,
                dist,
                pending: false,
            });
            let run_ptr: *mut SortRun = &mut *run;
            let bs = sift_r3_bsort_begin_raw(sp.cxt, sort_budget, sort_run_cmp, run_ptr.cast())?;
            run.sort = bs;
            sp.run = Some(run);
            let mut cb_err = None;
            let mut spa = SortPutArg {
                sort: bs.cast(),
                err: &raw mut cb_err,
            };
            self.flush_and_drop(sp.shape, sort_put_cb, (&raw mut spa).cast(), &mut cb_err)
        }
    }
    pub fn sort_end(&mut self) {
        let sp = unsafe { &mut *self.sp };
        if let Some(run) = sp.run.take()
            && !run.sort.is_null()
        {
            unsafe { sift_r3_bsort_end(run.sort.cast()) };
        }
    }
    fn sort_read(&mut self) -> Result<bool, SiftError> {
        let sort = unsafe { (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort) };
        let Some((rec_ptr, len)) = (unsafe { sift_r3_bsort_next_raw(sort) })? else {
            return Ok(false);
        };
        self.rec.clear();
        self.rec
            .extend_from_slice(unsafe { slice::from_raw_parts(rec_ptr, len as usize) });
        Ok(true)
    }
    fn init_sort_merge(&mut self) -> Result<(*const CSiftRadixShape, CSiftRecMerge), SiftError> {
        self.table_init()?;
        let shape = unsafe { (*self.sp).shape };
        Ok((
            shape,
            CSiftRecMerge {
                shape,
                ht: &mut self.ht,
                dist_bytes: 0,
                ext_copy: ptr::null_mut(),
            },
        ))
    }
    pub fn sort_load_distinct(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let (shape, mut m) = self.init_sort_merge()?;
            let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
            let (mut key, mut value) = (Vec::<u8>::new(), Vec::<u8>::new());
            let (mut hash, mut nulls, mut count, mut kind) = (0u64, 0u64, 0u64, 0u32);
            let res: Result<(), SiftError> = (|| {
                loop {
                    let pending = (*self.sp).run.as_ref().is_some_and(|r| r.pending);
                    if !pending && !self.sort_read()? {
                        break;
                    }
                    check_interrupts()?;
                    let rec_ptr = self.rec.as_ptr();
                    let (next, k) = (
                        rec_hash(opt_slice(rec_ptr, 16)),
                        sift_rec_order_key(&*shape, rec_ptr),
                    );
                    let k_bytes = if k.klen > 0 {
                        slice::from_raw_parts(k.key, k.klen as usize)
                    } else {
                        &[]
                    };
                    if !slot.is_null()
                        && (next != hash || k.nulls != nulls || key.as_slice() != k_bytes)
                    {
                        if let Some(r) = (*self.sp).run.as_mut() {
                            r.pending = true;
                        }
                        break;
                    }
                    if let Some(r) = (*self.sp).run.as_mut() {
                        r.pending = false;
                    }
                    if slot.is_null() {
                        hash = next;
                        nulls = k.nulls;
                        key.clear();
                        key.extend_from_slice(k_bytes);
                    }
                    if k.value.is_null() {
                        slot = sift_r3_rec_merge_state(&mut m, rec_ptr)?;
                    } else {
                        let v_bytes = if k.vlen > 0 {
                            slice::from_raw_parts(k.value, k.vlen as usize)
                        } else {
                            &[]
                        };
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
                sift_host_free(m.ext_copy);
            }
            res?;
            if !slot.is_null() {
                if count > 0 {
                    sift_r3_rec_distinct_count(&mut m, slot, count)?;
                }
                return Ok(true);
            }
            sift_ht_destroy(&mut self.ht);
            self.sort_end();
            Ok(false)
        }
    }
    pub fn sort_load(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let (_shape, mut m) = self.init_sort_merge()?;
            let (mut hash, mut n, mut yielded) = (0u64, 0u32, false);
            let res: Result<(), SiftError> = (|| {
                loop {
                    let pending = (*self.sp).run.as_ref().is_some_and(|r| r.pending);
                    if !pending && !self.sort_read()? {
                        break;
                    }
                    let rec_ptr = self.rec.as_ptr();
                    let next = rec_hash(opt_slice(rec_ptr, 16));
                    if n > 0 && next != hash && self.over_budget(&m)? {
                        if let Some(r) = (*self.sp).run.as_mut() {
                            r.pending = true;
                        }
                        yielded = true;
                        break;
                    }
                    if let Some(r) = (*self.sp).run.as_mut() {
                        r.pending = false;
                    }
                    hash = next;
                    sift_r3_rec_merge(&mut m, rec_ptr)?;
                    n += 1;
                    if n.is_multiple_of(64) {
                        check_interrupts()?;
                    }
                }
                Ok(())
            })();
            if !m.ext_copy.is_null() {
                sift_host_free(m.ext_copy);
            }
            res?;
            if yielded || n > 0 {
                return Ok(true);
            }
            sift_ht_destroy(&mut self.ht);
            self.sort_end();
            Ok(false)
        }
    }
    fn spill_table(
        &mut self,
        depth: u32,
        records: u64,
        skew: bool,
        sub: &mut *mut SpillSet,
        bytes: &mut u64,
    ) -> Result<(), SiftError> {
        let open = self.open_bytes();
        let nparts = self.split_partitions(depth, open);
        if (depth as usize) < SIFT_SPILL_MAX_DEPTH
            && !skew
            && (depth == 0
                || open + u64::from(nparts) * SPILL_FILE_BYTES <= self.budget.max(256 * 1024))
        {
            *sub = self.split_table(depth, nparts, records, bytes)?;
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
        sub: &mut *mut SpillSet,
        bytes: &mut u64,
        n: &mut u32,
        rec_bytes: &mut u64,
        rec: &[u8],
    ) -> Result<(), SiftError> {
        unsafe {
            *n += 1;
            if (*n).is_multiple_of(64) {
                check_interrupts()?;
            }
            let run_sort = (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort);
            if !run_sort.is_null() {
                let h = rec_hash(opt_slice(rec.as_ptr(), 16));
                return sift_r3_bsort_put_raw(run_sort, h, rec.as_ptr(), rec.len() as u32);
            }
            if !sub.is_null() {
                let h = rec_hash(opt_slice(rec.as_ptr(), 16));
                return (**sub).put(h, rec, &mut (*self.sp).open_files, bytes);
            }
            sift_r3_rec_merge(m, rec.as_ptr())?;
            *rec_bytes += rec.len() as u64;
            if ((*n).is_multiple_of(64) || *rec_bytes >= 16 * 1024) && {
                *rec_bytes = 0;
                self.over_budget(m)?
            } {
                return self.spill_table(depth, records, skew, sub, bytes);
            }
            Ok(())
        }
    }
    pub fn iter_load(&mut self, set_ptr: *mut SpillSet, part: usize) -> Result<bool, SiftError> {
        unsafe {
            let (depth, records, parent_records, per_part, pf, shared_f, tail_fn, tail_off) = {
                let s = &*set_ptr;
                (
                    u32::from(s.depth),
                    s.records[part],
                    s.parent_records,
                    s.per_part,
                    if s.per_part {
                        s.files[part]
                    } else {
                        ptr::null_mut()
                    },
                    s.file,
                    s.tail_fn[part],
                    s.tail_off[part],
                )
            };
            let shape = (*self.sp).shape;
            let skew = depth > 0
                && (*shape).ext_dist_off != SIFT_HT_NO_EXT
                && records >= parent_records - parent_records / 4;
            self.table_init()?;
            let mut m = CSiftRecMerge {
                shape,
                ht: &mut self.ht,
                dist_bytes: 0,
                ext_copy: ptr::null_mut(),
            };
            let mut sub: *mut SpillSet = ptr::null_mut();
            let (mut bytes, mut rec_bytes, mut n) = (0u64, 0u64, 0u32);
            let res: Result<(), SiftError> = (|| {
                if per_part {
                    bf_seek(pf, 0, 0, SEEK_SET)?;
                    loop {
                        let mut rlen_bytes = [0u8; 4];
                        let nread =
                            sift_r3_buffile_read_maybe_eof(pf, rlen_bytes.as_mut_ptr(), 4, true)?;
                        if nread != 4 {
                            break;
                        }
                        let rlen = u32::from_ne_bytes(rlen_bytes) as usize;
                        self.rec.resize(rlen, 0);
                        self.rec[..4].copy_from_slice(&rlen_bytes);
                        if rlen > 4 {
                            bf_read_exact(pf, self.rec.as_mut_ptr().add(4), rlen - 4)?;
                        }
                        let rec_buf = core::mem::take(&mut self.rec);
                        let fold = self.fold_rec(
                            &mut m,
                            depth,
                            records,
                            skew,
                            &mut sub,
                            &mut bytes,
                            &mut n,
                            &mut rec_bytes,
                            &rec_buf,
                        );
                        self.rec = rec_buf;
                        fold?;
                    }
                } else {
                    let mut index = ptr::null_mut();
                    let inner: Result<(), SiftError> = (|| {
                        let mut next = SpillChunk {
                            fn_: tail_fn,
                            len: 0,
                            off: tail_off,
                        };
                        let mut page = [SpillChunk {
                            fn_: -1,
                            len: 0,
                            off: 0,
                        }; 64];
                        let pages_per_block = (BLCKSZ / size_of_val(&page)) as i64;
                        let (mut pages, mut used) = (0i64, 0usize);
                        while next.fn_ >= 0 {
                            if used == page.len() {
                                check_interrupts()?;
                                write_index_page(&mut index, &page)?;
                                pages += 1;
                                used = 0;
                            }
                            bf_seek(shared_f, next.fn_, next.off, SEEK_SET)?;
                            page[used] = next;
                            bf_read_exact(
                                shared_f,
                                (&raw mut next).cast::<u8>(),
                                size_of::<SpillChunk>(),
                            )?;
                            page[used].len = next.len;
                            used += 1;
                        }
                        loop {
                            while used > 0 {
                                used -= 1;
                                let chunk = page[used];
                                let off = chunk.off + size_of::<SpillChunk>() as i64;
                                bf_seek(shared_f, chunk.fn_, off, SEEK_SET)?;
                                self.chunk.resize(chunk.len as usize, 0);
                                bf_read_exact(
                                    shared_f,
                                    self.chunk.as_mut_ptr(),
                                    chunk.len as usize,
                                )?;
                                let chunk_buf = core::mem::take(&mut self.chunk);
                                let mut pos = 0usize;
                                let mut fold_err = Ok(());
                                while pos < chunk_buf.len() {
                                    let rlen =
                                        rec_len(opt_slice(chunk_buf.as_ptr().add(pos), 4)) as usize;
                                    let rec = &chunk_buf[pos..pos + rlen];
                                    pos += rlen;
                                    if let Err(e) = self.fold_rec(
                                        &mut m,
                                        depth,
                                        records,
                                        skew,
                                        &mut sub,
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
                            read_index_page(index, pages, pages_per_block, &mut page)?;
                            used = page.len();
                        }
                        Ok(())
                    })();
                    if !index.is_null() {
                        sift_host_buffile_close(index);
                    }
                    inner?;
                }
                if sub.is_null() && (*self.sp).run.is_none() && self.over_budget(&m)? {
                    self.spill_table(depth, records, skew, &mut sub, &mut bytes)?;
                }
                Ok(())
            })();
            if !m.ext_copy.is_null() {
                sift_host_free(m.ext_copy);
            }
            res?;
            let run_sort = (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort);
            if sub.is_null() && run_sort.is_null() {
                return Ok(true);
            }
            if !run_sort.is_null() {
                sift_r3_bsort_finish(run_sort)?;
            } else {
                (*sub).seal(&mut (*self.sp).open_files, &mut bytes)?;
                self.top += 1;
                self.stack[self.top as usize] = SpillPartitionFrame { set: sub, next: 0 };
            }
            Ok(false)
        }
    }
}
