//! Thin Rust leaf wrappers backed by `sift_f2s_pg_op_b` and direct `sift-ffi`
//! calls inside `host_try_copy` (`SIFT_HOST_TRY`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftGranuleDesc, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};

use super::super::cfg_structs::{
    CF2Store, CGranuleView, CPartDict, CPreaggPartPrefix, CRowBuf, CScopeMapMeasures, CScopeSpec,
};
use super::super::map_cells::{CSiftGranuleDict, CSiftStrCell};
use super::super::scope_open_rt::CScopeLayoutFull;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts};
use super::super::store_structs::{CManifestRead, CSiftPartMove, CSourcePage};
use super::super::w5a_structs::{CChainStamp, CPlanSnapshot, CTimeStride};
use super::super::w6_structs::{CDerivedLedger, CDerivedLinkHeader, CDerivedRecord, CExtVec};
use super::{F2ScopeArgs, host_try_copy, pg_b, sift_col_meta_read};

#[allow(unused_imports)]
use super::leaves_b::*;

pub(crate) unsafe fn sift_pg_w5a_part_read_ranges<R>(
    rel: *mut c_void,
    part: *mut c_void,
    ranges: *const R,
    n: i32,
    buf: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = ranges.cast_mut().cast();
    a.p[3] = buf.cast();
    a.i[0] = i64::from(n);
    unsafe { pg_b(16, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w5a_part_read_nonnull_rows(
    rel: *mut c_void,
    part: *mut c_void,
    gd: *const CSiftGranuleDesc,
    phys: i32,
    out: *mut u16,
    cap: u32,
    n_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::pg_b_call(
            16,
            4,
            &[rel, part, gd.cast_mut().cast(), out.cast()],
            &[u64::from(cap)],
            &[i64::from(phys)],
            err,
        )
    } {
        Ok(a) => {
            unsafe { *n_out = a.u[2] as u16 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) unsafe fn sift_pg_w5a_part_read_vers<V>(
    rel: *mut c_void,
    part: *mut c_void,
    dir: *const CSiftGranuleDesc,
    g: u32,
    out: *mut *mut V,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = dir.cast_mut().cast();
    a.u[1] = u64::from(g);
    let st = unsafe { pg_b(16, &mut a, err) };
    unsafe { *out = a.p[3].cast() };
    st
}
pub(crate) unsafe fn sift_pg_w5a_part_read_tstride(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    out: *mut *mut CTimeStride,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = rel;
    a.p[1] = part;
    a.u[1] = u64::from(g);
    let st = unsafe { pg_b(16, &mut a, err) };
    unsafe {
        *out = a.p[2].cast();
        *n_out = a.i[0] as i32;
    }
    st
}
pub(crate) unsafe fn sift_pg_w6a_part_read_tids(
    rel: *mut c_void,
    part: *mut c_void,
    dir: *const c_void,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 7;
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = dir.cast_mut();
    a.u[1] = u64::from(g);
    let st = unsafe { pg_b(16, &mut a, err) };
    unsafe { *out = a.p[3].cast() };
    st
}
pub(crate) unsafe fn sift_pg_part_dict_load(
    rel: *mut c_void,
    part: *mut c_void,
    leaf: i32,
    out: *mut *const CPartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = rel;
    a.p[1] = part;
    a.i[0] = i64::from(leaf);
    unsafe {
        *out = ptr::null();
        let st = pg_b(16, &mut a, err);
        *out = a.p[2].cast();
        st
    }
}
pub(crate) unsafe fn sift_pg_w5a_tier_host_prime(
    rel: *mut c_void,
    parts: *const *const CSiftPartDesc,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = rel;
    a.p[1] = parts.cast_mut().cast();
    a.i[0] = i64::from(n);
    unsafe { pg_b(16, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w4_granule_open_part(
    rel: *mut c_void,
    part: *mut c_void,
    rec: *const c_char,
    data_len: u32,
    gd: *const CSiftGranuleDesc,
    v_out: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = rec.cast_mut().cast();
    a.p[3] = gd.cast_mut().cast();
    a.p[4] = v_out.cast();
    a.u[1] = u64::from(data_len);
    unsafe { pg_b(17, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_granule_ints(
    v: *const CGranuleView,
    col: i32,
    vals: *mut i64,
    nulls: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = v.cast_mut().cast();
    a.p[1] = vals.cast();
    a.p[2] = nulls.cast();
    a.i[0] = i64::from(col);
    unsafe { pg_b(17, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_granule_f8(
    v: *const CGranuleView,
    col: i32,
    vals: *mut f64,
    nulls: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = v.cast_mut().cast();
    a.p[1] = vals.cast();
    a.p[2] = nulls.cast();
    a.i[0] = i64::from(col);
    unsafe { pg_b(17, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_granule_strs(
    v: *const CGranuleView,
    col: i32,
    out: *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = v.cast_mut().cast();
    a.p[1] = out.cast();
    a.i[0] = i64::from(col);
    unsafe { pg_b(17, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_granule_str_codes(
    v: *const CGranuleView,
    col: i32,
    codes: *mut u32,
    nulls: *mut bool,
    gd_out: *mut CSiftGranuleDict,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = v.cast_mut().cast();
    a.p[1] = codes.cast();
    a.p[2] = nulls.cast();
    a.p[3] = gd_out.cast();
    a.i[0] = i64::from(col);
    unsafe {
        *ok_out = false;
        let st = pg_b(17, &mut a, err);
        *ok_out = a.u[1] != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_mem_read_strs(
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    cells: *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if at.is_null() {
        return unsafe { sift_pg_granule_strs(v.cast(), leaf, cells, err) };
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = v.cast_mut();
    a.p[1] = at.cast_mut().cast();
    a.p[2] = cells.cast();
    a.i[0] = i64::from(leaf);
    a.u[1] = u64::from(n);
    unsafe { pg_b(17, &mut a, err) }
}
unsafe fn granule_point_call(
    sub: u64,
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut c_void,
    nl: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_b_call(
            17,
            sub,
            &[v.cast_mut().cast(), at.cast_mut().cast(), o, nl.cast()],
            &[u64::from(n)],
            &[i64::from(leaf)],
            err,
        )
    }
    .err()
    .unwrap_or(SiftStatus::Ok)
}
pub(crate) unsafe fn sift_pg_w5a_granule_point_ints(
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut i64,
    nl: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_point_call(7, v, leaf, at, n, o.cast(), nl, err) }
}
pub(crate) unsafe fn sift_pg_w5a_granule_point_f8(
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut f64,
    nl: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_point_call(8, v, leaf, at, n, o.cast(), nl, err) }
}
pub(crate) unsafe fn sift_pg_w4_granule_tags(
    v: *const CGranuleView,
    phys: i32,
    tags: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = v.cast_mut().cast();
    a.p[1] = tags.cast();
    a.i[0] = i64::from(phys);
    unsafe { pg_b(17, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w5a_build_col_map(
    store: *const CF2Store,
    rel: *mut c_void,
    part: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = store.cast_mut().cast();
    a.p[1] = rel;
    a.p[2] = part;
    let st = unsafe { pg_b(17, &mut a, err) };
    unsafe { *out = a.p[3] };
    st
}
pub(crate) unsafe fn sift_pg_w4_decode_keyp(
    v: *const CGranuleView,
    phys: i32,
    nr: u32,
    out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::f2d_storage_ffi::view_api::sift_f2_decode_keyp(
                    v.cast(),
                    phys,
                    nr as i32,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_path_granule_exact<E>(
    rel: *mut c_void,
    part: *mut c_void,
    gdir: *const c_void,
    exc: *const E,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ok_out = crate::f2_storage::store::jsonb::sift_f2_path_granule_exact(
                    rel,
                    part.cast(),
                    gdir.cast(),
                    exc.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_tstride_build(
    time: *const i64,
    time_null: *const u8,
    n: u32,
    st_out: *mut CTimeStride,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *n_out = crate::f2_storage::cube_fit::sift_tstride_build(
                    time,
                    time_null,
                    n,
                    st_out.cast(),
                ) as i32;
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_preagg_part_open(
    rel: *mut c_void,
    part: *mut c_void,
    out: *mut *const CPreaggPartPrefix,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null();
        host_try_copy(
            || {
                *out = crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_part_open(
                    rel,
                    part.cast(),
                )
                .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_open<S>(
    st_p: *mut S,
    heap: *mut c_void,
    base: *mut c_void,
    oid: u32,
    pred: *const c_void,
    map_group_leaf: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ok_out = crate::f2e_f2agg_ffi::preagg_core_ffi::source::sift_preagg_stored_open(
                    st_p.cast(),
                    heap,
                    base,
                    oid,
                    pred,
                    map_group_leaf,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_ensure_ledger<S>(
    st_p: *mut S,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ok_out =
                    crate::f2e_f2agg_ffi::preagg_core_ffi::source_ledger::sift_preagg_stored_ensure_ledger(
                        st_p.cast(),
                    );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_stored_part<S, R>(
    st_p: *mut S,
    d: *const CSiftPartDesc,
    out: *mut *const R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out =
                    crate::f2e_f2agg_ffi::preagg_core_ffi::source_ledger::sift_preagg_stored_part(
                        st_p.cast(),
                        d.cast(),
                    )
                    .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_gran_rec<S, R>(
    st_p: *mut S,
    part_gen: u64,
    g: u32,
    out: *mut *const R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let p =
                    st_p.cast::<crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPreaggStored>();
                if !crate::f2e_f2agg_ffi::preagg_core_ffi::source_ledger::sift_preagg_stored_ensure_ledger(p) {
                    *out = ptr::null();
                } else if !(*p).cursor.is_null() {
                    *out = crate::f2c_preagg_derived_ffi::derived_ledger_api::dir::sift_derived_cursor_find(
                        (*p).cursor.cast(),
                        (&raw const (*p).ledger).cast(),
                        part_gen,
                        g,
                        false,
                    )
                    .cast();
                } else {
                    *out = crate::f2c_preagg_derived_ffi::derived_ledger_api::sift_derived_granule_record(
                        (&raw const (*p).ledger).cast(),
                        part_gen,
                        g,
                    )
                    .cast();
                }
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_open_part_sec<P>(
    index: *mut c_void,
    d: *const CSiftPartDesc,
    sec_tag: u16,
    ppart_out: *mut *mut c_void,
    pp_out: *mut *mut P,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = index;
    let st = unsafe { pg_b(17, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pid = a.u[1] as u32;
    unsafe {
        host_try_copy(
            || {
                let ppart = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                    index,
                    d.cast(),
                    pid,
                );
                *ppart_out = ppart.cast();
                *pp_out =
                    crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_part_open_section(
                        index, ppart, sec_tag,
                    )
                    .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_gran_read<P, G>(
    index: *mut c_void,
    pp: *const P,
    cube: i32,
    g: u32,
    out: *mut G,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_gran_read(
                    index,
                    pp.cast(),
                    cube,
                    g,
                    out.cast(),
                );
            },
            err,
        )
    }
}

/* ---- DV / Pending Deletes / L0 / KeyStore / KeyMap / CDict / Par ---- */

pub(crate) unsafe fn sift_pg_w5a_dv_read_stream(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
    rows: *const u16,
    len_out: *mut u32,
    out: *mut *mut CScopeDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read_stream(
                    rel,
                    d.cast(),
                    part_id,
                    rows,
                    len_out,
                )
                .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_dv_visible_rows(
    dg: *const CScopeDvGran,
    snap: *mut c_void,
    out: *mut u16,
    cap: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *n_out = u32::from(crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_visible_rows(
                    dg.cast(),
                    snap,
                    out,
                    cap as u16,
                ));
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_dv_stamp(
    rel: *mut c_void,
    blk: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let st = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_stamp(rel, blk);
                ptr::copy_nonoverlapping(
                    (&raw const st).cast::<u8>(),
                    out.cast::<u8>(),
                    core::mem::size_of::<CChainStamp>(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_dv_refresh_dirty(
    base: *mut c_void,
    pd: *mut CSiftPartDesc,
    ng: u32,
    dg_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *dg_out = 0;
        host_try_copy(
            || {
                let _ = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_refresh_desc(base, pd.cast());
                if (*pd).dv_blk != super::super::INVALID_BLOCK_NUMBER {
                    *dg_out = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_dirty_granules(
                        base,
                        pd.cast(),
                        ptr::null_mut(),
                        ng,
                        ptr::null_mut(),
                    );
                }
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6a_dv_stream_len(
    rel: *mut c_void,
    dv_blk: u32,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if dv_blk == super::super::INVALID_BLOCK_NUMBER {
            *len_out = 0;
            return SiftStatus::Ok;
        }
        host_try_copy(
            || {
                *len_out = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_stream_len(rel, dv_blk);
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_pending_dead_head(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    snap: *mut c_void,
    out: *mut *mut u64,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::f2d_storage_ffi::f2_root_ffi::sift_f2_pending_dead_head(
                    rel, part_id, head, snap, n_out,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_pdel_idx_chain(
    dead: *const u64,
    ndead: i32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_chain(
                    dead,
                    ndead,
                    ptr::null_mut(),
                )
                .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_pdel_idx_build(
    tids: *const u64,
    n: i32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_build(tids, n)
                    .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_pend_del_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let st =
                    crate::r3_f2_gp_ffi::del_ops_ffi::sift_pend_del_stamp(rel, part_id, head, 0);
                ptr::copy_nonoverlapping(
                    (&raw const st).cast::<u8>(),
                    out.cast::<u8>(),
                    core::mem::size_of::<CChainStamp>(),
                );
            },
            err,
        )
    }
}
