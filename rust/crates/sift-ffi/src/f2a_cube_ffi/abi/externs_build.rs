//! Build/merge/refresh/mpost/spill PG leaf wrappers for `f2a_cube_ffi` backed by
//! `sift_f2a_pg_op` / `sift_f2a_pg_query` and Rust-owned `RustScopeBuild` / `RustRefreshJob`.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use super::*;
use crate::f2a_cube_ffi::{palloc, pfree, set_err, stringinfo_new};
use crate::r3_core_ffi::memtrack::{
    sift_mem_delete_release, sift_mem_end, sift_mem_init_sub, sift_mem_reset_release,
    sift_mem_shared_pressure, sift_mem_used,
};
use crate::r3_core_ffi::progress_ops::{
    sift_progress_build_count, sift_progress_build_mem, sift_progress_build_phase,
    sift_progress_build_rows, sift_progress_build_unit,
};

#[inline]
pub unsafe fn sift_f2a_mpost_close_files(a: *mut SiftMpostAccC, close_file: *const c_void) {
    unsafe {
        let recs = &mut *a.cast::<u8>().add(8).cast::<SiftScopeSortC>();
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
pub unsafe fn sift_f2a_gran_source_runs_opt(
    src: *const c_void,
    gidx: u32,
    out: *mut SiftEntHomeC,
    caller: *mut HostMemCtx,
    has_cb: *mut bool,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.n[1] = gidx;
    a.p[0] = src.cast_mut();
    a.p[1] = out.cast();
    a.p[2] = caller.cast();
    let st = unsafe { f2a_op(12, &mut a, err) };
    unsafe { (*has_cb, *n_out) = (a.b[0], if st == SiftStatus::Ok { a.n[2] } else { 0 }) };
    st
}

#[inline]
pub unsafe fn sift_f2a_mpost_write_v2() -> bool {
    unsafe { sift_format_version >= core::ffi::c_int::from(sift_abi::format::SIFT_F2_FMT_2_4) }
}

#[inline]
pub unsafe fn sift_f2a_scpool_meta(
    p: *const c_void,
    limit_out: *mut u64,
    shared_out: *mut *mut SiftScopePoolBudgetC,
) {
    unsafe {
        let pr = &*p.cast::<SiftScopePoolC>();
        *limit_out = pr.limit;
        *shared_out = pr.shared;
    }
}

#[inline]
pub unsafe fn sift_f2a_scpool_set_len(p: *mut c_void, len: u64) {
    unsafe { (*p.cast::<SiftScopePoolC>()).len = len };
}

pub unsafe fn sift_f2a_mpost_collect_source_parts(
    src_v: *const c_void,
    parts_out: *mut *mut SiftScopePartMapEntryC,
    owners_out: *mut *mut u64,
    nparts_out: *mut u32,
    has_src_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *parts_out = ptr::null_mut();
        *owners_out = ptr::null_mut();
        *nparts_out = 0;
        if src_v.is_null() {
            *has_src_out = false;
            return SiftStatus::Ok;
        }
        let src = &*src_v.cast::<SiftScopePartSourceC>();
        *has_src_out = src.nparts > 0;
        if src.nparts == 0 {
            return SiftStatus::Ok;
        }
        let mut pbuf = stringinfo_new(256);
        let mut pw = crate::f2a_cube_ffi::empty_write();
        pw.append = f2a_cb_ptr(2);
        pw.arg = (&raw mut pbuf).cast();
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 13;
        a.p[0] = src_v.cast_mut();
        a.p[1] = (&raw mut pw).cast();
        let st = f2a_op(15, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut obuf_data: *mut c_char = ptr::null_mut();
        if !src.write_owners.is_null() {
            let mut obuf = stringinfo_new(256);
            let mut ow = crate::f2a_cube_ffi::empty_write();
            ow.append = f2a_cb_ptr(2);
            ow.arg = (&raw mut obuf).cast();
            a.n[0] = 14;
            a.p[1] = (&raw mut ow).cast();
            let st_o = f2a_op(15, &mut a, err);
            if st_o != SiftStatus::Ok {
                return st_o;
            }
            obuf_data = obuf.data;
        }
        *parts_out = pbuf.data.cast();
        *owners_out = obuf_data.cast();
        *nparts_out = src.nparts;
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2a_mpost_rdep_validate(raw: *const c_char, len: u64) -> bool {
    unsafe { crate::f2_part_l0_ffi::rdep_read::sift_rdep_validate(raw.cast(), len).is_null() }
}

#[inline]
pub unsafe fn sift_f2a_mpost_rdep_lookup(
    raw: *const c_char,
    len: u64,
    member: i64,
    ctx: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = crate::f2_part_l0_ffi::rdep_read::sift_rdep_lookup_i64(
            raw.cast(),
            len,
            sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
            0,
            member,
            Some(crate::f2a_cube_ffi::mpost_read::lookup::sift_f2a_mpost_rdep_part_cb),
            ctx,
        );
    }
    SiftStatus::Ok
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.n[1] = gidx;
    a.p[0] = cb.cast_mut();
    a.p[1] = cb_arg;
    a.i[0] = member;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_mpost_map_gidx(msrc: *const c_void, gidx: u32) -> u32 {
    unsafe {
        let m = &*msrc.cast::<SiftScopeMergeSrcC>();
        sift_f2a_src_map_gidx(m.part_gidx_map.cast(), m.npart_gidx_map, m.gidx_shift, gidx)
    }
}

pub unsafe fn sift_f2a_merge_job_mpost_info(
    job_v: *const c_void,
    nsrc: *mut u32,
    srcs_out: *mut *const *const c_void,
    metas_out: *mut *const *const SiftScopeMetaC,
    part_source: *mut *const c_void,
    has_part_source: *mut bool,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let job = &*job_v.cast::<SiftScopeMergeJobC>();
        let sp = &*job.spec.cast::<SiftScopeBuildSpecC>();
        *nsrc = job.nsrc;
        *srcs_out = ptr::null();
        *metas_out = ptr::null();
        *part_source = sp.source.cast();
        *has_part_source = !sp.source.is_null() && (*sp.source).nparts > 0;
        *parts = job.parts;
        *part_ids = job.part_ids;
        *nparts = job.nparts;
        if job.nsrc == 0 {
            return SiftStatus::Ok;
        }
        let n = job.nsrc as usize;
        let sarr = palloc(n * core::mem::size_of::<*const c_void>(), false).cast::<*const c_void>();
        let marr = palloc(n * core::mem::size_of::<*const SiftScopeMetaC>(), false)
            .cast::<*const SiftScopeMetaC>();
        if sarr.is_null() || marr.is_null() {
            return set_err(err, SiftStatus::ErrOom, "palloc failed");
        }
        for i in 0..n {
            *sarr.add(i) = job.src.add(i).cast();
            *marr.add(i) = (*job.src.add(i)).meta;
        }
        *srcs_out = sarr.cast_const();
        *metas_out = marr.cast_const();
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_job_mpost_info(
    job_v: *const c_void,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: *mut u32,
) {
    unsafe {
        let j = &*job_v.cast::<RustRefreshJob>();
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 8;
    a.p[0] = it.cast();
    a.p[1] = out.cast();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *has_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_pair_iter_close(it: *mut SiftPairIterC, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.p[0] = it.cast();
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_pair_diff_cb(
    cb: *const c_void,
    cb_arg: *mut c_void,
    member: i64,
    key: i64,
    old_mult: u64,
    new_mult: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 4;
    a.p[0] = cb.cast_mut();
    a.p[1] = cb_arg;
    a.i[0] = member;
    a.i[1] = key;
    a.u[0] = old_mult;
    a.u[1] = new_mult;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_pck2_probe_write(
    pm: *const SiftScopePairMapC,
    out: *mut c_void,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 7;
    a.p[0] = unsafe { (*pm).probe };
    a.p[1] = out;
    let st = unsafe { f2a_op(7, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *handled_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_cow_call_scan_cb(
    cb: *const c_void,
    ctx: *mut c_void,
    member: i64,
    key: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 5;
    a.p[0] = cb.cast_mut();
    a.p[1] = ctx;
    a.i[0] = member;
    a.i[1] = key;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_cow_walk_touched(
    pm: *const SiftScopePairMapC,
    src: *const c_void,
    lo: u32,
    hi: u32,
    ts_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 10;
    a.n[1] = lo;
    a.n[2] = hi;
    a.b[0] = false;
    a.p[0] = pm.cast_mut().cast();
    a.p[1] = src.cast_mut();
    a.p[2] = ts_ctx;
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_cow_probe_scan_range(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
    ctx: *mut c_void,
    used_lazy_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.p[0] = unsafe { (*pm).probe };
    a.p[1] = ctx;
    a.i[0] = lo;
    a.i[1] = hi;
    let st = unsafe { f2a_op(7, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *used_lazy_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_slot(fp: *mut *mut c_void) {
    unsafe {
        if !fp.is_null() && !(*fp).is_null() {
            BufFileClose(*fp);
            *fp = ptr::null_mut();
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_em_test_note_slot_cache_hit() {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 4;
    unsafe { f2a_q(6, &mut a) };
}

#[inline]
pub unsafe fn sift_f2a_gran_source_rows_direct(
    src: *const c_void,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.n[1] = gidx;
    a.p[0] = src.cast_mut();
    a.p[1] = rows.cast();
    a.p[3] = map_out.cast();
    unsafe { f2a_op(12, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_em_default_pool_limit() -> u64 {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    unsafe { f2a_q(8, &mut a) };
    a.u[0]
}

#[inline]
pub unsafe fn sift_f2a_scope_meta_fit(
    m: *const SiftScopeMetaC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.p[0] = m.cast_mut().cast();
    a.p[1] = out.cast();
    unsafe { f2a_op(11, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_pool_dir_transition_log(p: *const SiftScopePoolC) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 1;
        a.p[0] = p.cast_mut().cast();
        f2a_q(6, &mut a);
        let msg = format!(
            "scope directory transition pid={} bytes={}\0",
            a.i[0], a.u[0]
        );
        let mut la = SiftF2aPgArgs::default();
        la.n[0] = 0;
        la.p[0] = msg.as_ptr().cast_mut().cast();
        f2a_q(6, &mut la);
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
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.n[1] = blk;
    a.n[2] = nslots;
    a.p[0] = s.cast();
    a.p[1] = mcxt.cast();
    a.p[2] = name.cast_mut().cast();
    unsafe { f2a_q(7, &mut a) };
}

#[inline]
pub unsafe fn sift_f2a_spill_append(
    s: *mut SiftScopeSpillC,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.p[0] = s.cast();
    a.p[1] = data.cast_mut();
    a.u[0] = len;
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_spill_read(
    s: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.p[0] = s.cast();
    a.p[1] = dst;
    a.u[0] = off;
    a.u[1] = len;
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_spill_seek(
    s: *mut SiftScopeSpillC,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.p[0] = s.cast();
    a.u[0] = off;
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_spill_seal(s: *mut SiftScopeSpillC, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.p[0] = s.cast();
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_spill_free(s: *mut SiftScopeSpillC) {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.p[0] = s.cast();
    unsafe { f2a_q(7, &mut a) };
}

#[inline]
pub unsafe fn sift_f2a_spill_copy_block(
    dst: *mut SiftScopeSpillC,
    src: *mut SiftScopeSpillC,
    blk_idx: u32,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 4;
    a.n[1] = blk_idx;
    a.p[0] = dst.cast();
    a.p[1] = src.cast();
    a.p[2] = buf;
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_sec_call_read(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 6;
    a.p[0] = sec.cast_mut().cast();
    a.p[1] = dst;
    a.u[0] = off;
    a.u[1] = len;
    unsafe { f2a_op(14, &mut a, err) }
}

#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_unwind_slot(fp: *mut *mut c_void) {
    unsafe { sift_buffile_close_unwind(fp) };
}

#[inline]
pub unsafe fn sift_f2a_em_budget_limit(budget: usize) -> usize {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.u[0] = budget as u64;
    unsafe { f2a_q(8, &mut a) };
    a.u[0] as usize
}

#[inline]
pub unsafe fn sift_f2a_em_gate(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 6;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_em_spill_debug_log(f: *mut c_void, n: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut fileno = 0;
        let mut offset = 0i64;
        BufFileTell(f, &mut fileno, &mut offset);
        let msg =
            format!("sift entity-month spill: {n} records, {fileno} segments, {offset} bytes\0");
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 0;
        a.p[0] = msg.as_ptr().cast_mut().cast();
        f2a_q(6, &mut a);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (f, n);
}

#[inline]
pub unsafe fn sift_f2a_em_test_note_sparse_drop() {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    unsafe { f2a_q(6, &mut a) };
}

#[inline]
pub unsafe fn sift_f2a_gran_source_cube_direct(
    src: *const c_void,
    gidx: u32,
    out: *mut SiftScopeGranCubeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.n[1] = gidx;
    a.p[0] = src.cast_mut();
    a.p[1] = out.cast();
    unsafe { f2a_op(12, &mut a, err) }
}
