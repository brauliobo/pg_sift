pub mod scan;
pub mod v3;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopeReadMaskC};
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::CF2sGranView;
use crate::scope::store::dims::p1::{CSiftDimCand, CSiftScopeDimPlan};
use crate::scope::store::over::core::CSiftF2sSink;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_open_desc;
use crate::scope::store::pg::phase_stats::{
    sift_pg_mcxt_of, sift_pg_mcxt_switch, sift_pg_w5a_store_time_cols,
};
use crate::scope::store::scan_storage::CSiftScopeStorage;
use crate::scope::store::slot_abi::{CScopeRowsFull, CScopeSlotFull};
use crate::scope::store::structs::{CScopeDvGran, CScopeParts, CScopeSlot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
/* ---- Slot / Decode / Storage-Cfg / Object / View / Dims Bridges ---- */
pub(crate) unsafe fn sift_pg_slot_dv_gran(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    out: &mut *const CScopeDvGran,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null();
        host_try_copy(err, || {
            *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_dv(p, s.cast(), g)
        })
    }
}
pub(crate) unsafe fn sift_pg_decode_rows_abs(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut CScopeRowsFull,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::ent_rt::sift_f2s_decode_rows(p, s.cast(), g, rows, n, true, r);
        })
    }
}
pub(crate) unsafe fn sift_pg_over_decode_rows<R>(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut R,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::ent_rt::sift_f2s_decode_rows(
                p,
                s.cast(),
                g,
                rows,
                n,
                false,
                r.cast(),
            );
        })
    }
}
pub(crate) struct SiftPgDecodeColsArgs<'a0> {
    pub(crate) p: *mut c_void,
    pub(crate) s: *mut c_void,
    pub(crate) g: u32,
    pub(crate) at: *const u16,
    pub(crate) n: u32,
    pub(crate) need: u32,
    pub(crate) r: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_decode_cols(
    SiftPgDecodeColsArgs {
        p,
        s,
        g,
        at,
        n,
        need,
        r,
        err,
    }: SiftPgDecodeColsArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::ent_rt::sift_f2s_decode_cols(
                p.cast(),
                s.cast(),
                g,
                at,
                n,
                need,
                r.cast(),
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_storage_cfg_build(
    st: *const CSiftScopeStorage,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    cfg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::scope_open_rt::sift_f2s_storage_cfg(
                st,
                store.cast(),
                ord,
                cfg.cast(),
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_scope_object_open(
    rel: *mut HostRel,
    ord: i32,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_object(rel, ord, m.cast(), flags)
        })
    }
}
pub(crate) unsafe fn sift_pg_slot_phys_direct(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut CScopeSlotFull,
    leaf: i32,
    direct_only: bool,
    phys_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *phys_out = -1;
        let mut phys = -1i32;
        let st = host_try_copy(err, || {
            phys = crate::scope::store::slot_meta_rt::sift_f2s_slot_phys(p, s.cast(), leaf);
        });
        if st == SiftStatus::Ok {
            let map = (*(s)).map;
            let mut mode = 0i32;
            if direct_only && !map.is_null() {
                crate::scope::store::pg::phase_stats::sift_pg_w5a_col_map_info(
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
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    phys: i32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::slot_rt::sift_f2s_slot_leaf_exact(p, s.cast(), phys)
        })
    }
}
pub(crate) struct SiftPgViewOpenProjectArgs<'a0> {
    pub(crate) gv: *mut CF2sGranView,
    pub(crate) p: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) s: *mut c_void,
    pub(crate) gi: u32,
    pub(crate) want: *mut bool,
    pub(crate) mp: i32,
    pub(crate) ep: i32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_view_open_project(
    SiftPgViewOpenProjectArgs {
        gv,
        p,
        s,
        gi,
        want,
        mp,
        ep,
        err,
    }: SiftPgViewOpenProjectArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::slot_rt::sift_f2s_view_open(
                crate::scope::store::slot_rt::SiftF2sViewOpenArgs {
                    gv_ptr: gv.cast(),
                    p_ptr: p,
                    s_ptr: s.cast(),
                    g: gi,
                    want,
                    batch: false,
                    member_first: false,
                    member_phys: mp,
                    excl_phys: ep,
                },
            );
            crate::scope::store::slot_rt::sift_f2s_view_project_all(gv.cast());
        })
    }
}
pub(crate) unsafe fn sift_pg_dims_reset(
    cfg: *mut c_void,
    spec: *mut sift_abi::handles::SiftAggSpec,
    plan: *mut CSiftScopeDimPlan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::dims::rt::sift_f2s_dims_reset(cfg.cast(), spec.cast(), plan);
        })
    }
}
pub(crate) unsafe fn sift_pg_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut sift_abi::handles::SiftAggSpec,
    plan: *mut CSiftScopeDimPlan,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::lineage::api::sift_f2s_dims_finalize(
                raw, nraw, cfg, spec, plan,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_dims_hold_leaf(
    p: *mut c_void,
    leaf: i32,
    kind: i32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = if kind == 0 {
                crate::scope::store::ent_rt::sift_f2s_leaf_direct(p.cast(), leaf)
            } else if kind == 1 {
                crate::scope::store::dims::rt::sift_f2s_dim_leaf_exact_all(p.cast(), leaf)
            } else {
                crate::scope::store::dims::rt::sift_f2s_dim_key_exists_selective(p.cast(), leaf)
            };
        })
    }
}
/* ---- Overlay (`sift_pg_over_*`) Bridges ---- */
pub(crate) unsafe fn sift_pg_over_pairs_array(
    n: u64,
    width: usize,
    ptr_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *ptr_out = crate::scope::store::twohop_rt::sift_f2s_pairs_array(n, width)
        })
    }
}
pub(crate) unsafe fn sift_pg_over_key_runs(
    p: *mut crate::scope::store::structs::CScopeParts,
    a: *mut c_void,
    key: i64,
    nruns_out: *mut u32,
    runs_out: *mut *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *runs_out =
                crate::scope::store::over::rt::sift_f2s_key_runs(p, a.cast(), key, nruns_out)
        })
    }
}
pub(crate) unsafe fn sift_pg_over_pairs_get(
    p: *mut c_void,
    out: &mut *mut SiftScopePairMapC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::ent_rt::sift_f2s_pairs(p.cast())
        })
    }
}
pub(crate) unsafe fn sift_pg_over_read_mask(
    p: *mut CScopeParts,
    sp: *const CSiftScopeSpan,
    mask_out: &mut SiftScopeReadMaskC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pp = &*p;
        sift_pg_w5a_read_mask(SiftPgW5aReadMaskArgs {
            p,
            m: pp.meta,
            keys: pp.fkeys,
            nkeys: pp.nfkeys,
            changed: pp.changed,
            nchanged: pp.nchanged,
            span: sp,
            mask: mask_out,
            err,
        })
    }
}
pub(crate) struct SiftPgW5aReadMaskArgs<'a0> {
    pub(crate) p: *mut CScopeParts,
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) changed: *const i64,
    pub(crate) nchanged: u32,
    pub(crate) span: *const CSiftScopeSpan,
    pub(crate) mask: *mut SiftScopeReadMaskC,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_w5a_read_mask(
    SiftPgW5aReadMaskArgs {
        p,
        m,
        keys,
        nkeys,
        changed,
        nchanged,
        span,
        mask,
        err,
    }: SiftPgW5aReadMaskArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::route_rt::sift_f2s_read_mask(
                crate::scope::store::route_rt::SiftF2sReadMaskArgs {
                    p,
                    m,
                    keys,
                    nkeys,
                    changed,
                    nchanged,
                    span,
                    mask,
                },
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_over_slot_part(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut CScopeSlot,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sl = &mut *s;
        if sl.part.is_null() {
            let old = sift_pg_mcxt_switch(sift_pg_mcxt_of(p));
            let mut pt = ptr::null_mut();
            let st = sift_pg_part_open_desc(
                (*p).rel,
                (&raw const sl.d).cast(),
                sl.part_id as u32,
                &mut pt,
                err,
            );
            let _ = sift_pg_mcxt_switch(old);
            sift_pg_base::try_status!(st);
            sl.part = pt;
        }
        *out = sl.part;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_pg_over_slot_of(
    p: *mut crate::scope::store::structs::CScopeParts,
    gidx: u32,
    slot_out: &mut *mut c_void,
    g_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *slot_out = crate::scope::store::slot_rt::sift_f2s_slot_of(p, gidx, g_out).cast()
        })
    }
}
pub(crate) unsafe fn sift_pg_over_slot_excl(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_excl(p, s.cast())
        })
    }
}
pub(crate) unsafe fn sift_pg_over_slot_gdir(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    out: &mut *const CSiftGranuleDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_gdir(p, s.cast())
        })
    }
}
pub(crate) unsafe fn sift_pg_over_slot_dv(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = ptr::null();
    unsafe { sift_pg_slot_dv_gran(p, s, 0, &mut dummy, err) }
}
pub(crate) unsafe fn sift_pg_over_dv_meta_excludes(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    sp: &CSiftScopeSpan,
    out: &mut bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (pp, sl, span) = (&*p, &*s, &*sp);
        if span.all || (sl.d.section_flags & 16) == 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        if sl.d.dv_nrows == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        let sc = &*pp.sc;
        let (mut tc0, mut tc1, mut tcol) = (0i32, 0i32, 0i32);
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
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    rows: &mut *const u16,
    n: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *n = crate::scope::store::slot_meta_rt::sift_f2s_granule_gone(p, s.cast(), g, rows)
        })
    }
}
pub(crate) unsafe fn sift_pg_over_prime_slots(
    p: *mut crate::scope::store::structs::CScopeParts,
    a: i32,
    b: i32,
    m: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::over::rt::sift_f2s_prime_slots(p, a, b, m.cast(), true);
        })
    }
}
pub(crate) unsafe fn sift_pg_over_owns_any_fkeys(
    p: *mut CScopeParts,
    m: i64,
    owns: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            let pp = &*p;
            *owns = crate::scope::store::ent_rt::sift_f2s_owns_any(p, m, pp.fkeys, pp.nfkeys);
        })
    }
}
pub(crate) unsafe fn sift_pg_over_dv_delta_sink(
    p: *mut crate::scope::store::structs::CScopeParts,
    k: i64,
    sp: CSiftScopeSpan,
    sk: *mut CSiftF2sSink,
    ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *ok = crate::scope::store::over::delta_rt::sift_f2s_dv_delta_sink(p, k, sp, sk.cast())
        })
    }
}
pub(crate) struct SiftPgOverLiveCubeLookupArgs<'a0, 'a1, 'a2> {
    pub(crate) p: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) key: i64,
    pub(crate) month: i32,
    pub(crate) ue: bool,
    pub(crate) dist: bool,
    pub(crate) out: *mut c_void,
    pub(crate) have: &'a0 mut bool,
    pub(crate) hit: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_over_live_cube_lookup(
    SiftPgOverLiveCubeLookupArgs {
        p,
        key,
        month,
        ue,
        dist,
        out,
        have,
        hit,
        err,
    }: SiftPgOverLiveCubeLookupArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *hit = crate::scope::store::over::delta_rt::sift_f2s_live_cube_lookup(
                p,
                key,
                month,
                ue,
                dist,
                out.cast(),
                have,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_over_live_cube_store(
    p: *mut crate::scope::store::structs::CScopeParts,
    key: i64,
    month: i32,
    ue: bool,
    dist: bool,
    cube: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::over::delta_rt::sift_f2s_live_cube_store(
                p,
                key,
                month,
                ue,
                dist,
                cube.cast(),
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_over_rowset_new_room(
    p: *mut crate::scope::store::structs::CScopeParts,
    total: u32,
    rowset_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            let a = crate::scope::store::over::rt::sift_f2s_rowset_new(p, false);
            crate::scope::store::over::rt::sift_f2s_rowset_room(a, total);
            *rowset_out = a.cast();
        })
    }
}
pub(crate) unsafe fn sift_pg_over_rowset_append_rows<R>(
    rowset: *mut c_void,
    r: *const R,
    rows: *const u16,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(host_try_copy(err, || {
            crate::scope::store::over::rt::sift_f2s_rowset_room(rowset.cast(), n);
        }));
        let rr = &*r.cast::<CScopeRowsFull>();
        for i in 0..n as usize {
            if rr.excluded.is_null() || *rr.excluded.add(i) == 0 {
                let row_id = *rows.add(i);
                crate::try_status!(host_try_copy(err, || {
                    crate::scope::store::over::rt::sift_f2s_rowset_append(
                        rowset.cast(),
                        r.cast(),
                        i as u32,
                        u32::from(row_id),
                    );
                }));
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_pg_over_rowset_finish(
    p: *mut crate::scope::store::structs::CScopeParts,
    rowset: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::over::rt::sift_f2s_rowset_finish(p, rowset.cast());
        })
    }
}
pub(crate) use crate::scope::store::pg::bridge::scan::*;
pub(crate) use crate::scope::store::pg::bridge::v3::*;
