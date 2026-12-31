use crate::f2::manifest::mf::rt_write::commit_many_inner;
use crate::f2::manifest::rt::bulk;
use crate::f2::manifest::rt::io_meta::sift_page_init_part;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::bl::sift_bl_stage_stats_add;
use crate::f2::storage::build::bl::{page_mut, sift_bl_shred_reset_keys};
use crate::f2::storage::build::core::SIFT_PT_DATA;
use crate::f2::storage::build::core::{CBuildPtr, CManifestEdit};
use crate::f2::storage::l0::uniq::build::order_is_unique;
use crate::f2::storage::lookup::build_read::finish::{sift_derived_list_add, sift_derived_list_finish};
use crate::f2::storage::lookup::build_read::sift_derived_list_begin;
use crate::f2::storage::root::rel::meta::sift_col_meta_preagg_extrema;
use crate::f2::storage::root::stor::PartitionTier;
use crate::host::{SiftPreaggPlan, sift_preagg_v2_add_granule, sift_preagg_v2_begin};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, PgDsaArea, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, page_set_used};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

/* ---- `build_ffi/externs.rs` hooks ---- */
pub fn sift_r3_bs_needs_unique_sort_try(bs: &sift_abi::HostF2Build) -> Result<bool, SiftError> {
    let b = CBuildPtr(bs.as_ptr().cast());
    // SAFETY: a build has its index and the layout of it.
    let (index, f) = unsafe { (&*b.index().cast::<sift_abi::HostRel>(), &*b.f().cast()) };
    Ok(index.index().is_some_and(|shape| shape.unique) && !order_is_unique(index, f)?)
}
pub unsafe fn sift_r3_bs_dsa_alloc_try(dsa: *mut PgDsaArea, bytes: usize) -> Result<u64, SiftError> {
    Ok(guard(|| unsafe { pg::dsa_allocate_extended(dsa.cast(), bytes, 0) })?)
}
pub unsafe fn sift_r3_bs_dsa_free_try(dsa: *mut PgDsaArea, dp: u64) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { pg::dsa_free(dsa.cast(), dp) })?)
}
pub unsafe fn sift_r3_bs_dsa_get_address(dsa: *mut PgDsaArea, dp: u64) -> *mut c_void {
    guard(|| unsafe { pg::dsa_get_address(dsa.cast(), dp) }).unwrap_or(ptr::null_mut()).cast()
}
pub unsafe fn sift_r3_bs_alloc_grow_try(cap: usize, need: usize) -> Result<usize, SiftError> {
    let max = sift_pg_sys::pg::MaxAllocSize as usize;
    if need > max {
        return Err(SiftError::limit(
            format!("staged build output needs {} kB, more than one allocation holds ({} kB)", need / 1024, max / 1024),
            "Use shorter or fewer key and value columns.",
        ));
    }
    Ok(need.max(if cap > max / 2 { max } else { cap * 2 }).min(max))
}
pub unsafe fn sift_r3_bs_count_stream_part() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_stage_stats_add(9, 1, err) })
}
pub unsafe fn sift_r3_bs_fuse_can_begin_try(index: &HostRel) -> Result<bool, SiftError> {
    let rel = index.as_ptr();
    Ok(guard(|| unsafe {
        let invalid = (*rel.cast::<pg::RelationData>()).rd_index.as_ref().is_some_and(|index| !index.indisvalid);
        !(invalid && !crate::host::sift_f2_scope_prebuildable(rel))
            && crate::host::sift_f2_scoped(rel)
            && !pg::IsBinaryUpgrade
    })?)
}
pub unsafe fn sift_r3_bs_fuse_begin_try(
    heap: &HostRel,
    index: &HostRel,
    ranges: c_int,
    npart: c_int,
) -> Result<*mut c_void, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_begin(heap, index, ranges, npart) })?.cast())
}
pub unsafe fn sift_r3_bs_fuse_part_try(
    fuse: *mut c_void,
    range: c_int,
    part_id: u64,
    desc: *const CPartDesc,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_part(fuse.cast(), range, part_id, desc.cast()) })?)
}
pub unsafe fn sift_r3_bs_fuse_flush_try(fuse: *mut c_void) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_flush(fuse.cast()) })?)
}
pub unsafe fn sift_r3_bs_fuse_decide_try(
    fuse: *mut c_void,
    sc: *const c_void,
    npart: c_int,
) -> Result<bool, SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_decide(fuse.cast(), sc.cast(), npart) })?)
}
pub unsafe fn sift_r3_bs_fuse_attach_try(
    heap: &HostRel,
    index: &HostRel,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
) -> Result<*mut c_void, SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_attach(heap, index, at, fs.cast(), who) })?.cast())
}
pub unsafe fn sift_r3_bs_fuse_finish_try(fuse: *mut c_void, mode: c_int) -> Result<u32, SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_finish(fuse.cast(), mode as u8) })?)
}
pub unsafe fn sift_r3_bs_fuse_end_try(fuse: *mut c_void, unwind: bool) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        if unwind {
            crate::host::sift_f2_scope_fuse_abort(fuse.cast());
        } else {
            crate::host::sift_f2_scope_fuse_end(fuse.cast());
        }
    })?)
}
pub unsafe fn sift_r3_bs_manifest_commit_many_try(
    index: &HostRel,
    edits: *const CManifestEdit,
    nedits: c_int,
) -> Result<(), SiftError> {
    commit_many_inner(index, edits.cast(), nedits).map(|_| ())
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
pub unsafe fn sift_r3_bs_fsm_alloc_bulk_extent_try(
    rel: &HostRel,
    want: u32,
    ext_out: *mut CExtent,
    run_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let rel = rel.as_ptr();
    Ok(guard(|| unsafe { bulk::sift_fsm_alloc_bulk_extent(rel, want, ext_out.cast(), run_out.cast()) })?)
}
pub unsafe fn sift_r3_bs_bulk_run_end_try(run: *mut c_void) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { bulk::sift_bulk_run_end(run.cast()) })?)
}
pub unsafe fn sift_r3_bs_bulk_begin_try(bw: *mut c_void, rel: &HostRel) -> Result<(), SiftError> {
    let rel = rel.as_ptr();
    Ok(guard(|| unsafe { bulk::sift_bulk_begin(bw.cast(), rel) })?)
}
pub unsafe fn sift_r3_bs_bulk_extend_try(rel: &HostRel, ext: *const CExtent, n: c_int) -> Result<(), SiftError> {
    let rel = rel.as_ptr();
    Ok(guard(|| unsafe { bulk::sift_bulk_extend(rel, ext.cast(), n) })?)
}
pub unsafe fn sift_r3_bs_bulk_end_try(bw: *mut c_void) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { bulk::sift_bulk_end(bw.cast()) })?)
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
    Ok(guard(|| unsafe {
        let buffer =
            if run.is_null() { bulk::sift_bulk_page(bw.cast(), blk) } else { bulk::sift_bulk_run_page(run.cast()) };
        sift_page_init_part(buffer, SIFT_PT_DATA.into(), part_gen, part_id);
        let page = page_mut(buffer.cast());
        let data = &mut page[SIFT_PAGE_DATA_OFFSET..][..SIFT_PAGE_PAYLOAD];
        let (head, tail) = data.split_at_mut((used as usize).min(data.len()));
        head.copy_from_slice(sift_pg_base::guard::opt_slice(payload, head.len()));
        tail.fill(0);
        page_set_used(page, used as usize);
        if !run.is_null() {
            bulk::sift_bulk_run_write(run.cast(), blk, buffer);
        }
    })?)
}
/* ---- `p1_codecs_ffi` & `stage_slice_ffi` hooks ---- */
pub unsafe fn sift_r3_p1_cdict_in(
    cx: *mut sift_abi::HostMemCtx,
    raw: *const u8,
    len: usize,
) -> Result<(*mut c_void, *mut sift_abi::handles::ZstdCDict), SiftError> {
    Ok(guard(|| unsafe {
        let size = size_of::<pg::MemoryContextCallback>();
        let callback = pg::MemoryContextAllocZero(cx.cast(), size).cast::<pg::MemoryContextCallback>();
        let cdict = crate::host::sift_colz_zstd_create_cdict(raw.cast(), len);
        if cdict.is_null() {
            return (ptr::null_mut(), cdict.cast());
        }
        callback.write(pg::MemoryContextCallback { func: Some(free_cdict), arg: cdict.cast(), next: ptr::null_mut() });
        pg::MemoryContextRegisterResetCallback(cx.cast(), callback);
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
pub unsafe fn sift_r3_stage_count_chunk() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_stage_stats_add(8, 1, err) })
}
pub unsafe fn sift_r3_stage_buffile_tell(out: &sift_abi::HostBufFile) -> Result<(c_int, i64), SiftError> {
    let mut r = PartitionTier { partition: ptr::null_mut(), ..PartitionTier::new(11, 0, out.as_ptr()) };
    crate::guard::call_host(|err| unsafe { r.read(err) })?;
    Ok((r.mode, r.position))
}
