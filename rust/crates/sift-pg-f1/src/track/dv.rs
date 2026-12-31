use super::row_changes::{
    DvCutInitC, TrackDirSnap, dv_addr_idx_make, dv_append_many, dv_dir_read, dv_encode_into, dv_init, dv_lock_tomb,
    dv_mem_begin, dv_mem_check, dv_slot_cut_val, dv_stamp_format, dv_test_phase_wait,
};
use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::maint::sift_rs_cseg_find_live;
use crate::table::host_helpers::{host_alloc, host_realloc};
use crate::track::{SIFT_COL_FORMAT_TOMBDV, SIFT_TOMB_DELETE, SiftTombC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostMemCtx, HostRel, HostSlot};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtRef, PgMemCtx};
use sift_pg_col::settings::SIFT_COL_DEAD_SEGMENTS;
const DV_ROW_INSTR: u64 = 31;
const DV_GAIN_INSTR: u64 = 6200;
const DV_MIN_ROWS: u32 = 64;
const MARKS_CHUNK: usize = 8192;
const DV_ROUTE_PROBE: u32 = 256;
#[derive(Debug)]
pub struct SiftColDeadRs {
    index: *mut HostRel,
    log: *mut HostF1Log,
    cxt: Option<PgMemCtx<'static>>,
    xid: u32,
    cid: u32,
    keys: *mut u64,
    n: usize,
    cap: usize,
    flush_at: usize,
    cut_leaf: c_int,
    cut_att: i16,
    cut_def_ptr: *const c_void,
    cut_name: bool,
    cut_value: bool,
    cut_null: bool,
    cut_rows: u32,
    cut_lo: i64,
    cut_hi: i64,
}
struct FoundState<'a> {
    keys: &'a [u64],
    xid: u32,
    cid: u32,
    seg_gen: u64,
    mcxt: McxtRef<'a>,
    slots: *mut SiftTombC,
    nslots: u32,
    capslots: u32,
    resolved: Vec<u64>,
    err: Option<SiftError>,
}
fn u64_lower_bound_from(keys: &[u64], lo: usize, target: u64) -> usize {
    lo + keys[lo..].partition_point(|&k| k < target)
}
unsafe extern "C" fn found_unit_cb(u: u32, rows: *const u32, at: *const u64, nrows: u32, arg: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let f = &mut *arg.cast::<FoundState<'_>>();
            if f.err.is_some() || nrows == 0 {
                return;
            }
            let row_slice = opt_slice(rows, nrows as usize);
            let dv_slots = crate::dml::tomb_dv::sift_dv_count(row_slice, nrows);
            if dv_slots >= nrows {
                return;
            }
            if let Err(e) = dv_encode_into(
                &mut f.slots,
                &mut f.nslots,
                &mut f.capslots,
                f.mcxt,
                f.seg_gen,
                u,
                f.xid,
                f.cid,
                row_slice,
            ) {
                f.err = Some(e);
                return;
            }
            let at_slice = opt_slice(at, nrows as usize);
            let mut k = 0usize;
            for &key in at_slice {
                k = u64_lower_bound_from(f.keys, k, key);
                if k < f.keys.len() && f.keys[k] == key {
                    f.resolved[k / 64] |= 1u64 << (k % 64);
                }
            }
        }
    })
}
impl SiftColDeadRs {
    /// Checked constructor owning a fresh PG memory context for dead-key buffering.
    ///
    /// # Safety
    /// `index` and `log` must stay open and valid until this `SiftColDeadRs` is ended.
    unsafe fn new(index: &HostRel, log: &HostF1Log, init: DvCutInitC, cxt: Option<PgMemCtx<'static>>) -> Self {
        Self {
            index: index.as_ptr(),
            log: log.as_ptr(),
            cxt,
            xid: init.xid,
            cid: init.cid,
            keys: ptr::null_mut(),
            n: 0,
            cap: 0,
            flush_at: (init.flush_at as usize).max(DV_MIN_ROWS as usize),
            cut_leaf: init.cut_leaf,
            cut_att: init.cut_att,
            cut_def_ptr: init.cut_def_ptr(),
            cut_name: init.cut_name,
            cut_value: false,
            cut_null: false,
            cut_rows: 0,
            cut_lo: 0,
            cut_hi: 0,
        }
    }
    fn index(&self) -> &HostRel {
        unsafe { &*self.index }
    }
    fn log(&self) -> &HostF1Log {
        unsafe { &*self.log }
    }
    fn cxt_ref(&self) -> Result<McxtRef<'_>, SiftError> {
        self.cxt.as_ref().map(PgMemCtx::mcxt).ok_or_else(|| SiftError::invariant("missing dead-key memory context"))
    }
    fn keys_slice(&self) -> &[u64] {
        if self.n == 0 || self.keys.is_null() { &[] } else { unsafe { opt_slice(self.keys, self.n) } }
    }
    fn dir_read(&self) -> Result<TrackDirSnap, SiftError> {
        dv_dir_read(self.index(), self.cut_leaf, self.cut_value, self.cut_null, self.cut_lo, self.cut_hi)
    }
    fn append_marks(&self, keys: &[u64]) -> Result<(), SiftError> {
        if keys.is_empty() {
            return Ok(());
        }
        let chunk_len = keys.len().min(MARKS_CHUNK);
        let mut buf = vec![SiftTombC::default(); chunk_len];
        for chunk in keys.chunks(MARKS_CHUNK) {
            for (slot, &key) in buf.iter_mut().zip(chunk) {
                *slot = SiftTombC {
                    key,
                    xid: self.xid,
                    cid: self.cid,
                    succ: 0,
                    kind: SIFT_TOMB_DELETE as u16,
                    flags: 0,
                    seq: 0,
                };
            }
            dv_append_many(self.index(), self.log(), &buf[..chunk.len()])?;
        }
        Ok(())
    }
    fn records_pay(&self) -> Result<bool, SiftError> {
        if (self.n as u32) < DV_MIN_ROWS {
            return Ok(false);
        }
        let dir = self.dir_read()?;
        let rows: u64 =
            dir.segs.iter().filter(|s| s.kind == SIFT_SEG_IMMUTABLE).fold(0u64, |acc, s| acc.saturating_add(s.ndocs));
        let thresh = rows.saturating_mul(DV_ROW_INSTR) / DV_GAIN_INSTR;
        Ok((self.n as u64) >= thresh)
    }
    fn write_records(&self) -> Result<Option<Vec<u64>>, SiftError> {
        let parent_cx = self.cxt_ref()?;
        let tmp_raw: *mut HostMemCtx =
            unsafe { crate::abi::bm::sift_r3_mcxt_create(parent_cx.as_ptr(), c"sift dead addresses lookup", false)? };
        let tmp_guard = unsafe { PgMemCtx::from_owned(tmp_raw) }
            .ok_or_else(|| SiftError::invariant("null dead-address lookup context"))?;
        let tmp_mcxt = tmp_guard.mcxt();
        let _lock = dv_lock_tomb(self.index())?;
        let dir = self.dir_read()?;
        let has_scope = dir.segs.iter().any(|s| s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) != 0);
        let keys = self.keys_slice();
        let nwords = keys.len().div_ceil(64);
        let mut found = FoundState {
            keys,
            xid: self.xid,
            cid: self.cid,
            seg_gen: 0,
            mcxt: tmp_mcxt,
            slots: ptr::null_mut(),
            nslots: 0,
            capslots: 0,
            resolved: vec![0u64; nwords],
            err: None,
        };
        if !has_scope {
            let addr_idx = dv_addr_idx_make(keys, tmp_mcxt)?;
            for s in &dir.segs {
                if s.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                SIFT_COL_DEAD_SEGMENTS.fetch_add(1, Ordering::Relaxed);
                found.seg_gen = s.seg_gen;
                let (find_res, close_res) = unsafe {
                    let seg: *mut SiftColSegmentC = cseg_open_impl(self.index, s.entry_ptr(), tmp_mcxt.as_ptr())?;
                    let fr = host_result!(sift_rs_cseg_find_live(
                        seg,
                        keys.as_ptr(),
                        keys.len() as u32,
                        addr_idx,
                        (found_unit_cb as *const u8).cast(),
                        ptr::from_mut(&mut found).cast(),
                    ));
                    let cr = cseg_close_impl(seg);
                    (fr, cr)
                };
                find_res?;
                close_res?;
                if let Some(e) = found.err.take() {
                    return Err(e);
                }
            }
        }
        dv_test_phase_wait()?;
        if found.nslots > 0 {
            dv_stamp_format(self.index(), self.log(), SIFT_COL_FORMAT_TOMBDV)?;
            let slots = unsafe { opt_slice(found.slots, found.nslots as usize) };
            dv_append_many(self.index(), self.log(), slots)?;
            let mut rest = Vec::with_capacity(keys.len());
            for (i, &k) in keys.iter().enumerate() {
                if ((found.resolved[i / 64] >> (i % 64)) & 1) == 0 {
                    rest.push(k);
                }
            }
            return Ok(Some(rest));
        }
        Ok(None)
    }
    fn flush(&mut self) -> Result<(), SiftError> {
        let mut mt = dv_mem_begin(self.cxt_ref()?)?;
        if self.n == 0 {
            return Ok(());
        }
        let ks = unsafe { crate::guard::opt_slice_mut(self.keys, self.n) };
        ks.sort_unstable();
        let mut w = 1usize;
        for r in 1..ks.len() {
            if ks[r] != ks[w - 1] {
                ks[w] = ks[r];
                w += 1;
            }
        }
        self.n = w;
        if self.records_pay()?
            && let Some(rest) = self.write_records()?
        {
            self.append_marks(&rest)?;
            self.n = 0;
            return dv_mem_check(&mut mt);
        }
        self.append_marks(self.keys_slice())?;
        self.n = 0;
        dv_mem_check(&mut mt)
    }
    fn note_row(&mut self, old: &HostSlot, upto: i16) -> Result<(), SiftError> {
        if self.cut_leaf < 0 {
            return Ok(());
        }
        if let Some(val) = unsafe { dv_slot_cut_val(old, upto, self.cut_att, self.cut_def_ptr, self.cut_name)? } {
            if self.cut_value {
                self.cut_lo = self.cut_lo.min(val);
                self.cut_hi = self.cut_hi.max(val);
            } else {
                self.cut_lo = val;
                self.cut_hi = val;
                self.cut_value = true;
            }
        } else {
            self.cut_null = true;
        }
        self.cut_rows += 1;
        if self.cut_rows == DV_ROUTE_PROBE {
            let dir = self.dir_read()?;
            if !dir.partial {
                self.cut_leaf = -1;
            }
        }
        Ok(())
    }
    fn add_key(&mut self, key: u64) -> Result<(), SiftError> {
        if self.n >= self.flush_at {
            self.flush()?;
        }
        if self.n == self.cap {
            let cxt = self.cxt_ref()?;
            let mut mt = dv_mem_begin(cxt)?;
            let new_cap = (self.cap * 2).max(1024).min(self.flush_at);
            let bytes = new_cap * size_of::<u64>();
            self.keys = unsafe {
                if self.keys.is_null() {
                    host_alloc(cxt.as_ptr(), bytes, 8, false).cast::<u64>()
                } else {
                    host_realloc(self.keys.cast(), bytes).cast::<u64>()
                }
            };
            self.cap = new_cap;
            dv_mem_check(&mut mt)?;
        }
        unsafe { *self.keys.add(self.n) = key };
        self.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dead_begin(
    index: *mut HostRel,
    log: *mut HostF1Log,
    old_rel: *mut HostRel,
    out: &mut *mut SiftColDeadRs,
) -> Result<(), SiftError> {
    unsafe {
        let idx_r = index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?;
        let log_r = log.as_ref().ok_or_else(|| SiftError::invalid("null log"))?;
        let old_r = old_rel.as_ref().ok_or_else(|| SiftError::invalid("null old_rel"))?;
        let init = dv_init(idx_r, old_r)?;
        let cxt_raw = crate::abi::bm::sift_r3_mcxt_create(
            sift_pg_agg_exec::sift_host_current_mcxt(),
            c"sift dead addresses",
            false,
        )?;
        let state = Box::new(SiftColDeadRs::new(idx_r, log_r, init, PgMemCtx::from_owned(cxt_raw)));
        *out = Box::into_raw(state);
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dead_note_row(d: *mut SiftColDeadRs, old: *mut HostSlot, upto: i16) -> Result<(), SiftError> {
    let (Some(st), Some(slot)) = (unsafe { (d.as_mut(), old.as_ref()) }) else {
        return Ok(());
    };
    st.note_row(slot, upto)
}
pub unsafe fn sift_rs_col_dead_add(d: *mut SiftColDeadRs, key: u64) -> Result<(), SiftError> {
    let st = unsafe { d.as_mut() }.ok_or_else(|| SiftError::invalid("null SiftColDeadRs"))?;
    st.add_key(key)
}
pub unsafe fn sift_rs_col_dead_end(d: *mut SiftColDeadRs) -> Result<(), SiftError> {
    let Some(mut boxed) = (unsafe { sift_pg_base::guard::take_raw_box(d) }) else {
        return Ok(());
    };
    boxed.flush()
}
