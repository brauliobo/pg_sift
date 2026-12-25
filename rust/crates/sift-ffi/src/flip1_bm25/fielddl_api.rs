//! Direct C-ABI entrypoints for per-field document lengths (split from `livebounds_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::{check_r3, copy_c_field};
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::bitmap_api::cur_next as sift_next;
use crate::flip1_bm25::chunk::sift_grp_tids;
use crate::flip1_bm25::dict_api::CSiftDict;
use crate::flip1_bm25::dict_read_api::sift_dict_scan;
#[cfg(not(feature = "host-embed"))]
use crate::flip1_bm25::livebounds_api::r3_host_seg_index_nfields_pg;
use crate::flip1_bm25::livebounds_api::{
    r3_host_budget_check_label, r3_host_live2_dead_fields, r3_seg_corrupt_msg, r3_seg_maint_budget,
    r3_seg_segcache_get, r3_seg_segcache_ready, seg_live_of, seg_post_open_local,
};
use crate::flip1_bm25::livebounds_walk::sift_rs_doc_rank;
use crate::flip1_bm25::posting_api::sift_post_cursor;
use crate::flip1_bm25::posting_tf_api::sift_post_group_tf;
use crate::flip1_bm25::walk_driver_ffi::{
    SiftFieldDlOps, sift_rs_fdl_dead_sums, sift_rs_fdl_verify,
};
use crate::r3_bm25_ffi::host::{
    host_alloc_arr_checked, host_mcxt_create_checked, r3_host_mcxt_current, r3_host_mcxt_delete,
    r3_host_mcxt_reset, r3_host_pfree,
};
use crate::r3_bm25_ffi::liveness::{
    sift_rs_r3_live2, sift_rs_r3_seg_live_totals, sift_rs_r3_seg_page_live,
};
#[cfg(not(feature = "host-embed"))]
use crate::r3_bm25_ffi::seg_abi::SIFT_SEGFMT_FIELDDL;
use crate::r3_bm25_ffi::seg_abi::{
    CDocMap, CLive2, CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS,
};
use crate::r3_bm25_ffi::segment::{
    sift_rs_r3_docmap, sift_rs_r3_indexed, sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_docs_next,
    sift_rs_r3_seg_field_sums, sift_rs_r3_seg_nfields, sift_rs_r3_seg_page,
};

const SIFT_KERN_PAD: usize = 64;
const SIFT_GRP_MAXTIDS: usize = 256 * 512;
const SIFT_FIELD_BASE: u8 = 0x10;
const SIFT_PREFIX_SEP: u8 = 0x1E;
const SIFT_SEGCACHE_FIELDDEAD: c_int = 4;

/// Returns number of fields of `seg`'s index (`sift_seg_index_nfields`).
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_index_nfields(seg: *mut CSiftSegment) -> c_int {
    #[cfg(feature = "host-embed")]
    {
        let _ = seg;
        0
    }
    #[cfg(not(feature = "host-embed"))]
    {
        let mut nf: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads segment nfields or falls back to PG index analyzer config.
        let st = unsafe {
            if (*seg).fmt >= SIFT_SEGFMT_FIELDDL {
                sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb)
            } else {
                r3_host_seg_index_nfields_pg((*seg).index, &mut nf, &mut eb)
            }
        };
        // SAFETY: zero live `Drop` locals.
        unsafe { check_r3(st, &eb) };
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
            // SAFETY: `CSiftDocChunk` is POD.
            dc: unsafe { MaybeUninit::zeroed().assume_init() },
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
    // SAFETY: `dc`, `dm`, and `(*dm).ix` are valid.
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

unsafe extern "C" fn fdl_docs_next(
    c: *mut c_void,
    sb: u32,
    csb: *mut u32,
    dirty: *mut bool,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    // SAFETY: advances to next doc SB >= `sb`.
    unsafe {
        let st = sift_rs_r3_seg_docs_next((*f).seg, sb, &raw mut (*f).dc, ok, eb);
        if st == SiftStatus::Ok && *ok {
            *csb = (*f).dc.sb;
            *dirty = (*f).dc.dirty;
        }
        st
    }
}

unsafe extern "C" fn fdl_page_present(
    c: *mut c_void,
    p: c_int,
    out: *mut u64,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    // SAFETY: reads page presence mask.
    unsafe {
        sift_rs_r3_seg_page(
            (*f).seg,
            &raw const (*f).dc,
            p,
            out,
            ptr::null_mut(),
            ok,
            eb,
        )
    }
}

unsafe extern "C" fn fdl_page_live(
    c: *mut c_void,
    p: c_int,
    out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    // SAFETY: reads page live mask.
    unsafe { sift_rs_r3_seg_page_live((*f).seg, &raw const (*f).dc, p, out, eb) }
}

unsafe extern "C" fn fdl_load_blk(
    c: *mut c_void,
    b: c_int,
    want: u32,
    fi: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    // SAFETY: loads block field dl rows.
    unsafe {
        sift_rs_r3_seg_block_field_dl(
            (*f).seg,
            &raw const (*f).dc,
            b,
            want,
            fi,
            (*f).rows.as_mut_ptr(),
            eb,
        )
    }
}

unsafe extern "C" fn fdl_row(c: *mut c_void, pg: c_int) -> *const u16 {
    // SAFETY: `pg < SIFT_BLK_PAGES`.
    unsafe { (*c.cast::<FdlCtx>()).rows[pg as usize] }
}

unsafe extern "C" fn fdl_doc_rank(
    c: *mut c_void,
    p: c_int,
    off: c_int,
    out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    let mut dm: *mut CDocMap = ptr::null_mut();
    // SAFETY: indexes SB and computes doc rank.
    unsafe {
        let st = sift_rs_r3_indexed((*f).seg, &raw const (*f).dc, &mut dm, eb);
        if st == SiftStatus::Ok {
            *out = doc_rank_local(&raw const (*f).dc, dm, p, off);
        }
        st
    }
}

unsafe extern "C" fn fdl_doc_fields(
    c: *mut c_void,
    p: c_int,
    off: c_int,
    out: *mut u16,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    let f = c.cast::<FdlCtx>();
    // SAFETY: direct Rust call.
    unsafe {
        sift_seg_doc_fields(
            (*f).seg,
            &raw const (*f).dc,
            p,
            off,
            ptr::null(),
            (*f).nf,
            out,
        )
    };
    SiftStatus::Ok
}

static FDL_OPS: SiftFieldDlOps = SiftFieldDlOps {
    docs_next: Some(fdl_docs_next),
    page_present: Some(fdl_page_present),
    page_live: Some(fdl_page_live),
    load_block_fdl: Some(fdl_load_blk),
    block_fdl_row: Some(fdl_row),
    doc_rank: Some(fdl_doc_rank),
    doc_fields: Some(fdl_doc_fields),
};

/// Computes live per-field document length sums for `seg` (`sift_seg_live_field_sums`).
///
/// # Safety
/// `seg` and `sum_dl` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_field_sums(seg: *mut CSiftSegment, sum_dl: *mut u64) {
    let mut nf: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads stored field sums and subtracts dead field lengths.
    unsafe {
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        check_r3(sift_rs_r3_seg_field_sums(seg, sum_dl, &mut eb), &eb);
        if ((*seg).entry.flags & SIFT_SEG_DIRTY) == 0 {
            return;
        }
        if (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            let l = seg_live_of(seg);
            let mut l2: *mut CLive2 = ptr::null_mut();
            check_r3(sift_rs_r3_live2(seg, &mut l2, &mut eb), &eb);
            let mut dead = [0u64; SIFT_MAX_FIELDS];
            let mut ok = false;
            check_r3(
                r3_host_live2_dead_fields(
                    &l,
                    &raw const (*l2).h,
                    dead.as_mut_ptr(),
                    &mut ok,
                    &mut eb,
                ),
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
            sift_rs_r3_seg_live_totals(seg, &mut ndocs, &mut sum, &mut eb),
            &eb,
        );
        if ndocs < (*(*seg).hdr).ndocs {
            let mut obj: *mut c_void = ptr::null_mut();
            let mut handle: *mut c_void = ptr::null_mut();
            let mut hit = false;
            check_r3(
                r3_seg_segcache_get(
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
                let st = sift_rs_fdl_dead_sums(
                    (&raw mut fctx).cast(),
                    &FDL_OPS,
                    nf,
                    (*(*seg).hdr).sb_lo,
                    (*(*seg).hdr).sb_hi,
                    dead,
                    &mut eb,
                );
                check_r3(st, &eb);
                if !handle.is_null() {
                    r3_seg_segcache_ready(handle);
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
    cx: *mut c_void,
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
    // SAFETY: scans postings for field terms and accumulates per-field doc lengths.
    unsafe {
        if len < 2 || *term.add(1).cast::<u8>() == SIFT_PREFIX_SEP {
            return true;
        }
        let f = usize::from(*term.cast::<u8>() - SIFT_FIELD_BASE);
        let c = seg_post_open_local((*lf).seg, info, (*lf).cx);
        let cur = sift_post_cursor(c);
        let mut eb = SiftErrBuf::zeroed();
        loop {
            let g = sift_next(cur);
            if g.is_null() {
                break;
            }
            let k = sift_grp_tids(g, ptr::null(), (*lf).tids);
            sift_post_group_tf(c, (*lf).tf);
            let mut dc = MaybeUninit::<CSiftDocChunk>::zeroed().assume_init();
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
            let mut dm: *mut CDocMap = ptr::null_mut();
            check_r3(sift_rs_r3_indexed((*lf).seg, &dc, &mut dm, &mut eb), &eb);
            for j in 0..(k as usize) {
                let key = *(*lf).tids.add(j);
                let page = ((key >> 16) as usize) & (SIFT_SB_PAGES - 1);
                let off = ((key & 0xFFFF) as c_int) - 1;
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
                    let cst = r3_seg_corrupt_msg(
                        (*(*lf).seg).index,
                        (*(*lf).seg).entry.seg_gen,
                        msg.as_ptr().cast(),
                        &mut eb,
                    );
                    drop(msg);
                    check_r3(cst, &eb);
                }
                let rank = doc_rank_local(&dc, dm, page as c_int, off) as usize;
                let slot = (*lf).dl.add(rank * ((*lf).nf as usize) + f);
                *slot = (*slot).saturating_add(u16::from(*(*lf).tf.add(j)));
            }
        }
        r3_host_mcxt_reset((*lf).cx);
        true
    }
}

/// Reconstructs per-field document lengths for a pre-FIELDDL segment (`sift_seg_legacy_field_dl`).
///
/// # Safety
/// `seg` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut c_void,
) -> *mut u16 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: checks budget, allocates matrix in `mcxt`, scans field terms `[SIFT_FIELD_BASE, +nf)`.
    unsafe {
        let bytes = ((*(*seg).hdr).ndocs as usize) * (nf as usize) * size_of::<u16>();
        let lim_kb = (r3_seg_maint_budget() / 1024) as c_int;
        check_r3(
            r3_host_budget_check_label(
                bytes,
                lim_kb,
                c"the field lengths of a segment of an older format".as_ptr(),
                c"maintenance_work_mem".as_ptr(),
                &mut eb,
            ),
            &eb,
        );
        let cur = r3_host_mcxt_current();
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
        r3_host_mcxt_delete(cx);
        r3_host_pfree(tids_ptr.cast());
        r3_host_pfree(tf_ptr.cast());
        lf.dl
    }
}

/// Returns reference avgdl for `field` in `seg` (`sift_seg_field_avgdl_ref`).
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_field_avgdl_ref(seg: *mut CSiftSegment, field: c_int) -> f32 {
    let mut dm: *mut CDocMap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads `docmap(seg)->ft`.
    unsafe {
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        let ft = (*dm).ft;
        if ft.is_null() || (field as u32) >= (*ft).nfields {
            return (*(*seg).hdr).avgdl_ref;
        }
        ((*ft).sum_dl[field as usize] as f64 / ((*(*seg).hdr).ndocs as f64)) as f32
    }
}

/// Returns one field's document length for `(page, off)` (`sift_seg_doc_field_dl`).
///
/// # Safety
/// `seg` and `dc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_doc_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    field: c_int,
) -> u16 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads from `legacy` matrix or segment block field dl.
    unsafe {
        if !legacy.is_null() {
            let mut dm: *mut CDocMap = ptr::null_mut();
            check_r3(sift_rs_r3_indexed(seg, dc, &mut dm, &mut eb), &eb);
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            return *legacy.add(rank * (nf as usize) + (field as usize));
        }
        let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
        let blk = page / (SIFT_BLK_PAGES as c_int);
        let pg = (page % (SIFT_BLK_PAGES as c_int)) as usize;
        check_r3(
            sift_rs_r3_seg_block_field_dl(
                seg,
                dc,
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

/// Reads all `nf` field lengths for `(page, off)` into `out` (`sift_seg_doc_fields`).
///
/// # Safety
/// `seg`, `dc`, and `out[..nf]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_doc_fields(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    out: *mut u16,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads from `legacy` or segment block field dl rows.
    unsafe {
        if !legacy.is_null() {
            let mut dm: *mut CDocMap = ptr::null_mut();
            check_r3(sift_rs_r3_indexed(seg, dc, &mut dm, &mut eb), &eb);
            let rank = doc_rank_local(dc, dm, page, off) as usize;
            ptr::copy_nonoverlapping(legacy.add(rank * (nf as usize)), out, nf as usize);
            return;
        }
        let blk = page / (SIFT_BLK_PAGES as c_int);
        let pg = (page % (SIFT_BLK_PAGES as c_int)) as usize;
        for f in 0..nf {
            let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
            check_r3(
                sift_rs_r3_seg_block_field_dl(
                    seg,
                    dc,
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

/// Verifies stored field document lengths against postings (`sift_seg_verify_fields`).
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_verify_fields(seg: *mut CSiftSegment) {
    let mut nf: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reconstructs field dls from postings and verifies via `sift_rs_fdl_verify`.
    unsafe {
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        let want = sift_seg_legacy_field_dl(seg, nf, r3_host_mcxt_current());
        let mut stored = [0u64; SIFT_MAX_FIELDS];
        check_r3(
            sift_rs_r3_seg_field_sums(seg, stored.as_mut_ptr(), &mut eb),
            &eb,
        );
        let mut dm: *mut CDocMap = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        let mut fctx = FdlCtx::new(seg, nf);
        let st = sift_rs_fdl_verify(
            (&raw mut fctx).cast(),
            &FDL_OPS,
            nf,
            (*(*seg).hdr).sb_lo,
            (*(*seg).hdr).sb_hi,
            want,
            ((*(*seg).hdr).ndocs as usize) * (nf as usize),
            stored.as_ptr(),
            (*(*dm).ft).ndocs_nz.as_ptr(),
            &mut eb,
        );
        r3_host_pfree(want.cast());
        check_r3(st, &eb);
    }
}
