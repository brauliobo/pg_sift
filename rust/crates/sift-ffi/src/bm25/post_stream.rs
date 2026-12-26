//! Thin C-ABI shim driving `SiftPostStream` / `SiftPostWindow` / Format 11 LIST
//! streaming / streamed TF decoding through `#![forbid(unsafe_code)]`
//! `sift_bm25::posting::stream_driver`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::SiftBmw128 as SafeBmw128;
use sift_bm25::posting::stream_driver::{PostStreamHost, PostStreamState, StreamPhase};
use sift_bm25::posting::tf_ops::{CGroupBounds, CTfPos};
use sift_host::SiftError;

use crate::ffi_guard;

use super::SiftCur;

/// Opaque Rust handle backing `SiftPostStream`.
#[derive(Debug)]
pub struct RsPostStream(PostStreamState);

/// Host callbacks supplied by `src/bm25/bridge/posting.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPostStreamOps {
    pub read_bytes: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub on_phase: Option<unsafe extern "C" fn(c_int)>,
    pub on_meta_bytes: Option<unsafe extern "C" fn(usize)>,
    pub on_meta_decoded: Option<unsafe extern "C" fn(u32)>,
    pub on_resident_groups: Option<unsafe extern "C" fn(u32)>,
    pub on_stream_group: Option<unsafe extern "C" fn()>,
    pub on_stream_bytes: Option<unsafe extern "C" fn(*mut c_void, usize)>,
    pub on_tf_decode: Option<unsafe extern "C" fn(bool, u32)>,
    pub tf_decode:
        Option<unsafe extern "C" fn(*mut u8, *const u8, *const u8, *const u8, *mut CTfPos, u32)>,
    pub bmw128_ub_scan: Option<unsafe extern "C" fn(*const u8, u32, f32, f32, f32) -> f32>,
}

/// Output metadata from `sift_rs_ps_open`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPostStreamOpenOut {
    pub ng: u32,
    pub nbmw: u32,
    pub poslen: u64,
    pub nck: u32,
    pub is_list: bool,
    pub list_ob: u8,
    pub list_w: u32,
    pub plen: u64,
}

fn errbuf_to_sift(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}

struct HostAdapter {
    ctx: *mut c_void,
    ops: SiftPostStreamOps,
    tf_out: *mut u8,
}

impl PostStreamHost for HostAdapter {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self.ops.read_bytes.ok_or_else(|| SiftError::Invariant {
            msg: "missing read_bytes".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `post_read` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(errbuf_to_sift(st, &eb));
        }
        Ok(())
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_interrupts {
            let mut eb = SiftErrBuf::default();
            // SAFETY: `cb` wraps `CHECK_FOR_INTERRUPTS` in `R3_TRY`.
            let st = unsafe { cb(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(errbuf_to_sift(st, &eb));
            }
        }
        Ok(())
    }

    fn on_phase(&mut self, phase: StreamPhase) {
        if let Some(cb) = self.ops.on_phase {
            let code = match phase {
                StreamPhase::WindowScores => 0,
                StreamPhase::StreamScores => 1,
                StreamPhase::WindowSeek => 2,
                StreamPhase::ExpandBounds => 3,
                StreamPhase::PostWindowSeek => 4,
                StreamPhase::PostOpenStream => 5,
            };
            // SAFETY: non-throwing phase counter hook.
            unsafe { cb(code) };
        }
    }

    fn on_meta_bytes(&mut self, bytes: usize) {
        if let Some(cb) = self.ops.on_meta_bytes {
            // SAFETY: testing stats hook.
            unsafe { cb(bytes) };
        }
    }

    fn on_meta_decoded(&mut self, n: u32) {
        if let Some(cb) = self.ops.on_meta_decoded {
            // SAFETY: testing stats hook.
            unsafe { cb(n) };
        }
    }

    fn on_resident_groups(&mut self, n: u32) {
        if let Some(cb) = self.ops.on_resident_groups {
            // SAFETY: testing stats hook.
            unsafe { cb(n) };
        }
    }

    fn on_stream_group(&mut self) {
        if let Some(cb) = self.ops.on_stream_group {
            // SAFETY: testing stats hook.
            unsafe { cb() };
        }
    }

    fn on_stream_bytes(&mut self, bytes: usize) {
        if let Some(cb) = self.ops.on_stream_bytes {
            // SAFETY: testing stats hook.
            unsafe { cb(self.ctx, bytes) };
        }
    }

    fn on_tf_decode(&mut self, is_block: bool, cnt: u32) {
        if let Some(cb) = self.ops.on_tf_decode {
            // SAFETY: testing stats hook.
            unsafe { cb(is_block, cnt) };
        }
    }

    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, cnt: u32) {
        if let Some(cb) = self.ops.tf_decode {
            // SAFETY: slices include `SIFT_KERN_PAD` trailing zero bytes; `tf_out` holds `cnt` bytes.
            unsafe {
                cb(
                    self.tf_out,
                    l1.as_ptr(),
                    nib.as_ptr(),
                    esc.as_ptr(),
                    pos,
                    cnt,
                );
            }
        }
    }

    fn bmw128_ub_scan(
        &mut self,
        arr: &[SafeBmw128],
        k1_1mb: f32,
        k1_b_inv: f32,
        w_scale: f32,
    ) -> f32 {
        let Some(cb) = self.ops.bmw128_ub_scan else {
            return 0.0;
        };
        let mut raw = [0u8; 64 * 4];
        let n = arr.len().min(64);
        for i in 0..n {
            raw[i * 4..(i + 1) * 4].copy_from_slice(&arr[i].to_le_bytes());
        }
        // SAFETY: `raw[..n * 4]` holds `n` valid 4-byte `SiftBmw128` entries.
        unsafe { cb(raw.as_ptr(), n as u32, k1_1mb, k1_b_inv, w_scale) }
    }
}

impl HostAdapter {
    fn new(ctx: *mut c_void, ops: SiftPostStreamOps) -> Self {
        Self {
            ctx,
            ops,
            tf_out: core::ptr::null_mut(),
        }
    }
}

/// Opens a `RsPostStream`.
///
/// # Safety
/// `ops`, `meta_out`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ps_open(
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    post_off: u64,
    blob_len: u64,
    codec_len: u64,
    df: u32,
    nnib: u32,
    pos_len: u64,
    flags: u8,
    meta_out: *mut SiftPostStreamOpenOut,
    out: *mut *mut RsPostStream,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let (st, meta) = PostStreamState::open(
            &mut host, post_off, blob_len, codec_len, df, nnib, pos_len, flags,
        )?;
        // SAFETY: output pointers are writable.
        unsafe {
            *meta_out = SiftPostStreamOpenOut {
                ng: meta.ng,
                nbmw: meta.nbmw,
                poslen: meta.poslen,
                nck: meta.nck,
                is_list: meta.is_list,
                list_ob: meta.list_ob,
                list_w: meta.list_w,
                plen: meta.plen,
            };
            *out = Box::into_raw(Box::new(RsPostStream(st)));
        }
        Ok(())
    })
}

/// Clones a `RsPostStream` with fresh scratch buffers (`sift_post_clone`).
///
/// # Safety
/// `src` must be valid.
pub unsafe extern "C" fn sift_rs_ps_clone(src: *const RsPostStream) -> *mut RsPostStream {
    // SAFETY: `src` is valid.
    let cloned = unsafe { (*src).0.clone_fresh() };
    Box::into_raw(Box::new(RsPostStream(cloned)))
}

/// Drops a `RsPostStream`.
///
/// # Safety
/// `s` must be null or returned by `sift_rs_ps_open` / `sift_rs_ps_clone`.
pub unsafe extern "C" fn sift_rs_ps_drop(s: *mut RsPostStream) {
    if !s.is_null() {
        // SAFETY: `s` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(s) });
    }
}

/// Returns basic metadata (`is_list`, `nwin`, `nrows`, `groups`, `plen`, `list_ob`, `list_w`).
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_is_list(s: *const RsPostStream) -> bool {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.is_list }
}

/// Returns `nwin` of `RsPostStream`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_nwin(s: *const RsPostStream) -> u32 {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.nwin }
}

/// Returns `nrows` of `RsPostStream`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_nrows(s: *const RsPostStream) -> u32 {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.nrows }
}

/// Returns `groups` stream offset of `RsPostStream`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_groups_off(s: *const RsPostStream) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.groups }
}

/// Returns `plen` of `RsPostStream`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_plen(s: *const RsPostStream) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.plen }
}

/// Returns Format 11 sidecar bytes of `RsPostStream`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_ps_fmt11_bytes(s: *const RsPostStream) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).0.fmt11_bytes() }
}

/// Resets streamed LIST cursor state on rewind (`list_span_idx = 0`) and returns `(ob, w)`.
///
/// # Safety
/// `s`, `ob_out`, and `w_out` must be valid.
pub unsafe extern "C" fn sift_rs_ps_rewind_list(
    s: *mut RsPostStream,
    ob_out: *mut u8,
    w_out: *mut u32,
) {
    // SAFETY: `s` and output pointers are valid.
    unsafe {
        (*s).0.list_span_idx = 0;
        *ob_out = (*s).0.list_ob;
        *w_out = (*s).0.list_w;
    }
}

/// Loads window containing `i` and returns pointer to its `CGroupBounds` entry.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ps_window_bound(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    i: u32,
    out: *mut *const CGroupBounds,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let slot = st.ensure_window(&mut host, i)?;
        let w = &st.win[slot];
        let p = &w.bounds[(i - w.first) as usize] as *const CGroupBounds;
        // SAFETY: `out` is writable.
        unsafe { *out = p };
        Ok(())
    })
}

/// Returns `sift_post_window_max_bound`.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ps_window_max_bound(
    s: *const RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    win: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&(*s).0, *ops) };
        let mut host = HostAdapter::new(ctx, ops_v);
        let v = st.window_max_bound(&mut host, win)?;
        // SAFETY: `out` is writable.
        unsafe { *out = v };
        Ok(())
    })
}

/// Executes `sift_post_window_seek`.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ps_window_seek(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    start: u32,
    gid: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let idx = st.window_seek_gid(&mut host, start, gid)?;
        // SAFETY: `out` is writable.
        unsafe { *out = idx };
        Ok(())
    })
}

/// Executes `post_locate`: seeks `gid` from `start` and binds `cur->gr` pointers to the loaded window.
///
/// # Safety
/// `s`, `cur`, `ops`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ps_locate(
    s: *mut RsPostStream,
    cur: *mut SiftCur,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    start: u32,
    gid: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s`, `cur`, and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let idx = st.window_seek_gid(&mut host, start, gid)?;
        if idx < st.ng {
            let slot = st.ensure_window(&mut host, idx)?;
            let w = &st.win[slot];
            let wide = st.wide;
            // SAFETY: `cur` is a valid GROUPED cursor; window arrays live in `Box<RsPostStream>`.
            unsafe {
                (*cur).u.gr.first = w.first;
                (*cur).u.gr.key = w.key.as_ptr();
                (*cur).u.gr.base = w.base.as_ptr();
                (*cur).u.gr.poff_is_64 = u8::from(wide);
                (*cur).u.gr.poff = w.poff32.as_ptr();
                (*cur).u.gr.poff64 = w.poff64.as_ptr().cast::<u8>();
            }
        }
        // SAFETY: `out` is writable.
        unsafe { *out = idx };
        Ok(())
    })
}

/// Reads group payload bytes into `RsPostStream.payload`.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ps_group_read(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    off: u64,
    len: u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let slice = st.read_group_payload(&mut host, off, len)?;
        // SAFETY: `out` is writable.
        unsafe { *out = slice.as_ptr() };
        Ok(())
    })
}

/// Returns whether group `gr_i` has `SIFT_GS_ALL_TF1`.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ps_group_all_tf1(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    gr_i: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter::new(ctx, ops_v);
        let v = st.group_all_tf1(&mut host, gr_i)?;
        // SAFETY: `out` is writable.
        unsafe { *out = v };
        Ok(())
    })
}

/// Decodes a streamed TF range `[blk_rank, blk_rank + blk_cnt)` into `tf_out`.
///
/// # Safety
/// `s`, `ops`, `tf_out[..blk_cnt]`, and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ps_tf_range(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    gr_i: u32,
    base: u32,
    n: u32,
    blk_rank: u32,
    blk_cnt: u32,
    tf_out: *mut u8,
    is_block: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out,
        };
        st.decode_tf_range(&mut host, gr_i, base, n, blk_rank, blk_cnt, is_block)
    })
}

/// Computes `sift_post_bmw128_ub` for a streamed cursor.
///
/// # Safety
/// `s`, `ops`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ps_bmw128_ub(
    s: *const RsPostStream,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    rank_lo: u32,
    rank_hi: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
    w_scale: f32,
    out: *mut f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (st, ops_v) = unsafe { (&(*s).0, *ops) };
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let v = st.bmw128_ub(&mut host, rank_lo, rank_hi, k1, b, avgdl, w_scale)?;
        // SAFETY: `out` is writable.
        unsafe { *out = v };
        Ok(())
    })
}

/// Loads target span (or extends overlapping spans) for streamed Format 11 LIST cursor seeking.
///
/// # Safety
/// `s`, `cur`, `ops`, `ls_seek_try`, `out_grp`, and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ps_list_seek(
    s: *mut RsPostStream,
    cur: *mut SiftCur,
    ctx: *mut c_void,
    ops: *const SiftPostStreamOps,
    target: u32,
    ls_seek_try: Option<
        unsafe extern "C" fn(
            *mut SiftCur,
            u32,
            *mut *const crate::bm25_simd::SiftGrp,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    out_grp: *mut *const crate::bm25_simd::SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s`, `cur`, and `ops` are valid.
        let (st, ops_v) = unsafe { (&mut (*s).0, *ops) };
        let seek_cb = ls_seek_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing ls_seek_try".to_owned(),
        })?;
        // SAFETY: `cur` is a valid LIST cursor.
        unsafe {
            if (*cur).state == 2 {
                *out_grp = core::ptr::null();
                return Ok(());
            }
            if (*cur).state == 1 && (*cur).g.gid >= target {
                *out_grp = &(*cur).g;
                return Ok(());
            }
        }
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        loop {
            let cur_sp = if st.list_span_idx > 0 {
                st.list_span_idx - 1
            } else {
                0
            };
            let sp = st.list_seek_target_span(&mut host, target)?;
            if st.list_span_idx == 0 || sp > cur_sp {
                let slice = st.load_list_spans(&mut host, sp, sp)?;
                bind_list_span(cur, &st.payload, slice.len, slice.prev, slice.n);
            }
            let mut g: *const crate::bm25_simd::SiftGrp = core::ptr::null();
            let mut eb = SiftErrBuf::default();
            // SAFETY: `seek_cb` wraps `ls_seek` in `R3_TRY`.
            let rc = unsafe { seek_cb(cur, target, &mut g, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(errbuf_to_sift(rc, &eb));
            }
            if g.is_null() {
                if st.list_span_hi < st.df {
                    let next_sp = st.list_span_idx;
                    let slice = st.load_list_spans(&mut host, next_sp, next_sp)?;
                    bind_list_span(cur, &st.payload, slice.len, slice.prev, slice.n);
                    continue;
                }
                // SAFETY: `cur` is writable.
                unsafe {
                    (*cur).state = 2;
                    *out_grp = core::ptr::null();
                }
                return Ok(());
            }
            // SAFETY: `cur` is positioned at `g`.
            let (at_end, gid) = unsafe { ((*cur).u.ls.i == (*cur).u.ls.n, (*g).gid) };
            if at_end
                && st.list_span_hi < st.df
                && let Some(slice) = st.list_extend_spans_for_gid(&mut host, gid)?
            {
                bind_list_span(cur, &st.payload, slice.len, slice.prev, slice.n);
                let mut g2: *const crate::bm25_simd::SiftGrp = core::ptr::null();
                // SAFETY: `seek_cb` wraps `ls_seek` in `R3_TRY`.
                let rc2 = unsafe { seek_cb(cur, gid, &mut g2, &mut eb) };
                if rc2 != SiftStatus::Ok {
                    return Err(errbuf_to_sift(rc2, &eb));
                }
                if g2.is_null() {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "sift: term blob at {} does not match its dictionary entry",
                            st.post_off
                        ),
                        detail: String::new(),
                    });
                }
            }
            // SAFETY: `cur` is positioned and `out_grp` is writable.
            unsafe {
                (*cur).g.base += st.list_span_lo;
                *out_grp = &(*cur).g;
            }
            return Ok(());
        }
    })
}

fn bind_list_span(cur: *mut SiftCur, payload: &[u8], len: usize, prev: u64, n: u32) {
    // SAFETY: `cur` is a valid LIST cursor and `payload[..len]` stays alive until next load.
    unsafe {
        let p = payload.as_ptr();
        (*cur).u.ls.p = p;
        (*cur).u.ls.end = p.add(len);
        (*cur).u.ls.prev = prev;
        (*cur).u.ls.n = n;
        (*cur).u.ls.i = 0;
        (*cur).u.ls.bi = 0;
        (*cur).u.ls.cstart = 0;
        (*cur).u.ls.bn = 0;
        (*cur).u.ls.ck = 0;
        (*cur).u.ls.cb.cnt = 0;
        (*cur).state = 0;
    }
}
