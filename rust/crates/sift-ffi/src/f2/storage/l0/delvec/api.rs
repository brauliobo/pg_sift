//! Direct C-ABI entrypoints replacing `src/col/f2/del/pg_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::{
    sift_r3_dv_consolidate, sift_r3_dv_dirty_granules, sift_r3_dv_part_ndead,
    sift_r3_dv_refresh_desc, sift_r3_dv_stamp, sift_r3_dvd_deserialize,
    sift_r3_dvd_deserialize_packed, sift_r3_dvd_gran_union, sift_r3_dvd_read_tail,
};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{
    sift_r3_dv_extents, sift_r3_dv_extents_push, sift_r3_dv_gran_bits, sift_r3_dv_image_merge,
    sift_r3_dv_image_read, sift_r3_dv_mask64, sift_r3_dv_read_masks, sift_r3_dv_read_stream,
    sift_r3_dv_row_deleted, sift_r3_dv_settle, sift_r3_dv_settle_part, sift_r3_dv_visible_rows,
    sift_r3_dv_walk_begin, sift_r3_dv_walk_next, sift_r3_dv_write,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CChainStamp, CDv, CDvGran, CDvImage, CDvMark, CDvMask, CDvOps, CDvWalk, CXidCacheBuf,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_row_deleted`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_row_deleted(
    g: *const CDvGran,
    row: u16,
    xc: *mut CXidCacheBuf,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_r3_dv_row_deleted(g, row, xc, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_mask64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_mask64(
    g: *const CDvGran,
    snap: *mut c_void,
    words128: *mut u64,
) -> u16 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u16, |out, eb| {
            sift_r3_dv_mask64(g, snap, words128, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_visible_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_visible_rows(
    g: *const CDvGran,
    snap: *mut c_void,
    out_rows: *mut u16,
    max: u16,
) -> u16 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u16, |out, eb| {
            sift_r3_dv_visible_rows(g, snap, out_rows, max, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_settle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_settle(
    dv: *const CDv,
    horizon: u64,
    stripped: *mut u64,
) -> *mut CDv {
    let mut s = 0u64;
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    let out = unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            sift_r3_dv_settle(dv, horizon, &mut s, o, eb)
        })
    };
    // SAFETY: caller guarantees `stripped` is a valid writable `FullTransactionId *`.
    unsafe { *stripped = s };
    out
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_write(
    rel: *mut c_void,
    dv: *const CDv,
    part_id: u32,
    desc: *mut CPartDesc,
) -> CExtent {
    // SAFETY: `CExtent` is POD; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            sift_r3_dv_write(rel, dv, part_id, desc, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_extents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_extents(
    rel: *mut c_void,
    d: *const CPartDesc,
    out_ext: *mut *mut CExtent,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call_out(rel, 0, |n, eb| sift_r3_dv_extents(rel, d, out_ext, n, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_extents_push`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_extents_push(
    rel: *mut c_void,
    d: *const CPartDesc,
    v: *mut *mut CExtent,
    n: *mut c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_dv_extents_push(rel, d, v, n, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_settle_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_settle_part(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_dv_settle_part(rel, part_id, d, horizon, release, nrelease, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_read_stream`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_read_stream(
    rel: *mut c_void,
    desc: *const CPartDesc,
    _part_id: u32,
    granule_rows: *const u16,
    stream_len: *mut u32,
) -> *mut CDv {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |dv, eb| {
            sift_r3_dv_read_stream(rel, desc, granule_rows, stream_len, dv, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_read(
    rel: *mut c_void,
    desc: *const CPartDesc,
    part_id: u32,
    granule_rows: *const u16,
) -> *mut CDv {
    let mut len = 0u32;
    // SAFETY: forwards to `sift_dv_read_stream` with local `len`.
    unsafe { sift_dv_read_stream(rel, desc, part_id, granule_rows, &mut len) }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_gran_bits`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_gran_bits(g: *const CDvGran) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |p, eb| {
            sift_r3_dv_gran_bits(g, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_walk_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_walk_begin(
    w: *mut CDvWalk,
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_dv_walk_begin(w, rel, desc, granule_rows, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_walk_next`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_walk_next(w: *mut CDvWalk, g: *mut CDvGran) -> bool {
    // SAFETY: `w` is a valid initialized `SiftDvWalk`.
    let rel = unsafe { (*w).rel };
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call_out(rel, false, |more, eb| sift_r3_dv_walk_next(w, g, more, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_read_masks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_read_masks(
    rel: *mut c_void,
    desc: *const CPartDesc,
    dir: *const CGranuleDesc,
    ngranules: u32,
) -> *mut CDvMask {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |m, eb| {
            sift_r3_dv_read_masks(rel, desc, dir, ngranules, m, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_image_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_image_read(
    rel: *mut c_void,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    unaborted: *mut bool,
) -> *mut CDvImage {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |i, eb| {
            sift_r3_dv_image_read(rel, desc, granule_rows, unaborted, i, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_image_merge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_image_merge(
    img: *const CDvImage,
    marks: *const CDvMark,
    n: c_int,
    part_gen: u64,
    dv_gen: u64,
    ngranules: u32,
    granule_rows: *const u16,
    len: *mut u32,
) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |p, eb| {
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
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_gran_union`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_gran_union(g: *mut CDvGran, t: *const CDvGran) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_dvd_gran_union(g, t, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_read_tail`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_read_tail(
    dv: *mut CDv,
    bytes: *const c_char,
    from: u32,
    len: u32,
    granule_rows: *const u16,
    ngranules: u32,
    ops: *const CDvOps,
) -> *const c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |w, eb| {
            sift_r3_dvd_read_tail(dv, bytes, from, len, granule_rows, ngranules, ops, w, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_deserialize`.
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
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |dv, eb| {
            sift_r3_dvd_deserialize(bytes, len, part_gen, dv_gen, granule_rows, ops, why, dv, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_deserialize_packed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_deserialize_packed(
    bytes: *const c_char,
    len: u64,
    nrows: u64,
    grow: u32,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
    why: *mut *const c_char,
) -> *mut CDv {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |dv, eb| {
            sift_r3_dvd_deserialize_packed(bytes, len, nrows, grow, dir, ops, why, dv, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_stamp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_stamp(rel: *mut c_void, dv_blk: u32) -> CChainStamp {
    // SAFETY: `CChainStamp` is POD; `pg_rs_call_out` handles PG errors safely.
    unsafe { pg_rs_call_out(rel, zeroed(), |c, eb| sift_r3_dv_stamp(rel, dv_blk, c, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_stream_len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_stream_len(rel: *mut c_void, dv_blk: u32) -> u32 {
    // SAFETY: forwards to `sift_dv_stamp`.
    unsafe { sift_dv_stamp(rel, dv_blk).pages }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_part_ndead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_part_ndead(rel: *mut c_void, d: *const CPartDesc) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call_out(rel, 0u64, |n, eb| sift_r3_dv_part_ndead(rel, d, n, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_refresh_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_refresh_desc(rel: *mut c_void, d: *mut CPartDesc) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call_out(rel, 0u32, |l, eb| sift_r3_dv_refresh_desc(rel, d, l, eb)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_dirty_granules`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_dirty_granules(
    rel: *mut c_void,
    d: *const CPartDesc,
    granule_rows: *const u16,
    ngranules: u32,
    dirty_bits: *mut u64,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u32, |n, eb| {
            sift_r3_dv_dirty_granules(rel, d, granule_rows, ngranules, dirty_bits, n, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_consolidate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_consolidate(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0, |t, eb| {
            sift_r3_dv_consolidate(rel, part_id, key_lo, t, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_serialize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_serialize(
    dv: *const CDv,
    ops: *const CDvOps,
    len: *mut u32,
) -> *mut c_char {
    let mut l = 0u64;
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    let p = unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            super::write::sift_r3_dvd_serialize(dv, ptr::null(), ops, &mut l, out, eb)
        })
    };
    // SAFETY: caller provides writable `len`.
    unsafe { *len = l as u32 };
    p
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_dv_prepare_delta`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_prepare_delta(
    rel: *mut c_void,
    d: *const CPartDesc,
    img: *const CDvImage,
    marks: *const CDvMark,
    n: c_int,
    cx: *mut c_void,
) -> *mut super::CDvAppend {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |a, eb| {
            super::v2_append::sift_r3_dv_prepare_delta(d, img.cast(), marks, n, cx, a, eb)
        })
    }
}
