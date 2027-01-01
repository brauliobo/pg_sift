use crate::abi::bm::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_check_interrupts, sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_wt_begin, sift_cpg_wt_expect,
    sift_cpg_wt_finish,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_reset};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::core::order_bound::{OrderCtxC, SiftBoundC, sift_colk_batch_bound, sift_colk_cut_near};
use crate::core::xstamp::SiftXStampC;
use crate::maint::merge::exec::{
    DIR_ENTRY_LIMIT, PG_ERROR, SIFT_COL_CUT_MAX, SIFT_SB_PAGES, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS, SIFT_SEG_SCOPE,
    SIFT_SLICE_SLACK_PCT, SIFT_WRITE_SHARED, seg_set_xstamp,
};
use crate::maint::merge::orch::{begin_colw_with_fill, maint_out_full};
use crate::maint::orch::{
    sift_rs_mw_add, sift_rs_mw_discard, sift_rs_mw_peak, sift_rs_mw_rows, sift_rs_mw_take, sift_rs_mw_written,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg::SiftColSegmentC;
use crate::seg::maint::decode_unit;
use crate::seg::segment::Segment;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{
    ColSegWriter, sift_colw_bytes, sift_colw_on_first_unit, sift_colw_rows, sift_colw_set_index_rows,
};
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_col::merge_plan::TidInputs;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_pack};
pub(crate) struct TidInRs {
    pub(crate) seg: Option<NonNull<SiftColSegmentC>>,
    pub(crate) win: Option<NonNull<c_void>>,
    pub(crate) buf: Option<NonNull<SiftColBatchC>>,
    pub(crate) next: u32,
    pub(crate) pos: u32,
    pub(crate) last: u32,
}
impl Default for TidInRs {
    fn default() -> Self {
        Self { seg: None, win: None, buf: None, next: 0, pos: 0, last: u32::MAX }
    }
}
pub(crate) struct MergeOutRs<'a> {
    pub(crate) index: &'a HostRel,
    pub(crate) schema: &'a SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) pagg: Option<&'a SiftCPaggSpecC>,
    pub(crate) format: c_int,
    pub(crate) parts: c_int,
    pub(crate) scope: c_int,
    pub(crate) ncut: c_int,
    pub(crate) nconn: c_int,
    pub(crate) aim_rows: u32,
    pub(crate) cx: &'a HostMemCtx,
    pub(crate) pcx: Option<PgMemCtx<'a>>,
    pub(crate) pcx_raw: *mut HostMemCtx,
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
    pub(crate) fill: Option<NonNull<c_void>>,
    pub(crate) wt: Option<NonNull<c_void>>,
    pub(crate) w: Option<NonNull<ColSegWriter>>,
    pub(crate) neu: Vec<SiftSegEntry>,
    pub(crate) lo: Vec<[u8; SIFT_BOUND_BYTES]>,
    pub(crate) first_lo: SiftBoundC,
    pub(crate) xstamp: SiftXStampC,
    pub(crate) cut: [c_int; SIFT_COL_CUT_MAX],
    pub(crate) carry: [[SiftConnStampC; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
}
unsafe fn out_first_cb(arg: *mut c_void, b: *const SiftColBatchC) {
    unsafe {
        let o = &mut *arg.cast::<MergeOutRs<'_>>();
        let ctx = OrderCtxC { schema: o.schema, leaf: o.cut.as_ptr(), nleaf: o.ncut };
        o.first_ok = sift_colk_batch_bound(&ctx, b.as_ref(), false, Some(&mut o.first_lo));
    }
}
impl MergeOutRs<'_> {
    pub(crate) fn writer_ptr(&self) -> *mut ColSegWriter {
        self.w.map_or(ptr::null_mut(), NonNull::as_ptr)
    }
    pub(crate) fn begin(&mut self) -> Result<(), SiftError> {
        unsafe {
            let mut pcx = ptr::null_mut();
            host_result!(sift_cpg_mcxt_create(
                self.cx.as_ptr(),
                c"sift_col merge partition".as_ptr(),
                false,
                &mut pcx
            ))?;
            self.pcx = PgMemCtx::from_owned(pcx);
            self.pcx_raw = pcx;
            let mut wt = ptr::null_mut();
            let br = {
                let _old_mcxt = PgMcxtGuard::switch(pcx);
                host_result!(sift_cpg_wt_begin(self.index.as_ptr(), SIFT_WRITE_SHARED, &mut wt))
            };
            br?;
            self.wt = NonNull::new(wt);
            if !self.build {
                sift_cpg_wt_expect(wt, self.expect);
            }
            crate::leaf::pg::run(|eb| crate::leaf::pg::raw::wt_pace_worker(wt.cast(), eb))?;
            let w = begin_colw_with_fill(
                self.index,
                sift_pg_base::pg::borrow::PgRef::from_raw(wt),
                self.schema,
                sift_pg_base::pg::borrow::PgRef::from_raw(self.policy.cast_mut()),
                self.format,
                &*pcx,
                self.budget,
                None,
            )?;
            sift_colw_set_index_rows(w, self.index_rows);
            let rem =
                self.live_rows.saturating_sub(self.rows_done) / ((self.parts - self.neu.len() as i32).max(1) as u64);
            let fill = crate::maint::merge::hooks::begin_connection(
                self.index,
                &*pcx,
                sift_pg_base::pg::borrow::PgRef::from_raw(self.carry.as_mut_ptr().cast()),
                rem,
                self.nconn,
                self.schema.scoped,
            )?;
            self.fill = NonNull::new(fill);
            if let Some(f) = self.fill {
                sift_rs_colw_set_fill(w, f.as_ptr().cast())?;
            }
            if let Some(pagg) = self.pagg {
                sift_rs_colw_set_preagg(w, pagg)?;
            }
            if self.keyed {
                sift_rs_colw_set_keyed(w, self.aim_rows, self.cut.as_ptr(), self.ncut)?;
                self.first_ok = false;
                sift_colw_on_first_unit(w, Some(out_first_cb), ptr::from_mut(self).cast());
            }
            self.w = NonNull::new(w);
            Ok(())
        }
    }
    pub(crate) fn finish(&mut self) -> Result<(), SiftError> {
        unsafe {
            if self.neu.len() >= DIR_ENTRY_LIMIT {
                return host_result!(sift_cpg_ereport_msg(
                    PG_ERROR,
                    c"a merge of sift_col segments writes too many segments".as_ptr(),
                    ptr::null(),
                    c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory."
                        .as_ptr()
                ));
            }
            self.lo_known &= self.first_ok;
            let mut lo_packed = [0u8; SIFT_BOUND_BYTES];
            sift_bound_pack((&raw const self.first_lo).cast::<SiftBound>(), lo_packed.as_mut_ptr());
            let mut e = SiftSegEntry::default();
            let fr = {
                let _old_mcxt = PgMcxtGuard::switch(self.pcx_raw);
                (|| -> Result<(), SiftError> {
                    sift_rs_colw_finish(self.writer_ptr(), &mut e)?;
                    let fill_p = self.fill.map_or(ptr::null_mut(), NonNull::as_ptr);
                    crate::conn::pg::dispatch::sift_conn_fill_end(fill_p.cast());
                    if self.roots {
                        e.flags |= SIFT_SEG_ROOTS;
                    }
                    if self.scope >= 0 {
                        e.flags |= SIFT_SEG_SCOPE;
                        e.pad = self.scope as u32;
                    }
                    seg_set_xstamp(&mut e, self.xstamp);
                    host_result!(sift_cpg_wt_finish(self.wt.map_or(ptr::null_mut(), NonNull::as_ptr)))
                })()
            };
            fr?;
            self.neu.push(e);
            self.lo.push(lo_packed);
            self.w = None;
            self.wt = None;
            self.fill = None;
            self.pcx_raw = ptr::null_mut();
            self.pcx = None;
            Ok(())
        }
    }
    fn next_writer(&mut self, w: Option<NonNull<ColSegWriter>>, open: bool) -> Result<*mut ColSegWriter, SiftError> {
        #[cfg(feature = "testing")]
        unsafe {
            crate::leaf::pg::run(|eb| crate::leaf::pg::raw::test_inval(self.index.as_ptr().cast(), eb))?;
        }
        let Some(mut wp) = w else {
            self.begin()?;
            return Ok(self.writer_ptr());
        };
        let wr = unsafe { wp.as_mut() };
        let wb = unsafe { sift_colw_bytes(wr) };
        let nneu = self.neu.len() as i32;
        let cut_by_parts = nneu + 1 < self.parts
            && sift_colk_cut_near(wb, self.units_left / ((self.parts - nneu) as u64), SIFT_SLICE_SLACK_PCT, open);
        let cut_by_bud =
            self.by_budget && maint_out_full(wr, self.budget, self.held, self.rows_done, self.live_rows, open);
        if cut_by_parts || cut_by_bud {
            self.units_left = self.units_left.saturating_sub(wb);
            self.rows_done += sift_colw_rows(wr);
            self.finish()?;
            #[cfg(feature = "testing")]
            if crate::maint::sift_test_col_merge_panic.load(Ordering::Relaxed) {
                unsafe { crate::leaf::pg::run(|eb| crate::leaf::pg::raw::merge_panic(eb))? };
            }
        }
        Ok(self.writer_ptr())
    }
}
pub(crate) fn out_next_rs(arg: *mut c_void, w: *mut ColSegWriter, open: bool) -> Result<*mut ColSegWriter, SiftError> {
    let o = unsafe { &mut *arg.cast::<MergeOutRs<'_>>() };
    o.next_writer(NonNull::new(w), open)
}
pub(crate) struct TidMergeRs<'a, 'b> {
    pub(crate) win: *mut c_void,
    pub(crate) tin: Vec<TidInRs>,
    pub(crate) seg: &'a [*mut SiftColSegmentC],
    pub(crate) cur: Vec<u32>,
    pub(crate) o: &'a mut MergeOutRs<'b>,
    pub(crate) freeze: crate::seg::maint::Freeze<'a>,
    pub(crate) inputs_mt: *mut c_void,
    pub(crate) window_mt: *mut c_void,
}
impl TidMergeRs<'_, '_> {
    fn tid_peek(&mut self, i: usize) -> Result<u32, SiftError> {
        let t = &mut self.tin[i];
        let seg = t.seg.map_or(ptr::null_mut(), NonNull::as_ptr);
        let win = t.win.map_or(ptr::null_mut(), NonNull::as_ptr);
        unsafe {
            loop {
                if let Some(buf) = t.buf
                    && t.pos < buf.as_ref().nrows
                {
                    let k = *buf.as_ref().keys.add(t.pos as usize);
                    return Ok(((k >> 16) as u32) / SIFT_SB_PAGES);
                }
                if t.next >= (*seg).nsb {
                    if let Some(buf) = t.buf.take() {
                        sift_rs_mw_discard(&mut *win.cast(), &mut *buf.as_ptr());
                    }
                    return Ok(u32::MAX);
                }
                let bp = match t.buf {
                    Some(b) => b.as_ptr(),
                    None => {
                        let b = sift_rs_mw_take(&mut *win.cast())?;
                        t.buf = NonNull::new(b);
                        b
                    }
                };
                sift_cbatch_reset(bp, 0);
                let nr = (*(*seg).sbdir.add(t.next as usize)).nrows;
                sift_cbatch_reserve(bp.as_mut(), nr);
                let u = t.next;
                t.next += 1;
                decode_unit(Segment::from_ref(&*seg), u, &mut *bp, None, self.freeze)?;
                t.pos = 0;
            }
        }
    }
}
impl TidInputs for TidMergeRs<'_, '_> {
    fn head(&mut self, i: usize) -> Result<u32, SiftError> {
        if self.tin[i].seg.is_some() {
            self.tid_peek(i)
        } else {
            unsafe {
                let s = &*self.seg[i];
                if self.cur[i] < s.nsb { Ok((*s.sbdir.add(self.cur[i] as usize)).id) } else { Ok(u32::MAX) }
            }
        }
    }
    fn take(&mut self, i: usize, sb: u32) -> Result<(), SiftError> {
        unsafe {
            let b = sift_rs_mw_take(&mut *self.win.cast())?;
            if let Some(tseg) = self.tin[i].seg {
                if self.tin[i].last != u32::MAX && sb <= self.tin[i].last {
                    return Err(SiftError::corrupt_index(format!(
                        "Segment {} is not in the order of the TIDs.",
                        tseg.as_ref().entry.seg_gen
                    )));
                }
                self.tin[i].last = sb;
                sift_cbatch_reset(b, sb);
                while self.tid_peek(i)? == sb {
                    let row = self.tin[i].pos;
                    self.tin[i].pos += 1;
                    let rref =
                        SiftColRowRefC { b: self.tin[i].buf.map_or(ptr::null(), |p| p.as_ptr().cast_const()), row };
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
                sift_cbatch_reserve(b.as_mut(), nr);
                decode_unit(Segment::from_ref(&*seg), u, &mut *b, None, self.freeze)?;
                if self.cur[i] >= (*seg).nsb {
                    crate::seg::dict::cseg_dict_release(crate::seg::segment::Segment::from_ref(&*seg))?;
                }
            }
            if (*b).nrows > 0 {
                sift_rs_mw_add(&mut *self.win.cast(), &mut *b, sb)
            } else {
                sift_rs_mw_discard(&mut *self.win.cast(), &mut *b);
                Ok(())
            }
        }
    }
    fn emit(&mut self, sb: u32) -> Result<(), SiftError> {
        unsafe {
            crate::maint::merge::hooks::check_memory(
                sift_pg_base::pg::borrow::PgRef::from_raw(self.inputs_mt),
                sift_pg_base::pg::borrow::PgRef::from_raw(self.window_mt),
            )?;
            let rows = sift_rs_mw_rows(&mut *self.win.cast(), sb)?;
            if !rows.is_null() {
                self.o.held = sift_rs_mw_peak(&*self.win.cast());
                if self.o.w.is_none() {
                    self.o.begin()?;
                }
                sift_rs_colw_add(self.o.writer_ptr(), rows)?;
                sift_rs_mw_written(&mut *self.win.cast());
                let _ = self.o.next_writer(self.o.w, false)?;
                host_result!(sift_cpg_check_interrupts())?;
            }
            Ok(())
        }
    }
}
