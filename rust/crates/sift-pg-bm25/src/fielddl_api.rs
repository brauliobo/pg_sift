use crate::SiftTermInfo;
use crate::bitmap_api::cur_next as sift_next;
use crate::chunk::sift_grp_tids;
use crate::consts::{SIFT_FIELD_BASE, SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_PREFIX_SEP};
use crate::dict_api::CSiftDict;
use crate::dict_read_api::sift_dict_scan;
use crate::host::{
    host_alloc_arr_checked, host_mcxt_create_checked, pg_mcxt_current, pg_mcxt_delete,
    pg_mcxt_reset, pg_pfree,
};
#[cfg(not(feature = "host-embed"))]
use crate::livebounds_api::pg_seg_index_nfields_pg;
use crate::livebounds_api::{
    pg_budget_check_label, pg_live2_dead_fields, seg_corrupt_msg, seg_live_of, seg_maint_budget,
    seg_post_open_local, segcache_get, segcache_ready,
};
use crate::livebounds_walk::sift_rs_doc_rank;
use crate::liveness::{sift_rs_r3_live2, sift_rs_r3_seg_live_totals, sift_rs_r3_seg_page_live};
use crate::posting_api::sift_post_cursor;
use crate::posting_tf_api::sift_post_group_tf;
use crate::query_api::{check_r3, copy_c_field};
#[cfg(not(feature = "host-embed"))]
use crate::seg_abi::SIFT_SEGFMT_FIELDDL;
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS,
};
use crate::segment::{
    sift_rs_r3_docmap, sift_rs_r3_indexed, sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_docs_next,
    sift_rs_r3_seg_field_sums, sift_rs_r3_seg_nfields, sift_rs_r3_seg_page,
};
use crate::walk_driver::{sift_rs_fdl_dead_sums, sift_rs_fdl_verify};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::walk_driver::FieldDlHost;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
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
        let mut nf: c_int = 0;
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            if (*seg).fmt >= SIFT_SEGFMT_FIELDDL {
                sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb)
            } else {
                pg_seg_index_nfields_pg((*seg).index, &mut nf, &mut eb)
            }
        };
        check_r3(st, &eb);
        nf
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
        let ix = &*(*dm).ix;
        sift_rs_doc_rank(
            (*dc).rank_base,
            ix.before[p],
            (*dm)
                .om
                .add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS),
            off,
        )
    }
}
impl FieldDlHost for FdlCtx {
    fn docs_next(&mut self, sb: u32) -> Result<Option<(u32, bool)>, SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut ok = false;
        // SAFETY: `self.seg` is valid for the duration of the scan.
        let st =
            unsafe { sift_rs_r3_seg_docs_next(self.seg, sb, &raw mut self.dc, &mut ok, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(ok.then_some((self.dc.sb, self.dc.dirty)))
    }

    fn page_present(
        &mut self,
        p: i32,
        out: &mut [u64; SIFT_OFFMASK_WORDS],
    ) -> Result<bool, SiftError> {
        let mut eb = SiftErrBuf::default();
        let mut ok = false;
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe {
            sift_rs_r3_seg_page(
                self.seg,
                &raw const self.dc,
                p,
                out.as_mut_ptr(),
                ptr::null_mut(),
                &mut ok,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(ok)
    }

    fn page_live(&mut self, p: i32, out: &mut [u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe {
            sift_rs_r3_seg_page_live(self.seg, &raw const self.dc, p, out.as_mut_ptr(), &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn load_block_field_dl(&mut self, b: i32, want: u32, f: i32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe {
            sift_rs_r3_seg_block_field_dl(
                self.seg,
                &self.dc,
                b,
                want,
                f,
                self.rows.as_mut_ptr(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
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
        let mut dm = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe { sift_rs_r3_indexed(self.seg, &self.dc, &mut dm, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        // SAFETY: `dm` is valid after `sift_rs_r3_indexed` succeeds.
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
    let mut nf: c_int = 0;
    let mut eb = SiftErrBuf::default();
    unsafe {
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        check_r3(sift_rs_r3_seg_field_sums(&mut *seg, sum_dl, &mut eb), &eb);
        if ((*seg).entry.flags & SIFT_SEG_DIRTY) == 0 {
            return;
        }
        if (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            let l = seg_live_of(&*seg);
            let mut l2 = ptr::null_mut();
            check_r3(sift_rs_r3_live2(&mut *seg, &mut l2, &mut eb), &eb);
            let mut dead = [0u64; SIFT_MAX_FIELDS];
            let mut ok = false;
            check_r3(
                pg_live2_dead_fields(&l, &raw const (*l2).h, dead.as_mut_ptr(), &mut ok, &mut eb),
                &eb,
            );
            if ok {
                for (f, &d) in dead.iter().enumerate().take(nf as usize) {
                    *sum_dl.add(f) -= d;
                }
                return;
            }
        }
        let mut ndocs: u64 = 0;
        let mut sum: u64 = 0;
        check_r3(
            sift_rs_r3_seg_live_totals(&mut *seg, &mut ndocs, &mut sum, &mut eb),
            &eb,
        );
        if ndocs < (*(*seg).hdr).ndocs {
            let mut obj = ptr::null_mut();
            let mut handle = ptr::null_mut();
            let mut hit = false;
            check_r3(
                segcache_get(
                    seg,
                    SIFT_SEGCACHE_FIELDDEAD,
                    (*(*seg).hdr).ndocs - ndocs,
                    (nf as usize) * size_of::<u64>(),
                    &mut obj,
                    &mut handle,
                    &mut hit,
                    &mut eb,
                ),
                &eb,
            );
            let dead = obj.cast::<u64>();
            if !hit {
                let mut fctx = FdlCtx::new(seg, nf);
                let st = crate::guard::run_ffi(&mut eb, || {
                    sift_rs_fdl_dead_sums(
                        &mut fctx,
                        nf,
                        (*(*seg).hdr).sb_lo,
                        (*(*seg).hdr).sb_hi,
                        opt_slice_mut(dead, nf.max(0) as usize),
                    )
                });
                check_r3(st, &eb);
                if !handle.is_null() {
                    segcache_ready(handle);
                }
            }
            for f in 0..(nf as usize) {
                *sum_dl.add(f) -= *dead.add(f);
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
    let lf = arg.cast::<LegacyFields>();
    unsafe {
        if len < 2 || *term.add(1).cast::<u8>() == SIFT_PREFIX_SEP {
            return true;
        }
        let f = usize::from(*term.cast::<u8>() - SIFT_FIELD_BASE);
        let c = seg_post_open_local((*lf).seg, info, (*lf).cx);
        let cur = sift_post_cursor(c);
        let mut eb = SiftErrBuf::default();
        loop {
            let g = sift_next(cur);
            if g.is_null() {
                break;
            }
            let k = sift_grp_tids(g, ptr::null(), (*lf).tids);
            sift_post_group_tf(c, (*lf).tf);
            let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
            let mut has = false;
            check_r3(
                sift_rs_r3_seg_docs_next((*lf).seg, (*g).gid, &mut dc, &mut has, &mut eb),
                &eb,
            );
            if !has || dc.sb != (*g).gid {
                let msg = format!("sift: a posting lies in SB {}, which has no docs", (*g).gid);
                eb.status = SiftStatus::ErrInvariant as u32;
                copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
                drop(msg);
                check_r3(SiftStatus::ErrInvariant, &eb);
            }
            let mut dm = ptr::null_mut();
            check_r3(sift_rs_r3_indexed((*lf).seg, &dc, &mut dm, &mut eb), &eb);
            for j in 0..(k as usize) {
                let key = *(*lf).tids.add(j);
                let page = ((key >> 16) as usize) & (SIFT_SB_PAGES - 1);
                let off = ((key & 0xFFFF) as i32) - 1;
                if (*(*dm).ix).rows[page].is_null()
                    || off < 0
                    || off >= c_int::from((*(*dm).ix).rowlen[page])
                {
                    let msg = format!(
                        "A posting of SB {} is at offset {} of page {}, which has no doc there.\0",
                        dc.sb,
                        off + 1,
                        page
                    );
                    let cst = seg_corrupt_msg(
                        (*(*lf).seg).index,
                        (*(*lf).seg).entry.seg_gen,
                        msg.as_ptr().cast(),
                        &mut eb,
                    );
                    drop(msg);
                    check_r3(cst, &eb);
                }
                let rank = doc_rank_local(&dc, dm, page as i32, off) as usize;
                let slot = (*lf).dl.add(rank * ((*lf).nf as usize) + f);
                *slot = (*slot).saturating_add(u16::from(*(*lf).tf.add(j)));
            }
        }
        pg_mcxt_reset((*lf).cx);
        true
    }
}
pub(crate) unsafe fn sift_seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut u16 {
    let mut eb = SiftErrBuf::default();
    unsafe {
        let bytes = ((*(*seg).hdr).ndocs as usize) * (nf as usize) * size_of::<u16>();
        let lim_kb = (seg_maint_budget() / 1024) as i32;
        check_r3(
            pg_budget_check_label(
                bytes,
                lim_kb,
                c"the field lengths of a segment of an older format".as_ptr(),
                c"maintenance_work_mem".as_ptr(),
                &mut eb,
            ),
            &eb,
        );
        let cur = pg_mcxt_current();
        let dl_ptr = host_alloc_arr_checked::<u16>(
            mcxt,
            ((*(*seg).hdr).ndocs as usize) * (nf as usize),
            true,
            true,
        );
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
            (*seg).dict.cast::<CSiftDict>(),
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
    let mut dm = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    unsafe {
        check_r3(sift_rs_r3_docmap(&mut *seg, &mut dm, &mut eb), &eb);
        let ft = (*dm).ft;
        if ft.is_null() || (field as u32) >= (*ft).nfields {
            return (*(*seg).hdr).avgdl_ref;
        }
        ((*ft).sum_dl[field as usize] as f64 / ((*(*seg).hdr).ndocs as f64)) as f32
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
    let mut eb = SiftErrBuf::default();
    unsafe {
        if !legacy.is_null() {
            let mut dm = ptr::null_mut();
            check_r3(sift_rs_r3_indexed(seg, &*dc, &mut dm, &mut eb), &eb);
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            return *legacy.add(rank * (nf as usize) + (field as usize));
        }
        let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
        let blk = page / (SIFT_BLK_PAGES as i32);
        let pg = (page % (SIFT_BLK_PAGES as i32)) as usize;
        check_r3(
            sift_rs_r3_seg_block_field_dl(
                seg,
                &*dc,
                blk,
                1u32 << pg,
                field,
                rows.as_mut_ptr(),
                &mut eb,
            ),
            &eb,
        );
        *rows[pg].add(off as usize)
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
    let mut eb = SiftErrBuf::default();
    unsafe {
        if !legacy.is_null() {
            let mut dm = ptr::null_mut();
            check_r3(sift_rs_r3_indexed(seg, &*dc, &mut dm, &mut eb), &eb);
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            ptr::copy_nonoverlapping(legacy.add(rank * (nf as usize)), out, nf as usize);
            return;
        }
        let blk = page / (SIFT_BLK_PAGES as i32);
        let pg = (page % (SIFT_BLK_PAGES as i32)) as usize;
        for f in 0..nf {
            let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
            check_r3(
                sift_rs_r3_seg_block_field_dl(
                    seg,
                    &*dc,
                    blk,
                    1u32 << pg,
                    f,
                    rows.as_mut_ptr(),
                    &mut eb,
                ),
                &eb,
            );
            *out.add(f as usize) = *rows[pg].add(off as usize);
        }
    }
}
pub(crate) unsafe fn sift_seg_verify_fields(seg: *mut CSiftSegment) {
    let mut nf: c_int = 0;
    let mut eb = SiftErrBuf::default();
    unsafe {
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        let want = sift_seg_legacy_field_dl(seg, nf, pg_mcxt_current());
        let mut stored = [0u64; SIFT_MAX_FIELDS];
        check_r3(
            sift_rs_r3_seg_field_sums(&mut *seg, stored.as_mut_ptr(), &mut eb),
            &eb,
        );
        let mut dm = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(&mut *seg, &mut dm, &mut eb), &eb);
        let mut fctx = FdlCtx::new(seg, nf);
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_fdl_verify(
                &mut fctx,
                nf,
                (*(*seg).hdr).sb_lo,
                (*(*seg).hdr).sb_hi,
                opt_slice(want, ((*(*seg).hdr).ndocs as usize) * (nf as usize)),
                opt_slice(stored.as_ptr(), nf.max(0) as usize),
                opt_slice((*(*dm).ft).ndocs_nz.as_ptr(), nf.max(0) as usize),
            )
        });
        pg_pfree(want);
        check_r3(st, &eb);
    }
}
