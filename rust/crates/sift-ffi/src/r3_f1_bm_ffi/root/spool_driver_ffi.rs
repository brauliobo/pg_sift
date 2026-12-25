//! Direct Rust implementation of `SiftChunkPlan` and `SiftChunkSpool` (`col/f1/colspool.h`)
//! backed by `#![forbid(unsafe_code)]` `sift_f1_col::spool_driver`, `flip2_f1`, `am_table_ffi`,
//! `r3_col_ffi::compress`, and thin `col_pg_prim.c` BufFile/MemoryContext primitives.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::codec_policy::{SiftCcPolicy, sift_cc_policy_parse};
use sift_abi::format::SIFT_CC_ALG_NONE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::spool_driver::{ChunkPlanState, ChunkSpoolIo, ChunkSpoolState, ColSpoolHost};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, sift_cdict_create, sift_rs_cdict_intern};
use crate::am_table_ffi::f1_dict_parse::sift_rs_cdict_parse;
use crate::am_table_ffi::f1_dict_ser::sift_cdict_serialize;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::ffi_guard;
use crate::flip2_f1::batch::SiftColRowRefC;
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::flip2_f1::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::flip2_f1::batch_unit::{sift_cbatch_reserve, sift_rs_cunit_decode};
use crate::flip2_f1::enc::{sift_cbatch_str_inline, sift_rs_cunit_encode};
use crate::flip2_f1::unit_read::sift_cunit_parse;
use crate::flip2_f1::{SiftCUnitViewC, SiftColBatchC};
use crate::guard::host_try;
use crate::r3_col_ffi::compress::sift_colz_available;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_seek, sift_cpg_buffile_tell, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_disarm_drop, sift_cpg_mcxt_mem_alloc, sift_cpg_mcxt_register_drop,
    sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_strinfo_enlarge, sift_cpg_strinfo_init,
    sift_host_pg_buffile_write, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};

const CHUNK_ROWS_MAX: u32 = 16384;
const SIFT_COL_PAD: usize = 64;
const SEEK_SET: c_int = 0;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_spool_layer: c_int;
    static sift_test_col_spool_chunk_rows: c_int;
    static sift_test_col_spool_share_kb: c_int;
    static sift_test_col_spool_unbounded: c_int;
    static mut sift_test_col_spool_used_rows: c_int;
}

/// Rust-owned `SiftChunkPlan` (lifetime tracked by PG `MemoryContext`).
#[derive(Debug)]
pub struct SiftChunkPlanRs {
    sc: *const SiftColSchema,
    pol: Vec<SiftCcPolicy>,
    str_cols: Vec<bool>,
    chunk_rows: u32,
    mem_cap: usize,
    dict_cap: usize,
    scratch: StringInfoDataC,
    state: ChunkPlanState,
    drop_slot: *mut c_void,
}

impl Drop for SiftChunkPlanRs {
    fn drop(&mut self) {
        // SAFETY: `scratch.data` was allocated by `initStringInfo` or is null.
        unsafe { sift_cpg_pfree(self.scratch.data.cast()) };
    }
}

/// Rust-owned `SiftChunkSpool`.
#[derive(Debug)]
pub struct SiftChunkSpoolRs {
    plan: *mut SiftChunkPlanRs,
    cxt: *mut HostMemCtx,
    data: *mut HostMemCtx,
    tmp: *mut HostMemCtx,
    file: *mut c_void,
    dict_fileno: c_int,
    dict_off: i64,
    batch: *mut SiftColBatchC,
    rd: Vec<*mut SiftCDictC>,
    state: ChunkSpoolState,
    drop_slot: *mut c_void,
    cur_ref: *const SiftColRowRefC,
    cur_dst: *mut SiftColBatchC,
}

unsafe extern "C" fn drop_plan_cb(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr.cast::<SiftChunkPlanRs>()) });
    }
}

unsafe extern "C" fn drop_spool_cb(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr.cast::<SiftChunkSpoolRs>()) });
    }
}

fn reset_strinfo(s: &mut StringInfoDataC) {
    if !s.data.is_null() {
        // SAFETY: `s.data` is valid for at least 1 byte.
        unsafe { *s.data = 0 };
    }
    s.len = 0;
    s.cursor = 0;
}

fn put_chunk(file: *mut c_void, data: *const u8, len: u32) -> Result<(), SiftError> {
    if file.is_null() {
        return Ok(());
    }
    // SAFETY: `file` is a live PG `BufFile *` and `data[..len]` is readable.
    host_try(|eb| unsafe {
        sift_host_pg_buffile_write(file, (&raw const len).cast(), size_of::<u32>(), eb)
    })?;
    // SAFETY: `file` is live and `data[..len]` is readable.
    host_try(|eb| unsafe { sift_host_pg_buffile_write(file, data.cast(), len as usize, eb) })
}

fn create_spool_inner(
    parent: *mut HostMemCtx,
    plan: *mut SiftChunkPlanRs,
    counted: bool,
) -> Result<*mut SiftChunkSpoolRs, SiftError> {
    let mut cxt = ptr::null_mut();
    let mut data = ptr::null_mut();
    let mut file = ptr::null_mut();
    // SAFETY: creates child PG `MemoryContext`s under `parent`.
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(parent, c"sift_col spool".as_ptr(), true, &mut cxt, eb)
    })?;
    // SAFETY: creates child PG `MemoryContext` under `cxt`.
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(cxt, c"sift_col spool chunks".as_ptr(), false, &mut data, eb)
    })?;
    if !counted {
        // SAFETY: creates temporary PG `BufFile` in `parent` context.
        let old = unsafe { sift_cpg_mcxt_switch(parent) };
        let res = host_try(|eb| unsafe { sift_cpg_buffile_create(false, &mut file, eb) });
        // SAFETY: restores caller context.
        let _ = unsafe { sift_cpg_mcxt_switch(old) };
        res?;
    }
    // SAFETY: `plan` is a valid `SiftChunkPlanRs`.
    let (chunk_rows, mem_cap) = unsafe { ((*plan).chunk_rows, (*plan).mem_cap) };
    let raw = Box::into_raw(Box::new(SiftChunkSpoolRs {
        plan,
        cxt,
        data,
        tmp: ptr::null_mut(),
        file,
        dict_fileno: 0,
        dict_off: 0,
        batch: ptr::null_mut(),
        rd: Vec::new(),
        state: ChunkSpoolState::new(chunk_rows, mem_cap),
        drop_slot: ptr::null_mut(),
        cur_ref: ptr::null(),
        cur_dst: ptr::null_mut(),
    }));
    let slot = unsafe { crate::r3_col_ffi::pg_prim::register_box_drop(cxt, raw, drop_spool_cb)? };
    // SAFETY: `raw` is live.
    unsafe { (*raw).drop_slot = slot };
    Ok(raw)
}

fn close_spool_inner(s: *mut SiftChunkSpoolRs) -> Result<(), SiftError> {
    if s.is_null() {
        return Ok(());
    }
    // SAFETY: `s` was created by `create_spool_inner`.
    let (file, cxt, slot) = unsafe { ((*s).file, (*s).cxt, (*s).drop_slot) };
    // SAFETY: disarms PG callback before freeing Rust box and deleting context.
    unsafe { sift_cpg_mcxt_disarm_drop(slot) };
    // SAFETY: takes ownership of Rust handle.
    drop(unsafe { Box::from_raw(s) });
    if !file.is_null() {
        // SAFETY: closes PG `BufFile`.
        host_try(|eb| unsafe { sift_cpg_buffile_close(file, eb) })?;
    }
    // SAFETY: deletes PG `MemoryContext`.
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cxt, eb) })
}

struct SpoolIo<'a>(&'a mut SiftChunkSpoolRs);

impl SpoolIo<'_> {
    fn open_batch_raw(&mut self, rows: u32) -> Result<(), SiftError> {
        // SAFETY: `plan` and `sc` are live pointers.
        let p = unsafe { &*self.0.plan };
        let ncols = p.str_cols.len();
        // SAFETY: switches to `data` context to allocate batch and dicts.
        let old = unsafe { sift_cpg_mcxt_switch(self.0.data) };
        // SAFETY: creates batch and reserves `rows` in `data` context.
        unsafe {
            let b = sift_cbatch_create(self.0.data, p.sc);
            (*b).keyed = true;
            sift_cbatch_reserve(b, rows);
            self.0.batch = b;
            self.0.rd = vec![ptr::null_mut(); ncols];
            for (c, &is_str) in p.str_cols.iter().enumerate() {
                if is_str {
                    self.0.rd[c] = sift_cdict_create(self.0.data);
                }
            }
            let _ = sift_cpg_mcxt_switch(old);
        }
        Ok(())
    }
}

impl ChunkSpoolIo for SpoolIo<'_> {
    fn open_batch(&mut self, rows: u32) -> Result<(), SiftError> {
        self.open_batch_raw(rows)
    }

    fn batch_nrows(&self) -> u32 {
        if self.0.batch.is_null() {
            0
        } else {
            // SAFETY: `batch` is a valid `SiftColBatchC`.
            unsafe { (*self.0.batch).nrows }
        }
    }

    fn batch_add_rows(&mut self, off: u32, take: u32) -> Result<(), SiftError> {
        // SAFETY: `batch` and `cur_ref[off..off+take]` are valid.
        host_try(|eb| unsafe {
            sift_rs_cbatch_add_scoped_rows(
                self.0.batch,
                self.0.cur_ref.add(off as usize),
                size_of::<SiftColRowRefC>(),
                take,
                -1,
                0,
                ptr::null(),
                eb,
            )
        })
    }

    fn flush_chunk(&mut self) -> Result<u32, SiftError> {
        let b = self.0.batch;
        // SAFETY: checks batch non-null and non-empty.
        if b.is_null() || unsafe { (*b).nrows } == 0 {
            return Ok(0);
        }
        // SAFETY: `plan` is valid and exclusively accessed during flush.
        let p = unsafe { &mut *self.0.plan };
        let ncols = p.str_cols.len();
        let mut inl = vec![false; ncols];
        let mut maps: Vec<Vec<u32>> = vec![Vec::new(); ncols];
        let mut map_ptrs: Vec<*mut u32> = vec![ptr::null_mut(); ncols];
        // SAFETY: interns batch strings into spool dictionaries in `data` context.
        let old = unsafe { sift_cpg_mcxt_switch(self.0.data) };
        let mut err_res: Result<(), SiftError> = Ok(());
        for c in 0..ncols {
            // SAFETY: `(*b).dict` has `ncols` slots.
            let d = unsafe { *(*b).dict.add(c) };
            if d.is_null() {
                continue;
            }
            // SAFETY: checks whether strings stay inline.
            if unsafe { sift_cbatch_str_inline(b, c as c_int, self.0.rd[c], p.dict_cap) } {
                inl[c] = true;
                continue;
            }
            // SAFETY: reads dict count, offsets, and bytes.
            let n = unsafe { (*d).n as usize };
            let mut m = vec![0u32; n.max(1)];
            for i in 0..n {
                // SAFETY: `off[i..=i+1]` and `bytes` are valid for `d`.
                let (s_ptr, s_len) = unsafe {
                    let o0 = *(*d).off.add(i) as usize;
                    let o1 = *(*d).off.add(i + 1) as usize;
                    ((*d).bytes.add(o0), (o1 - o0) as u32)
                };
                let mut eb = SiftErrBuf::default();
                // SAFETY: interns string into `self.0.rd[c]`.
                let code =
                    unsafe { sift_rs_cdict_intern(self.0.rd[c], s_ptr.cast(), s_len, &mut eb) };
                if eb.status != SiftStatus::Ok as u32 {
                    err_res = Err(SiftError::from_err_buf(
                        SiftStatus::from_u32(eb.status),
                        &eb,
                    ));
                    break;
                }
                m[i] = code;
            }
            if err_res.is_err() {
                break;
            }
            map_ptrs[c] = m.as_mut_ptr();
            maps[c] = m;
        }
        // SAFETY: restores caller context.
        let _ = unsafe { sift_cpg_mcxt_switch(old) };
        err_res?;
        reset_strinfo(&mut p.scratch);
        let mut start = 0usize;
        // SAFETY: encodes batch into `p.scratch`.
        host_try(|eb| unsafe {
            sift_rs_cunit_encode(
                b,
                map_ptrs.as_ptr(),
                inl.as_ptr(),
                p.pol.as_ptr().cast(),
                true,
                false,
                ptr::null(),
                (&raw mut p.scratch).cast(),
                &mut start,
                ptr::null_mut(),
                eb,
            )
        })?;
        let len = (p.scratch.len as usize - start) as u32;
        // SAFETY: `p.scratch.data[start..start+len]` holds the encoded unit.
        put_chunk(
            self.0.file,
            unsafe { p.scratch.data.cast::<u8>().add(start) },
            len,
        )?;
        // SAFETY: resets batch for next chunk.
        unsafe {
            sift_cbatch_reset(b, 0);
            (*b).keyed = true;
        }
        Ok(len)
    }

    fn release_batch(&mut self) -> Result<(), SiftError> {
        // SAFETY: releases batch storage while keeping keyed flag.
        unsafe {
            sift_cbatch_release(self.0.batch);
            (*self.0.batch).keyed = true;
        }
        Ok(())
    }

    fn over_share(&self, cap: usize) -> bool {
        #[cfg(feature = "testing")]
        {
            // SAFETY: reads PG testing GUC.
            if unsafe { sift_test_col_spool_unbounded } != 0 {
                return false;
            }
        }
        // SAFETY: queries allocated bytes in `data` context.
        unsafe { sift_cpg_mcxt_mem_alloc(self.0.data) >= cap }
    }

    fn mark_dict_pos(&mut self) -> Result<(), SiftError> {
        if !self.0.file.is_null() {
            // SAFETY: records current `BufFile` position.
            unsafe {
                sift_cpg_buffile_tell(self.0.file, &mut self.0.dict_fileno, &mut self.0.dict_off);
            }
        }
        Ok(())
    }

    fn serialize_dicts(&mut self) -> Result<u64, SiftError> {
        // SAFETY: `plan` is valid.
        let p = unsafe { &*self.0.plan };
        let mut tot = 0u64;
        for (c, &d) in self.0.rd.iter().enumerate() {
            if d.is_null() {
                continue;
            }
            let mut one = StringInfoDataC {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
            };
            // SAFETY: initializes temporary `StringInfo`.
            host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut one).cast(), eb) })?;
            // SAFETY: serializes dict `d` into `one`.
            unsafe {
                sift_cdict_serialize(d, p.pol.as_ptr().add(c).cast(), 0, (&raw mut one).cast())
            };
            let put_res = put_chunk(self.0.file, one.data.cast(), one.len as u32);
            // SAFETY: frees temporary `StringInfo` buffer.
            unsafe { sift_cpg_pfree(one.data.cast()) };
            put_res?;
            tot += (size_of::<u32>() + one.len as usize) as u64;
        }
        Ok(tot)
    }

    fn reset_write_cxt(&mut self) {
        let mut eb = SiftErrBuf::uninit_header();
        // SAFETY: resets `data` context after sealing write phase.
        let _ = unsafe { sift_host_pg_mcxt_reset(self.0.data, eb.as_mut_ptr()) };
        self.0.batch = ptr::null_mut();
        self.0.rd.clear();
    }

    fn read_setup(&mut self, has_dicts: bool) -> Result<(), SiftError> {
        // SAFETY: `plan` is valid.
        let p = unsafe { &mut *self.0.plan };
        let ncols = p.str_cols.len();
        // SAFETY: switches into `data` context for parsed dictionaries.
        let old = unsafe { sift_cpg_mcxt_switch(self.0.data) };
        let res = (|| -> Result<(), SiftError> {
            self.0.rd = vec![ptr::null_mut(); ncols];
            if has_dicts {
                let mut rc = 0;
                // SAFETY: seeks to dictionary offset.
                host_try(|eb| unsafe {
                    sift_cpg_buffile_seek(
                        self.0.file,
                        self.0.dict_fileno,
                        self.0.dict_off,
                        SEEK_SET,
                        &mut rc,
                        eb,
                    )
                })?;
                if rc != 0 {
                    return Err(SiftError::Invariant {
                        msg: "sift_col spool: cannot seek to the dictionaries".into(),
                    });
                }
                for (c, &is_str) in p.str_cols.iter().enumerate() {
                    if !is_str {
                        continue;
                    }
                    let mut len = 0u32;
                    // SAFETY: reads serialized dict length.
                    host_try(|eb| unsafe {
                        sift_cpg_buffile_read_exact(
                            self.0.file,
                            (&raw mut len).cast(),
                            size_of::<u32>(),
                            eb,
                        )
                    })?;
                    let need = (len as usize) + SIFT_COL_PAD;
                    host_try(|eb| unsafe {
                        sift_cpg_strinfo_enlarge((&raw mut p.scratch).cast(), need as c_int, eb)
                    })?;
                    host_try(|eb| unsafe {
                        sift_cpg_buffile_read_exact(
                            self.0.file,
                            p.scratch.data.cast(),
                            len as usize,
                            eb,
                        )
                    })?;
                    let mut used = 0usize;
                    let mut eb = SiftErrBuf::uninit_header();
                    // SAFETY: parses dictionary from `p.scratch`.
                    let d = unsafe {
                        sift_rs_cdict_parse(
                            self.0.data,
                            p.scratch.data.cast(),
                            len as usize,
                            &mut used,
                            eb.as_mut_ptr(),
                        )
                    };
                    if d.is_null() {
                        return Err(SiftError::Invariant {
                            msg: "sift_col spool: a dictionary does not parse".into(),
                        });
                    }
                    self.0.rd[c] = d;
                }
            }
            let mut rc = 0;
            // SAFETY: rewinds spool file to start of chunks.
            host_try(|eb| unsafe {
                sift_cpg_buffile_seek(self.0.file, 0, 0, SEEK_SET, &mut rc, eb)
            })?;
            if rc != 0 {
                return Err(SiftError::Invariant {
                    msg: "sift_col spool: cannot rewind".into(),
                });
            }
            // SAFETY: creates per-chunk temporary context under `data`.
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(
                    self.0.data,
                    c"sift_col spool chunk".as_ptr(),
                    false,
                    &mut self.0.tmp,
                    eb,
                )
            })
        })();
        // SAFETY: restores caller context.
        let _ = unsafe { sift_cpg_mcxt_switch(old) };
        res
    }

    fn read_one_chunk(&mut self) -> Result<u32, SiftError> {
        // SAFETY: `plan` is valid.
        let p = unsafe { &mut *self.0.plan };
        let ncols = p.str_cols.len();
        // SAFETY: resets per-chunk temporary context.
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(self.0.tmp, eb) })?;
        let mut len = 0u32;
        // SAFETY: reads chunk byte length.
        host_try(|eb| unsafe {
            sift_cpg_buffile_read_exact(self.0.file, (&raw mut len).cast(), size_of::<u32>(), eb)
        })?;
        let need = len as c_int + SIFT_COL_PAD as c_int;
        // SAFETY: ensures `p.scratch` can hold chunk + pad.
        host_try(|eb| unsafe { sift_cpg_strinfo_enlarge((&raw mut p.scratch).cast(), need, eb) })?;
        // SAFETY: reads chunk bytes into `p.scratch`.
        host_try(|eb| unsafe {
            sift_cpg_buffile_read_exact(self.0.file, p.scratch.data.cast(), len as usize, eb)
        })?;
        // SAFETY: zeroes trailing `SIFT_COL_PAD` bytes.
        unsafe { ptr::write_bytes(p.scratch.data.add(len as usize), 0, SIFT_COL_PAD) };
        let mut view = MaybeUninit::<SiftCUnitViewC>::zeroed();
        // SAFETY: parses unit view from chunk buffer.
        if !unsafe { sift_cunit_parse(p.scratch.data.cast(), len, p.sc, view.as_mut_ptr()) } {
            return Err(SiftError::Invariant {
                msg: "sift_col spool: a chunk does not parse".into(),
            });
        }
        let mut dicts = vec![ptr::null_mut(); ncols];
        for (c, &is_str) in p.str_cols.iter().enumerate() {
            if is_str {
                dicts[c] = if !self.0.rd[c].is_null() {
                    self.0.rd[c]
                } else {
                    // SAFETY: creates fallback empty dict in `tmp`.
                    unsafe { sift_cdict_create(self.0.tmp) }
                };
            }
        }
        // SAFETY: decodes unit into `self.0.cur_dst`.
        host_try(|eb| unsafe {
            sift_rs_cunit_decode(
                view.as_ptr(),
                0,
                dicts.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                ptr::null(),
                self.0.cur_dst,
                eb,
            )
        })?;
        Ok(len)
    }
}

struct PlanHostDirect {
    plan: *mut SiftChunkPlanRs,
    rref: *const SiftColRowRefC,
}

impl ColSpoolHost for PlanHostDirect {
    fn layer_available(&self, alg: i32) -> bool {
        alg == c_int::from(SIFT_CC_ALG_NONE) || sift_colz_available(alg)
    }

    fn policy_set(&mut self, _layer: usize, spec: &str) -> Result<(), SiftError> {
        let mut cbuf = [0u8; 32];
        cbuf[..spec.len()].copy_from_slice(spec.as_bytes());
        // SAFETY: `plan` is valid and `cbuf` is NUL-terminated.
        let p = unsafe { &mut *self.plan };
        for pol in &mut p.pol {
            // SAFETY: parses valid codec policy string.
            let err = unsafe { sift_cc_policy_parse(cbuf.as_ptr().cast(), pol) };
            if !err.is_null() {
                return Err(SiftError::Invariant {
                    msg: "sift_col spool: the codec policy does not parse".into(),
                });
            }
        }
        Ok(())
    }

    fn measure_memory(&mut self, probe_n: u32) -> Result<(usize, f64), SiftError> {
        // SAFETY: gets current context.
        let cur = unsafe { sift_cpg_mcxt_current() };
        let sp = create_spool_inner(cur, self.plan, true)?;
        let res = (|| -> Result<(usize, f64), SiftError> {
            // SAFETY: `sp` is live.
            let s = unsafe { &mut *sp };
            SpoolIo(s).open_batch_raw(0)?;
            // SAFETY: queries allocated bytes in `s.data`.
            let base = unsafe { sift_cpg_mcxt_mem_alloc(s.data) };
            // SAFETY: reserves and appends `probe_n` rows to measure per-row footprint.
            unsafe { sift_cbatch_reserve(s.batch, probe_n) };
            host_try(|eb| unsafe {
                sift_rs_cbatch_add_scoped_rows(
                    s.batch,
                    self.rref,
                    size_of::<SiftColRowRefC>(),
                    probe_n,
                    -1,
                    0,
                    ptr::null(),
                    eb,
                )
            })?;
            // SAFETY: queries allocated bytes after appending `probe_n` rows.
            let full = unsafe { sift_cpg_mcxt_mem_alloc(s.data) };
            Ok((base, (full - base) as f64 / f64::from(probe_n)))
        })();
        let close_res = close_spool_inner(sp);
        let out = res?;
        close_res?;
        Ok(out)
    }

    fn price_rows(
        &mut self,
        n: u32,
        chunk_rows: u32,
        mem_cap: usize,
        dict_cap: usize,
    ) -> Result<u64, SiftError> {
        // SAFETY: updates temporary plan knobs before creating counted spool.
        unsafe {
            (*self.plan).chunk_rows = chunk_rows;
            (*self.plan).mem_cap = mem_cap;
            (*self.plan).dict_cap = dict_cap;
        }
        // SAFETY: gets current context.
        let cur = unsafe { sift_cpg_mcxt_current() };
        let sp = create_spool_inner(cur, self.plan, true)?;
        let res = (|| -> Result<u64, SiftError> {
            // SAFETY: `sp` is live.
            let s = unsafe { &mut *sp };
            s.cur_ref = self.rref;
            let mut state =
                core::mem::replace(&mut s.state, ChunkSpoolState::new(chunk_rows, mem_cap));
            let r1 = state.add_rows(&mut SpoolIo(s), n);
            let r2 = if r1.is_ok() {
                state.seal(&mut SpoolIo(s))
            } else {
                Ok(())
            };
            let bytes = state.fbytes;
            s.state = state;
            s.cur_ref = ptr::null();
            r1?;
            r2?;
            Ok(bytes)
        })();
        let close_res = close_spool_inner(sp);
        let bytes = res?;
        close_res?;
        Ok(bytes)
    }
}

/// Builds a `SiftChunkPlanRs` completely in Rust (`sift_chunkplan_make`).
///
/// # Safety
/// `sc`, `rref`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkplan_make(
    sc: *const SiftColSchema,
    rref: *const SiftColRowRefC,
    n: u32,
    nspools: c_int,
    #[allow(unused_mut)] mut share: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `sc->ncols` and current context.
        let (ncols, caller) = unsafe { ((*sc).ncols as usize, sift_cpg_mcxt_current()) };
        let mut tcx = ptr::null_mut();
        // SAFETY: creates temporary context for plan probe.
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(caller, c"sift_col spool plan".as_ptr(), false, &mut tcx, eb)
        })?;
        // SAFETY: creates probe batch to identify string columns.
        let shape = unsafe { sift_cbatch_create(tcx, sc) };
        let mut str_cols = vec![false; ncols];
        for (c, slot) in str_cols.iter_mut().enumerate() {
            // SAFETY: `(*shape).dict` has `ncols` entries.
            *slot = !unsafe { *(*shape).dict.add(c) }.is_null();
        }
        let mut scratch = StringInfoDataC {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        };
        // SAFETY: initializes `scratch` in `caller` context.
        host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut scratch).cast(), eb) })?;
        #[cfg(feature = "testing")]
        let (tlayer, tunb, tchunk) = {
            // SAFETY: reads PG testing GUCs.
            unsafe {
                if sift_test_col_spool_share_kb > 0 {
                    share = (sift_test_col_spool_share_kb as usize) * 1024;
                }
                (
                    sift_test_col_spool_layer,
                    sift_test_col_spool_unbounded != 0,
                    sift_test_col_spool_chunk_rows,
                )
            }
        };
        #[cfg(not(feature = "testing"))]
        let (tlayer, tunb, tchunk) = (0, false, 0);
        // SAFETY: `SiftCcPolicy` is plain POD C struct where all-zero is valid default.
        let zero_pol = unsafe { MaybeUninit::<SiftCcPolicy>::zeroed().assume_init() };
        let plan_box = Box::into_raw(Box::new(SiftChunkPlanRs {
            sc,
            pol: vec![zero_pol; ncols],
            str_cols: str_cols.clone(),
            chunk_rows: 0,
            mem_cap: 0,
            dict_cap: 0,
            scratch,
            state: ChunkPlanState {
                ncols: 0,
                str_cols: Vec::new(),
                nstr: 0,
                chunk_rows: 0,
                mem_cap: 0,
                dict_cap: 0,
                row_bytes: 0.0,
                layer: 0,
            },
            drop_slot: ptr::null_mut(),
        }));
        // SAFETY: switches into `tcx` for pricing probes.
        let _ = unsafe { sift_cpg_mcxt_switch(tcx) };
        let mut host = PlanHostDirect {
            plan: plan_box,
            rref,
        };
        let built = ChunkPlanState::build(
            &mut host,
            str_cols,
            n,
            nspools,
            share,
            CHUNK_ROWS_MAX,
            tlayer,
            tunb,
            tchunk,
        );
        // SAFETY: restores `caller` context and deletes `tcx`.
        let _ = unsafe { sift_cpg_mcxt_switch(caller) };
        let del_res = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(tcx, eb) });
        let built = match built {
            Ok(v) => v,
            Err(e) => {
                // SAFETY: `plan_box` is not registered yet.
                drop(unsafe { Box::from_raw(plan_box) });
                return Err(e);
            }
        };
        del_res?;
        match built {
            Some(st) => {
                // SAFETY: updates `plan_box` fields and registers PG cleanup.
                unsafe {
                    (*plan_box).chunk_rows = st.chunk_rows;
                    (*plan_box).mem_cap = st.mem_cap;
                    (*plan_box).dict_cap = st.dict_cap;
                    (*plan_box).state = st;
                    #[cfg(feature = "testing")]
                    {
                        sift_test_col_spool_used_rows = (*plan_box).chunk_rows as c_int;
                    }
                }
                let mut slot = ptr::null_mut();
                let reg = host_try(|eb| unsafe {
                    sift_cpg_mcxt_register_drop(
                        caller,
                        plan_box.cast(),
                        drop_plan_cb,
                        &mut slot,
                        eb,
                    )
                });
                if let Err(e) = reg {
                    // SAFETY: callback registration failed.
                    drop(unsafe { Box::from_raw(plan_box) });
                    return Err(e);
                }
                // SAFETY: stores callback slot and output pointer.
                unsafe {
                    (*plan_box).drop_slot = slot;
                    *out = plan_box.cast();
                }
            }
            None => {
                #[cfg(feature = "testing")]
                {
                    // SAFETY: updates testing GUC.
                    unsafe { sift_test_col_spool_used_rows = 0 };
                }
                // SAFETY: plan declined; free `plan_box`.
                drop(unsafe { Box::from_raw(plan_box) });
                // SAFETY: writes null output.
                unsafe { *out = ptr::null_mut() };
            }
        }
        Ok(())
    })
}

/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkplan_rows(p: *const c_void) -> u32 {
    // SAFETY: `p` is a valid `SiftChunkPlanRs`.
    unsafe { (*p.cast::<SiftChunkPlanRs>()).state.chunk_rows }
}

/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkplan_row_bytes(p: *const c_void) -> f64 {
    // SAFETY: `p` is a valid `SiftChunkPlanRs`.
    unsafe { (*p.cast::<SiftChunkPlanRs>()).state.row_bytes }
}

/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkplan_layer(p: *const c_void) -> *const c_char {
    // SAFETY: `p` is a valid `SiftChunkPlanRs`.
    match unsafe { (*p.cast::<SiftChunkPlanRs>()).state.layer_name() } {
        "lz4" => c"lz4".as_ptr(),
        "zstd" => c"zstd".as_ptr(),
        "none" => c"none".as_ptr(),
        _ => c"cascade".as_ptr(),
    }
}

/// # Safety
/// `parent`, `plan`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_create(
    parent: *mut HostMemCtx,
    plan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let sp = create_spool_inner(parent, plan.cast(), false)?;
        // SAFETY: `out` is writable.
        unsafe { *out = sp.cast() };
        Ok(())
    })
}

/// # Safety
/// `s`, `rref`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_add_rows(
    s: *mut c_void,
    rref: *const SiftColRowRefC,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is a valid `SiftChunkSpoolRs`.
        let sp = unsafe { &mut *s.cast::<SiftChunkSpoolRs>() };
        sp.cur_ref = rref;
        let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
        let res = st.add_rows(&mut SpoolIo(sp), n);
        sp.state = st;
        sp.cur_ref = ptr::null();
        res
    })
}

/// # Safety
/// `s` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_seal(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is a valid `SiftChunkSpoolRs`.
        let sp = unsafe { &mut *s.cast::<SiftChunkSpoolRs>() };
        let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
        let res = st.seal(&mut SpoolIo(sp));
        sp.state = st;
        res
    })
}

/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_bytes(s: *const c_void) -> u64 {
    // SAFETY: `s` is a valid `SiftChunkSpoolRs`.
    unsafe { (*s.cast::<SiftChunkSpoolRs>()).state.fbytes }
}

/// # Safety
/// `s`, `dst`, `got_out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_read_into(
    s: *mut c_void,
    dst: *mut SiftColBatchC,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is a valid `SiftChunkSpoolRs`.
        let sp = unsafe { &mut *s.cast::<SiftChunkSpoolRs>() };
        sp.cur_dst = dst;
        let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
        let res = st.read_into(&mut SpoolIo(sp));
        sp.state = st;
        sp.cur_dst = ptr::null_mut();
        // SAFETY: `got_out` is writable.
        unsafe { *got_out = res? };
        Ok(())
    })
}

/// # Safety
/// `s` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunkspool_close(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { close_spool_inner(s.cast()) })
}
