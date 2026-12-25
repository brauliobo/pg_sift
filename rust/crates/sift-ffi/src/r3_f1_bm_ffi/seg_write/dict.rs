//! Dictionary planning, spooling, and serialization for Format 1 segment writer
//! (`seg_write/dict.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict_ser::{sift_cdict_blocks_extra, sift_cdict_serialize};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::host_helpers::{host_free, si_append, si_reset};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_write,
    sift_host_mem_budget_bytes,
};
use crate::flip2_f1::f1_limit;
use crate::flip7_core_root::col_dictcache_api::{sift_cdict_cache_budget, sift_cdict_parsed_bytes};
use crate::r3_f1_bm_ffi::abi::{
    DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT, DICTS_MAGIC, SIFT_BUDGET_MAINT_MEM,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TSIG,
    SiftSectionRefC, sift_r3_mcxt_current, sift_r3_si_init, sift_r3_sw_write,
    sift_r3_sw_write_file, sift_sw_tell,
};
use crate::r3_f1_bm_ffi::seg_write::points::segw_write_points;
use crate::r3_f1_bm_ffi::seg_write::{CDICT_LOOKUP_MIN, ColSegWriter, segw_sw_pad8};
use crate::r3_f1_bm_ffi::{check_host_st, zero_si};

const CDICT_TSIG_MIN_KB: i64 = 1024;
const CDICT_BLOCKS_BUDGET_DENOM: usize = 33;
const CDICT_BLOCKS_CLEAR_DENOM: usize = 6;

pub(crate) unsafe fn segw_dict_uncached(w: &ColSegWriter, c: usize, pct: i32) -> bool {
    let cache = sift_cdict_cache_budget();
    // SAFETY: `w.dict[c]` is valid for STR leaves.
    let d = unsafe { &**w.dict.add(c) };
    let parsed = sift_cdict_parsed_bytes(d.nbytes, d.n);
    let scale = ((w.index_rows as f64) / (w.rows.max(1) as f64)).max(1.0);
    parsed > cache / 2 || (parsed as f64) * scale * 100.0 > (cache as f64) * f64::from(pct)
}

unsafe fn tsig_wanted(w: &ColSegWriter, c: usize) -> bool {
    // SAFETY: `w.dict[c]` is valid.
    let d = unsafe { &**w.dict.add(c) };
    let min_bytes = (f1_limit(c"dict_tsig_min", CDICT_TSIG_MIN_KB).max(0) as usize) * 1024;
    if w.setting < SIFT_COL_FORMAT_PRESENCE || d.nbytes < min_bytes || d.nbytes < 5 * (d.n as usize)
    {
        return false;
    }
    // SAFETY: `w` and `c` are valid.
    unsafe { segw_dict_uncached(w, c, 100) }
}

struct DictPlan {
    extra: Vec<usize>,
    compact: Vec<usize>,
    asked: Vec<bool>,
    budget: usize,
    blocks: bool,
}

unsafe fn serialize_dict(
    w: &mut ColSegWriter,
    c: usize,
    plan: &mut DictPlan,
    one: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    // SAFETY: `w.dform` is null or has `ncols` entries.
    let mut form = if w.dform.is_null() {
        0u32
    } else {
        // SAFETY: pointers and bounds validated by segment writer invariants.
        u32::from(unsafe { *w.dform.add(c) })
    };
    let pol = if w.pol.is_null() {
        ptr::null()
    } else {
        // SAFETY: `c < ncols`.
        unsafe { w.pol.add(c) }
    };
    // SAFETY: `w.dict[c]` is valid.
    let d = unsafe { &mut **w.dict.add(c) };

    if plan.extra[c] != usize::MAX && plan.blocks && !plan.asked[c] {
        // SAFETY: `w` and `c` are valid.
        if plan.extra[c] <= plan.budget || unsafe { tsig_wanted(w, c) } {
            form = DICT_BLOCKS;
            plan.budget -= plan.extra[c].min(plan.budget);
        } else if plan.extra[c] <= plan.compact[c] / CDICT_BLOCKS_CLEAR_DENOM {
            let mut alt = zero_si();
            // SAFETY: initializes `alt` in current context.
            let cur = unsafe { sift_r3_mcxt_current() };
            crate::guard::host_try(|eb| {
                // SAFETY: pointers and bounds validated by segment writer invariants.
                unsafe { sift_r3_si_init(cur, &mut alt, eb) }
            })?;
            // SAFETY: `sift_cdict_serialize` is a Rust FFI helper.
            unsafe {
                sift_cdict_serialize(d, pol, 0, (one as *mut StringInfoDataC).cast());
                sift_cdict_serialize(
                    d,
                    pol,
                    DICT_BLOCKS,
                    (&mut alt as *mut StringInfoDataC).cast(),
                );
            }
            if (alt.len as usize) <= (one.len as usize) + plan.budget {
                plan.budget -= (alt.len as usize).max(one.len as usize) - (one.len as usize);
                // SAFETY: replaces `one` with `alt`.
                unsafe {
                    si_reset((one as *mut StringInfoDataC).cast());
                    let _ = si_append(
                        (one as *mut StringInfoDataC).cast(),
                        core::slice::from_raw_parts(alt.data.cast::<u8>(), alt.len as usize),
                    );
                }
                let fmt = if d.lz4_blocks {
                    SIFT_COL_FORMAT_TSIG
                } else {
                    SIFT_COL_FORMAT_DICTIDX
                };
                w.format = w.format.max(fmt);
            }
            // SAFETY: frees `alt` buffer.
            unsafe { host_free(alt.data.cast()) };
            return Ok(());
        }
    }
    let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
    if form == DICT_BLOCKS
        && !plan.asked[c]
        && w.pagg.dict_hash
        && w.setting >= SIFT_COL_FORMAT_PRESENCE
        && d.n >= min_lookup
    {
        d.hashed = true;
        w.format = w.format.max(SIFT_COL_FORMAT_HASH);
    }
    if form == DICT_BLOCKS {
        w.format = w.format.max(SIFT_COL_FORMAT_DICTIDX);
    }
    // SAFETY: `w` and `c` are valid.
    d.tsig = (form == DICT_BLOCKS || form == DICT_LOOKUP || form == DICT_LOOKUP_COUNT)
        // SAFETY: pointers and bounds validated by segment writer invariants.
        && unsafe { tsig_wanted(w, c) };
    if d.tsig {
        w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
    }
    // SAFETY: `sift_cdict_serialize` is a Rust FFI helper.
    unsafe {
        sift_cdict_serialize(d, pol, form, (one as *mut StringInfoDataC).cast());
    }
    if d.lz4_blocks {
        w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
    }
    Ok(())
}

struct DictSpool {
    mem: Vec<u8>,
    file: *mut HostBufFile,
    limit: usize,
    total: u64,
}

impl DictSpool {
    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        if self.file.is_null() && self.mem.len() + data.len() > self.limit {
            crate::guard::host_try(|eb| {
                // SAFETY: creates a temp BufFile under `SIFT_HOST_TRY`.
                unsafe { sift_host_buffile_create_temp(false, &mut self.file, eb) }
            })?;
            if !self.mem.is_empty() {
                crate::guard::host_try(|eb| {
                    // SAFETY: writes buffered bytes to temp file.
                    unsafe {
                        sift_host_buffile_write(self.file, self.mem.as_ptr(), self.mem.len(), eb)
                    }
                })?;
                self.mem.clear();
            }
        }
        if !self.file.is_null() {
            if !data.is_empty() {
                crate::guard::host_try(|eb| {
                    // SAFETY: writes `data` to temp file.
                    unsafe { sift_host_buffile_write(self.file, data.as_ptr(), data.len(), eb) }
                })?;
            }
        } else {
            self.mem.extend_from_slice(data);
        }
        self.total += data.len() as u64;
        Ok(())
    }

    unsafe fn flush(mut self, sw: *mut c_void) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        if !self.file.is_null() {
            // SAFETY: streams file contents to `sw` and closes it.
            let st = unsafe { sift_r3_sw_write_file(sw, self.file, self.total, &mut eb) };
            let f = self.file;
            self.file = ptr::null_mut();
            // SAFETY: closes temp file even on error.
            unsafe { sift_host_buffile_close(f) };
            check_host_st(st, &eb)?;
        } else if !self.mem.is_empty() {
            // SAFETY: writes buffered bytes to `sw`.
            let st =
                // SAFETY: pointers and bounds validated by segment writer invariants.
                unsafe { sift_r3_sw_write(sw, self.mem.as_ptr().cast(), self.mem.len(), &mut eb) };
            check_host_st(st, &eb)?;
        }
        Ok(())
    }
}

impl Drop for DictSpool {
    fn drop(&mut self) {
        if !self.file.is_null() {
            // SAFETY: closes temp file on early error unwind.
            unsafe { sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
    }
}

pub(crate) unsafe fn segw_write_dicts(
    w: &mut ColSegWriter,
    sec: &mut SiftSectionRefC,
) -> Result<(), SiftError> {
    // SAFETY: `w.schema` and `w.sw` are valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let hdr_bytes_len = 2 * size_of::<u32>() + ncols * size_of::<u64>();
    let mut offs = vec![0u8; hdr_bytes_len];
    offs[0..4].copy_from_slice(&DICTS_MAGIC.to_ne_bytes());
    offs[4..8].copy_from_slice(&(ncols as u32).to_ne_bytes());

    // SAFETY: pads `w.sw` to 8 bytes.
    unsafe { segw_sw_pad8(w.sw) }?;
    // SAFETY: `w.sw` is valid.
    let start_off = unsafe { sift_sw_tell(w.sw) };
    sec.off = start_off;

    let mut plan = DictPlan {
        extra: vec![0; ncols],
        compact: vec![0; ncols],
        asked: vec![false; ncols],
        budget: start_off as usize,
        blocks: w.setting >= SIFT_COL_FORMAT_DICTIDX && !w.inexact,
    };
    let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;

    for c in 0..ncols {
        // SAFETY: `w.dict` has `ncols` entries.
        let dptr = unsafe { *w.dict.add(c) };
        if !dptr.is_null() {
            // SAFETY: `dptr` is valid.
            let uncached = unsafe { segw_dict_uncached(w, c, 100) };
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe {
                (*dptr).scan = w.setting >= SIFT_COL_FORMAT_PRESENCE && uncached;
                (*dptr).leaf1 = (c + 1) as c_int;
            }
        }
    }
    if plan.blocks {
        for c in 0..ncols {
            // SAFETY: `w.dict` has `ncols` entries.
            let dptr = unsafe { *w.dict.add(c) };
            // SAFETY: pointers and bounds validated by segment writer invariants.
            if dptr.is_null() || unsafe { (*dptr).n } < min_lookup {
                plan.extra[c] = usize::MAX;
            } else {
                let pol = if w.pol.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: `c < ncols`.
                    unsafe { w.pol.add(c) }
                };
                // SAFETY: `sift_cdict_blocks_extra` is a Rust FFI helper.
                plan.extra[c] = unsafe { sift_cdict_blocks_extra(dptr, pol, &mut plan.compact[c]) };
            }
            // SAFETY: pointers and bounds validated by segment writer invariants.
            plan.asked[c] = !w.dform.is_null() && unsafe { *w.dform.add(c) } != 0;
            plan.budget += plan.compact[c];
        }
    }
    plan.budget /= CDICT_BLOCKS_BUDGET_DENOM;

    // SAFETY: queries maintenance memory budget.
    let spool_limit = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) } / 4;
    let mut spool = DictSpool {
        mem: Vec::new(),
        file: ptr::null_mut(),
        limit: spool_limit,
        total: 0,
    };
    let mut one = zero_si();
    // SAFETY: initializes `one` in current context.
    let cur = unsafe { sift_r3_mcxt_current() };
    crate::guard::host_try(|eb| {
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe { sift_r3_si_init(cur, &mut one, eb) }
    })?;

    let zeros = [0u8; 8];
    let loop_res = (|| -> Result<(), SiftError> {
        for c in 0..ncols {
            // SAFETY: `w.dict` has `ncols` entries.
            if unsafe { (*w.dict.add(c)).is_null() } {
                continue;
            }
            let rem = (spool.total % 8) as usize;
            if rem != 0 {
                spool.write(&zeros[..(8 - rem)])?;
            }
            let entry_off = (hdr_bytes_len as u64) + spool.total;
            let pos = 8 + c * 8;
            offs[pos..pos + 8].copy_from_slice(&entry_off.to_ne_bytes());
            // SAFETY: resets `one` before serializing next dict.
            unsafe { si_reset((&mut one as *mut StringInfoDataC).cast()) };
            // SAFETY: serializes dict `c` into `one`.
            unsafe { serialize_dict(w, c, &mut plan, &mut one) }?;
            if one.len > 0 {
                // SAFETY: `one.data` has `one.len` bytes.
                let slice =
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    unsafe { core::slice::from_raw_parts(one.data.cast::<u8>(), one.len as usize) };
                spool.write(slice)?;
            }
        }
        Ok(())
    })();
    // SAFETY: frees `one.data`.
    unsafe { host_free(one.data.cast()) };
    loop_res?;

    crate::guard::host_try(|eb| {
        // SAFETY: writes dictionary offset directory and flushes spool to `w.sw`.
        unsafe { sift_r3_sw_write(w.sw, offs.as_ptr().cast(), offs.len(), eb) }
    })?;
    // SAFETY: flushes spool to `w.sw`.
    unsafe { spool.flush(w.sw) }?;
    // SAFETY: pads and writes point directories + global orders.
    unsafe {
        segw_sw_pad8(w.sw)?;
        segw_write_points(w, sec)?;
        sec.len = sift_sw_tell(w.sw) - sec.off;
    }
    Ok(())
}
