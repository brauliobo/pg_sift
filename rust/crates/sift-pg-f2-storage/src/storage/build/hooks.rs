use crate::f2::storage::abi::base::{CGranuleDesc, CPartBuf};
use crate::f2::storage::meta::key_marks::SiftKeyMarksBuilder;
pub use crate::pg::externs::sift_r3_host_read_next_fxid;
pub use sift_pg_base::hash::{hash_bytes as sift_f2d_hash_bytes_u32, hash_bytes_seeded as sift_f2d_hash_bytes_ext};
#[inline]
pub fn sift_f2d_read_next_fxid() -> u64 {
    sift_pg_base::pg::xact::next_full_xid()
}
pub use crate::f2::storage::part::base::api::sift_part_section as sift_f2d_part_section;
pub use crate::f2::storage::part::base::api::sift_r3_part_read_section as sift_f2d_part_read_sec_try;
pub use crate::f2::storage::part::base::api::sift_r3_part_read_section_bytes as sift_f2d_part_read_sec_bytes_try;
pub use crate::f2::storage::part::base::sift_r3_part_open_desc as sift_f2d_part_open_desc_try;
pub use crate::host::sift_colz_available as sift_f2d_colz_available;
pub use crate::host::sift_colz_bound as sift_f2d_colz_bound;
pub use crate::host::sift_colz_compress;
pub use crate::host::sift_colz_decompress;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPendingIndex, HostRel};
#[inline]
pub fn sift_f2d_limit_skip_off_max() -> u64 {
    crate::c::limit_of(c"skip_off_max", i64::from(u32::MAX)) as u64
}
#[inline]
pub fn sift_f2d_part_buf_append_try(buf: &mut CPartBuf, src: &[u8]) -> Result<(), sift_host::SiftError> {
    if src.is_empty() {
        return Ok(());
    }
    unsafe {
        crate::f2::storage::build::stream::sift_r3_saux_part_buf_reserve(buf, src.len() as u64)?;
        let start = buf.len as usize;
        sift_pg_base::guard::opt_slice_mut(buf.data, buf.cap as usize)[start..start + src.len()].copy_from_slice(src);
        buf.len += src.len() as u64;
    }
    Ok(())
}
pub use crate::f2::storage::build::stream::sift_r3_saux_skip_caps as sift_f2d_aux_skip_caps;
pub use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids as sift_f2d_part_read_tids_try;
pub use crate::f2::storage::meta::aux_budget::sift_aux_skip_budget as sift_f2d_aux_skip_budget;
#[inline]
pub fn sift_f2d_part_granule_dir_try<'a>(
    rel: &'a HostRel,
    part: &'a sift_pg_col::host::types::CSiftPart,
) -> Result<sift_pg_base::pg::PgSlice<'a, CGranuleDesc>, sift_host::SiftError> {
    let reader = unsafe { sift_pg_col::host::types::PartReader::borrow(rel, part)? };
    crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(reader)
}
crate::pg_safe_fns! {
    #[inline]
    pub sift_f2d_cache_room(bytes: u64) -> bool => (crate::host::bindings().crt.sift_cache_room)(bytes as usize);
}
pub use sift_f2_manifest::col_delta_helpers::xid_fxid_at as sift_f2d_xid_fxid_at;
#[inline]
pub fn sift_f2d_xid_cache_init(cache: &mut crate::host::CXidCache, snap: Option<&sift_abi::HostSnap>) {
    unsafe {
        (crate::host::bindings().crt.sift_xid_cache_init)(
            core::ptr::from_mut(cache).cast(),
            snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
        )
    };
}
crate::pg_safe_fns! {
    #[inline]
    pub sift_f2d_xid_horizon_status(
    hc: &mut crate::f2::storage::build::metadata_hooks::CXidHorizonPrefix,
    xid: u32,
) -> c_int => (crate::host::bindings().crt.sift_xid_horizon_status)(core::ptr::from_mut(hc).cast(), xid);
}
#[inline]
pub fn sift_f2d_pdel_idx_build(tids: &[u64]) -> *mut c_void {
    core::ptr::from_mut(crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_build(tids).leak()).cast()
}
pub use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule as sift_f2d_dv_granule;
/* ---- xform / marks / l0 / root / point_dir / prune / build_tier_anchor direct-Rust hooks ---- */
pub(crate) use crate::f2::storage::meta::key_enc::sift_key_tuple_cmp;
pub(crate) use crate::pg::externs::sift_r3_host_now_us;
#[inline]
pub fn sift_f2d_key_marks_add(
    b: Option<&mut SiftKeyMarksBuilder>,
    first: &[crate::f2::storage::part::marks::CKeyVal],
    last: &[crate::f2::storage::part::marks::CKeyVal],
) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_add(
            b,
            sift_pg_base::guard::opt_slice(first.as_ptr().cast(), first.len()),
            sift_pg_base::guard::opt_slice(last.as_ptr().cast(), last.len()),
        )
    };
}
#[inline]
pub(crate) fn sift_f2d_key_plan_build(
    spec: &crate::f2::storage::part::marks::CKeySpec,
    kp: &[crate::f2::storage::part::marks::CKeyPred],
    in_vals: &[i64],
    plan: &mut crate::storage::meta::key_plan::SiftKeyPlanC,
) {
    unsafe {
        if !in_vals.is_empty() {
            crate::storage::meta::key_plan::sift_key_plan_build_in(
                &*core::ptr::from_ref(spec).cast(),
                sift_pg_base::guard::opt_slice(kp.as_ptr().cast(), kp.len()),
                in_vals,
                &mut *core::ptr::from_mut(plan).cast(),
            );
        } else {
            crate::f2::storage::meta::key_plan::sift_key_plan_build(
                core::ptr::from_ref(spec).cast(),
                kp.as_ptr().cast(),
                kp.len() as c_int,
                core::ptr::from_mut(plan),
            );
        }
    }
}
#[inline]
pub fn sift_f2d_spec_int_keys(spec: &crate::abi::sift_types::CSiftPartSpec) -> c_int {
    crate::f2::storage::l0::rowbuf::spec_int_keys(spec)
}
#[inline]
pub fn sift_f2d_ndv_add_bytes(ndv: Option<&mut crate::storage::meta::stats::SiftNdvSketch>, bytes: &[u8]) {
    crate::storage::meta::stats::sift_ndv_add_bytes(ndv, bytes);
}
pub(crate) use crate::f2::storage::granule::part::sift_part_add_section;
#[inline]
pub fn sift_f2d_l0_gc_init(gc: &mut sift_abi::handles::SiftL0GroupCommit) {
    unsafe { (crate::host::bindings().shm.sift_comb_pool_init)(core::ptr::from_mut(gc).cast()) };
}
pub use crate::f2::storage::l0::delvec::api::sift_dv_settle as sift_f2d_dv_settle;
#[inline]
pub fn sift_f2d_granule_rows() -> u64 {
    crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows() as u64
}
#[inline]
pub fn sift_f2d_pdel_idx_chain(tids: &[u64], base: Option<&HostPendingIndex>) -> *mut HostPendingIndex {
    unsafe {
        crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_chain(
            tids,
            base.map(|p| &*core::ptr::from_ref(p).cast::<crate::storage::l0::del::pend::CPendDelIndex>()),
        )
        .map_or(core::ptr::null_mut(), |px| core::ptr::from_ref(px).cast_mut().cast())
    }
}
pub use crate::f2::storage::common::sift_f2_str_cmp as sift_f2d_str_cmp;
pub use sift_pg_base::string_info::len as sift_f2d_strinfo_len;
#[inline]
pub fn sift_f2d_mf_read_parts_try(
    rel: &HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    np_out: &mut c_int,
    parts_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut out = ptr::null_mut();
        let st = unsafe {
            crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_parts_try(
                rel.as_ptr(),
                ptr::from_ref(entry).cast(),
                &mut out,
                np_out,
                err,
            )
        };
        *parts_out = out.cast();
        st
    })
}
