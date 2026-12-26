//! Live C-ABI exports for `src/agg/ht/spill.h` pull iterator, recursive split, and bsort fallback.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_ht::spill_plan::{
    SPILL_FILE_BYTES, spill_ht_peak_bytes, spill_order_key_cmp, spill_split_partitions,
};

use crate::guard::opt_slice;

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_check_interrupts, sift_host_free,
};
use crate::flip5_agg_exec::ht::sift_ht_destroy;
use crate::flip5_agg_exec::ht_rec::sift_rec_order_key;
use crate::flip5_agg_exec::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT, SIFT_HT_NO_EXT,
};

use crate::agg::plan::spill::set::{
    BLCKSZ, PutArg, RsGroupSpill, SIFT_HT_MIN_SLOTS, SIFT_SPILL_MAX_DEPTH, SiftRecPutFn, SortRun,
    SpillChunk, SpillSet, put_cb, rec_hash, rec_len, sift_r3_bsort_begin_raw, sift_r3_bsort_end,
    sift_r3_bsort_finish, sift_r3_bsort_next_raw, sift_r3_bsort_put_raw,
    sift_r3_buffile_read_maybe_eof, sift_r3_buffile_seek_block, sift_r3_rec_distinct_count,
    sift_r3_rec_flush_ht, sift_r3_rec_merge, sift_r3_rec_merge_state, sift_r3_rec_table_init,
    sift_r3_shape_held, sift_r3_shape_part_begin, sift_r3_spill_phase_visit,
};
use crate::r3_core_ffi::st_try;
use crate::r3_f1_ws_ffi::scan::check_status;

use crate::abi::consts::SEEK_SET;
const SEEK_CUR: i32 = 1;

#[derive(Copy, Clone, Debug)]
pub(crate) struct Frame {
    pub(crate) set: *mut SpillSet,
    pub(crate) next: u32,
}

/// Rust implementation of `struct SiftGroupSpillIter`.
#[derive(Debug)]
pub struct RsGroupSpillIter {
    pub(crate) sp: *mut RsGroupSpill,
    pub(crate) owned_slot: *mut c_void,
    pub(crate) budget: u64,
    pub(crate) consume: bool,
    pub(crate) rec_c: CSiftRecBuf,
    pub(crate) rec: Vec<u8>,
    pub(crate) chunk: Vec<u8>,
    pub(crate) stack: [Frame; SIFT_SPILL_MAX_DEPTH + 1],
    pub(crate) top: i32,
    pub(crate) ht: CSiftSaltedHT,
    pub(crate) live: bool,
}

#[repr(C)]
struct SortPutArg {
    sort: *mut c_void,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

unsafe extern "C" fn sort_put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    // SAFETY: `arg` points to stack-allocated `SortPutArg`.
    let a = unsafe { &mut *arg.cast::<SortPutArg>() };
    if a.status == SiftStatus::Ok {
        // SAFETY: `a.sort` and `rec` are valid; helper catches PG errors.
        a.status = unsafe { sift_r3_bsort_put_raw(a.sort, hash, rec, len, a.err) };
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
    if ak0 != bk0 {
        return if ak0 < bk0 { -1 } else { 1 };
    }
    // SAFETY: `arg` points to the live `SortRun`.
    let run = unsafe { &*arg.cast::<SortRun>() };
    if !run.dist {
        return 0;
    }
    // SAFETY: `run.shape`, `a`, `b`, and their key/value byte slices are valid.
    let (ka, kb, a_key, b_key, a_val, b_val) = unsafe {
        let ka = sift_rec_order_key(run.shape, a);
        let kb = sift_rec_order_key(run.shape, b);
        (
            ka,
            kb,
            opt_slice(ka.key, ka.klen as usize),
            opt_slice(kb.key, kb.klen as usize),
            opt_slice(ka.value, ka.vlen as usize),
            opt_slice(kb.value, kb.vlen as usize),
        )
    };
    spill_order_key_cmp(
        ka.nulls, a_key, ka.kind, a_val, kb.nulls, b_key, kb.kind, b_val,
    )
}

fn write_index_page(
    index: &mut *mut HostBufFile,
    page: &[SpillChunk],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if index.is_null() {
        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
        st_try!(unsafe { sift_host_buffile_create_temp(false, index, err) });
    }
    // SAFETY: `*index` and `page` are valid.
    st_try!(unsafe {
        sift_host_buffile_write(*index, page.as_ptr().cast::<u8>(), size_of_val(page), err)
    });
    // SAFETY: phase visit counter.
    unsafe { sift_r3_spill_phase_visit(false) };
    SiftStatus::Ok
}

fn read_index_page(
    index: *mut HostBufFile,
    pages: i64,
    pages_per_block: i64,
    page: &mut [SpillChunk],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
    st_try!(unsafe { sift_r3_buffile_seek_block(index, pages / pages_per_block, err) });
    let page_off = (pages % pages_per_block) * size_of_val(page) as i64;
    // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
    st_try!(unsafe { sift_host_buffile_seek(index, 0, page_off, SEEK_CUR, err) });
    // SAFETY: `index` and `page` are valid.
    st_try!(unsafe {
        sift_host_buffile_read_exact(
            index,
            page.as_mut_ptr().cast::<u8>(),
            size_of_val(page),
            err,
        )
    });
    // SAFETY: phase visit counter.
    unsafe { sift_r3_spill_phase_visit(true) };
    SiftStatus::Ok
}

fn ht_peak_bytes(ht: &CSiftSaltedHT) -> u64 {
    spill_ht_peak_bytes(
        size_of::<CSiftAggSlot64>() as u64,
        ht.capacity,
        ht.count,
        ht.grow_at,
        ht.ext_cap,
        ht.ext_stride,
        ht.arena_cap,
        ht.inline_ext,
    )
}

impl RsGroupSpillIter {
    #[inline]
    fn open_bytes(&self) -> u64 {
        // SAFETY: `self.sp` is live for the iterator's lifetime.
        u64::from(unsafe { (*self.sp).open_files }) * SPILL_FILE_BYTES
    }

    fn split_partitions(&self, depth: u32, open: u64) -> u32 {
        spill_split_partitions(depth, self.budget, open)
    }

    fn over_budget(&self, m: &CSiftRecMerge, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        let mut held = 0u64;
        // SAFETY: `m.shape` is valid; helper is `SIFT_HOST_TRY`-wrapped.
        check_status(unsafe { sift_r3_shape_held(m.shape, &mut held, err) })?;
        // SAFETY: `m.ht` is valid.
        let ht_bytes = ht_peak_bytes(unsafe { &*m.ht }) + m.dist_bytes + held;
        let lim = self.budget.saturating_sub(self.open_bytes());
        Ok(ht_bytes > lim.max(128 * 1024))
    }

    fn values_release(&self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: `self.sp` is valid; helper is `SIFT_HOST_TRY`-wrapped.
        unsafe { sift_r3_shape_part_begin((*self.sp).shape, err) }
    }

    fn table_init(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        st_try!(self.values_release(err));
        // SAFETY: `self.sp` is valid; helper is `SIFT_HOST_TRY`-wrapped.
        unsafe { sift_r3_rec_table_init(&mut self.ht, SIFT_HT_MIN_SLOTS, (*self.sp).shape, err) }
    }

    fn table_drop(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: `self.ht` was initialized.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.values_release(err)
    }

    fn split_table(
        &mut self,
        depth: u32,
        nparts: u32,
        records: u64,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> Result<*mut SpillSet, SiftStatus> {
        let mut sub = Box::new(SpillSet::new(depth + 1, nparts, 0));
        sub.parent_records = records;
        let sub_ptr: *mut SpillSet = &mut *sub;
        // SAFETY: `self.sp` is valid.
        let sp = unsafe { &mut *self.sp };
        sp.open[(depth + 1) as usize] = Some(sub);
        let mut pa = PutArg {
            ss: sub_ptr,
            open_files: &mut sp.open_files,
            bytes,
            fixed_part: -1,
            err,
            status: SiftStatus::Ok,
        };
        check_status(self.flush_and_drop(
            sp.shape,
            put_cb,
            (&mut pa as *mut PutArg).cast(),
            &pa.status as *const SiftStatus,
            err,
        ))?;
        Ok(sub_ptr)
    }

    fn flush_and_drop(
        &mut self,
        shape: *const CSiftRadixShape,
        cb: SiftRecPutFn,
        arg: *mut c_void,
        cb_status: *const SiftStatus,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped; `cb_status` lives in `arg`.
        st_try!(unsafe { sift_r3_rec_flush_ht(&self.ht, shape, &mut self.rec_c, cb, arg, err) });
        // SAFETY: `cb_status` is a valid status field inside caller's callback arg.
        st_try!(unsafe { *cb_status });
        self.table_drop(err)
    }

    fn sort_begin(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        let sort_budget = self.budget.saturating_sub(self.open_bytes()).max(32 * 1024);
        // SAFETY: `self.sp` and `shape` are valid.
        let sp = unsafe { &mut *self.sp };
        // SAFETY: `sp.shape` is valid.
        let dist = unsafe { (*sp.shape).ext_dist_off != SIFT_HT_NO_EXT };
        let mut run = Box::new(SortRun {
            sort: ptr::null_mut(),
            shape: sp.shape,
            dist,
            pending: false,
        });
        let run_ptr: *mut SortRun = &mut *run;
        let mut bs: *mut c_void = ptr::null_mut();
        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
        st_try!(unsafe {
            sift_r3_bsort_begin_raw(
                sp.cxt,
                sort_budget,
                sort_run_cmp,
                run_ptr.cast(),
                &mut bs,
                err,
            )
        });
        run.sort = bs;
        sp.run = Some(run);
        let mut spa = SortPutArg {
            sort: bs,
            err,
            status: SiftStatus::Ok,
        };
        self.flush_and_drop(
            sp.shape,
            sort_put_cb,
            (&mut spa as *mut SortPutArg).cast(),
            &spa.status as *const SiftStatus,
            err,
        )
    }

    pub(crate) fn sort_end(&mut self) {
        // SAFETY: `self.sp` is valid.
        let sp = unsafe { &mut *self.sp };
        if let Some(run) = sp.run.take()
            && !run.sort.is_null()
        {
            // SAFETY: `run.sort` is valid.
            unsafe { sift_r3_bsort_end(run.sort) };
        }
    }

    fn sort_read(&mut self, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        // SAFETY: `self.sp` is valid.
        let sort = unsafe { (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort) };
        let (mut rec_ptr, mut len, mut found) = (ptr::null(), 0u32, false);
        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
        check_status(unsafe {
            sift_r3_bsort_next_raw(sort, &mut rec_ptr, &mut len, &mut found, err)
        })?;
        if !found {
            return Ok(false);
        }
        self.rec.clear();
        // SAFETY: `rec_ptr` has `len` valid bytes.
        self.rec
            .extend_from_slice(unsafe { slice::from_raw_parts(rec_ptr, len as usize) });
        Ok(true)
    }

    fn init_sort_merge(
        &mut self,
        err: *mut SiftErrBuf,
    ) -> Result<(*const CSiftRadixShape, CSiftRecMerge), SiftStatus> {
        check_status(self.table_init(err))?;
        // SAFETY: `self.sp` is valid.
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

    pub(crate) fn sort_load_distinct(&mut self, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        let (shape, mut m) = self.init_sort_merge(err)?;
        let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
        let (mut key, mut value) = (Vec::<u8>::new(), Vec::<u8>::new());
        let (mut hash, mut nulls, mut count, mut kind) = (0u64, 0u64, 0u64, 0u32);
        let mut res_err: Option<SiftStatus> = None;

        loop {
            // SAFETY: `self.sp` is valid.
            let pending = unsafe { (*self.sp).run.as_ref().is_some_and(|r| r.pending) };
            let have = if pending {
                true
            } else {
                match self.sort_read(err) {
                    Ok(v) => v,
                    Err(st) => {
                        res_err = Some(st);
                        break;
                    }
                }
            };
            if !have {
                break;
            }
            // SAFETY: `sift_host_check_interrupts` is `SIFT_HOST_TRY`-wrapped.
            let st = unsafe { sift_host_check_interrupts(err) };
            if st != SiftStatus::Ok {
                res_err = Some(st);
                break;
            }
            let rec_ptr = self.rec.as_ptr();
            // SAFETY: `rec_ptr` is a complete record and `shape` is valid.
            let (next, k) = unsafe { (rec_hash(rec_ptr), sift_rec_order_key(shape, rec_ptr)) };
            let k_bytes = if k.klen > 0 {
                // SAFETY: `k.key` has `k.klen` bytes.
                unsafe { slice::from_raw_parts(k.key, k.klen as usize) }
            } else {
                &[]
            };
            if !slot.is_null() && (next != hash || k.nulls != nulls || key.as_slice() != k_bytes) {
                // SAFETY: `self.sp` is valid.
                if let Some(r) = unsafe { (*self.sp).run.as_mut() } {
                    r.pending = true;
                }
                break;
            }
            // SAFETY: `self.sp` is valid.
            if let Some(r) = unsafe { (*self.sp).run.as_mut() } {
                r.pending = false;
            }
            if slot.is_null() {
                hash = next;
                nulls = k.nulls;
                key.clear();
                key.extend_from_slice(k_bytes);
            }
            if k.value.is_null() {
                // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                let st = unsafe { sift_r3_rec_merge_state(&mut m, rec_ptr, &mut slot, err) };
                if st != SiftStatus::Ok {
                    res_err = Some(st);
                    break;
                }
            } else {
                let v_bytes = if k.vlen > 0 {
                    // SAFETY: `k.value` has `k.vlen` bytes.
                    unsafe { slice::from_raw_parts(k.value, k.vlen as usize) }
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
        if !m.ext_copy.is_null() {
            // SAFETY: `ext_copy` was PG-allocated by `sift_rec_merge*`.
            unsafe { sift_host_free(m.ext_copy.cast()) };
        }
        if let Some(st) = res_err {
            return Err(st);
        }
        if !slot.is_null() {
            if count > 0 {
                // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                check_status(unsafe { sift_r3_rec_distinct_count(&mut m, slot, count, err) })?;
            }
            return Ok(true);
        }
        // SAFETY: `self.ht` was initialized.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.sort_end();
        Ok(false)
    }

    pub(crate) fn sort_load(&mut self, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        let (_shape, mut m) = self.init_sort_merge(err)?;
        let (mut hash, mut n, mut yielded) = (0u64, 0u32, false);
        let mut res_err: Option<SiftStatus> = None;

        loop {
            // SAFETY: `self.sp` is valid.
            let pending = unsafe { (*self.sp).run.as_ref().is_some_and(|r| r.pending) };
            let have = if pending {
                true
            } else {
                match self.sort_read(err) {
                    Ok(v) => v,
                    Err(st) => {
                        res_err = Some(st);
                        break;
                    }
                }
            };
            if !have {
                break;
            }
            let rec_ptr = self.rec.as_ptr();
            // SAFETY: `rec_ptr` is a complete record.
            let next = unsafe { rec_hash(rec_ptr) };
            if n > 0 && next != hash {
                match self.over_budget(&m, err) {
                    Ok(true) => {
                        // SAFETY: `self.sp` is valid.
                        if let Some(r) = unsafe { (*self.sp).run.as_mut() } {
                            r.pending = true;
                        }
                        yielded = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(st) => {
                        res_err = Some(st);
                        break;
                    }
                }
            }
            // SAFETY: `self.sp` is valid.
            if let Some(r) = unsafe { (*self.sp).run.as_mut() } {
                r.pending = false;
            }
            hash = next;
            // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
            let st = unsafe { sift_r3_rec_merge(&mut m, rec_ptr, err) };
            if st != SiftStatus::Ok {
                res_err = Some(st);
                break;
            }
            n += 1;
            if n.is_multiple_of(64) {
                // SAFETY: `sift_host_check_interrupts` is `SIFT_HOST_TRY`-wrapped.
                let st = unsafe { sift_host_check_interrupts(err) };
                if st != SiftStatus::Ok {
                    res_err = Some(st);
                    break;
                }
            }
        }
        if !m.ext_copy.is_null() {
            // SAFETY: `ext_copy` was PG-allocated by `sift_rec_merge`.
            unsafe { sift_host_free(m.ext_copy.cast()) };
        }
        if let Some(st) = res_err {
            return Err(st);
        }
        if yielded || n > 0 {
            return Ok(true);
        }
        // SAFETY: `self.ht` was initialized.
        unsafe { sift_ht_destroy(&mut self.ht) };
        self.sort_end();
        Ok(false)
    }

    fn spill_table(
        &mut self,
        depth: u32,
        records: u64,
        skew: bool,
        sub: &mut *mut SpillSet,
        bytes: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let open = self.open_bytes();
        let nparts = self.split_partitions(depth, open);
        if (depth as usize) < SIFT_SPILL_MAX_DEPTH
            && !skew
            && (depth == 0
                || open + u64::from(nparts) * SPILL_FILE_BYTES <= self.budget.max(256 * 1024))
        {
            match self.split_table(depth, nparts, records, bytes, err) {
                Ok(ptr) => {
                    *sub = ptr;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        } else {
            self.sort_begin(err)
        }
    }

    #[allow(clippy::too_many_arguments)]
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
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        *n += 1;
        if (*n).is_multiple_of(64) {
            // SAFETY: `sift_host_check_interrupts` is `SIFT_HOST_TRY`-wrapped.
            st_try!(unsafe { sift_host_check_interrupts(err) });
        }
        // SAFETY: `self.sp` is valid.
        let run_sort = unsafe { (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort) };
        if !run_sort.is_null() {
            // SAFETY: `rec` has hash at offset 8; helper is `SIFT_HOST_TRY`-wrapped.
            let h = unsafe { rec_hash(rec.as_ptr()) };
            // SAFETY: `run_sort` and `rec` are valid.
            return unsafe {
                sift_r3_bsort_put_raw(run_sort, h, rec.as_ptr(), rec.len() as u32, err)
            };
        }
        if !sub.is_null() {
            // SAFETY: `rec` has hash at offset 8; `*sub` and `self.sp` are valid.
            let h = unsafe { rec_hash(rec.as_ptr()) };
            // SAFETY: `*sub` and `self.sp` are valid.
            return unsafe { (**sub).put(h, rec, &mut (*self.sp).open_files, bytes, err) };
        }
        // SAFETY: `m` and `rec` are valid; helper is `SIFT_HOST_TRY`-wrapped.
        crate::try_status!(unsafe { sift_r3_rec_merge(m, rec.as_ptr(), err) });
        *rec_bytes += rec.len() as u64;
        if (*n).is_multiple_of(64) || *rec_bytes >= 16 * 1024 {
            *rec_bytes = 0;
            match self.over_budget(m, err) {
                Ok(true) => return self.spill_table(depth, records, skew, sub, bytes, err),
                Ok(false) => {}
                Err(st) => return st,
            }
        }
        SiftStatus::Ok
    }

    pub(crate) fn iter_load(
        &mut self,
        set_ptr: *mut SpillSet,
        part: usize,
        err: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        // SAFETY: `set_ptr` and `self.sp` are valid.
        let (depth, records, parent_records, per_part, pf, shared_f, tail_fn, tail_off) = unsafe {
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
        // SAFETY: `self.sp` and `shape` are valid.
        let shape = unsafe { (*self.sp).shape };
        // SAFETY: `shape` is valid.
        let skew = depth > 0
            && unsafe { (*shape).ext_dist_off != SIFT_HT_NO_EXT }
            && records >= parent_records - parent_records / 4;
        check_status(self.table_init(err))?;
        let mut m = CSiftRecMerge {
            shape,
            ht: &mut self.ht,
            dist_bytes: 0,
            ext_copy: ptr::null_mut(),
        };
        let mut sub: *mut SpillSet = ptr::null_mut();
        let (mut bytes, mut rec_bytes, mut n) = (0u64, 0u64, 0u32);
        let mut res_err: Option<SiftStatus> = None;

        if per_part {
            // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
            let st = unsafe { sift_host_buffile_seek(pf, 0, 0, SEEK_SET, err) };
            if st != SiftStatus::Ok {
                res_err = Some(st);
            } else {
                loop {
                    let (mut rlen_bytes, mut nread) = ([0u8; 4], 0usize);
                    // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                    let st = unsafe {
                        sift_r3_buffile_read_maybe_eof(
                            pf,
                            rlen_bytes.as_mut_ptr(),
                            4,
                            true,
                            &mut nread,
                            err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        res_err = Some(st);
                        break;
                    }
                    if nread != 4 {
                        break;
                    }
                    let rlen = u32::from_ne_bytes(rlen_bytes) as usize;
                    self.rec.resize(rlen, 0);
                    self.rec[..4].copy_from_slice(&rlen_bytes);
                    if rlen > 4 {
                        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                        let st = unsafe {
                            sift_host_buffile_read_exact(
                                pf,
                                self.rec.as_mut_ptr().add(4),
                                rlen - 4,
                                err,
                            )
                        };
                        if st != SiftStatus::Ok {
                            res_err = Some(st);
                            break;
                        }
                    }
                    let rec_buf = core::mem::take(&mut self.rec);
                    let st = self.fold_rec(
                        &mut m,
                        depth,
                        records,
                        skew,
                        &mut sub,
                        &mut bytes,
                        &mut n,
                        &mut rec_bytes,
                        &rec_buf,
                        err,
                    );
                    self.rec = rec_buf;
                    if st != SiftStatus::Ok {
                        res_err = Some(st);
                        break;
                    }
                }
            }
        } else {
            let mut index: *mut HostBufFile = ptr::null_mut();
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
                    // SAFETY: `sift_host_check_interrupts` is `SIFT_HOST_TRY`-wrapped.
                    let st = unsafe { sift_host_check_interrupts(err) };
                    if st != SiftStatus::Ok {
                        res_err = Some(st);
                        break;
                    }
                    let st = write_index_page(&mut index, &page, err);
                    if st != SiftStatus::Ok {
                        res_err = Some(st);
                        break;
                    }
                    pages += 1;
                    used = 0;
                }
                // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                let st =
                    unsafe { sift_host_buffile_seek(shared_f, next.fn_, next.off, SEEK_SET, err) };
                if st != SiftStatus::Ok {
                    res_err = Some(st);
                    break;
                }
                page[used] = next;
                // SAFETY: `shared_f` and `next` are valid.
                let st = unsafe {
                    sift_host_buffile_read_exact(
                        shared_f,
                        (&mut next as *mut SpillChunk).cast::<u8>(),
                        size_of::<SpillChunk>(),
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    res_err = Some(st);
                    break;
                }
                page[used].len = next.len;
                used += 1;
            }

            if res_err.is_none() {
                'replay: loop {
                    while used > 0 {
                        used -= 1;
                        let chunk = page[used];
                        let off = chunk.off + size_of::<SpillChunk>() as i64;
                        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                        let st = unsafe {
                            sift_host_buffile_seek(shared_f, chunk.fn_, off, SEEK_SET, err)
                        };
                        if st != SiftStatus::Ok {
                            res_err = Some(st);
                            break 'replay;
                        }
                        self.chunk.resize(chunk.len as usize, 0);
                        // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
                        let st = unsafe {
                            sift_host_buffile_read_exact(
                                shared_f,
                                self.chunk.as_mut_ptr(),
                                chunk.len as usize,
                                err,
                            )
                        };
                        if st != SiftStatus::Ok {
                            res_err = Some(st);
                            break 'replay;
                        }
                        let chunk_buf = core::mem::take(&mut self.chunk);
                        let mut pos = 0usize;
                        while pos < chunk_buf.len() {
                            // SAFETY: `chunk_buf[pos..]` starts with a record length.
                            let rlen = unsafe { rec_len(chunk_buf.as_ptr().add(pos)) } as usize;
                            let rec = &chunk_buf[pos..pos + rlen];
                            pos += rlen;
                            let st = self.fold_rec(
                                &mut m,
                                depth,
                                records,
                                skew,
                                &mut sub,
                                &mut bytes,
                                &mut n,
                                &mut rec_bytes,
                                rec,
                                err,
                            );
                            if st != SiftStatus::Ok {
                                res_err = Some(st);
                                break;
                            }
                        }
                        self.chunk = chunk_buf;
                        if res_err.is_some() {
                            break 'replay;
                        }
                    }
                    if pages == 0 {
                        break;
                    }
                    pages -= 1;
                    let st = read_index_page(index, pages, pages_per_block, &mut page, err);
                    if st != SiftStatus::Ok {
                        res_err = Some(st);
                        break;
                    }
                    used = page.len();
                }
            }
            if !index.is_null() {
                // SAFETY: closes temporary index `HostBufFile`.
                unsafe { sift_host_buffile_close(index) };
            }
        }

        if res_err.is_none() {
            // SAFETY: `self.sp` is valid.
            let has_run = unsafe { (*self.sp).run.is_some() };
            if sub.is_null() && !has_run {
                match self.over_budget(&m, err) {
                    Ok(true) => {
                        let st = self.spill_table(depth, records, skew, &mut sub, &mut bytes, err);
                        if st != SiftStatus::Ok {
                            res_err = Some(st);
                        }
                    }
                    Ok(false) => {}
                    Err(st) => res_err = Some(st),
                }
            }
        }
        if !m.ext_copy.is_null() {
            // SAFETY: `ext_copy` was PG-allocated by `sift_rec_merge`.
            unsafe { sift_host_free(m.ext_copy.cast()) };
        }
        if let Some(st) = res_err {
            return Err(st);
        }
        // SAFETY: `self.sp` is valid.
        let run_sort = unsafe { (*self.sp).run.as_ref().map_or(ptr::null_mut(), |r| r.sort) };
        if sub.is_null() && run_sort.is_null() {
            return Ok(true);
        }
        if !run_sort.is_null() {
            // SAFETY: helper is `SIFT_HOST_TRY`-wrapped.
            check_status(unsafe { sift_r3_bsort_finish(run_sort, err) })?;
        } else {
            // SAFETY: `sub` and `self.sp` are valid.
            check_status(unsafe { (*sub).seal(&mut (*self.sp).open_files, &mut bytes, err) })?;
            self.top += 1;
            self.stack[self.top as usize] = Frame { set: sub, next: 0 };
        }
        Ok(false)
    }
}
