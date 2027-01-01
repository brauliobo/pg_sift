use crate::abi::bm::{
    DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT, DICTS_MAGIC, SIFT_BUDGET_MAINT_MEM, SIFT_COL_FORMAT_DICTIDX,
    SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TSIG, SiftSectionRefC, sift_r3_mcxt_current,
    sift_r3_si_init, sift_r3_sw_write,
};
use crate::c::{sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_mem_budget_bytes};
use crate::common::zero_si;
use crate::core::f1_limit;
use crate::host::{sift_cdict_cache_budget, sift_cdict_parsed_bytes};
use crate::seg_write::points::segw_write_points;
use crate::seg_write::types::sift_colw_bytes;
use crate::seg_write::{CDICT_LOOKUP_MIN, ColSegWriter, segw_sw_pad8};
use crate::table::col::dict_ser::{sift_cdict_blocks_extra, sift_cdict_serialize};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::host_helpers::{host_free, si_append, si_reset};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostBufFile;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::host_result;
const CDICT_TSIG_MIN_KB: i64 = 1024;
const CDICT_BLOCKS_BUDGET_DENOM: usize = 33;
const CDICT_BLOCKS_CLEAR_DENOM: usize = 6;
pub(crate) fn segw_dict_uncached(w: &ColSegWriter, c: usize, pct: i32) -> bool {
    let cache = sift_cdict_cache_budget();
    let Some(d) = w.dictionary(c) else { return false };
    let parsed = sift_cdict_parsed_bytes(d.nbytes, d.n);
    let scale = ((w.index_rows as f64) / (w.rows.max(1) as f64)).max(1.0);
    parsed > cache / 2 || (parsed as f64) * scale * 100.0 > (cache as f64) * f64::from(pct)
}
fn tsig_wanted(w: &ColSegWriter, c: usize) -> bool {
    let Some(d) = w.dictionary(c) else { return false };
    let min_bytes = (f1_limit(c"dict_tsig_min", CDICT_TSIG_MIN_KB).max(0) as usize) * 1024;
    if w.setting < SIFT_COL_FORMAT_PRESENCE as u8 || d.nbytes < min_bytes || d.nbytes < 5 * (d.n as usize) {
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
    unsafe {
        let mut form = if w.dform.is_empty() { 0u32 } else { u32::from(w.dform[c]) };
        let pol = w.policy(c).map_or(ptr::null(), ptr::from_ref);
        let d = w.dict[c].ok_or_else(|| SiftError::invariant("missing column dictionary"))?.as_mut();
        if plan.extra[c] != usize::MAX && plan.blocks && !plan.asked[c] {
            if plan.extra[c] <= plan.budget || tsig_wanted(w, c) {
                form = DICT_BLOCKS;
                plan.budget -= plan.extra[c].min(plan.budget);
            } else if plan.extra[c] <= plan.compact[c] / CDICT_BLOCKS_CLEAR_DENOM {
                let mut alt = zero_si();
                let cur = sift_r3_mcxt_current();
                sift_r3_si_init(sift_pg_base::pg::context(cur), &mut alt)?;
                sift_cdict_serialize(d, pol.as_ref(), 0, one)?;
                sift_cdict_serialize(d, pol.as_ref(), DICT_BLOCKS, &mut alt)?;
                if (alt.len as usize) <= (one.len as usize) + plan.budget {
                    plan.budget -= (alt.len as usize).max(one.len as usize) - (one.len as usize);
                    si_reset(core::ptr::from_mut(one).cast());
                    si_append(
                        core::ptr::from_mut(one).cast(),
                        crate::guard::opt_slice(alt.data.cast::<u8>(), alt.len.max(0) as usize),
                    )?;
                    let fmt = if d.lz4_blocks { SIFT_COL_FORMAT_TSIG } else { SIFT_COL_FORMAT_DICTIDX };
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
        d.tsig = (form == DICT_BLOCKS || form == DICT_LOOKUP || form == DICT_LOOKUP_COUNT) && tsig_wanted(w, c);
        if d.tsig {
            w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
        }
        sift_cdict_serialize(d, pol.as_ref(), form, one)?;
        if d.lz4_blocks {
            w.format = w.format.max(SIFT_COL_FORMAT_TSIG);
        }
        Ok(())
    }
}
struct DictSpool {
    mem: Vec<u8>,
    file: Option<ptr::NonNull<HostBufFile>>,
    limit: usize,
    total: u64,
}
impl DictSpool {
    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        unsafe {
            if self.file.is_none() && self.mem.len() + data.len() > self.limit {
                let mut raw = ptr::null_mut();
                host_result!(sift_host_buffile_create_temp(false, &mut raw))?;
                self.file =
                    Some(ptr::NonNull::new(raw).ok_or_else(|| SiftError::invariant("missing dictionary spool"))?);
                if !self.mem.is_empty() {
                    sift_pg_base::c::buffile_write(raw, self.mem.as_ptr(), self.mem.len())?;
                    self.mem.clear();
                }
            }
            if let Some(file) = self.file {
                if !data.is_empty() {
                    sift_pg_base::c::buffile_write(file.as_ptr(), data.as_ptr(), data.len())?;
                }
            } else {
                self.mem.extend_from_slice(data);
            }
            self.total += data.len() as u64;
            Ok(())
        }
    }
    unsafe fn flush(self, sw: &mut CStreamWriter) -> Result<(), SiftError> {
        unsafe {
            if let Some(file) = self.file {
                let st = crate::leaf::pg::sw_write_file(ptr::from_mut(sw).cast(), file.as_ptr(), self.total);
                st?;
            } else if !self.mem.is_empty() {
                sift_r3_sw_write(sw, &self.mem)?;
            }
            Ok(())
        }
    }
}
impl Drop for DictSpool {
    fn drop(&mut self) {
        if let Some(file) = self.file {
            unsafe { sift_host_buffile_close(file.as_ptr()) };
        }
    }
}
pub(crate) fn segw_write_dicts(w: &mut ColSegWriter, sec: &mut SiftSectionRefC) -> Result<(), SiftError> {
    unsafe {
        let ncols = w.schema.ncols();
        let hdr_bytes_len = 2 * size_of::<u32>() + ncols * size_of::<u64>();
        let mut offs = vec![0u8; hdr_bytes_len];
        offs[0..4].copy_from_slice(&DICTS_MAGIC.to_ne_bytes());
        offs[4..8].copy_from_slice(&(ncols as u32).to_ne_bytes());
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        let start_off = sift_colw_bytes(w);
        sec.off = start_off;
        let mut plan = DictPlan {
            extra: vec![0; ncols],
            compact: vec![0; ncols],
            asked: vec![false; ncols],
            budget: start_off as usize,
            blocks: w.setting >= SIFT_COL_FORMAT_DICTIDX && !w.inexact,
        };
        let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
        for (c, &dptr) in w.dict.as_slice().iter().enumerate() {
            if let Some(mut dptr) = dptr {
                let uncached = segw_dict_uncached(w, c, 100);
                dptr.as_mut().scan = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && uncached;
                dptr.as_mut().leaf1 = (c + 1) as i32;
            }
        }
        if plan.blocks {
            for (c, &dptr) in w.dict.as_slice().iter().enumerate() {
                let Some(dptr) = dptr else { continue };
                if dptr.as_ref().n < min_lookup {
                    plan.extra[c] = usize::MAX;
                } else {
                    let pol = w.policy(c).map_or(ptr::null(), ptr::from_ref);
                    (plan.extra[c], plan.compact[c]) = sift_cdict_blocks_extra(dptr.as_ref(), pol.as_ref());
                }
                plan.asked[c] = !w.dform.is_empty() && w.dform[c] != 0;
                plan.budget += plan.compact[c];
            }
        }
        plan.budget /= CDICT_BLOCKS_BUDGET_DENOM;
        let spool_limit = sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) / 4;
        let mut spool = DictSpool { mem: Vec::new(), file: None, limit: spool_limit, total: 0 };
        let mut one = zero_si();
        let cur = sift_r3_mcxt_current();
        sift_r3_si_init(sift_pg_base::pg::context(cur), &mut one)?;
        let zeros = [0u8; 8];
        let loop_res = (|| -> Result<(), SiftError> {
            for c in 0..ncols {
                if w.dict[c].is_none() {
                    continue;
                }
                let rem = (spool.total % 8) as usize;
                if rem != 0 {
                    spool.write(&zeros[..(8 - rem)])?;
                }
                let (entry_off, pos) = ((hdr_bytes_len as u64) + spool.total, 8 + c * 8);
                offs[pos..pos + 8].copy_from_slice(&entry_off.to_ne_bytes());
                si_reset((&raw mut one).cast());
                serialize_dict(w, c, &mut plan, &mut one)?;
                if one.len > 0 {
                    let slice = crate::guard::opt_slice(one.data.cast::<u8>(), one.len.max(0) as usize);
                    spool.write(slice)?;
                }
            }
            Ok(())
        })();
        host_free(one.data);
        loop_res?;
        sift_r3_sw_write(&mut *w.sw.as_ptr(), &offs)?;
        spool.flush(&mut *w.sw.as_ptr())?;
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        segw_write_points(w, sec)?;
        sec.len = sift_colw_bytes(w) - sec.off;
        Ok(())
    }
}
