//! Direct intra-crate Rust calls replacing legacy C self-FFI bounce-back shims.

use core::ffi::{c_char, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::*;

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_account(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::evict::sift_rs_f2a_sbld_account(b, k, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_key_acc(
    b: *mut c_void,
    ord: u32,
    out: *mut *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::build_run::sift_rs_f2a_sbld_key_acc(b, ord, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_part_switch(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::part_contrib::fold::sift_rs_f2a_sbld_part_switch(b, k, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_ref_append(k: *mut KeyAccC, gidx: u32, slice: u32) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::build::sift_rs_f2a_sbld_ref_append(k, gidx, slice) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_cube_live(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_out: *mut SiftScopeDeltaStatsC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::delta::patch::sift_rs_f2a_scope_cube_live(
            meta.cast(),
            r,
            q,
            e,
            out,
            st_out,
            has_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_cube_patch(
    acc: *mut SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    added: *const i64,
    nadded: u32,
    removed: *const i64,
    nremoved: u32,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::delta::patch::sift_rs_f2a_scope_cube_patch(
            acc, q, e, added, nadded, removed, nremoved, res_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_excl_merge_key(
    meta: *const c_void,
    ord: u32,
    shape: SiftScopeShapeC,
    excl: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::join_coal::merge_l2::sift_rs_f2a_scope_excl_merge_key(
            meta.cast(),
            ord,
            shape,
            excl,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_free_taken(p: *mut SiftKeyPlanC) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::row_delta::patch::sift_scope_free_taken(p) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_gidx_part(
    meta: *const c_void,
    gidx: u32,
    part_gen: *mut u64,
    granule_id: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_gidx_part(
            meta.cast(),
            gidx,
            part_gen,
            granule_id,
            found_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_inline_pool_cap(budget_bytes: u64) -> u64 {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    crate::f2a_cube_ffi::build_run::sift_rs_f2a_scope_inline_pool_cap(budget_bytes)
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_key_cube(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_key_cube(
            meta.cast(),
            r,
            month,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_key_gross_cube(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::delta::live::sift_rs_f2a_scope_key_gross_cube(
            meta.cast(),
            r,
            q,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_key_refs(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeGranRefC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_key_refs(
            meta.cast(),
            r,
            out,
            n_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_node_gross_cube(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    q: *const SiftScopeQueryNeedsC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::delta::live::sift_rs_f2a_scope_node_gross_cube(
            meta.cast(),
            nd,
            q,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_node_has_member(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    member: i64,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_node_has_member(
            meta.cast(),
            nd,
            member,
            has_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_node_hits_any(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    sorted: *const i64,
    nm: u32,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_node_hits_any(
            meta.cast(),
            nd,
            sorted,
            nm,
            hit_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_node_part_id(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::part_contrib::sift_rs_f2a_scope_node_part_id(meta.cast(), nd, out, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_node_refs(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    buf: *mut SiftScopeGranRefC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_node_refs(
            meta.cast(),
            nd,
            buf,
            n_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_ring_depth(spec: *const c_void, nkeys: u32, ring: u32) -> u32 {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::build_run::sift_rs_f2a_scope_ring_depth(spec, nkeys, ring) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_root_ordinal(
    meta: *const c_void,
    r: *const c_void,
    ord_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::object::meta::sift_rs_f2a_scope_root_ordinal(
            meta.cast(),
            r.cast(),
            ord_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_stream_range(
    out: *mut c_void,
    sec: *const c_void,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::emit::sections::sift_rs_f2a_scope_stream_range(
            out.cast(),
            sec.cast(),
            off,
            len,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_topk_get_ring(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::topk::sift_rs_f2a_scope_topk_get_ring(meta, r, ring, out, n_out, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_write_months_ex(
    blk: *mut StringInfoDataC,
    months: *const SiftScopeMonthTableC,
    all_off: u32,
    all_len: u32,
    opt: *mut c_void,
    top2_min_rows: u32,
    off_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::emit::sift_rs_f2a_scope_write_months_ex(
            blk,
            months,
            all_off,
            all_len,
            opt.cast(),
            top2_min_rows,
            off_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_append(
    p: *mut c_void,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_append(p.cast(), data, len, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_append_section(
    p: *mut c_void,
    sec: *const c_void,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scpool_append_section(
            p.cast(),
            sec.cast(),
            off,
            len,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_attach_budget(p: *mut c_void, budget: *mut c_void) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sift_scpool_attach_budget(p.cast(), budget.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_init(
    p: *mut c_void,
    mcxt: *mut HostMemCtx,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init(p.cast(), mcxt, limit, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_init_blk(
    p: *mut c_void,
    mcxt: *mut HostMemCtx,
    limit: u64,
    blk: u32,
    nslots: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init_blk(
            p.cast(),
            mcxt,
            limit,
            blk,
            nslots,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_init_entries(
    p: *mut c_void,
    mcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init_entries(p.cast(), mcxt, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_read(
    p: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scpool_read(p, off, len, dst, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_seal(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scpool_seal(p.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_stream_and_close(
    out: *mut c_void,
    p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::emit_stream::sift_rs_f2a_scpool_stream_and_close(
            out.cast(),
            p.cast(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_finish(
    s: *mut c_void,
    out: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scsort_finish(s.cast(), out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_put(
    s: *mut c_void,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scsort_put(s.cast(), rec, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_copy_parts(
    m: *const SiftScopeMetaC,
    parts: *mut SiftScopePartMapEntryC,
    pids: *mut u64,
    phys_first: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_copy_parts(
            m.cast(),
            parts,
            pids,
            phys_first,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_cube(
    meta: *const c_void,
    key_ord: u32,
    month: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_excl_cube(
            meta, key_ord, month, distinct, out, ok_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_months(
    meta: *const c_void,
    key_ord: u32,
    months: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_excl_months(
            meta, key_ord, months, n_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_year_cube(
    meta: *const c_void,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_excl_year_cube(
            meta, key_ord, year, distinct, out, ok_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_key_cube_needs(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_key_cube_needs(
            meta.cast(),
            key_ord,
            month,
            distinct,
            dim_bins,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_key_year_cube(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_key_year_cube(
            meta.cast(),
            key_ord,
            year,
            distinct,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_drop(
    a: *mut SiftEntityMonthAccC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_em_drop` in Rust.
    unsafe { crate::f2a_cube_ffi::ent_month::run_writer::sift_em_drop(a) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_emit_end_section(
    out: *mut c_void,
    dir: *mut c_void,
    nsec: *mut u32,
    start: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_emit_end_section` in Rust.
    unsafe {
        crate::f2a_cube_ffi::emit::sections::sift_emit_end_section(
            out.cast(),
            dir.cast(),
            nsec,
            start,
        );
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_buckets(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    nmonths: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut got = 0u32;
    // SAFETY: delegates directly to `sift_rs_f2a_scope_monthmap_buckets` in Rust.
    unsafe {
        crate::f2a_cube_ffi::topk::monthmap::sift_rs_f2a_scope_monthmap_buckets(
            meta, r, out, nmonths, &mut got, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scope_l2_find(
    meta: *const c_void,
    key: i64,
    out: *mut SiftScopeL2RootC,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ptr_out: *const SiftScopeL2RootC = core::ptr::null();
    // SAFETY: delegates directly to `sift_rs_f2a_scope_l2_find_ord` in Rust.
    let st = unsafe {
        crate::f2a_cube_ffi::object::sift_rs_f2a_scope_l2_find_ord(
            meta.cast(),
            key,
            out,
            core::ptr::null_mut(),
            &mut ptr_out,
            err,
        )
    };
    if st == SiftStatus::Ok {
        // SAFETY: `found_out` and `out` are valid caller pointers.
        unsafe {
            *found_out = !ptr_out.is_null();
            if !ptr_out.is_null() && ptr_out != out.cast_const() {
                core::ptr::copy_nonoverlapping(ptr_out, out, 1);
            }
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_close(
    p: *mut c_void,
    unwind: bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to Rust `pool::sort` close helpers.
    unsafe {
        if unwind {
            crate::f2a_cube_ffi::pool::sort::sift_scpool_close_unwind(p.cast());
        } else {
            crate::f2a_cube_ffi::pool::sort::sift_scpool_close(p.cast());
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_section(p: *const c_void, out: *mut SiftScopeSectionC) {
    // SAFETY: delegates directly to `sift_scpool_section` in Rust.
    unsafe {
        *out = crate::f2a_cube_ffi::pool::sort::sift_scpool_section(p.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_close(s: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: delegates directly to `sift_scsort_close` in Rust.
    unsafe { crate::f2a_cube_ffi::pool::sort::sift_scsort_close(s.cast()) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_init_mpost(
    s: *mut c_void,
    mcxt: *mut HostMemCtx,
    budget: *mut c_void,
    rec_size: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_scsort_init` with `sift_f2a_mpost_rec_cmp`.
    unsafe {
        crate::f2a_cube_ffi::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            rec_size as u32,
            Some(crate::f2a_cube_ffi::mpost::sift_f2a_mpost_rec_cmp),
            true,
        );
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_init_route(
    s: *mut c_void,
    mcxt: *mut HostMemCtx,
    budget: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_scsort_init` with `sift_ent_route_part_rec_cmp`.
    unsafe {
        crate::f2a_cube_ffi::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            core::mem::size_of::<SiftEntRoutePartRecC>() as u32,
            Some(crate::f2a_cube_ffi::route::sift_ent_route_part_rec_cmp),
            false,
        );
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_init_time(
    s: *mut c_void,
    mcxt: *mut HostMemCtx,
    budget: *mut c_void,
    rec_size: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_scsort_init` with `sift_f2a_time_cell_cmp`.
    unsafe {
        crate::f2a_cube_ffi::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            rec_size as u32,
            Some(crate::f2a_cube_ffi::build_time::sift_f2a_time_cell_cmp),
            false,
        );
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_topk_read(
    src: *const c_char,
    n: u32,
    wide: bool,
    out: *mut SiftScopeNewestC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_topk_read` in Rust.
    unsafe { crate::f2a_cube_ffi::topk::sift_topk_read(src, n, wide, out) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_dayrange_cube(
    meta: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_rs_f2a_v3_dayrange_cube`.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_dayrange_cube(
            meta, key_ord, true, lo_day, hi_day, out, ok_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_days_cubes(
    meta: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_rs_f2a_v3_days_cubes`.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_days_cubes(
            meta, key_ord, true, lo_day, hi_day, day, has, ok_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_key_dayrange_cube(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_rs_f2a_v3_dayrange_cube`.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_dayrange_cube(
            meta.cast(),
            key_ord,
            false,
            lo_day,
            hi_day,
            out,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_v3_key_days_cubes(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_rs_f2a_v3_days_cubes`.
    unsafe {
        crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_days_cubes(
            meta.cast(),
            key_ord,
            false,
            lo_day,
            hi_day,
            day,
            has,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_fold_key(
    b: *mut c_void,
    k: *mut KeyAccC,
    gc: *const SiftScopeGranCubeC,
    member: i64,
    coded: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to `sift_rs_f2a_sbld_fold_gran_cube` and `sift_rs_f2a_sbld_member_note`.
    let st = unsafe {
        crate::f2a_cube_ffi::evict::fold::sift_rs_f2a_sbld_fold_gran_cube(b, k, gc, false, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `k` is valid.
    unsafe { crate::f2a_cube_ffi::build::sift_rs_f2a_sbld_member_note(k, member, coded, err) }
}
