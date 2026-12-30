use crate::SiftTermInfo;
use crate::bitmap_api::cur_next as sift_next;
use crate::chunk::sift_grp_tids;
use crate::consts::{SIFT_FIELD_BASE, SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_PREFIX_SEP};
use crate::dict_api::CSiftDict;
use crate::dict_read_api::sift_dict_scan;
use crate::host::{
    host_alloc_arr_checked, host_mcxt_create_checked, pg_mcxt_current, pg_mcxt_delete,
    pg_mcxt_reset, pg_pfree, raise_sift_err, unwrap_or_raise,
};
#[cfg(not(feature = "host-embed"))]
use crate::livebounds_api::pg_seg_index_nfields_pg;
use crate::livebounds_api::{
    pg_budget_check_label, pg_live2_dead_fields, seg_corrupt_msg, seg_live_of, seg_maint_budget,
    seg_post_open_local, segcache_get, segcache_ready,
};
use crate::livebounds_walk::sift_rs_doc_rank;
use crate::liveness::{live2_rs, seg_live_totals_rs, seg_page_live_rs};
use crate::posting_api::sift_post_cursor;
use crate::posting_tf_api::sift_post_group_tf;
#[cfg(not(feature = "host-embed"))]
use crate::seg_abi::SIFT_SEGFMT_FIELDDL;
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS,
};
use crate::segment::{
    docmap_rs, indexed_rs, seg_block_field_dl_rs, seg_docs_next_rs, seg_field_sums_rs,
    seg_nfields_rs, seg_page_rs,
};
use crate::walk_driver::{sift_rs_fdl_dead_sums, sift_rs_fdl_verify};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::walk_driver::FieldDlHost;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
const SIFT_SEGCACHE_FIELDDEAD: c_int = 4;
pub unsafe fn sift_seg_index_nfields(seg: *mut CSiftSegment) -> c_int {
    #[cfg(feature = "host-embed")]
    {
        let _ = seg;
        0
    }
    #[cfg(not(feature = "host-embed"))]
    {
        unsafe {
            let seg_ref = &*seg;
            if seg_ref.fmt >= SIFT_SEGFMT_FIELDDL {
                unwrap_or_raise(seg_nfields_rs(&mut *seg))
            } else {
                unwrap_or_raise(pg_seg_index_nfields_pg(seg_ref.index))
            }
        }
    }
}
struct FdlCtx {
    seg: *mut CSiftSegment,
    nf: c_int,
    dc: CSiftDocChunk,
    rows: [*const u16; SIFT_BLK_PAGES],
}
impl FdlCtx {
    unsafe fn new(seg: *mut CSiftSegment, nf: c_int) -> Self {
        Self {
            seg,
            nf,
            dc: FromZeros::new_zeroed(),
            rows: [ptr::null(); SIFT_BLK_PAGES],
        }
    }
}
#[inline]
pub(crate) unsafe fn doc_rank_local(
    dc: *const CSiftDocChunk,
    dm: *const CDocMap,
    page: c_int,
    off: c_int,
) -> u64 {
    unsafe {
        let p = page as usize;
        let dm = &*dm;
        let ix = &*dm.ix;
        sift_rs_doc_rank(
            (&*dc).rank_base,
            ix.before[p],
            dm.om.add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS),
            off,
        )
    }
}
impl FieldDlHost for FdlCtx {
    fn docs_next(&mut self, sb: u32) -> Result<Option<(u32, bool)>, SiftError> {
        let ok = unsafe { seg_docs_next_rs(&mut *self.seg, sb, &mut self.dc)? };
        Ok(ok.then_some((self.dc.sb, self.dc.dirty)))
    }

    fn page_present(
        &mut self,
        p: i32,
        out: &mut [u64; SIFT_OFFMASK_WORDS],
    ) -> Result<bool, SiftError> {
        unsafe {
            seg_page_rs(
                &mut *self.seg,
                &self.dc,
                p as usize,
                out.as_mut_ptr(),
                ptr::null_mut(),
            )
        }
    }

    fn page_live(&mut self, p: i32, out: &mut [u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        unsafe { seg_page_live_rs(&mut *self.seg, &self.dc, p as usize, out.as_mut_ptr()) }
    }

    fn load_block_field_dl(&mut self, b: i32, want: u32, f: i32) -> Result<(), SiftError> {
        unsafe {
            seg_block_field_dl_rs(
                &mut *self.seg,
                &self.dc,
                b as usize,
                want,
                f as usize,
                self.rows.as_mut_ptr(),
            )
        }
    }

    fn block_field_dl_row(&self, pg: usize) -> Option<&[u16]> {
        let p = self.rows[pg];
        if p.is_null() {
            None
        } else {
            // SAFETY: loaded row holds up to 512 u16 field lengths.
            Some(unsafe { opt_slice(p, 512) })
        }
    }

    fn doc_rank(&mut self, p: i32, off: i32) -> Result<u64, SiftError> {
        let dm = unsafe { indexed_rs(&mut *self.seg, &self.dc)? };
        Ok(unsafe { doc_rank_local(&raw const self.dc, dm, p, off) })
    }

    fn doc_fields(&mut self, p: i32, off: i32, out: &mut [u16]) -> Result<(), SiftError> {
        // SAFETY: `self.seg`, `self.dc`, and `out[..self.nf]` are valid.
        unsafe {
            sift_seg_doc_fields(
                self.seg,
                &raw const self.dc,
                p,
                off,
                ptr::null(),
                self.nf,
                out.as_mut_ptr(),
            );
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_seg_live_field_sums(seg: *mut CSiftSegment, sum_dl: *mut u64) {
    unsafe {
        let nf = unwrap_or_raise(seg_nfields_rs(&mut *seg));
        let nf_u = nf.max(0) as usize;
        unwrap_or_raise(seg_field_sums_rs(&mut *seg, sum_dl));
        let (flags, fmt, hdr) = {
            let s = &*seg;
            (s.entry.flags, s.fmt, &*s.hdr)
        };
        if (flags & SIFT_SEG_DIRTY) == 0 {
            return;
        }
        let sum_sl = opt_slice_mut(sum_dl, nf_u);
        if fmt >= SIFT_SEGFMT_LIVEROWS {
            let l = seg_live_of(&*seg);
            let l2 = &*unwrap_or_raise(live2_rs(&mut *seg));
            let mut dead = [0u64; SIFT_MAX_FIELDS];
            let ok = unwrap_or_raise(pg_live2_dead_fields(&l, &raw const l2.h, dead.as_mut_ptr()));
            if ok {
                for (dst, &d) in sum_sl.iter_mut().zip(dead.iter()) {
                    *dst -= d;
                }
                return;
            }
        }
        let mut ndocs: u64 = 0;
        let mut sum: u64 = 0;
        unwrap_or_raise(seg_live_totals_rs(&mut *seg, &mut ndocs, &mut sum));
        if ndocs < hdr.ndocs {
            let mut obj = ptr::null_mut();
            let mut handle = ptr::null_mut();
            let hit = unwrap_or_raise(segcache_get(
                seg,
                SIFT_SEGCACHE_FIELDDEAD,
                hdr.ndocs - ndocs,
                nf_u * size_of::<u64>(),
                &mut obj,
                &mut handle,
            ));
            let dead_ptr = obj.cast::<u64>();
            let dead = opt_slice_mut(dead_ptr, nf_u);
            if !hit {
                let mut fctx = FdlCtx::new(seg, nf);
                unwrap_or_raise(sift_rs_fdl_dead_sums(
                    &mut fctx, nf, hdr.sb_lo, hdr.sb_hi, dead,
                ));
                if !handle.is_null() {
                    segcache_ready(handle);
                }
            }
            for (dst, &d) in sum_sl.iter_mut().zip(dead.iter()) {
                *dst -= d;
            }
        }
    }
}
struct LegacyFields {
    seg: *mut CSiftSegment,
    nf: c_int,
    dl: *mut u16,
    cx: *mut sift_abi::HostMemCtx,
    tids: *mut u64,
    tf: *mut u8,
}
unsafe extern "C" fn legacy_term_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let lf = &*arg.cast::<LegacyFields>();
            let tbytes = opt_slice(term.cast::<u8>(), len.max(0) as usize);
            if tbytes.len() < 2 || tbytes[1] == SIFT_PREFIX_SEP {
                return true;
            }
            let f = usize::from(tbytes[0] - SIFT_FIELD_BASE);
            let c = seg_post_open_local(lf.seg, info, lf.cx);
            let cur = sift_post_cursor(c);
            let ndocs = (&*(&*lf.seg).hdr).ndocs as usize;
            let nf_u = lf.nf as usize;
            let dl_sl = opt_slice_mut(lf.dl, ndocs * nf_u);
            loop {
                let g_ptr = sift_next(cur);
                if g_ptr.is_null() {
                    break;
                }
                let g = &*g_ptr;
                let k = sift_grp_tids(g_ptr, ptr::null(), lf.tids);
                sift_post_group_tf(c, lf.tf);
                let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                let has = unwrap_or_raise(seg_docs_next_rs(&mut *lf.seg, g.gid, &mut dc));
                if !has || dc.sb != g.gid {
                    raise_sift_err(SiftError::invariant(format!(
                        "sift: a posting lies in SB {}, which has no docs",
                        g.gid
                    )));
                }
                let dm = unwrap_or_raise(indexed_rs(&mut *lf.seg, &dc));
                let ix = &*(&*dm).ix;
                let tids_sl = opt_slice(lf.tids, k as usize);
                let tf_sl = opt_slice(lf.tf, k as usize);
                for (&key, &tf_v) in tids_sl.iter().zip(tf_sl.iter()) {
                    let page = ((key >> 16) as usize) & (SIFT_SB_PAGES - 1);
                    let off = ((key & 0xFFFF) as i32) - 1;
                    if ix.rows[page].is_null() || off < 0 || off >= c_int::from(ix.rowlen[page]) {
                        let msg = format!(
                            "A posting of SB {} is at offset {} of page {}, which has no doc there.\0",
                            dc.sb,
                            off + 1,
                            page
                        );
                        let seg_ref = &*lf.seg;
                        let res = seg_corrupt_msg(
                            seg_ref.index,
                            seg_ref.entry.seg_gen,
                            msg.as_ptr().cast(),
                        );
                        drop(msg);
                        unwrap_or_raise(res);
                    }
                    let rank = doc_rank_local(&dc, dm, page as i32, off) as usize;
                    let slot = &mut dl_sl[rank * nf_u + f];
                    *slot = slot.saturating_add(u16::from(tf_v));
                }
            }
            pg_mcxt_reset(lf.cx);
            true
        }
    })
}
pub(crate) unsafe fn sift_seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut u16 {
    unsafe {
        let seg_ref = &*seg;
        let ndocs = (&*seg_ref.hdr).ndocs as usize;
        let bytes = ndocs * (nf as usize) * size_of::<u16>();
        let lim_kb = (seg_maint_budget() / 1024) as i32;
        unwrap_or_raise(pg_budget_check_label(
            bytes,
            lim_kb,
            c"the field lengths of a segment of an older format".as_ptr(),
            c"maintenance_work_mem".as_ptr(),
        ));
        let cur = pg_mcxt_current();
        let dl_ptr = host_alloc_arr_checked::<u16>(mcxt, ndocs * (nf as usize), true, true);
        let cx = host_mcxt_create_checked(cur, c"sift legacy field lengths", false);
        let tids_ptr = host_alloc_arr_checked::<u64>(cur, SIFT_GRP_MAXTIDS, false, false);
        let tf_ptr =
            host_alloc_arr_checked::<u8>(cur, SIFT_GRP_MAXTIDS + SIFT_KERN_PAD, false, false);
        let mut lf = LegacyFields {
            seg,
            nf,
            dl: dl_ptr,
            cx,
            tids: tids_ptr,
            tf: tf_ptr,
        };
        let lo = SIFT_FIELD_BASE as c_char;
        let hi = (SIFT_FIELD_BASE + (nf as u8)) as c_char;
        sift_dict_scan(
            seg_ref.dict.cast::<CSiftDict>(),
            &lo,
            1,
            &hi,
            1,
            Some(legacy_term_cb),
            (&raw mut lf).cast(),
        );
        pg_mcxt_delete(cx);
        pg_pfree(tids_ptr);
        pg_pfree(tf_ptr);
        lf.dl
    }
}
pub(crate) unsafe fn sift_seg_field_avgdl_ref(seg: *mut CSiftSegment, field: c_int) -> f32 {
    unsafe {
        let dm = &*unwrap_or_raise(docmap_rs(&mut *seg));
        let hdr = &*(&*seg).hdr;
        let ft = dm.ft;
        if ft.is_null() || (field as u32) >= (&*ft).nfields {
            return hdr.avgdl_ref;
        }
        ((&*ft).sum_dl[field as usize] as f64 / (hdr.ndocs as f64)) as f32
    }
}
pub(crate) unsafe fn sift_seg_doc_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    field: c_int,
) -> u16 {
    unsafe {
        if !legacy.is_null() {
            let dm = unwrap_or_raise(indexed_rs(&mut *seg, &*dc));
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            let idx = rank * (nf as usize) + (field as usize);
            return opt_slice(legacy, idx + 1)[idx];
        }
        let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
        let blk = (page / (SIFT_BLK_PAGES as i32)) as usize;
        let pg = (page % (SIFT_BLK_PAGES as i32)) as usize;
        unwrap_or_raise(seg_block_field_dl_rs(
            &mut *seg,
            &*dc,
            blk,
            1u32 << pg,
            field as usize,
            rows.as_mut_ptr(),
        ));
        opt_slice(rows[pg], (off as usize) + 1)[off as usize]
    }
}
pub(crate) unsafe fn sift_seg_doc_fields(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    out: *mut u16,
) {
    unsafe {
        let nf_u = nf.max(0) as usize;
        if !legacy.is_null() {
            let dm = unwrap_or_raise(indexed_rs(&mut *seg, &*dc));
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            let base = rank * nf_u;
            let src = &opt_slice(legacy, base + nf_u)[base..base + nf_u];
            sift_pg_base::guard::copy_opt(src.as_ptr(), out, nf_u);
            return;
        }
        let blk = (page / (SIFT_BLK_PAGES as i32)) as usize;
        let pg = (page % (SIFT_BLK_PAGES as i32)) as usize;
        let out_sl = opt_slice_mut(out, nf_u);
        for (f, dst) in out_sl.iter_mut().enumerate() {
            let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
            unwrap_or_raise(seg_block_field_dl_rs(
                &mut *seg,
                &*dc,
                blk,
                1u32 << pg,
                f,
                rows.as_mut_ptr(),
            ));
            *dst = opt_slice(rows[pg], (off as usize) + 1)[off as usize];
        }
    }
}
pub(crate) unsafe fn sift_seg_verify_fields(seg: *mut CSiftSegment) {
    unsafe {
        let nf = unwrap_or_raise(seg_nfields_rs(&mut *seg));
        let nf_u = nf.max(0) as usize;
        let want = sift_seg_legacy_field_dl(seg, nf, pg_mcxt_current());
        let mut stored = [0u64; SIFT_MAX_FIELDS];
        unwrap_or_raise(seg_field_sums_rs(&mut *seg, stored.as_mut_ptr()));
        let dm = &*unwrap_or_raise(docmap_rs(&mut *seg));
        let hdr = &*(&*seg).hdr;
        let mut fctx = FdlCtx::new(seg, nf);
        let res = sift_rs_fdl_verify(
            &mut fctx,
            nf,
            hdr.sb_lo,
            hdr.sb_hi,
            opt_slice(want, (hdr.ndocs as usize) * nf_u),
            &stored[..nf_u],
            &(&*dm.ft).ndocs_nz[..nf_u],
        );
        pg_pfree(want);
        unwrap_or_raise(res);
    }
}
