//! Output segment writer and TID-merge input helpers for `maint/merge_exec.rs`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_f1_col::merge_plan::TidInputs;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{SiftColRowRefC, sift_cbatch_reset};
use crate::flip2_f1::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::flip2_f1::batch_unit::sift_cbatch_reserve;
use crate::flip2_f1::order_bound::{
    OrderCtxC, SiftBoundC, sift_colk_batch_bound, sift_colk_cut_near,
};
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip2_f1::xstamp::SiftXStampC;
use crate::flip7_core_root::range::{SiftBound, sift_bound_pack};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_check_interrupts, sift_cpg_ereport_msg, sift_cpg_mcxt_create,
    sift_cpg_mcxt_switch, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
    sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::abi::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::r3_f1_bm_ffi::maint::merge_exec::{
    PG_ERROR, SIFT_COL_CUT_MAX, SIFT_DIR_WIDE_MAX, SIFT_SB_PAGES, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS,
    SIFT_SEG_SCOPE, SIFT_SLICE_SLACK_PCT, SIFT_WRITE_SHARED, seg_set_xstamp, sift_cpg_mrg_exec_op,
};
use crate::r3_f1_bm_ffi::maint::merge_orch::{begin_colw_with_fill, sift_rs_maint_out_full};
use crate::r3_f1_bm_ffi::maint::orch::{
    sift_rs_mw_add, sift_rs_mw_discard, sift_rs_mw_peak, sift_rs_mw_rows, sift_rs_mw_take,
    sift_rs_mw_written,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_release;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_decode_unit;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_bytes, sift_colw_on_first_unit, sift_colw_rows,
    sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};

pub(crate) struct TidInRs {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) win: *mut c_void,
    pub(crate) buf: *mut SiftColBatchC,
    pub(crate) next: u32,
    pub(crate) pos: u32,
    pub(crate) last: u32,
}

pub(crate) struct MergeOutRs {
    pub(crate) index: *mut c_void,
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
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(
            o.cx,
            c"sift_col merge partition".as_ptr(),
            false,
            &mut o.pcx,
            eb,
        )
    })?;
    let old = unsafe { sift_cpg_mcxt_switch(o.pcx) };
    let br = host_try(|eb| unsafe { sift_cpg_wt_begin(o.index, SIFT_WRITE_SHARED, &mut o.wt, eb) });
    unsafe { sift_cpg_mcxt_switch(old) };
    br?;
    if !o.build {
        unsafe { sift_cpg_wt_expect(o.wt, o.expect) };
    }
    let mut pc = CpgCall::default();
    pc.p[0] = o.wt;
    cpg_call(sift_cpg_mrg_exec_op, 5, &mut pc)?;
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
    let mut fc = CpgCall::default();
    fc.p[0] = o.index;
    fc.p[1] = o.pcx.cast();
    fc.p[2] = o.carry.as_mut_ptr().cast();
    fc.u[0] = rem;
    fc.i[0] = i64::from(o.nconn);
    fc.b[0] = unsafe { (*o.schema).scoped };
    cpg_call(sift_cpg_mrg_exec_op, 6, &mut fc)?;
    o.fill = fc.p[3];
    if !o.fill.is_null() {
        host_try(|eb| unsafe { sift_rs_colw_set_fill(w, o.fill.cast(), eb) })?;
    }
    if !o.pagg.is_null() {
        host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, o.pagg, eb) })?;
    }
    if o.keyed {
        host_try(|eb| unsafe {
            sift_rs_colw_set_keyed(w, o.aim_rows, o.cut.as_ptr(), o.ncut, eb)
        })?;
        o.first_ok = false;
        unsafe { sift_colw_on_first_unit(w, Some(out_first_cb), (o as *mut MergeOutRs).cast()) };
    }
    o.w = w;
    Ok(())
}

pub(crate) fn out_finish(o: &mut MergeOutRs) -> Result<(), SiftError> {
    if o.neu.len() >= SIFT_DIR_WIDE_MAX {
        return host_try(|eb| unsafe {
            sift_cpg_ereport_msg(
                PG_ERROR,
                c"a merge of sift_col segments writes too many segments".as_ptr(),
                ptr::null(),
                c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory.".as_ptr(),
                eb,
            )
        });
    }
    o.lo_known &= o.first_ok;
    let mut lo_packed = [0u8; SIFT_BOUND_BYTES];
    let sb_ptr = (&raw const o.first_lo).cast::<SiftBound>();
    unsafe { sift_bound_pack(sb_ptr, lo_packed.as_mut_ptr()) };
    let old = unsafe { sift_cpg_mcxt_switch(o.pcx) };
    let mut e = SiftSegEntry::default();
    let fr = (|| -> Result<(), SiftError> {
        host_try(|eb| unsafe { sift_rs_colw_finish(o.w, &mut e, eb) })?;
        let mut fc = CpgCall::default();
        fc.p[0] = o.fill;
        cpg_call(sift_cpg_mrg_exec_op, 7, &mut fc)?;
        if o.roots {
            e.flags |= SIFT_SEG_ROOTS;
        }
        if o.scope >= 0 {
            e.flags |= SIFT_SEG_SCOPE;
            e.pad = o.scope as u32;
        }
        seg_set_xstamp(&mut e, o.xstamp);
        host_try(|eb| unsafe { sift_cpg_wt_finish(o.wt, eb) })
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    fr?;
    o.neu.push(e);
    o.lo.push(lo_packed);
    o.w = ptr::null_mut();
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(o.pcx, eb) })
}

fn out_next(
    o: &mut MergeOutRs,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    #[cfg(feature = "testing")]
    {
        let mut ic = CpgCall::default();
        ic.p[0] = o.index;
        cpg_call(sift_cpg_mrg_exec_op, 8, &mut ic)?;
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
        && unsafe {
            sift_rs_maint_out_full(w.cast(), o.budget, o.held, o.rows_done, o.live_rows, open)
        };
    if cut_by_parts || cut_by_bud {
        o.units_left = o.units_left.saturating_sub(wb);
        o.rows_done += unsafe { sift_colw_rows(w) };
        out_finish(o)?;
        #[cfg(feature = "testing")]
        if crate::r3_f1_bm_ffi::maint::sift_test_col_merge_panic.load(Ordering::Relaxed) {
            let mut pc = CpgCall::default();
            pc.i[0] = 1;
            cpg_call(sift_cpg_mrg_exec_op, 9, &mut pc)?;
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
                host_try(|eb| unsafe { sift_rs_mw_take(t.win, &mut t.buf, eb) })?;
            }
            unsafe {
                sift_cbatch_reset(t.buf, 0);
                let nr = (*(*t.seg).sbdir.add(t.next as usize)).nrows;
                sift_cbatch_reserve(t.buf, nr);
            }
            let u = t.next;
            t.next += 1;
            host_try(|eb| unsafe {
                sift_rs_cseg_decode_unit(
                    t.seg,
                    u,
                    t.buf,
                    ptr::null(),
                    self.freeze,
                    self.freeze_arg,
                    eb,
                )
            })?;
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
        let mut b = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_mw_take(self.win, &mut b, eb) })?;
        if !self.tin[i].seg.is_null() {
            if self.tin[i].last != u32::MAX && sb <= self.tin[i].last {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {} is not in the order of the TIDs.",
                    unsafe { (*self.tin[i].seg).entry.seg_gen }
                )));
            }
            self.tin[i].last = sb;
            unsafe { sift_cbatch_reset(b, sb) };
            while self.tid_peek(i)? == sb {
                let row = self.tin[i].pos;
                self.tin[i].pos += 1;
                let rref = SiftColRowRefC {
                    b: self.tin[i].buf,
                    row,
                };
                host_try(|eb| unsafe {
                    sift_rs_cbatch_add_scoped_rows(
                        b,
                        &rref,
                        size_of::<SiftColRowRefC>(),
                        1,
                        -1,
                        0,
                        ptr::null(),
                        eb,
                    )
                })?;
            }
        } else {
            let seg = self.seg[i];
            let u = self.cur[i];
            self.cur[i] += 1;
            unsafe {
                let nr = (*(*seg).sbdir.add(u as usize)).nrows;
                sift_cbatch_reserve(b, nr);
            }
            host_try(|eb| unsafe {
                sift_rs_cseg_decode_unit(seg, u, b, ptr::null(), self.freeze, self.freeze_arg, eb)
            })?;
            if self.cur[i] >= unsafe { (*seg).nsb } {
                host_try(|eb| unsafe { sift_rs_cseg_dict_release(seg, eb) })?;
            }
        }
        if unsafe { (*b).nrows } > 0 {
            host_try(|eb| unsafe { sift_rs_mw_add(self.win, b, sb, eb) })
        } else {
            unsafe { sift_rs_mw_discard(self.win, b) };
            Ok(())
        }
    }

    fn emit(&mut self, sb: u32) -> Result<(), SiftError> {
        let mut ac = CpgCall::default();
        ac.p[0] = self.inputs_mt;
        ac.p[1] = self.window_mt;
        cpg_call(sift_cpg_mrg_exec_op, 10, &mut ac)?;
        let mut rows = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_mw_rows(self.win, sb, &mut rows, eb) })?;
        if !rows.is_null() {
            self.o.held = unsafe { sift_rs_mw_peak(self.win) };
            if self.o.w.is_null() {
                out_begin(self.o)?;
            }
            host_try(|eb| unsafe { sift_rs_colw_add(self.o.w, rows, eb) })?;
            unsafe { sift_rs_mw_written(self.win) };
            let _ = out_next(self.o, self.o.w, false)?;
            host_try(|eb| unsafe { sift_cpg_check_interrupts(eb) })?;
        }
        Ok(())
    }
}
