use crate::f2::manifest::mf::rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::bl::{BuildIndex, BuildMetadata};
use crate::f2::storage::build::core::CManifestEdit;
use crate::f2::storage::root::stor::PartitionTier;
use crate::host::{SiftPreaggPlan, sift_preagg_v2_add_granule, sift_preagg_v2_begin};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgDsaArea, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/* ---- `build_ffi/externs.rs` hooks ---- */
pub unsafe fn sift_r3_bs_needs_unique_sort_try(
    bs: *const sift_abi::HostF2Build,
) -> Result<bool, SiftError> {
    let mut r = BuildIndex::new(4, 2, bs.cast_mut().cast());
    unsafe { r.build_result()? };
    Ok(r.result_code != 0)
}
pub unsafe fn sift_r3_bs_dsa_alloc_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
) -> Result<u64, SiftError> {
    let mut r = BuildIndex {
        value: bytes as u64,
        ..BuildIndex::new(6, 0, dsa.cast())
    };
    unsafe { r.build_result()? };
    Ok(r.value)
}
pub unsafe fn sift_r3_bs_dsa_free_try(dsa: *mut PgDsaArea, dp: u64) -> Result<(), SiftError> {
    let mut r = BuildIndex {
        value: dp,
        ..BuildIndex::new(6, 3, dsa.cast())
    };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_dsa_get_address(dsa: *mut PgDsaArea, dp: u64) -> *mut c_void {
    let mut r = BuildIndex {
        value: dp,
        ..BuildIndex::new(6, 4, dsa.cast())
    };
    let mut eb = SiftErrBuf::zero();
    if unsafe { r.build(&mut eb) } == SiftStatus::Ok {
        r.index.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_r3_bs_alloc_grow_try(cap: usize, need: usize) -> Result<usize, SiftError> {
    let mut r =
        sift_pg_base::req!(BuildIndex; kind: 4, mode: 3, value: cap as u64, size: need as u64);
    unsafe { r.build_result()? };
    Ok(r.value as usize)
}
pub unsafe fn sift_r3_bs_count_stream_part() {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 2, mode: 15);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_bs_fuse_can_begin_try(index: *mut HostRel) -> Result<bool, SiftError> {
    let mut r = BuildIndex::new(5, 0, index.cast());
    unsafe { r.build_result()? };
    Ok(r.result_code != 0)
}
pub unsafe fn sift_r3_bs_fuse_begin_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    ranges: c_int,
    npart: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex {
        index: index.cast(),
        result_code: ranges,
        count: npart,
        ..BuildIndex::new(5, 1, heap.cast())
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
        index: desc.cast_mut().cast(),
        result_code: range,
        value: part_id,
        ..BuildIndex::new(5, 2, fuse.cast())
    };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_fuse_flush_try(fuse: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(5, 3, fuse.cast()).build_result() }
}
pub unsafe fn sift_r3_bs_fuse_decide_try(
    fuse: *mut c_void,
    sc: *const c_void,
    npart: c_int,
) -> Result<bool, SiftError> {
    let mut r = BuildIndex {
        result_code: npart,
        index: sc.cast_mut().cast(),
        ..BuildIndex::new(5, 4, fuse.cast())
    };
    unsafe { r.build_result()? };
    Ok(r.count != 0)
}
pub unsafe fn sift_r3_bs_fuse_attach_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex {
        index: index.cast(),
        result_code: who,
        info: at.cast(),
        state: fs,
        ..BuildIndex::new(5, 5, heap.cast())
    };
    unsafe { r.build_result()? };
    Ok(r.slot.cast())
}
pub unsafe fn sift_r3_bs_fuse_finish_try(fuse: *mut c_void, mode: c_int) -> Result<u32, SiftError> {
    let mut r = BuildIndex {
        result_code: mode,
        ..BuildIndex::new(5, 6, fuse.cast())
    };
    unsafe { r.build_result()? };
    Ok(r.oid)
}
pub unsafe fn sift_r3_bs_fuse_end_try(fuse: *mut c_void, unwind: bool) -> Result<(), SiftError> {
    let mut r = BuildIndex {
        result_code: i32::from(unwind),
        ..BuildIndex::new(5, 7, fuse.cast())
    };
    unsafe { r.build_result() }
}
pub unsafe fn sift_r3_bs_manifest_commit_many_try(
    index: *mut HostRel,
    edits: *const CManifestEdit,
    nedits: c_int,
) -> Result<(), SiftError> {
    commit_many_inner(index, edits.cast(), nedits).map(|_| ())
}
pub unsafe fn sift_r3_bs_shred_reset_keys_try(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 4, index.cast()).build_result() }
}
pub unsafe fn sift_r3_bs_preagg_begin_try(
    rel: *mut HostRel,
    plan: *const SiftPreaggPlan,
    pa_cap: u32,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut r = BuildIndex::new(4, 6, rel.cast());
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
    Ok(unsafe {
        sift_preagg_v2_add_granule(pa.cast(), g, gcols.cast(), cnt, dicts.cast(), enc_len)
    })
}
pub unsafe fn sift_r3_bs_derived_begin_try(
    rel: *mut HostRel,
    nc: c_int,
    preagg_decl: *const c_void,
    view: *const c_void,
    int_card: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: preagg_decl.cast_mut().cast(),
        result_code: nc,
        info: view.cast_mut().cast(),
        state: int_card.cast_mut(),
        ..BuildIndex::new(4, 8, rel.cast())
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
        index: gcols.cast_mut().cast(),
        result_code: cnt,
        oid: g,
        value: enc_len,
        info: dicts.cast_mut().cast(),
        ..BuildIndex::new(4, 9, d.cast())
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
    let mut r = BuildIndex::new(4, 10, d.cast());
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
    rel: *mut HostRel,
    want: u32,
    ext_out: *mut CExtent,
    run_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: ext_out.cast(),
        oid: want,
        ..BuildIndex::new(4, 5, rel.cast())
    };
    unsafe { r.build_result() }?;
    unsafe { *run_out = r.info.cast() };
    Ok(())
}
pub unsafe fn sift_r3_bs_bulk_run_end_try(run: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 14, run.cast()).build_result() }
}
pub unsafe fn sift_r3_bs_bulk_begin_try(
    bw: *mut c_void,
    rel: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        BuildIndex {
            index: bw.cast(),
            ..BuildIndex::new(4, 11, rel.cast())
        }
        .build_result()
    }
}
pub unsafe fn sift_r3_bs_bulk_extend_try(
    rel: *mut HostRel,
    ext: *const CExtent,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        BuildIndex {
            result_code: n,
            index: ext.cast_mut().cast(),
            ..BuildIndex::new(4, 12, rel.cast())
        }
        .build_result()
    }
}
pub unsafe fn sift_r3_bs_bulk_end_try(bw: *mut c_void) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(4, 13, bw.cast()).build_result() }
}
pub unsafe fn sift_r3_bs_bulk_abort(bw: *mut c_void) {
    let mut r = BuildMetadata::new(2, 16, bw.cast());
    unsafe { r.inspect() };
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
        info: payload.cast_mut().cast(),
        value: part_gen,
        oid: blk,
        block: part_id,
        part_id: used,
        ..BuildIndex::new(4, 7, run.cast())
    };
    unsafe { r.build_result() }
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub unsafe fn sift_r3_p1_cdict_in(
    cx: *mut sift_abi::HostMemCtx,
    raw: *const u8,
    len: usize,
) -> Result<(*mut c_void, *mut sift_abi::handles::ZstdCDict), SiftError> {
    let mut r = BuildIndex {
        index: raw.cast_mut().cast(),
        value: len as u64,
        ..BuildIndex::new(6, 5, cx.cast())
    };
    unsafe { r.build_result()? };
    Ok((r.info.cast(), r.state.cast()))
}
pub unsafe fn sift_r3_p1_cdict_disown(cb: *mut c_void, cdict: *mut sift_abi::handles::ZstdCDict) {
    let mut r = BuildMetadata {
        info: cdict.cast(),
        ..BuildMetadata::new(2, 13, cb.cast())
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stage_count_chunk() {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 2, mode: 14);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stage_buffile_tell(
    out: *mut sift_abi::HostBufFile,
) -> Result<(c_int, i64), SiftError> {
    let mut r = PartitionTier {
        partition: ptr::null_mut(),
        ..PartitionTier::new(11, 0, out.cast())
    };
    crate::guard::call_host(|err| unsafe { r.read(err) })?;
    Ok((r.mode, r.position))
}
