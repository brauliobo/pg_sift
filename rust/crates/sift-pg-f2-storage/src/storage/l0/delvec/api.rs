use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, CPartDesc};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::l0::delvec::dv_delta_exports::{
    sift_r3_dv_consolidate, sift_r3_dv_dirty_granules, sift_r3_dv_part_ndead,
    sift_r3_dv_refresh_desc, sift_r3_dv_stamp, sift_r3_dvd_deserialize,
    sift_r3_dvd_deserialize_packed,
};
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_r3_dv_extents, sift_r3_dv_extents_push, sift_r3_dv_image_merge, sift_r3_dv_image_read,
    sift_r3_dv_mask64, sift_r3_dv_read_stream, sift_r3_dv_row_deleted, sift_r3_dv_settle,
    sift_r3_dv_settle_part, sift_r3_dv_visible_rows, sift_r3_dv_walk_begin, sift_r3_dv_walk_next,
};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDv, CDvGran, CDvImage, CDvMark, CDvOps, CDvWalk, CXidCacheBuf,
};
use core::ffi::{c_char, c_int};
use core::mem::zeroed;
use core::ptr;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe fn sift_dv_row_deleted(g: *const CDvGran, row: u16, xc: *mut CXidCacheBuf) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_r3_dv_row_deleted(g, row, xc, out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_mask64(
    g: *const CDvGran,
    snap: *mut sift_abi::HostSnap,
    words128: *mut u64,
) -> u16 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u16, |out, eb| {
            sift_r3_dv_mask64(g, snap, words128, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_dv_visible_rows(
    g: *const CDvGran,
    snap: *mut sift_abi::HostSnap,
    out_rows: *mut u16,
    max: u16,
) -> u16 {
    unsafe {
        pg_result_out(ptr::null_mut(), 0u16, |out| {
            sift_r3_dv_visible_rows(g, snap, out_rows, max, out)
        })
    }
}
pub unsafe fn sift_dv_settle(dv: *const CDv, horizon: u64, stripped: *mut u64) -> *mut CDv {
    unsafe {
        let mut s = 0u64;
        let out = pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_r3_dv_settle(dv, horizon, &mut s, o)
        });
        *stripped = s;
        out
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_extents(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    out_ext: *mut *mut CExtent,
) -> c_int {
    unsafe { pg_result_out(rel, 0, |n| sift_r3_dv_extents(rel, d, out_ext, n)) }
}
pub unsafe fn sift_dv_extents_push(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    v: *mut *mut CExtent,
    n: *mut c_int,
) {
    unsafe { pg_result(rel, || sift_r3_dv_extents_push(rel, d, v, n)) };
}
pub unsafe extern "C" fn sift_dv_settle_part(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) {
    unsafe {
        pg_result(rel, || {
            sift_r3_dv_settle_part(rel, part_id, d, horizon, release, nrelease)
        });
    }
}
pub unsafe fn sift_dv_read_stream(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    _part_id: u32,
    granule_rows: *const u16,
    stream_len: *mut u32,
) -> *mut CDv {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |dv| {
            sift_r3_dv_read_stream(rel, desc, granule_rows, stream_len, dv)
        })
    }
}
pub unsafe extern "C" fn sift_dv_read(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    part_id: u32,
    granule_rows: *const u16,
) -> *mut CDv {
    let mut len = 0u32;
    unsafe { sift_dv_read_stream(rel, desc, part_id, granule_rows, &mut len) }
}
pub unsafe fn sift_dv_walk_begin(
    w: *mut CDvWalk,
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_r3_dv_walk_begin(w, rel, desc, granule_rows)
        });
    }
}
pub unsafe fn sift_dv_walk_next(w: *mut CDvWalk, g: *mut CDvGran) -> bool {
    unsafe {
        let rel = (*w).rel;
        sift_pg_base::pg::frame::pg_result_out(rel, false, |more| sift_r3_dv_walk_next(w, g, more))
    }
}
pub unsafe fn sift_dv_image_read(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    unaborted: &mut bool,
) -> *mut CDvImage {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |i| {
            sift_r3_dv_image_read(rel, desc, granule_rows, unaborted, i)
        })
    }
}
pub unsafe fn sift_dv_image_merge(
    img: *const CDvImage,
    marks: *const CDvMark,
    n: c_int,
    part_gen: u64,
    dv_gen: u64,
    ngranules: u32,
    granule_rows: *const u16,
    len: &mut u32,
) -> *mut c_char {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |p| {
            sift_r3_dv_image_merge(
                img,
                marks,
                n,
                part_gen,
                dv_gen,
                ngranules,
                granule_rows,
                len,
                p,
            )
        })
    }
}
#[unsafe(no_mangle)]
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
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |dv| {
            sift_r3_dvd_deserialize(bytes, len, part_gen, dv_gen, granule_rows, ops, why, dv)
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
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |dv| {
            sift_r3_dvd_deserialize_packed(bytes, len, nrows, grow, dir, ops, why, dv)
        })
    }
}
pub unsafe fn sift_dv_stamp(rel: *mut sift_abi::HostRel, dv_blk: u32) -> CChainStamp {
    unsafe { pg_result_out(rel, zeroed(), |c| sift_r3_dv_stamp(rel, dv_blk, c)) }
}
pub unsafe extern "C" fn sift_dv_stream_len(rel: *mut sift_abi::HostRel, dv_blk: u32) -> u32 {
    unsafe { sift_dv_stamp(rel, dv_blk).pages }
}
pub unsafe extern "C" fn sift_dv_part_ndead(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
) -> u64 {
    unsafe { pg_result_out(rel, 0u64, |n| sift_r3_dv_part_ndead(rel, d, n)) }
}
pub unsafe extern "C" fn sift_dv_refresh_desc(
    rel: *mut sift_abi::HostRel,
    d: *mut CPartDesc,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0u32, |l| sift_r3_dv_refresh_desc(rel, d, l))
    }
}
pub unsafe extern "C" fn sift_dv_dirty_granules(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    granule_rows: *const u16,
    ngranules: u32,
    dirty_bits: *mut u64,
) -> u32 {
    unsafe {
        pg_result_out(rel, 0u32, |n| {
            sift_r3_dv_dirty_granules(rel, d, granule_rows, ngranules, dirty_bits, n)
        })
    }
}
pub unsafe extern "C" fn sift_dv_consolidate(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> c_int {
    unsafe { pg_result_out(rel, 0, |t| sift_r3_dv_consolidate(rel, part_id, key_lo, t)) }
}
pub unsafe extern "C" fn sift_dvd_serialize(
    dv: *const CDv,
    ops: *const CDvOps,
    len: *mut u32,
) -> *mut c_char {
    unsafe {
        let mut l = 0u64;
        let p = pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            super::write::sift_r3_dvd_serialize(dv, ptr::null(), ops, &mut l, out)
        });
        *len = l as u32;
        p
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_l0_delvec_api: sift_pg_base::FnTable<8> =
    sift_pg_base::FnTable([
        sift_dv_dirty_granules as *const ::core::ffi::c_void,
        sift_dv_part_ndead as *const ::core::ffi::c_void,
        sift_dv_read as *const ::core::ffi::c_void,
        sift_dv_refresh_desc as *const ::core::ffi::c_void,
        sift_dv_stream_len as *const ::core::ffi::c_void,
        sift_dv_visible_rows as *const ::core::ffi::c_void,
        sift_dvd_deserialize_packed as *const ::core::ffi::c_void,
        sift_dvd_serialize as *const ::core::ffi::c_void,
    ]);
