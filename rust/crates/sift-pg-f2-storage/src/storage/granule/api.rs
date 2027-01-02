use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::abi::consts::{SEC_GRANULE_TSTRIDE, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_HAS_PREAGG};
use crate::f2::storage::abi::sift_part_granule_dir;

use crate::f2::storage::compact::runner::drop_api::sift_manifest_read_range;
use crate::f2::storage::l0::delvec::api::sift_dv_read;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::part::base::api::{sift_part_open_desc, sift_part_section};
use crate::storage::compact::runner::drop_api::sift_manifest_read_parts;

use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(crate) fn sift_f2_granules_emit_part(
    rel: &sift_abi::HostRel,
    part_id: u64,
    desc: &SiftPartDesc,
    fcinfo: &sift_abi::HostCallInfo,
) {
    unsafe {
        let d = ptr::from_ref(desc);
        let part = sift_part_open_desc(rel.as_ptr(), d.cast(), part_id as u32);
        let dir = sift_part_granule_dir(rel, &*part);
        let tstride = !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null();
        let ngranules = crate::f2::storage::granule::part::part_ngranules(&*part);
        let dv = if desc.dv_blk != INVALID_BLOCK_NUMBER {
            let rows: Vec<_> = dir.iter().map(|g| g.nrows).collect();
            Some(sift_dv_read(rel, &*d.cast(), part_id as u32, &rows))
        } else {
            None
        };
        for g in 0..ngranules {
            let gd = &dir[g as usize];
            let dead = dv.as_deref().and_then(|v| sift_dv_granule(v, g)).map_or(0, |d| d.ndead);
            use crate::f2::storage::root::maint::sql::{F2eField, emit_fields};
            let fs = [
                F2eField::i64(part_id as i64),
                F2eField::i64(desc.part_gen as i64),
                F2eField::i32(g as i32),
                F2eField::i32(i32::from(gd.nrows)),
                F2eField::i32(dead),
                F2eField::i32(gd.data_len as i32),
                F2eField::bool((gd.flags & SIFT_GDESC_ALL_FROZEN) != 0),
                F2eField::bool((gd.flags & SIFT_GDESC_HAS_PREAGG) != 0),
                F2eField::bool(tstride),
                F2eField::xid(gd.min_xid as u32),
                F2eField::xid(gd.max_xid as u32),
            ];
            sift_pg_base::pg::frame::global::result(|| emit_fields(fcinfo, true, &fs).map(|_| ()));
        }
    }
}
pub(crate) fn sift_f2_granules_walk_manifest(rel: &sift_abi::HostRel, fcinfo: &sift_abi::HostCallInfo) {
    unsafe {
        let mr = sift_manifest_read_range(rel);
        for i in 0..mr.n.max(0) as usize {
            let entry = &*mr.entries.add(i);
            let parts = sift_manifest_read_parts(rel, entry);
            for part in parts.as_deref().unwrap_or_default() {
                sift_f2_granules_emit_part(rel, entry.part_id, &*ptr::from_ref(part).cast(), fcinfo);
            }
        }
    }
}
