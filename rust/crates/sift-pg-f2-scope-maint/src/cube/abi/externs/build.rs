#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::{palloc, stringinfo_new};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_mpost_close_files(a: *mut SiftMpostAccC, close_file: *const c_void) {
    unsafe {
        let recs = &mut *a.byte_add(8).cast::<SiftScopeSortC>();
        let unwind = close_file == f2a_cb_ptr(3);
        for i in 0..2 {
            let fp = &raw mut recs.pool[i].spill.file;
            if unwind {
                sift_f2a_buffile_close_unwind_slot(fp);
            } else {
                sift_f2a_buffile_close_slot(fp);
            }
        }
    }
}
#[inline]
pub(super) unsafe fn gran_src_in_ctx<T>(
    caller: *mut HostMemCtx,
    f: impl FnOnce() -> T,
) -> Result<T, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let old = if !caller.is_null() {
                sift_f2a_mcxt_switch(caller)
            } else {
                ptr::null_mut()
            };
            let r = f();
            if !old.is_null() {
                sift_f2a_mcxt_switch(old);
            }
            r
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_runs_opt(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftEntHomeC,
    caller: *mut HostMemCtx,
    has_cb: *mut bool,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = !src.is_null() && !(*src).runs.is_null();
        *has_cb = ok;
        *n_out = 0;
        if !ok {
            return Ok(());
        }
        let f: unsafe extern "C" fn(*mut c_void, u32, *mut SiftEntHomeC) -> u32 =
            crate::cast_fn_ptr((*src).runs);
        *n_out = gran_src_in_ctx(caller, || f((*src).arg, gidx, out))?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_write_v2() -> bool {
    unsafe { sift_format_version >= core::ffi::c_int::from(sift_abi::format::SIFT_F2_FMT_2_4) }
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
    unsafe { (*p).len = len };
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
        let mut pbuf = stringinfo_new(256);
        let mut pw = crate::f2::cube::empty_write();
        pw.append = f2a_cb_ptr(2);
        pw.arg = (&raw mut pbuf).cast();
        let wf: unsafe extern "C" fn(*mut c_void, *mut SiftScopeWriteC) =
            crate::cast_fn_ptr(src.write);
        sift_pg_base::pg::pg_try_call(|| wf(src.arg, &raw mut pw))?;
        let mut obuf_data: *mut c_char = ptr::null_mut();
        if !src.write_owners.is_null() {
            let mut obuf = stringinfo_new(256);
            let mut ow = crate::f2::cube::empty_write();
            ow.append = f2a_cb_ptr(2);
            ow.arg = (&raw mut obuf).cast();
            let of: unsafe extern "C" fn(*mut c_void, *mut SiftScopeWriteC) =
                crate::cast_fn_ptr(src.write_owners);
            sift_pg_base::pg::pg_try_call(|| of(src.arg, &raw mut ow))?;
            obuf_data = obuf.data;
        }
        *parts_out = pbuf.data.cast();
        *owners_out = obuf_data.cast();
        *nparts_out = src.nparts;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_rdep_validate(raw: *const c_char, len: u64) -> bool {
    unsafe { crate::host::sift_rdep_validate(raw.cast(), len).is_null() }
}
#[inline]
pub unsafe fn sift_f2a_mpost_rdep_lookup(
    raw: *const c_char,
    len: u64,
    member: i64,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _ = crate::host::sift_rdep_lookup_i64(
            raw.cast(),
            len,
            sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
            0,
            member,
            Some(crate::f2::cube::mpost_read::lookup::sift_f2a_mpost_rdep_part_cb),
            ctx,
        );
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_mpost_stat_add(postings: u64, slices: u64) {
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
        *has_part_source = !sp.source.is_null() && (*sp.source).nparts > 0;
        *parts = job.parts;
        *part_ids = job.part_ids;
        *nparts = job.nparts;
        if job.nsrc == 0 {
            return Ok(());
        }
        let n = job.nsrc as usize;
        let sarr = palloc(n * core::mem::size_of::<*const c_void>(), false).cast::<*const c_void>();
        let marr = palloc(n * core::mem::size_of::<*const SiftScopeMetaC>(), false)
            .cast::<*const SiftScopeMetaC>();
        if sarr.is_null() || marr.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
        }
        for i in 0..n {
            *sarr.add(i) = job.src.add(i).cast();
            *marr.add(i) = (*job.src.add(i)).meta;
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
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_pair_iter_next(it.cast(), out.cast(), &raw mut a_flag0, err)
        };
        if st == SiftStatus::Ok {
            unsafe { *has_out = a_flag0 };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_pair_iter_close(it: *mut SiftPairIterC) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_pair_iter_close(it.cast(), err)
    })
}
#[inline]
pub unsafe fn sift_f2a_pair_diff_cb(
    cb: *const c_void,
    cb_arg: *mut c_void,
    member: i64,
    key: i64,
    old_mult: u64,
    new_mult: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_sift_pair_diff_cb(
            cb.cast_mut(),
            cb_arg,
            member,
            key,
            old_mult,
            new_mult,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_pck2_probe_write(
    pm: *const SiftScopePairMapC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    handled_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let pr = unsafe { (*pm).probe.cast::<SiftScopePairProbeC>() };
    if !pr.is_null()
        && let Some(f) = unsafe { (*pr).write_pck2 }
    {
        *handled_out = true;
        unsafe { sift_pg_base::pg::pg_try_call(|| f((*pr).arg, out)) }?;
    } else {
        *handled_out = false;
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_cow_call_scan_cb(
    cb: *const c_void,
    ctx: *mut c_void,
    member: i64,
    key: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, i64, i64) = crate::cast_fn_ptr(cb);
        sift_pg_base::pg::pg_try_call(|| f(ctx, member, key))
    }
}
#[inline]
pub unsafe fn sift_f2a_cow_walk_touched(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    ts_ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_pck2_walk_touched(
            pm.cast_mut().cast(),
            src.cast_mut().cast(),
            ts_ctx,
            lo,
            hi,
            false,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_cow_probe_scan_range(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
    ctx: *mut c_void,
    used_lazy_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_scan_range((*pm).probe.cast(), ctx, lo, hi, &raw mut a_flag0, err)
        };
        if st == SiftStatus::Ok {
            unsafe { *used_lazy_out = a_flag0 };
        }
        st
    })
}
#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_slot(fp: *mut *mut sift_abi::HostBufFile) {
    unsafe {
        if !fp.is_null() && !(*fp).is_null() {
            BufFileClose(*fp);
            *fp = ptr::null_mut();
        }
    }
}
#[inline]
pub unsafe fn sift_f2a_em_test_note_slot_cache_hit() {
    #[cfg(feature = "testing")]
    unsafe {
        (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr())
            .em_slot_cache_hits += 1;
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_rows_direct(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(
            *mut c_void,
            u32,
            *mut SiftScopeRowsFullC,
            *mut *const SiftScopeDictMapC,
        ) = crate::cast_fn_ptr((*src).rows);
        sift_pg_base::pg::pg_try_call(|| f((*src).arg, gidx, rows, map_out))
    }
}
#[inline]
pub unsafe fn sift_f2a_em_default_pool_limit() -> u64 {
    let mut a_value0: u64 = Default::default();
    unsafe { cube_reads::sift_pg_cube_read_scope_inline_pool_cap(&raw mut a_value0) };
    a_value0
}
#[inline]
pub unsafe fn sift_f2a_scope_meta_fit(
    m: *const SiftScopeMetaC,
    out: *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_meta_fit(m.cast_mut().cast(), out.cast(), err)
    })
}
#[inline]
pub unsafe fn sift_f2a_pool_dir_transition_log(p: *const SiftScopePoolC) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut a_index0: i64 = Default::default();
        let mut a_value0: u64 = Default::default();
        cube_reads::sift_pg_cube_read_pool_usage(
            p.cast_mut().cast(),
            &raw mut a_index0,
            &raw mut a_value0,
        );
        let msg = format!(
            "scope directory transition pid={} bytes={}\0",
            a_index0, a_value0
        );
        cube_reads::sift_pg_cube_read_debug(msg.as_ptr().cast_mut().cast());
    }
    #[cfg(not(feature = "testing"))]
    let _ = p;
}
#[inline]
pub unsafe fn sift_f2a_spill_init_blk(
    s: *mut SiftScopeSpillC,
    mcxt: *mut HostMemCtx,
    name: *const c_char,
    blk: u32,
    nslots: u32,
) {
    unsafe {
        cube_reads::sift_pg_cube_read_scope_spill_init_blk(
            s.cast(),
            mcxt.cast(),
            name.cast_mut().cast(),
            blk,
            nslots,
        )
    };
}
#[inline]
pub unsafe fn sift_f2a_spill_append(
    s: *mut SiftScopeSpillC,
    data: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_spill_append(s.cast(), data.cast_mut().cast(), len, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_spill_read(
    s: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_spill_read(s.cast(), dst.cast(), off, len, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_spill_seek(
    s: *mut SiftScopeSpillC,
    off: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_scope_spill_seek(s.cast(), off, err) })
}
#[inline]
pub unsafe fn sift_f2a_spill_seal(s: *mut SiftScopeSpillC) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_scope_spill_seal(s.cast(), err) })
}
#[inline]
pub unsafe fn sift_f2a_spill_free(s: *mut SiftScopeSpillC) {
    unsafe { cube_reads::sift_pg_cube_read_scope_spill_free(s.cast()) };
}
#[inline]
pub unsafe fn sift_f2a_spill_copy_block(
    dst: *mut SiftScopeSpillC,
    src: *mut SiftScopeSpillC,
    blk_idx: u32,
    buf: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_spill_window(dst.cast(), src.cast(), buf.cast(), blk_idx, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_sec_call_read(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u64, u64, *mut u8) =
            crate::cast_fn_ptr((*sec).read);
        sift_pg_base::pg::pg_try_call(|| f((*sec).arg, off, len, dst))
    }
}
#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_unwind_slot(fp: *mut *mut sift_abi::HostBufFile) {
    unsafe { sift_buffile_close_unwind(fp) };
}
#[inline]
pub unsafe fn sift_f2a_em_budget_limit(budget: usize) -> usize {
    let mut a_value0: u64 = budget as u64;
    unsafe { cube_reads::sift_pg_cube_read_limit_or(&raw mut a_value0) };
    a_value0 as usize
}
#[inline]
pub unsafe fn sift_f2a_em_gate() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_sift_f2_gate(err) })
}
#[inline]
pub unsafe fn sift_f2a_em_spill_debug_log(f: *mut sift_abi::HostBufFile, n: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut fileno = 0;
        let mut offset = 0i64;
        BufFileTell(f, &mut fileno, &mut offset);
        let msg =
            format!("sift entity-month spill: {n} records, {fileno} segments, {offset} bytes\0");
        cube_reads::sift_pg_cube_read_debug(msg.as_ptr().cast_mut().cast());
    }
    #[cfg(not(feature = "testing"))]
    let _ = (f, n);
}
#[inline]
pub unsafe fn sift_f2a_em_test_note_sparse_drop() {
    #[cfg(feature = "testing")]
    unsafe {
        (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr())
            .em_sparse_drops += 1;
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_cube_direct(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftScopeGranCubeC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u32, *mut SiftScopeGranCubeC) =
            crate::cast_fn_ptr((*src).cube);
        sift_pg_base::pg::pg_try_call(|| f((*src).arg, gidx, out))
    }
}
