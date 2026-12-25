//! Thin C-ABI shim for `src/bm25/bridge/livebounds_fielddl.c`, driving
//! dirty-SB collection, per-term live-bound tightening, dead field-dl summing,
//! and field-dl verification through `#![forbid(unsafe_code)]` `sift_bm25::walk_driver`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::walk_driver::{
    DirtySb, FieldDlHost, LiveBoundsHost, collect_dirty_sbs, compute_dead_field_sums,
    tighten_term_bounds, verify_segment_fields,
};
use sift_bm25::walk_verify::BoundHeap;
use sift_host::SiftError;

use crate::bm25_simd::SiftGrp;
use crate::ffi_guard;
use crate::flip1_bm25::{cb_missing, cb_status_ok};
use crate::guard::{opt_slice, opt_slice_mut};

/// Opaque Rust handle owning a collected `Vec<DirtySb>` + `BoundHeap`.
#[derive(Debug)]
pub struct RsBoundSession {
    dirty: Vec<DirtySb>,
    heap: BoundHeap,
}

fn call_page_mask_flag(
    cb: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *mut u64,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    ctx: *mut c_void,
    page: i32,
    mask: &mut [u64; 8],
    name: &str,
) -> Result<bool, SiftError> {
    let f = cb.ok_or_else(|| cb_missing(name))?;
    let mut flag = false;
    let mut eb = SiftErrBuf::default();
    // SAFETY: `f` wraps a zero-longjmp page-mask query callback in `R3_TRY`.
    let st = unsafe { f(ctx, page, mask.as_mut_ptr(), &mut flag, &mut eb) };
    cb_status_ok(st, &eb)?;
    Ok(flag)
}

/// Host callbacks for `LiveBoundsHost` (`src/bm25/bridge/livebounds_fielddl.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLiveBoundsOps {
    pub docref_sb:
        Option<unsafe extern "C" fn(*mut c_void, i64, *mut u32, *mut SiftErrBuf) -> SiftStatus>,
    pub read_dirty: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub sb_dirty_blks:
        Option<unsafe extern "C" fn(*mut c_void, i64, *mut u32, *mut SiftErrBuf) -> SiftStatus>,
    pub release_sr: Option<unsafe extern "C" fn(*mut c_void)>,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub peek_gid:
        Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32, *mut SiftErrBuf) -> SiftStatus>,
    pub lookup_disk: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u32,
            *mut u32,
            *mut u8,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub seek_docs: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u32,
            *mut *const SiftGrp,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub page_mask_live: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *mut u64,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub group_all_tf1:
        Option<unsafe extern "C" fn(*mut c_void, *mut bool, *mut SiftErrBuf) -> SiftStatus>,
    pub read_block_tf:
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, *mut SiftErrBuf) -> SiftStatus>,
    pub load_block_dl:
        Option<unsafe extern "C" fn(*mut c_void, c_int, u32, c_int, *mut SiftErrBuf) -> SiftStatus>,
    pub row_max_bound: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *const u64,
            *const u64,
            bool,
            u8,
            u8,
            *mut u32,
        ) -> u8,
    >,
}

/// Host callbacks for `FieldDlHost` (`src/bm25/bridge/livebounds_fielddl.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftFieldDlOps {
    pub docs_next: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u32,
            *mut u32,
            *mut bool,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub page_present: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *mut u64,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub page_live:
        Option<unsafe extern "C" fn(*mut c_void, c_int, *mut u64, *mut SiftErrBuf) -> SiftStatus>,
    pub load_block_fdl:
        Option<unsafe extern "C" fn(*mut c_void, c_int, u32, c_int, *mut SiftErrBuf) -> SiftStatus>,
    pub block_fdl_row: Option<unsafe extern "C" fn(*mut c_void, c_int) -> *const u16>,
    pub doc_rank: Option<
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub doc_fields: Option<
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut u16, *mut SiftErrBuf) -> SiftStatus,
    >,
}

struct LbAdapter {
    ctx: *mut c_void,
    ops: SiftLiveBoundsOps,
    cur_grp: *const SiftGrp,
}

impl LiveBoundsHost for LbAdapter {
    fn docref_sb(&mut self, i: i64) -> Result<u32, SiftError> {
        let cb = self.ops.docref_sb.ok_or_else(|| SiftError::Invariant {
            msg: "missing docref_sb".to_owned(),
        })?;
        let mut sb = 0u32;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps C `docref` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, i, &mut sb, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(sb)
    }

    fn read_dirty_chunk(&mut self, base: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self.ops.read_dirty.ok_or_else(|| SiftError::Invariant {
            msg: "missing read_dirty".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_live_copy` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, base, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn sb_dirty_blocks(&mut self, i: i64) -> Result<u32, SiftError> {
        let cb = self.ops.sb_dirty_blks.ok_or_else(|| SiftError::Invariant {
            msg: "missing sb_dirty_blks".to_owned(),
        })?;
        let mut blks = 0u32;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sb_dirty_blocks` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, i, &mut blks, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(blks)
    }

    fn release_sr(&mut self) {
        if let Some(cb) = self.ops.release_sr {
            // SAFETY: non-throwing stream release.
            unsafe { cb(self.ctx) };
        }
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_interrupts {
            let mut eb = SiftErrBuf::default();
            // SAFETY: `cb` wraps `CHECK_FOR_INTERRUPTS` in `R3_TRY`.
            let st = unsafe { cb(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn peek_gid(&mut self, target_sb: u32) -> Result<u32, SiftError> {
        let cb = self.ops.peek_gid.ok_or_else(|| SiftError::Invariant {
            msg: "missing peek_gid".to_owned(),
        })?;
        let mut pg = u32::MAX;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_cur_peek_gid` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, target_sb, &mut pg, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(pg)
    }

    fn lookup_disk_bounds(
        &mut self,
        gid: u32,
        wpos: &mut u32,
        out: &mut [u8; 16],
    ) -> Result<bool, SiftError> {
        let cb = self.ops.lookup_disk.ok_or_else(|| SiftError::Invariant {
            msg: "missing lookup_disk".to_owned(),
        })?;
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `lookup_disk_bounds` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, gid, wpos, out.as_mut_ptr(), &mut ok, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(ok)
    }

    fn seek_and_load_docs(&mut self, gid: u32) -> Result<bool, SiftError> {
        let cb = self.ops.seek_docs.ok_or_else(|| SiftError::Invariant {
            msg: "missing seek_docs".to_owned(),
        })?;
        let mut g: *const SiftGrp = core::ptr::null();
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seek` + `sift_seg_docs` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, gid, &mut g, &mut ok, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        self.cur_grp = g;
        Ok(ok)
    }

    fn grp_data(&self) -> ([u64; 4], usize, &[u8]) {
        // SAFETY: `cur_grp` was set by `seek_and_load_docs`.
        unsafe {
            let g = &*self.cur_grp;
            let np: usize = g.pages.iter().map(|w| w.count_ones() as usize).sum();
            (g.pages, g.w as usize, opt_slice(g.off, np * (g.w as usize)))
        }
    }

    fn page_mask_live(&mut self, page: i32, mask: &mut [u64; 8]) -> Result<bool, SiftError> {
        call_page_mask_flag(
            self.ops.page_mask_live,
            self.ctx,
            page,
            mask,
            "page_mask_live",
        )
    }

    fn group_all_tf1(&mut self) -> Result<bool, SiftError> {
        let cb = self
            .ops
            .group_all_tf1
            .ok_or_else(|| cb_missing("group_all_tf1"))?;
        let mut all1 = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_post_group_all_tf1` in `R3_TRY`.
        cb_status_ok(unsafe { cb(self.ctx, &mut all1, &mut eb) }, &eb)?;
        Ok(all1)
    }

    fn read_block_tf(&mut self, base: u32, cnt: u32) -> Result<(), SiftError> {
        let cb = self.ops.read_block_tf.ok_or_else(|| SiftError::Invariant {
            msg: "missing read_block_tf".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_post_block_tf` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, base, cnt, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn load_block_dl(&mut self, b: i32, live_pages: u32, field: i32) -> Result<(), SiftError> {
        let cb = self.ops.load_block_dl.ok_or_else(|| SiftError::Invariant {
            msg: "missing load_block_dl".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seg_block_(field_)dl` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, b, live_pages, field, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn row_max_bound(
        &self,
        pg: usize,
        tm: &[u64; 8],
        tmc: &[u64; 8],
        all_tf1: bool,
        max_q: u8,
        cur_bound: u8,
        rank: &mut u32,
    ) -> u8 {
        match self.ops.row_max_bound {
            // SAFETY: non-throwing kernel call `sift_bm25_row_max_bound`.
            Some(cb) => unsafe {
                cb(
                    self.ctx,
                    pg as c_int,
                    tm.as_ptr(),
                    tmc.as_ptr(),
                    all_tf1,
                    max_q,
                    cur_bound,
                    rank,
                )
            },
            None => cur_bound,
        }
    }
}

struct FdlAdapter {
    ctx: *mut c_void,
    ops: SiftFieldDlOps,
}

impl FieldDlHost for FdlAdapter {
    fn docs_next(&mut self, sb: u32) -> Result<Option<(u32, bool)>, SiftError> {
        let cb = self.ops.docs_next.ok_or_else(|| SiftError::Invariant {
            msg: "missing docs_next".to_owned(),
        })?;
        let mut cur_sb = 0u32;
        let mut dirty = false;
        let mut found = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seg_docs_next` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, sb, &mut cur_sb, &mut dirty, &mut found, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(if found { Some((cur_sb, dirty)) } else { None })
    }

    fn page_present(&mut self, p: i32, out: &mut [u64; 8]) -> Result<bool, SiftError> {
        call_page_mask_flag(self.ops.page_present, self.ctx, p, out, "page_present")
    }

    fn page_live(&mut self, p: i32, out: &mut [u64; 8]) -> Result<(), SiftError> {
        let cb = self.ops.page_live.ok_or_else(|| cb_missing("page_live"))?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seg_page_live` in `R3_TRY`.
        cb_status_ok(unsafe { cb(self.ctx, p, out.as_mut_ptr(), &mut eb) }, &eb)
    }

    fn load_block_field_dl(&mut self, b: i32, want: u32, f: i32) -> Result<(), SiftError> {
        let cb = self
            .ops
            .load_block_fdl
            .ok_or_else(|| cb_missing("load_block_fdl"))?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seg_block_field_dl` in `R3_TRY`.
        cb_status_ok(unsafe { cb(self.ctx, b, want, f, &mut eb) }, &eb)
    }

    fn block_field_dl_row(&self, pg: usize) -> Option<&[u16]> {
        let cb = self.ops.block_fdl_row?;
        // SAFETY: returns pointer to 512-entry `u16` row or null.
        let p = unsafe { cb(self.ctx, pg as c_int) };
        if p.is_null() {
            None
        } else {
            // SAFETY: non-null DL row has 512 `u16` entries.
            Some(unsafe { opt_slice(p, 512) })
        }
    }

    fn doc_rank(&mut self, p: i32, off: i32) -> Result<u64, SiftError> {
        let cb = self.ops.doc_rank.ok_or_else(|| SiftError::Invariant {
            msg: "missing doc_rank".to_owned(),
        })?;
        let mut rank = 0u64;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `doc_rank_call` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, p, off, &mut rank, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(rank)
    }

    fn doc_fields(&mut self, p: i32, off: i32, out: &mut [u16]) -> Result<(), SiftError> {
        let cb = self.ops.doc_fields.ok_or_else(|| SiftError::Invariant {
            msg: "missing doc_fields".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_seg_doc_fields` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, p, off, out.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
}

/// Allocates a `RsBoundSession` and collects dirty superblocks.
///
/// # Safety
/// `ops`, `out`, `ndirty_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_lb_collect(
    ctx: *mut c_void,
    ops: *const SiftLiveBoundsOps,
    max_cand: u32,
    nsb_dm: i64,
    sb_lo: u32,
    total_dirty_bytes: u64,
    out: *mut *mut RsBoundSession,
    ndirty_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = LbAdapter {
            ctx,
            ops: ops_v,
            cur_grp: core::ptr::null(),
        };
        let dirty = collect_dirty_sbs(&mut host, nsb_dm, sb_lo, total_dirty_bytes)?;
        let nd = dirty.len() as u32;
        let sess = RsBoundSession {
            dirty,
            heap: BoundHeap::new(max_cand as usize),
        };
        // SAFETY: output pointers are writable.
        unsafe {
            *out = Box::into_raw(Box::new(sess));
            *ndirty_out = nd;
        }
        Ok(())
    })
}

/// Drops a `RsBoundSession`.
///
/// # Safety
/// `s` must be null or returned by `sift_rs_lb_collect`.
pub unsafe extern "C" fn sift_rs_lb_drop(s: *mut RsBoundSession) {
    if !s.is_null() {
        // SAFETY: `s` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(s) });
    }
}

/// Processes one term across all dirty superblocks (`bound_term_cb`).
///
/// # Safety
/// `s`, `ops`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_lb_term(
    s: *mut RsBoundSession,
    ctx: *mut c_void,
    ops: *const SiftLiveBoundsOps,
    post_off: u64,
    df: u32,
    field: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` and `ops` are valid.
        let (sess, ops_v) = unsafe { (&mut *s, *ops) };
        let mut host = LbAdapter {
            ctx,
            ops: ops_v,
            cur_grp: core::ptr::null(),
        };
        tighten_term_bounds(&mut host, &sess.dirty, post_off, df, field, &mut sess.heap)
    })
}

/// Returns number of collected bound override entries.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_lb_len(s: *const RsBoundSession) -> u32 {
    // SAFETY: `s` is valid.
    unsafe { (*s).heap.len() as u32 }
}

/// Drains bound override entries sorted by `(post_off, sb)` into `out`.
///
/// # Safety
/// `s` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_lb_drain(
    s: *mut RsBoundSession,
    out: *mut sift_bm25::walk_verify::CLive2BoundEntry,
) -> u32 {
    // SAFETY: `s` is valid.
    let sess = unsafe { &mut *s };
    let n = sess.heap.len();
    if n == 0 || out.is_null() {
        return 0;
    }
    let sorted = sess.heap.drain_sorted();
    // SAFETY: `out[..sorted.len()]` is writable.
    let dst = unsafe { opt_slice_mut(out, sorted.len()) };
    dst.copy_from_slice(&sorted);
    sorted.len() as u32
}

/// Computes dead field length sums (`dead_field_sums`).
///
/// # Safety
/// `ops`, `dead_out[..nf]`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_fdl_dead_sums(
    ctx: *mut c_void,
    ops: *const SiftFieldDlOps,
    nf: c_int,
    sb_lo: u32,
    sb_hi: u32,
    dead_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` and `dead_out[..nf]` are valid.
        let (ops_v, dead) = unsafe { (*ops, opt_slice_mut(dead_out, nf.max(0) as usize)) };
        let mut host = FdlAdapter { ctx, ops: ops_v };
        compute_dead_field_sums(&mut host, nf.max(0) as usize, sb_lo, sb_hi, dead)
    })
}

/// Verifies stored field lengths (`sift_seg_verify_fields`).
///
/// # Safety
/// `ops`, `want`, `stored`, `stored_nz`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fdl_verify(
    ctx: *mut c_void,
    ops: *const SiftFieldDlOps,
    nf: c_int,
    sb_lo: u32,
    sb_hi: u32,
    want: *const u16,
    want_len: usize,
    stored: *const u64,
    stored_nz: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nfu = nf.max(0) as usize;
        // SAFETY: caller provides valid slices and `ops`.
        let (ops_v, ws, st, snz) = unsafe {
            (
                *ops,
                opt_slice(want, want_len),
                opt_slice(stored, nfu),
                opt_slice(stored_nz, nfu),
            )
        };
        let mut host = FdlAdapter { ctx, ops: ops_v };
        verify_segment_fields(&mut host, nfu, sb_lo, sb_hi, ws, st, snz)
    })
}
