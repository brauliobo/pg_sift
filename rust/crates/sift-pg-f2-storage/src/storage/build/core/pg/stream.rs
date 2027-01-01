use crate::f2::manifest::mf::rt_write::commit_many_inner;
use crate::f2::storage::abi::base::{CColIn, CPartDesc};
use crate::f2::storage::build::bl::sift_bl_count_stream_part;
use crate::f2::storage::build::bl::sift_bl_shred_reset_keys;
use crate::f2::storage::build::core::CManifestEdit;
use crate::f2::storage::lookup::build_read::finish::{sift_derived_list_add, sift_derived_list_finish};
use crate::f2::storage::lookup::build_read::sift_derived_list_begin;
use crate::f2::storage::root::rel::meta::sift_col_meta_preagg_extrema;
use crate::host::SiftPreaggPlan;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

/* ---- `build_ffi/externs.rs` hooks ---- */
pub unsafe fn sift_r3_bs_count_stream_part() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_count_stream_part(err) })
}
pub unsafe fn sift_r3_bs_fuse_can_begin_try(index: &HostRel) -> Result<bool, SiftError> {
    let rel = index.as_ptr();
    Ok(guard(|| unsafe {
        let invalid = (*rel.cast::<pg::RelationData>()).rd_index.as_ref().is_some_and(|index| !index.indisvalid);
        !(invalid && !(crate::host::bindings().scope.sift_f2_scope_prebuildable)(rel))
            && (crate::host::bindings().scope.sift_f2_scoped)(rel)
            && !pg::IsBinaryUpgrade
    })?)
}
pub unsafe fn sift_r3_bs_fuse_begin_try(
    heap: &HostRel,
    index: &HostRel,
    ranges: c_int,
    npart: c_int,
) -> Result<*mut sift_abi::handles::SiftF2ScopeFuse, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    Ok(guard(|| unsafe { (crate::host::bindings().scope.sift_f2_scope_fuse_begin)(heap, index, ranges, npart) })?
        .cast())
}
pub unsafe fn sift_r3_bs_fuse_part_try(
    fuse: &sift_abi::handles::SiftF2ScopeFuse,
    range: c_int,
    part_id: u64,
    desc: &CPartDesc,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_part)(
            fuse.as_ptr().cast(),
            range,
            part_id,
            ptr::from_ref(desc).cast(),
        )
    })?)
}
pub unsafe fn sift_r3_bs_fuse_flush_try(fuse: &sift_abi::handles::SiftF2ScopeFuse) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { (crate::host::bindings().scope.sift_f2_scope_fuse_flush)(fuse.as_ptr().cast()) })?)
}
pub unsafe fn sift_r3_bs_fuse_decide_try(
    fuse: &sift_abi::handles::SiftF2ScopeFuse,
    sc: Option<&crate::storage::codec::p1::CBuildSharedCodecs>,
    npart: c_int,
) -> Result<bool, SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_decide)(
            fuse.as_ptr().cast(),
            sc.map_or(ptr::null(), ptr::from_ref),
            npart,
        )
    })?)
}
pub unsafe fn sift_r3_bs_fuse_attach_try(
    heap: &HostRel,
    index: &HostRel,
    area: crate::storage::build::core::staging::SharedArea,
    chunk: u64,
    files: &core::cell::UnsafeCell<pg::SharedFileSet>,
    who: c_int,
) -> Result<*mut sift_abi::handles::SiftF2ScopeFuse, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    let at = unsafe { area.address(chunk)? };
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_attach)(heap, index, at, &raw mut (*files.get()).fs, who)
    })?
    .cast())
}
pub unsafe fn sift_r3_bs_fuse_finish_try(
    fuse: &sift_abi::handles::SiftF2ScopeFuse,
    mode: c_int,
) -> Result<u32, SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_finish)(fuse.as_ptr().cast(), mode as u8)
    })?)
}
pub unsafe fn sift_r3_bs_fuse_end_try(
    fuse: &sift_abi::handles::SiftF2ScopeFuse,
    unwind: bool,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        if unwind {
            (crate::host::bindings().scope.sift_f2_scope_fuse_abort)(fuse.as_ptr().cast());
        } else {
            (crate::host::bindings().scope.sift_f2_scope_fuse_end)(fuse.as_ptr().cast());
        }
    })?)
}
pub unsafe fn sift_r3_bs_manifest_commit_many_try(
    index: &HostRel,
    edits: *const CManifestEdit,
    nedits: c_int,
) -> Result<(), SiftError> {
    commit_many_inner(index, unsafe { sift_pg_base::guard::opt_slice(edits.cast(), nedits.max(0) as usize) })
        .map(|_| ())
}
pub unsafe fn sift_r3_bs_shred_reset_keys_try(index: &HostRel) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { sift_bl_shred_reset_keys(index.as_ptr()) })?)
}
pub unsafe fn sift_r3_bs_preagg_begin_try(
    rel: &HostRel,
    plan: *const SiftPreaggPlan,
    pa_cap: u32,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let extrema = guard(|| sift_col_meta_preagg_extrema(rel.as_ptr()))?;
        let mut p = *plan;
        p.extrema_counts = extrema;
        Ok((crate::host::bindings().preagg.sift_preagg_v2_begin)(&p, pa_cap, ptr::null_mut()).cast())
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
        (crate::host::bindings().preagg.sift_preagg_v2_add_granule)(
            pa.cast(),
            g,
            gcols.cast(),
            cnt,
            dicts.cast(),
            enc_len,
        )
    })
}
pub unsafe fn sift_r3_bs_derived_begin_try(
    rel: &HostRel,
    nc: c_int,
    preagg_decl: *const c_void,
    view: *const c_void,
    int_card: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let (rel, decl, view) = (rel.as_ptr(), preagg_decl.cast(), view.cast_mut().cast());
    let built = guard(|| unsafe { sift_derived_list_begin(rel, nc, decl, view, int_card.cast(), ptr::null()) })?;
    *out = built.cast();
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
    guard(|| unsafe { sift_derived_list_add(d.cast(), g, gcols.cast(), cnt, dicts.cast(), enc_len, ptr::null()) })?;
    Ok(())
}
pub unsafe fn sift_r3_bs_derived_finish_try(
    d: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            *out = guard(|| sift_derived_list_finish(d.cast(), ng, ptr::null(), len_out))?;
            Ok(())
        })
    }
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub unsafe fn sift_r3_p1_cdict_in(
    cx: &sift_abi::HostMemCtx,
    raw: *const u8,
    len: usize,
) -> Result<(*mut c_void, *mut sift_abi::handles::ZstdCDict), SiftError> {
    Ok(guard(|| unsafe {
        let size = size_of::<pg::MemoryContextCallback>();
        let callback = pg::MemoryContextAllocZero(cx.as_ptr().cast(), size).cast::<pg::MemoryContextCallback>();
        let cdict = crate::host::sift_colz_zstd_create_cdict(raw.cast(), len);
        if cdict.is_null() {
            return (ptr::null_mut(), cdict.cast());
        }
        callback.write(pg::MemoryContextCallback { func: Some(free_cdict), arg: cdict.cast(), next: ptr::null_mut() });
        pg::MemoryContextRegisterResetCallback(cx.as_ptr().cast(), callback);
        (callback.cast(), cdict.cast())
    })?)
}
unsafe extern "C-unwind" fn free_cdict(cdict: *mut c_void) {
    if !cdict.is_null() {
        // SAFETY: the callback holds the dictionary that it was registered with.
        unsafe { crate::host::sift_colz_zstd_free_cdict(cdict.cast()) };
    }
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
