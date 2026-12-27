//! Dictionary planning, spooling, and serialization for Format 1 segment writer
//! (`seg_write/dict.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostBufFile, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::bm::{
    DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT, DICTS_MAGIC, SIFT_BUDGET_MAINT_MEM,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TSIG,
    SiftSectionRefC, sift_r3_mcxt_current, sift_r3_si_init, sift_r3_sw_write,
    sift_r3_sw_write_file, sift_sw_tell,
};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_mem_budget_bytes,
};
use crate::common::{check_host_st, zero_si};
use crate::core::f1_limit;
use crate::host::{sift_cdict_cache_budget, sift_cdict_parsed_bytes};
use crate::seg_write::points::segw_write_points;
use crate::seg_write::{CDICT_LOOKUP_MIN, ColSegWriter, segw_sw_pad8};
use crate::table::col::dict_ser::{sift_cdict_blocks_extra, sift_cdict_serialize};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::host_helpers::{host_free, si_append, si_reset};

const CDICT_TSIG_MIN_KB: i64 = 1024;
const CDICT_BLOCKS_BUDGET_DENOM: usize = 33;
const CDICT_BLOCKS_CLEAR_DENOM: usize = 6;

pub(crate) fn segw_dict_uncached(w: &ColSegWriter, c: usize, pct: i32) -> bool {
    let cache = sift_cdict_cache_budget();
    // SAFETY: `w.dict[c]` is valid for STR leaves.
    let d = unsafe { &**w.dict.add(c) };
    let parsed = sift_cdict_parsed_bytes(d.nbytes, d.n);
    let scale = ((w.index_rows as f64) / (w.rows.max(1) as f64)).max(1.0);
    parsed > cache / 2 || (parsed as f64) * scale * 100.0 > (cache as f64) * f64::from(pct)
}

fn tsig_wanted(w: &ColSegWriter, c: usize) -> bool {
    // SAFETY: `w.dict[c]` is valid.
    let d = unsafe { &**w.dict.add(c) };
    let min_bytes = (f1_limit(c"dict_tsig_min", CDICT_TSIG_MIN_KB).max(0) as usize) * 1024;
    if w.setting < SIFT_COL_FORMAT_PRESENCE as u8
        || d.nbytes < min_bytes
        || d.nbytes < 5 * (d.n as usize)
    {
        return false;
    }
    segw_dict_uncached(w, c, 100)
}

struct DictPlan {
    extra: Vec<usize>,
    compact: Vec<usize>,
    asked: Vec<bool>,
    budget: usize,
    blocks: bool,
}

fn serialize_dict(
    w: &mut ColSegWriter,
    c: usize,
    plan: &mut DictPlan,
    one: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut form = if w.dform.is_null() {
            0u32
        } else {
            u32::from(*w.dform.add(c))
        };
        let pol = if w.pol.is_null() {
            ptr::null()
        } else {
            w.pol.add(c)
        };
        let d = &mut **w.dict.add(c);

        if plan.extra[c] != usize::MAX && plan.blocks && !plan.asked[c] {
            if plan.extra[c] <= plan.budget || tsig_wanted(w, c) {
                form = DICT_BLOCKS;
                plan.budget -= plan.extra[c].min(plan.budget);
            } else if plan.extra[c] <= plan.compact[c] / CDICT_BLOCKS_CLEAR_DENOM {
                let mut alt = zero_si();
                let cur = sift_r3_mcxt_current();
                sift_r3_si_init(cur, &mut alt)?;

                sift_cdict_serialize(d, pol, 0, core::ptr::from_mut(one).cast());
                sift_cdict_serialize(d, pol, DICT_BLOCKS, (&raw mut alt).cast());

                if (alt.len as usize) <= (one.len as usize) + plan.budget {
                    plan.budget -= (alt.len as usize).max(one.len as usize) - (one.len as usize);

                    si_reset(core::ptr::from_mut(one).cast());
                    let _ = si_append(
                        core::ptr::from_mut(one).cast(),
                        core::slice::from_raw_parts(alt.data.cast::<u8>(), alt.len as usize),
                    );

                    let fmt = if d.lz4_blocks {
                        SIFT_COL_FORMAT_TSIG
                    } else {
                        SIFT_COL_FORMAT_DICTIDX
                    };
                    w.format = w.format.max(fmt);
                }
                host_free(alt.data);
                return Ok(());
            }
        }
        let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
        if form == DICT_BLOCKS
            && !plan.asked[c]
            && w.pagg.dict_hash
            && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8
            && d.n >= min_lookup
        {
            d.hashed = true;
            w.format = w.format.max(SIFT_COL_FORMAT_HASH);
        }
        if form == DICT_BLOCKS {
            w.format = w.format.max(SIFT_COL_FORMAT_DICTIDX);
        }
        d.tsig = (form == DICT_BLOCKS || form == DICT_LOOKUP || form == DICT_LOOKUP_COUNT)
            && tsig_wanted(w, c);
        if d.tsig {
            w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
        }

        sift_cdict_serialize(d, pol, form, core::ptr::from_mut(one).cast());

        if d.lz4_blocks {
            w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
        }
        Ok(())
    }
}

struct DictSpool {
    mem: Vec<u8>,
    file: *mut HostBufFile,
    limit: usize,
    total: u64,
}

impl DictSpool {
    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            if self.file.is_null() && self.mem.len() + data.len() > self.limit {
                host_result!(sift_host_buffile_create_temp(false, &mut self.file))?;
                if !self.mem.is_empty() {
                    sift_pg_base::c_host::buffile_write(
                        self.file,
                        self.mem.as_ptr(),
                        self.mem.len(),
                    )?;
                    self.mem.clear();
                }
            }
            if !self.file.is_null() {
                if !data.is_empty() {
                    sift_pg_base::c_host::buffile_write(self.file, data.as_ptr(), data.len())?;
                }
            } else {
                self.mem.extend_from_slice(data);
            }
            self.total += data.len() as u64;
            Ok(())
        }
    }

    unsafe fn flush(mut self, sw: *mut c_void) -> Result<(), SiftError> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut eb = SiftErrBuf::zeroed();
            if !self.file.is_null() {
                let st = sift_r3_sw_write_file(sw, self.file, self.total, &mut eb);
                let f = self.file;
                self.file = ptr::null_mut();
                sift_host_buffile_close(f);
                check_host_st(st, &eb)?;
            } else if !self.mem.is_empty() {
                sift_r3_sw_write(sw, self.mem.as_ptr().cast(), self.mem.len())?;
            }
            Ok(())
        }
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

pub(crate) fn segw_write_dicts(
    w: &mut ColSegWriter,
    sec: &mut SiftSectionRefC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncols = (*w.schema).ncols as usize;
        let hdr_bytes_len = 2 * size_of::<u32>() + ncols * size_of::<u64>();
        let mut offs = vec![0u8; hdr_bytes_len];
        offs[0..4].copy_from_slice(&DICTS_MAGIC.to_ne_bytes());
        offs[4..8].copy_from_slice(&(ncols as u32).to_ne_bytes());

        segw_sw_pad8(w.sw)?;
        let start_off = sift_sw_tell(w.sw);
        sec.off = start_off;

        let mut plan = DictPlan {
            extra: vec![0; ncols],
            compact: vec![0; ncols],
            asked: vec![false; ncols],
            budget: start_off as usize,
            blocks: w.setting >= SIFT_COL_FORMAT_DICTIDX && !w.inexact,
        };
        let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;

        for (c, &dptr) in sift_pg_base::guard::opt_slice(w.dict, ncols)
            .iter()
            .enumerate()
        {
            if !dptr.is_null() {
                let uncached = segw_dict_uncached(w, c, 100);

                (*dptr).scan = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && uncached;
                (*dptr).leaf1 = (c + 1) as c_int;
            }
        }
        if plan.blocks {
            for (c, &dptr) in sift_pg_base::guard::opt_slice(w.dict, ncols)
                .iter()
                .enumerate()
            {
                if dptr.is_null() || (*dptr).n < min_lookup {
                    plan.extra[c] = usize::MAX;
                } else {
                    let pol = if w.pol.is_null() {
                        ptr::null()
                    } else {
                        w.pol.add(c)
                    };
                    plan.extra[c] = sift_cdict_blocks_extra(dptr, pol, &mut plan.compact[c]);
                }
                plan.asked[c] = !w.dform.is_null() && *w.dform.add(c) != 0;
                plan.budget += plan.compact[c];
            }
        }
        plan.budget /= CDICT_BLOCKS_BUDGET_DENOM;

        let spool_limit = sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) / 4;
        let mut spool = DictSpool {
            mem: Vec::new(),
            file: ptr::null_mut(),
            limit: spool_limit,
            total: 0,
        };
        let mut one = zero_si();
        let cur = sift_r3_mcxt_current();
        sift_r3_si_init(cur, &mut one)?;

        let zeros = [0u8; 8];
        let loop_res = (|| -> Result<(), SiftError> {
            for c in 0..ncols {
                if (*w.dict.add(c)).is_null() {
                    continue;
                }
                let rem = (spool.total % 8) as usize;
                if rem != 0 {
                    spool.write(&zeros[..(8 - rem)])?;
                }
                let entry_off = (hdr_bytes_len as u64) + spool.total;
                let pos = 8 + c * 8;
                offs[pos..pos + 8].copy_from_slice(&entry_off.to_ne_bytes());
                si_reset((&raw mut one).cast());
                serialize_dict(w, c, &mut plan, &mut one)?;
                if one.len > 0 {
                    let slice =
                        core::slice::from_raw_parts(one.data.cast::<u8>(), one.len as usize);
                    spool.write(slice)?;
                }
            }
            Ok(())
        })();
        host_free(one.data);
        loop_res?;

        sift_r3_sw_write(w.sw, offs.as_ptr().cast(), offs.len())?;
        spool.flush(w.sw)?;

        segw_sw_pad8(w.sw)?;
        segw_write_points(w, sec)?;
        sec.len = sift_sw_tell(w.sw) - sec.off;

        Ok(())
    }
}
