//! Live Rust FFI implementation replacing `src/col/f2/scope/spool.c`.
//!
//! `SiftScopeSpool` is completely opaque outside `spool.c`, so Rust owns the
//! struct layout directly and drives K-way external merge sort over PG `BufFile`s
//! via `sift_host_buffile_*`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::spill::{JoinStep, SpoolStream};
use sift_host::SiftError;

use super::{MAX_ALLOC_SIZE, host_pfree};
use crate::c_host::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_create_temp,
    sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_buffile_write,
    sift_host_check_interrupts, sift_host_realloc,
};
use crate::ffi_guard;

const FAN_IN: usize = 8;
const SIFT_PAIR_INIT_ROWS: u32 = (4 * 1024) / 16;
const SIFT_MEM_EXACT_BLOCK: usize = 2048;

/// Exact C ABI layout of `SiftScopeMemberKey` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeMemberKey {
    pub member: i64,
    pub key: i64,
}

const _: () = assert!(size_of::<CSiftScopeMemberKey>() == 16);

use super::dj_rt::sift_pg_mem_would_exceed as sift_f2b_hook_mem_would_exceed;
use super::pg_leaf::sift_f2b_hook_log_pair_sort;
use super::pg_leaf::sift_f2b_hook_mem_info;
use super::pg_leaf::sift_pg_mem_sort_kb as sift_f2b_hook_mem_sort_kb;
use super::pg_leaf::sift_pg_mem_used as sift_f2b_hook_mem_used;
use super::pg_leaf::sift_pg_spool_new_file as sift_f2b_hook_spool_new_file;
use super::twohop_rt::sift_f2s_join_via_step;

/// Opaque Rust-owned `SiftScopeSpool`.
#[derive(Debug)]
pub struct ScopeSpool {
    mem: *mut c_void,
    root_cx: *mut c_void,
    keys: Option<Box<ScopeSpool>>,
    file: *mut HostBufFile,
    total: u64,
    at: u64,
    n: u32,
    page_rows: u32,
    run_rows: u32,
    passes: u32,
    reads: u64,
    writes: u64,
    comparisons: u64,
    run_limit: usize,
    rows: *mut CSiftScopeMemberKey,
}

fn new_file(mem: *mut c_void) -> Result<*mut HostBufFile, SiftError> {
    let mut f: *mut HostBufFile = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: switches into `mem->root_cx` and creates temp `BufFile` inside `SIFT_HOST_TRY`.
        unsafe { sift_f2b_hook_spool_new_file(mem, &mut f, eb) }
    })?;
    let _ = sift_host_buffile_create_temp;
    Ok(f)
}

fn seek_row(file: *mut HostBufFile, row: u64) -> Result<(), SiftError> {
    let byte_off = row * (size_of::<CSiftScopeMemberKey>() as u64);
    let fileno = (byte_off / (1u64 << 30)) as i32;
    let offset = (byte_off % (1u64 << 30)) as i64;
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `BufFileSeek` inside `SIFT_HOST_TRY`.
        unsafe { sift_host_buffile_seek(file, fileno, offset, 0, eb) }
    })
}

fn rw_rows(
    file: *mut HostBufFile,
    ptr: *mut u8,
    bytes: usize,
    write: bool,
) -> Result<(), SiftError> {
    if bytes == 0 {
        return Ok(());
    }
    super::call_eb(|eb| {
        if write {
            // SAFETY: `CSiftScopeMemberKey` is `#[repr(C)]` plain data.
            unsafe { sift_host_buffile_write(file, ptr.cast_const(), bytes, eb) }
        } else {
            // SAFETY: `CSiftScopeMemberKey` is `#[repr(C)]` plain data.
            unsafe { sift_host_buffile_read_exact(file, ptr, bytes, eb) }
        }
    })
}

fn write_rows(file: *mut HostBufFile, rows: &[CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(
        file,
        rows.as_ptr().cast::<u8>().cast_mut(),
        core::mem::size_of_val(rows),
        true,
    )
}

fn read_rows(file: *mut HostBufFile, dst: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(
        file,
        dst.as_mut_ptr().cast::<u8>(),
        core::mem::size_of_val(dst),
        false,
    )
}

fn write_run(s: &mut ScopeSpool, rows: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    if s.file.is_null() {
        s.file = new_file(s.mem)?;
    }
    let mut comps = 0u64;
    rows.sort_unstable_by(|a, b| {
        comps += 1;
        a.cmp(b)
    });
    s.comparisons += comps;
    write_rows(s.file, rows)?;
    s.writes += rows.len() as u64;
    Ok(())
}

fn spill(s: &mut ScopeSpool) -> Result<(), SiftError> {
    let n = s.n as usize;
    // SAFETY: `s.rows` holds `n` initialized entries.
    let rows = unsafe { slice::from_raw_parts_mut(s.rows, n) };
    write_run(s, rows)?;
    if let Some(ref mut keys) = s.keys {
        for r in rows.iter_mut() {
            *r = CSiftScopeMemberKey {
                member: r.key,
                key: 0,
            };
        }
        write_run(keys, rows)?;
        keys.total += n as u64;
    }
    s.n = 0;
    Ok(())
}

struct MergeRun {
    at: u64,
    end: u64,
    pos: usize,
    page: Vec<CSiftScopeMemberKey>,
}

fn load_page(s: &mut ScopeSpool, r: &mut MergeRun) -> Result<(), SiftError> {
    let count = u64::from(s.page_rows).min(r.end - r.at) as usize;
    crate::guard::host_try(|eb| {
        // SAFETY: guarded interrupt check.
        unsafe { sift_host_check_interrupts(eb) }
    })?;
    seek_row(s.file, r.at)?;
    read_rows(s.file, &mut r.page[..count])?;
    r.pos = 0;
    s.reads += count as u64;
    Ok(())
}

fn merge_runs(
    s: &mut ScopeSpool,
    runs: &mut [MergeRun],
    out: *mut HostBufFile,
    start: u64,
    width: u64,
) -> Result<(), SiftError> {
    let mut n = 0usize;
    let mut i = start;
    while i < s.total && n < FAN_IN {
        runs[n].at = i;
        runs[n].end = (i + width).min(s.total);
        load_page(s, &mut runs[n])?;
        n += 1;
        i += width;
    }
    loop {
        let mut winner: Option<usize> = None;
        for (idx, r) in runs.iter().enumerate().take(n) {
            if r.at < r.end {
                let row = r.page[r.pos];
                if winner.is_none_or(|w| row < runs[w].page[runs[w].pos]) {
                    winner = Some(idx);
                }
            }
        }
        let Some(w) = winner else {
            break;
        };
        let row = runs[w].page[runs[w].pos];
        write_rows(out, &[row])?;
        s.writes += 1;
        runs[w].at += 1;
        runs[w].pos += 1;
        if runs[w].at < runs[w].end && runs[w].pos == s.page_rows as usize {
            load_page(s, &mut runs[w])?;
        }
    }
    Ok(())
}

fn merge_passes(s: &mut ScopeSpool, run_rows: u32) -> Result<(), SiftError> {
    let sort_kb = sift_f2b_hook_mem_sort_kb(128).max(1) as usize;
    let mut bytes = sort_kb * 1024 / 2;
    // SAFETY: pure memory budget check.
    if unsafe { sift_f2b_hook_mem_would_exceed(s.mem, bytes) } {
        bytes = FAN_IN * 32 * size_of::<CSiftScopeMemberKey>();
    }
    let page_rows = (bytes / FAN_IN / size_of::<CSiftScopeMemberKey>()).max(1);
    s.page_rows = page_rows as u32;
    let mut runs: Vec<MergeRun> = (0..FAN_IN)
        .map(|_| MergeRun {
            at: 0,
            end: 0,
            pos: 0,
            page: vec![CSiftScopeMemberKey::default(); page_rows],
        })
        .collect();
    let mut width = u64::from(run_rows);
    while width < s.total {
        let out = new_file(s.mem)?;
        let mut i = 0u64;
        while i < s.total {
            merge_runs(s, &mut runs, out, i, width)?;
            i += (FAN_IN as u64) * width;
        }
        // SAFETY: closes old temp file.
        unsafe { sift_host_buffile_close(s.file) };
        s.file = out;
        s.passes += 1;
        width *= FAN_IN as u64;
    }
    if !s.file.is_null() {
        seek_row(s.file, 0)?;
    }
    s.at = 0;
    Ok(())
}

/// Replaces `sift_scope_spool_new` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `mem`, `spool_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_spool_new(
    mem: *mut c_void,
    kind: i32,
    spool_out: *mut *mut ScopeSpool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut root_cx: *mut c_void = ptr::null_mut();
        let mut budget = 0usize;
        // SAFETY: reads `mem->root_cx` and `mem->budget`.
        unsafe { sift_f2b_hook_mem_info(mem, &mut root_cx, &mut budget) };
        let indexed = kind == 1 || kind == 3; // SIFT_RUN_READ_INDEXED or SIFT_RUN_INDEXED
        let mut rows = SIFT_PAIR_INIT_ROWS;
        let mut bytes = (rows as usize) * size_of::<CSiftScopeMemberKey>();
        // SAFETY: pure budget check.
        if unsafe { sift_f2b_hook_mem_would_exceed(mem, bytes) } {
            rows = (SIFT_MEM_EXACT_BLOCK / size_of::<CSiftScopeMemberKey>()).max(1) as u32;
            bytes = (rows as usize) * size_of::<CSiftScopeMemberKey>();
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates row buffer inside `root_cx` via `sift_host_alloc`.
        let rows_ptr = unsafe {
            sift_host_alloc(
                root_cx.cast::<HostMemCtx>(),
                ptr::null_mut(),
                bytes,
                8,
                false,
                &mut eb,
            )
        };
        if rows_ptr.is_null() {
            return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        let run_limit = bytes.max((budget / 4).min(MAX_ALLOC_SIZE));
        let keys = indexed.then(|| {
            Box::new(ScopeSpool {
                mem,
                root_cx,
                keys: None,
                file: ptr::null_mut(),
                total: 0,
                at: 0,
                n: 0,
                page_rows: 0,
                run_rows: 0,
                passes: 0,
                reads: 0,
                writes: 0,
                comparisons: 0,
                run_limit: 0,
                rows: ptr::null_mut(),
            })
        });
        // SAFETY: updates memory tracker high-water mark.
        unsafe { sift_f2b_hook_mem_used(mem) };
        let boxed = Box::new(ScopeSpool {
            mem,
            root_cx,
            keys,
            file: ptr::null_mut(),
            total: 0,
            at: 0,
            n: 0,
            page_rows: 0,
            run_rows: rows,
            passes: 0,
            reads: 0,
            writes: 0,
            comparisons: 0,
            run_limit,
            rows: rows_ptr.cast::<CSiftScopeMemberKey>(),
        });
        // SAFETY: `spool_out` is writable.
        unsafe { *spool_out = Box::into_raw(boxed) };
        Ok(())
    })
}

/// Replaces `sift_scope_spool_spilled` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s` must be a valid `const ScopeSpool *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_spilled(s: *const ScopeSpool) -> bool {
    // SAFETY: `s` is valid.
    !unsafe { (*s).file }.is_null()
}

/// Replaces `sift_scope_spool_rows` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s` and `n` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_rows(
    s: *mut ScopeSpool,
    n: *mut u32,
) -> *mut CSiftScopeMemberKey {
    // SAFETY: `s` and `n` are valid.
    unsafe {
        *n = (*s).n;
        (*s).rows
    }
}

/// Replaces `sift_scope_spool_put` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_spool_put(
    s_ptr: *mut ScopeSpool,
    a: i64,
    b: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s_ptr` is valid.
        let s = unsafe { &mut *s_ptr };
        if s.n == s.run_rows {
            let bytes = (s.run_rows as usize).saturating_mul(2 * size_of::<CSiftScopeMemberKey>());
            // SAFETY: pure budget check.
            let can_grow = s.file.is_null()
                && bytes <= s.run_limit
                && !unsafe { sift_f2b_hook_mem_would_exceed(s.mem, bytes) };
            if can_grow {
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: grows PG-allocated `s.rows`.
                let new_p =
                    unsafe { sift_host_realloc(s.rows.cast(), ptr::null_mut(), bytes, &mut eb) };
                if new_p.is_null() {
                    return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
                }
                s.rows = new_p.cast::<CSiftScopeMemberKey>();
                s.run_rows *= 2;
                // SAFETY: updates tracker high-water mark.
                unsafe { sift_f2b_hook_mem_used(s.mem) };
            } else {
                spill(s)?;
            }
        }
        // SAFETY: `s.n < s.run_rows`.
        unsafe {
            *s.rows.add(s.n as usize) = CSiftScopeMemberKey { member: a, key: b };
        }
        s.n += 1;
        s.total += 1;
        Ok(())
    })
}

/// Replaces `sift_scope_spool_sort` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s_ptr`, `keys_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_spool_sort(
    s_ptr: *mut ScopeSpool,
    keys_out: *mut *mut ScopeSpool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s_ptr` is valid.
        let s = unsafe { &mut *s_ptr };
        if s.file.is_null() {
            // SAFETY: `s.rows` holds `s.n` entries.
            let rows = unsafe { slice::from_raw_parts_mut(s.rows, s.n as usize) };
            let mut comps = 0u64;
            rows.sort_unstable_by(|a, b| {
                comps += 1;
                a.cmp(b)
            });
            s.comparisons += comps;
            s.at = 0;
            // SAFETY: `keys_out` is writable.
            unsafe { *keys_out = ptr::null_mut() };
            return Ok(());
        }
        spill(s)?;
        if !s.rows.is_null() {
            // SAFETY: `s.rows` came from `sift_host_alloc`.
            unsafe { host_pfree(s.rows.cast()) };
            s.rows = ptr::null_mut();
        }
        let rr = s.run_rows;
        merge_passes(s, rr)?;
        if let Some(ref mut keys) = s.keys {
            merge_passes(keys, rr)?;
        }
        let kptr = match s.keys.as_mut() {
            Some(k) => (&raw mut **k),
            None => ptr::null_mut(),
        };
        // SAFETY: `keys_out` is writable.
        unsafe { *keys_out = kptr };
        Ok(())
    })
}

/// Replaces `sift_scope_spool_seek` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s_ptr` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_spool_seek(
    s_ptr: *mut ScopeSpool,
    row: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s_ptr` is valid.
        let s = unsafe { &mut *s_ptr };
        if !s.file.is_null() {
            seek_row(s.file, row)?;
        }
        s.at = row;
        Ok(())
    })
}

/// Replaces `sift_scope_spool_next` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s_ptr`, `a`, `b`, `has_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_spool_next(
    s_ptr: *mut ScopeSpool,
    a: *mut i64,
    b: *mut i64,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s_ptr` is valid.
        let s = unsafe { &mut *s_ptr };
        if s.at == s.total {
            // SAFETY: `has_out` is writable.
            unsafe { *has_out = false };
            return Ok(());
        }
        let row = if s.file.is_null() {
            // SAFETY: `s.at < s.total == s.n`.
            unsafe { *s.rows.add(s.at as usize) }
        } else {
            let mut r = CSiftScopeMemberKey::default();
            read_rows(s.file, slice::from_mut(&mut r))?;
            s.reads += 1;
            r
        };
        s.at += 1;
        // SAFETY: output pointers are writable.
        unsafe {
            *a = row.member;
            *b = row.key;
            *has_out = true;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_spool_free` (`src/col/f2/scope/spool.c`).
///
/// # Safety
/// `s_ptr` must be a pointer returned by `sift_rs_f2b_spool_new` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spool_free(s_ptr: *mut ScopeSpool) {
    if s_ptr.is_null() {
        return;
    }
    // SAFETY: takes ownership of the `Box<ScopeSpool>` allocated in `sift_rs_f2b_spool_new`.
    let mut s = unsafe { Box::from_raw(s_ptr) };
    // SAFETY: optional SIFT_TESTING debug log hook.
    unsafe {
        sift_f2b_hook_log_pair_sort(
            s.total,
            s.passes,
            s.reads,
            s.writes,
            s.comparisons,
            s.keys.is_some(),
        );
    }
    if let Some(mut k) = s.keys.take() {
        // SAFETY: optional SIFT_TESTING debug log hook for key stream.
        unsafe {
            sift_f2b_hook_log_pair_sort(k.total, k.passes, k.reads, k.writes, k.comparisons, false);
        }
        if !k.file.is_null() {
            // SAFETY: closes PG temp BufFile.
            unsafe { sift_host_buffile_close(k.file) };
            k.file = ptr::null_mut();
        }
        if !k.rows.is_null() {
            // SAFETY: frees PG-allocated rows.
            unsafe { host_pfree(k.rows.cast()) };
            k.rows = ptr::null_mut();
        }
    }
    if !s.file.is_null() {
        // SAFETY: closes PG temp BufFile.
        unsafe { sift_host_buffile_close(s.file) };
    }
    if !s.rows.is_null() {
        // SAFETY: frees PG-allocated rows.
        unsafe { host_pfree(s.rows.cast()) };
    }
    let _ = s.root_cx;
}

struct SpoolRef(*mut ScopeSpool);

impl sift_f2_scope_store::spill::SpoolStream for SpoolRef {
    type Error = SiftError;

    fn sort(&mut self) -> Result<(), SiftError> {
        let mut keys_out: *mut ScopeSpool = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: sorts `self.0` via `sift_rs_f2b_spool_sort`.
            unsafe { sift_rs_f2b_spool_sort(self.0, &mut keys_out, eb) }
        })
    }

    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, SiftError> {
        let (mut a, mut b, mut has) = (0i64, 0i64, false);
        crate::guard::host_try(|eb| {
            // SAFETY: reads next pair from `self.0`.
            unsafe { sift_rs_f2b_spool_next(self.0, &mut a, &mut b, &mut has, eb) }
        })?;
        Ok(has.then_some((a, b)))
    }

    fn seek(&mut self, pos: u64) -> Result<(), SiftError> {
        crate::guard::host_try(|eb| {
            // SAFETY: seeks `self.0` to `pos`.
            unsafe { sift_rs_f2b_spool_seek(self.0, pos, eb) }
        })
    }

    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), SiftError> {
        crate::guard::host_try(|eb| {
            // SAFETY: appends `(a, b)` into `self.0`.
            unsafe { sift_rs_f2b_spool_put(self.0, a, b, eb) }
        })
    }
}

/// Replaces `join_via` in `src/col/f2/scope/twohop.c` via `#![forbid(unsafe_code)]`
/// `sift_f2_scope_store::spill::join_via_spools`.
///
/// # Safety
/// `groups`, `hop`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_spool_join_via(
    groups: *mut ScopeSpool,
    hop: *mut ScopeSpool,
    out: *mut ScopeSpool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut g = SpoolRef(groups);
        let mut h = SpoolRef(hop);
        let mut o = SpoolRef(out);
        sift_f2_scope_store::spill::join_via_spools(
            &mut g,
            &mut h,
            &mut o,
            || {
                crate::guard::host_try(|eb| {
                    // SAFETY: checks PG interrupts inside `SIFT_HOST_TRY`.
                    unsafe { sift_host_check_interrupts(eb) }
                })
            },
            |step| sift_f2s_join_via_step(step == JoinStep::EmitKeys),
        )
    })
}

#[inline]
unsafe fn remap_raw_code(codes: *const u32, code: i64) -> i64 {
    if !codes.is_null() && code < 0 {
        // SAFETY: `sift_keymap_collect_end` allocates an entry for every negative transient code `-1 - idx`.
        i64::from(unsafe { *codes.add((-1 - code) as usize) })
    } else {
        code
    }
}

/// Remaps transient negative member/key codes in-place or via spilled spool
/// (`sift_f2s_load_pairs` in `src/col/f2/scope/twohop.c`).
///
/// # Safety
/// `pairs_io`, `mem`, and `err` must be valid; `member_codes` / `key_codes` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_spool_remap_codes(
    pairs_io: *mut *mut ScopeSpool,
    mem: *mut c_void,
    member_codes: *const u32,
    key_codes: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads current spool pointer.
        let pairs = unsafe { *pairs_io };
        // SAFETY: checks whether `pairs` spilled to disk.
        let spilled = unsafe { sift_scope_spool_spilled(pairs) };
        if spilled {
            let mut mapped: *mut ScopeSpool = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates `SIFT_RUN_INDEXED` (3) output spool.
                unsafe { sift_rs_f2b_spool_new(mem, 3, &mut mapped, eb) }
            })?;
            let mut src = SpoolRef(pairs);
            let mut dst = SpoolRef(mapped);
            src.sort()?;
            while let Some((a, b)) = src.next_pair()? {
                crate::guard::host_try(|eb| {
                    // SAFETY: checks PG interrupts.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                // SAFETY: `member_codes`/`key_codes` cover every transient code in `pairs`.
                let (ra, rb) = unsafe {
                    (
                        remap_raw_code(member_codes, a),
                        remap_raw_code(key_codes, b),
                    )
                };
                dst.put_pair(ra, rb)?;
            }
            // SAFETY: frees old spool and stores replacement.
            unsafe {
                sift_scope_spool_free(pairs);
                *pairs_io = mapped;
            }
        } else {
            let mut n = 0u32;
            // SAFETY: borrows in-memory row buffer of `pairs`.
            let rows = unsafe { sift_scope_spool_rows(pairs, &mut n) };
            let sl = if n == 0 || rows.is_null() {
                &mut [][..]
            } else {
                // SAFETY: `rows` spans `n` writable `CSiftScopeMemberKey`s.
                unsafe { slice::from_raw_parts_mut(rows, n as usize) }
            };
            for row in sl.iter_mut() {
                crate::guard::host_try(|eb| {
                    // SAFETY: checks PG interrupts.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                // SAFETY: `member_codes`/`key_codes` cover every transient code in `pairs`.
                unsafe {
                    row.member = remap_raw_code(member_codes, row.member);
                    row.key = remap_raw_code(key_codes, row.key);
                }
            }
        }
        Ok(())
    })
}
