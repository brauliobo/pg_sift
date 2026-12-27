//! Output segment writer and TID-merge input helpers for `maint/merge_exec.rs`.

use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::host_result;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_col::merge_plan::TidInputs;
use sift_host::SiftError;

use crate::abi::bm::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_check_interrupts, sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_mcxt_switch,
    sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_reset};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::core::order_bound::{OrderCtxC, SiftBoundC, sift_colk_batch_bound, sift_colk_cut_near};
use crate::core::xstamp::SiftXStampC;
use crate::maint::merge::exec::DIR_ENTRY_LIMIT;
use crate::maint::merge::exec::PG_ERROR;
use crate::maint::merge::exec::SIFT_COL_CUT_MAX;
use crate::maint::merge::exec::SIFT_SB_PAGES;
use crate::maint::merge::exec::SIFT_SCOPE_MAX;
use crate::maint::merge::exec::SIFT_SEG_ROOTS;
use crate::maint::merge::exec::SIFT_SEG_SCOPE;
use crate::maint::merge::exec::SIFT_SLICE_SLACK_PCT;
use crate::maint::merge::exec::SIFT_WRITE_SHARED;
use crate::maint::merge::exec::seg_set_xstamp;
use crate::maint::merge::orch::begin_colw_with_fill;
use crate::maint::merge::orch::sift_rs_maint_out_full;
use crate::maint::orch::{
    sift_rs_mw_add, sift_rs_mw_discard, sift_rs_mw_peak, sift_rs_mw_rows, sift_rs_mw_take,
    sift_rs_mw_written,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg::SiftColSegmentC;
use crate::seg::dict_exports::sift_rs_cseg_dict_release;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{
    ColSegWriter, sift_colw_bytes, sift_colw_on_first_unit, sift_colw_rows,
    sift_colw_set_index_rows,
};
use crate::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::table::col::api::SiftColSchema;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_pack};

pub(crate) struct TidInRs {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) win: *mut c_void,
    pub(crate) buf: *mut SiftColBatchC,
    pub(crate) next: u32,
    pub(crate) pos: u32,
    pub(crate) last: u32,
}

pub(crate) struct MergeOutRs {
    pub(crate) index: *mut HostRel,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) pagg: *const SiftCPaggSpecC,
    pub(crate) format: c_int,
    pub(crate) parts: c_int,
    pub(crate) scope: c_int,
    pub(crate) ncut: c_int,
    pub(crate) nconn: c_int,
    pub(crate) aim_rows: u32,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) pcx: *mut HostMemCtx,
    pub(crate) index_rows: u64,
    pub(crate) expect: u64,
    pub(crate) units_left: u64,
    pub(crate) live_rows: u64,
    pub(crate) rows_done: u64,
    pub(crate) build: bool,
    pub(crate) by_budget: bool,
    pub(crate) keyed: bool,
    pub(crate) lo_known: bool,
    pub(crate) first_ok: bool,
    pub(crate) roots: bool,
    pub(crate) budget: usize,
    pub(crate) held: usize,
    pub(crate) fill: *mut c_void,
    pub(crate) wt: *mut c_void,
    pub(crate) w: *mut ColSegWriter,
    pub(crate) neu: Vec<SiftSegEntry>,
    pub(crate) lo: Vec<[u8; SIFT_BOUND_BYTES]>,
    pub(crate) first_lo: SiftBoundC,
    pub(crate) xstamp: SiftXStampC,
    pub(crate) cut: [c_int; SIFT_COL_CUT_MAX],
    pub(crate) carry: [[SiftConnStampC; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
}

unsafe extern "C" fn out_first_cb(arg: *mut c_void, b: *const SiftColBatchC) {
    let o = unsafe { &mut *arg.cast::<MergeOutRs>() };
    let ctx = OrderCtxC {
        schema: o.schema,
        leaf: o.cut.as_ptr(),
        nleaf: o.ncut,
    };
    o.first_ok = unsafe { sift_colk_batch_bound(&ctx, b, false, &mut o.first_lo) };
}

pub(crate) fn out_begin(o: &mut MergeOutRs) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_cpg_mcxt_create(
            o.cx,
            c"sift_col merge partition".as_ptr(),
            false,
            &mut o.pcx
        ))
    }?;
    let old = unsafe { sift_cpg_mcxt_switch(o.pcx) };
    let br = unsafe { host_result!(sift_cpg_wt_begin(o.index, SIFT_WRITE_SHARED, &mut o.wt)) };
    unsafe { sift_cpg_mcxt_switch(old) };
    br?;
    if !o.build {
        unsafe { sift_cpg_wt_expect(o.wt, o.expect) };
    }
    let mut pc = crate::maint::merge::hooks::PaceWorker {
        arg0: (o.wt),
        ..Default::default()
    };
    pc.execute()?;
    let w = begin_colw_with_fill(
        o.index,
        o.wt,
        o.schema,
        o.policy,
        o.format,
        o.pcx,
        o.budget,
        ptr::null_mut(),
    )?;
    unsafe { sift_colw_set_index_rows(w, o.index_rows) };
    let rem =
        o.live_rows.saturating_sub(o.rows_done) / ((o.parts - o.neu.len() as c_int).max(1) as u64);
    let mut fc = crate::maint::merge::hooks::BeginConnection {
        arg0: (o.index).cast(),
        arg1: (o.pcx).cast(),
        arg2: (o.carry.as_mut_ptr()).cast(),
        value0: rem,
        number0: i64::from(o.nconn),
        ..Default::default()
    };
    fc.flag0 = unsafe { (*o.schema).scoped };
    fc.execute()?;
    o.fill = fc.arg3;
    if !o.fill.is_null() {
        unsafe { sift_rs_colw_set_fill(w, o.fill.cast()) }?;
    }
    if !o.pagg.is_null() {
        unsafe { sift_rs_colw_set_preagg(w, o.pagg) }?;
    }
    if o.keyed {
        unsafe { sift_rs_colw_set_keyed(w, o.aim_rows, o.cut.as_ptr(), o.ncut) }?;
        o.first_ok = false;
        unsafe { sift_colw_on_first_unit(w, Some(out_first_cb), core::ptr::from_mut(o).cast()) };
    }
    o.w = w;
    Ok(())
}

pub(crate) fn out_finish(o: &mut MergeOutRs) -> Result<(), SiftError> {
    if o.neu.len() >= DIR_ENTRY_LIMIT {
        return unsafe {
            host_result!(sift_cpg_ereport_msg(PG_ERROR,
                c"a merge of sift_col segments writes too many segments".as_ptr(),
                ptr::null(),
                c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory.".as_ptr()))
        };
    }
    o.lo_known &= o.first_ok;
    let mut lo_packed = [0u8; SIFT_BOUND_BYTES];
    let sb_ptr = (&raw const o.first_lo).cast::<SiftBound>();
    unsafe { sift_bound_pack(sb_ptr, lo_packed.as_mut_ptr()) };
    let old = unsafe { sift_cpg_mcxt_switch(o.pcx) };
    let mut e = SiftSegEntry::default();
    let fr = (|| -> Result<(), SiftError> {
        unsafe { sift_rs_colw_finish(o.w, &mut e) }?;
        let mut fc = crate::maint::merge::hooks::EndConnection {
            arg0: (o.fill),
            ..Default::default()
        };
        fc.execute()?;
        if o.roots {
            e.flags |= SIFT_SEG_ROOTS;
        }
        if o.scope >= 0 {
            e.flags |= SIFT_SEG_SCOPE;
            e.pad = o.scope as u32;
        }
        seg_set_xstamp(&mut e, o.xstamp);
        unsafe { host_result!(sift_cpg_wt_finish(o.wt)) }
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    fr?;
    o.neu.push(e);
    o.lo.push(lo_packed);
    o.w = ptr::null_mut();
    unsafe { host_mcxt_delete(o.pcx) }
}

fn out_next(
    o: &mut MergeOutRs,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    #[cfg(feature = "testing")]
    {
        let mut ic = crate::maint::merge::hooks::TestInvalidation {
            arg0: (o.index).cast(),
            ..Default::default()
        };
        ic.execute()?;
    }
    if w.is_null() {
        out_begin(o)?;
        return Ok(o.w);
    }
    let wb = unsafe { sift_colw_bytes(w) };
    let nneu = o.neu.len() as c_int;
    let cut_by_parts = nneu + 1 < o.parts
        && sift_colk_cut_near(
            wb,
            o.units_left / ((o.parts - nneu) as u64),
            SIFT_SLICE_SLACK_PCT,
            open,
        );
    let cut_by_bud = o.by_budget
        && unsafe { sift_rs_maint_out_full(w, o.budget, o.held, o.rows_done, o.live_rows, open) };
    if cut_by_parts || cut_by_bud {
        o.units_left = o.units_left.saturating_sub(wb);
        o.rows_done += unsafe { sift_colw_rows(w) };
        out_finish(o)?;
        #[cfg(feature = "testing")]
        if crate::maint::sift_test_col_merge_panic.load(Ordering::Relaxed) {
            let mut pc = crate::maint::merge::hooks::MergeGate {
                number0: 1,
                ..Default::default()
            };
            pc.execute()?;
        }
    }
    Ok(o.w)
}

pub(crate) fn out_next_rs(
    arg: *mut c_void,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    let o = unsafe { &mut *arg.cast::<MergeOutRs>() };
    out_next(o, w, open)
}

pub(crate) struct TidMergeRs<'a> {
    pub(crate) win: *mut c_void,
    pub(crate) tin: Vec<TidInRs>,
    pub(crate) seg: &'a [*mut SiftColSegmentC],
    pub(crate) cur: Vec<u32>,
    pub(crate) o: &'a mut MergeOutRs,
    pub(crate) freeze: *const c_void,
    pub(crate) freeze_arg: *mut c_void,
    pub(crate) inputs_mt: *mut c_void,
    pub(crate) window_mt: *mut c_void,
}

impl<'a> TidMergeRs<'a> {
    fn tid_peek(&mut self, i: usize) -> Result<u32, SiftError> {
        let t = &mut self.tin[i];
        loop {
            if !t.buf.is_null() && t.pos < unsafe { (*t.buf).nrows } {
                let k = unsafe { *(*t.buf).keys.add(t.pos as usize) };
                return Ok(((k >> 16) as u32) / SIFT_SB_PAGES);
            }
            if t.next >= unsafe { (*t.seg).nsb } {
                if !t.buf.is_null() {
                    unsafe { sift_rs_mw_discard(t.win, t.buf) };
                    t.buf = ptr::null_mut();
                }
                return Ok(u32::MAX);
            }
            if t.buf.is_null() {
                unsafe { sift_rs_mw_take(t.win, &mut t.buf) }?;
            }
            unsafe {
                sift_cbatch_reset(t.buf, 0);
                let nr = (*(*t.seg).sbdir.add(t.next as usize)).nrows;
                sift_cbatch_reserve(t.buf, nr);
            }
            let u = t.next;
            t.next += 1;
            unsafe {
                sift_rs_cseg_decode_unit(t.seg, u, t.buf, ptr::null(), self.freeze, self.freeze_arg)
            }?;
            t.pos = 0;
        }
    }
}

impl<'a> TidInputs for TidMergeRs<'a> {
    fn head(&mut self, i: usize) -> Result<u32, SiftError> {
        if !self.tin[i].seg.is_null() {
            self.tid_peek(i)
        } else if self.cur[i] < unsafe { (*self.seg[i]).nsb } {
            Ok(unsafe { (*(*self.seg[i]).sbdir.add(self.cur[i] as usize)).id })
        } else {
            Ok(u32::MAX)
        }
    }

    fn take(&mut self, i: usize, sb: u32) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let mut b = ptr::null_mut();
            sift_rs_mw_take(self.win, &mut b)?;
            if !self.tin[i].seg.is_null() {
                if self.tin[i].last != u32::MAX && sb <= self.tin[i].last {
                    return Err(SiftError::corrupt_index(format!(
                        "Segment {} is not in the order of the TIDs.",
                        (*self.tin[i].seg).entry.seg_gen
                    )));
                }
                self.tin[i].last = sb;
                sift_cbatch_reset(b, sb);
                while self.tid_peek(i)? == sb {
                    let row = self.tin[i].pos;
                    self.tin[i].pos += 1;
                    let rref = SiftColRowRefC {
                        b: self.tin[i].buf,
                        row,
                    };

                    host_result!(sift_rs_cbatch_add_scoped_rows(
                        b,
                        &rref,
                        size_of::<SiftColRowRefC>(),
                        1,
                        -1,
                        0,
                        ptr::null()
                    ))?;
                }
            } else {
                let seg = self.seg[i];
                let u = self.cur[i];
                self.cur[i] += 1;

                let nr = (*(*seg).sbdir.add(u as usize)).nrows;
                sift_cbatch_reserve(b, nr);

                sift_rs_cseg_decode_unit(seg, u, b, ptr::null(), self.freeze, self.freeze_arg)?;
                if self.cur[i] >= (*seg).nsb {
                    sift_rs_cseg_dict_release(seg)?;
                }
            }
            if (*b).nrows > 0 {
                sift_rs_mw_add(self.win, b, sb)
            } else {
                sift_rs_mw_discard(self.win, b);
                Ok(())
            }
        }
    }

    fn emit(&mut self, sb: u32) -> Result<(), SiftError> {
        let mut ac = crate::maint::merge::hooks::CheckMemory {
            arg0: (self.inputs_mt),
            arg1: (self.window_mt),
            ..Default::default()
        };
        ac.execute()?;
        let mut rows = ptr::null_mut();
        unsafe { sift_rs_mw_rows(self.win, sb, &mut rows) }?;
        if !rows.is_null() {
            self.o.held = unsafe { sift_rs_mw_peak(self.win) };
            if self.o.w.is_null() {
                out_begin(self.o)?;
            }
            unsafe { sift_rs_colw_add(self.o.w, rows) }?;
            unsafe { sift_rs_mw_written(self.win) };
            let _ = out_next(self.o, self.o.w, false)?;
            unsafe { host_result!(sift_cpg_check_interrupts()) }?;
        }
        Ok(())
    }
}
