use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, SiftMemTrackerC};
use crate::bm25::SiftSegEntry;
use crate::common::check_host_st;
use crate::common::host_out;
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::maint::sift_rs_cseg_find_live;
use crate::table::host_helpers::{host_alloc, host_realloc};
use crate::track::{SIFT_COL_FORMAT_TOMBDV, SIFT_TOMB_DELETE, SiftTombC, TrackSegInfoC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostF1Log, HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_col::settings::SIFT_COL_DEAD_SEGMENTS;
const DV_ROW_INSTR: u64 = 31;
const DV_GAIN_INSTR: u64 = 6200;
const DV_MIN_ROWS: u32 = 64;
const MARKS_CHUNK: usize = 8192;
const DV_ROUTE_PROBE: u32 = 256;
#[derive(Copy, Clone, Debug, Default)]
pub struct DvCutInitC {
    pub flush_at: u32,
    pub xid: u32,
    pub cid: u32,
    pub cut_leaf: c_int,
    pub cut_att: i16,
    pub cut_name: bool,
    pub _pad: u8,
    pub cut_def_ptr: *const c_void,
}
use super::transaction_hooks::{
    SiftR3DvDirReadArgs, SiftR3DvEncodeIntoArgs, SiftR3DvSlotCutValArgs, sift_r3_dv_addr_idx_make,
    sift_r3_dv_append_many, sift_r3_dv_dir_free, sift_r3_dv_dir_read, sift_r3_dv_encode_into,
    sift_r3_dv_init, sift_r3_dv_lock_tomb, sift_r3_dv_mem_begin, sift_r3_dv_mem_check,
    sift_r3_dv_slot_cut_val, sift_r3_dv_stamp_format, sift_r3_dv_test_phase_wait,
};
#[derive(Debug)]
pub struct SiftColDeadRs {
    index: *mut HostRel,
    log: *mut HostF1Log,
    cxt: *mut HostMemCtx,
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
    mcxt: *mut HostMemCtx,
    slots: *mut SiftTombC,
    nslots: u32,
    capslots: u32,
    resolved: Vec<u64>,
    err: Option<SiftError>,
}
fn u64_lower_bound_from(keys: &[u64], mut lo: usize, target: u64) -> usize {
    let mut hi = keys.len();
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        if keys[mid] < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}
unsafe extern "C" fn found_unit_cb(
    u: u32,
    rows: *const u32,
    at: *const u64,
    nrows: u32,
    arg: *mut c_void,
) {
    unsafe {
        let f = &mut *(arg as *mut FoundState<'_>);
        if f.err.is_some() || nrows == 0 {
            return;
        }
        let dv_slots = crate::dml::tomb_dv::sift_dv_count(opt_slice(rows, nrows as usize), nrows);
        if dv_slots >= nrows {
            return;
        }
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_dv_encode_into(SiftR3DvEncodeIntoArgs {
            slots_ptr: &mut f.slots,
            nslots: &mut f.nslots,
            capslots: &mut f.capslots,
            mcxt: f.mcxt,
            seg_gen: f.seg_gen,
            unit: u,
            xid: f.xid,
            cid: f.cid,
            rows,
            nrows,
            _eb: &mut eb,
        });
        if let Err(e) = check_host_st(st, &eb) {
            f.err = Some(e);
            return;
        }
        let at_slice = core::slice::from_raw_parts(at, nrows as usize);
        let mut k = 0usize;
        for &key in at_slice {
            k = u64_lower_bound_from(f.keys, k, key);
            if k < f.keys.len() && f.keys[k] == key {
                f.resolved[k / 64] |= 1u64 << (k % 64);
            }
        }
    }
}
impl SiftColDeadRs {
    fn keys_slice(&self) -> &[u64] {
        if self.n == 0 || self.keys.is_null() {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.keys, self.n) }
        }
    }
    fn dir_read(&self) -> Result<(*mut c_void, bool, *mut TrackSegInfoC, usize), SiftError> {
        let mut snap = ptr::null_mut();
        let mut partial = false;
        let mut segs = ptr::null_mut();
        let nsegs: c_int = host_out(0, |output, err| unsafe {
            sift_r3_dv_dir_read(SiftR3DvDirReadArgs {
                index: self.index,
                cut_leaf: self.cut_leaf,
                has_val: self.cut_value,
                has_null: self.cut_null,
                lo: self.cut_lo,
                hi: self.cut_hi,
                out_snap: &mut snap,
                out_partial: &mut partial,
                out_segs: &mut segs,
                out_nsegs: output,
                eb: err,
            })
        })?;
        Ok((snap, partial, segs, nsegs.max(0) as usize))
    }
    fn append_marks(&self, keys: &[u64]) -> Result<(), SiftError> {
        if keys.is_empty() {
            return Ok(());
        }
        let chunk_len = keys.len().min(MARKS_CHUNK);
        let mut buf = vec![SiftTombC::default(); chunk_len];
        let mut done = 0usize;
        while done < keys.len() {
            let k = (keys.len() - done).min(MARKS_CHUNK);
            for i in 0..k {
                buf[i] = SiftTombC {
                    key: keys[done + i],
                    xid: self.xid,
                    cid: self.cid,
                    succ: 0,
                    kind: SIFT_TOMB_DELETE as u16,
                    flags: 0,
                    seq: 0,
                };
            }
            unsafe { sift_r3_dv_append_many(self.index, self.log, buf.as_ptr(), k as i32) }?;
            done += k;
        }
        Ok(())
    }
    fn records_pay(&self) -> Result<bool, SiftError> {
        if (self.n as u32) < DV_MIN_ROWS {
            return Ok(false);
        }
        let (snap, _partial, segs, nsegs) = self.dir_read()?;
        let mut rows: u64 = 0;
        if !segs.is_null() {
            let slice = unsafe { core::slice::from_raw_parts(segs, nsegs) };
            for s in slice {
                if s.kind == SIFT_SEG_IMMUTABLE {
                    rows = rows.saturating_add(s.ndocs);
                }
            }
        }
        unsafe { sift_r3_dv_dir_free(snap, segs) };
        let thresh = rows.saturating_mul(DV_ROW_INSTR) / DV_GAIN_INSTR;
        Ok((self.n as u64) >= thresh)
    }
    fn write_records(&self) -> Result<Option<Vec<u64>>, SiftError> {
        let tmp_mcxt: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| unsafe {
            crate::abi::bm::sift_r3_mcxt_create(
                self.cxt,
                c"sift dead addresses lookup".as_ptr(),
                false,
                output,
                err,
            )
        })?;
        let mut locked = false;
        let mut snap_out: *mut sift_abi::HostSnap = ptr::null_mut();
        let mut segs_out: *mut TrackSegInfoC = ptr::null_mut();
        let res: Result<Option<Vec<u64>>, SiftError> = (|| {
            unsafe { host_result!(sift_r3_dv_lock_tomb(self.index, true)) }?;
            locked = true;
            let (snap, _partial, segs, nsegs) = self.dir_read()?;
            snap_out = snap.cast();
            segs_out = segs;
            let seg_slice = if segs.is_null() {
                &[][..]
            } else {
                unsafe { core::slice::from_raw_parts(segs, nsegs) }
            };
            let has_scope = seg_slice
                .iter()
                .any(|s| s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) != 0);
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
                let addr_idx = unsafe {
                    sift_r3_dv_addr_idx_make(keys.as_ptr(), keys.len() as u32, tmp_mcxt)
                }?;
                for s in seg_slice {
                    if s.kind != SIFT_SEG_IMMUTABLE {
                        continue;
                    }
                    let seg: *mut SiftColSegmentC = unsafe {
                        cseg_open_impl(self.index, s.entry_ptr.cast::<SiftSegEntry>(), tmp_mcxt)?
                    };
                    SIFT_COL_DEAD_SEGMENTS.fetch_add(1, Ordering::Relaxed);
                    found.seg_gen = s.seg_gen;
                    let mut eb_fl = SiftErrBuf::default();
                    let fl_st = unsafe {
                        sift_rs_cseg_find_live(
                            seg,
                            keys.as_ptr(),
                            keys.len() as u32,
                            addr_idx,
                            found_unit_cb as *const c_void,
                            (&mut found as *mut FoundState<'_>).cast::<c_void>(),
                            &mut eb_fl,
                        )
                    };
                    let find_res = check_host_st(fl_st, &eb_fl);
                    let close_res = unsafe { cseg_close_impl(seg) };
                    find_res?;
                    close_res?;
                    if let Some(e) = found.err.take() {
                        return Err(e);
                    }
                }
            }
            unsafe { host_result!(sift_r3_dv_test_phase_wait()) }?;
            if found.nslots > 0 {
                unsafe {
                    sift_pg_base::host_result!(sift_r3_dv_stamp_format(
                        self.index,
                        self.log,
                        SIFT_COL_FORMAT_TOMBDV
                    ))
                }?;
                unsafe {
                    sift_r3_dv_append_many(self.index, self.log, found.slots, found.nslots as i32)
                }?;
                let mut rest = Vec::with_capacity(keys.len());
                for (i, &k) in keys.iter().enumerate() {
                    if ((found.resolved[i / 64] >> (i % 64)) & 1) == 0 {
                        rest.push(k);
                    }
                }
                return Ok(Some(rest));
            }
            Ok(None)
        })();
        if locked {
            let mut eb_u = SiftErrBuf::default();
            let _ = unsafe { sift_r3_dv_lock_tomb(self.index, false, &mut eb_u) };
        }
        if !snap_out.is_null() || !segs_out.is_null() {
            unsafe { sift_r3_dv_dir_free(snap_out.cast(), segs_out) };
        }
        if !tmp_mcxt.is_null() {
            unsafe { crate::execution_kernels::sift_r3_mcxt_delete(tmp_mcxt) };
        }
        res
    }
    fn flush(&mut self) -> Result<(), SiftError> {
        unsafe {
            let mut mt = host_out(SiftMemTrackerC::default(), |output, heb| {
                sift_r3_dv_mem_begin(output, self.cxt, heb)
            })?;
            if self.n == 0 {
                return Ok(());
            }
            let ks = core::slice::from_raw_parts_mut(self.keys, self.n);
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
                host_result!(sift_r3_dv_mem_check(&mut mt))?;
                return Ok(());
            }
            self.append_marks(self.keys_slice())?;
            self.n = 0;
            host_result!(sift_r3_dv_mem_check(&mut mt))?;
            Ok(())
        }
    }
}
pub unsafe fn sift_rs_col_dead_begin(
    index: *mut HostRel,
    log: *mut HostF1Log,
    old_rel: *mut c_void,
    out: &mut *mut SiftColDeadRs,
) -> Result<(), SiftError> {
    unsafe {
        let init = host_out(DvCutInitC::default(), |output, err| {
            sift_r3_dv_init(index, old_rel, output, err)
        })?;
        let cxt = host_out(ptr::null_mut(), |output, heb| {
            let cur = sift_pg_agg_exec::sift_host_current_mcxt();
            crate::abi::bm::sift_r3_mcxt_create(
                cur,
                c"sift dead addresses".as_ptr(),
                false,
                output,
                heb,
            )
        })?;
        let state = Box::new(SiftColDeadRs {
            index,
            log,
            cxt,
            xid: init.xid,
            cid: init.cid,
            keys: ptr::null_mut(),
            n: 0,
            cap: 0,
            flush_at: (init.flush_at as usize).max(DV_MIN_ROWS as usize),
            cut_leaf: init.cut_leaf,
            cut_att: init.cut_att,
            cut_def_ptr: init.cut_def_ptr,
            cut_name: init.cut_name,
            cut_value: false,
            cut_null: false,
            cut_rows: 0,
            cut_lo: 0,
            cut_hi: 0,
        });
        *out = Box::into_raw(state);
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dead_note_row(
    d: *mut SiftColDeadRs,
    old: *mut c_void,
    upto: i16,
) -> Result<(), SiftError> {
    unsafe {
        if d.is_null() {
            return Ok(());
        }
        let st = &mut *d;
        if st.cut_leaf < 0 {
            return Ok(());
        }
        let mut isnull = false;
        let val: i64 = host_out(0, |output, err| {
            sift_r3_dv_slot_cut_val(SiftR3DvSlotCutValArgs {
                slot: old.cast(),
                upto,
                cut_att: st.cut_att,
                cut_def: st.cut_def_ptr,
                cut_name: st.cut_name,
                out_isnull: &mut isnull,
                out_val: output,
                eb: err,
            })
        })?;
        if isnull {
            st.cut_null = true;
        } else {
            if st.cut_value {
                st.cut_lo = st.cut_lo.min(val);
                st.cut_hi = st.cut_hi.max(val);
            } else {
                st.cut_lo = val;
                st.cut_hi = val;
                st.cut_value = true;
            }
        }
        st.cut_rows += 1;
        if st.cut_rows == DV_ROUTE_PROBE {
            let (snap, partial, segs, _nsegs) = st.dir_read()?;
            if !partial {
                st.cut_leaf = -1;
            }
            sift_r3_dv_dir_free(snap, segs);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dead_add(d: *mut SiftColDeadRs, key: u64) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *d;
        if st.n >= st.flush_at {
            st.flush()?;
        }
        if st.n == st.cap {
            let mut mt = host_out(SiftMemTrackerC::default(), |output, heb| {
                sift_r3_dv_mem_begin(output, st.cxt, heb)
            })?;
            let new_cap = (st.cap * 2).max(1024).min(st.flush_at);
            let bytes = new_cap * size_of::<u64>();
            st.keys = if st.keys.is_null() {
                host_alloc(st.cxt, bytes, 8, false).cast::<u64>()
            } else {
                host_realloc(st.keys.cast(), bytes).cast::<u64>()
            };
            st.cap = new_cap;
            host_result!(sift_r3_dv_mem_check(&mut mt))?;
        }
        *st.keys.add(st.n) = key;
        st.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dead_end(d: *mut SiftColDeadRs) -> Result<(), SiftError> {
    unsafe {
        if d.is_null() {
            return Ok(());
        }
        let mut boxed = Box::from_raw(d);
        let res = boxed.flush();
        if !boxed.cxt.is_null() {
            crate::execution_kernels::sift_r3_mcxt_delete(boxed.cxt);
        }
        res
    }
}
