use crate::SiftTermInfo;
use crate::bitmap_api::cur_next as sift_next;
use crate::chunk::sift_grp_tids;
use crate::consts::{SIFT_FIELD_BASE, SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_PREFIX_SEP};
use crate::dispatch::live::Cached;
use crate::host::{
    host_alloc_arr_checked, host_mcxt_create_checked, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset, pg_pfree,
    unwrap_or_raise,
};
#[cfg(feature = "host-pg")]
use crate::livebounds_api::pg_seg_index_nfields_pg;
use crate::livebounds_api::{
    pg_budget_check_label, pg_live2_dead_fields, seg_corrupt_msg, seg_live_of, seg_maint_budget, seg_post_open_local,
    segcache_get,
};
use crate::liveness::{live2_rs, seg_live_totals_rs, seg_page_live_rs};
use crate::posting::PostingSlice;
use crate::posting_api::sift_post_cursor;
use crate::posting_tf_api::sift_post_group_tf;
use crate::seg_abi::OffsetMask;
#[cfg(feature = "host-pg")]
use crate::seg_abi::SIFT_SEGFMT_FIELDDL;
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_LIVEROWS,
};
use crate::segment::{
    docmap_rs, field_block, indexed_rs, seg_docs_next_rs, seg_field_sums_rs, seg_nfields_rs, seg_page_rs,
};

use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::walk_driver::{FieldDlHost, compute_dead_field_sums, verify_segment_fields};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
const SIFT_SEGCACHE_FIELDDEAD: c_int = 4;
pub unsafe fn sift_seg_index_nfields(seg: &mut CSiftSegment) -> c_int {
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = seg;
        0
    }
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            let seg_ref = &*seg;
            if seg_ref.fmt >= SIFT_SEGFMT_FIELDDL {
                unwrap_or_raise(seg_nfields_rs(seg))
            } else {
                unwrap_or_raise(pg_seg_index_nfields_pg(seg_ref.index()))
            }
        }
    }
}
struct FdlCtx<'a> {
    seg: &'a mut CSiftSegment,
    nf: c_int,
    dc: CSiftDocChunk,
}
impl<'a> FdlCtx<'a> {
    fn new(seg: &'a mut CSiftSegment, nf: c_int) -> Self {
        Self { seg, nf, dc: FromZeros::new_zeroed() }
    }
}
#[inline]
pub(crate) unsafe fn doc_rank_local(dc: &CSiftDocChunk, dm: &CDocMap, page: c_int, off: c_int) -> u64 {
    unsafe {
        let p = page as usize;
        let ix = &*dm.ix;
        let mask = dm.om.add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS);
        sift_bm25::walk_verify::doc_rank(dc.rank_base, ix.before[p], &*mask.cast(), off as usize)
    }
}
impl FieldDlHost<SIFT_BLK_PAGES> for FdlCtx<'_> {
    const SUPERBLOCK_PAGES: usize = SIFT_SB_PAGES;
    fn docs_next(&mut self, sb: u32) -> Result<Option<(u32, bool)>, SiftError> {
        let ok = unsafe { seg_docs_next_rs(self.seg, sb, &mut self.dc)? };
        Ok(ok.then_some((self.dc.sb, self.dc.dirty)))
    }

    fn page_present(&mut self, p: i32, out: &mut OffsetMask) -> Result<bool, SiftError> {
        unsafe { Ok(seg_page_rs(self.seg, &self.dc, p as usize, Some(out))?.is_some()) }
    }

    fn page_live(&mut self, p: i32, out: &mut OffsetMask) -> Result<(), SiftError> {
        unsafe { seg_page_live_rs(self.seg, &self.dc, p as usize, out) }
    }

    fn field_block(
        &mut self,
        block: usize,
        want: u32,
        field: usize,
    ) -> Result<[Option<&[u16]>; SIFT_BLK_PAGES], SiftError> {
        unsafe { field_block(self.seg, &self.dc, block, want, field) }
    }

    fn doc_rank(&mut self, p: i32, off: i32) -> Result<u64, SiftError> {
        let dm = unsafe { indexed_rs(self.seg, &self.dc)? };
        Ok(unsafe { doc_rank_local(&self.dc, dm, p, off) })
    }

    fn doc_fields(&mut self, p: i32, off: i32, out: &mut [u16]) -> Result<(), SiftError> {
        unsafe {
            sift_seg_doc_fields(self.seg, &self.dc, p, off, &[], &mut out[..self.nf as usize]);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_seg_live_field_sums(seg: &mut CSiftSegment, sum_dl: &mut [u64; SIFT_MAX_FIELDS]) {
    unsafe {
        let nf = unwrap_or_raise(seg_nfields_rs(seg));
        let nf_u = nf.max(0) as usize;
        unwrap_or_raise(seg_field_sums_rs(seg, sum_dl));
        if seg.entry.flags & SIFT_SEG_DIRTY == 0 {
            return;
        }
        let sum_sl = &mut sum_dl[..nf_u];
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
            let l = seg_live_of(&*seg);
            let l2 = &*unwrap_or_raise(live2_rs(seg));
            let mut dead = [0u64; SIFT_MAX_FIELDS];
            let ok = unwrap_or_raise(pg_live2_dead_fields(&l, &l2.h, &mut dead));
            if ok {
                for (dst, &d) in sum_sl.iter_mut().zip(dead.iter()) {
                    *dst -= d;
                }
                return;
            }
        }
        let (ndocs, _) = unwrap_or_raise(seg_live_totals_rs(seg));
        let total = seg.header().ndocs;
        if ndocs < total {
            let Cached { hit, obj, handle } =
                unwrap_or_raise(segcache_get(seg, SIFT_SEGCACHE_FIELDDEAD, total - ndocs, nf_u * size_of::<u64>()));
            let dead_ptr = obj.cast::<u64>();
            let dead = opt_slice_mut(dead_ptr, nf_u);
            if !hit {
                let (lo, hi) = (seg.header().sb_lo, seg.header().sb_hi);
                let mut fctx = FdlCtx::new(seg, nf);
                unwrap_or_raise(compute_dead_field_sums(&mut fctx, nf_u, lo, hi, dead));
                if let Some(pin) = handle {
                    pin.ready();
                }
            }
            for (dst, &d) in sum_sl.iter_mut().zip(dead.iter()) {
                *dst -= d;
            }
        }
    }
}
struct LegacyFields<'a> {
    nf: usize,
    dl: &'a mut [u16],
    cx: &'a sift_abi::HostMemCtx,
    tids: &'a mut [core::mem::MaybeUninit<u64>],
    tf: &'a mut [core::mem::MaybeUninit<u8>],
}
unsafe fn add_legacy_term(
    seg: &mut CSiftSegment,
    lf: &mut LegacyFields<'_>,
    tbytes: &[u8],
    info: &SiftTermInfo,
) -> Result<bool, SiftError> {
    unsafe {
        if tbytes.len() < 2 || tbytes[1] == SIFT_PREFIX_SEP {
            return Ok(true);
        }
        let f = usize::from(tbytes[0] - SIFT_FIELD_BASE);
        let c = seg_post_open_local(seg, info, Some(lf.cx));
        let cur = sift_post_cursor(c);
        while let Some(g) = sift_next(&mut *cur) {
            let k = sift_grp_tids(g, None, lf.tids);
            sift_post_group_tf(c, lf.tf.as_mut_ptr().cast());
            let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
            let has = seg_docs_next_rs(seg, g.gid, &mut dc)?;
            if !has || dc.sb != g.gid {
                return Err(SiftError::invariant(format!("sift: a posting lies in SB {}, which has no docs", g.gid)));
            }
            let dm = core::ptr::from_mut(indexed_rs(seg, &dc)?);
            let ix = &*(*dm).ix;
            for (key, tf) in lf.tids[..k as usize].iter().zip(&lf.tf[..k as usize]) {
                // Both kernels initialized the first k entries of this group.
                let (key, tf_v) = (*key.as_ptr(), *tf.as_ptr());
                let page = ((key >> 16) as usize) & (SIFT_SB_PAGES - 1);
                let off = ((key & 0xFFFF) as i32) - 1;
                if ix.rows[page].is_null() || off < 0 || off >= c_int::from(ix.rowlen[page]) {
                    let msg = format!(
                        "A posting of SB {} is at offset {} of page {}, which has no doc there.\0",
                        dc.sb,
                        off + 1,
                        page
                    );
                    let seg_ref = &*seg;
                    seg_corrupt_msg(
                        seg_ref.index(),
                        seg_ref.entry.seg_gen,
                        core::ffi::CStr::from_ptr(msg.as_ptr().cast()),
                    )?;
                }
                let rank = doc_rank_local(&dc, &*dm, page as i32, off) as usize;
                let slot = &mut lf.dl[rank * lf.nf + f];
                *slot = slot.saturating_add(u16::from(tf_v));
            }
        }
        pg_mcxt_reset(Some(lf.cx));
        Ok(true)
    }
}
pub(crate) unsafe fn sift_seg_legacy_field_dl(
    seg: &mut CSiftSegment,
    nf: c_int,
    mcxt: Option<&sift_abi::HostMemCtx>,
) -> PostingSlice<u16> {
    unsafe {
        let seg_ref = &*seg;
        let ndocs = seg_ref.header().ndocs as usize;
        let bytes = ndocs * (nf as usize) * size_of::<u16>();
        let lim_kb = (seg_maint_budget() / 1024) as i32;
        unwrap_or_raise(pg_budget_check_label(
            bytes,
            lim_kb,
            c"the field lengths of a segment of an older format",
            c"maintenance_work_mem",
        ));
        let cur = pg_mcxt_current();
        let dl_ptr = host_alloc_arr_checked::<u16>(mcxt, ndocs * (nf as usize), true, true).as_mut_ptr().cast::<u16>();
        let cx = host_mcxt_create_checked(cur.as_ref(), c"sift legacy field lengths", false);
        let tids_ptr =
            host_alloc_arr_checked::<u64>(cur.as_ref(), SIFT_GRP_MAXTIDS, false, false).as_mut_ptr().cast::<u64>();
        let tf_ptr = host_alloc_arr_checked::<u8>(cur.as_ref(), SIFT_GRP_MAXTIDS + SIFT_KERN_PAD, false, false)
            .as_mut_ptr()
            .cast::<u8>();
        let mut lf = LegacyFields {
            nf: nf as usize,
            dl: opt_slice_mut(dl_ptr, ndocs * nf as usize),
            cx: cx,
            tids: opt_slice_mut(tids_ptr.cast(), SIFT_GRP_MAXTIDS),
            tf: opt_slice_mut(tf_ptr.cast(), SIFT_GRP_MAXTIDS + SIFT_KERN_PAD),
        };
        let hi = SIFT_FIELD_BASE + (nf as u8);
        let dict = &mut *seg.dict;
        unwrap_or_raise(
            dict.scan(Some(&[SIFT_FIELD_BASE]), Some(&[hi]), |term, info| add_legacy_term(seg, &mut lf, term, info)),
        );
        pg_mcxt_delete(Some(cx));
        pg_pfree(tids_ptr);
        pg_pfree(tf_ptr);
        PostingSlice::bind(lf.dl)
    }
}
pub(crate) unsafe fn sift_seg_field_avgdl_ref(seg: &mut CSiftSegment, field: c_int) -> f32 {
    unsafe {
        let dm = core::ptr::from_mut(unwrap_or_raise(docmap_rs(seg)));
        let hdr = seg.header();
        let dm = &*dm;
        let ft = dm.ft;
        if ft.is_null() || (field as u32) >= (&*ft).nfields {
            return hdr.avgdl_ref;
        }
        ((&*ft).sum_dl[field as usize] as f64 / (hdr.ndocs as f64)) as f32
    }
}
pub(crate) unsafe fn sift_seg_doc_field_dl(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: c_int,
    off: c_int,
    field: c_int,
) -> u16 {
    let page = page as usize;
    let (blk, pg) = (page / SIFT_BLK_PAGES, page % SIFT_BLK_PAGES);
    let rows = unwrap_or_raise(unsafe { field_block(seg, dc, blk, 1u32 << pg, field as usize) });
    let Some(row) = rows[pg] else {
        crate::host::raise_sift_err(SiftError::invariant("a field length is missing for a document"))
    };
    row[off as usize]
}
pub(crate) unsafe fn legacy_row<'a>(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: &'a [u16],
    nf: usize,
) -> &'a [u16] {
    let dm = unwrap_or_raise(unsafe { indexed_rs(seg, dc) });
    let base = unsafe { doc_rank_local(dc, dm, page, off) } as usize * nf;
    &legacy[base..base + nf]
}
pub(crate) unsafe fn sift_seg_doc_fields(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: &[u16],
    out: &mut [u16],
) {
    unsafe {
        if !legacy.is_empty() {
            out.copy_from_slice(legacy_row(seg, dc, page, off, legacy, out.len()));
            return;
        }
        for (field, dst) in out.iter_mut().enumerate() {
            *dst = sift_seg_doc_field_dl(seg, dc, page, off, field as c_int);
        }
    }
}
pub(crate) unsafe fn sift_seg_verify_fields(seg: &mut CSiftSegment) {
    unsafe {
        let nf = unwrap_or_raise(seg_nfields_rs(seg));
        let nf_u = nf.max(0) as usize;
        let want = sift_seg_legacy_field_dl(seg, nf, pg_mcxt_current().as_ref());
        let mut stored = [0u64; SIFT_MAX_FIELDS];
        unwrap_or_raise(seg_field_sums_rs(seg, &mut stored));
        let dm = core::ptr::from_mut(unwrap_or_raise(docmap_rs(seg)));
        let (lo, hi) = (seg.header().sb_lo, seg.header().sb_hi);
        let mut fctx = FdlCtx::new(seg, nf);
        let res =
            verify_segment_fields(&mut fctx, nf_u, lo, hi, &want, &stored[..nf_u], &(&*(*dm).ft).ndocs_nz[..nf_u]);
        pg_pfree(want.as_ptr().cast_mut());
        unwrap_or_raise(res);
    }
}
