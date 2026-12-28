//! Pure-Rust absorbed-row / absorbed-delta / view-source / verification runtime
//! orchestration (replaces 100% of `src/host_pg/f2_scope_pg_absorb.c`).

use crate::scope::store::Phase;
pub(crate) use crate::scope::store::pg::sift_pg_cd_gran_cells;
pub(crate) use crate::scope::store::pg::sift_pg_cd_part_map_free;
pub(crate) use crate::scope::store::pg::sift_pg_decode_rows_abs;
pub(crate) use crate::scope::store::pg::sift_pg_dv_read_for_part;
pub(crate) use crate::scope::store::pg::sift_pg_f2_store_open;
pub(crate) use crate::scope::store::pg::sift_pg_f24_ext_write_allowed;
pub(crate) use crate::scope::store::pg::sift_pg_gran_counted_check;
pub(crate) use crate::scope::store::pg::sift_pg_horizon_u64;
pub(crate) use crate::scope::store::pg::sift_pg_manifest_find_part_descs;
pub(crate) use crate::scope::store::pg::sift_pg_manifest_read_parts;
pub(crate) use crate::scope::store::pg::sift_pg_slot_dv_gran;
pub(crate) use crate::scope::store::pg::sift_pg_snap_unregister;
pub(crate) use crate::scope::store::pg::sift_pg_storage_cfg_build;
pub(crate) use crate::scope::store::pg::sift_pg_xid_horizon_settled_batch;
pub(crate) use crate::scope::store::pg::{SiftPgCdSettledPartMapArgs, sift_pg_cd_settled_part_map};
pub(crate) use crate::scope::store::pg::{SiftPgDeltasUnreadPartArgs, sift_pg_deltas_unread_part};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeAbsorbedDeltaC, SiftScopeAbsorbedEntC,
    SiftScopeMetaC, SiftScopeRowsFullC,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_keep, sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_add,
    sift_scope_absorbed_delta, sift_scope_absorbed_rows, sift_scope_absorbed_span_rows,
};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb::{
    CSiftScopeRowHit, CSiftScopeRowHits, sift_rs_f2b_absorb_deltas, sift_rs_f2b_patch_counted,
    sift_rs_f2b_view_source, sift_rs_f2b_without_absorbed,
};
use super::ent_batch::sift_rs_f2b_member_mask;
use super::hooks_exec2::sift_rs_f2b_absorb_fresh_rows;
use super::pg_leaf::sift_pg_mcxt_switch;
use super::structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};
use crate::scope::store::delta::rt::sift_pg_mcxt_of;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::budget::sift_rs_f2b_diff_parts_with_mode;
use crate::scope::store::types::sift_pg_scan_source;

use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::scope::common::{SIFT_F2S_VIEW_NEW, SIFT_F2S_VIEW_TAKEN};

#[repr(C)]
struct ViewArgC {
    p: *mut CScopeParts,
    view: i32,
    _pad: u32,
}

#[repr(C)]
pub(crate) struct GranSourceFnC {
    arg: *mut c_void,
    head: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    cube: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    preagg: *const c_void,
    rows: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, *mut *const c_void)>,
    slice: *const c_void,
    mask: Option<unsafe extern "C" fn(*mut c_void, *const i64, u32, u32, u32, *mut bool)>,
    pad: u64,
}
sift_pg_base::from_zeros!(GranSourceFnC);

pub(crate) use crate::host::fxid_precedes as sift_pg_fxid_precedes;

#[inline]
pub(crate) unsafe fn sift_pg_dv_granule(dv: *const CScopeDv, g: u32) -> *const CScopeDvGran {
    unsafe { crate::host::sift_dv_granule(dv.cast(), g).cast() }
}

/* ---- Direct C-ABI trampolines moved from f2_scope_pg_absorb.c ---- */

pub(crate) unsafe fn sift_f2s_diff_parts(
    rel: *mut HostRel,
    o: *const crate::cube::abi::SiftScopeMetaC,
    mr: *const c_void,
    d: *mut CSiftF2PartDiff,
) {
    unsafe {
        ptr::write_bytes(d, 0, 1);
        Phase::DiffParts.visit();
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_diff_parts_with_mode(rel, o, mr, true, d, eb)
        });
    }
}

pub(crate) unsafe fn sift_f2s_without_absorbed(
    p: *const crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    g: u32,
    rw: *mut u16,
    n: u32,
) -> u32 {
    unsafe {
        Phase::WithoutAbsorbed.visit();
        sift_rs_f2b_without_absorbed(p, s, g, rw, n)
    }
}

pub(crate) unsafe fn sift_f2s_view_source(
    p: *mut crate::scope::store::structs::CScopeParts,
    v: i32,
) -> crate::scope::store::types::CScopeGranSource {
    let mut o = crate::scope::store::types::CScopeGranSource { raw: [0; 8] };
    unsafe { sift_rs_f2b_view_source(p, v, (&raw mut o).cast()) };
    o
}

pub(crate) unsafe fn sift_f2s_patch_counted(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    at: *const u16,
    n: u32,
    mm: CSiftMeasMask,
    r: *mut c_void,
) {
    unsafe { sift_rs_f2b_patch_counted(p, s, g, at, n, mm, r) };
}

/* ---- Absorb / view / counted hooks ---- */

#[inline]
pub(crate) fn absorbs_flags(flags: u32) -> bool {
    (flags & SIFT_SMETA_L2_ONLY) == 0
}

#[inline]
pub(crate) fn part_at_wm(d: &CSiftPartDesc, flags: u32) -> bool {
    (flags & SIFT_SMETA_L2_ONLY) == 0 || d.level >= 2
}

pub(crate) unsafe fn sift_f2b_hook_absorbable_rows(
    d_ptr: &CSiftPartDesc,
    a_ptr: *const c_void,
    horizon: u64,
) -> u64 {
    let d = d_ptr;
    if !sift_pg_f24_ext_write_allowed()
        || d.dv_blk == INVALID_BLOCK_NUMBER
        || (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
        || !sift_pg_fxid_precedes(d.dv_max_xid, horizon)
    {
        return 0;
    }
    let already = unsafe { sift_scope_absorbed_span_rows(a_ptr.cast(), d.part_gen, 0, u32::MAX) };
    d.ndead - d.ndead.min(already)
}

pub(crate) fn sift_f2b_hook_view_absorbed(p_ptr: &CScopeParts) -> *const c_void {
    let p = p_ptr;
    if p.view == SIFT_F2S_VIEW_NEW {
        p.absorbed
    } else {
        p.absorbed_old
    }
}

pub(crate) unsafe fn sift_f2b_hook_view_counts_cells(
    p_ptr: *const c_void,
    s_ptr: *const CScopeSlot,
) -> bool {
    let ab = unsafe { sift_f2b_hook_view_absorbed(&*p_ptr.cast::<CScopeParts>()) };
    let pg = unsafe { (*s_ptr).part_gen };
    !unsafe { sift_scope_absorbed_delta(ab.cast(), pg) }.is_null()
}

pub(crate) unsafe fn sift_f2b_hook_absorbed_rows_get(
    p_ptr: &crate::scope::store::structs::CScopeParts,
    s_ptr: *const CScopeSlot,
    g: u32,
    n: &mut u32,
) -> *const u16 {
    let ab = sift_f2b_hook_view_absorbed(p_ptr);
    let pg = unsafe { (*s_ptr).part_gen };
    unsafe { sift_scope_absorbed_rows(ab.cast(), pg, g, n) }
}

pub(crate) unsafe fn sift_f2b_hook_rows_set_excluded(r_ptr: *mut SiftScopeRowsFullC, ex: *mut u8) {
    unsafe { (*r_ptr).excluded = ex };
}

pub(crate) struct SiftF2bHookExcludeAbsorbedInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) p_ptr: *const crate::scope::store::structs::CScopeParts,
    pub(crate) s_ptr: *const c_void,
    pub(crate) g: u32,
    pub(crate) r_ptr: *mut SiftScopeRowsFullC,
    pub(crate) v: &'a0 mut i32,
    pub(crate) a: &'a1 mut *const u16,
    pub(crate) na: &'a2 mut u32,
    pub(crate) t: &'a3 mut *const u16,
    pub(crate) nt: &'a4 mut u32,
    pub(crate) m: &'a5 mut *const u16,
    pub(crate) nm: &'a6 mut u32,
    pub(crate) ex: &'a7 mut *mut u8,
}
pub(crate) unsafe fn sift_f2b_hook_exclude_absorbed_info(
    SiftF2bHookExcludeAbsorbedInfoArgs {
        p_ptr,
        s_ptr,
        g,
        r_ptr,
        v,
        a,
        na,
        t,
        nt,
        m,
        nm,
        ex,
    }: SiftF2bHookExcludeAbsorbedInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let p = unsafe { &*p_ptr };
    let pg = unsafe { (*s_ptr.cast::<CScopeSlot>()).part_gen };
    unsafe {
        Phase::ExcludeAbsorbed.visit();
        *v = p.view;
        *a = sift_f2b_hook_absorbed_rows_get(&*p_ptr, s_ptr.cast(), g, na);
        *nt = 0;
        *nm = 0;
        if p.view == SIFT_F2S_VIEW_TAKEN {
            *t = sift_scope_absorbed_rows(p.absorbed.cast(), pg, g, nt);
            *m = sift_scope_absorbed_rows(p.moved.cast(), pg, g, nm);
        } else {
            *t = ptr::null();
            *m = ptr::null();
        }
        *ex = (*r_ptr).excluded.cast_mut();
    }
}

fn in_view_src(va: &ViewArgC) -> GranSourceFnC {
    let mut src: GranSourceFnC = FromZeros::new_zeroed();
    unsafe {
        pg_rs_call((*va.p).rel, |eb| {
            sift_pg_scan_source(va.p, (&raw mut src).cast(), eb)
        });
    }
    src
}

unsafe extern "C" fn vhead_cb(a: *mut c_void, g: u32, h: *mut c_void) {
    let va = unsafe { &*a.cast::<ViewArgC>() };
    unsafe {
        (*va.p).view = va.view;
        if let Some(f) = in_view_src(va).head {
            f(va.p.cast(), g, h);
        }
        (*va.p).view = SIFT_F2S_VIEW_NEW;
    }
}

unsafe extern "C" fn vcube_cb(a: *mut c_void, g: u32, c: *mut c_void) {
    let va = unsafe { &*a.cast::<ViewArgC>() };
    unsafe {
        (*va.p).view = va.view;
        if let Some(f) = in_view_src(va).cube {
            f(va.p.cast(), g, c);
        }
        (*va.p).view = SIFT_F2S_VIEW_NEW;
    }
}

unsafe extern "C" fn vrows_cb(a: *mut c_void, g: u32, r: *mut c_void, m: *mut *const c_void) {
    let va = unsafe { &*a.cast::<ViewArgC>() };
    unsafe {
        (*va.p).view = va.view;
        if let Some(f) = in_view_src(va).rows {
            f(va.p.cast(), g, r, m);
        }
        (*va.p).view = SIFT_F2S_VIEW_NEW;
    }
}

unsafe extern "C" fn vmask_cb(
    a: *mut c_void,
    ms: *const i64,
    n: u32,
    f: u32,
    ng: u32,
    k: *mut bool,
) {
    let va = unsafe { &*a.cast::<ViewArgC>() };
    unsafe {
        crate::pg_status((*va.p).rel, |eb| {
            sift_rs_f2b_member_mask(va.p, ms, n, f, ng, k, eb)
        });
    }
}

pub(crate) unsafe fn sift_f2b_hook_view_source_init(
    p_ptr: *mut CScopeParts,
    view: i32,
    out: *mut GranSourceFnC,
) {
    let p = unsafe { &mut *p_ptr };
    let va_ptr = (&raw mut p.views[view as usize]).cast::<ViewArgC>();
    unsafe {
        *va_ptr = ViewArgC {
            p: p_ptr,
            view,
            _pad: 0,
        };
        ptr::write(
            out,
            GranSourceFnC {
                arg: va_ptr.cast(),
                head: Some(vhead_cb),
                cube: if view == SIFT_F2S_VIEW_TAKEN {
                    None
                } else {
                    Some(vcube_cb)
                },
                preagg: ptr::null(),
                rows: Some(vrows_cb),
                slice: ptr::null(),
                mask: Some(vmask_cb),
                pad: 0,
            },
        );
    }
}

unsafe fn add_hit(
    h: &mut CSiftScopeRowHits,
    member: i64,
    g: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    Phase::AddHit.visit();
    if h.n == h.cap {
        let new_cap = (h.cap * 2).max(16);
        let bytes = (new_cap as usize) * size_of::<CSiftScopeRowHit>();
        let np = if h.v.is_null() {
            unsafe { crate::f2::scope::store::common::host_alloc_cur(bytes, false, err) }
        } else {
            unsafe { sift_host_realloc(h.v.cast(), ptr::null_mut(), bytes, err) }
        };
        if np.is_null() {
            return SiftStatus::ErrOom;
        }
        h.v = np.cast();
        h.cap = new_cap;
    }
    unsafe {
        *h.v.add(h.n as usize) = CSiftScopeRowHit {
            member,
            granule: g,
            pad: 0,
        };
    }
    h.n += 1;
    SiftStatus::Ok
}

unsafe fn kept_gen_cb(arg: *mut c_void, gen_id: u64) -> bool {
    let d = unsafe { &*arg.cast::<CSiftF2PartDiff>() };
    if d.nretired == 0 || d.retired.is_null() {
        return true;
    }
    let sl = unsafe { slice::from_raw_parts(d.retired, d.nretired as usize) };
    sl.binary_search(&gen_id).is_err()
}

pub(crate) unsafe fn sift_f2b_hook_absorb_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    rel: *mut HostRel,
    diff: *const CSiftF2PartDiff,
    hits_ptr: *mut CSiftScopeRowHits,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    Phase::Absorb.visit();
    let a_raw = unsafe {
        crate::f2::scope::store::common::host_alloc_cur(size_of::<SiftScopeAbsorbedC>(), true, err)
    };
    if a_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let a = unsafe { &mut *a_raw.cast::<SiftScopeAbsorbedC>() };
    let mut hz = 0u64;
    crate::try_status!(unsafe { sift_pg_horizon_u64(rel, &mut hz, &mut *err) });
    let p = unsafe { &*p_ptr };
    if !p.absorbed_old.is_null() {
        let ao = unsafe { &*p.absorbed_old.cast::<SiftScopeAbsorbedC>() };
        a.nentries = ao.nentries;
        a.nrows = ao.nrows;
        let ent_sz = (a.nentries as usize).max(1) * size_of::<SiftScopeAbsorbedEntC>();
        let row_sz = (a.nrows as usize).max(1) * size_of::<u16>();
        let dlt_sz = (ao.ndeltas as usize).max(1) * size_of::<SiftScopeAbsorbedDeltaC>();
        let cel_sz = (ao.ncells as usize).max(1) * size_of::<SiftScopeAbsorbedCellC>();
        let alloc_arr = |n: usize| -> *mut c_void {
            // SAFETY: allocates `n` bytes in `CurrentMemoryContext`.
            unsafe { crate::f2::scope::store::common::host_alloc_cur(n, false, err) }
        };
        a.ent = alloc_arr(ent_sz).cast();
        a.rows = alloc_arr(row_sz).cast();
        a.deltas = alloc_arr(dlt_sz).cast();
        a.cells = alloc_arr(cel_sz).cast();
        if a.ent.is_null() || a.rows.is_null() || a.deltas.is_null() || a.cells.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            if a.nentries > 0 {
                ptr::copy_nonoverlapping(ao.ent, a.ent, a.nentries as usize);
            }
            if a.nrows > 0 {
                ptr::copy_nonoverlapping(ao.rows, a.rows, a.nrows as usize);
            }
            a.ndeltas = ao.ndeltas;
            a.ncells = ao.ncells;
            a.seen = ao.seen;
            if a.ndeltas > 0 {
                ptr::copy_nonoverlapping(ao.deltas, a.deltas, a.ndeltas as usize);
            }
            if a.ncells > 0 {
                ptr::copy_nonoverlapping(ao.cells, a.cells, a.ncells as usize);
            }
        }
        let rs = unsafe {
            sift_rs_f2a_scope_absorbed_keep(a, kept_gen_cb, diff.cast_mut().cast(), &mut *err)
        };
        sift_pg_base::try_status!(rs);
    }
    let hits = unsafe { &mut *hits_ptr };
    let mut rows = vec![0u16; SIFT_GRANULE_ROWS];
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr };
        if s.part_gen == 0
            || s.pruned
            || unsafe { sift_f2b_hook_absorbable_rows(&s.d, p.absorbed_old, hz) } == 0
        {
            continue;
        }
        for g in s.phys_first..(s.phys_first + s.ng) {
            Phase::FreshRows.visit();
            let mut dg_ptr = ptr::null();
            crate::try_status!(unsafe {
                sift_pg_slot_dv_gran(p_ptr, s_ptr.cast(), g, &mut dg_ptr, &mut *err)
            });
            if dg_ptr.is_null() {
                continue;
            }
            let dg = unsafe { &*dg_ptr };
            let mut na = 0u32;
            let ao =
                unsafe { sift_scope_absorbed_rows(p.absorbed_old.cast(), s.part_gen, g, &mut na) };
            let mut settled = vec![false; dg.ndead.max(1) as usize];
            let rs = unsafe {
                sift_pg_xid_horizon_settled_batch(hz, dg_ptr, settled.as_mut_ptr(), &mut *err)
            };
            sift_pg_base::try_status!(rs);
            #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
            let mut inj = false;
            #[cfg(feature = "testing")]
            if super::absorb::sift_test_absorb_live_row.load(core::sync::atomic::Ordering::Relaxed)
            {
                inj = true;
                Phase::WithLiveRow.visit();
            }
            let n = unsafe {
                sift_rs_f2b_absorb_fresh_rows(
                    dg.rows,
                    opt_slice(settled.as_ptr(), (dg.ndead as u32) as usize),
                    dg.ndead as u32,
                    opt_slice(ao, na as usize),
                    inj,
                    rows.as_mut_ptr(),
                )
            };
            if n == 0 {
                continue;
            }
            // SAFETY: decodes rows and records non-null member hits for granule `g`.
            crate::try_status!(unsafe {
                decode_and_add_hits(DecodeAndAddHitsArgs {
                    p_ptr,
                    s_ptr: s_ptr.cast(),
                    s,
                    g,
                    rows: rows.as_ptr(),
                    n,
                    hits,
                    err: &mut *err,
                })
            });
            unsafe { sift_scope_absorbed_add(a, s.part_gen, g, rows.as_ptr(), n) };
        }
    }
    if sift_pg_f24_ext_write_allowed() {
        crate::try_status!(unsafe {
            sift_rs_f2b_absorb_deltas(p_ptr, a_raw, hz, &mut *hits_ptr, &mut *err)
        });
    }
    if hits.n > 1 {
        let sl = unsafe { slice::from_raw_parts_mut(hits.v, hits.n as usize) };
        sift_host::sort::sort_unstable_by(&mut sl[..], &mut |x, y| {
            x.member.cmp(&y.member).then(x.granule.cmp(&y.granule))
        });
    }
    if a.nentries > 0 || a.seen != 0 {
        unsafe { *out_ptr = a_raw };
    } else {
        unsafe {
            sift_host_free(a_raw);
            *out_ptr = ptr::null_mut();
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_moved_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    rows_ptr: *mut u64,
    n_in: u32,
    hits_ptr: &mut CSiftScopeRowHits,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    Phase::Moved.visit();
    let (p, s, hits) = unsafe { (&mut *p_ptr, &*s_ptr.cast::<CScopeSlot>(), &mut *hits_ptr) };
    let mut sorted = if n_in > 0 && !rows_ptr.is_null() {
        unsafe { slice::from_raw_parts(rows_ptr, n_in as usize) }.to_vec()
    } else {
        Vec::new()
    };
    sorted.sort_unstable();
    sorted.dedup();
    let mut at = vec![0u16; SIFT_GRANULE_ROWS];
    let mut i = 0usize;
    while i < sorted.len() {
        let g = (sorted[i] >> 16) as u32;
        let mut k = 0usize;
        let mut j = i;
        while j < sorted.len() && (sorted[j] >> 16) as u32 == g {
            at[k] = sorted[j] as u16;
            k += 1;
            j += 1;
        }
        i = j;
        if g < s.phys_first || g >= s.phys_first + s.ng {
            continue;
        }
        // SAFETY: decodes moved rows and records non-null member hits for granule `g`.
        crate::try_status!(unsafe {
            decode_and_add_hits(DecodeAndAddHitsArgs {
                p_ptr,
                s_ptr,
                s,
                g,
                rows: at.as_ptr(),
                n: k as u32,
                hits,
                err,
            })
        });
        if p.moved.is_null() {
            let pcx = unsafe { sift_pg_mcxt_of(p_ptr) };
            let mv = unsafe {
                sift_host_alloc(
                    pcx,
                    ptr::null_mut(),
                    size_of::<SiftScopeAbsorbedC>(),
                    0,
                    true,
                    err,
                )
            };
            if mv.is_null() {
                return SiftStatus::ErrOom;
            }
            p.moved = mv;
        }
        unsafe { sift_scope_absorbed_add(p.moved.cast(), s.part_gen, g, at.as_ptr(), k as u32) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_parts_meta_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    meta_ptr: *const SiftScopeMetaC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        Phase::PartsMeta.visit();
        let pcx = sift_pg_mcxt_of(p_ptr);
        let old = sift_pg_mcxt_switch(pcx);
        let meta = &*meta_ptr;
        let mut a_raw: *mut c_void = ptr::null_mut();
        let mut rs = SiftStatus::Ok;
        if meta.absorbed.len > 0 {
            a_raw = crate::f2::scope::store::common::host_alloc_cur(
                size_of::<SiftScopeAbsorbedC>(),
                true,
                err,
            );
            if a_raw.is_null() {
                rs = SiftStatus::ErrOom;
            } else {
                rs = sift_rs_f2a_scope_absorbed_read((&raw const meta.absorbed), a_raw.cast(), err);
            }
        }
        let _ = sift_pg_mcxt_switch(old);
        sift_pg_base::try_status!(rs);
        let p = &mut *p_ptr;
        p.meta = meta_ptr;
        p.absorbed = a_raw;
        p.absorbed_old = a_raw;
        SiftStatus::Ok
    }
}

struct DecodeAndAddHitsArgs<'a0, 'a1, 'a2> {
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    s: &'a0 CScopeSlot,
    g: u32,
    rows: *const u16,
    n: u32,
    hits: &'a1 mut CSiftScopeRowHits,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn decode_and_add_hits(
    DecodeAndAddHitsArgs {
        p_ptr,
        s_ptr,
        s,
        g,
        rows,
        n,
        hits,
        err,
    }: DecodeAndAddHitsArgs<'_, '_, '_>,
) -> SiftStatus {
    // SAFETY: decodes rows for granule `g` via `SIFT_HOST_TRY` and records non-null member hits.
    let mut r = SiftScopeRowsFullC::default();
    crate::try_status!(unsafe {
        sift_pg_decode_rows_abs(p_ptr, s_ptr, g, rows, n, (&raw mut r).cast(), err)
    });
    for k in 0..(r.n as usize) {
        if r.member_null.is_null() || unsafe { *r.member_null.add(k) } == 0 {
            crate::try_status!(unsafe {
                add_hit(hits, *r.member.add(k), s.base + (g - s.phys_first), err)
            });
        }
    }
    SiftStatus::Ok
}
