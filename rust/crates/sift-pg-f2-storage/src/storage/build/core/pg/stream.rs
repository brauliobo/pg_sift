use crate::f2::manifest::mf::rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::bl::{BuildIndex, sift_bl_stage_stats_add};
use crate::f2::storage::build::core::{CBuildPtr, CManifestEdit};
use crate::f2::storage::l0::uniq::build::order_is_unique;
use crate::f2::storage::root::stor::PartitionTier;
use crate::host::{SiftPreaggPlan, sift_preagg_v2_add_granule, sift_preagg_v2_begin};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgDsaArea, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;

/* ---- `build_ffi/externs.rs` hooks ---- */
pub fn sift_r3_bs_needs_unique_sort_try(bs: &sift_abi::HostF2Build) -> Result<bool, SiftError> {
    let b = CBuildPtr(bs.as_ptr().cast());
    // SAFETY: a build has its index and the layout of it.
    let (index, f) = unsafe { (&*b.index().cast::<sift_abi::HostRel>(), &*b.f().cast()) };
    Ok(index.index().is_some_and(|shape| shape.unique) && !order_is_unique(index, f)?)
}
pub unsafe fn sift_r3_bs_dsa_alloc_try(dsa: *mut PgDsaArea, bytes: usize) -> Result<u64, SiftError> {
    let mut r = BuildIndex { value: bytes as u64, ..BuildIndex::new(6, 0, dsa) };
    unsafe { r.build_result()? };
    Ok(r.value)
}
pub unsafe fn sift_r3_bs_dsa_free_try(dsa: *mut PgDsaArea, dp: u64) -> Result<(), SiftError> {
    let mut r = BuildIndex { value: dp, ..BuildIndex::new(6, 3, dsa) };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_dsa_get_address(dsa: *mut PgDsaArea, dp: u64) -> *mut c_void {
    let mut r = BuildIndex { value: dp, ..BuildIndex::new(6, 4, dsa) };
    let mut eb = SiftErrBuf::zero();
    if unsafe { r.build(&mut eb) } == SiftStatus::Ok { r.index.cast() } else { ptr::null_mut() }
}
pub unsafe fn sift_r3_bs_alloc_grow_try(cap: usize, need: usize) -> Result<usize, SiftError> {
    let mut r = BuildIndex { kind: 4, mode: 3, value: cap as u64, size: need as u64, ..Default::default() };
    unsafe { r.build_result()? };
    Ok(r.value as usize)
}
pub unsafe fn sift_r3_bs_count_stream_part() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_stage_stats_add(9, 1, err) })
}
pub unsafe fn sift_r3_bs_fuse_can_begin_try(index: &HostRel) -> Result<bool, SiftError> {
    let mut r = BuildIndex::new(5, 0, index.as_ptr());
    unsafe { r.build_result()? };
    Ok(r.result_code != 0)
}
pub unsafe fn sift_r3_bs_fuse_begin_try(
    heap: &HostRel,
    index: &HostRel,
    ranges: c_int,
    npart: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex {
        index: index.as_ptr().cast(),
        result_code: ranges,
        count: npart,
        ..BuildIndex::new(5, 1, heap.as_ptr())
    };
    unsafe { r.build_result()? };
    Ok(r.info.cast())
}
pub unsafe fn sift_r3_bs_fuse_part_try(
    fuse: *mut c_void,
    range: c_int,
    part_id: u64,
    desc: *const CPartDesc,
) -> Result<(), SiftError> {
    let mut r = BuildIndex {
        index: crate::host::input_ptr(desc),
        result_code: range,
        value: part_id,
        ..BuildIndex::new(5, 2, fuse)
    };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_fuse_flush_try(fuse: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(5, 3, fuse).build_result() }
}
pub unsafe fn sift_r3_bs_fuse_decide_try(
    fuse: *mut c_void,
    sc: *const c_void,
    npart: c_int,
) -> Result<bool, SiftError> {
    let mut r = BuildIndex { result_code: npart, index: crate::host::input_ptr(sc), ..BuildIndex::new(5, 4, fuse) };
    unsafe { r.build_result()? };
    Ok(r.count != 0)
}
pub unsafe fn sift_r3_bs_fuse_attach_try(
    heap: &HostRel,
    index: &HostRel,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex {
        index: index.as_ptr().cast(),
        result_code: who,
        info: at.cast(),
        state: fs,
        ..BuildIndex::new(5, 5, heap.as_ptr())
    };
    unsafe { r.build_result()? };
    Ok(r.slot.cast())
}
pub unsafe fn sift_r3_bs_fuse_finish_try(fuse: *mut c_void, mode: c_int) -> Result<u32, SiftError> {
    let mut r = BuildIndex { result_code: mode, ..BuildIndex::new(5, 6, fuse) };
    unsafe { r.build_result()? };
    Ok(r.oid)
}
pub unsafe fn sift_r3_bs_fuse_end_try(fuse: *mut c_void, unwind: bool) -> Result<(), SiftError> {
    let mut r = BuildIndex { result_code: i32::from(unwind), ..BuildIndex::new(5, 7, fuse) };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_manifest_commit_many_try(
    index: &HostRel,
    edits: *const CManifestEdit,
    nedits: c_int,
) -> Result<(), SiftError> {
    commit_many_inner(index, edits.cast(), nedits).map(|_| ())
}
pub unsafe fn sift_r3_bs_shred_reset_keys_try(index: &HostRel) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 4, index.as_ptr()).build_result() }
}
pub unsafe fn sift_r3_bs_preagg_begin_try(
    rel: &HostRel,
    plan: *const SiftPreaggPlan,
    pa_cap: u32,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut r = BuildIndex::new(4, 6, rel.as_ptr());
        r.build_result()?;
        let mut p = *plan;
        p.extrema_counts = r.result_code != 0;
        Ok(sift_preagg_v2_begin(&p, pa_cap, ptr::null_mut()).cast())
    }
}
pub unsafe fn sift_r3_bs_preagg_add_granule_try(
    pa: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
    dicts: *const *const c_void,
    enc_len: u64,
) -> Result<bool, SiftError> {
    Ok(unsafe { sift_preagg_v2_add_granule(pa.cast(), g, gcols.cast(), cnt, dicts.cast(), enc_len) })
}
pub unsafe fn sift_r3_bs_derived_begin_try(
    rel: &HostRel,
    nc: c_int,
    preagg_decl: *const c_void,
    view: *const c_void,
    int_card: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: crate::host::input_ptr(preagg_decl),
        result_code: nc,
        info: crate::host::input_ptr(view),
        state: int_card.cast_mut(),
        ..BuildIndex::new(4, 8, rel.as_ptr())
    };
    unsafe { r.build_result() }?;
    *out = r.fetch;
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
    let mut r = BuildIndex {
        index: crate::host::input_ptr(gcols),
        result_code: cnt,
        oid: g,
        value: enc_len,
        info: crate::host::input_ptr(dicts),
        ..BuildIndex::new(4, 9, d)
    };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_derived_finish_try(
    d: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex::new(4, 10, d);
    r.oid = ng;
    let st = unsafe { r.build(err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*len_out, *out.cast()) = (r.value, r.index);
        }
    }
    st
}
pub unsafe fn sift_r3_bs_fsm_alloc_bulk_extent_try(
    rel: &HostRel,
    want: u32,
    ext_out: *mut CExtent,
    run_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: ext_out.cast(), oid: want, ..BuildIndex::new(4, 5, rel.as_ptr()) };
    unsafe { r.build_result() }?;
    unsafe { *run_out = r.info.cast() };
    Ok(())
}
pub unsafe fn sift_r3_bs_bulk_run_end_try(run: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 14, run).build_result() }
}
pub unsafe fn sift_r3_bs_bulk_begin_try(bw: *mut c_void, rel: &HostRel) -> Result<(), SiftError> {
    unsafe { BuildIndex { index: bw.cast(), ..BuildIndex::new(4, 11, rel.as_ptr()) }.build_result() }
}
pub unsafe fn sift_r3_bs_bulk_extend_try(rel: &HostRel, ext: *const CExtent, n: c_int) -> Result<(), SiftError> {
    unsafe {
        BuildIndex { result_code: n, index: crate::host::input_ptr(ext), ..BuildIndex::new(4, 12, rel.as_ptr()) }
            .build_result()
    }
}
pub unsafe fn sift_r3_bs_bulk_end_try(bw: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 13, bw).build_result() }
}
pub unsafe fn sift_r3_bs_bulk_abort(bw: *mut c_void) {
    unsafe {
        let ho = sift_pg_sys::pg::InterruptHoldoffCount;
        crate::f2::manifest::rt::bulk::sift_bulk_abort(bw.cast(), ho);
        sift_pg_sys::pg::InterruptHoldoffCount = ho;
    }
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
    let mut r = BuildIndex {
        index: bw.cast(),
        info: crate::host::input_ptr(payload),
        value: part_gen,
        oid: blk,
        block: part_id,
        part_id: used,
        ..BuildIndex::new(4, 7, run)
    };
    unsafe { r.build_result() }
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub unsafe fn sift_r3_p1_cdict_in(
    cx: *mut sift_abi::HostMemCtx,
    raw: *const u8,
    len: usize,
) -> Result<(*mut c_void, *mut sift_abi::handles::ZstdCDict), SiftError> {
    let mut r = BuildIndex { index: crate::host::input_ptr(raw), value: len as u64, ..BuildIndex::new(6, 5, cx) };
    unsafe { r.build_result()? };
    Ok((r.info.cast(), r.state.cast()))
}
pub unsafe fn sift_r3_p1_cdict_disown(cb: *mut c_void, cdict: *mut sift_abi::handles::ZstdCDict) {
    unsafe {
        if !cb.is_null() {
            (*cb.cast::<sift_pg_sys::pg::MemoryContextCallback>()).arg = ptr::null_mut();
        }
        if !cdict.is_null() {
            crate::host::sift_colz_zstd_free_cdict(cdict);
        }
    }
}
pub unsafe fn sift_r3_stage_count_chunk() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_stage_stats_add(8, 1, err) })
}
pub unsafe fn sift_r3_stage_buffile_tell(out: &sift_abi::HostBufFile) -> Result<(c_int, i64), SiftError> {
    let mut r = PartitionTier { partition: ptr::null_mut(), ..PartitionTier::new(11, 0, out.as_ptr()) };
    crate::guard::call_host(|err| unsafe { r.read(err) })?;
    Ok((r.mode, r.position))
}
