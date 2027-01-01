pub mod scan;
pub mod v3;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopeReadMaskC};
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::CF2sGranView;
use crate::scope::store::ent_rt::{SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, decode_sel};
use crate::scope::store::list::lineage::opt_some_slice;
use crate::scope::store::over::core::CSiftF2sSink;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_open_desc;
use crate::scope::store::pg::phase_stats::sift_pg_w5a_store_time_cols;
use crate::scope::store::scan_storage::CSiftScopeStorage;
use crate::scope::store::slot_abi::SiftScopeRowsFullC;
use crate::scope::store::structs::{CScopeDvGran, CScopeParts, CScopeSlot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftStatus};
/* ---- Slot / Decode / Storage-Cfg / Object / View / Dims Bridges ---- */
#[inline]
pub(crate) unsafe fn sift_pg_slot_dv_gran(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    out: &mut *const CScopeDvGran,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null();
        crate::scope::store::pg::pg_try_copy(|| *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_dv(p, s, g))
    }
}
#[inline]
unsafe fn decode_cols_pg(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    at: *const u16,
    n: u32,
    need: u32,
    r: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            decode_sel(
                p,
                s,
                g,
                opt_some_slice(sift_pg_base::guard::some_slice(at, n as usize)),
                need,
                0,
                &mut *r.cast(),
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_decode_rows_abs(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> {
    unsafe { decode_cols_pg(p, s, g, rows, n, SIFT_F2S_NEED_MEMBER, r.cast()) }
}
pub(crate) unsafe fn sift_pg_over_decode_rows<R>(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    rows: *const u16,
    n: u32,
    r: *mut R,
) -> Result<(), sift_host::SiftError> {
    unsafe { decode_cols_pg(p, s, g, rows, n, SIFT_F2S_NEED_ALL, r.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_pg_decode_cols(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    at: *const u16,
    n: u32,
    need: u32,
    r: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { decode_cols_pg(p, s, g, at, n, need, r) }
}
#[inline]
pub(crate) unsafe fn sift_pg_storage_cfg_build(
    st: *const CSiftScopeStorage,
    store: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    cfg: *mut crate::scope::store::cfg::structs::CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::open::sift_f2s_storage_cfg(st, store.cast(), ord, cfg.cast());
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_scope_object_open(
    rel: &HostRel,
    ord: i32,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_object(rel, ord, &mut *m.cast(), flags)
        })
    }
}
pub(crate) unsafe fn sift_pg_slot_phys_direct(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    leaf: i32,
    direct_only: bool,
    phys_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *phys_out = -1;
        let mut phys = -1i32;
        let st = host_try_copy(err, || {
            phys = crate::scope::store::slot_meta_rt::sift_f2s_slot_phys(p, s, leaf);
        });
        if st == SiftStatus::Ok {
            let map = s.map.get();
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
            *phys_out = if !direct_only || map.is_null() || mode == 0 { phys } else { -1 };
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn sift_pg_slot_leaf_exact(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    phys: i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::scope::store::slot_rt::sift_f2s_slot_leaf_exact(p, s, phys)
        })
    }
}
pub(crate) unsafe fn sift_pg_view_open_project(
    gv: *mut CF2sGranView,
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    gi: u32,
    want: *mut bool,
    mp: i32,
    ep: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::slot_rt::sift_f2s_view_open(gv.cast(), p, s, gi, want, false, false, mp, ep);
            crate::scope::store::slot_rt::sift_f2s_view_project_all(
                &mut *gv.cast::<crate::scope::store::slot_abi::CGranViewWrap>(),
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_dims_hold_leaf(
    p: &crate::scope::store::structs::CScopeParts,
    leaf: i32,
    kind: i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = if kind == 0 {
                crate::scope::store::ent_rt::sift_f2s_leaf_direct(p, leaf)
            } else if kind == 1 {
                crate::scope::store::dims::rt::sift_f2s_dim_leaf_exact_all(p, leaf)
            } else {
                crate::scope::store::dims::rt::sift_f2s_dim_key_exists_selective(p, leaf)
            };
        })
    }
}
/* ---- Overlay (`sift_pg_over_*`) Bridges ---- */
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_over_pairs_array(n: u64, width: usize, ptr_out: &mut *mut c_void) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *ptr_out = crate::scope::store::twohop_rt::sift_f2s_pairs_array(n, width) });
    pub(crate) sift_pg_over_pairs_get(p: &crate::scope::store::structs::CScopeParts, out: &mut *mut SiftScopePairMapC) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::scope::store::ent_rt::sift_f2s_pairs(p) });
}
#[inline]
pub(crate) unsafe fn sift_pg_over_read_mask(
    p: &CScopeParts,
    sp: &CSiftScopeSpan,
    mask_out: &mut SiftScopeReadMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_w5a_read_mask(p, p.meta, p.keys.as_ptr(), p.keys.count(), p.changed, p.nchanged, sp, mask_out) }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_read_mask(
    p: &CScopeParts,
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::route_rt::sift_f2s_read_mask(p, &*m, keys, nkeys, changed, nchanged, span, &mut *mask);
        })
    }
}
pub(crate) unsafe fn sift_pg_over_slot_part(
    p: &crate::scope::store::structs::CScopeParts,
    sl: &CScopeSlot,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sl.part.get().is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            let mut pt = ptr::null_mut();
            let st = sift_pg_part_open_desc(p.rel, (&raw const sl.d).cast(), sl.part_id as u32, &mut pt);
            drop(_mcxt);
            st?;
            sl.part.set(pt);
        }
        *out = sl.part.get();
        Ok(())
    }
}
pub(crate) unsafe fn sift_pg_over_slot_of<'a>(
    p: &'a CScopeParts,
    gidx: u32,
    g: &mut u32,
) -> Result<&'a CScopeSlot, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::scope::store::slot_rt::sift_f2s_slot_of(p, gidx, g)) }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_over_slot_excl(p: &crate::scope::store::structs::CScopeParts, s: &CScopeSlot, out: &mut bool) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_excl(p, s) });
    pub(crate) sift_pg_over_slot_gdir(p: &crate::scope::store::structs::CScopeParts, s: &CScopeSlot, out: &mut *const CSiftGranuleDesc) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::scope::store::slot_meta_rt::sift_f2s_slot_gdir(p, s) });
}
#[inline]
pub(crate) unsafe fn sift_pg_over_slot_dv(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut dummy = ptr::null();
        sift_pg_slot_dv_gran(p, s, 0, &mut dummy)
    }
}
pub(crate) unsafe fn sift_pg_over_dv_meta_excludes(
    p: &CScopeParts,
    s: &CScopeSlot,
    sp: &CSiftScopeSpan,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pp, sl, span) = (p, s, &*sp);
        if span.all || (sl.d.section_flags & 16) == 0 {
            *out = false;
            return Ok(());
        }
        if sl.d.dv_nrows == 0 {
            *out = true;
            return Ok(());
        }
        let sc = pp.cfg();
        let (mut tc0, mut tc1, mut tcol) = (0i32, 0i32, 0i32);
        sift_pg_w5a_store_time_cols(pp.store_ptr().cast(), &mut tc0, &mut tc1, &mut tcol);
        if sl.d.col_delta_blk != INVALID_BLOCK_NUMBER || sc.time_leaf < 0 || tc0 - 1 != sc.time_leaf {
            *out = false;
            return Ok(());
        }
        if sl.d.dv_time_max < sl.d.dv_time_min {
            *out = true;
            return Ok(());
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
        Ok(())
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_over_granule_gone(p: &crate::scope::store::structs::CScopeParts, s: &CScopeSlot, g: u32, rows: &mut *const u16, n: *mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *n = crate::scope::store::slot_meta_rt::sift_f2s_granule_gone(p, s, g, rows) });
}
#[inline]
pub(crate) unsafe fn sift_pg_over_prime_slots(
    p: &crate::scope::store::structs::CScopeParts,
    a: i32,
    b: i32,
    m: *const SiftScopeReadMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::over::rt::sift_f2s_prime_slots(p, a, b, m.cast(), true);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_over_owns_any_fkeys(
    p: &CScopeParts,
    m: i64,
    owns: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *owns = crate::scope::store::ent_rt::sift_f2s_owns_any(p, m);
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_over_dv_delta_sink(p: &crate::scope::store::structs::CScopeParts, k: i64, sp: CSiftScopeSpan, sk: *mut CSiftF2sSink, ok: *mut bool) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *ok = crate::scope::store::over::delta_rt::sift_f2s_dv_delta_sink(p, k, sp, &mut *sk) });
    pub(crate) sift_pg_over_live_cube_lookup(p: &crate::scope::store::structs::CScopeParts, key: i64, month: i32, ue: bool, dist: bool, out: *mut c_void, have: &mut bool, hit: &mut bool) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *hit = crate::scope::store::over::delta_rt::sift_f2s_live_cube_lookup(p, key, month, ue, dist, &mut *out.cast(), have,) });
}
#[inline]
pub(crate) unsafe fn sift_pg_over_live_cube_store(
    p: &crate::scope::store::structs::CScopeParts,
    key: i64,
    month: i32,
    ue: bool,
    dist: bool,
    cube: *const crate::cube::abi::SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::over::delta_rt::sift_f2s_live_cube_store(
                p,
                key,
                month,
                ue,
                dist,
                cube.cast::<crate::cube::abi::SiftScopeCubeAccC>().as_ref(),
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_over_rowset_new_room(
    p: &crate::scope::store::structs::CScopeParts,
    total: u32,
) -> Result<*mut c_void, sift_host::SiftError> {
    let mut rowset = core::ptr::null_mut();
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let a = crate::scope::store::over::rt::sift_f2s_rowset_new(p, false);
            crate::scope::store::over::rt::sift_f2s_rowset_room(&mut *a, p.cfg(), total);
            rowset = a.cast();
        })
    }?;
    Ok(rowset)
}
pub(crate) unsafe fn sift_pg_over_rowset_append_rows<R>(
    p: &crate::scope::store::structs::CScopeParts,
    rowset: *mut c_void,
    r: *const R,
    rows: *const u16,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::over::rt::sift_f2s_rowset_room(&mut *rowset.cast(), p.cfg(), n);
        })?;
        let rr = &*r.cast::<SiftScopeRowsFullC>();
        let rows_s = sift_pg_base::guard::opt_slice(rows, n as usize);
        for i in 0..n as usize {
            if rr.excluded.is_null() || *rr.excluded.add(i) == 0 {
                let row_id = rows_s[i];
                crate::scope::store::pg::pg_try_copy(|| {
                    crate::scope::store::over::rt::sift_f2s_rowset_append(
                        &mut *rowset.cast(),
                        p.cfg(),
                        &*r.cast(),
                        i as u32,
                        u32::from(row_id),
                    );
                })?;
            }
        }
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_over_rowset_finish(
    p: &crate::scope::store::structs::CScopeParts,
    rowset: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::over::rt::sift_f2s_rowset_finish(p, &mut *rowset.cast());
        })
    }
}
pub(crate) use crate::scope::store::pg::bridge::scan::*;
pub(crate) use crate::scope::store::pg::bridge::v3::*;
