//! `SIFT_HOST_TRY`-guarded Rust-to-Rust bridges replacing the old temporary C
//! trampolines (`sift_pg_over_*`, `sift_pg_scan_*`, `sift_pg_v3_*`,
//! `sift_pg_w4_*`, `sift_pg_dims_*`, `sift_pg_slot_*`, `sift_pg_decode_*`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftGranuleDesc, CSiftManifestScopeRef};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SiftScopeDirtyC, SiftScopeMetaC, SiftScopePairMapC, SiftScopeReadMaskC,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::added_rows::CSiftF2ScopeAdded;
use super::super::cfg_structs::CF2sGranView;
use super::super::dims_p1_ffi::{CSiftDimCand, CSiftScopeDimPlan};
use super::super::list_meas_rt::CVariantExcSummary;
use super::super::map_cells::CSiftStrCell;
use super::super::over_core::{CSiftF2ScopeCell, CSiftF2sSink, CSiftMeasMask};
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_structs::{CScopeDvGran, CScopeHandle, CScopeParts, CScopeSlot};
use super::super::store_structs::{CGenMap, CScopeCursor, CScopeGranSource};
use super::super::w5a_structs::{CScopeRowsFull, CScopeSlotFull};
use super::super::w6_structs::{CFuseScope, CScopeStorageFull};
use super::leaves_a::{
    sift_pg_mcxt_create, sift_pg_mcxt_of, sift_pg_mcxt_switch, sift_pg_w5a_store_time_cols,
};
use super::leaves_b::sift_pg_part_open_desc;
use super::{F2ScopeArgs, host_try_copy, pg_a};

#[allow(unused_imports)]
use super::bridge_ops::*;

pub(crate) unsafe fn sift_pg_over_cached_slab_cells(
    p: *mut c_void,
    cslab_idx: u32,
    grp: *const *const CSiftF2ScopeAdded,
    cnt: i32,
    rows: *const CSiftF2ScopeAdded,
    leaves: *const i32,
    nl: i32,
    cells: *mut CSiftF2ScopeCell,
    out_cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let added = (*p.cast::<CScopeParts>())
                    .added
                    .cast::<super::super::w5a_structs::CScopeRowSetFull>();
                let cslab = (*added).cslabs.add(cslab_idx as usize);
                super::super::over_delta_rt::sift_f2s_cached_slab_cells(
                    p.cast(),
                    cslab,
                    grp.cast(),
                    cnt,
                    rows.cast(),
                    leaves,
                    nl,
                    cells.cast(),
                    out_cx,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_cx_ensure(
    p: *mut c_void,
    slot: *mut *mut c_void,
    name: *const i8,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*slot).is_null() {
            let mut cx: *mut c_void = ptr::null_mut();
            let st = sift_pg_mcxt_create(sift_pg_mcxt_of(p), name, false, &mut cx, err);
            if st != SiftStatus::Ok {
                return st;
            }
            *slot = cx;
        }
        *out = *slot;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_over_gcx_reset(
    p: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_pg_over_cx_ensure(
            p,
            &raw mut (*p.cast::<CScopeParts>()).gcx,
            c"sift scope granule".as_ptr(),
            &mut cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = cx;
    let st2 = unsafe { pg_a(10, &mut a, err) };
    unsafe { *out = cx };
    st2
}

/* ---- Scan / Build / Bridge / W4 / V3 / Pck2 Bridges ---- */

pub(crate) unsafe fn sift_pg_scan_parts_new(
    rel: *mut c_void,
    store: *mut c_void,
    heap: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    pm: *mut c_void,
    cap: i32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = super::super::ent_rt::sift_f2s_parts_new(
                    rel,
                    store,
                    heap,
                    cfg.cast(),
                    snap,
                    pm,
                    cap,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_parts_add(
    p: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u64,
    base: u32,
    ng: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out =
                    super::super::ent_rt::sift_f2s_parts_add(p.cast(), d, part_id, base, ng).cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_source(
    p: *mut c_void,
    out: *mut CScopeGranSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let src = super::super::ent_cb_rt::sift_f2s_source(p.cast());
                ptr::copy_nonoverlapping(
                    (&raw const src).cast::<u8>(),
                    out.cast::<u8>(),
                    core::mem::size_of::<CScopeGranSource>(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_granule_done(
    p: *mut c_void,
    s: *mut c_void,
    gi: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::build_rt::sift_f2s_granule_done(p.cast(), s.cast(), gi);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_sibling_preagg_open(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    cfg: *const c_void,
    excl_leaf: i32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = super::super::sibling_preagg_rt::sift_f2s_sibling_preagg_open(
                    heap,
                    rel,
                    store.cast(),
                    cfg.cast(),
                    excl_leaf,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_build_try_preagg(
    b: *mut c_void,
    src: *const CScopeGranSource,
    g: u32,
    ng: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = crate::f2a_cube_ffi::api_build::sift_scope_build_try_preagg_part(
                    b.cast(),
                    src.cast(),
                    g,
                    ng,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scan_build_on_granule(
    b: *mut c_void,
    src: *const CScopeGranSource,
    g: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2a_cube_ffi::api_core::sift_scope_build_on_granule(b.cast(), src.cast(), g);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_build_set_list_cube(
    b: *mut c_void,
    data: *const c_char,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2a_cube_ffi::api_build::sift_scope_build_set_list_cube(b.cast(), data, len);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_build_seed_strs(
    b: *mut c_void,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2a_cube_ffi::api_build::sift_scope_build_seed_strs(b.cast(), strs, lens, n);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_bridge_coverage(
    base: *mut c_void,
    ret: *const u64,
    nret: u32,
    live: *const CGenMap,
    nm: *const CGenMap,
    cov: *mut CGenMap,
    ur: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::bridge_rt::sift_f2s_bridge_coverage(
                    base, ret, nret, live, nm, cov, ur,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_meta_map(
    m: *const c_void,
    out: *mut CGenMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::cur_rt::sift_f2s_meta_map(m.cast(), out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_gen_map_init(
    gm: *mut CGenMap,
    cap: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::slot_rt::sift_f2s_gen_map_init(gm, cap);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scope_dirty_fast(
    meta: *const c_void,
    edits: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    dirty_out: *mut *mut SiftScopeDirtyC,
    nd_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *dirty_out = ptr::null_mut();
        *nd_out = 0;
        host_try_copy(
            || {
                *nd_out = crate::f2a_cube_ffi::api_io::sift_scope_dirty_fast(
                    meta.cast(),
                    edits,
                    members,
                    nm,
                    dirty_out,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_scope_open_raw(
    storage: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    excl_col: i32,
    overlay: bool,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    measures: CSiftMeasMask,
    dim_mask: u32,
    maps: *const c_void,
    span: CSiftScopeSpan,
    distinct: bool,
    complete_maps: bool,
    dim_bins: bool,
    out: *mut *mut CScopeHandle,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::open_rt::sift_f2s_scope_open(
                    storage.cast(),
                    ord,
                    snap,
                    excl_col,
                    overlay,
                    keys,
                    nkeys,
                    km,
                    measures,
                    dim_mask,
                    maps,
                    span,
                    distinct,
                    complete_maps,
                    dim_bins,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_close_reader(
    sc: *mut CScopeHandle,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::open_rt::sift_f2s_close_reader(sc);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_readiness(
    rel: *mut c_void,
    snap: *mut c_void,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::cur_rt::sift_f2s_readiness(rel, snap);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_cursor_part(
    scan: *mut super::super::list_meas_rt::CScopeCursor,
    i: u32,
    out: *mut *mut CScopeParts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::scope_storage_api::sift_f2s_cursor_part(scan.cast(), i).cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_granule_elems(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    want: *const bool,
    parent: i32,
    child: i32,
    out: *mut *mut CSiftStrCell,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::scope_cfg_api::sift_f2s_granule_elems(
                    rel, part, g, want, parent, child, n_out,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_slot_exc(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    out: *mut *const CVariantExcSummary,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::slot_rt::sift_f2s_slot_exc(p, s, n_out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_slot_zone_flags(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    leaf: i32,
    g: u32,
    flags_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *flags_out = super::super::slot_meta_rt::sift_f2s_slot_zone(p, s, leaf, g).flags;
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w4_slot_granule_cols(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
    rec_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *rec_out = super::super::slot_rt::sift_f2s_slot_granule_cols(p, s, g, want, gd_out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w5b_bridge_lookup<D>(
    p: *mut CScopeParts,
    part_gen: u64,
    out_desc: *mut D,
    part_id_out: *mut u64,
    old_descs: *mut D,
    nold_out: *mut u32,
    new_gens: *mut u64,
    new_sigs: *mut u64,
    nnew_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *found_out = super::super::bridge_rt::sift_f2s_bridge_lookup(
                    (*p).rel,
                    part_gen,
                    out_desc.cast(),
                    part_id_out,
                    old_descs.cast(),
                    nold_out,
                    new_gens,
                    new_sigs,
                    nnew_out,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w5b_bridge_deletes<D, B>(
    p: *mut CScopeParts,
    d: *const D,
    part_id: u64,
    sig: u64,
    dead: *mut B,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ok_out = super::super::bridge_rt::sift_f2s_bridge_deletes(
                    (*p).rel,
                    (*p).snap,
                    d.cast(),
                    part_id,
                    sig,
                    dead.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_build_one(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut c_void,
    out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::build_rt::sift_f2s_build_one(
                    heap,
                    rel,
                    store.cast(),
                    base.cast(),
                    mr.cast(),
                    snap,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_prebuilt_open(
    rel: *mut c_void,
    ord: i32,
    old: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        host_try_copy(
            || {
                *found_out = super::super::cur_rt::sift_f2s_prebuilt(rel, ord, old.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_spec_for_flip(
    rel: *mut c_void,
    store: *mut c_void,
    cfg: *mut c_void,
    old: *const c_void,
    snap: *mut c_void,
    gen_id: u64,
    spec: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::scope_open_rt::sift_f2s_cfg_rings_of(
                    cfg.cast(),
                    store.cast(),
                    old.cast(),
                );
                super::super::dims_rt::sift_f2s_dims_of(cfg.cast(), store.cast(), old.cast());
                super::super::build_rt::sift_f2s_spec_init(
                    rel,
                    store.cast(),
                    cfg.cast(),
                    snap,
                    gen_id,
                    spec.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_refresh_write(
    rel: *mut c_void,
    heap: *mut c_void,
    store: *mut c_void,
    cfg: *mut c_void,
    mr: *const c_void,
    snap: *mut c_void,
    old: *mut c_void,
    diff: *const CSiftF2PartDiff,
    ch: *mut c_void,
    pm: *mut SiftScopePairMapC,
    ref_out: *mut CSiftManifestScopeRef,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                let storage = CScopeStorageFull {
                    base: rel,
                    summaries: rel,
                    _pad0: 0,
                    build: ptr::null_mut(),
                    publication_cost: 0,
                };
                *ok_out = super::super::refresh_main_rt::sift_f2s_refresh_write(
                    &storage,
                    heap,
                    store.cast(),
                    cfg.cast(),
                    mr.cast(),
                    snap,
                    old.cast(),
                    diff.cast(),
                    ch.cast(),
                    pm,
                    ref_out,
                    ptr::null_mut(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_load_pairs(
    heap: *mut c_void,
    rel: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    km: *mut c_void,
    build_mode: bool,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = super::super::twohop_rt::sift_f2s_load_pairs(
                    heap,
                    rel,
                    cfg.cast(),
                    snap,
                    km,
                    build_mode,
                );
            },
            err,
        )
    }
}
