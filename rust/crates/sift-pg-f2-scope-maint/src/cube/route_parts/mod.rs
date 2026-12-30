use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_HAS_PARTS, SIFT_ENT_ROUTE_MAGIC,
    SIFT_ENT_ROUTE_MULTI, SIFT_ENT_ROUTE_PARTS_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_SCOPE_SPILL_BLK,
    SiftEntRouteHeaderC, SiftEntRoutePartRecC, SiftEntRoutePartTripleC, SiftEntRoutePartsHdrC,
    SiftRouteViewC, SiftScopeSectionC, sift_f2a_bytes_read, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scope_write_pad, sift_f2a_scpool_append, sift_f2a_scpool_close,
    sift_f2a_scpool_init, sift_f2a_scpool_section, sift_f2a_temp_file_limit,
};
use crate::f2::cube::route::{
    ent_route_view_homes_inner, ent_route_view_open_inner, sift_ent_route_base_len,
};
use crate::host::sift_host_current_mcxt;
mod cursor;
use core::mem::size_of;
use core::ptr;
use cursor::RoutePartCur;
use sift_abi::SiftStatus;
use sift_f2_cube::route_parts::{RouteMerge, RouteStats};
pub(crate) mod merge;
pub use merge::{
    sift_rs_f2a_ent_route_delta_merge, sift_rs_f2a_ent_route_union,
    sift_rs_f2a_ent_route_write_parts,
};
const ROUTE_CUR_BATCH: usize = 256;
unsafe fn write_empty_route_parts(
    out: &mut crate::cube::abi::SiftScopeWriteC,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hd = SiftEntRouteHeaderC {
            magic: SIFT_ENT_ROUTE_MAGIC,
            version: SIFT_ENT_ROUTE_VER,
            flags: SIFT_ENT_ROUTE_HAS_PARTS,
            nentities: 0,
            noverflow: 0,
            nhome_keys: 0,
            nfences: 0,
            max_part_gen,
        };
        let ph = SiftEntRoutePartsHdrC {
            magic: SIFT_ENT_ROUTE_PARTS_MAGIC,
            nparts: 0,
            nentries: 0,
            pad: 0,
        };
        crate::f2::cube::write_pod_st(out, &hd)?;
        crate::f2::cube::write_pod_st(out, &ph)?;
        sift_f2a_scope_write_pad(out)
    }
}
