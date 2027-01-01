#![allow(private_interfaces)]
use crate::cube::abi::{
    SiftEntHomeC, SiftScopeGranCubeC, SiftScopeGranHeadC, SiftScopeGranSourceC, SiftScopeRowsFullC, SiftScopeTailC,
    SiftScopeZoneC,
};
use crate::cube::gran_source::{GranuleOps, MemberOps};
use crate::f2::cube::api_io::sift_scube_add_rows;
mod entity_strides;
pub(crate) use self::entity_strides::*;
pub(super) use super::absorb::{sift_f2s_absorbed_count, sift_f2s_view_counts_cells};
pub(super) use super::ent_rt::{
    DEC_BATCH, DEC_MEMBER_FIRST, DEC_REUSE_MEMBER, SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_F2S_NEED_TIME,
    decode_sel, parts_pairs, sift_f2s_has_row, sift_f2s_owns,
};
pub(super) use super::members_scan_rt::{sift_f2s_member_cube, sift_f2s_members_cubes};
pub(super) use super::ops_api::{sift_f2s_member_mask, sift_f2s_span_rows};
pub(super) use super::route_reader::sift_rs_f2b_i64_in_sorted;
pub(super) use super::scratch::MemberRows;
pub(super) use super::sibling_preagg_rt::sift_f2s_part_preagg;
pub(super) use super::slot_abi::{
    CScopeRowsFull, CSiftZone, CTimeStride, scale_time_i64, sift_pg_w5a_part_read_tstride, sift_pg_w5a_store_time_cols,
    sift_pg_w5a_tstride_build, slot_part_open,
};
pub(super) use super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_granule_gone, sift_f2s_preagg_single_day, sift_f2s_slot_gdesc, sift_f2s_slot_zone,
};
pub(super) use super::slot_rt::{sift_f2s_slot_of, sift_f2s_slot_of_gen};
pub(super) use super::structs::{CScopeParts, CScopeSlot};
pub(super) use crate::c::sift_host_alloc;
pub(super) use crate::f2::consts::SIFT_GRANULE_STRIDES;
pub(super) use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeOwnersC, SiftScopeShapeC};
pub(crate) use crate::f2::cube::api_io::sift_scube_init;
pub(super) use crate::f2::cube::cube::{sift_scube_clear, sift_scube_free, sift_smonth_clear, sift_smonth_init};
pub(super) use crate::f2::cube::dayblock::{sift_sday_clear, sift_sday_init};
pub(super) use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners, sift_rs_f2a_spm_owns_key,
    sift_rs_f2a_spm_primary_key,
};
use crate::f2::scope::common::{SIFT_F2S_VIEW_NEW, SIFT_F2S_VIEW_OLD, SIFT_F2S_VIEW_TAKEN};
pub(super) use crate::scope::store::delta::api::{sift_f2s_gone_cube, sift_f2s_slot_dirty};
pub(super) use crate::scope::store::dims::ent_slot::{
    sift_rs_f2b_dedup_nonnull_i64, sift_rs_f2b_mark_dead_flags, sift_rs_f2b_tail_ring_topk,
};
pub(super) use crate::scope::store::dims::slot_ent::{
    sift_rs_f2b_ent_owns_count_mem, sift_rs_f2b_ent_scan_ring, sift_rs_f2b_ent_scan_stride,
    sift_rs_f2b_gather_dead_rows, sift_rs_f2b_scale_tstrides_inplace, sift_rs_f2b_select_granule_cube_rows,
};
pub(super) use crate::scope::store::over::rt::{sift_f2s_added_cube, sift_f2s_added_months};
pub(super) use core::ffi::c_void;
pub(super) use core::mem::{offset_of, size_of};
pub(super) use core::ptr;
pub(super) use sift_abi::SiftStatus;
pub(super) use sift_abi::format::SIFT_ZONE_NONE;
use sift_host::SiftError;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;
#[inline]
pub(crate) unsafe fn sift_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const CScopeRowsFull,
    i: u32,
    cuts: *const [f64; 2],
) {
    unsafe { crate::f2::cube::api_io::sift_scube_add_row(a, r.cast(), i, cuts) }
}
#[inline]
unsafe fn sift_smonth_add_rows(
    t: *mut c_void,
    shape: SiftScopeShapeC,
    r: *const CScopeRowsFull,
    sel: *const u16,
    n: u32,
    cuts: *const [f64; 2],
) {
    unsafe { crate::f2::cube::api_io::sift_smonth_add_rows(t.cast(), shape, r.cast(), sel.cast(), n, cuts) }
}
#[inline]
unsafe fn sift_sday_add_rows(
    t: *mut c_void,
    shape: SiftScopeShapeC,
    r: *const CScopeRowsFull,
    sel: *const u16,
    n: u32,
    cuts: *const [f64; 2],
) {
    unsafe { crate::f2::cube::api_io::sift_sday_add_rows(t.cast(), shape, r.cast(), sel.cast(), n, cuts) }
}
pub(super) unsafe fn with_reset_gcx<R>(p: &CScopeParts, f: impl FnOnce() -> R) -> R {
    unsafe {
        let gcx = crate::pg_result_val(p.rel, || p.granule_cx());
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        f()
    }
}
#[inline]
pub(super) fn zone_of(z: &CSiftZone, unit: i64) -> SiftScopeZoneC {
    SiftScopeZoneC {
        min: scale_time_i64(z.lo_bits as i64, unit),
        max: scale_time_i64(z.hi_bits as i64, unit),
        nnull: z.nnull,
        has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
        pad1: [0; 3],
    }
}
unsafe fn src_head(p_ptr: *mut CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, SiftError> {
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc;
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        let mut h = SiftScopeGranHeadC {
            nrows: u32::from((*sift_f2s_slot_gdesc(&*p_ptr, s, g)).nrows),
            member: zone_of(&sift_f2s_slot_zone(&*p_ptr, s, sc.member_leaf, g), 1),
            nabsorbed: sift_f2s_absorbed_count(&*p_ptr, s.cast(), g),
            ..Default::default()
        };
        if sc.time_leaf >= 0 {
            h.time = zone_of(&sift_f2s_slot_zone(&*p_ptr, s, sc.time_leaf, g), sc.time_unit);
        }
        if p.excl_leaf >= 0 {
            h.has_filter_zone = true;
            h.filter = zone_of(&sift_f2s_slot_zone(&*p_ptr, s, p.excl_leaf, g), 1);
        }
        for q in 1..(sc.nrings.max(0) as usize).min(4) {
            h.extra_topk[q - 1] = zone_of(&sift_f2s_slot_zone(&*p_ptr, s, sc.ring_leaf[q - 1], g), sc.ring_unit[q - 1]);
        }
        Ok(h)
    }
}
unsafe fn src_cube(p_ptr: *mut CScopeParts, gidx: u32) -> Result<SiftScopeGranCubeC, SiftError> {
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc;
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        let p_cx = (*p_ptr).cx;
        let _mcxt_old_cx = sift_pg_base::pg::PgMcxtGuard::switch(p_cx);
        #[cfg(feature = "testing")]
        if !p.build.is_null() && !p.pm.get().is_null() && !super::slot_abi::sift_pg_w5a_scope_build_em_live(p.build) {
            let mz = sift_f2s_slot_zone(&*p_ptr, s, sc.member_leaf, g);
            if (mz.flags & SIFT_ZONE_NONE) == 0
                && mz.nnull == 0
                && mz.lo_bits == mz.hi_bits
                && !super::ent_rt::with_probe_quiet(p, || {
                    super::slot_rt::sift_f2s_member_owned(&*p_ptr, mz.lo_bits as i64)
                })
            {
                super::slot_abi::count_sparse_cube_read();
            }
        }
        let (all_p, months_p, days_p) =
            ((*p_ptr).all.as_ptr(), (*p_ptr).months.as_ptr().cast::<c_void>(), (*p_ptr).days.as_ptr().cast::<c_void>());
        let live = (*p_ptr).cube_live.as_ptr();
        if *live {
            sift_scube_clear(all_p);
            sift_smonth_clear(months_p.cast());
            sift_sday_clear(days_p.cast());
        } else {
            sift_scube_init(all_p, sc.shape);
            sift_smonth_init(months_p.cast());
            sift_sday_init(days_p.cast());
            *live = true;
        }
        let used_preagg = sift_f2s_absorbed_count(&*p_ptr, s.cast(), g) == 0
            && !sift_f2s_view_counts_cells(&*p_ptr, s.cast())
            && sift_f2s_preagg_single_day(&*p_ptr, s, g, all_p, months_p, days_p);
        if !used_preagg {
            let last = p.last_rows.get(p, c"sift scope last granule", (gidx, p.view.get()), || {
                super::scratch::CubeRows::decode(p, s, g)
            })?;
            let last_r = last.rows();
            let n = last_r.n;
            sift_scube_add_rows(all_p, ptr::from_ref(last_r).cast(), ptr::null(), n, sc.bin_cut.as_ptr());
            if sc.time_leaf >= 0 {
                sift_smonth_add_rows(months_p, sc.shape, last_r, ptr::null(), n, sc.bin_cut.as_ptr());
                sift_sday_add_rows(days_p, sc.shape, last_r, ptr::null(), n, sc.bin_cut.as_ptr());
            }
        }
        drop(_mcxt_old_cx);
        Ok(SiftScopeGranCubeC { all: all_p, months: months_p.cast(), days: days_p.cast() })
    }
}
unsafe fn src_rows(p_ptr: *mut CScopeParts, gidx: u32, r: &mut SiftScopeRowsFullC) -> Result<(), SiftError> {
    unsafe {
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        let flags = DEC_BATCH | DEC_REUSE_MEMBER | DEC_MEMBER_FIRST;
        with_reset_gcx(&*p_ptr, || {
            decode_sel(&*p_ptr, s, g, ptr::null(), 0, SIFT_F2S_NEED_ALL, flags, ptr::from_mut(r).cast());
        });
        Ok(())
    }
}
unsafe fn src_tail_ring(
    p_ptr: *mut CScopeParts,
    gidx: u32,
    ring: u32,
    out: &mut [SiftScopeTailC],
) -> Result<u32, SiftError> {
    unsafe {
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        Ok(with_reset_gcx(&*p_ptr, || {
            let mut r: CScopeRowsFull = sift_pg_base::zero::FromZeros::new_zeroed();
            r.want_extra = if ring > 0 { 1u8 << (ring - 1) } else { 0 };
            let last = (*p_ptr).last_rows.held((gidx, (*p_ptr).view.get()));
            if let Some(last) = last.filter(|last| ring == 0 || last.rows().want_extra & (1u8 << (ring - 1)) != 0) {
                r = *last.rows();
            } else {
                decode_sel(&*p_ptr, s, g, ptr::null(), 0, if ring == 0 { SIFT_F2S_NEED_TIME } else { 0 }, 0, &mut r);
            }
            let (vals, nulls) = if ring == 0 {
                (r.time, r.time_null)
            } else {
                (r.extra[(ring - 1) as usize], r.extra_null[(ring - 1) as usize])
            };
            sift_rs_f2b_tail_ring_topk(
                sift_pg_base::guard::opt_slice(vals, r.n as usize),
                sift_pg_base::guard::opt_slice(nulls, r.n as usize),
                out,
            )
        }))
    }
}
unsafe fn src_runs(p_ptr: *mut CScopeParts, gidx: u32, out: &mut [SiftEntHomeC]) -> Result<u32, SiftError> {
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc;
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        let pm = parts_pairs(&*p_ptr);
        let home = |entity_id: i64| -> Result<SiftEntHomeC, SiftError> {
            let (mut home, mut multi) = (0i64, false);
            sift_rs_f2a_spm_primary_key(pm, entity_id, &mut multi, &mut home)?;
            Ok(SiftEntHomeC { entity_id, home })
        };
        let z = sift_f2s_slot_zone(&*p_ptr, s, sc.member_leaf, g);
        if (z.flags & SIFT_ZONE_NONE) == 0 && z.nnull == 0 && z.lo_bits == z.hi_bits {
            out[0] = home(z.lo_bits as i64)?;
            return Ok(1);
        }
        let held = p.member_rows.get(p, c"sift scope member", gidx, || {
            let mut r: CScopeRowsFull = sift_pg_base::zero::FromZeros::new_zeroed();
            let batch = if p.build.is_null() { 0 } else { DEC_BATCH };
            decode_sel(p, s, g, ptr::null(), 0, SIFT_F2S_NEED_MEMBER, batch, &mut r);
            MemberRows { n: r.n, members: r.member, nulls: r.member_null }
        })?;
        let mut members = vec![0i64; held.n.max(1) as usize];
        let n = sift_rs_f2b_dedup_nonnull_i64(held.members, held.nulls, held.n, members.as_mut_ptr());
        for (run, &member) in out[..n as usize].iter_mut().zip(&members) {
            *run = home(member)?;
        }
        Ok(n)
    }
}
static PARTS_OPS: GranuleOps = GranuleOps {
    head: src_head,
    rows: Some(src_rows),
    cube: Some(src_cube),
    member_mask: Some(sift_f2s_member_mask),
    members: Some(MemberOps { runs: src_runs, tail_ring: src_tail_ring, part_preagg: sift_f2s_part_preagg }),
};
static OLD_OPS: GranuleOps = GranuleOps {
    head: view_head::<SIFT_F2S_VIEW_OLD>,
    rows: Some(view_rows::<SIFT_F2S_VIEW_OLD>),
    cube: Some(view_cube),
    member_mask: Some(sift_f2s_member_mask),
    members: None,
};
static TAKEN_OPS: GranuleOps = GranuleOps {
    head: view_head::<SIFT_F2S_VIEW_TAKEN>,
    rows: Some(view_rows::<SIFT_F2S_VIEW_TAKEN>),
    cube: None,
    member_mask: Some(sift_f2s_member_mask),
    members: None,
};
unsafe fn in_view<T>(p: *mut CScopeParts, view: i32, read: impl FnOnce() -> T) -> T {
    unsafe {
        (*p).view.set(view);
        let out = read();
        (*p).view.set(SIFT_F2S_VIEW_NEW);
        out
    }
}
unsafe fn view_head<const VIEW: i32>(p: *mut CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, SiftError> {
    unsafe { in_view(p, VIEW, || src_head(p, gidx)) }
}
unsafe fn view_rows<const VIEW: i32>(
    p: *mut CScopeParts,
    gidx: u32,
    r: &mut SiftScopeRowsFullC,
) -> Result<(), SiftError> {
    unsafe { in_view(p, VIEW, || src_rows(p, gidx, r)) }
}
unsafe fn view_cube(p: *mut CScopeParts, gidx: u32) -> Result<SiftScopeGranCubeC, SiftError> {
    unsafe { in_view(p, SIFT_F2S_VIEW_OLD, || src_cube(p, gidx)) }
}
pub(crate) unsafe fn sift_f2s_source(p: &CScopeParts) -> SiftScopeGranSourceC {
    unsafe { SiftScopeGranSourceC::new(ptr::from_ref(p).cast_mut(), &PARTS_OPS) }
}
/// The rows the old object counts, and those of them the parts no longer count.
pub(crate) unsafe fn changed_sources(p: &CScopeParts) -> (SiftScopeGranSourceC, SiftScopeGranSourceC) {
    let source = |ops| unsafe { SiftScopeGranSourceC::new(ptr::from_ref(p).cast_mut(), ops) };
    (source(&OLD_OPS), source(&TAKEN_OPS))
}
unsafe extern "C" fn ent_live(arg: *mut c_void, gidx: u32, row: u32) -> bool {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(&*p_ptr, gidx, &mut g);
        let mut rows = ptr::null();
        let n = sift_f2s_granule_gone(&*p_ptr, s, g, &mut rows);
        !sift_f2s_has_row(sift_pg_base::guard::opt_slice(rows, n as usize), row)
    }
}
unsafe extern "C" fn ent_owns(arg: *mut c_void, member: i64, key: i64) -> bool {
    unsafe { sift_f2s_owns(&*arg.cast(), member, key) }
}
unsafe extern "C" fn ent_old_owns(arg: *mut c_void, member: i64, key: i64, owns: *mut bool) -> bool {
    unsafe {
        let p = &*arg.cast::<CScopeParts>();
        if p.npair_unknown.get() > 0
            && sift_rs_f2b_i64_in_sorted(
                sift_pg_base::guard::opt_slice(p.pair_unknown.get(), p.npair_unknown.get() as usize),
                member,
            )
        {
            return false;
        }
        let mut res = false;
        crate::pg_result(p.rel, || sift_rs_f2a_spm_owns_key(p.pm_object.get().cast(), member, key, &mut res));
        *owns = res;
        true
    }
}
pub(crate) unsafe extern "C" fn ent_owns_count(
    arg: *mut c_void,
    member: i64,
    keys: *const i64,
    nkeys: u32,
    semi: bool,
) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let pm_ptr = parts_pairs(&*p_ptr);
        let pm = &*pm_ptr;
        if pm.probe.is_null() && pm.base.is_null() {
            return sift_rs_f2b_ent_owns_count_mem(
                sift_pg_base::guard::opt_slice(pm.member_ids, pm.nmembers as usize),
                pm.nmembers,
                sift_pg_base::guard::opt_slice(pm.offsets, pm.nmembers as usize + 1),
                sift_pg_base::guard::opt_slice(pm.key_ordinals, pm.npairs as usize),
                sift_pg_base::guard::opt_slice(pm.scope_keys, pm.nkeys as usize),
                member,
                sift_pg_base::guard::opt_slice(keys, nkeys as usize),
                nkeys,
                semi,
            );
        }
        let mut owners = 0u32;
        crate::pg_try_fn((*p_ptr).rel, || {
            let mut it: SiftScopeOwnersC = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_rs_f2a_spm_owners(pm_ptr, member, &mut it)?;
            if it.end - it.pos <= u64::from(nkeys) {
                while !(semi && owners > 0) {
                    let (mut ord, mut has) = (0u32, false);
                    sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has)?;
                    if !has {
                        break;
                    }
                    let mut k = 0i64;
                    sift_rs_f2a_spm_key_of(pm_ptr, ord, &mut k)?;
                    if sift_rs_f2b_i64_in_sorted(sift_pg_base::guard::opt_slice(keys, nkeys as usize), k) {
                        owners += 1;
                    }
                }
            } else {
                let keys_s = sift_pg_base::guard::opt_slice(keys, nkeys as usize);
                for j in 0..nkeys as usize {
                    if semi && owners > 0 {
                        break;
                    }
                    let mut hit = false;
                    sift_rs_f2a_spm_owns_key(pm_ptr, member, keys_s[j], &mut hit)?;
                    if hit {
                        owners += 1;
                    }
                }
            }
            Ok(())
        });
        owners
    }
}
