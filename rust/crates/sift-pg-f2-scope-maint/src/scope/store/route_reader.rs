use crate::cube::abi::SectionRead;
use crate::scope::store::pg::sift_pg_w5b_colz_zstd_decomp;
use crate::scope::store::pg_leaf::sift_pg_part_read_sec_bytes;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_f2_scope_store::route_reader::{
    RouteReaderErr, SafeRouteReader, i64_in_sorted, route_mask_worth, route_time_bounds_safe, sort_route_parts,
};
use sift_f2_wire::page::crc32c;
use sift_pg_col::host::types::CSiftPart;
pub use sift_pg_f2_storage::host::CSiftScopeRoutePart;
use std::cell::RefCell;
use std::collections::HashSet;
const _: () = assert!(core::mem::size_of::<CSiftScopeRoutePart>() == 24);
#[derive(Debug)]
pub(crate) struct RouteReaderHandle {
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSiftSecDirEntry,
    inner: SafeRouteReader,
}
struct RouteReaderRegistry(HashSet<usize>);
impl Drop for RouteReaderRegistry {
    fn drop(&mut self) {
        for addr in self.0.drain() {
            unsafe { sift_pg_base::guard::drop_raw_box(addr as *mut RouteReaderHandle) };
        }
    }
}
sift_pg_base::pg_backend_local! {
    static ROUTE_READERS: RefCell<RouteReaderRegistry> = RefCell::new(RouteReaderRegistry(HashSet::new()));
}
unsafe fn read_sec(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSiftSecDirEntry,
    off: u64,
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_part_read_sec_bytes(
            rel.cast::<sift_abi::HostRel>().as_ref(),
            part.cast_mut(),
            sec,
            off,
            dst.len() as u64,
            dst.as_mut_ptr().cast(),
        )
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_open(
    rel: &HostRel,
    part: &CSiftPart,
    sec: &CSiftSecDirEntry,
    sec_len: u64,
    ok_out: &mut bool,
    rawlen_out: &mut u64,
    handle_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let opened = SafeRouteReader::open(sec_len, |off, dst| unsafe { read_sec(rel.as_ptr(), part, sec, off, dst) })?;
    match opened {
        Some(inner) => {
            let rawlen = inner.rawlen();
            let handle = Box::into_raw(Box::new(RouteReaderHandle { rel: rel.as_ptr(), part, sec, inner }));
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
pub(crate) unsafe fn sift_rs_f2b_route_reader_bind(handle: *mut RouteReaderHandle, rel: Option<&HostRel>) {
    if !handle.is_null() {
        unsafe { (*handle.cast::<RouteReaderHandle>()).rel = rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()) };
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_reader_free(handle: *mut RouteReaderHandle) {
    if !handle.is_null() {
        let removed = ROUTE_READERS.try_with(|reg| reg.borrow_mut().0.remove(&(handle as usize))).unwrap_or(false);
        if removed {
            unsafe { sift_pg_base::guard::drop_raw_box(handle.cast::<RouteReaderHandle>()) };
        }
    }
}
impl SectionRead for RouteReaderHandle {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        let Self { rel, part, sec, .. } = *self;
        let read = self.inner.read_range(
            off,
            dst,
            |sec_off, buf| unsafe { read_sec(rel, &*part, &*sec, sec_off, buf) },
            |src, buf| {
                let mut ok = false;
                unsafe { sift_pg_w5b_colz_zstd_decomp(src.as_ptr(), src.len(), buf.as_mut_ptr(), buf.len(), &mut ok) }?;
                Ok(ok)
            },
            crc32c,
        );
        read.map_err(|e| match e {
            RouteReaderErr::Host(e) => e,
            RouteReaderErr::Corrupt(msg) => sift_host::SiftError::corrupt_index(msg),
        })
    }
}
pub(crate) unsafe fn sift_rs_f2b_route_sort_parts(parts: *mut CSiftScopeRoutePart, n: u32) {
    if parts.is_null() || n <= 1 {
        return;
    }
    let sl = unsafe { sift_pg_base::guard::opt_slice_mut(parts, n as usize) };
    sort_route_parts(sl, |p| (p.part_gen, p.phys_first));
}
pub(crate) fn sift_rs_f2b_route_mask_worth(kept: u64, n: u32) -> bool {
    route_mask_worth(kept, n)
}
pub(crate) fn sift_rs_f2b_route_time_safe(unit: i64, has_time: &[bool], mins: &[i64], maxs: &[i64], n: u32) -> bool {
    let _nu = n as usize;
    route_time_bounds_safe(unit, has_time, mins, maxs)
}
pub(crate) fn sift_rs_f2b_i64_in_sorted(arr: &[i64], val: i64) -> bool {
    i64_in_sorted(arr, val)
}
