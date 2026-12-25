//! Thin FFI shim bridging `src/col/f2/scope/route.c` (`RouteScopeReader`,
//! `part_by_gen`, `route_time_safe`, `mask_worth`, `i64_in_sorted`) to
//! `#![forbid(unsafe_code)]` `sift_f2_scope_store::route_reader`.

use core::ffi::c_void;
use core::ptr;
use core::slice;
use std::cell::RefCell;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::route_reader::{
    RouteReaderErr, SafeRouteReader, i64_in_sorted, route_mask_worth, route_time_bounds_safe,
    sort_route_parts,
};

use super::scope_state_ffi::opt_slice;
use crate::ffi_guard;

/// Exact C ABI layout of `SiftScopeRoutePart` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeRoutePart {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub phys_first: u32,
    pub ngranules: u32,
    pub wanted: bool,
    pub pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CSiftScopeRoutePart>() == 24);

/// Host I/O callbacks supplied by `route.c` (all wrapped in `SIFT_HOST_TRY`).
pub type RouteReadSecFn = unsafe extern "C" fn(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type RouteZstdDecompFn = unsafe extern "C" fn(
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type RouteCrc32cFn = unsafe extern "C" fn(data: *const u8, len: usize) -> u32;

/// Heap-allocated safe route reader handle owned by `RouteMetaSlot`.
#[derive(Debug)]
struct RouteReaderHandle {
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    read_sec: RouteReadSecFn,
    zstd_decomp: RouteZstdDecompFn,
    crc32c: RouteCrc32cFn,
    inner: SafeRouteReader,
}

/// Drops any still-cached `RouteReaderHandle`s on backend exit so LSan sees zero leaks.
struct RouteReaderRegistry(HashSet<usize>);

impl Drop for RouteReaderRegistry {
    fn drop(&mut self) {
        for addr in self.0.drain() {
            // SAFETY: every address in the registry was created by `Box::into_raw` and not yet freed.
            let _ = unsafe { Box::from_raw(addr as *mut RouteReaderHandle) };
        }
    }
}

thread_local! {
    static ROUTE_READERS: RefCell<RouteReaderRegistry> = RefCell::new(RouteReaderRegistry(HashSet::new()));
}

/// Opens a chunked `RouteScopeReader` backed by `#![forbid(unsafe_code)]` `SafeRouteReader`.
///
/// # Safety
/// All callback pointers and `ok_out`/`rawlen_out`/`handle_out`/`err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_route_reader_open(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    sec_len: u64,
    read_sec: RouteReadSecFn,
    zstd_decomp: RouteZstdDecompFn,
    crc32c: RouteCrc32cFn,
    ok_out: *mut bool,
    rawlen_out: *mut u64,
    handle_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let opened = SafeRouteReader::open(sec_len, |off, dst| {
            crate::guard::host_try(|eb| {
                // SAFETY: `read_sec` wraps PG `sift_part_read_section_bytes` in `SIFT_HOST_TRY`.
                unsafe { read_sec(rel, part, sec, off, dst.len() as u64, dst.as_mut_ptr(), eb) }
            })
        })?;
        match opened {
            Some(inner) => {
                let rawlen = inner.rawlen();
                let handle = Box::into_raw(Box::new(RouteReaderHandle {
                    rel,
                    part,
                    sec,
                    read_sec,
                    zstd_decomp,
                    crc32c,
                    inner,
                }));
                ROUTE_READERS.with(|reg| {
                    reg.borrow_mut().0.insert(handle as usize);
                });
                // SAFETY: output pointers are valid.
                unsafe {
                    *ok_out = true;
                    *rawlen_out = rawlen;
                    *handle_out = handle.cast::<c_void>();
                }
            }
            None => {
                // SAFETY: output pointers are valid.
                unsafe {
                    *ok_out = false;
                    *rawlen_out = 0;
                    *handle_out = ptr::null_mut();
                }
            }
        }
        Ok(())
    })
}

/// Rebinds `rel` on an open `RouteReaderHandle` (may be null to detach).
///
/// # Safety
/// `handle` must be null or returned by `sift_rs_f2b_route_reader_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_route_reader_bind(handle: *mut c_void, rel: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: `handle` points to a live `RouteReaderHandle`.
        unsafe { (*handle.cast::<RouteReaderHandle>()).rel = rel };
    }
}

/// Frees a `RouteReaderHandle` previously returned by `sift_rs_f2b_route_reader_open`.
///
/// # Safety
/// `handle` must be null or a live pointer returned by `sift_rs_f2b_route_reader_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_route_reader_free(handle: *mut c_void) {
    if !handle.is_null() {
        let removed = ROUTE_READERS
            .try_with(|reg| reg.borrow_mut().0.remove(&(handle as usize)))
            .unwrap_or(false);
        if removed {
            // SAFETY: `handle` was present in `ROUTE_READERS` and has not been freed yet.
            let _ = unsafe { Box::from_raw(handle.cast::<RouteReaderHandle>()) };
        }
    }
}

/// Reads `len` logical bytes at `off` through `SafeRouteReader`.
///
/// # Safety
/// `handle` must be live; `out` must span `len` writable bytes; `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_route_reader_read(
    handle: *mut c_void,
    off: u64,
    len: u64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if len == 0 {
            return Ok(());
        }
        // SAFETY: `handle` is live and `out` spans `len` writable bytes.
        let (h, dst) = unsafe {
            (
                &mut *handle.cast::<RouteReaderHandle>(),
                slice::from_raw_parts_mut(out, len as usize),
            )
        };
        let (rel, part, sec, read_sec, zstd_decomp, crc32c) =
            (h.rel, h.part, h.sec, h.read_sec, h.zstd_decomp, h.crc32c);
        match h.inner.read_range(
            off,
            dst,
            |sec_off, buf| {
                crate::guard::host_try(|eb| {
                    // SAFETY: `read_sec` uses `SIFT_HOST_TRY`.
                    unsafe {
                        read_sec(
                            rel,
                            part,
                            sec,
                            sec_off,
                            buf.len() as u64,
                            buf.as_mut_ptr(),
                            eb,
                        )
                    }
                })
            },
            |src, buf| {
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: `zstd_decomp` uses `SIFT_HOST_TRY`.
                    unsafe {
                        zstd_decomp(
                            src.as_ptr(),
                            src.len(),
                            buf.as_mut_ptr(),
                            buf.len(),
                            &mut ok,
                            eb,
                        )
                    }
                })?;
                Ok(ok)
            },
            |buf| {
                // SAFETY: pure CRC32C helper.
                unsafe { crc32c(buf.as_ptr(), buf.len()) }
            },
        ) {
            Ok(()) => Ok(()),
            Err(RouteReaderErr::Host(e)) => Err(e),
            Err(RouteReaderErr::Corrupt(msg)) => Err(sift_host::SiftError::CorruptIndex {
                msg: msg.to_owned(),
                detail: String::new(),
            }),
        }
    })
}

/// Sorts `SiftScopeRoutePart` entries by `(part_gen, phys_first)`.
///
/// # Safety
/// `parts` must span `n` writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_route_sort_parts(parts: *mut CSiftScopeRoutePart, n: u32) {
    if parts.is_null() || n <= 1 {
        return;
    }
    // SAFETY: `parts` spans `n` writable entries.
    let sl = unsafe { slice::from_raw_parts_mut(parts, n as usize) };
    sort_route_parts(sl, |p| (p.part_gen, p.phys_first));
}

/// Returns whether router mask selectivity meets the 60% threshold.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_route_mask_worth(kept: u64, n: u32) -> bool {
    route_mask_worth(kept, n)
}

/// Checks whether date/time partition bounds scale safely without overflow.
///
/// # Safety
/// Slices must span `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_route_time_safe(
    unit: i64,
    has_time: *const bool,
    mins: *const i64,
    maxs: *const i64,
    n: u32,
) -> bool {
    // SAFETY: borrows partition bound slices.
    unsafe {
        let nu = n as usize;
        route_time_bounds_safe(
            unit,
            opt_slice(has_time, nu),
            opt_slice(mins, nu),
            opt_slice(maxs, nu),
        )
    }
}

/// Binary-searches sorted `arr[0..n]` for `val`.
///
/// # Safety
/// `arr` must span `n` sorted i64 values when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_i64_in_sorted(arr: *const i64, n: u32, val: i64) -> bool {
    // SAFETY: borrows `arr`.
    i64_in_sorted(unsafe { opt_slice(arr, n as usize) }, val)
}
