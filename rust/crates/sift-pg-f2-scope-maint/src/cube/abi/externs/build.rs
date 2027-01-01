#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::{palloc, pg_bytes};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_mpost_close_files(a: *mut SiftMpostAccC) {
    unsafe { super::cube_bld::close_sort_files((&raw mut (*a).recs).cast()) };
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_mpost_write_v2() -> bool => sift_format_version >= core::ffi::c_int::from(sift_abi::format::SIFT_F2_FMT_2_4);
}
#[inline]
pub unsafe fn sift_f2a_scpool_meta(
    p: *const SiftScopePoolC,
    limit_out: &mut u64,
    shared_out: &mut *mut SiftScopePoolBudgetC,
) {
    unsafe {
        let pr = &*p;
        *limit_out = pr.limit;
        *shared_out = pr.shared;
    }
}
#[inline]
pub unsafe fn sift_f2a_scpool_set_len(p: *mut SiftScopePoolC, len: u64) {
    unsafe {
        (&mut *p).len = len;
    }
}
/// The part map of `src` and the partitions that own the parts, or null when it does not know them, as palloc'd arrays.
pub(super) unsafe fn collect_parts(
    src: &SiftScopePartSourceC,
) -> Result<(*mut SiftScopePartMapEntryC, *mut u64), sift_host::SiftError> {
    let source = unsafe { src.writer() }?;
    let room = |size: usize| unsafe { pg_bytes(src.nparts.max(1) as usize * size + 1) };
    let mut parts = room(size_of::<SiftScopePartMapEntryC>())?;
    source.write_parts(&mut parts)?;
    if !src.has_owners {
        return Ok((parts.into_raw().data.cast(), ptr::null_mut()));
    }
    let mut owners = room(size_of::<u64>())?;
    source.write_owners(&mut owners)?;
    Ok((parts.into_raw().data.cast(), owners.into_raw().data.cast()))
}
pub unsafe fn sift_f2a_mpost_collect_source_parts(
    src_v: *const SiftScopePartSourceC,
    parts_out: *mut *mut SiftScopePartMapEntryC,
    owners_out: *mut *mut u64,
    nparts_out: *mut u32,
    has_src_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *parts_out = ptr::null_mut();
        *owners_out = ptr::null_mut();
        *nparts_out = 0;
        if src_v.is_null() {
            *has_src_out = false;
            return Ok(());
        }
        let src = &*src_v;
        *has_src_out = src.nparts > 0;
        if src.nparts == 0 {
            return Ok(());
        }
        (*parts_out, *owners_out) = collect_parts(src)?;
        *nparts_out = src.nparts;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_stat_add(postings: u64, slices: u64) {
    {
        #[cfg(feature = "testing")]
        unsafe {
            sift_preagg_refresh_stats[10] += postings as i64;
            sift_preagg_refresh_stats[11] += slices as i64;
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = (postings, slices);
        }
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_call_hit_cb(
    cb: *const c_void,
    cb_arg: *mut c_void,
    member: i64,
    gidx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, i64, u32) = crate::cast_fn_ptr(cb);
        sift_pg_base::pg::pg_try_call(|| f(cb_arg, member, gidx))
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_map_gidx(msrc: *const SiftScopeMergeSrcC, gidx: u32) -> u32 {
    unsafe {
        let m = &*msrc;
        sift_f2a_src_map_gidx(m.part_gidx_map.cast(), m.npart_gidx_map, m.gidx_shift, gidx)
    }
}
pub unsafe fn sift_f2a_merge_job_mpost_info(
    job_v: *const SiftScopeMergeJobC,
    nsrc: *mut u32,
    srcs_out: *mut *const *const c_void,
    metas_out: *mut *const *const SiftScopeMetaC,
    part_source: *mut *const c_void,
    has_part_source: *mut bool,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let job = &*job_v;
        let sp = &*job.spec;
        *nsrc = job.nsrc;
        *srcs_out = ptr::null();
        *metas_out = ptr::null();
        *part_source = sp.source.cast();
        *has_part_source = !sp.source.is_null() && (&*sp.source).nparts > 0;
        *parts = job.parts;
        *part_ids = job.part_ids;
        *nparts = job.nparts;
        if job.nsrc == 0 {
            return Ok(());
        }
        let n = job.nsrc as usize;
        let sarr = palloc(n * core::mem::size_of::<*const c_void>(), false).cast::<*const c_void>();
        let marr = palloc(n * core::mem::size_of::<*const SiftScopeMetaC>(), false).cast::<*const SiftScopeMetaC>();
        if sarr.is_null() || marr.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
        }
        let sarr_s = sift_pg_base::guard::opt_slice_mut(sarr, n);
        let marr_s = sift_pg_base::guard::opt_slice_mut(marr, n);
        for i in 0..n {
            sarr_s[i] = job.src.add(i).cast();
            marr_s[i] = sift_pg_base::guard::opt_slice(job.src, job.nsrc as usize)[i].meta;
        }
        *srcs_out = sarr.cast_const();
        *metas_out = marr.cast_const();
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_refresh_job_mpost_info(
    job_v: *const RustRefreshJob,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: &mut u32,
) {
    unsafe {
        let j = &*job_v;
        *parts = j.parts.cast_const();
        *part_ids = j.part_ids.cast_const();
        *nparts = j.nparts;
    }
}
#[inline]
pub unsafe fn sift_f2a_pair_iter_next(
    it: *mut SiftPairIterC,
    out: *mut SiftPairRunC,
    has_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let it = &*it;
        let f: unsafe extern "C" fn(*mut u8, *mut SiftPairRunC) -> bool = crate::cast_fn_ptr(it.next);
        *has_out = sift_pg_base::pg::pg_try_call(|| f(it.arg.cast(), out))?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_pair_iter_close(it: *mut SiftPairIterC) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !it.is_null() {
            let it = &*it;
            let f: unsafe extern "C" fn(*mut u8) = crate::cast_fn_ptr(it.close);
            sift_pg_base::pg::pg_try_call(|| f(it.arg.cast()))?;
        }
        Ok(())
    }
}
sift_pg_base::pg_plain_fns! {}
#[inline]
pub unsafe fn sift_f2a_pck2_probe_write(
    pm: *const SiftScopePairMapC,
    out: &mut dyn ScopeOut,
    handled_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = (&*pm).probe.cast::<SiftScopePairProbeC>();
        if !pr.is_null()
            && let Some(f) = (&*pr).write_pck2
        {
            *handled_out = true;
            f((*pr).arg, out)?;
        } else {
            *handled_out = false;
        }
        Ok(())
    }
}
#[inline]
pub fn sift_f2a_em_test_note_slot_cache_hit() {
    {
        #[cfg(feature = "testing")]
        unsafe {
            (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr()).em_slot_cache_hits += 1;
        }
    }
}
#[inline]
pub fn sift_f2a_em_default_pool_limit() -> u64 {
    unsafe {
        let mut a_value0: u64 = Default::default();
        cube_reads::sift_pg_cube_read_scope_inline_pool_cap(&raw mut a_value0);
        a_value0
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_scope_meta_fit(m: *const SiftScopeMetaC, out: *mut SiftScopeCubeAccC) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_scope_meta_fit(m.cast(), out.cast(), err) });
}
#[inline]
pub fn sift_f2a_em_budget_limit(budget: usize) -> usize {
    unsafe {
        let mut a_value0: u64 = budget as u64;
        cube_reads::sift_pg_cube_read_limit_or(&raw mut a_value0);
        a_value0 as usize
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_em_gate() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_sift_f2_gate(err) });
}
#[inline]
pub unsafe fn sift_f2a_em_spill_debug_log(f: *mut sift_abi::HostBufFile, n: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut fileno = 0;
        let mut offset = 0i64;
        BufFileTell(f, &mut fileno, &mut offset);
        let msg = format!("sift entity-month spill: {n} records, {fileno} segments, {offset} bytes\0");
        cube_reads::sift_pg_cube_read_debug(msg.as_ptr().cast());
    }
    #[cfg(not(feature = "testing"))]
    let _ = (f, n);
}
#[inline]
pub fn sift_f2a_em_test_note_sparse_drop() {
    {
        #[cfg(feature = "testing")]
        unsafe {
            (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr()).em_sparse_drops += 1;
        }
    }
}
