use crate::manifest::CSiftExtent;
use core::ffi::CStr;
use sift_f2_fsm::coalesce::sort_extents_and_max_end;
use sift_f2_manifest::block_walk::c_block_kind_extent_name;
use sift_f2_wire::page::{crc32c, page_seal, page_sum_ok};
use sift_host::SiftError;
pub unsafe extern "C" fn sift_rs_f2_crc32c(data: *const u8, len: usize) -> u32 {
    if data.is_null() || len == 0 {
        return crc32c(&[]);
    }
    let slice = unsafe { sift_pg_base::guard::opt_slice(data, len) };
    crc32c(slice)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_seal(page: *mut u8) {
    if let Some(buf) = unsafe { page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_mut() } {
        page_seal(buf);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_sum_ok(page: *const u8) -> bool {
    unsafe { page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_ref() }.is_some_and(page_sum_ok)
}
pub fn sift_rs_bulk_run_sort_extents(slice: &mut [CSiftExtent], max_block_number: u32) -> Result<u32, SiftError> {
    let mut pairs: Vec<(u32, u32)> = slice.iter().map(|e| (e.start, e.nblocks)).collect();
    let max_end = sort_extents_and_max_end(&mut pairs, max_block_number)?;
    for (dst, (start, nblocks)) in slice.iter_mut().zip(pairs) {
        dst.start = start;
        dst.nblocks = nblocks;
    }
    Ok(max_end)
}
pub(crate) fn sift_f2_block_extent_name(kind: u32) -> &'static CStr {
    match c_block_kind_extent_name(kind) {
        "meta" => c"meta",
        "partdir" => c"partdir",
        "partlist" => c"partlist",
        "part_tail" => c"part_tail",
        "part" => c"part",
        "packed" => c"packed",
        "delvec" => c"delvec",
        "slab" => c"slab",
        "pend_del" => c"pend_del",
        "col_delta" => c"col_delta",
        "scope_dir" => c"scope_dir",
        "scope" => c"scope",
        "proj_dir" => c"proj_dir",
        "proj_part" => c"proj_part",
        "journal" => c"journal",
        "wide" => c"wide",
        "tier_dir" => c"tier_dir",
        "fsm_list" => c"fsm_list",
        "free_slab" => c"free_slab",
        "free_extent" => c"free_extent",
        "meta_pool" => c"meta_pool",
        "struct_pending" => c"struct_pending",
        _ => c"unknown",
    }
}
