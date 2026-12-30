use crate::SiftBmw128;
use crate::bmw128::sift_post_bmw128_ub_scan;
use crate::c::sift_host_limit_get;
use crate::host::{
    check_interrupts_err, host_alloc_zero_checked, pg_alloc, pg_alloc_aligned, rs_register_drop,
    sift_codec_corrupt,
};
use crate::kernels::sift_kern;
use crate::pos_driver::RsPosCache;
use crate::post_stream::{
    RsPostStream, sift_rs_ps_clone, sift_rs_ps_drop, sift_rs_ps_fmt11_bytes, sift_rs_ps_group_read,
    sift_rs_ps_groups_off, sift_rs_ps_locate, sift_rs_ps_nrows, sift_rs_ps_nwin, sift_rs_ps_open,
    sift_rs_ps_window_bound, sift_rs_ps_window_max_bound, sift_rs_ps_window_seek,
};
use crate::posting::{SiftPostSidecar, sift_rs_post_attach_parse, sift_rs_post_fmt11_bytes};
use crate::posting_tf_api::sift_post_rewind;
use crate::query_api::checked_call;
use crate::query_api::{check_r3, copy_c_field};
use crate::seg_abi::CSiftStreamReader;
use crate::walk_post::{
    sift_rs_post_blob_len, sift_rs_post_count_blkbound, sift_rs_post_validate_inline,
};
use crate::{SiftCur, SiftTermInfo};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::posting::SiftBmw128 as SafeBmw128;
use sift_bm25::posting::postw_logic::{CGroupScore, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::stream_driver::{PostStreamHost, StreamPhase};
use sift_bm25::posting::tf::{CGroupBounds, CTfPos};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::SiftGrp;
const BLOB_KEEP_MIN: i64 = 8192;
pub(super) const BOUNDS_CACHE_MIN_NG: u32 = 64;
use crate::consts::{
    SIFT_BLKS_PER_SB, SIFT_KERN_PAD, SIFT_SIMD_ALIGN, SIFT_TERM_FMT11, SIFT_TERM_POS,
    SIFT_TERM_SPARSE,
};
pub(super) use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE};
pub(super) const SIFT_SPAN_MIN_DF: u32 = 1024;
use crate::posting::{SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW};
pub(super) const SIFT_GS_ALL_TF1: u8 = 0x01;
const SIFT_SEGCACHE_BLOB: c_int = 1;
pub(super) const SIFT_SEGCACHE_BOUNDS: c_int = 3;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPostingCursor {
    pub info: SiftTermInfo,
    pub cur: SiftCur,
    pub curbuf: *mut u8,
    pub blob: *const u8,
    pub stream: *mut RsPostStream,
    pub gs: *const CGroupScore,
    pub ng: u32,
    pub blkrows: *const u8,
    pub windir: *const CWinDirEnt,
    pub nwin: u32,
    pub tf_ckpts: *const CTfCkpt,
    pub ntf_ckpts: u32,
    pub list_restarts: *const u8,
    pub nlist_restart: u32,
    pub ls_seek: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub bmw: *const SiftBmw128,
    pub nbmw: u32,
    pub l1: *const u8,
    pub nib: *const u8,
    pub esc: *const u8,
    pub bloblen: usize,
    pub sr: *mut CSiftStreamReader,
    pub uncached: bool,
    pub posoff: u64,
    pub poslen: u64,
    pub nck: u32,
    pub pos_cache: *mut RsPosCache,
    pub next: CTfPos,
    pub bounds: *mut CGroupBounds,
    pub nbounds: c_int,
    pub mcxt: *mut HostMemCtx,
}
pub(super) use crate::dispatch::io::{
    cur_seek_ext_try, pg_post_phase, pg_segcache_get_sr, segcache_ready,
};
use crate::dispatch::io::{pg_segcache_can_keep, seg_sr_read, seg_sr_unlock};
use crate::dispatch::pg_mem_chunk_space;
pub(super) use crate::dispatch::stats::pg_post_stat;
#[inline]
fn blob_keep_min() -> usize {
    unsafe { sift_host_limit_get(c"blob_keep_min".as_ptr(), BLOB_KEEP_MIN) as usize }
}
pub(super) unsafe fn raise_corrupt_blob(info: *const SiftTermInfo) -> ! {
    let mut eb = SiftErrBuf::default();
    eb.status = SiftStatus::ErrCorruptIndex as u32;
    let off = unsafe { (*info).post_off };
    let msg = format!("sift: term blob at {off} does not match its dictionary entry");
    copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
    drop(msg);
    unsafe { crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb) }
}
unsafe fn raise_malformed_blob(info: &SiftTermInfo, detail: *const c_char) -> ! {
    unsafe {
        let mut eb = SiftErrBuf::default();
        eb.status = SiftStatus::ErrCorruptIndex as u32;
        let off = info.post_off;
        let msg = format!("sift: term blob at {off} is malformed");
        copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
        drop(msg);
        if !detail.is_null() {
            if let Ok(ds) = CStr::from_ptr(detail).to_str() {
                let det = format!("{ds}.");
                copy_c_field(&mut eb.detail, &mut eb.detail_len, &det);
                drop(det);
            }
        }
        crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb)
    }
}
unsafe fn blob_len_checked(info: *const SiftTermInfo) -> usize {
    let mut len: u64 = 0;
    unsafe {
        if !sift_rs_post_blob_len((*info).flags, (*info).post_len, (*info).pos_len, &mut len) {
            raise_corrupt_blob(info);
        }
    }
    len as usize
}
fn post_stream_preferred(info: &SiftTermInfo, len: usize) -> bool {
    sift_bm25::posting::tf::post_stream_preferred(
        info.flags,
        info.df,
        len,
        blob_keep_min(),
        pg_segcache_can_keep(len + SIFT_KERN_PAD),
    )
}
pub(crate) unsafe fn sift_post_blob_range(
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return false;
        }
        *off = (*info).post_off;
        let blen = blob_len_checked(info);
        *len = blen as u64;
        !post_stream_preferred(&*(info), blen)
    }
}
pub(crate) unsafe fn sift_post_blob_cached(
    sr: *const CSiftStreamReader,
    info: *const SiftTermInfo,
) -> bool {
    let mut off: u64 = 0;
    let mut len: u64 = 0;
    unsafe {
        sift_post_blob_range(info, &mut off, &mut len)
            && (len as usize) >= blob_keep_min()
            && crate::dispatch::io::segcache_has(
                sr,
                SIFT_SEGCACHE_BLOB,
                off,
                (len as usize) + SIFT_KERN_PAD,
            )
    }
}
unsafe fn cursor_buf_alloc(mcxt: *mut HostMemCtx, info: &SiftTermInfo) -> *mut u8 {
    unsafe {
        let size = sift_bm25::posting::tf::post_cursor_buf_size(info.flags, info.df);
        pg_post_stat(0, 1);
        pg_post_stat(1, size as u64);
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc_aligned(mcxt, size, SIFT_SIMD_ALIGN, false, &mut raw, &mut eb);
        check_r3(st, &eb);
        raw.cast::<u8>()
    }
}
unsafe fn post_read_status(
    sr: *mut CSiftStreamReader,
    off: u64,
    bytes: usize,
    out: *mut u8,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = seg_sr_read(sr, off, bytes, out.cast(), eb);
        if st == SiftStatus::Ok {
            seg_sr_unlock(sr);
        }
        st
    }
}
/* ---- Host adapter for `sift_bm25::posting::stream_driver` ---- */

pub(super) struct PostCursorHost {
    c: *mut CSiftPostingCursor,
    tf_out: *mut u8,
}

impl PostCursorHost {
    #[inline]
    pub(super) fn new(c: *mut CSiftPostingCursor) -> Self {
        Self {
            c,
            tf_out: ptr::null_mut(),
        }
    }

    #[inline]
    pub(super) fn with_tf(c: *mut CSiftPostingCursor, tf_out: *mut u8) -> Self {
        Self { c, tf_out }
    }
}

impl PostStreamHost for PostCursorHost {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.c` is an open posting cursor and `dst` is writable.
        let st =
            unsafe { post_read_status((*self.c).sr, off, dst.len(), dst.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn on_phase(&mut self, phase: StreamPhase) {
        let code = match phase {
            StreamPhase::WindowScores => 0,
            StreamPhase::StreamScores => 1,
            StreamPhase::WindowSeek => 2,
            StreamPhase::ExpandBounds => 3,
            StreamPhase::PostWindowSeek => 4,
            StreamPhase::PostOpenStream => 5,
        };
        pg_post_phase(code);
    }

    fn on_meta_bytes(&mut self, n: usize) {
        pg_post_stat(5, n as u64);
    }

    fn on_meta_decoded(&mut self, n: u32) {
        pg_post_stat(6, u64::from(n));
    }

    fn on_resident_groups(&mut self, n: u32) {
        pg_post_stat(7, u64::from(n));
    }

    fn on_stream_group(&mut self) {
        pg_post_stat(8, 1);
    }

    fn on_stream_bytes(&mut self, rs_bytes: usize) {
        // SAFETY: `self.c` and `(*self.c).curbuf` are PG-allocated chunks.
        unsafe {
            let bytes = pg_mem_chunk_space(self.c.cast())
                + pg_mem_chunk_space((*self.c).curbuf.cast())
                + rs_bytes
                + SIFT_POST_WINDOW as usize * SIFT_BLKS_PER_SB;
            pg_post_stat(9, bytes as u64);
        }
    }

    fn on_tf_decode(&mut self, is_block: bool, cnt: u32) {
        pg_post_stat(if is_block { 10 } else { 11 }, 1);
        pg_post_stat(12, u64::from(cnt));
    }

    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, n: u32) {
        // SAFETY: `self.tf_out` has space for `n` decoded TFs and `sift_kern` is initialized.
        unsafe {
            let k = &*sift_kern.load(Ordering::Relaxed);
            (k.tf_decode)(
                self.tf_out,
                l1.as_ptr(),
                nib.as_ptr(),
                esc.as_ptr(),
                (pos as *mut CTfPos).cast(),
                n,
            );
        }
    }

    fn bmw128_ub_scan(
        &mut self,
        blocks: &[SafeBmw128],
        k1_1mb: f32,
        k1_b_inv: f32,
        w_scale: f32,
    ) -> f32 {
        let mut raw = vec![0u8; blocks.len() * 4];
        for (i, blk) in blocks.iter().enumerate() {
            raw[i * 4..(i + 1) * 4].copy_from_slice(&blk.to_le_bytes());
        }
        // SAFETY: `raw` holds `blocks.len()` 4-byte `SiftBmw128` records.
        unsafe {
            sift_post_bmw128_ub_scan(
                raw.as_ptr().cast::<SiftBmw128>(),
                blocks.len() as u32,
                k1_1mb,
                k1_b_inv,
                w_scale,
            )
        }
    }
}
unsafe extern "C" fn ps_drop_void(p: *mut c_void) {
    unsafe { sift_rs_ps_drop(p.cast::<RsPostStream>()) };
}
/* ---- Resident open / attach ---- */
unsafe fn post_attach(
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    blob: *const u8,
    sr: *mut CSiftStreamReader,
    verify: bool,
) -> *mut CSiftPostingCursor {
    let mut eb = SiftErrBuf::default();
    let c = unsafe { host_alloc_zero_checked::<CSiftPostingCursor>(mcxt) };
    unsafe {
        (*c).info = *info;
        (*c).mcxt = mcxt;
        (*c).curbuf = cursor_buf_alloc(mcxt, &*(info));
        if blob.is_null() {
            if !sift_rs_post_validate_inline(
                (*info).flags,
                (*info).df,
                opt_slice((*info).inline_keys.as_ptr(), ((*info).df as usize).min(2)),
            ) {
                raise_corrupt_blob(info);
            }
            if ((*info).flags & SIFT_TERM_POS) != 0 {
                (*c).poslen = (*info).pos_len;
                let mut praw = ptr::null_mut();
                let pst = pg_alloc(
                    mcxt,
                    (*info).pos_len as usize,
                    false,
                    false,
                    &mut praw,
                    &mut eb,
                );
                check_r3(pst, &eb);
                sift_pg_base::guard::copy_opt(
                    (*info).inline_pos,
                    praw.cast::<u8>(),
                    (*info).pos_len as usize,
                );
                (*c).info.inline_pos = praw.cast::<u8>();
            }
            sift_post_rewind(c);
            return c;
        }
        (*c).bloblen = blob_len_checked(info);
        (*c).sr = sr;
        (*c).posoff = (*info).post_off + ((*c).bloblen as u64);
        (*c).blob = blob;
        let mut sc = SiftPostSidecar::default();
        let mut detail = ptr::null();
        let rc = sift_rs_post_attach_parse(
            &*info,
            blob,
            (*c).bloblen as u64,
            verify,
            &mut sc,
            &mut detail,
        );
        if rc == 1 {
            raise_corrupt_blob(info);
        }
        if rc == 2 {
            raise_malformed_blob(&*(info), detail);
        }
        if rc == 3 {
            sift_codec_corrupt(detail);
        }
        if ((*info).flags & SIFT_TERM_POS) != 0 {
            (*c).poslen = (*info).pos_len;
        }
        (*c).nck = sc.nck;
        (*c).ng = sc.ng;
        (*c).nwin = sc.nwin;
        (*c).ntf_ckpts = sc.ntf_ckpts;
        (*c).nlist_restart = sc.nlist_restart;
        (*c).nbmw = sc.nbmw;
        (*c).windir = sc.windir;
        (*c).gs = sc.gs;
        (*c).blkrows = sc.blkrows;
        (*c).tf_ckpts = sc.tf_ckpts;
        (*c).list_restarts = sc.list_restarts;
        (*c).bmw = sc.bmw.cast::<SiftBmw128>();
        (*c).l1 = sc.l1;
        (*c).nib = sc.nib;
        (*c).esc = sc.esc;
        sift_post_rewind(c);
    }
    c
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum PostOpenMode {
    Cached,
    Uncached,
    Verified,
}
unsafe fn post_open_mode(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    mode: PostOpenMode,
) -> *mut CSiftPostingCursor {
    let mut blob: *mut u8 = ptr::null_mut();
    let mut handle = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0 {
            let len = blob_len_checked(info);
            let mut kept = false;
            if mode != PostOpenMode::Cached || len < blob_keep_min() {
                let mut braw = ptr::null_mut();
                let st = pg_alloc_aligned(
                    mcxt,
                    len + SIFT_KERN_PAD,
                    SIFT_SIMD_ALIGN,
                    false,
                    &mut braw,
                    &mut eb,
                );
                check_r3(st, &eb);
                blob = braw.cast::<u8>();
            } else {
                let mut obj = ptr::null_mut();
                let st = pg_segcache_get_sr(
                    sr,
                    SIFT_SEGCACHE_BLOB,
                    (*info).post_off,
                    len + SIFT_KERN_PAD,
                    mcxt,
                    &mut obj,
                    &mut handle,
                    &mut kept,
                    &mut eb,
                );
                check_r3(st, &eb);
                blob = obj.cast::<u8>();
            }
            if kept {
                pg_post_stat(2, 1);
            } else {
                pg_post_stat(3, 1);
                pg_post_stat(4, (len + SIFT_KERN_PAD) as u64);
                let rst = post_read_status(sr, (*info).post_off, len, blob, &mut eb);
                check_r3(rst, &eb);
                sift_pg_base::guard::opt_slice_mut(blob.add(len), SIFT_KERN_PAD).fill(0);
            }
        }
        let c = post_attach(info, mcxt, blob, sr, mode == PostOpenMode::Verified);
        (*c).uncached = mode == PostOpenMode::Uncached;
        if !handle.is_null() {
            segcache_ready(handle);
        }
        c
    }
}
pub unsafe extern "C" fn sift_post_open(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0
            && post_stream_preferred(&*(info), blob_len_checked(info))
        {
            return sift_post_open_stream(sr, info, mcxt);
        }
        post_open_mode(sr, info, mcxt, PostOpenMode::Cached)
    }
}
pub unsafe fn sift_post_open_uncached(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Uncached) }
}
pub unsafe fn sift_post_open_blob(
    info: *const SiftTermInfo,
    blob: *const u8,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_attach(info, mcxt, blob, ptr::null_mut(), false) }
}
pub unsafe extern "C" fn sift_post_open_verified(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Verified) }
}
/* ---- Streaming window & cursor callbacks ---- */
#[inline]
pub(super) unsafe fn cursor_from_cur(cur: *mut SiftCur) -> *mut CSiftPostingCursor {
    unsafe { cur.byte_sub(offset_of!(CSiftPostingCursor, cur)).cast() }
}
pub unsafe fn sift_post_window_bound(c: *mut CSiftPostingCursor, i: u32) -> *const CGroupBounds {
    let mut out = ptr::null();
    // SAFETY: `c` and `(*c).stream` are valid.
    unsafe {
        let mut host = PostCursorHost::new(c);
        crate::query_api::checked_result(|| {
            out = sift_rs_ps_window_bound(&mut *(*c).stream, &mut host, i)?;
            Ok(())
        });
    }
    out
}
pub(crate) unsafe fn sift_post_window_count(c: *const CSiftPostingCursor) -> u32 {
    // SAFETY: `c` is valid.
    unsafe {
        if (*c).stream.is_null() {
            0
        } else {
            sift_rs_ps_nwin(&*(*c).stream)
        }
    }
}
pub(crate) unsafe fn sift_post_window_max_bound(c: *const CSiftPostingCursor, win: u32) -> c_int {
    // SAFETY: `c` is valid.
    unsafe {
        if (*c).stream.is_null() {
            return -1;
        }
        let mut out: c_int = -1;
        let mut host = PostCursorHost::new(c.cast_mut());
        crate::query_api::checked_result(|| {
            out = sift_rs_ps_window_max_bound(&*(*c).stream, &mut host, win)?;
            Ok(())
        });
        out
    }
}
pub unsafe fn sift_post_window_seek(c: *mut CSiftPostingCursor, start: u32, gid: u32) -> u32 {
    let mut out: u32 = 0;
    // SAFETY: `c` and `(*c).stream` are valid.
    unsafe {
        let mut host = PostCursorHost::new(c);
        crate::query_api::checked_result(|| {
            out = sift_rs_ps_window_seek(&mut *(*c).stream, &mut host, start, gid)?;
            Ok(())
        });
    }
    out
}
pub(super) unsafe extern "C" fn post_locate(cur: *mut SiftCur, start: u32, gid: u32) -> u32 {
    let mut out: u32 = 0;
    // SAFETY: `cur` is embedded inside a valid `CSiftPostingCursor`.
    unsafe {
        let c = cursor_from_cur(cur);
        let mut host = PostCursorHost::new(c);
        crate::query_api::checked_result(|| {
            out = sift_rs_ps_locate(&mut *(*c).stream, cur, &mut host, start, gid)?;
            Ok(())
        });
    }
    out
}
pub(super) unsafe extern "C" fn post_group_peek(cur: *const SiftCur, off: u64, out: *mut u8) {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `cur` is embedded inside a valid `CSiftPostingCursor`.
    let st = unsafe {
        let c = cursor_from_cur(cur.cast_mut());
        post_read_status(
            (*c).sr,
            sift_rs_ps_groups_off(&*(*c).stream) + off,
            32,
            out,
            &mut eb,
        )
    };
    check_r3(st, &eb);
}
pub(super) unsafe extern "C" fn post_group_read(
    cur: *mut SiftCur,
    off: u64,
    len: u32,
) -> *const u8 {
    let mut out = ptr::null();
    // SAFETY: `cur` is embedded inside a valid `CSiftPostingCursor`.
    unsafe {
        let c = cursor_from_cur(cur);
        let mut host = PostCursorHost::new(c);
        crate::query_api::checked_result(|| {
            out = sift_rs_ps_group_read(&mut *(*c).stream, &mut host, off, len)?;
            Ok(())
        });
    }
    out
}
pub unsafe fn sift_post_open_stream(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let len = blob_len_checked(info);
        if len < blob_keep_min() {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let restart_cnt = (*info).df / SIFT_LIST_RESTART_STEP as u32;
        if ((*info).flags & SIFT_TERM_SPARSE) != 0
            && !(((*info).flags & SIFT_TERM_FMT11) != 0 && restart_cnt > 0)
        {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc(
            mcxt,
            core::mem::size_of::<CSiftPostingCursor>(),
            true,
            false,
            &mut raw,
            &mut eb,
        );
        check_r3(st, &eb);
        let c = raw.cast::<CSiftPostingCursor>();
        (*c).info = *info;
        (*c).mcxt = mcxt;
        (*c).sr = sr;
        (*c).bloblen = len;
        (*c).curbuf = cursor_buf_alloc(mcxt, &*(info));
        (*c).posoff = (*info).post_off + (len as u64);
        let mut host = PostCursorHost::new(c);
        let mut meta = Default::default();
        let ost = crate::guard::run_ffi(&mut eb, || {
            let (st_ptr, m) = sift_rs_ps_open(
                &mut host,
                (*info).post_off,
                len as u64,
                (*info).codec_len,
                (*info).df,
                (*info).nnib,
                (*info).pos_len,
                (*info).flags,
            )?;
            (*c).stream = st_ptr;
            meta = m;
            Ok(())
        });
        check_r3(ost, &eb);
        rs_register_drop(mcxt, (*c).stream.cast(), ps_drop_void);
        (*c).ng = meta.ng;
        (*c).nbmw = meta.nbmw;
        (*c).poslen = meta.poslen;
        (*c).nck = meta.nck;
        sift_post_rewind(c);
        c
    }
}
pub(crate) unsafe fn sift_post_clone(
    src: *const CSiftPostingCursor,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        let mut raw = ptr::null_mut();
        checked_call(|eb| {
            pg_alloc(
                mcxt,
                core::mem::size_of::<CSiftPostingCursor>(),
                false,
                false,
                &mut raw,
                eb,
            )
        });
        let c = raw.cast::<CSiftPostingCursor>();
        sift_pg_base::guard::copy_opt(src, c, 1);
        (*c).mcxt = mcxt;
        (*c).bounds = ptr::null_mut();
        (*c).pos_cache = ptr::null_mut();
        (*c).curbuf = cursor_buf_alloc(mcxt, &(*src).info);
        if !(*src).stream.is_null() {
            (*c).stream = sift_rs_ps_clone((*src).stream);
            rs_register_drop(mcxt, (*c).stream.cast(), ps_drop_void);
        }
        sift_post_rewind(c);
        c
    }
}
pub unsafe extern "C" fn sift_post_cursor(c: *mut CSiftPostingCursor) -> *mut SiftCur {
    unsafe { &raw mut (*c).cur }
}
pub(crate) unsafe fn sift_post_has_bmw128(c: *const CSiftPostingCursor) -> bool {
    unsafe { (*c).nbmw > 0 }
}
pub(crate) unsafe fn sift_post_max_bound(c: *const CSiftPostingCursor) -> u8 {
    unsafe { (*c).info.max_bound }
}
pub unsafe fn sift_post_group_stats(c: &CSiftPostingCursor, ng: &mut u32, nrows: &mut u32) {
    unsafe {
        *ng = c.ng;
        *nrows = if !c.stream.is_null() {
            sift_rs_ps_nrows(&*c.stream)
        } else {
            sift_rs_post_count_blkbound(opt_slice(c.gs, c.ng as usize))
        };
    }
}
pub(crate) unsafe fn sift_post_fmt11_bytes(c: &CSiftPostingCursor) -> u64 {
    unsafe {
        if !c.stream.is_null() {
            sift_rs_ps_fmt11_bytes(&*c.stream)
        } else {
            sift_rs_post_fmt11_bytes(c.info.flags, c.nlist_restart, c.nwin, c.ntf_ckpts)
        }
    }
}
