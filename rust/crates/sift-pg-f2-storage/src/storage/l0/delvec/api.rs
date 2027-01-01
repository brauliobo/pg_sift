pub use super::dv_exports::{sift_dv_row_deleted, sift_dv_visible_rows};
use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc};
use crate::f2::storage::l0::delvec::dv_delta_exports::{
    sift_r3_dv_dirty_granules, sift_r3_dv_part_ndead, sift_r3_dv_refresh_desc, sift_r3_dv_stamp,
    sift_r3_dvd_deserialize, sift_r3_dvd_deserialize_packed, stream_granules,
};
use crate::f2::storage::l0::delvec::dv_exports::{
    dv_settle_part_impl, sift_r3_dv_extents_push, sift_r3_dv_mask64, sift_r3_dv_read_stream, sift_r3_dv_settle,
};
use crate::f2::storage::l0::delvec::{CChainStamp, CDv, CDvGran, CDvOps};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
pub unsafe extern "C" fn sift_dv_mask64(g: *const CDvGran, snap: *mut sift_abi::HostSnap, words128: *mut u64) -> u16 {
    unsafe { sift_r3_dv_mask64(&*g, snap.as_ref(), &mut *words128.cast()) }
}
pub unsafe fn sift_dv_settle<'a>(dv: &'a CDv, horizon: u64, stripped: &mut u64) -> sift_pg_base::pg::PgBox<'a, CDv> {
    crate::manifest::pg_io::pg_call_res(None, || unsafe { sift_r3_dv_settle(dv, horizon, stripped) })
}
pub unsafe fn sift_dv_extents_push(
    rel: &sift_abi::HostRel,
    d: &sift_pg_base::abi::CSiftPartDesc,
    release: sift_pg_core::sys::root::extent::ReleaseExtents<'_>,
) {
    unsafe { pg_result(rel.as_ptr(), || sift_r3_dv_extents_push(rel, d, release)) }
}
pub unsafe fn sift_dv_settle_part(
    rel: &sift_abi::HostRel,
    part_id: u32,
    d: &mut CPartDesc,
    horizon: u64,
    release: &mut sift_pg_core::sys::root::extent::SiftExtVec,
) {
    unsafe {
        pg_result(rel.as_ptr(), || dv_settle_part_impl(rel, part_id, d, horizon, release.release_list()));
    }
}
pub unsafe fn sift_dv_read_stream<'a>(
    rel: &'a sift_abi::HostRel,
    desc: &CPartDesc,
    _part_id: u32,
    granule_rows: &[u16],
    stream_len: &mut u32,
) -> sift_pg_base::pg::PgBox<'a, CDv> {
    crate::manifest::pg_io::pg_call_res(Some(rel), || unsafe {
        sift_r3_dv_read_stream(rel, desc, granule_rows, stream_len)
    })
}
pub unsafe fn sift_dv_read<'a>(
    rel: &'a sift_abi::HostRel,
    desc: &CPartDesc,
    part_id: u32,
    granule_rows: &[u16],
) -> sift_pg_base::pg::PgBox<'a, CDv> {
    let mut len = 0u32;
    unsafe { sift_dv_read_stream(rel, desc, part_id, granule_rows, &mut len) }
}
fn decoded_dv(
    decoded: super::dv_delta_exports::DecodedDv,
    publish: impl FnOnce(&mut CDv),
) -> Option<&'static core::ffi::CStr> {
    match decoded {
        Ok(mut value) => {
            publish(unsafe { value.as_mut() });
            None
        }
        Err(reason) => Some(reason),
    }
}
pub unsafe extern "C" fn sift_dvd_deserialize(
    bytes: *const c_char,
    len: u32,
    part_gen: u64,
    dv_gen: u64,
    granule_rows: *const u16,
    ops: *const CDvOps,
    why: *mut *const c_char,
) -> *mut CDv {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |dv| {
            let bytes = sift_pg_base::guard::opt_slice(bytes.cast(), len as usize);
            let rows = sift_pg_base::guard::opt_slice(granule_rows, stream_granules(bytes));
            let result = sift_r3_dvd_deserialize(bytes, part_gen, dv_gen, rows, &*ops)?;
            *why = decoded_dv(result, |value| *dv = value).map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dvd_deserialize_packed(
    bytes: *const c_char,
    len: u64,
    nrows: u64,
    grow: u32,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
    why: *mut *const c_char,
) -> *mut CDv {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |dv| {
            let bytes = sift_pg_base::guard::opt_slice(bytes.cast(), len as usize);
            let dir = sift_pg_base::guard::some_slice(dir, stream_granules(bytes));
            let result = sift_r3_dvd_deserialize_packed(bytes, nrows, grow, dir, &*ops)?;
            *why = decoded_dv(result, |value| *dv = value).map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
pub unsafe fn sift_dv_stamp(rel: &sift_abi::HostRel, dv_blk: u32) -> CChainStamp {
    unsafe { pg_result_out(rel.as_ptr(), FromZeros::new_zeroed(), |c| sift_r3_dv_stamp(rel, dv_blk, c)) }
}
pub unsafe fn sift_dv_stream_len(rel: &sift_abi::HostRel, dv_blk: u32) -> u32 {
    unsafe { sift_dv_stamp(rel, dv_blk) }.pages
}
pub unsafe extern "C" fn sift_dv_part_ndead(rel: *mut sift_abi::HostRel, d: *const CPartDesc) -> u64 {
    unsafe { pg_result_out(rel, 0u64, |n| sift_r3_dv_part_ndead(&*rel, &*d.cast(), n)) }
}
pub unsafe fn sift_dv_refresh_desc(rel: &sift_abi::HostRel, d: &mut CPartDesc) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), 0u32, |l| {
            *l = sift_r3_dv_refresh_desc(rel, d)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_dv_dirty_granules(
    rel: &sift_abi::HostRel,
    d: &CPartDesc,
    granule_rows: &[u16],
    ngranules: u32,
    dirty_bits: Option<&mut [u64]>,
) -> u32 {
    unsafe {
        pg_result_out(rel.as_ptr(), 0u32, |n| sift_r3_dv_dirty_granules(rel, d, granule_rows, ngranules, dirty_bits, n))
    }
}
pub unsafe fn sift_dv_consolidate(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
) -> c_int {
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |t| {
            *t = super::pg::sift_r3_dv_consolidate_try(rel, part_id, key_lo)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dvd_serialize(dv: *const CDv, ops: *const CDvOps, len: *mut u32) -> *mut c_char {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let bytes = super::write::serialize_dv(&*dv, &[], &*ops)?;
            *len = bytes.len() as u32;
            *out = bytes.leak().as_mut_ptr().cast();
            Ok(())
        })
    }
}
