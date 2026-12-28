use super::*;
pub(crate) use crate::f2::cube::build::sift_rs_f2a_sbld_ref_append as sift_f2a_sbld_preagg_ref_append;
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_sbld_key_acc as sift_f2a_sbld_preagg_key_acc;
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap as sift_f2a_scope_inline_pool_cap;
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_ring_depth as sift_f2a_scope_ring_depth;
pub(crate) use crate::f2::cube::delta::live::sift_rs_f2a_scope_key_gross_cube as sift_f2a_scope_key_gross_cube;
pub(crate) use crate::f2::cube::delta::live::sift_rs_f2a_scope_node_gross_cube as sift_f2a_scope_node_gross_cube;
pub(crate) use crate::f2::cube::delta::patch::sift_rs_f2a_scope_cube_live as sift_f2a_scope_cube_live;
pub(crate) use crate::f2::cube::delta::patch::sift_rs_f2a_scope_cube_patch as sift_f2a_scope_cube_patch;
pub(crate) use crate::f2::cube::evict::sift_rs_f2a_sbld_account as sift_f2a_sbld_preagg_account;
pub(crate) use crate::f2::cube::join_coal::merge_l2::sift_rs_f2a_scope_excl_merge_key as sift_f2a_scope_excl_merge_key;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_gidx_part as sift_f2a_scope_gidx_part;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_key_cube as sift_f2a_scope_key_cube;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_key_refs as sift_f2a_scope_key_refs;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_node_has_member as sift_f2a_scope_node_has_member;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_node_hits_any as sift_f2a_scope_node_hits_any;
pub(crate) use crate::f2::cube::object::gidx::sift_rs_f2a_scope_node_refs as sift_f2a_scope_node_refs;
pub(crate) use crate::f2::cube::part_contrib::fold::sift_rs_f2a_sbld_part_switch as sift_f2a_sbld_preagg_part_switch;
pub(crate) use crate::f2::cube::part_contrib::sift_rs_f2a_scope_node_part_id as sift_f2a_scope_node_part_id;
pub(crate) use crate::f2::cube::row_delta::patch::sift_scope_free_taken as sift_f2a_scope_free_taken;
use core::ffi::{c_char, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[inline]
pub(crate) unsafe fn sift_f2a_scope_root_ordinal(
    meta: &crate::cube::abi::SiftScopeMetaC,
    r: *const c_void,
    ord_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::object::meta::sift_rs_f2a_scope_root_ordinal(meta, r.cast(), ord_out, err)
    }
}
pub(crate) use crate::f2::cube::emit::sections::sift_rs_f2a_scope_stream_range as sift_f2a_scope_stream_range;
pub(crate) use crate::f2::cube::topk::sift_rs_f2a_scope_topk_get_ring as sift_f2a_scope_topk_get_ring;
pub(crate) struct SiftF2aScopeWriteMonthsExArgs<'a0> {
    pub(crate) blk: *mut StringInfoDataC,
    pub(crate) months: *const SiftScopeMonthTableC,
    pub(crate) all_off: u32,
    pub(crate) all_len: u32,
    pub(crate) opt: *mut c_void,
    pub(crate) top2_min_rows: u32,
    pub(crate) off_out: &'a0 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_f2a_scope_write_months_ex(
    SiftF2aScopeWriteMonthsExArgs {
        blk,
        months,
        all_off,
        all_len,
        opt,
        top2_min_rows,
        off_out,
        err,
    }: SiftF2aScopeWriteMonthsExArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::emit::sift_rs_f2a_scope_write_months_ex(
            crate::f2::cube::emit::SiftRsF2aScopeWriteMonthsExArgs {
                blk,
                months,
                all_off,
                all_len,
                opt: opt.cast(),
                top2_min_rows,
                dir_out: off_out,
                err,
            },
        )
    }
}
pub(crate) use crate::f2::cube::pool::sift_rs_f2a_scpool_append as sift_f2a_scpool_append;
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_append_section(
    p: *mut crate::cube::abi::SiftScopePoolC,
    sec: *const c_void,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::pool::sort::sift_rs_f2a_scpool_append_section(p, sec.cast(), off, len, err)
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_attach_budget(
    p: *mut crate::cube::abi::SiftScopePoolC,
    budget: *mut c_void,
) {
    unsafe { crate::f2::cube::pool::sift_scpool_attach_budget(p, budget.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_init(
    p: *mut c_void,
    mcxt: *mut HostMemCtx,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::pool::sift_rs_f2a_scpool_init(p.cast(), mcxt, limit, err) }
}
pub(crate) use crate::f2::cube::pool::sift_rs_f2a_scpool_init_blk as sift_f2a_scpool_init_blk;
pub(crate) use crate::f2::cube::pool::sift_rs_f2a_scpool_init_entries as sift_f2a_scpool_init_entries;
pub(crate) use crate::f2::cube::pool::sort::sift_rs_f2a_scpool_seal as sift_f2a_scpool_seal;
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_stream_and_close(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::emit_stream::sift_rs_f2a_scpool_stream_and_close(out, p.cast(), err) }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_finish(
    s: *mut c_void,
    out: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::pool::sort::sift_rs_f2a_scsort_finish(s.cast(), out, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_put(
    s: *mut c_void,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::pool::sort::sift_rs_f2a_scsort_put(s.cast(), rec, err) }
}
pub(crate) use crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_copy_parts as sift_f2a_v3_copy_parts;
pub(crate) use crate::f2::cube::native_v3_read::query::{
    sift_rs_f2a_v3_excl_cube as sift_f2a_v3_excl_cube,
    sift_rs_f2a_v3_excl_months as sift_f2a_v3_excl_months,
    sift_rs_f2a_v3_excl_year_cube as sift_f2a_v3_excl_year_cube,
};
pub(crate) use crate::f2::cube::native_v3_read::sift_rs_f2a_v3_key_cube_needs as sift_f2a_v3_key_cube_needs;
pub(crate) use crate::f2::cube::native_v3_read::sift_rs_f2a_v3_key_year_cube as sift_f2a_v3_key_year_cube;
#[inline]
pub(crate) unsafe fn sift_f2a_em_drop(
    a: *mut SiftEntityMonthAccC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::ent_month::run_writer::sift_em_drop(a) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_emit_end_section(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    dir: *mut c_void,
    nsec: &mut u32,
    start: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::emit::sections::sift_emit_end_section(out, dir.cast(), nsec, start);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_buckets(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    nmonths: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut got = 0u32;
    unsafe {
        crate::f2::cube::topk::monthmap::sift_rs_f2a_scope_monthmap_buckets(
            meta, r, out, nmonths, &mut got, err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scope_l2_find(
    meta: &crate::cube::abi::SiftScopeMetaC,
    key: i64,
    out: *mut SiftScopeL2RootC,
    found_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ptr_out = core::ptr::null();
        let st = crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord(
            meta,
            key,
            out,
            core::ptr::null_mut(),
            &mut ptr_out,
            err,
        );
        if st == SiftStatus::Ok {
            *found_out = !ptr_out.is_null();
            if !ptr_out.is_null() && ptr_out != out.cast_const() {
                core::ptr::copy_nonoverlapping(ptr_out, out, 1);
            }
        }
        st
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_close(
    p: *mut crate::cube::abi::SiftScopePoolC,
    unwind: bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if unwind {
            crate::f2::cube::pool::sort::sift_scpool_close_unwind(&mut *p);
        } else {
            crate::f2::cube::pool::sort::sift_scpool_close(p);
        }
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_section(
    p: *const crate::cube::abi::SiftScopePoolC,
    out: *mut SiftScopeSectionC,
) {
    unsafe { *out = crate::f2::cube::pool::sort::sift_scpool_section(p) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_close(s: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::f2::cube::pool::sort::sift_scsort_close(s.cast()) };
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
    unsafe {
        crate::f2::cube::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            rec_size as u32,
            Some(crate::f2::cube::mpost::sift_f2a_mpost_rec_cmp),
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
    unsafe {
        crate::f2::cube::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            core::mem::size_of::<SiftEntRoutePartRecC>() as u32,
            Some(crate::f2::cube::route::sift_ent_route_part_rec_cmp),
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
    unsafe {
        crate::f2::cube::pool::sort::sift_scsort_init(
            s.cast(),
            mcxt,
            budget.cast(),
            rec_size as u32,
            Some(crate::f2::cube::build_time::sift_f2a_time_cell_cmp),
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
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::cube::topk::sift_topk_read(src, n, wide, out) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_dayrange_cube(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_dayrange_cube(
            crate::f2::cube::native_v3_read::query::SiftRsF2aV3DayrangeCubeArgs {
                m: meta,
                key_ord,
                excl_mode: true,
                lo_day,
                hi_day,
                out,
                ok_out,
                err,
            },
        )
    }
}
pub(crate) struct SiftF2aV3ExclDaysCubesArgs<'a0, 'a1> {
    pub(crate) meta: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) key_ord: u32,
    pub(crate) lo_day: i32,
    pub(crate) hi_day: i32,
    pub(crate) day: *mut SiftScopeCubeAccC,
    pub(crate) has: *mut bool,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_f2a_v3_excl_days_cubes(
    SiftF2aV3ExclDaysCubesArgs {
        meta,
        key_ord,
        lo_day,
        hi_day,
        day,
        has,
        ok_out,
        err,
    }: SiftF2aV3ExclDaysCubesArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes(
            crate::f2::cube::native_v3_read::query::SiftRsF2aV3DaysCubesArgs {
                m: meta,
                key_ord,
                excl_mode: true,
                lo_day,
                hi_day,
                day,
                has,
                ok_out,
                err,
            },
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_dayrange_cube(
            crate::f2::cube::native_v3_read::query::SiftRsF2aV3DayrangeCubeArgs {
                m: meta,
                key_ord,
                excl_mode: false,
                lo_day,
                hi_day,
                out,
                ok_out,
                err,
            },
        )
    }
}
pub(crate) struct SiftF2aV3KeyDaysCubesArgs<'a0, 'a1> {
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) key_ord: u32,
    pub(crate) lo_day: i32,
    pub(crate) hi_day: i32,
    pub(crate) day: *mut SiftScopeCubeAccC,
    pub(crate) has: *mut bool,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_f2a_v3_key_days_cubes(
    SiftF2aV3KeyDaysCubesArgs {
        meta,
        key_ord,
        lo_day,
        hi_day,
        day,
        has,
        ok_out,
        err,
    }: SiftF2aV3KeyDaysCubesArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_days_cubes(
            crate::f2::cube::native_v3_read::query::SiftRsF2aV3DaysCubesArgs {
                m: meta,
                key_ord,
                excl_mode: false,
                lo_day,
                hi_day,
                day,
                has,
                ok_out,
                err,
            },
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    gc: &SiftScopeGranCubeC,
    member: i64,
    coded: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(
            crate::f2::cube::evict::fold::sift_rs_f2a_sbld_fold_gran_cube(b, k, gc, false, err)
        );
        crate::f2::cube::build::sift_rs_f2a_sbld_member_note(k, member, coded, err)
    }
}
