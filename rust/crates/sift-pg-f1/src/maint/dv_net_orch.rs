use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::consts::SIFT_MAX_EXTENTS;
use crate::dml::scan::reader::SIFT_COL_UNIT_MAX_ROWS;
use crate::dml::tomb_dv::{CSiftDvRec, dv_decode_slots};
use crate::maint::maintenance_hooks::{
    DvSettleC, sift_cpg_mnt_dv_or_bits_cb, sift_cpg_mnt_dv_rows_cb, sift_cpg_mnt_net_write_cb,
};
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_live, cseg_open_impl};
use crate::seg::maint_exports::{clear_rows, row_keys as segment_row_keys};
use crate::seg::net_exports::{net_build, net_due};
use crate::seg::segment::Segment;
use crate::tomb::tomb::CSiftTomb;
use core::ffi::c_int;
use core::ptr;
use sift_abi::bits::mask_words;
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, retain_prefix};
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMemCtx;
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
            unsafe { cseg_close_impl(Segment::from_ref(&*old)) }?;
        }
        unsafe { host_mcxt_reset(self.segcx) }?;
        self.cur_gen = gen_id;
        if let Ok(pos) = self.segs.binary_search_by_key(&gen_id, |e| e.seg_gen) {
            let seg = unsafe { cseg_open_impl(&*self.index, &self.segs[pos], sift_pg_base::pg::context(self.segcx)) }?;
            self.seg = core::ptr::from_ref(seg.record()).cast_mut();
        }
        unsafe {
            sift_pg_base::host_result!(crate::col::pg_prim::sift_cpg_mem_assert(
                c"col_dv_settle".as_ptr(),
                &*self.cxt,
                crate::col::pg_prim::sift_cpg_mem_budget(2, 1, 1)
            ))
        }?;
        Ok(self.seg)
    }
    fn close_seg(&mut self) -> Result<(), SiftError> {
        if !self.seg.is_null() {
            let old = self.seg;
            self.seg = ptr::null_mut();
            unsafe { cseg_close_impl(Segment::from_ref(&*old)) }?;
        }
        Ok(())
    }
}
pub fn sift_rs_dv_settle_new(
    index: &HostRel,
    cxt: &HostMemCtx,
    segcx: &HostMemCtx,
    segs: &[SiftSegEntry],
) -> Box<DvSettleRs> {
    let (index, cxt, segcx) = (index.as_ptr(), cxt.as_ptr(), segcx.as_ptr());
    let mut imm: Vec<SiftSegEntry> = segs.iter().copied().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).collect();
    sift_host::sort::sort_unstable_by_key(&mut imm[..], |e| e.seg_gen);
    let nw = mask_words(SIFT_COL_UNIT_MAX_ROWS as usize);
    Box::new(DvSettleRs {
        index,
        cxt,
        segcx,
        segs: imm,
        seg: ptr::null_mut(),
        cur_gen: 0,
        rows: vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize],
        live: vec![0u64; nw],
        mask: vec![0u64; nw + 1],
    })
}
pub fn sift_rs_dv_settle_free(mut boxed: Box<DvSettleRs>) -> Result<(), SiftError> {
    boxed.close_seg()
}
impl DvSettleC {
    pub(super) fn decode(&mut self, slots: &[CSiftTomb]) {
        // SAFETY: `rec` has the size of a record.
        dv_decode_slots(slots, unsafe { &mut *self.rec.cast() });
    }
    /// The segments of the index and the record that was decoded last.
    pub(super) fn parts(&mut self) -> (&mut DvSettleRs, &CSiftDvRec) {
        // SAFETY: `dv_settle_begin_rs` made both, and they live as long as this value.
        unsafe { (&mut *self.rs.cast(), &*self.rec.cast()) }
    }
}
impl DvSettleRs {
    /// The segment of a record and the number of rows of its unit. None when the index no longer has these rows.
    fn open_unit(&mut self, rec: &CSiftDvRec) -> Result<Option<(*mut SiftColSegmentC, usize)>, SiftError> {
        let seg = self.open_seg(rec.generation)?;
        let Some(open) = (unsafe { seg.as_ref() }) else { return Ok(None) };
        let unit = unsafe { opt_slice(open.sbdir, open.nsb as usize) }.get(rec.desc.part as usize);
        Ok(unit.filter(|u| rec.desc.row_lo + rec.desc.span <= u.nrows).map(|u| (seg, u.nrows as usize)))
    }
    fn expand_rows(&mut self, rec: &CSiftDvRec) -> Result<&mut [u32], SiftError> {
        sift_cpg_mnt_dv_rows_cb(rec, &mut self.rows)?;
        Ok(&mut self.rows[..rec.desc.count as usize])
    }
    pub(super) fn any_live(&mut self, rec: &CSiftDvRec) -> Result<bool, SiftError> {
        let Some((seg, nrows)) = self.open_unit(rec)? else { return Ok(false) };
        let words = nrows.div_ceil(64);
        self.mask[..words].fill(0);
        unsafe {
            sift_cpg_mnt_dv_or_bits_cb(rec, &mut self.mask)?;
            cseg_live(Segment::from_ref(&*seg), rec.desc.part, &mut self.live)?;
        }
        Ok(self.mask[..words].iter().zip(&self.live).any(|(m, l)| m & l != 0))
    }
    /// Writes the keys of the rows of a record and returns their number.
    pub(super) fn keys(&mut self, rec: &CSiftDvRec, keys: &mut [u64]) -> Result<usize, SiftError> {
        let Some((seg, _)) = self.open_unit(rec)? else { return Ok(0) };
        let rows = self.expand_rows(rec)?;
        row_keys(unsafe { Segment::from_ref(&*seg) }, rec.desc.part, rows, keys)
    }
    /// As `keys`, for the rows that are live. `any_live` of the same record comes first.
    pub(super) fn live_keys(&mut self, rec: &CSiftDvRec, keys: &mut [u64]) -> Result<usize, SiftError> {
        let Some((seg, _)) = self.open_unit(rec)? else { return Ok(0) };
        self.expand_rows(rec)?;
        let (rows, live) = (&mut self.rows[..rec.desc.count as usize], &self.live);
        let n = retain_prefix(rows, |&r| (live[r as usize / 64] >> (r % 64)) & 1 != 0);
        row_keys(unsafe { Segment::from_ref(&*seg) }, rec.desc.part, &rows[..n], keys)
    }
    /// Takes the rows of a record out of their segment and returns how many were live.
    pub(super) fn clear(&mut self, rec: &CSiftDvRec) -> Result<u64, SiftError> {
        let Some((seg, _)) = self.open_unit(rec)? else { return Ok(0) };
        let rows = self.expand_rows(rec)?;
        let cleared = clear_rows(unsafe { Segment::from_ref(&*seg) }, rec.desc.part, rows)?;
        Ok(cleared.max(0) as u64)
    }
}
fn row_keys(seg: Segment<'_>, part: u32, rows: &[u32], keys: &mut [u64]) -> Result<usize, SiftError> {
    let keys = &mut keys[..rows.len()];
    if !rows.is_empty() {
        segment_row_keys(seg, part, rows, keys)?;
    }
    Ok(rows.len())
}
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_net_split_extents(
    old_ext: &[CSiftExtent],
    keep_pages: u32,
    add_ext: &[CSiftExtent],
    list_out: &mut [CSiftExtent],
    nlist_out: &mut c_int,
    rel_out: &mut [CSiftExtent],
    nrel_out: &mut c_int,
    blocks_out: &mut u64,
) -> bool {
    let mut left = keep_pages;
    let (mut nlist, mut nrel) = (0usize, 0usize);
    for &ex in old_ext {
        let n = ex.nblocks.min(left);
        left -= n;
        if n > 0 {
            list_out[nlist] = CSiftExtent { start: ex.start, nblocks: n };
            nlist += 1;
        }
        if n < ex.nblocks {
            rel_out[nrel] = CSiftExtent { start: ex.start + n, nblocks: ex.nblocks - n };
            nrel += 1;
        }
    }
    let mut blocks = 0u64;
    for &ex in add_ext {
        list_out[nlist] = ex;
        nlist += 1;
        blocks += u64::from(ex.nblocks);
    }
    *nlist_out = nlist as i32;
    *nrel_out = nrel as i32;
    *blocks_out = blocks;
    nlist <= SIFT_MAX_EXTENTS
}
pub(crate) fn sift_rs_maint_net_refresh_scan(
    index: &HostRel,
    scx: &mut PgMemCtx<'_>,
    segs: &[SiftSegEntry],
) -> Result<(), SiftError> {
    let (index, cx) = (index.as_ptr(), scx.mcxt().as_ptr());
    unsafe {
        let largest = segs.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| e.ndocs).max().unwrap_or(0);
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_DIRTY) == 0 || e.ndocs.saturating_mul(2) < largest {
                continue;
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let step = (|| -> Result<(), SiftError> {
                let seg = cseg_open_impl(&*index, e, scx.mcxt())?;
                let mut net = ptr::null_mut();
                let inner = (|| -> Result<(), SiftError> {
                    let handle = seg;
                    if net_due(handle)? {
                        net = net_build(handle)?.map_or(ptr::null_mut(), ptr::from_mut);
                    }
                    Ok(())
                })();
                let cl = cseg_close_impl(seg);
                inner?;
                cl?;
                if !net.is_null() {
                    host_result!(sift_cpg_mnt_net_write_cb(&*index, e, &mut *net))?;
                }
                Ok(())
            })();
            drop(_old_mcxt);
            scx.reset()?;
            step?;
        }
        Ok(())
    }
}
