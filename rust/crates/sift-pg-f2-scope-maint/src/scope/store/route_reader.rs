use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::route_reader::{
    RouteReaderErr, SafeRouteReader, i64_in_sorted, route_mask_worth, route_time_bounds_safe,
    sort_route_parts,
};
use sift_pg_base::host_result;
pub use sift_pg_f2_storage::host::CSiftScopeRoutePart;
use std::cell::RefCell;
use std::collections::HashSet;
const _: () = assert!(core::mem::size_of::<CSiftScopeRoutePart>() == 24);
pub type RouteReadSecFn = unsafe fn(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
pub type RouteZstdDecompFn = unsafe fn(
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
pub type RouteCrc32cFn = unsafe fn(data: *const u8, len: usize) -> u32;
#[derive(Debug)]
pub(crate) struct RouteReaderHandle {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const c_void,
    read_sec: RouteReadSecFn,
    zstd_decomp: RouteZstdDecompFn,
    crc32c: RouteCrc32cFn,
    inner: SafeRouteReader,
}
struct RouteReaderRegistry(HashSet<usize>);
impl Drop for RouteReaderRegistry {
    fn drop(&mut self) {
        for addr in self.0.drain() {
            let _ = unsafe { Box::from_raw(addr as *mut RouteReaderHandle) };
        }
    }
}
sift_pg_base::pg_backend_local! {
    static ROUTE_READERS: RefCell<RouteReaderRegistry> = RefCell::new(RouteReaderRegistry(HashSet::new()));
}
pub(crate) struct SiftRsF2bRouteReaderOpenArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) sec: *const c_void,
    pub(crate) sec_len: u64,
    pub(crate) read_sec: RouteReadSecFn,
    pub(crate) zstd_decomp: RouteZstdDecompFn,
    pub(crate) crc32c: RouteCrc32cFn,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) rawlen_out: &'a1 mut u64,
    pub(crate) handle_out: &'a2 mut *mut c_void,
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_open(
    SiftRsF2bRouteReaderOpenArgs {
        rel,
        part,
        sec,
        sec_len,
        read_sec,
        zstd_decomp,
        crc32c,
        ok_out,
        rawlen_out,
        handle_out,
    }: SiftRsF2bRouteReaderOpenArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let opened = SafeRouteReader::open(sec_len, |off, dst| unsafe {
        sift_pg_base::host_result!(read_sec(
            rel,
            part,
            sec,
            off,
            dst.len() as u64,
            dst.as_mut_ptr()
        ))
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
            *ok_out = true;
            *rawlen_out = rawlen;
            *handle_out = handle.cast();
        }
        None => {
            *ok_out = false;
            *rawlen_out = 0;
            *handle_out = ptr::null_mut();
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_bind(
    handle: *mut RouteReaderHandle,
    rel: *mut HostRel,
) {
    if !handle.is_null() {
        unsafe { (*handle.cast::<RouteReaderHandle>()).rel = rel };
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_free(handle: *mut RouteReaderHandle) {
    if !handle.is_null() {
        let removed = ROUTE_READERS
            .try_with(|reg| reg.borrow_mut().0.remove(&(handle as usize)))
            .unwrap_or(false);
        if removed {
            let _ = unsafe { Box::from_raw(handle.cast::<RouteReaderHandle>()) };
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_read(
    handle: *mut RouteReaderHandle,
    off: u64,
    len: u64,
    out: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len == 0 {
            return Ok(());
        }
        let (h, dst) = (&mut *handle.cast::<RouteReaderHandle>(), out);
        let (rel, part, sec, read_sec, zstd_decomp, crc32c) =
            (h.rel, h.part, h.sec, h.read_sec, h.zstd_decomp, h.crc32c);
        match h.inner.read_range(
            off,
            dst,
            |sec_off, buf| {
                host_result!(read_sec(
                    rel,
                    part,
                    sec,
                    sec_off,
                    buf.len() as u64,
                    buf.as_mut_ptr()
                ))
            },
            |src, buf| {
                sift_pg_base::guard::host_out(false, |output, eb| {
                    zstd_decomp(
                        src.as_ptr(),
                        src.len(),
                        buf.as_mut_ptr(),
                        buf.len(),
                        output,
                        eb,
                    )
                })
            },
            |buf| crc32c(buf.as_ptr(), buf.len()),
        ) {
            Ok(()) => Ok(()),
            Err(RouteReaderErr::Host(e)) => Err(e),
            Err(RouteReaderErr::Corrupt(msg)) => Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::CorruptIndex {
                    msg: msg.to_owned(),
                    detail: String::new(),
                },
            )),
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_sort_parts(parts: *mut CSiftScopeRoutePart, n: u32) {
    if parts.is_null() || n <= 1 {
        return;
    }
    let sl = unsafe { slice::from_raw_parts_mut(parts, n as usize) };
    sort_route_parts(sl, |p| (p.part_gen, p.phys_first));
}
pub(crate) fn sift_rs_f2b_route_mask_worth(kept: u64, n: u32) -> bool {
    route_mask_worth(kept, n)
}
pub(crate) fn sift_rs_f2b_route_time_safe(
    unit: i64,
    has_time: &[bool],
    mins: &[i64],
    maxs: &[i64],
    n: u32,
) -> bool {
    let _nu = n as usize;
    route_time_bounds_safe(unit, has_time, mins, maxs)
}
pub(crate) fn sift_rs_f2b_i64_in_sorted(arr: &[i64], val: i64) -> bool {
    i64_in_sorted(arr, val)
}
