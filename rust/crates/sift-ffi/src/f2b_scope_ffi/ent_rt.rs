//! Pure-Rust entity-part initialization, granule decoder, and leaf shape/exact
//! runtime (replaces part 1 of `src/col/f2/scope/ent.c`).

#![allow(private_interfaces)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftStatus;

use crate::c_host::sift_host_alloc;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::f2a_cube_ffi::abi::{SiftScopeNeedMaskC, SiftScopePairMapC};
use crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_owns_key;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::absorb_rt::sift_f2s_patch_counted;
use super::cfg_structs::{
    CChunkRef, CGranuleView, CScopeCfgFull, base_measures_of, sift_pg_granule_f8,
    sift_pg_granule_ints, sift_pg_store_is_table,
};
use super::delta_rt::sift_pg_mcxt_of;
use super::dims_decode_rt::{sift_f2s_dims_decode, sift_f2s_dims_want};
use super::dims_ent_slot_ffi::{
    CLeafShapeAcc, sift_rs_f2b_has_u16_row, sift_rs_f2b_leaf_shape_step,
    sift_rs_f2b_rewrite_overflow_nulls, sift_rs_f2b_scale_i64_inplace,
};
use super::dims_slot_ent_ffi::{
    F2bDecodeSelInC, F2bDecodeSelPlanC, sift_rs_f2b_invert_nulls, sift_rs_f2b_plan_decode_sel,
    sift_rs_f2b_project_want_base,
};
use super::ent_cb_rt::ent_owns_count;
use super::list_decode_rt::sift_f2s_lists_decode;
use super::list_meas_rt::{sift_f2s_lists_want, sift_pg_w4_granule_tags};
use super::over_core::CSiftMeasMask;
#[cfg(feature = "testing")]
use super::pair_pages_rt::CPairProbe;
use super::pg_leaf::{sift_pg_invariant_fail, sift_pg_mcxt_switch};
use super::scope_caches::CSiftScopeSpan;
use super::scope_cfg_api::{
    sift_f2s_maps_want, sift_f2s_predicate_filter, sift_f2s_predicate_init,
};
use super::scope_ops_api::{sift_f2s_exclude_absorbed, sift_f2s_maps_decode, sift_f2s_mem_ints};
use super::scope_storage_api::sift_f2s_object_pairs;
use super::scope_structs::{CScopeParts, CScopeSlot};
use super::slot_meta_rt::{sift_f2s_slot_gdir, sift_f2s_slot_phys, sift_f2s_slot_zone};
use super::slot_rt::{
    sift_f2s_em_needed, sift_f2s_members_any_owned, sift_f2s_slot_leaf_exact, sift_f2s_view_open,
    sift_f2s_view_project_all, sift_f2s_view_project_member,
};
use super::store_structs::CSiftPart;
use super::v3_rt::sift_pg_v3_load_pairs;
use super::w5a_structs::{
    CGranViewWrap, CScopeExcl, CScopeRowsFull, CScopeSlotFull, OFF_PARTS_BATCH_SLOT,
    OFF_PARTS_DEC_SLOT, OFF_PARTS_HAS_MEM_GIDX, OFF_PARTS_MEM_GIDX, OFF_PARTS_MEM_NULLS,
    OFF_PARTS_MEM_VALS, OFF_PARTS_XCACHE, parts_field, sift_pg_phase_visit_w5a,
    sift_pg_w5a_col_map_info, sift_pg_w5a_granule_point_f8, sift_pg_w5a_granule_point_ints,
    sift_pg_w5a_latest_snap, sift_pg_w5a_note_decoded, sift_pg_w5a_proj_em_inc, slot_part_open,
};

const SIFT_F2S_EXCL_SLOTS: usize = 16;
pub(crate) const SIFT_F2S_NEED_MEMBER: u32 = 1;
pub(crate) const SIFT_F2S_NEED_TIME: u32 = 2;
pub(crate) const SIFT_F2S_NEED_DIMS: u32 = 4;
pub(crate) const SIFT_F2S_NEED_MEAS: u32 = 8;
pub(crate) const SIFT_F2S_NEED_ALL: u32 = 0x0f;
pub(crate) const DEC_BATCH: u32 = 1;
pub(crate) const DEC_MEMBER_FIRST: u32 = 2;
pub(crate) const DEC_REUSE_MEMBER: u32 = 4;
const SIFT_CHUNK_HAS_OVERFLOW: u16 = 16;
const SIFT_CMAP_DIRECT: i32 = 0;

/// Replaces `sift_f2s_parts_new` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_new(
    rel: *mut c_void,
    store: *mut c_void,
    heap: *mut c_void,
    sc: *const CScopeCfgFull,
    snap: *mut c_void,
    pm: *mut c_void,
    nparts: i32,
) -> *mut CScopeParts {
    let mut p_ptr: *mut CScopeParts = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            let p_raw = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CScopeParts>(),
                0,
                true,
                eb,
            );
            let s_raw = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (nparts.max(1) as usize) * size_of::<CScopeSlot>(),
                0,
                false,
                eb,
            );
            if p_raw.is_null() || s_raw.is_null() {
                return SiftStatus::ErrOom;
            }
            p_ptr = p_raw.cast();
            let p = &mut *p_ptr;
            p.excl_leaf = -1;
            p.gone_span = CSiftScopeSpan {
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
                pad: [0; 6],
            };
            p.added_span = CSiftScopeSpan {
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
                pad: [0; 6],
            };
            p.need = SiftScopeNeedMaskC {
                meas_mask: SiftMeasMaskC {
                    w: [u64::MAX, u64::MAX],
                },
                dim_mask: u32::MAX,
                map_mask: SiftMeasMaskC {
                    w: [u64::MAX, u64::MAX],
                },
                rollup_mask: u16::MAX,
                dset_mask: u8::MAX,
                distinct: true,
                dim_bins: true,
                ..core::mem::zeroed()
            };
            p.s = s_raw.cast();
            p.cap = nparts;
            p.rel = rel;
            p.store = store;
            p.heap = heap;
            p.sc = sc.cast();
            p.snap = snap;
            p.pm = pm;
            *parts_field::<i32>(p_ptr, OFF_PARTS_DEC_SLOT) = -1;
            *parts_field::<i32>(p_ptr, OFF_PARTS_BATCH_SLOT) = -1;
            let xcache = parts_field::<CScopeExcl>(p_ptr, OFF_PARTS_XCACHE);
            for i in 0..SIFT_F2S_EXCL_SLOTS {
                (*xcache.add(i)).slot = -1;
            }
            SiftStatus::Ok
        });
        (*p_ptr).predicate = sift_f2s_predicate_init(p_ptr.cast());
    }
    p_ptr
}

pub(crate) unsafe fn parts_pairs(p_ptr: *mut CScopeParts) -> *mut SiftScopePairMapC {
    let p = unsafe { &mut *p_ptr };
    if p.pm.is_null() && p.pair_gen != 0 {
        p.pm = unsafe { sift_f2s_object_pairs(p_ptr.cast()) };
    }
    if p.pm.is_null() {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
        let owner = if !sc.owner.is_null() { sc.owner } else { p.rel };
        let mut out_pm: *mut SiftScopePairMapC = ptr::null_mut();
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let mut snap = p.snap;
                if snap.is_null() {
                    let rs = sift_pg_w5a_latest_snap(&mut snap, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                sift_pg_v3_load_pairs(
                    p.heap,
                    owner,
                    p.sc.cast(),
                    snap,
                    p.km,
                    false,
                    &mut out_pm,
                    eb,
                )
            });
            let _ = sift_pg_mcxt_switch(old);
        }
        p.pm = out_pm.cast();
    }
    p.pm.cast()
}

/// Replaces `sift_f2s_pairs` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pairs(p: *mut CScopeParts) -> *mut SiftScopePairMapC {
    unsafe { parts_pairs(p) }
}

/// Replaces `sift_f2s_parts_add` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_add(
    p_ptr: *mut CScopeParts,
    d: *const CSiftPartDesc,
    part_id: u64,
    base: u32,
    ng: u32,
) -> *mut CScopeSlot {
    let p = unsafe { &mut *p_ptr };
    if p.n >= p.cap {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_invariant_fail(c"scope parts overflow".as_ptr(), eb)
            })
        };
    }
    let idx = p.n as usize;
    p.n += 1;
    let s = unsafe { p.s.add(idx) };
    unsafe {
        ptr::write_bytes(s, 0, 1);
        (*s).part_gen = (*d).part_gen;
        (*s).part_id = part_id;
        (*s).d = *d;
        (*s).base = base;
        (*s).ng = ng;
    }
    s
}

#[derive(Copy, Clone)]
struct RowSel {
    at: *const u16,
    n: u32,
}

unsafe fn col_decode_num<T>(
    sel: RowSel,
    nulls: &mut *const u8,
    f: impl FnOnce(*mut T, *mut bool, *mut sift_abi::SiftErrBuf) -> SiftStatus,
) -> *const T {
    let (mut o, mut nl) = (ptr::null_mut::<T>(), ptr::null_mut::<bool>());
    let cap = sel.n.max(1) as usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            o = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                cap * size_of::<T>(),
                0,
                false,
                eb,
            )
            .cast();
            nl = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), cap, 0, false, eb).cast();
            if o.is_null() || nl.is_null() {
                return SiftStatus::ErrOom;
            }
            f(o, nl, eb)
        });
    }
    *nulls = nl.cast();
    o
}

unsafe fn col_ints(
    v: *const CGranuleView,
    leaf: i32,
    sel: RowSel,
    nulls: &mut *const u8,
) -> *const i64 {
    unsafe {
        col_decode_num(sel, nulls, |o, nl, eb| {
            if !sel.at.is_null() {
                sift_pg_w5a_granule_point_ints(v, leaf, sel.at, sel.n as u16, o, nl, eb)
            } else {
                sift_pg_granule_ints(v, leaf, o, nl, eb)
            }
        })
    }
}

unsafe fn col_f8(
    v: *const CGranuleView,
    leaf: i32,
    sel: RowSel,
    nulls: &mut *const u8,
) -> *const c_void {
    unsafe {
        col_decode_num::<f64>(sel, nulls, |o, nl, eb| {
            if !sel.at.is_null() {
                sift_pg_w5a_granule_point_f8(v, leaf, sel.at, sel.n as u16, o, nl, eb)
            } else {
                sift_pg_granule_f8(v, leaf, o, nl, eb)
            }
        })
        .cast()
    }
}

unsafe fn scaled_ints(
    v: *const CGranuleView,
    leaf: i32,
    sel: RowSel,
    unit: i64,
    nulls: &mut *const u8,
) -> *const i64 {
    let t = unsafe { col_ints(v, leaf, sel, nulls) }.cast_mut();
    unsafe { sift_rs_f2b_scale_i64_inplace(t, sel.n, unit) };
    t
}

unsafe fn phys_cfg(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> CScopeCfgFull {
    let mut c: CScopeCfgFull = unsafe { ptr::read((*p_ptr).sc.cast::<CScopeCfgFull>()) };
    c.member_leaf = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, c.member_leaf) };
    if c.time_leaf >= 0 {
        c.time_leaf = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, c.time_leaf) };
    }
    for q in 1..(c.nrings.max(0) as usize).min(4) {
        c.ring_leaf[q - 1] = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, c.ring_leaf[q - 1]) };
    }
    for d in 0..usize::from(c.shape.ndims).min(8) {
        c.dim_leaf[d] = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, c.dim_leaf[d]) };
    }
    for m in 0..unsafe { base_measures_of(&c) }.max(0) as usize {
        c.meas_leaf[m] = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, c.meas_leaf[m]) };
    }
    c
}

/// Replaces `sift_f2s_project_want` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_project_want(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    sc_ptr: *const CScopeCfgFull,
    mask: SiftScopeNeedMaskC,
    need: u32,
    want_extra: u8,
    excl_phys: i32,
    want: *mut bool,
) {
    unsafe { sift_pg_phase_visit_w5a(8) };
    let sc = unsafe { &*sc_ptr };
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    let ncols = u32::from(unsafe { (*part.cast::<CSiftPart>()).hdr.ncols });
    unsafe {
        sift_rs_f2b_project_want_base(
            want,
            ncols,
            sc.member_leaf,
            sc.time_leaf,
            excl_phys,
            (need & SIFT_F2S_NEED_MEMBER) != 0,
            (need & SIFT_F2S_NEED_TIME) != 0,
            (need & SIFT_F2S_NEED_MEAS) != 0,
            mask.meas_mask,
            sc.meas_leaf.as_ptr(),
            base_measures_of(sc).max(0) as u32,
            sc.ring_leaf.as_ptr(),
            (sc.nrings - 1).max(0) as u32,
            want_extra,
        );
        if (need & SIFT_F2S_NEED_DIMS) != 0 {
            sift_f2s_dims_want(p_ptr, s_ptr, mask.dim_mask, want);
        }
        if (need & SIFT_F2S_NEED_MEAS) != 0 {
            let mm = CSiftMeasMask { w: mask.map_mask.w };
            sift_f2s_maps_want(p_ptr.cast(), s_ptr.cast(), mm, want);
            sift_f2s_lists_want(p_ptr, s_ptr, mm, want);
        }
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn with_probe_quiet<R>(p: &CScopeParts, f: impl FnOnce() -> R) -> R {
    let pr = if !p.pm.is_null() {
        unsafe {
            (*p.pm.cast::<SiftScopePairMapC>())
                .probe
                .cast::<CPairProbe>()
        }
    } else {
        ptr::null_mut()
    };
    let saved = if !pr.is_null() {
        let q = unsafe { (*pr).quiet };
        unsafe { (*pr).quiet = true };
        q
    } else {
        false
    };
    let r = f();
    if !pr.is_null() {
        unsafe { (*pr).quiet = saved };
    }
    r
}

unsafe fn decode_member_col(
    sc: &CScopeCfgFull,
    v: *const CGranuleView,
    sel: RowSel,
    nulls: &mut *const u8,
) -> *const i64 {
    if !sc.mem.is_null() {
        unsafe {
            sift_f2s_mem_ints(
                sc.mem.cast(),
                v.cast(),
                sc.member_leaf,
                sel.at,
                sel.n,
                nulls,
            )
        }
    } else {
        unsafe { col_ints(v, sc.member_leaf, sel, nulls) }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_sel(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    at: *const u16,
    nat: u32,
    need: u32,
    dflags: u32,
    r_ptr: *mut CScopeRowsFull,
) {
    unsafe { sift_pg_phase_visit_w5a(9) };
    let p = unsafe { &*p_ptr };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let ph = unsafe { phys_cfg(p_ptr, s_ptr) };
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    let ncols = unsafe { (*part.cast::<CSiftPart>()).hdr.ncols } as usize;
    let mut want = vec![false; ncols.max(1)];
    let want_extra = unsafe { (*r_ptr).want_extra };
    let mask = if unsafe { (*r_ptr).has_need } {
        unsafe { (*r_ptr).need }
    } else {
        p.need
    };
    let em_needed = unsafe { sift_f2s_em_needed(p_ptr) };
    let din = F2bDecodeSelInC {
        need,
        dflags,
        excl_leaf: p.excl_leaf,
        g,
        phys_first: s.phys_first,
        base: s.base,
        mem_gidx: unsafe { *parts_field::<u32>(p_ptr, OFF_PARTS_MEM_GIDX) },
        dset_filter_meas: ph.dset_filter_meas as i16,
        ndsets: ph.shape.ndsets,
        has_at: !at.is_null(),
        r_want_filter: unsafe { (*r_ptr).want_filter },
        em_needed,
        has_mem_gidx: unsafe { *parts_field::<bool>(p_ptr, OFF_PARTS_HAS_MEM_GIDX) },
        has_pm: !p.pm.is_null(),
        has_mem_codec: !ph.mem.is_null(),
        pad: [0; 3],
        meas_mask: mask.meas_mask,
        map_mask: mask.map_mask,
    };
    let mut dp: F2bDecodeSelPlanC = unsafe { core::mem::zeroed() };
    unsafe { sift_rs_f2b_plan_decode_sel(&din, &mut dp) };
    let excl_phys = if dp.want_filter {
        unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, p.excl_leaf) }
    } else {
        -1
    };
    unsafe {
        sift_pg_phase_visit_w5a(10);
        sift_f2s_project_want(
            p_ptr,
            s_ptr,
            &ph,
            mask,
            dp.project_need,
            want_extra,
            excl_phys,
            want.as_mut_ptr(),
        );
    }
    let mut gv: CGranViewWrap = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s_view_open(
            &mut gv,
            p_ptr,
            s_ptr,
            g,
            want.as_mut_ptr(),
            dp.batch,
            dp.member_first,
            if dp.reuse { -1 } else { ph.member_leaf },
            excl_phys,
        );
    }
    let sel = RowSel {
        at,
        n: if !at.is_null() {
            nat
        } else {
            u32::from(gv.gd.nrows)
        },
    };
    unsafe { ptr::write_bytes(r_ptr, 0, 1) };
    let r = unsafe { &mut *r_ptr };
    r.n = sel.n;
    r.want_extra = want_extra;
    r.want_filter = dp.want_filter;
    r.dset_filter_meas_p1 = dp.dset_p1;
    if dp.reuse {
        r.member = unsafe { *parts_field::<*const i64>(p_ptr, OFF_PARTS_MEM_VALS) };
        r.member_null = unsafe { *parts_field::<*const u8>(p_ptr, OFF_PARTS_MEM_NULLS) };
    }
    if excl_phys >= 0 {
        let mut enl: *const u8 = ptr::null();
        let _ = unsafe { col_ints(&gv.v, excl_phys, sel, &mut enl) };
        let mut ex: *mut u8 = ptr::null_mut();
        unsafe {
            pg_rs_call(p.rel, |eb| {
                ex = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    sel.n.max(1) as usize,
                    0,
                    false,
                    eb,
                )
                .cast();
                if ex.is_null() {
                    SiftStatus::ErrOom
                } else {
                    SiftStatus::Ok
                }
            });
            sift_rs_f2b_invert_nulls(enl, sel.n, ex);
        }
        r.excluded = ex;
    } else if dp.want_filter {
        let mut mn = false;
        unsafe {
            sift_pg_w5a_col_map_info(
                s.map,
                p.excl_leaf,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut mn,
            )
        };
        if !mn {
            unsafe {
                pg_rs_call(p.rel, |eb| {
                    let ex = sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        sel.n.max(1) as usize,
                        0,
                        false,
                        eb,
                    )
                    .cast::<u8>();
                    if ex.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    ptr::write_bytes(ex, 1, sel.n.max(1) as usize);
                    r.excluded = ex;
                    SiftStatus::Ok
                });
            }
        }
    }
    unsafe {
        sift_f2s_exclude_absorbed(p_ptr.cast(), s_ptr.cast(), g, sel.at, sel.n, r_ptr.cast())
    };
    if !p.predicate.is_null()
        && !unsafe {
            sift_f2s_predicate_filter(
                p_ptr.cast(),
                s_ptr.cast(),
                (&raw const gv.v).cast(),
                at,
                r_ptr.cast(),
            )
        }
    {
        if dp.batch {
            r.n = 0;
            return;
        }
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let ex = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    sel.n.max(1) as usize,
                    0,
                    false,
                    eb,
                )
                .cast::<u8>();
                if ex.is_null() {
                    return SiftStatus::ErrOom;
                }
                ptr::write_bytes(ex, 1, sel.n as usize);
                r.excluded = ex;
                SiftStatus::Ok
            });
        }
    }
    if dp.member_first {
        if r.member.is_null() {
            unsafe { sift_f2s_view_project_member(&mut gv, ph.member_leaf) };
            r.member = unsafe { decode_member_col(&ph, &gv.v, sel, &mut r.member_null) };
        }
        if !unsafe { sift_f2s_members_any_owned(p_ptr, r.member, r.member_null, sel.n, r_ptr) } {
            unsafe {
                sift_pg_w5a_proj_em_inc(1);
                sift_pg_w5a_note_decoded(s.part_id, r.n);
            }
            return;
        }
    }
    unsafe { sift_f2s_view_project_all(&mut gv) };
    if (need & SIFT_F2S_NEED_MEMBER) != 0 && r.member.is_null() {
        r.member = unsafe { decode_member_col(&ph, &gv.v, sel, &mut r.member_null) };
    }
    #[cfg(feature = "testing")]
    if dp.batch
        && at.is_null()
        && !dp.member_first
        && (need & SIFT_F2S_NEED_MEMBER) != 0
        && (need & !SIFT_F2S_NEED_MEMBER) != 0
        && !p.pm.is_null()
        && !em_needed
        && !unsafe {
            with_probe_quiet(p, || {
                sift_f2s_members_any_owned(p_ptr, r.member, r.member_null, sel.n, ptr::null_mut())
            })
        }
    {
        unsafe { sift_pg_w5a_proj_em_inc(2) };
    }
    if ph.time_leaf >= 0 && (need & SIFT_F2S_NEED_TIME) != 0 {
        r.time = unsafe { scaled_ints(&gv.v, ph.time_leaf, sel, ph.time_unit, &mut r.time_null) };
    }
    for q in 1..(ph.nrings.max(0) as usize).min(4) {
        if ((want_extra >> (q - 1)) & 1) != 0 {
            r.extra[q - 1] = unsafe {
                scaled_ints(
                    &gv.v,
                    ph.ring_leaf[q - 1],
                    sel,
                    ph.ring_unit[q - 1],
                    &mut r.extra_null[q - 1],
                )
            };
        }
    }
    if (need & SIFT_F2S_NEED_DIMS) != 0 {
        unsafe {
            sift_f2s_dims_decode(p_ptr, s_ptr, &gv.v, at, sel.n, mask.dim_mask, r_ptr.cast())
        };
    }
    let bm = unsafe { base_measures_of(&ph) }.max(0) as usize;
    let meas_mm = CSiftMeasMask {
        w: mask.meas_mask.w,
    };
    let float_mm = CSiftMeasMask {
        w: ph.shape.float_meas.w,
    };
    if (need & SIFT_F2S_NEED_MEAS) != 0 {
        let chunks_hdr = unsafe { gv.v.hdr.add(1).cast::<CChunkRef>() };
        for m in 0..bm {
            let phys = ph.meas_leaf[m];
            if !meas_mm.test(m as u32) || phys < 0 {
                continue;
            }
            r.meas[m] = if float_mm.test(m as u32) {
                unsafe { col_f8(&gv.v, phys, sel, &mut r.meas_null[m]) }
            } else {
                unsafe { col_ints(&gv.v, phys, sel, &mut r.meas_null[m]) }.cast()
            };
            if (unsafe { (*chunks_hdr.add((phys + 1) as usize)).flags } & SIFT_CHUNK_HAS_OVERFLOW)
                != 0
            {
                let mut tag = vec![0u8; gv.gd.nrows.max(1) as usize];
                let mut un: *mut u8 = ptr::null_mut();
                unsafe {
                    pg_rs_call(p.rel, |eb| {
                        un = sift_host_alloc(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            sel.n.max(1) as usize,
                            0,
                            false,
                            eb,
                        )
                        .cast();
                        if un.is_null() {
                            return SiftStatus::ErrOom;
                        }
                        sift_pg_w4_granule_tags(&gv.v, phys, tag.as_mut_ptr(), eb)
                    });
                    sift_rs_f2b_rewrite_overflow_nulls(
                        r.meas_null[m],
                        tag.as_ptr(),
                        u32::from(gv.gd.nrows),
                        sel.at,
                        sel.n,
                        un,
                    );
                }
                r.meas_null[m] = un;
            }
        }
        unsafe {
            sift_f2s_patch_counted(
                p_ptr.cast(),
                s_ptr.cast(),
                g,
                at,
                sel.n,
                meas_mm,
                r_ptr.cast(),
            )
        };
        let map_mm = CSiftMeasMask { w: mask.map_mask.w };
        if map_mm.any() {
            unsafe {
                sift_f2s_maps_decode(
                    p_ptr.cast(),
                    s_ptr.cast(),
                    (&raw const gv.v).cast(),
                    at,
                    map_mm,
                    r_ptr.cast(),
                );
                sift_f2s_lists_decode(p_ptr, s_ptr, &gv.v, at, map_mm, r_ptr.cast());
            }
        }
    }
    unsafe { sift_pg_w5a_note_decoded(s.part_id, r.n) };
}

/// Replaces `sift_f2s_decode_cols` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_decode_cols(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    at: *const u16,
    nat: u32,
    need: u32,
    r: *mut CScopeRowsFull,
) {
    unsafe { decode_sel(p, s, g, at, nat, need, 0, r) };
}

/// Replaces `sift_f2s_decode_rows` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_decode_rows(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    at: *const u16,
    nat: u32,
    member_only: bool,
    r: *mut CScopeRowsFull,
) {
    unsafe {
        decode_sel(
            p,
            s,
            g,
            at,
            nat,
            if member_only {
                SIFT_F2S_NEED_MEMBER
            } else {
                SIFT_F2S_NEED_ALL
            },
            0,
            r,
        )
    };
}

/// Replaces `sift_f2s_leaf_shape` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_leaf_shape(
    p_ptr: *mut CScopeParts,
    leaf: i32,
    sh: *mut [u64; 4],
) {
    let p = unsafe { &*p_ptr };
    let mut acc = CLeafShapeAcc::default();
    for i in 0..p.n.max(0) as usize {
        let s = unsafe { p.s.add(i) };
        let gdir = unsafe { sift_f2s_slot_gdir(p_ptr, s) };
        let (pf, ng) = unsafe { ((*s).phys_first, (*s).ng) };
        for off in 0..ng {
            let g = pf + off;
            let z = unsafe { sift_f2s_slot_zone(p_ptr, s, leaf, g) };
            unsafe {
                sift_rs_f2b_leaf_shape_step(
                    &mut acc,
                    u32::from((*gdir.add(g as usize)).nrows),
                    z.nnull,
                    z.flags,
                    z.min,
                    z.max,
                )
            };
        }
    }
    unsafe { *sh = [acc.nrows, acc.nnull, acc.nzones, acc.nrise] };
}

/// Replaces `sift_f2s_leaf_direct` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_leaf_direct(p_ptr: *mut CScopeParts, leaf: i32) -> bool {
    let p = unsafe { &*p_ptr };
    if !unsafe { sift_pg_store_is_table(p.store) } {
        return true;
    }
    for i in 0..p.n.max(0) as usize {
        let s = unsafe { p.s.add(i) };
        let phys = unsafe { sift_f2s_slot_phys(p_ptr, s, leaf) };
        let mut mode = SIFT_CMAP_DIRECT;
        unsafe {
            sift_pg_w5a_col_map_info((*s).map, leaf, ptr::null_mut(), &mut mode, ptr::null_mut())
        };
        if phys < 0
            || mode != SIFT_CMAP_DIRECT
            || !unsafe { sift_f2s_slot_leaf_exact(p_ptr, s, phys) }
        {
            return false;
        }
    }
    true
}

/// Replaces `sift_f2s_parts_exact` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_exact(p_ptr: *mut CScopeParts) -> bool {
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    if !unsafe { sift_f2s_leaf_direct(p_ptr, sc.member_leaf) }
        || (sc.time_leaf >= 0 && !unsafe { sift_f2s_leaf_direct(p_ptr, sc.time_leaf) })
    {
        return false;
    }
    for d in 0..usize::from(sc.shape.ndims).min(8) {
        if !unsafe { sift_f2s_leaf_direct(p_ptr, sc.dim_leaf[d]) } {
            return false;
        }
    }
    for m in 0..unsafe { base_measures_of(sc) }.max(0) as usize {
        if !unsafe { sift_f2s_leaf_direct(p_ptr, sc.meas_leaf[m]) } {
            return false;
        }
    }
    true
}

/// Replaces `sift_f2s_has_row` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_has_row(rows: *const u16, n: u32, row: u32) -> bool {
    unsafe { sift_rs_f2b_has_u16_row(rows, n, row) }
}

/// Replaces `sift_f2s_owns` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_owns(p: *mut CScopeParts, member: i64, key: i64) -> bool {
    let pm = unsafe { parts_pairs(p) };
    let mut owns = false;
    unsafe {
        pg_rs_call((*p).rel, |eb| {
            sift_rs_f2a_spm_owns_key(pm, member, key, &mut owns, eb)
        })
    };
    owns
}

/// Replaces `sift_f2s_owns_any` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_owns_any(
    p: *mut CScopeParts,
    member: i64,
    keys: *const i64,
    nkeys: u32,
) -> bool {
    unsafe { ent_owns_count(p.cast(), member, keys, nkeys, true) > 0 }
}
