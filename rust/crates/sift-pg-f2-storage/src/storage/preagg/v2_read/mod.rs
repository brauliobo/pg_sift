use sift_pg_base::pg::{McxtOps, McxtRef};

impl CPreaggPart {
    unsafe fn read_context(&self) -> McxtRef<'_> {
        unsafe { McxtRef::from_raw(crate::host::sift_r3_chunk_ctx(self.read.cast()).cast()) }
    }
}
mod cells;
mod gran;
pub mod section;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::common::{pg_alloc_in, sift_f2c_current_mem_ctx};
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, check_granule_dir_impl, preagg_read_bytes,
};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
const PREAGG_SPAN_BYTES: u64 = 2 * 8192;
const SIFT_SEC_BLOCK_SIZE: u64 = 65536;
const SIZEOF_SOA_GRAN: usize = 432;
/// The granule directory of a cube, read on its first use: one entry more than the section has granules.
pub(crate) fn granule_dir<'a>(
    rel: &sift_abi::HostRel,
    pp: &'a CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut CPreaggRead,
) -> Result<&'a [u32], SiftError> {
    unsafe {
        let n = (pp.hdr.ngranules as usize) + 1;
        if !r.dir.is_null() {
            return Ok(sift_pg_base::guard::opt_slice(r.dir, n));
        }
        let bytes = n * size_of::<u32>();
        let cx = pp.read_context();
        let dir_ptr = pg_alloc_in(cx.as_ptr(), bytes, false)?.cast::<u32>();
        preagg_read_bytes(rel, pp, u64::from(cd.gran_dir_off), bytes as u64, dir_ptr.cast())?;
        let dir_s = sift_pg_base::guard::opt_slice(dir_ptr, n);
        check_granule_dir_impl(cd, pp.wire_layout, dir_s, pp.hdr.ngranules, pp.sec_len)?;
        r.dir = dir_ptr;
        Ok(dir_s)
    }
}
pub(crate) fn empty_preagg_gran(
    rel: Option<&sift_abi::HostRel>,
    pp: *const CPreaggPart,
    cx: Option<McxtRef<'_>>,
    granule: u32,
) -> CPreaggGran {
    CPreaggGran {
        ncells: 0,
        granule,
        cells: ptr::null_mut(),
        rel: rel.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr),
        pp,
        cx: cx.map_or(ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
        dist: SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 },
        span: ptr::null_mut(),
        borrowed: false,
        pruned_all: false,
        _pad: [0; 6],
        read_key: 0,
        soa: ptr::null_mut(),
    }
}
