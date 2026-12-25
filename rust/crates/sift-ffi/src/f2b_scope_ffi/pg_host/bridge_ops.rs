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

/* ---- Slot / Decode / Storage-Cfg / Object / View / Dims Bridges ---- */

pub(crate) unsafe fn sift_pg_slot_dv_gran(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    out: *mut *const CScopeDvGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null();
        host_try_copy(
            || {
                *out = super::super::slot_meta_rt::sift_f2s_slot_dv(p.cast(), s.cast(), g);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_decode_rows_abs(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut CScopeRowsFull,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::ent_rt::sift_f2s_decode_rows(p.cast(), s.cast(), g, rows, n, true, r);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_decode_rows<R>(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::ent_rt::sift_f2s_decode_rows(
                    p.cast(),
                    s.cast(),
                    g,
                    rows,
                    n,
                    false,
                    r.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_decode_cols(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    at: *const u16,
    n: u32,
    need: u32,
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::ent_rt::sift_f2s_decode_cols(
                    p.cast(),
                    s.cast(),
                    g,
                    at,
                    n,
                    need,
                    r.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_storage_cfg_build(
    st: *const CSiftScopeStorage,
    store: *const c_void,
    ord: i32,
    cfg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::scope_open_rt::sift_f2s_storage_cfg(
                    st.cast(),
                    store.cast(),
                    ord,
                    cfg.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_scope_object_open(
    rel: *mut c_void,
    ord: i32,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::cur_rt::sift_f2s_object(rel, ord, m.cast(), flags);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_slot_phys_direct(
    p: *mut c_void,
    s: *mut c_void,
    leaf: i32,
    direct_only: bool,
    phys_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *phys_out = -1;
        let mut phys = -1i32;
        let st = host_try_copy(
            || {
                phys = super::super::slot_meta_rt::sift_f2s_slot_phys(p.cast(), s.cast(), leaf);
            },
            err,
        );
        if st == SiftStatus::Ok {
            let map = (*(s.cast::<CScopeSlotFull>())).map;
            let mut mode = 0i32;
            if direct_only && !map.is_null() {
                super::leaves_a::sift_pg_w5a_col_map_info(
                    map,
                    leaf,
                    ptr::null_mut(),
                    &mut mode,
                    ptr::null_mut(),
                );
            }
            *phys_out = if !direct_only || map.is_null() || mode == 0 {
                phys
            } else {
                -1
            };
        }
        st
    }
}

pub(crate) unsafe fn sift_pg_slot_leaf_exact(
    p: *mut c_void,
    s: *mut c_void,
    phys: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::slot_rt::sift_f2s_slot_leaf_exact(p.cast(), s.cast(), phys);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_view_open_project(
    gv: *mut CF2sGranView,
    p: *mut c_void,
    s: *mut c_void,
    gi: u32,
    want: *mut bool,
    mp: i32,
    ep: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::slot_rt::sift_f2s_view_open(
                    gv.cast(),
                    p.cast(),
                    s.cast(),
                    gi,
                    want,
                    false,
                    false,
                    mp,
                    ep,
                );
                super::super::slot_rt::sift_f2s_view_project_all(gv.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_dims_reset(
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::dims_rt::sift_f2s_dims_reset(cfg.cast(), spec.cast(), plan.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::scope_lineage_api::sift_f2s_dims_finalize(
                    raw.cast(),
                    nraw,
                    cfg.cast(),
                    spec.cast(),
                    plan.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_dims_hold_leaf(
    p: *mut c_void,
    leaf: i32,
    kind: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = if kind == 0 {
                    super::super::ent_rt::sift_f2s_leaf_direct(p.cast(), leaf)
                } else if kind == 1 {
                    super::super::dims_rt::sift_f2s_dim_leaf_exact_all(p.cast(), leaf)
                } else {
                    super::super::dims_rt::sift_f2s_dim_key_exists_selective(p.cast(), leaf)
                };
            },
            err,
        )
    }
}

/* ---- Overlay (`sift_pg_over_*`) Bridges ---- */

pub(crate) unsafe fn sift_pg_over_pairs_array(
    n: u64,
    width: usize,
    ptr_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ptr_out = super::super::twohop_rt::sift_f2s_pairs_array(n, width);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_key_runs(
    p: *mut c_void,
    a: *mut c_void,
    key: i64,
    nruns_out: *mut u32,
    runs_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *runs_out =
                    super::super::over_rt::sift_f2s_key_runs(p.cast(), a.cast(), key, nruns_out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_pairs_get(
    p: *mut c_void,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::ent_rt::sift_f2s_pairs(p.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_read_mask(
    p: *mut c_void,
    sp: *const CSiftScopeSpan,
    mask_out: *mut SiftScopeReadMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pp = &*p.cast::<CScopeParts>();
        sift_pg_w5a_read_mask(
            p.cast(),
            pp.meta,
            pp.fkeys,
            pp.nfkeys,
            pp.changed,
            pp.nchanged,
            sp,
            mask_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w5a_read_mask(
    p: *mut CScopeParts,
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::route_rt::sift_f2s_read_mask(
                    p, m, keys, nkeys, changed, nchanged, span, mask,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_slot_part(
    p: *mut c_void,
    s: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sl = &mut *s.cast::<CScopeSlot>();
        if sl.part.is_null() {
            let old = sift_pg_mcxt_switch(sift_pg_mcxt_of(p));
            let mut pt: *mut c_void = ptr::null_mut();
            let st = sift_pg_part_open_desc(
                (*p.cast::<CScopeParts>()).rel,
                (&raw const sl.d).cast(),
                sl.part_id as u32,
                &mut pt,
                err,
            );
            let _ = sift_pg_mcxt_switch(old);
            if st != SiftStatus::Ok {
                return st;
            }
            sl.part = pt;
        }
        *out = sl.part;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_over_slot_of(
    p: *mut c_void,
    gidx: u32,
    slot_out: *mut *mut c_void,
    g_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *slot_out = super::super::slot_rt::sift_f2s_slot_of(p.cast(), gidx, g_out).cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_slot_excl(
    p: *mut c_void,
    s: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::slot_meta_rt::sift_f2s_slot_excl(p.cast(), s.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_slot_gdir(
    p: *mut c_void,
    s: *mut c_void,
    out: *mut *const CSiftGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = super::super::slot_meta_rt::sift_f2s_slot_gdir(p.cast(), s.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_slot_dv(
    p: *mut c_void,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy: *const CScopeDvGran = ptr::null();
    unsafe { sift_pg_slot_dv_gran(p, s, 0, &mut dummy, err) }
}

pub(crate) unsafe fn sift_pg_over_dv_meta_excludes(
    p: *mut c_void,
    s: *mut c_void,
    sp: *const CSiftScopeSpan,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pp = &*p.cast::<CScopeParts>();
        let sl = &*s.cast::<CScopeSlot>();
        let span = &*sp;
        // SIFT_PART_DESC_DV_META = 1 << 4 = 16
        if span.all || (sl.d.section_flags & 16) == 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        if sl.d.dv_nrows == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        let sc = &*pp.sc;
        let mut tc0 = 0i32;
        let mut tc1 = 0i32;
        let mut tcol = 0i32;
        sift_pg_w5a_store_time_cols(pp.store.cast(), &mut tc0, &mut tc1, &mut tcol);
        if sl.d.col_delta_blk != INVALID_BLOCK_NUMBER || sc.time_leaf < 0 || tc0 - 1 != sc.time_leaf
        {
            *out = false;
            return SiftStatus::Ok;
        }
        if sl.d.dv_time_max < sl.d.dv_time_min {
            *out = true;
            return SiftStatus::Ok;
        }
        let scale = |v: i64, u: i64| -> i64 {
            if u <= 1 {
                v
            } else if v < i64::MIN / u {
                i64::MIN
            } else if v > i64::MAX / u {
                i64::MAX
            } else {
                v * u
            }
        };
        let lo = scale(sl.d.dv_time_min, sc.time_unit);
        let hi = scale(sl.d.dv_time_max, sc.time_unit);
        let meets = span.all || (hi >= span.lo && (span.hi_open || lo < span.hi));
        *out = !meets;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_over_granule_gone(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    rows: *mut *const u16,
    n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *n = super::super::slot_meta_rt::sift_f2s_granule_gone(p.cast(), s.cast(), g, rows);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_prime_slots(
    p: *mut c_void,
    a: i32,
    b: i32,
    m: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::over_rt::sift_f2s_prime_slots(p.cast(), a, b, m.cast(), true);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_owns_any_fkeys(
    p: *mut c_void,
    m: i64,
    owns: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let pp = &*p.cast::<CScopeParts>();
                *owns = super::super::ent_rt::sift_f2s_owns_any(p.cast(), m, pp.fkeys, pp.nfkeys);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_dv_delta_sink(
    p: *mut c_void,
    k: i64,
    sp: CSiftScopeSpan,
    sk: *mut CSiftF2sSink,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ok =
                    super::super::over_delta_rt::sift_f2s_dv_delta_sink(p.cast(), k, sp, sk.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_live_cube_lookup(
    p: *mut c_void,
    key: i64,
    month: i32,
    ue: bool,
    dist: bool,
    out: *mut c_void,
    have: *mut bool,
    hit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *hit = super::super::over_delta_rt::sift_f2s_live_cube_lookup(
                    p.cast(),
                    key,
                    month,
                    ue,
                    dist,
                    out.cast(),
                    have,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_live_cube_store(
    p: *mut c_void,
    key: i64,
    month: i32,
    ue: bool,
    dist: bool,
    cube: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::over_delta_rt::sift_f2s_live_cube_store(
                    p.cast(),
                    key,
                    month,
                    ue,
                    dist,
                    cube.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_rowset_new_room(
    p: *mut c_void,
    total: u32,
    rowset_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let a = super::super::over_rt::sift_f2s_rowset_new(p.cast(), false);
                super::super::over_rt::sift_f2s_rowset_room(a, total);
                *rowset_out = a.cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_over_rowset_append_rows<R>(
    rowset: *mut c_void,
    r: *const R,
    rows: *const u16,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = host_try_copy(
            || {
                super::super::over_rt::sift_f2s_rowset_room(rowset.cast(), n);
            },
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let rr = &*r.cast::<CScopeRowsFull>();
        for i in 0..n as usize {
            if rr.excluded.is_null() || *rr.excluded.add(i) == 0 {
                let row_id = *rows.add(i);
                let st2 = host_try_copy(
                    || {
                        super::super::over_rt::sift_f2s_rowset_append(
                            rowset.cast(),
                            r.cast(),
                            i as u32,
                            u32::from(row_id),
                        );
                    },
                    err,
                );
                if st2 != SiftStatus::Ok {
                    return st2;
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_over_rowset_finish(
    p: *mut c_void,
    rowset: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                super::super::over_rt::sift_f2s_rowset_finish(p.cast(), rowset.cast());
            },
            err,
        )
    }
}

#[allow(unused_imports)]
pub(crate) use super::bridge_ops_2::*;
#[allow(unused_imports)]
pub(crate) use super::bridge_ops_3::*;
