use crate::bmw128::sift_post_bmw128_ub_scan;
use crate::c::sift_host_limit_get;
use crate::host::{
    check_interrupts_err, host_alloc_zero_checked, own_box, pg_alloc, pg_alloc_aligned, sift_codec_corrupt,
    unwrap_or_raise,
};
use crate::kernels::sift_kern;
use crate::pos_driver::RsPosCache;
use crate::post_stream::PostingStream;
use crate::posting::{Damage, Resident};
use crate::posting_tf_api::sift_post_rewind;
use crate::query_api::checked_call;
use crate::seg_abi::CSiftStreamReader;
use crate::{SiftCur, SiftTermInfo};
use core::cell::Cell;
use core::ffi::{CStr, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::posting::stream_driver::PostStreamState;
use sift_bm25::posting::stream_driver::{PostStreamHost, StreamPhase};
use sift_bm25::posting::tf::{CGroupBounds, CTfPos};
use sift_bm25::posting::tf::{post_blob_len, post_validate_inline};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const BLOB_KEEP_MIN: i64 = 8192;
pub(super) const BOUNDS_CACHE_MIN_NG: u32 = 64;
use crate::consts::{
    SIFT_BLKS_PER_SB, SIFT_KERN_PAD, SIFT_SIMD_ALIGN, SIFT_TERM_FMT11, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
pub(super) use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE};
pub(super) const SIFT_SPAN_MIN_DF: u32 = 1024;
use sift_bm25::posting::{SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW};
pub(super) const SIFT_GS_ALL_TF1: u8 = 0x01;
const SIFT_SEGCACHE_BLOB: c_int = 1;
pub(super) const SIFT_SEGCACHE_BOUNDS: c_int = 3;
#[derive(Debug)]
pub struct CSiftPostingCursor<'p> {
    pub info: SiftTermInfo,
    pub cur: SiftCur<'p>,
    pub(super) resident: Resident<'p>,
    pub(super) inline: crate::posting::PostingSlice<'p, u64>,
    pub ng: u32,
    pub nbmw: u32,
    pub sr: *mut CSiftStreamReader,
    pub uncached: bool,
    pub posoff: u64,
    pub poslen: u64,
    pub nck: u32,
    pub pos_cache: *mut RsPosCache,
    pub next: CTfPos,
    pub(super) bounds: crate::posting::PostingSlice<'p, CGroupBounds>,
    pub(super) mcxt: Option<&'p HostMemCtx>,
}
pub(super) use crate::dispatch::io::{pg_post_phase, pg_segcache_get_sr};
use crate::dispatch::io::{pg_segcache_can_keep, seg_sr_read};
use crate::dispatch::pg_mem_chunk_space;
pub(super) use crate::dispatch::stats::pg_post_stat;
#[inline]
fn blob_keep_min() -> usize {
    unsafe { sift_host_limit_get(c"blob_keep_min".as_ptr(), BLOB_KEEP_MIN) as usize }
}
pub(super) unsafe fn raise_corrupt_blob(info: &SiftTermInfo) -> ! {
    let mut eb = SiftErrBuf::default();
    eb.status = SiftStatus::ErrCorruptIndex as u32;
    let off = (info).post_off;
    let msg = format!("sift: term blob at {off} does not match its dictionary entry");
    eb.set_msg(msg.as_bytes());
    drop(msg);
    unsafe { crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb) }
}
unsafe fn raise_malformed_blob(info: &SiftTermInfo, detail: &CStr) -> ! {
    unsafe {
        let mut eb = SiftErrBuf::default();
        eb.status = SiftStatus::ErrCorruptIndex as u32;
        let off = info.post_off;
        let msg = format!("sift: term blob at {off} is malformed");
        eb.set_msg(msg.as_bytes());
        drop(msg);
        if let Ok(ds) = detail.to_str() {
            eb.set_detail(format!("{ds}.").as_bytes());
        }
        crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb)
    }
}
pub(crate) unsafe fn blob_len_checked(info: &SiftTermInfo) -> usize {
    let Some(len) = post_blob_len(info.flags, info.post_len, info.pos_len) else { unsafe { raise_corrupt_blob(info) } };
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
pub(crate) unsafe fn uncached_blob_range(sr: &CSiftStreamReader, info: &SiftTermInfo) -> Option<(u64, u64)> {
    if info.flags & SIFT_TERM_INLINE != 0 {
        return None;
    }
    let len = unsafe { blob_len_checked(info) };
    if post_stream_preferred(info, len)
        || (len >= blob_keep_min()
            && crate::dispatch::io::segcache_has(sr, SIFT_SEGCACHE_BLOB, info.post_off, len + SIFT_KERN_PAD))
    {
        return None;
    }
    Some((info.post_off, len as u64))
}
unsafe fn cursor_buf_alloc<'a>(
    mcxt: Option<&'a HostMemCtx>,
    info: &SiftTermInfo,
) -> crate::cursor_ops::CursorScratch<'a> {
    unsafe {
        let size = sift_bm25::posting::tf::post_cursor_buf_size(info.flags, info.df);
        pg_post_stat(0, 1);
        pg_post_stat(1, size as u64);
        let mut raw = ptr::null_mut();
        checked_call(|eb| pg_alloc_aligned(crate::host::context_ptr(mcxt), size, SIFT_SIMD_ALIGN, false, &mut raw, eb));
        crate::cursor_ops::CursorScratch::new(opt_slice_mut(raw.cast(), size))
    }
}
pub(super) struct PostCursorHost<'a> {
    reader: &'a Cell<CSiftStreamReader>,
    bytes: usize,
    pub(super) tf: &'a mut [core::mem::MaybeUninit<u8>],
}
impl<'a> PostCursorHost<'a> {
    pub(super) fn new(reader: &'a Cell<CSiftStreamReader>, bytes: usize) -> Self {
        Self { reader, bytes, tf: &mut [] }
    }
}
impl PostStreamHost for PostCursorHost<'_> {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe { seg_sr_read(&mut *self.reader.as_ptr(), off, dst) }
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
        pg_post_stat(9, (self.bytes + rs_bytes) as u64);
    }

    fn on_tf_decode(&mut self, is_block: bool, cnt: u32) {
        pg_post_stat(if is_block { 10 } else { 11 }, 1);
        pg_post_stat(12, u64::from(cnt));
    }

    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, n: u32) {
        unsafe {
            let k = &*sift_kern.load(Ordering::Relaxed);
            (k.tf_decode)(
                self.tf[..(n as usize).next_multiple_of(sift_simd::bm25::TF_BLOCK)].as_mut_ptr().cast(),
                l1.as_ptr(),
                nib.as_ptr(),
                esc.as_ptr(),
                (pos as *mut CTfPos).cast(),
                n,
            );
        }
    }

    fn bmw128_ub_scan(&mut self, blocks: &[[u8; 4]], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
        sift_post_bmw128_ub_scan(blocks, k1_1mb, k1_b_inv, w_scale)
    }
}
/* ---- Resident open / attach ---- */
unsafe fn post_attach<'a>(
    info: &SiftTermInfo,
    mcxt: Option<&'a HostMemCtx>,
    blob: Option<&'a [u8]>,
    sr: Option<&mut CSiftStreamReader>,
    verify: bool,
) -> &'a mut CSiftPostingCursor<'a> {
    let c_ptr = unsafe {
        host_alloc_zero_checked::<CSiftPostingCursor<'a>>(mcxt).as_mut_ptr().cast::<CSiftPostingCursor<'a>>()
    };
    unsafe {
        let c = &mut *c_ptr;
        c.info = *info;
        c.mcxt = mcxt;
        c.cur.buf = cursor_buf_alloc(mcxt, info);
        let Some(blob) = blob else {
            if !post_validate_inline(
                info.flags,
                info.df,
                opt_slice(info.inline_keys.as_ptr(), (info.df as usize).min(2)),
            ) {
                raise_corrupt_blob(info);
            }
            if (info.flags & SIFT_TERM_POS) != 0 {
                c.poslen = info.pos_len;
                let mut praw = ptr::null_mut();
                checked_call(|eb| {
                    pg_alloc(crate::host::context_ptr(mcxt), info.pos_len as usize, false, false, &mut praw, eb)
                });
                sift_pg_base::guard::copy_opt(info.inline_pos, praw.cast::<u8>(), info.pos_len as usize);
                c.info.inline_pos = praw.cast::<u8>();
            }
            let keys = &info.inline_keys[..(info.df as usize).min(info.inline_keys.len())];
            let kept = crate::host::host_alloc_arr_checked::<u64>(mcxt, keys.len(), false, false);
            c.inline = crate::posting::PostingSlice::new(kept[..keys.len()].write_copy_of_slice(keys));
            sift_post_rewind(c_ptr);
            return &mut *c_ptr;
        };
        c.sr = sr.map_or(ptr::null_mut(), ptr::from_mut);
        c.posoff = info.post_off + blob.len() as u64;
        let (resident, nck) = match Resident::attach(info, blob, verify) {
            Ok(post) => post,
            Err(Damage::Dictionary) => raise_corrupt_blob(info),
            Err(Damage::Malformed(detail)) => raise_malformed_blob(info, detail),
            Err(Damage::Codec(detail)) => sift_codec_corrupt(detail.as_ptr()),
        };
        if info.flags & SIFT_TERM_POS != 0 {
            c.poslen = info.pos_len;
        }
        c.nck = nck;
        c.ng = resident.score_count() as u32;
        c.nbmw = (resident.bmw.len() / core::mem::size_of::<crate::SiftBmw128>()) as u32;
        c.resident = resident;
        sift_post_rewind(c_ptr);
    }
    unsafe { &mut *c_ptr }
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum PostOpenMode {
    Cached,
    Uncached,
    Verified,
}
unsafe fn post_open_mode<'a>(
    sr: &mut CSiftStreamReader,
    info: &SiftTermInfo,
    mcxt: Option<&'a HostMemCtx>,
    mode: PostOpenMode,
) -> &'a mut CSiftPostingCursor<'a> {
    let mut bytes = None;
    let mut handle = None;
    unsafe {
        if (info.flags & SIFT_TERM_INLINE) == 0 {
            let len = blob_len_checked(info);
            let blob;
            let mut kept = false;
            if mode != PostOpenMode::Cached || len < blob_keep_min() {
                let mut braw = ptr::null_mut();
                checked_call(|eb| {
                    pg_alloc_aligned(
                        crate::host::context_ptr(mcxt),
                        len + SIFT_KERN_PAD,
                        SIFT_SIMD_ALIGN,
                        false,
                        &mut braw,
                        eb,
                    )
                });
                blob = braw.cast::<u8>();
            } else {
                let cached = unwrap_or_raise(pg_segcache_get_sr(
                    &mut *sr,
                    SIFT_SEGCACHE_BLOB,
                    info.post_off,
                    len + SIFT_KERN_PAD,
                    mcxt,
                ));
                (kept, handle) = (cached.hit, cached.handle);
                blob = cached.obj.cast::<u8>();
            }
            if kept {
                pg_post_stat(2, 1);
            } else {
                pg_post_stat(3, 1);
                pg_post_stat(4, (len + SIFT_KERN_PAD) as u64);
                unwrap_or_raise(seg_sr_read(&mut *sr, info.post_off, crate::guard::opt_slice_mut(blob, len)));
                opt_slice_mut(blob, len + SIFT_KERN_PAD)[len..].fill(0);
            }
            bytes = Some(opt_slice(blob, len));
        }
        let c = post_attach(info, mcxt, bytes, Some(sr), mode == PostOpenMode::Verified);
        c.uncached = mode == PostOpenMode::Uncached;
        if let Some(pin) = handle {
            pin.ready();
        }
        c
    }
}
pub unsafe extern "C" fn sift_post_open<'a>(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor<'a> {
    unsafe {
        let info_ref = &*info;
        if (info_ref.flags & SIFT_TERM_INLINE) == 0 && post_stream_preferred(info_ref, blob_len_checked(info_ref)) {
            return sift_post_open_stream(&mut *sr, info_ref, mcxt.as_ref());
        }
        post_open_mode(&mut *sr, info_ref, mcxt.as_ref(), PostOpenMode::Cached)
    }
}
pub unsafe fn sift_post_open_uncached<'a>(
    sr: &mut CSiftStreamReader,
    info: &SiftTermInfo,
    mcxt: Option<&'a HostMemCtx>,
) -> &'a mut CSiftPostingCursor<'a> {
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Uncached) }
}
pub unsafe fn sift_post_open_blob<'a>(
    info: &SiftTermInfo,
    blob: &'a [u8],
    mcxt: Option<&'a HostMemCtx>,
) -> &'a mut CSiftPostingCursor<'a> {
    unsafe { post_attach(info, mcxt, Some(blob), None, false) }
}
pub unsafe extern "C" fn sift_post_open_verified<'a>(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor<'a> {
    unsafe { post_open_mode(&mut *sr, &*info, mcxt.as_ref(), PostOpenMode::Verified) }
}
pub(super) unsafe fn sift_post_window_bound<'c>(c: &'c mut CSiftPostingCursor<'_>, i: u32) -> &'c CGroupBounds {
    unwrap_or_raise(c.cur.stream.required().and_then(|s| s.bound(i)))
}
pub(crate) fn sift_post_window_count(c: &CSiftPostingCursor<'_>) -> u32 {
    c.cur.stream.get().map_or(0, |stream| stream.state.nwin)
}
pub(crate) unsafe fn sift_post_window_max_bound(c: &CSiftPostingCursor<'_>, win: u32) -> c_int {
    let Some(stream) = c.cur.stream.get() else { return -1 };
    unwrap_or_raise(stream.state.window_max_bound(&mut stream.host(), win))
}
pub(super) unsafe fn sift_post_window_seek(c: &mut CSiftPostingCursor<'_>, start: u32, gid: u32) -> u32 {
    let (st, mut host) = unwrap_or_raise(c.cur.stream.required()).parts();
    unwrap_or_raise(st.window_seek_gid(&mut host, start, gid))
}
impl CSiftPostingCursor<'_> {
    unsafe fn allocation_bytes(&self) -> usize {
        unsafe {
            pg_mem_chunk_space(self) + self.cur.buf.allocation_bytes() + SIFT_POST_WINDOW as usize * SIFT_BLKS_PER_SB
        }
    }
    unsafe fn attach_stream(&mut self, state: PostStreamState) {
        unsafe {
            let stream = PostingStream::new(state, &mut *self.sr, self.allocation_bytes());
            let raw = unwrap_or_raise(own_box(self.mcxt, stream));
            self.cur.stream.attach(raw);
        }
    }
}
pub unsafe fn sift_post_open_stream<'a>(
    sr: &mut CSiftStreamReader,
    info: &SiftTermInfo,
    mcxt: Option<&'a HostMemCtx>,
) -> &'a mut CSiftPostingCursor<'a> {
    unsafe {
        if (info.flags & SIFT_TERM_INLINE) != 0 {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let len = blob_len_checked(info);
        if len < blob_keep_min() {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let restart_cnt = info.df / SIFT_LIST_RESTART_STEP as u32;
        if (info.flags & SIFT_TERM_SPARSE) != 0 && !((info.flags & SIFT_TERM_FMT11) != 0 && restart_cnt > 0) {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let c_ptr =
            host_alloc_zero_checked::<CSiftPostingCursor<'a>>(mcxt).as_mut_ptr().cast::<CSiftPostingCursor<'a>>();
        {
            let c = &mut *c_ptr;
            c.info = *info;
            c.mcxt = mcxt;
            c.sr = sr;
            c.cur.buf = cursor_buf_alloc(mcxt, info);
            c.posoff = info.post_off + (len as u64);
        }
        let c = &mut *c_ptr;
        let mut host = PostCursorHost::new(Cell::from_mut(&mut *sr), c.allocation_bytes());
        let (state, meta) = unwrap_or_raise(PostStreamState::open(
            &mut host,
            info.post_off,
            len as u64,
            info.codec_len,
            info.df,
            info.nnib,
            info.pos_len,
            info.flags,
        ));
        c.attach_stream(state);
        c.ng = meta.ng;
        c.nbmw = meta.nbmw;
        c.poslen = meta.poslen;
        c.nck = meta.nck;
        sift_post_rewind(c_ptr);
        &mut *c_ptr
    }
}
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub(crate) struct RankPosting<'p>(core::ptr::NonNull<core::cell::Cell<CSiftPostingCursor<'p>>>);
impl<'p> RankPosting<'p> {
    /// The segment keeps the posting pinned until ranking ends. Its operator tree and
    /// scorer take turns accessing the cursor, including its current stream window.
    pub(crate) unsafe fn bind(c: &mut CSiftPostingCursor<'p>) -> Self {
        Self(core::ptr::NonNull::from(core::cell::Cell::from_mut(c)))
    }
    pub(crate) unsafe fn read(&self) -> &CSiftPostingCursor<'p> {
        unsafe { &*self.0.as_ref().as_ptr() }
    }
    pub(crate) unsafe fn write(&mut self) -> &mut CSiftPostingCursor<'p> {
        unsafe { &mut *self.0.as_ref().as_ptr() }
    }
    pub(crate) unsafe fn cursor(self) -> &'p core::cell::Cell<SiftCur<'p>> {
        unsafe { core::cell::Cell::from_mut(&mut (*self.0.as_ref().as_ptr()).cur) }
    }
    pub(crate) unsafe fn window_bound(mut self, i: u32) -> CGroupBounds {
        unsafe { *sift_post_window_bound(self.write(), i) }
    }
    pub(crate) unsafe fn window_seek(mut self, start: u32, gid: u32) -> u32 {
        unsafe { sift_post_window_seek(self.write(), start, gid) }
    }
    pub(crate) unsafe fn fork(&self, mcxt: Option<&'p HostMemCtx>) -> Self {
        unsafe {
            let src_ref = self.read();
            let c_ptr = crate::host::host_alloc_arr_checked::<CSiftPostingCursor<'p>>(mcxt, 1, false, false)
                .as_mut_ptr()
                .cast::<CSiftPostingCursor<'p>>();
            sift_pg_base::guard::copy_opt(src_ref, c_ptr, 1);
            let c = &mut *c_ptr;
            c.mcxt = mcxt;
            c.bounds = Default::default();
            c.pos_cache = ptr::null_mut();
            c.cur.buf = cursor_buf_alloc(mcxt, &src_ref.info);
            if let Some(stream) = src_ref.cur.stream.get() {
                c.attach_stream(stream.state.clone_fresh());
            }
            crate::posting_tf_api::post_rewind(c);
            Self::bind(c)
        }
    }
}
pub unsafe extern "C" fn sift_post_cursor<'p>(c: *mut CSiftPostingCursor<'p>) -> *mut SiftCur<'p> {
    unsafe { &raw mut (&mut *c).cur }
}
pub(crate) fn sift_post_has_bmw128(c: &CSiftPostingCursor<'_>) -> bool {
    (c).nbmw > 0
}
pub(crate) fn sift_post_max_bound(c: &CSiftPostingCursor<'_>) -> u8 {
    (c).info.max_bound
}
pub(crate) unsafe fn sift_post_group_stats(c: &CSiftPostingCursor<'_>) -> (u32, u32, bool) {
    unsafe {
        if let Some(stream) = c.cur.stream.get() {
            return (c.ng, stream.state.nrows, stream.state.wide);
        }
        let nrows = (c.resident.rows.len() / SIFT_BLKS_PER_SB) as u32;
        (c.ng, nrows, c.ng != 0 && c.cur.u.gr.wide)
    }
}
pub(crate) fn sift_post_fmt11_bytes(c: &CSiftPostingCursor<'_>) -> u64 {
    if let Some(stream) = c.cur.stream.get() {
        stream.state.fmt11_bytes()
    } else {
        c.resident.fmt11_bytes(c.info.flags)
    }
}
