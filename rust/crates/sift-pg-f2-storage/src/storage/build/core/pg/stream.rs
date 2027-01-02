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
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

/* ---- `build_ffi/externs.rs` hooks ---- */
pub fn sift_r3_bs_count_stream_part() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_count_stream_part(err) })
}
pub fn sift_r3_bs_fuse_can_begin_try(index: &HostRel) -> Result<bool, SiftError> {
    let rel = index.as_ptr();
    Ok(guard(|| unsafe {
        let invalid = (*rel.cast::<pg::RelationData>()).rd_index.as_ref().is_some_and(|index| !index.indisvalid);
        !(invalid && !(crate::host::bindings().scope.sift_f2_scope_prebuildable)(rel))
            && (crate::host::bindings().scope.sift_f2_scoped)(rel)
            && !pg::IsBinaryUpgrade
    })?)
}
pub fn sift_r3_bs_fuse_begin_try(
    heap: &HostRel,
    index: &HostRel,
    ranges: c_int,
    npart: c_int,
) -> Result<*mut sift_abi::handles::SiftF2ScopeFuse, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    Ok(guard(|| unsafe { (crate::host::bindings().scope.sift_f2_scope_fuse_begin)(heap, index, ranges, npart) })?
        .cast())
}
pub fn sift_r3_bs_fuse_part_try(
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
pub fn sift_r3_bs_fuse_flush_try(fuse: &sift_abi::handles::SiftF2ScopeFuse) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { (crate::host::bindings().scope.sift_f2_scope_fuse_flush)(fuse.as_ptr().cast()) })?)
}
pub fn sift_r3_bs_fuse_decide_try(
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
pub fn sift_r3_bs_fuse_attach_try(
    heap: &HostRel,
    index: &HostRel,
    area: crate::storage::build::core::staging::SharedArea,
    chunk: u64,
    files: &core::cell::UnsafeCell<pg::SharedFileSet>,
    who: c_int,
) -> Result<*mut sift_abi::handles::SiftF2ScopeFuse, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    let at = { area.address(chunk)? };
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_attach)(heap, index, at, &raw mut (*files.get()).fs, who)
    })?
    .cast())
}
pub fn sift_r3_bs_fuse_finish_try(fuse: &sift_abi::handles::SiftF2ScopeFuse, mode: c_int) -> Result<u32, SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_finish)(fuse.as_ptr().cast(), mode as u8)
    })?)
}
pub fn sift_r3_bs_fuse_end_try(fuse: &sift_abi::handles::SiftF2ScopeFuse, unwind: bool) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        if unwind {
            (crate::host::bindings().scope.sift_f2_scope_fuse_abort)(fuse.as_ptr().cast());
        } else {
            (crate::host::bindings().scope.sift_f2_scope_fuse_end)(fuse.as_ptr().cast());
        }
    })?)
}
pub fn sift_r3_bs_manifest_commit_many_try(index: &HostRel, edits: &[CManifestEdit]) -> Result<(), SiftError> {
    commit_many_inner(index, unsafe { sift_pg_base::guard::opt_slice(edits.as_ptr().cast(), edits.len()) }).map(|_| ())
}
pub fn sift_r3_bs_shred_reset_keys_try(index: &HostRel) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { sift_bl_shred_reset_keys(index.as_ptr()) })?)
}
pub fn sift_r3_bs_preagg_begin_try(
    rel: &HostRel,
    plan: &SiftPreaggPlan,
    pa_cap: u32,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let extrema = guard(|| sift_col_meta_preagg_extrema(rel.as_ptr()))?;
        let mut p = *plan;
        p.extrema_counts = extrema;
        Ok((crate::host::bindings().preagg.sift_preagg_v2_begin)(&p, pa_cap, None).cast())
    }
}
pub fn sift_r3_bs_preagg_add_granule_try(
    pa: &mut crate::storage::preagg::v2_stage::CPreaggBuild,
    g: u32,
    gcols: &[CColIn],
    dicts: Option<&[*const c_void]>,
    enc_len: u64,
) -> Result<bool, SiftError> {
    Ok(unsafe {
        (crate::host::bindings().preagg.sift_preagg_v2_add_granule)(
            ptr::from_mut(pa).cast(),
            g,
            gcols.as_ptr().cast(),
            gcols.len() as c_int,
            dicts.map_or(ptr::null(), |d| d.as_ptr()).cast(),
            enc_len,
        )
    })
}
pub fn sift_r3_bs_derived_begin_try(
    rel: &HostRel,
    nc: c_int,
    preagg_decl: Option<&c_void>,
    view: &mut c_void,
    int_card: Option<&c_void>,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let decl = preagg_decl.map_or(ptr::null(), ptr::from_ref).cast();
    let ic = int_card.map_or(ptr::null(), ptr::from_ref).cast();
    let built = guard(|| unsafe {
        sift_derived_list_begin(rel.as_ptr(), nc, decl, ptr::from_mut(view).cast(), ic, ptr::null())
    })?;
    *out = built.cast();
    Ok(())
}
pub fn sift_r3_bs_derived_add_try(
    d: Option<&mut crate::f2::storage::lookup::build_read::SiftDerivedListBuild>,
    g: u32,
    gcols: &[CColIn],
    dicts: Option<&[*const c_void]>,
    enc_len: u64,
) -> Result<(), sift_host::SiftError> {
    let d_ptr = d.map_or(ptr::null_mut(), ptr::from_mut);
    guard(|| unsafe {
        sift_derived_list_add(
            d_ptr,
            g,
            gcols.as_ptr().cast(),
            gcols.len() as c_int,
            dicts.map_or(ptr::null(), |ds| ds.as_ptr()).cast(),
            enc_len,
            ptr::null(),
        )
    })?;
    Ok(())
}
pub fn sift_r3_bs_derived_finish_try(
    d: &mut crate::f2::storage::lookup::build_read::SiftDerivedListBuild,
    ng: u32,
) -> Result<(*const u8, u64), SiftError> {
    let mut len = 0u64;
    let data = guard(|| unsafe { sift_derived_list_finish(ptr::from_mut(d), ng, ptr::null(), &mut len) })?;
    Ok((data.cast(), len))
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub fn sift_r3_p1_cdict_in(
    cx: &sift_abi::HostMemCtx,
    raw: &[u8],
) -> Result<(*mut c_void, *mut sift_abi::handles::ZstdCDict), SiftError> {
    Ok(guard(|| unsafe {
        let size = size_of::<pg::MemoryContextCallback>();
        let callback = pg::MemoryContextAllocZero(cx.as_ptr().cast(), size).cast::<pg::MemoryContextCallback>();
        let cdict = crate::host::sift_colz_zstd_create_cdict(raw.as_ptr().cast(), raw.len());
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
