use crate::f2::manifest::mf::rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::bl::{SiftF2BlReq, bl_fast, bl_op};
use crate::f2::storage::build::core::CManifestEdit;
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::root::stor::{SiftF2StorReq, st_op};
use crate::host::{SiftPreaggPlan, sift_preagg_v2_add_granule, sift_preagg_v2_begin};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgDsaArea, SiftErrBuf, SiftStatus};
/* ---- `build_ffi/externs.rs` hooks ---- */
pub unsafe fn sift_r3_bs_needs_unique_sort_try(
    bs: *const sift_abi::HostF2Build,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::bl::bl_op_bool(crate::f2::storage::build::bl::BlOpBoolArgs {
            op: 1,
            k: 4,
            s: 2,
            i2: 0,
            p0: bs.cast_mut().cast(),
            p1: ptr::null_mut(),
            out_idx: 2,
            out,
            err,
        })
    }
}
pub unsafe fn sift_r3_bs_dsa_alloc_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([6, 0])
        .p(0, dsa)
        .with_u64s([bytes as u64]);
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.u64s[0];
    }
    st
}
pub unsafe fn sift_r3_bs_dsa_free_try(
    dsa: *mut PgDsaArea,
    dp: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([6, 3])
        .p(0, dsa)
        .with_u64s([dp]);
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bs_dsa_get_address(dsa: *mut PgDsaArea, dp: u64) -> *mut c_void {
    let mut r = SiftF2BlReq::default()
        .with_i32s([6, 4])
        .p(0, dsa)
        .with_u64s([dp]);
    let mut eb = SiftErrBuf::default();
    if unsafe { bl_op(1, &mut r, &mut eb) } == SiftStatus::Ok {
        r.p[1]
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_r3_bs_alloc_grow_try(
    cap: usize,
    need: usize,
    out: &mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 3])
        .with_u64s([cap as u64, need as u64]);
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.u64s[0] as usize;
    }
    st
}
pub unsafe fn sift_r3_bs_count_stream_part() {
    let mut r = SiftF2BlReq::default().with_i32s([2, 15]);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bs_fuse_can_begin_try(
    index: *mut HostRel,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::bl::bl_op_bool(crate::f2::storage::build::bl::BlOpBoolArgs {
            op: 1,
            k: 5,
            s: 0,
            i2: 0,
            p0: index.cast(),
            p1: ptr::null_mut(),
            out_idx: 2,
            out,
            err,
        })
    }
}
pub unsafe fn sift_r3_bs_fuse_begin_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    ranges: c_int,
    npart: c_int,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(5, 1, heap.cast(), index.cast());
    r.i32s[2] = ranges;
    r.i32s[3] = npart;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.p[2];
    }
    st
}
pub unsafe fn sift_r3_bs_fuse_part_try(
    fuse: *mut c_void,
    range: c_int,
    part_id: u64,
    desc: *const CPartDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(5, 2, fuse, desc.cast_mut().cast());
    r.i32s[2] = range;
    r.u64s[0] = part_id;
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bs_fuse_flush_try(fuse: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::f2::storage::build::bl::bl_op_call(1, 5, 3, 0, fuse, ptr::null_mut(), err) }
}
pub unsafe fn sift_r3_bs_fuse_decide_try(
    fuse: *mut c_void,
    sc: *const c_void,
    npart: c_int,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::bl::bl_op_bool(crate::f2::storage::build::bl::BlOpBoolArgs {
            op: 1,
            k: 5,
            s: 4,
            i2: npart,
            p0: fuse,
            p1: sc.cast_mut(),
            out_idx: 3,
            out: ok_out,
            err,
        })
    }
}
pub unsafe fn sift_r3_bs_fuse_attach_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(5, 5, heap.cast(), index.cast());
    r.i32s[2] = who;
    r.p[2] = at;
    r.p[3] = fs;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.p[4];
    }
    st
}
pub unsafe fn sift_r3_bs_fuse_finish_try(
    fuse: *mut c_void,
    mode: c_int,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([5, 6, mode]).p(0, fuse);
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.u32s[0];
    }
    st
}
pub unsafe fn sift_r3_bs_fuse_end_try(
    fuse: *mut c_void,
    unwind: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 7, i32::from(unwind)])
        .p(0, fuse);
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bs_manifest_commit_many_try(
    index: *mut HostRel,
    edits: *const CManifestEdit,
    nedits: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = commit_many_inner(index, edits.cast(), nedits).map(|_| ());
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_bs_shred_reset_keys_try(
    index: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([4, 4]).p(0, index);
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bs_preagg_begin_try(
    rel: *mut HostRel,
    plan: *const c_void,
    pa_cap: u32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = SiftF2BlReq::default().with_i32s([4, 6]).p(0, rel);
        let st = bl_op(1, &mut r, err);
        sift_pg_base::try_status!(st);
        let mut p = *plan.cast::<SiftPreaggPlan>();
        p.extrema_counts = r.i32s[2] != 0;
        *out = sift_preagg_v2_begin(&p, pa_cap, ptr::null_mut()).cast();
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftR3BsPreaggAddGranuleTryArgs<'a0> {
    pub pa: *mut c_void,
    pub g: u32,
    pub gcols: *const CColIn,
    pub cnt: c_int,
    pub dicts: *const *const c_void,
    pub enc_len: u64,
    pub ok_out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_bs_preagg_add_granule_try(
    SiftR3BsPreaggAddGranuleTryArgs {
        pa,
        g,
        gcols,
        cnt,
        dicts,
        enc_len,
        ok_out,
        err,
    }: SiftR3BsPreaggAddGranuleTryArgs<'_>,
) -> SiftStatus {
    let _ = err;
    unsafe {
        *ok_out =
            sift_preagg_v2_add_granule(pa.cast(), g, gcols.cast(), cnt, dicts.cast(), enc_len);
    }
    SiftStatus::Ok
}
pub unsafe fn sift_r3_bs_derived_begin_try(
    rel: *mut HostRel,
    nc: c_int,
    preagg_decl: *const c_void,
    view: *const c_void,
    int_card: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl::bl_req(4, 8, rel.cast(), preagg_decl.cast_mut());
    r.i32s[2] = nc;
    r.p[2] = view.cast_mut();
    r.p[3] = int_card.cast_mut();
    unsafe { crate::storage::build::bl::bl_op_res(1, &mut r) }?;
    *out = r.p[5];
    Ok(())
}
pub unsafe fn sift_r3_bs_derived_add_try(
    d: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    enc_len: u64,
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl::bl_req(4, 9, d, gcols.cast_mut().cast());
    r.i32s[2] = cnt;
    r.u32s[0] = g;
    r.u64s[0] = enc_len;
    r.p[2] = dicts.cast_mut().cast();
    unsafe { crate::storage::build::bl::bl_op_res(1, &mut r) }
}
pub unsafe fn sift_r3_bs_derived_finish_try(
    d: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(4, 10, d, ptr::null_mut());
    r.u32s[0] = ng;
    let st = unsafe { bl_op(1, &mut r, &mut *err) };
    if st == SiftStatus::Ok {
        unsafe { (*len_out, *out) = (r.u64s[0], r.p[1]) };
    }
    st
}
pub unsafe fn sift_r3_bs_fsm_alloc_bulk_extent_try(
    rel: *mut HostRel,
    want: u32,
    ext_out: *mut CExtent,
    run_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl::bl_req(4, 5, rel.cast(), ext_out.cast());
    r.u32s[0] = want;
    unsafe { crate::storage::build::bl::bl_op_res(1, &mut r) }?;
    unsafe { *run_out = r.p[2] };
    Ok(())
}
pub unsafe fn sift_r3_bs_bulk_run_end_try(run: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::f2::storage::build::bl::bl_op_call(1, 4, 14, 0, run, ptr::null_mut(), err) }
}
pub unsafe fn sift_r3_bs_bulk_begin_try(
    bw: *mut c_void,
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::build::bl::bl_op_call(1, 4, 11, 0, rel.cast(), bw, err) }
}
pub unsafe fn sift_r3_bs_bulk_extend_try(
    rel: *mut HostRel,
    ext: *const CExtent,
    n: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::bl::bl_op_call(
            1,
            4,
            12,
            n,
            rel.cast(),
            ext.cast_mut().cast(),
            err,
        )
    }
}
pub unsafe fn sift_r3_bs_bulk_end_try(bw: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::f2::storage::build::bl::bl_op_call(1, 4, 13, 0, bw, ptr::null_mut(), err) }
}
pub unsafe fn sift_r3_bs_bulk_abort(bw: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([2, 16]).p(0, bw);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bs_emit_page_io_try(
    run: *mut c_void,
    bw: *mut c_void,
    blk: u32,
    part_gen: u64,
    part_id: u32,
    payload: *const u8,
    used: u32,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 7])
        .ptrs((run, bw, payload.cast_mut()));
    r.u64s[0] = part_gen;
    r.u32s[0] = blk;
    r.u32s[1] = part_id;
    r.u32s[2] = used;
    unsafe { crate::storage::build::bl::bl_op_res(1, &mut r) }
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub unsafe fn sift_r3_p1_cdict_in(
    cx: *mut sift_abi::HostMemCtx,
    raw: *const c_void,
    len: usize,
    cb_out: &mut *mut c_void,
    cdict_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *cb_out = ptr::null_mut();
    *cdict_out = ptr::null_mut();
    let mut r = crate::f2::storage::build::bl::bl_req(6, 5, cx.cast(), raw.cast_mut());
    r.u64s[0] = len as u64;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        (*cb_out, *cdict_out) = (r.p[2], r.p[3]);
    }
    st
}
pub unsafe fn sift_r3_p1_cdict_disown(cb: *mut c_void, cdict: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([2, 13]).ptrs((cb, cdict));
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_stage_count_chunk() {
    let mut r = SiftF2BlReq::default().with_i32s([2, 14]);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_stage_buffile_tell(
    out: *mut sift_abi::HostBufFile,
    fileno: *mut c_int,
    offset: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = SiftF2StorReq::default()
            .with_i32s([11])
            .ptrs((out, ptr::null_mut::<c_void>()))
            .with_u64s([0]);
        let st = st_op(4, &mut r, err);
        if st == SiftStatus::Ok {
            *fileno = r.i32s[1];
            *offset = r.i64s[0];
        }
        st
    }
}
