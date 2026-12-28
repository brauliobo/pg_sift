use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::consts::SIFT_MAX_EXTENTS;
use crate::dml::scan::reader::SIFT_COL_UNIT_MAX_ROWS;
use crate::maint::pick::{SiftDvMoveC, sift_rs_dv_rekey_target};
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_live_impl, cseg_open_impl};
use crate::seg::maint_exports::{sift_rs_cseg_clear_rows, sift_rs_cseg_row_keys};
use crate::seg::net_exports::{sift_rs_cseg_net_build, sift_rs_cseg_net_due};
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
#[derive(Debug)]
pub struct DvSettleRs {
    index: *mut HostRel,
    cxt: *mut HostMemCtx,
    segcx: *mut HostMemCtx,
    segs: Vec<SiftSegEntry>,
    seg: *mut SiftColSegmentC,
    cur_gen: u64,
    rows: Vec<u32>,
    live: Vec<u64>,
    mask: Vec<u64>,
}
impl DvSettleRs {
    fn open_seg(&mut self, gen_id: u64) -> Result<*mut SiftColSegmentC, SiftError> {
        if !self.seg.is_null() && self.cur_gen == gen_id {
            return Ok(self.seg);
        }
        if !self.seg.is_null() {
            let old = self.seg;
            self.seg = ptr::null_mut();
            unsafe { cseg_close_impl(old) }?;
        }
        unsafe { host_mcxt_reset(self.segcx) }?;
        self.cur_gen = gen_id;
        if let Ok(pos) = self.segs.binary_search_by_key(&gen_id, |e| e.seg_gen) {
            let seg = unsafe { cseg_open_impl(self.index, &self.segs[pos], self.segcx) }?;
            self.seg = seg;
        }
        unsafe {
            sift_pg_base::host_result!(crate::col::pg_prim::sift_cpg_mem_assert(
                c"col_dv_settle".as_ptr(),
                self.cxt,
                crate::col::pg_prim::sift_cpg_mem_budget(2, 1, 1)
            ))
        }?;
        Ok(self.seg)
    }
    fn close_seg(&mut self) -> Result<(), SiftError> {
        if !self.seg.is_null() {
            let old = self.seg;
            self.seg = ptr::null_mut();
            unsafe { cseg_close_impl(old) }?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_dv_settle_new(
    index: *mut HostRel,
    cxt: *mut HostMemCtx,
    segcx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
) -> *mut c_void {
    let mut imm: Vec<SiftSegEntry> = (0..(nsegs.max(0) as usize))
        .map(|i| unsafe { *segs.add(i) })
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
        .collect();
    sift_host::sort::sort_unstable_by_key(&mut imm[..], |e| e.seg_gen);
    let nw = crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS);
    let st = Box::new(DvSettleRs {
        index,
        cxt,
        segcx,
        segs: imm,
        seg: ptr::null_mut(),
        cur_gen: 0,
        rows: vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize],
        live: vec![0u64; nw],
        mask: vec![0u64; nw],
    });
    Box::into_raw(st).cast()
}
pub unsafe fn sift_rs_dv_settle_free(st: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _f = || {
            if !st.is_null() {
                let mut boxed = Box::from_raw(st.cast::<DvSettleRs>());
                boxed.close_seg()?;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub struct SiftRsDvSettleRecLiveArgs<'a0> {
    pub st_p: *mut c_void,
    pub seg_gen: u64,
    pub part: u32,
    pub row_lo: u32,
    pub span: u32,
    pub or_bits_cb: unsafe fn(rec: *const c_void, mask: *mut u64),
    pub rec: *const c_void,
    pub seg_out: *mut *mut SiftColSegmentC,
    pub live_out: &'a0 mut bool,
}
impl core::fmt::Debug for SiftRsDvSettleRecLiveArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsDvSettleRecLiveArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_dv_settle_rec_live(
    SiftRsDvSettleRecLiveArgs {
        st_p,
        seg_gen,
        part,
        row_lo,
        span,
        or_bits_cb,
        rec,
        seg_out,
        live_out,
    }: SiftRsDvSettleRecLiveArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *st_p.cast::<DvSettleRs>();
        let seg = st.open_seg(seg_gen)?;
        sift_pg_base::guard::write_opt(seg_out, seg);
        if seg.is_null() {
            *live_out = false;
            return Ok(());
        }
        let nsb = (*seg).nsb;
        if part >= nsb {
            *live_out = false;
            return Ok(());
        }
        let nrows = (*(*seg).sbdir.add(part as usize)).nrows;
        if row_lo + span > nrows {
            *live_out = false;
            return Ok(());
        }
        let nw = ((nrows as usize) + 63) / 64;
        st.mask[..nw].fill(0);
        or_bits_cb(rec, st.mask.as_mut_ptr());
        cseg_live_impl(seg, part, st.live.as_mut_ptr())?;
        let any = st.mask[..nw]
            .iter()
            .zip(st.live[..nw].iter())
            .any(|(&m, &l)| (m & l) != 0);
        *live_out = any;
        Ok(())
    }
}
impl DvSettleRs {
    fn open_part_rows(
        &mut self,
        seg_gen: u64,
        part: u32,
        row_lo: u32,
        span: u32,
        rows_cb: unsafe fn(rec: *const c_void, rows: *mut u32),
        rec: *const c_void,
    ) -> Result<*mut SiftColSegmentC, SiftError> {
        let seg = self.open_seg(seg_gen)?;
        if seg.is_null() {
            return Ok(ptr::null_mut());
        }
        let nsb = unsafe { (*seg).nsb };
        if part >= nsb || row_lo + span > unsafe { (*(*seg).sbdir.add(part as usize)).nrows } {
            return Ok(ptr::null_mut());
        }
        unsafe { rows_cb(rec, self.rows.as_mut_ptr()) };
        Ok(seg)
    }
}
pub struct SiftRsDvSettleRecKeysArgs {
    pub st_p: *mut c_void,
    pub seg_gen: u64,
    pub part: u32,
    pub row_lo: u32,
    pub span: u32,
    pub count: u32,
    pub only_live: bool,
    pub rows_cb: unsafe fn(rec: *const c_void, rows: *mut u32),
    pub rec: *const c_void,
    pub keys_out: *mut u64,
    pub nkeys_out: *mut u32,
}
impl core::fmt::Debug for SiftRsDvSettleRecKeysArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsDvSettleRecKeysArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_dv_settle_rec_keys(
    SiftRsDvSettleRecKeysArgs {
        st_p,
        seg_gen,
        part,
        row_lo,
        span,
        count,
        only_live,
        rows_cb,
        rec,
        keys_out,
        nkeys_out,
    }: SiftRsDvSettleRecKeysArgs,
) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *st_p.cast::<DvSettleRs>();
        let seg = st.open_part_rows(seg_gen, part, row_lo, span, rows_cb, rec)?;
        if seg.is_null() {
            *nkeys_out = 0;
            return Ok(());
        }
        let mut n = count as usize;
        if only_live {
            let mut nm = 0usize;
            for i in 0..n {
                let r = st.rows[i] as usize;
                if ((st.live[r / 64] >> (r % 64)) & 1) != 0 {
                    st.rows[nm] = st.rows[i];
                    nm += 1;
                }
            }
            n = nm;
        }
        if n > 0 {
            (sift_rs_cseg_row_keys(seg, part, st.rows.as_ptr(), n as u32, keys_out))?;
        }
        *nkeys_out = n as u32;
        Ok(())
    }
}
pub(crate) struct SiftRsDvSettleFoldRecArgs<'a0> {
    pub(crate) st_p: *mut c_void,
    pub(crate) seg_gen: u64,
    pub(crate) part: u32,
    pub(crate) row_lo: u32,
    pub(crate) span: u32,
    pub(crate) count: u32,
    pub(crate) rows_cb: unsafe fn(rec: *const c_void, rows: *mut u32),
    pub(crate) rec: *const c_void,
    pub(crate) cleared_out: &'a0 mut u64,
}
pub(crate) unsafe fn sift_rs_dv_settle_fold_rec(
    SiftRsDvSettleFoldRecArgs {
        st_p,
        seg_gen,
        part,
        row_lo,
        span,
        count,
        rows_cb,
        rec,
        cleared_out,
    }: SiftRsDvSettleFoldRecArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *st_p.cast::<DvSettleRs>();
        let seg = st.open_part_rows(seg_gen, part, row_lo, span, rows_cb, rec)?;
        if seg.is_null() {
            *cleared_out = 0;
            return Ok(());
        }
        let mut cl = 0i64;
        (sift_rs_cseg_clear_rows(seg, part, st.rows.as_ptr(), count, &mut cl))?;
        *cleared_out = cl.max(0) as u64;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsNetSplitExtentsArgs<'a0, 'a1, 'a2, 'a3> {
    pub old_ext: &'a0 [CSiftExtent],
    pub keep_pages: u32,
    pub add_ext: *const CSiftExtent,
    pub nadd: c_int,
    pub list_out: *mut CSiftExtent,
    pub nlist_out: &'a1 mut c_int,
    pub rel_out: *mut CSiftExtent,
    pub nrel_out: &'a2 mut c_int,
    pub blocks_out: &'a3 mut u64,
}
pub unsafe fn sift_rs_net_split_extents(
    SiftRsNetSplitExtentsArgs {
        old_ext,
        keep_pages,
        add_ext,
        nadd,
        list_out,
        nlist_out,
        rel_out,
        nrel_out,
        blocks_out,
    }: SiftRsNetSplitExtentsArgs<'_, '_, '_, '_>,
) -> bool {
    unsafe {
        let mut left = keep_pages;
        let (mut nlist, mut nrel) = (0usize, 0usize);
        for &ex in old_ext {
            let n = ex.nblocks.min(left);
            left -= n;
            if n > 0 {
                *list_out.add(nlist) = CSiftExtent {
                    start: ex.start,
                    nblocks: n,
                };
                nlist += 1;
            }
            if n < ex.nblocks {
                *rel_out.add(nrel) = CSiftExtent {
                    start: ex.start + n,
                    nblocks: ex.nblocks - n,
                };
                nrel += 1;
            }
        }
        let mut blocks = 0u64;
        for &ex in opt_slice(add_ext, nadd.max(0) as usize) {
            *list_out.add(nlist) = ex;
            nlist += 1;
            blocks += u64::from(ex.nblocks);
        }
        *nlist_out = nlist as i32;
        *nrel_out = nrel as i32;
        *blocks_out = blocks;
        nlist <= SIFT_MAX_EXTENTS
    }
}
pub(crate) unsafe fn sift_rs_maint_net_refresh_scan(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    segs: &[SiftSegEntry],
    nsegs: c_int,
    write_cb: unsafe fn(
        index: *mut HostRel,
        entry: *const SiftSegEntry,
        net: *mut StringInfoDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
) -> Result<(), SiftError> {
    unsafe {
        let _n = nsegs.max(0) as usize;
        let mut largest = 0u64;
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                largest = largest.max(e.ndocs);
            }
        }
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE
                || (e.flags & SIFT_SEG_DIRTY) == 0
                || e.ndocs.saturating_mul(2) < largest
            {
                continue;
            }
            let old = sift_pg_base::pg::mcxt::mcxt_switch(scx);
            let step = (|| -> Result<(), SiftError> {
                let seg = cseg_open_impl(index, e, scx)?;
                let (mut due, mut net) = (false, ptr::null_mut());
                let inner = (|| -> Result<(), SiftError> {
                    (sift_rs_cseg_net_due(seg, &mut due))?;
                    if due {
                        (sift_rs_cseg_net_build(seg, &mut net))?;
                    }
                    Ok(())
                })();
                let cl = cseg_close_impl(seg);
                inner?;
                cl?;
                if !net.is_null() {
                    host_result!(write_cb(index, e, net))?;
                }
                Ok(())
            })();
            let _ = sift_pg_base::pg::mcxt::mcxt_switch(old);
            host_mcxt_reset(scx)?;
            step?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_dv_rekey_plan(
    old_gens: &[u64],

    moves: *const SiftDvMoveC,
    nmoves: c_int,
    seg_gen: u64,
    part: u32,
    gen2_out: &mut u64,
    unit2_out: &mut u32,
) -> c_int {
    unsafe {
        let ng = old_gens;
        if ng.binary_search(&seg_gen).is_err() {
            return 0;
        }
        if sift_rs_dv_rekey_target(
            opt_slice(moves, nmoves.max(0) as usize),
            seg_gen,
            part,
            gen2_out,
            unit2_out,
        ) {
            2
        } else {
            1
        }
    }
}
