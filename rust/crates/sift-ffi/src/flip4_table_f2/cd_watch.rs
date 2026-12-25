//! Thin C-ABI FFI shim for `src/table/f2/col_delta/watch.c` and
//! `sift_col_delta_watch_read` / `sift_col_delta_walk_reverse` in `pg_bridge.c`.
//!
//! All watch head checksum, match, cover/set, incremental read, and reverse-walk
//! state machines live in `#![forbid(unsafe_code)]` `sift_table_f2::col_delta::{watch, watch_exec}`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f2::col_delta::dir_cov::PAGE_DATA_OFF;
use sift_table_f2::col_delta::watch_exec::{
    WalkAnchor, WalkReverseHost, WatchDirEntry, WatchReadHost, WatchSnapshot, run_walk_reverse,
    run_watch_read,
};
use sift_table_f2::col_delta::{
    WatchHeadSeenRaw, watch_compute_head_seen, watch_matches_fields, watch_page_used,
};

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::c_host::sift_host_check_interrupts;
use crate::f1_tbl_dml_ffi::f2_col_delta::{CSiftColDeltaHeadSeen, CSiftColDeltaWatch};
use crate::ffi_guard;
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftColDeltaDirEntry as R3DirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_entry_of_page, sift_cddir_entry_wanted, sift_cddir_page_span,
};
use crate::r3_tbl2_ffi::cd_dir_io::sift_rs_cddir_read_dir_chain;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor as R3Anchor;

use super::cd_bridge::CSiftColDeltaAnchor;
use super::{host_err, sift_col_delta_check_link, sift_col_delta_page_check};
use crate::flip4_table_f2::host_call;
use crate::guard::opt_slice;

/// C-ABI layout matching `SiftColDeltaWatchRead` (`src/table/f2/col_delta/col_delta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaWatchRead {
    pub manifest_blk: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub last: *mut c_char,
    pub last_blk: u32,
    pub skipped_bloom: u64,
}

#[inline]
const fn to_raw_head(h: &CSiftColDeltaHeadSeen) -> WatchHeadSeenRaw {
    WatchHeadSeenRaw {
        generation: h.generation,
        used: h.used,
        sum: h.sum,
        chain_pages: h.chain_pages,
        prev_blk: h.prev_blk,
    }
}

#[inline]
const fn from_raw_head(h: WatchHeadSeenRaw) -> CSiftColDeltaHeadSeen {
    CSiftColDeltaHeadSeen {
        generation: h.generation,
        used: h.used,
        sum: h.sum,
        chain_pages: h.chain_pages,
        _pad: 0,
        prev_blk: h.prev_blk,
    }
}

#[inline]
const fn to_walk_anchor(a: &CSiftColDeltaAnchor) -> WalkAnchor {
    WalkAnchor {
        magic: a.magic,
        version: a.version,
        npages: a.npages,
        delta_head_blkno: a.delta_head_blkno,
        flags: a.flags,
        pad: a.pad,
    }
}

/// Checks whether `w` matches the given manifest/tail/anchor tuple.
///
/// # Safety
/// `w` must be a valid `SiftColDeltaWatch`.
pub unsafe extern "C" fn sift_rs_col_delta_watch_matches_fields(
    w: *const CSiftColDeltaWatch,
    manifest_blk: u32,
    manifest_gen: u64,
    tail_blk: u32,
    delta_head_blkno: u32,
    npages: c_int,
) -> bool {
    // SAFETY: caller guarantees `w` is valid when non-null.
    let Some(watch) = (unsafe { w.as_ref() }) else {
        return false;
    };
    watch_matches_fields(
        watch.npages,
        watch.manifest_blk,
        watch.manifest_gen,
        watch.tail_blk,
        watch.delta_head_blkno,
        manifest_blk,
        manifest_gen,
        tail_blk,
        delta_head_blkno,
        npages,
    )
}

/// Covers the first `npages` of a chain up to byte `used` of page `head`.
///
/// # Safety
/// `w` and `r` must be valid; `head` must point to an 8192-byte page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_watch_cover(
    w: *mut CSiftColDeltaWatch,
    r: *const CSiftColDeltaWatchRead,
    npages: c_int,
    blk: u32,
    head: *const c_char,
    used: u32,
) {
    // SAFETY: caller guarantees `w`, `r`, and `head` are valid when non-null.
    let (Some(watch), Some(read), page) = (unsafe {
        (
            w.as_mut(),
            r.as_ref(),
            opt_slice(head.cast::<u8>(), SIFT_RS_BLCKSZ),
        )
    }) else {
        return;
    };
    let Some(seen) = watch_compute_head_seen(page, used) else {
        return;
    };
    watch.blk = blk;
    watch.manifest_blk = read.manifest_blk;
    watch.manifest_gen = read.manifest_gen;
    watch.tail_blk = read.tail_blk;
    watch.delta_head_blkno = read.delta_head_blkno;
    watch.head = from_raw_head(seen);
    watch.npages = npages;
}

/// Updates `w` to cover the entire chain read in `r` with `anchor_npages` pages.
///
/// # Safety
/// `w` and `r` must be valid; `r.last` must point to an 8192-byte page.
pub unsafe extern "C" fn sift_rs_col_delta_watch_set(
    w: *mut CSiftColDeltaWatch,
    anchor_npages: c_int,
    r: *const CSiftColDeltaWatchRead,
) {
    // SAFETY: caller guarantees `w`, `r`, and `r.last` are valid when non-null.
    unsafe {
        let Some(read) = r.as_ref() else {
            return;
        };
        let page = opt_slice(read.last.cast::<u8>(), SIFT_RS_BLCKSZ);
        if page.is_empty() {
            return;
        }
        let used = watch_page_used(page);
        sift_col_delta_watch_cover(w, r, anchor_npages, read.last_blk, read.last, used);
    }
}

/// Releases the temporary page buffer held in `r` and zeroes `r`.
///
/// # Safety
/// `r` must be a valid mutable `SiftColDeltaWatchRead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_watch_release(r: *mut CSiftColDeltaWatchRead) {
    // SAFETY: caller guarantees `r` is valid and `r.last` was allocated via `palloc`/`host_alloc`.
    unsafe {
        let Some(read) = r.as_mut() else {
            return;
        };
        if !read.last.is_null() {
            host_free(read.last.cast::<c_void>());
        }
        *read = CSiftColDeltaWatchRead {
            manifest_blk: 0,
            manifest_gen: 0,
            tail_blk: 0,
            delta_head_blkno: 0,
            last: ptr::null_mut(),
            last_blk: 0,
            skipped_bloom: 0,
        };
    }
}

/// Safe `SIFT_HOST_TRY`-wrapped callbacks for `sift_rs_watch_read_run`.
pub type WatchReadPageTryFn = unsafe extern "C" fn(
    reader: *const CSiftColDeltaPageReader,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type WatchVisitTryFn = unsafe extern "C" fn(
    visit_fn: *mut c_void,
    arg: *mut c_void,
    blk: u32,
    page: *const c_char,
    from_used: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

struct PgWatchReadHost {
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CSiftColDeltaPrune,
    read_page_try: WatchReadPageTryFn,
    visit_try: WatchVisitTryFn,
    visit_fn: *mut c_void,
    visit_arg: *mut c_void,
    last_buf: *mut c_char,
}

impl WatchReadHost for PgWatchReadHost {
    fn read_and_check_page(&mut self, blk: u32) -> Result<bool, SiftError> {
        let mut why: *const c_char = ptr::null();
        // SAFETY: `read_page_try` wraps `reader->read` in `SIFT_HOST_TRY`; `last_buf` is 8192 bytes.
        host_call(|eb| unsafe {
            (self.read_page_try)(self.reader, blk, self.last_buf, &mut why, eb)
        })?;
        if !why.is_null() {
            return Ok(false);
        }
        // SAFETY: `last_buf` holds an 8192-byte page.
        Ok(unsafe { sift_col_delta_page_check(self.last_buf.cast()) }.is_null())
    }

    fn check_link(&self, depth: i32, prev_blk: u32) -> bool {
        // SAFETY: `last_buf` holds an 8192-byte page.
        unsafe { sift_col_delta_check_link(self.last_buf.cast(), depth, prev_blk) }.is_null()
    }

    fn current_page(&self) -> &[u8] {
        // SAFETY: `last_buf` is an allocated 8192-byte page buffer.
        unsafe { opt_slice(self.last_buf.cast::<u8>(), SIFT_RS_BLCKSZ) }
    }

    fn visit_current(&mut self, blk: u32, from_used: u32) -> Result<bool, SiftError> {
        let mut ok = false;
        // SAFETY: `visit_try` wraps `visit(arg, blk, last_buf, from_used)` in `SIFT_HOST_TRY`.
        host_call(|eb| unsafe {
            (self.visit_try)(
                self.visit_fn,
                self.visit_arg,
                blk,
                self.last_buf,
                from_used,
                &mut ok,
                eb,
            )
        })?;
        Ok(ok)
    }

    fn entry_of_current_page(&self, blk: u32) -> WatchDirEntry {
        // SAFETY: `last_buf` is a checked 8192-byte column-delta page; `prune` is null or valid.
        unsafe {
            let e = sift_cddir_entry_of_page(blk, self.last_buf);
            let wanted = sift_cddir_entry_wanted(&e, self.prune);
            WatchDirEntry {
                blkno: e.blkno,
                part_gen: e.part_gen,
                attnum_bloom: e.attnum_bloom,
                wanted,
            }
        }
    }

    fn read_indexed_entries(
        &mut self,
        start: i32,
    ) -> Result<Option<Vec<WatchDirEntry>>, SiftError> {
        let mut dir_blks: *mut u32 = ptr::null_mut();
        let mut ndir: c_int = 0;
        let mut ents: *mut R3DirEntry = ptr::null_mut();
        let mut why: *const c_char = ptr::null();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: calls `r3_tbl2_ffi::cd_dir_io::sift_rs_cddir_read_dir_chain` directly.
        let st = unsafe {
            sift_rs_cddir_read_dir_chain(
                self.anchor.cast::<R3Anchor>(),
                self.reader,
                0,
                &mut dir_blks,
                &mut ndir,
                true,
                &mut ents,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut why,
                &mut eb,
            )
        };
        if !dir_blks.is_null() {
            // SAFETY: `dir_blks` was allocated via `palloc`.
            unsafe { host_free(dir_blks.cast()) };
        }
        if st != SiftStatus::Ok {
            if !ents.is_null() {
                // SAFETY: `ents` was allocated via `palloc`.
                unsafe { host_free(ents.cast()) };
            }
            return Err(host_err(st, &eb));
        }
        if !why.is_null() || ents.is_null() {
            if !ents.is_null() {
                // SAFETY: `ents` was allocated via `palloc`.
                unsafe { host_free(ents.cast()) };
            }
            return Ok(None);
        }
        // SAFETY: `anchor` is valid and `ents` has `anchor.npages` items.
        let npages = unsafe { (*self.anchor).npages as usize };
        let start_u = (start.max(0) as usize).min(npages);
        // SAFETY: `ents` has `npages` readable items; `prune` is null or valid.
        let out: Vec<WatchDirEntry> = unsafe {
            let slice = opt_slice(ents, npages);
            slice[start_u..]
                .iter()
                .map(|e| WatchDirEntry {
                    blkno: e.blkno,
                    part_gen: e.part_gen,
                    attnum_bloom: e.attnum_bloom,
                    wanted: sift_cddir_entry_wanted(e, self.prune),
                })
                .collect()
        };
        // SAFETY: frees `ents` allocated by `sift_rs_cddir_read_dir_chain`.
        unsafe { host_free(ents.cast()) };
        Ok(Some(out))
    }
}

/// Executes the full `sift_col_delta_watch_read` state machine in `#![forbid(unsafe_code)]` Rust.
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_watch_read_run(
    manifest_blk: u32,
    manifest_gen: u64,
    tail_blk: u32,
    anchor: *const CSiftColDeltaAnchor,
    entries: *const R3DirEntry,
    w: *const CSiftColDeltaWatch,
    prune: *const CSiftColDeltaPrune,
    reader: *const CSiftColDeltaPageReader,
    read_page_try: WatchReadPageTryFn,
    visit_try: WatchVisitTryFn,
    visit_fn: *mut c_void,
    visit_arg: *mut c_void,
    r: *mut CSiftColDeltaWatchRead,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `anchor`, `w`, `r`, `ok_out` are valid; `entries` and `prune` may be null.
        let (anc, watch_ref, read_out, prune_part_gen, cached_opt) = unsafe {
            let a = *anchor;
            let wr = *w;
            *r = CSiftColDeltaWatchRead {
                manifest_blk,
                manifest_gen,
                tail_blk,
                delta_head_blkno: a.delta_head_blkno,
                last: ptr::null_mut(),
                last_blk: 0,
                skipped_bloom: 0,
            };
            let pr_gen = prune.as_ref().map_or(0, |p| p.part_gen);
            let cached = if !entries.is_null() {
                let slice = opt_slice(entries, a.npages as usize);
                Some(
                    slice
                        .iter()
                        .map(|e| WatchDirEntry {
                            blkno: e.blkno,
                            part_gen: e.part_gen,
                            attnum_bloom: e.attnum_bloom,
                            wanted: sift_cddir_entry_wanted(e, prune),
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            (a, wr, &mut *r, pr_gen, cached)
        };
        let walk_anc = to_walk_anchor(&anc);
        let snap = WatchSnapshot {
            manifest_blk: watch_ref.manifest_blk,
            manifest_gen: watch_ref.manifest_gen,
            tail_blk: watch_ref.tail_blk,
            delta_head_blkno: watch_ref.delta_head_blkno,
            npages: watch_ref.npages,
            blk: watch_ref.blk,
            head: to_raw_head(&watch_ref.head),
        };
        if !walk_anc.is_sane()
            || !walk_anc.has_chain()
            || i32::from(walk_anc.npages) < snap.npages
            || (snap.npages > 0 && snap.tail_blk != tail_blk)
        {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: allocates 8192-byte page buffer in `CurrentMemoryContext` for `r->last`.
        let last_buf =
            unsafe { host_alloc(ptr::null_mut(), SIFT_RS_BLCKSZ, 8, false) }.cast::<c_char>();
        if last_buf.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory allocating watch read page buffer".to_owned(),
                hint: String::new(),
            });
        }
        read_out.last = last_buf;
        let mut host = PgWatchReadHost {
            anchor,
            reader,
            prune,
            read_page_try,
            visit_try,
            visit_fn,
            visit_arg,
            last_buf,
        };
        let res = run_watch_read(
            &mut host,
            manifest_blk,
            manifest_gen,
            tail_blk,
            walk_anc,
            &snap,
            !prune.is_null(),
            prune_part_gen,
            cached_opt.as_deref(),
        );
        match res {
            Ok(outcome) => {
                read_out.last_blk = outcome.last_blk;
                read_out.skipped_bloom = outcome.skipped_bloom;
                if !outcome.ok {
                    // SAFETY: releases `r->last` and clears `r`.
                    unsafe { sift_col_delta_watch_release(r) };
                }
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = outcome.ok };
                Ok(())
            }
            Err(e) => {
                // SAFETY: releases `r->last` on error before propagating.
                unsafe { sift_col_delta_watch_release(r) };
                Err(e)
            }
        }
    })
}

/// Safe `SIFT_HOST_TRY`-wrapped callbacks for `sift_rs_walk_reverse_run`.
pub type WalkReadTryFn = unsafe extern "C" fn(
    reader: *const CSiftColDeltaPageReader,
    is_dir: bool,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type WalkRevVisitTryFn = unsafe extern "C" fn(
    visit_fn: *mut c_void,
    arg: *mut c_void,
    page: *const c_char,
    depth: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;

struct PgWalkReverseHost {
    reader: *const CSiftColDeltaPageReader,
    read_try: WalkReadTryFn,
    visit_try: WalkRevVisitTryFn,
    visit_fn: *mut c_void,
    visit_arg: *mut c_void,
}

impl WalkReverseHost for PgWalkReverseHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS`.
        host_call(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        Ok(())
    }

    fn read_dir_page(
        &mut self,
        blk: u32,
        anchor_npages: i32,
        newest: bool,
        dir_buf: &mut [u8],
    ) -> Result<Result<(i32, i32), &'static CStr>, SiftError> {
        let mut why: *const c_char = ptr::null();
        // SAFETY: `read_try` wraps `reader->read_dir` in `SIFT_HOST_TRY`; `dir_buf` is 8192 bytes.
        host_call(|eb| unsafe {
            (self.read_try)(
                self.reader,
                true,
                blk,
                dir_buf.as_mut_ptr().cast::<c_char>(),
                &mut why,
                eb,
            )
        })?;
        let mut lo: c_int = 0;
        let mut hi: c_int = 0;
        if why.is_null() {
            // SAFETY: `dir_buf` holds an 8192-byte directory page.
            why = unsafe {
                sift_cddir_page_span(
                    dir_buf.as_ptr().cast::<c_char>(),
                    anchor_npages,
                    newest,
                    &mut lo,
                    &mut hi,
                )
            };
        }
        if !why.is_null() {
            // SAFETY: `why` is a static C string returned by reader or `sift_cddir_page_span`.
            return Ok(Err(unsafe { CStr::from_ptr(why) }));
        }
        Ok(Ok((lo, hi)))
    }

    fn read_data_page(
        &mut self,
        blk: u32,
        depth: i32,
        data_buf: &mut [u8],
    ) -> Result<Result<u32, &'static CStr>, SiftError> {
        let mut why: *const c_char = ptr::null();
        // SAFETY: `read_try` wraps `reader->read` in `SIFT_HOST_TRY`; `data_buf` is 8192 bytes.
        host_call(|eb| unsafe {
            (self.read_try)(
                self.reader,
                false,
                blk,
                data_buf.as_mut_ptr().cast::<c_char>(),
                &mut why,
                eb,
            )
        })?;
        // SAFETY: `data_buf` is an 8192-byte page and `why` is null or a static C string.
        if let Some(msg) = unsafe { super::finish_page_check(data_buf, why) } {
            return Ok(Err(msg));
        }
        let prev = u32::from_le_bytes([
            data_buf[PAGE_DATA_OFF + 12],
            data_buf[PAGE_DATA_OFF + 13],
            data_buf[PAGE_DATA_OFF + 14],
            data_buf[PAGE_DATA_OFF + 15],
        ]);
        let expect_prev = if depth == 1 { u32::MAX } else { prev };
        // SAFETY: `data_buf` holds an 8192-byte page; returned `link_why` is null or static C string.
        unsafe {
            let link_why = sift_col_delta_check_link(data_buf.as_ptr(), depth, expect_prev);
            if !link_why.is_null() {
                return Ok(Err(CStr::from_ptr(link_why)));
            }
        }
        Ok(Ok(prev))
    }

    fn visit_reverse(&mut self, data_buf: &[u8], depth: i32) -> Result<(), SiftError> {
        // SAFETY: `visit_try` wraps `visit(arg, data_buf, depth)` in `SIFT_HOST_TRY`.
        host_call(|eb| unsafe {
            (self.visit_try)(
                self.visit_fn,
                self.visit_arg,
                data_buf.as_ptr().cast::<c_char>(),
                depth,
                eb,
            )
        })?;
        Ok(())
    }
}

/// Executes the full `sift_col_delta_walk_reverse` state machine in `#![forbid(unsafe_code)]` Rust.
///
/// # Safety
/// `anchor`, `reader`, `why_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_walk_reverse_run(
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    read_try: WalkReadTryFn,
    visit_try: WalkRevVisitTryFn,
    visit_fn: *mut c_void,
    visit_arg: *mut c_void,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `anchor` and `why_out` are valid.
        let anc = unsafe {
            *why_out = ptr::null();
            to_walk_anchor(&*anchor)
        };
        let mut host = PgWalkReverseHost {
            reader,
            read_try,
            visit_try,
            visit_fn,
            visit_arg,
        };
        let why = run_walk_reverse(&mut host, anc)?;
        if let Some(msg) = why {
            // SAFETY: `why_out` is writable and `msg` is a static C string.
            unsafe { *why_out = msg.as_ptr() };
        }
        Ok(())
    })
}
