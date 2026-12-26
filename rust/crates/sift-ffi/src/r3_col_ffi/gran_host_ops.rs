//! Flat Rust host-op wrappers for `src/host_pg/col_misc_gran_pg.c` (part read/write-stream ops).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::{CStringInfoData, CZone};
use crate::r3_col_ffi::gran_host::{gran_op, gran_q};
pub use crate::r3_col_ffi::gran_host_ops_b::*;
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_pfree};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{sift_part_slice_ranges, sift_r3_part_read_ranges};
use crate::r3_f2_gp_ffi::f2_part_ffi::{CBlockReq, CCopySlice};
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CAuxBudget, CCcPolicy, CColPromo};
use crate::r3_f2_gp_ffi::granule_part_ffi::{
    SIFT_IOS_FULL_SEQ, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM, part_flags, part_remote,
};

/* ---- granule_part_ffi::mod wrappers ---- */
#[inline]
pub unsafe fn sift_r3_gp_chunk_context(ptr: *const c_void) -> *mut c_void {
    let mut c = CpgCall::default();
    c.p[0] = ptr.cast_mut();
    unsafe { gran_q(17, &mut c) };
    c.p[1]
}
#[inline]
pub unsafe fn sift_r3_gp_phase_visit(which: c_int) {
    let mut c = CpgCall::default();
    c.i[0] = if which == 0 { 6 } else { 7 };
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_gp_count_gdir_load() {
    let mut c = CpgCall::default();
    c.i[0] = 11;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_gp_cache_stats_dict(hit: bool) {
    let mut c = CpgCall::default().i(0, 5).b(0, hit);
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_gp_fsst_read_table(
    cx: *mut c_void,
    src: *const u8,
    len: u32,
    out_fsst: *mut *mut c_void,
    out_nsym: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp = core::mem::MaybeUninit::<crate::codec::SiftFsst>::uninit();
    unsafe { *out_fsst = ptr::null_mut() };
    if unsafe { crate::codec::sift_fsst_read_table(tmp.as_mut_ptr(), src, len) } == 0 {
        return SiftStatus::Ok;
    }
    let mut p = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_palloc(
            cx.cast(),
            core::mem::size_of::<crate::codec::SiftFsst>(),
            false,
            &mut p,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        ptr::copy_nonoverlapping(tmp.as_ptr(), p.cast::<crate::codec::SiftFsst>(), 1);
        *out_fsst = p;
        *out_nsym = (*p.cast::<crate::codec::SiftFsst>()).nsym;
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_gp_zstd_create_ddict_try(
    cx: *mut c_void,
    bytes: *const c_char,
    len: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cx)
        .p(1, bytes.cast_mut().cast())
        .u(0, len);
    let st = unsafe { gran_op(51, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gp_visit_tids_cb_try(
    visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    arg: *mut c_void,
    g: u32,
    tids: *const u64,
    nrows: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, visit as *mut c_void)
        .p(1, arg)
        .p(2, tids.cast_mut().cast())
        .u(0, u64::from(g))
        .u(1, u64::from(nrows));
    unsafe { gran_op(52, &mut c, err) }
}
pub unsafe fn sift_r3_gp_visit_read_ranges_try(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if n <= 0 {
        return SiftStatus::Ok;
    }
    if mode != SIFT_IOS_FULL_SEQ
        || (part_flags(part) & SIFT_PART_FLAG_INLINE_STREAM) != 0
        || !part_remote(part).is_null()
        || n == 1
    {
        return unsafe { sift_r3_part_read_ranges(rel, part, ranges, n, dst_base, mode, eb) };
    }
    let mut sorted = unsafe { core::slice::from_raw_parts(ranges, n as usize) }.to_vec();
    sorted.sort_unstable_by_key(|r| r.off);
    let page_pay = SIFT_PAGE_PAYLOAD as u64;
    let mut cap = 0u64;
    for r in &sorted {
        if r.len > 0 {
            cap = cap
                .saturating_add((r.off + u64::from(r.len) - 1) / page_pay - r.off / page_pay + 1);
        }
    }
    if cap == 0 {
        return SiftStatus::Ok;
    }
    let cap_n = cap as usize;
    let mut reqs = vec![
        CBlockReq {
            blkno: 0,
            logical_page: 0,
            slice_first: 0,
            slice_count: 0,
        };
        cap_n
    ];
    let mut slices = vec![
        CCopySlice {
            dst_off: 0,
            page_off: 0,
            len: 0,
        };
        cap_n
    ];
    let nreqs = unsafe {
        sift_part_slice_ranges(
            part,
            sorted.as_ptr(),
            n,
            reqs.as_mut_ptr(),
            slices.as_mut_ptr(),
        )
    };
    if nreqs <= 1 {
        return unsafe { sift_r3_part_read_ranges(rel, part, ranges, n, dst_base, mode, eb) };
    }
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, part.cast_mut())
        .p(2, reqs.as_mut_ptr().cast())
        .p(3, slices.as_mut_ptr().cast())
        .p(4, dst_base.cast())
        .u(0, u64::from(nreqs));
    unsafe { gran_op(53, &mut c, eb) }
}

/* ---- granule_part_ffi::write_abi::externs wrappers ---- */
#[inline]
pub unsafe fn sift_r3_gpw_f2_granule_rows() -> c_int {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    unsafe { gran_q(18, &mut c) };
    c.i[1] as c_int
}
#[inline]
pub unsafe fn sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32 {
    let mut c = CpgCall::default().i(0, 1).p(0, rec.cast_mut().cast());
    unsafe { gran_q(18, &mut c) };
    c.u[0] as u32
}
#[inline]
pub unsafe fn sift_r3_gpw_part_zones_time_bounds(
    zones: *const CZone,
    ng: c_int,
    stride: c_int,
    step: c_int,
    time_cols: *const c_int,
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32 {
    let mut c = CpgCall::default()
        .i(0, 2)
        .i(1, i64::from(ng))
        .i(2, i64::from(stride))
        .i(3, i64::from(step))
        .p(0, zones.cast_mut().cast())
        .p(1, time_cols.cast_mut().cast())
        .p(2, tmin.cast())
        .p(3, tmax.cast());
    unsafe { gran_q(18, &mut c) };
    c.u[0] as u32
}
#[inline]
pub unsafe fn sift_r3_gpw_aux_kll_explicit_k(aux: *const CAuxBudget, k: u16) -> u16 {
    let mut c = CpgCall::default()
        .i(0, 3)
        .p(0, aux.cast_mut().cast())
        .u(0, u64::from(k));
    unsafe { gran_q(18, &mut c) };
    c.u[1] as u16
}
#[inline]
pub unsafe fn sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char {
    let mut c = CpgCall::default()
        .i(0, 4)
        .p(0, pts.cast_mut().cast())
        .u(0, len)
        .u(1, u64::from(ng));
    unsafe { gran_q(18, &mut c) };
    c.p[1].cast()
}
#[inline]
pub unsafe fn sift_r3_gpw_xid_to_fxid(xid: u32) -> u64 {
    let mut c = CpgCall::default().b(0, true).u(0, u64::from(xid));
    unsafe { gran_q(8, &mut c) };
    c.u[1]
}
#[inline]
pub unsafe fn sift_r3_gpw_fsst_nsym(fsst: *const c_void) -> u32 {
    unsafe { (*fsst.cast::<crate::codec::SiftFsst>()).nsym }
}
#[inline]
pub unsafe fn sift_r3_gpw_phase_visit(which: c_int) {
    let mut c = CpgCall::default();
    c.i[0] = if which == 0 { 8 } else { 9 };
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_gpw_indexed_table(rel: *mut c_void, ncol_ids: c_int) -> bool {
    let mut c = CpgCall::default()
        .i(0, 6)
        .i(1, i64::from(ncol_ids))
        .p(0, rel);
    unsafe { gran_q(18, &mut c) };
    c.b[0]
}
#[inline]
pub unsafe fn sift_r3_gpw_join_fill_fn() -> unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)
{
    let mut c = CpgCall::default();
    c.i[0] = 7;
    unsafe { gran_q(18, &mut c) };
    unsafe { *(&raw const c.p[0]).cast() }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_append_try(
    b: *mut CPartBuf,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, b.cast())
        .p(1, data.cast_mut())
        .u(0, len);
    unsafe { gran_op(8, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_pad8_try(b: *mut CPartBuf, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = b.cast();
    unsafe { gran_op(7, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_zero_try(
    b: *mut CPartBuf,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, b.cast()).u(0, len);
    unsafe { gran_op(6, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_reserve_try(
    b: *mut CPartBuf,
    cap: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, b.cast()).u(0, cap);
    unsafe { gran_op(9, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_reset(b: *mut CPartBuf) {
    if !b.is_null() {
        unsafe { (*b).len = 0 };
    }
}
pub unsafe fn sift_r3_gpw_put_str_dict_chunk_try(
    sec: *mut CPartBuf,
    d: *const c_void,
    from: u32,
    cnt: u32,
    pol: *const CCcPolicy,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let de = unsafe { &*d.cast::<crate::r3_f2_gp_ffi::granule_abi::CR3DictEnc>() };
    let n = cnt as usize;
    let mut off = Vec::with_capacity(n + 1);
    let mut bytes = Vec::<u8>::new();
    off.push(0u32);
    for i in 0..n {
        let idx = (from as usize) + i;
        let slen = unsafe { *de.len.add(idx) } as usize;
        if slen > 0 {
            let sp = unsafe { *de.p.add(idx) }.cast::<u8>();
            bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(sp, slen) });
        }
        off.push(bytes.len() as u32);
    }
    let mut blob = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let st =
        unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init((&raw mut blob).cast(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c = CpgCall::default()
        .p(0, (&raw mut blob).cast())
        .p(1, off.as_ptr().cast_mut().cast())
        .p(2, bytes.as_ptr().cast_mut().cast())
        .p(3, pol.cast_mut().cast())
        .u(0, u64::from(cnt));
    let st = unsafe { gran_op(54, &mut c, eb) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_pfree(blob.data.cast()) };
        return st;
    }
    let ch = [blob.len as u32, cnt];
    let mut st = unsafe { sift_r3_gpw_buf_append_try(sec, ch.as_ptr().cast(), 8, eb) };
    if st == SiftStatus::Ok {
        st = unsafe { sift_r3_gpw_buf_append_try(sec, blob.data.cast(), blob.len as u64, eb) };
    }
    if st == SiftStatus::Ok {
        st = unsafe { sift_r3_gpw_buf_pad8_try(sec, eb) };
    }
    unsafe { sift_cpg_pfree(blob.data.cast()) };
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_promo_infer_try(
    col: *const CColIn,
    nrows: c_int,
    dict: *const c_void,
    out: *mut CColPromo,
    matched: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, col.cast_mut().cast())
        .p(1, dict.cast_mut())
        .p(2, out.cast())
        .i(0, i64::from(nrows));
    let st = unsafe { gran_op(60, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *matched = c.b[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_promo_zone_try(
    promo: *const CColPromo,
    col: *const CColIn,
    cnt: c_int,
    z: *mut CZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, promo.cast_mut().cast())
        .p(1, col.cast_mut().cast())
        .p(2, z.cast())
        .i(0, i64::from(cnt));
    unsafe { gran_op(61, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_col_stats_begin_try(
    nc: u16,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(nc);
    let st = unsafe { gran_op(62, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_gpw_col_stats_granule_try(
    cs: *mut c_void,
    col_idx: c_int,
    col: *const CColIn,
    nv: c_int,
    nnull: u32,
    cref: *const c_void,
    dict: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cs)
        .p(1, col.cast_mut().cast())
        .p(2, cref.cast_mut())
        .p(3, dict.cast_mut())
        .i(0, i64::from(col_idx))
        .i(1, i64::from(nv))
        .u(0, u64::from(nnull));
    unsafe { gran_op(63, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_col_stats_finish_try(
    cs: *mut c_void,
    nc: c_int,
    dicts: *const *mut c_void,
    ng: c_int,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, cs)
        .p(1, dicts.cast_mut().cast())
        .i(0, i64::from(nc))
        .i(1, i64::from(ng));
    let st = unsafe { gran_op(64, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len_out = c.u[0];
            *out = c.p[2];
        }
    }
    st
}
