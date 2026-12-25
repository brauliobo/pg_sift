//! Live C-ABI cutover replacing the reader path of `src/col/f2/preagg/v2_read.c`,
//! backed by `sift-f2-preagg`.

use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_r3_chunk_ctx;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
mod cells;
pub(crate) mod entry;
mod gran;

use super::pg_alloc_in;
use super::preagg_v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, check_granule_dir_impl, preagg_read_bytes,
};
use crate::f2_derived_compact_ffi::SiftPartBuf;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_host::SiftError;

const PREAGG_SPAN_BYTES: u64 = 2 * 8192;
const SIFT_SEC_BLOCK_SIZE: u64 = 65536;
const SIZEOF_SOA_GRAN: usize = 432;

pub(crate) fn ensure_granule_dir_impl(
    rel: *mut c_void,
    pp: &CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut CPreaggRead,
) -> Result<(), SiftError> {
    if !r.dir.is_null() {
        return Ok(());
    }
    let n = (pp.hdr.ngranules as usize) + 1;
    let bytes = n * size_of::<u32>();
    // SAFETY: `pp.read` is a valid PG chunk pointer.
    let cx = unsafe { sift_r3_chunk_ctx(pp.read.cast()) };
    let dir_ptr = pg_alloc_in(cx, bytes, false)?.cast::<u32>();
    preagg_read_bytes(
        rel,
        pp,
        u64::from(cd.gran_dir_off),
        bytes as u64,
        dir_ptr.cast(),
    )?;
    // SAFETY: `dir_ptr` holds `n` readable `u32`s.
    let dir_s = unsafe { slice::from_raw_parts(dir_ptr, n) };
    check_granule_dir_impl(cd, pp.wire_layout, dir_s, pp.hdr.ngranules, pp.sec_len)?;
    r.dir = dir_ptr;
    Ok(())
}

pub(super) fn empty_preagg_gran(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cx: *mut c_void,
    granule: u32,
) -> CPreaggGran {
    CPreaggGran {
        ncells: 0,
        granule,
        cells: ptr::null_mut(),
        rel,
        pp,
        cx,
        dist: SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        },
        span: ptr::null_mut(),
        borrowed: false,
        pruned_all: false,
        _pad: [0; 6],
        read_key: 0,
        soa: ptr::null_mut(),
    }
}
