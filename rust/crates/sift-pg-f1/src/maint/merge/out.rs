use crate::abi::bm::SiftColFillC;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_reset};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::core::order_bound::{SiftBoundC, sift_colk_cut_near};
use crate::core::xstamp::SiftXStampC;
use crate::maint::merge::exec::{
    DIR_ENTRY_LIMIT, PG_ERROR, SIFT_COL_CUT_MAX, SIFT_SB_PAGES, SIFT_SEG_ROOTS, SIFT_SEG_SCOPE, SIFT_SLICE_SLACK_PCT,
    SIFT_WRITE_SHARED, seg_set_xstamp,
};
use crate::maint::merge::orch::{begin_colw_with_fill, maint_out_full};

use crate::order::UnitWriters;
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg::maint::decode_unit;
use crate::seg::segment::Segment;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_bytes, sift_colw_rows, sift_colw_set_index_rows};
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
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_pack};
pub(crate) struct TidInRs<'a> {
    pub(crate) keyed: bool,
    pub(crate) buf: Option<&'a mut SiftColBatchC>,
    pub(crate) next: u32,
    pub(crate) pos: u32,
    pub(crate) last: u32,
}
impl Default for TidInRs<'_> {
    fn default() -> Self {
        Self { keyed: false, buf: None, next: 0, pos: 0, last: u32::MAX }
    }
}
pub(crate) struct MergeOutRs<'a> {
    pub(crate) index: &'a HostRel,
    pub(crate) schema: &'a SiftColSchema,
    pub(crate) policy: Option<sift_pg_base::pg::borrow::PgRef<'a, c_void>>,
    pub(crate) pagg: Option<&'a SiftCPaggSpecC>,
    pub(crate) format: c_int,
    pub(crate) parts: c_int,
    pub(crate) scope: c_int,
    pub(crate) ncut: c_int,
    pub(crate) nconn: c_int,
    pub(crate) aim_rows: u32,
    pub(crate) cx: &'a HostMemCtx,
    pub(crate) pcx: Option<PgMemCtx<'a>>,
    pub(crate) index_rows: u64,
    pub(crate) expect: u64,
    pub(crate) units_left: u64,
    pub(crate) live_rows: u64,
    pub(crate) rows_done: u64,
    pub(crate) build: bool,
    pub(crate) by_budget: bool,
    pub(crate) keyed: bool,
    pub(crate) lo_known: bool,
    pub(crate) roots: bool,
    pub(crate) budget: usize,
    pub(crate) held: usize,
    pub(crate) fill: Option<NonNull<c_void>>,
    pub(crate) wt: Option<NonNull<c_void>>,
    pub(crate) w: Option<NonNull<ColSegWriter>>,
    pub(crate) neu: Vec<SiftSegEntry>,
    pub(crate) lo: Vec<[u8; SIFT_BOUND_BYTES]>,
    pub(crate) xstamp: SiftXStampC,
    pub(crate) cut: [c_int; SIFT_COL_CUT_MAX],
    pub(crate) carry: crate::scope::fill::ScopeCarry,
}
impl MergeOutRs<'_> {
    fn begin(&mut self) -> Result<(), SiftError> {
        unsafe {
            let mut pcx = ptr::null_mut();
            host_result!(sift_cpg_mcxt_create(
                self.cx.as_ptr().as_ref(),
                c"sift_col merge partition".as_ptr(),
                false,
                &mut pcx
            ))?;
            self.pcx = PgMemCtx::from_owned(pcx);
            let mut wt = ptr::null_mut();
            let br = {
                let _old_mcxt = PgMcxtGuard::switch(pcx);
                host_result!(sift_cpg_wt_begin(self.index, SIFT_WRITE_SHARED, &mut wt))
            };
            br?;
            self.wt = NonNull::new(wt);
            if !self.build {
                sift_cpg_wt_expect(wt, self.expect);
            }
            crate::leaf::pg::wt_pace_worker(&*wt.cast())?;
            let w = begin_colw_with_fill(
                self.index,
                sift_pg_base::pg::borrow::PgRef::from_raw(wt),
                self.schema,
                self.policy,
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
                &self.carry,
                rem,
                self.nconn,
                self.schema.scoped,
            )?;
            self.fill = fill.map(|f| core::ptr::NonNull::from(f).cast());
            if let Some(f) = self.fill {
                sift_rs_colw_set_fill(w, f.as_ptr().cast::<SiftColFillC>().as_mut())?;
            }
            if let Some(pagg) = self.pagg {
                sift_rs_colw_set_preagg(w, &*pagg)?;
            }
            if self.keyed {
                sift_rs_colw_set_keyed(w, self.aim_rows, &self.cut[..(self.ncut).max(0) as usize])?;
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
            let mut writer = self.w.ok_or_else(|| SiftError::invariant("no segment writer"))?;
            let first = writer.as_ref().first_lo;
            self.lo_known &= first.is_some();
            let mut lo_packed = [0u8; SIFT_BOUND_BYTES];
            let first = first.unwrap_or_else(SiftBoundC::new_zeroed);
            sift_bound_pack((&raw const first).cast::<SiftBound>(), lo_packed.as_mut_ptr());
            let mut e = SiftSegEntry::default();
            let fr = {
                let _old_mcxt = PgMcxtGuard::switch(
                    self.pcx.as_ref().ok_or_else(|| SiftError::invariant("missing partition context"))?.mcxt().as_ptr(),
                );
                (|| -> Result<(), SiftError> {
                    sift_rs_colw_finish(writer.as_mut(), &mut e)?;
                    let fill_p = self.fill.map_or(ptr::null_mut(), NonNull::as_ptr);
                    crate::conn::pg::dispatch::sift_conn_fill_end(
                        fill_p.cast::<crate::abi::bm::SiftColFillC>().as_mut(),
                    );
                    if self.roots {
                        e.flags |= SIFT_SEG_ROOTS;
                    }
                    if self.scope >= 0 {
                        e.flags |= SIFT_SEG_SCOPE;
                        e.pad = self.scope as u32;
                    }
                    seg_set_xstamp(&mut e, self.xstamp);
                    if let Some(wt) = self.wt {
                        host_result!(sift_cpg_wt_finish(wt.as_ptr()))?;
                    }
                    Ok(())
                })()
            };
            fr?;
            self.neu.push(e);
            self.lo.push(lo_packed);
            self.w = None;
            self.wt = None;
            self.fill = None;
            self.pcx = None;
            Ok(())
        }
    }
}
impl UnitWriters for MergeOutRs<'_> {
    fn next_writer(&mut self, open: bool) -> Result<&mut ColSegWriter, SiftError> {
        unsafe {
            #[cfg(feature = "testing")]
            crate::leaf::pg::test_inval(self.index)?;
            if let Some(mut wp) = self.w {
                let wr = wp.as_mut();
                let wb = sift_colw_bytes(wr);
                let nneu = self.neu.len() as i32;
                let cut_by_parts = nneu + 1 < self.parts
                    && sift_colk_cut_near(
                        wb,
                        self.units_left / ((self.parts - nneu) as u64),
                        SIFT_SLICE_SLACK_PCT,
                        open,
                    );
                let cut_by_bud =
                    self.by_budget && maint_out_full(wr, self.budget, self.held, self.rows_done, self.live_rows, open);
                if cut_by_parts || cut_by_bud {
                    self.units_left = self.units_left.saturating_sub(wb);
                    self.rows_done += sift_colw_rows(wr);
                    self.finish()?;
                    #[cfg(feature = "testing")]
                    if crate::maint::sift_test_col_merge_panic.load(Ordering::Relaxed) {
                        crate::leaf::pg::merge_panic()?;
                    }
                }
            }
            if self.w.is_none() {
                self.begin()?;
            }
            // SAFETY: the writer lives in the context of this partition.
            self.w.map(|mut w| w.as_mut()).ok_or_else(|| SiftError::invariant("no segment writer"))
        }
    }
}
pub(crate) struct TidMergeRs<'a, 'b> {
    pub(crate) win: &'a mut crate::maint::orch::MergeWindowRs<'a>,
    pub(crate) tin: Vec<TidInRs<'a>>,
    pub(crate) seg: &'a [Segment<'a>],
    pub(crate) cur: Vec<u32>,
    pub(crate) o: &'a mut MergeOutRs<'b>,
    pub(crate) freeze: crate::seg::maint::Freeze<'a>,
    pub(crate) inputs_mt: sift_pg_base::pg::borrow::PgRef<'a, c_void>,
    pub(crate) window_mt: sift_pg_base::pg::borrow::PgRef<'a, c_void>,
}
impl TidMergeRs<'_, '_> {
    fn tid_peek(&mut self, i: usize, seg: Segment<'_>) -> Result<u32, SiftError> {
        let t = &mut self.tin[i];
        unsafe {
            loop {
                if let Some(buf) = t.buf.as_deref()
                    && t.pos < buf.nrows
                {
                    let k = crate::guard::opt_slice(buf.keys, buf.nrows as usize)[t.pos as usize];
                    return Ok(((k >> 16) as u32) / SIFT_SB_PAGES);
                }
                if t.next >= seg.nsb {
                    if let Some(buf) = t.buf.take() {
                        self.win.give(buf)?;
                    }
                    return Ok(u32::MAX);
                }
                let bp = match &mut t.buf {
                    Some(b) => &mut **b,
                    None => t.buf.insert(self.win.take()?),
                };
                sift_cbatch_reset(bp, 0);
                let nr = seg.units()[t.next as usize].nrows;
                sift_cbatch_reserve(Some(bp), nr)?;
                let u = t.next;
                t.next += 1;
                decode_unit(seg, u, bp, None, self.freeze)?;
                t.pos = 0;
            }
        }
    }
}
impl TidInputs for TidMergeRs<'_, '_> {
    fn head(&mut self, i: usize) -> Result<u32, SiftError> {
        let seg = self.seg[i];
        if self.tin[i].keyed {
            self.tid_peek(i, seg)
        } else {
            Ok(seg.units().get(self.cur[i] as usize).map_or(u32::MAX, |unit| unit.id))
        }
    }
    fn take(&mut self, i: usize, sb: u32) -> Result<(), SiftError> {
        unsafe {
            let b = self.win.take()?;
            if self.tin[i].keyed {
                if self.tin[i].last != u32::MAX && sb <= self.tin[i].last {
                    return Err(SiftError::corrupt_index(format!(
                        "Segment {} is not in the order of the TIDs.",
                        self.seg[i].entry.seg_gen
                    )));
                }
                self.tin[i].last = sb;
                sift_cbatch_reset(b, sb);
                while self.tid_peek(i, self.seg[i])? == sb {
                    let row = self.tin[i].pos;
                    self.tin[i].pos += 1;
                    let rref = SiftColRowRefC { b: self.tin[i].buf.as_deref().map_or(ptr::null(), ptr::from_ref), row };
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
                let nr = seg.units()[u as usize].nrows;
                sift_cbatch_reserve(Some(b), nr)?;
                decode_unit(seg, u, b, None, self.freeze)?;
                if self.cur[i] >= seg.nsb {
                    crate::seg::dict::cseg_dict_release(seg)?;
                }
            }
            if b.nrows > 0 {
                self.win.add(b, sb)
            } else {
                self.win.give(b)?;
                Ok(())
            }
        }
    }
    fn emit(&mut self, sb: u32) -> Result<(), SiftError> {
        {
            crate::maint::merge::hooks::check_memory(Some(self.inputs_mt), Some(self.window_mt))?;
            if let Some((rows, peak)) = self.win.rows(sb)? {
                sift_rs_colw_add(self.o.next_writer(false)?, rows)?;
                self.o.held = peak;
                self.win.written()?;
                check_interrupts()?;
            }
            Ok(())
        }
    }
}
