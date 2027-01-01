#![allow(private_interfaces)]
pub(super) use super::absorb::{sift_f2s_absorbed_count, sift_f2s_view_counts_cells};
pub(super) use super::ent_rt::{
    DEC_BATCH, DEC_MEMBER_FIRST, DEC_REUSE_MEMBER, SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_F2S_NEED_TIME,
    decode_sel, parts_pairs,
};
pub(super) use super::maps_rt::sift_f2s_member_mask;
pub(super) use super::scratch::MemberRows;
pub(super) use super::sibling_preagg_rt::sift_f2s_part_preagg;
pub(super) use super::slot_abi::{CSiftZone, scale_time_i64};
pub(super) use super::slot_meta_rt::{sift_f2s_preagg_single_day, sift_f2s_slot_gdesc, sift_f2s_slot_zone};
pub(super) use super::slot_rt::sift_f2s_slot_of;
pub(super) use super::structs::CScopeParts;
use crate::cube::abi::{
    SiftEntHomeC, SiftScopeGranCubeC, SiftScopeGranHeadC, SiftScopeGranSourceC, SiftScopeRowsFullC, SiftScopeTailC,
    SiftScopeZoneC,
};
use crate::cube::gran_source::{GranuleOps, MemberOps, SourceOps};
pub(crate) use crate::f2::cube::api_io::sift_scube_init;
use crate::f2::cube::api_io::{sift_scube_add_rows, sift_sday_add_rows, sift_smonth_add_rows};
pub(super) use crate::f2::cube::cube::{sift_scube_clear, sift_smonth_clear, sift_smonth_init};
pub(super) use crate::f2::cube::dayblock::{sift_sday_clear, sift_sday_init};
pub(super) use crate::f2::cube::pairmap::sift_rs_f2a_spm_primary_key;
use crate::f2::scope::common::{SIFT_F2S_VIEW_OLD, SIFT_F2S_VIEW_TAKEN};
pub(super) use crate::scope::store::dims::ent_slot::sift_rs_f2b_tail_ring_topk;
pub(super) use core::ffi::c_void;
pub(super) use core::ptr;
pub(super) use sift_abi::format::SIFT_ZONE_NONE;
use sift_host::SiftError;
pub(super) unsafe fn with_reset_gcx<R>(p: &CScopeParts, f: impl FnOnce() -> R) -> R {
    unsafe {
        let gcx = crate::pg_result_val(p.rel.cast::<sift_abi::HostRel>().as_ref(), || p.granule_cx());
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
unsafe fn src_head(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, SiftError> {
    unsafe {
        let sc = p.cfg();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p, gidx, &mut g);
        let mut h = SiftScopeGranHeadC {
            nrows: u32::from((*sift_f2s_slot_gdesc(p, s, g)).nrows),
            member: zone_of(&sift_f2s_slot_zone(p, s, sc.member_leaf, g), 1),
            nabsorbed: sift_f2s_absorbed_count(p, s, g),
            ..Default::default()
        };
        if sc.time_leaf >= 0 {
            h.time = zone_of(&sift_f2s_slot_zone(p, s, sc.time_leaf, g), sc.time_unit);
        }
        if p.excl_leaf >= 0 {
            h.has_filter_zone = true;
            h.filter = zone_of(&sift_f2s_slot_zone(p, s, p.excl_leaf, g), 1);
        }
        for q in 1..(sc.nrings.max(0) as usize).min(4) {
            h.extra_topk[q - 1] = zone_of(&sift_f2s_slot_zone(p, s, sc.ring_leaf[q - 1], g), sc.ring_unit[q - 1]);
        }
        Ok(h)
    }
}
unsafe fn src_cube(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranCubeC, SiftError> {
    unsafe {
        let sc = p.cfg();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p, gidx, &mut g);
        let p_cx = p.cx;
        let _mcxt_old_cx = sift_pg_base::pg::PgMcxtGuard::switch(p_cx);
        #[cfg(feature = "testing")]
        if !p.build.is_null() && !p.pm.get().is_null() && !super::slot_abi::sift_pg_w5a_scope_build_em_live(&*p.build) {
            let mz = sift_f2s_slot_zone(p, s, sc.member_leaf, g);
            if (mz.flags & SIFT_ZONE_NONE) == 0
                && mz.nnull == 0
                && mz.lo_bits == mz.hi_bits
                && !super::ent_rt::with_probe_quiet(p, || super::slot_rt::sift_f2s_member_owned(p, mz.lo_bits as i64))
            {
                super::slot_abi::count_sparse_cube_read();
            }
        }
        let (all_p, months_p, days_p) =
            (p.all.as_ptr(), p.months.as_ptr().cast::<c_void>(), p.days.as_ptr().cast::<c_void>());
        let live = p.cube_live.as_ptr();
        if *live {
            sift_scube_clear(&mut *all_p);
            sift_smonth_clear(&mut *months_p.cast());
            sift_sday_clear(&mut *days_p.cast());
        } else {
            sift_scube_init(&mut *all_p, sc.shape);
            sift_smonth_init(months_p.cast());
            sift_sday_init(days_p.cast());
            *live = true;
        }
        let used_preagg = sift_f2s_absorbed_count(p, s, g) == 0
            && !sift_f2s_view_counts_cells(p, s)
            && sift_f2s_preagg_single_day(p, s, g, &mut *all_p, months_p, days_p);
        if !used_preagg {
            let last = p.last_rows.get(p, c"sift scope last granule", (gidx, p.view.get()), || {
                super::scratch::CubeRows::decode(p, s, g)
            })?;
            let last_r = last.rows();
            let n = last_r.n;
            sift_scube_add_rows(&mut *all_p, &*ptr::from_ref(last_r).cast(), ptr::null(), n, &sc.bin_cut);
            if sc.time_leaf >= 0 {
                sift_smonth_add_rows(
                    months_p.cast(),
                    sc.shape,
                    &*ptr::from_ref(last_r).cast(),
                    ptr::null(),
                    n,
                    &sc.bin_cut,
                );
                sift_sday_add_rows(
                    &mut *days_p.cast(),
                    sc.shape,
                    &*ptr::from_ref(last_r).cast(),
                    ptr::null(),
                    n,
                    &sc.bin_cut,
                );
            }
        }
        drop(_mcxt_old_cx);
        Ok(SiftScopeGranCubeC { all: all_p, months: months_p.cast(), days: days_p.cast() })
    }
}
unsafe fn src_rows(p: &CScopeParts, gidx: u32, r: &mut SiftScopeRowsFullC) -> Result<(), SiftError> {
    unsafe {
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p, gidx, &mut g);
        let flags = DEC_BATCH | DEC_REUSE_MEMBER | DEC_MEMBER_FIRST;
        with_reset_gcx(p, || {
            decode_sel(p, s, g, None, SIFT_F2S_NEED_ALL, flags, r);
        });
        Ok(())
    }
}
unsafe fn src_tail_ring(p: &CScopeParts, gidx: u32, ring: u32, out: &mut [SiftScopeTailC]) -> Result<u32, SiftError> {
    unsafe {
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p, gidx, &mut g);
        Ok(with_reset_gcx(p, || {
            let mut r: SiftScopeRowsFullC = sift_pg_base::zero::FromZeros::new_zeroed();
            r.want_extra = if ring > 0 { 1u8 << (ring - 1) } else { 0 };
            let last = p.last_rows.held((gidx, p.view.get()));
            if let Some(last) = last.filter(|last| ring == 0 || last.rows().want_extra & (1u8 << (ring - 1)) != 0) {
                r = *last.rows();
            } else {
                decode_sel(p, s, g, None, if ring == 0 { SIFT_F2S_NEED_TIME } else { 0 }, 0, &mut r);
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
unsafe fn src_runs(p: &CScopeParts, gidx: u32, out: &mut [SiftEntHomeC]) -> Result<u32, SiftError> {
    unsafe {
        let sc = p.cfg();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p, gidx, &mut g);
        let pm = parts_pairs(p);
        let home = |entity_id: i64| -> Result<SiftEntHomeC, SiftError> {
            let (mut home, mut multi) = (0i64, false);
            sift_rs_f2a_spm_primary_key(&*pm, entity_id, Some(&mut multi), &mut home)?;
            Ok(SiftEntHomeC { entity_id, home })
        };
        let z = sift_f2s_slot_zone(p, s, sc.member_leaf, g);
        if (z.flags & SIFT_ZONE_NONE) == 0 && z.nnull == 0 && z.lo_bits == z.hi_bits {
            out[0] = home(z.lo_bits as i64)?;
            return Ok(1);
        }
        let held = p.member_rows.get(p, c"sift scope member", gidx, || {
            let mut r: SiftScopeRowsFullC = sift_pg_base::zero::FromZeros::new_zeroed();
            let batch = if p.build.is_null() { 0 } else { DEC_BATCH };
            decode_sel(p, s, g, None, SIFT_F2S_NEED_MEMBER, batch, &mut r);
            MemberRows { n: r.n, members: r.member, nulls: r.member_null }
        })?;
        let members = sift_f2_scope_store::ent_slot_alg::dedup_nonnull_i64(
            sift_pg_base::guard::opt_slice(held.members, held.n as usize),
            sift_pg_base::guard::opt_slice(held.nulls, held.n as usize),
        );
        let n = members.len() as u32;
        for (run, &member) in out[..n as usize].iter_mut().zip(&members) {
            *run = home(member)?;
        }
        Ok(n)
    }
}
static PARTS_OPS: SourceOps = SourceOps::Scope(GranuleOps {
    head: src_head,
    rows: Some(src_rows),
    cube: Some(src_cube),
    member_mask: Some(sift_f2s_member_mask),
    members: Some(MemberOps { runs: src_runs, tail_ring: src_tail_ring, part_preagg: sift_f2s_part_preagg }),
});
static OLD_OPS: SourceOps = SourceOps::Scope(GranuleOps {
    head: view_head::<SIFT_F2S_VIEW_OLD>,
    rows: Some(view_rows::<SIFT_F2S_VIEW_OLD>),
    cube: Some(view_cube),
    member_mask: Some(sift_f2s_member_mask),
    members: None,
});
static TAKEN_OPS: SourceOps = SourceOps::Scope(GranuleOps {
    head: view_head::<SIFT_F2S_VIEW_TAKEN>,
    rows: Some(view_rows::<SIFT_F2S_VIEW_TAKEN>),
    cube: None,
    member_mask: Some(sift_f2s_member_mask),
    members: None,
});
fn in_view<T>(p: &CScopeParts, view: i32, read: impl FnOnce() -> T) -> T {
    let previous = p.view.replace(view);
    let out = read();
    p.view.set(previous);
    out
}
unsafe fn view_head<const VIEW: i32>(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, SiftError> {
    unsafe { in_view(p, VIEW, || src_head(p, gidx)) }
}
unsafe fn view_rows<const VIEW: i32>(p: &CScopeParts, gidx: u32, r: &mut SiftScopeRowsFullC) -> Result<(), SiftError> {
    unsafe { in_view(p, VIEW, || src_rows(p, gidx, r)) }
}
unsafe fn view_cube(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranCubeC, SiftError> {
    unsafe { in_view(p, SIFT_F2S_VIEW_OLD, || src_cube(p, gidx)) }
}
pub(crate) unsafe fn sift_f2s_source(p: &CScopeParts) -> SiftScopeGranSourceC {
    unsafe { SiftScopeGranSourceC::new(p, &PARTS_OPS) }
}
/// The rows the old object counts, and those of them the parts no longer count.
pub(crate) unsafe fn changed_sources(p: &CScopeParts) -> (SiftScopeGranSourceC, SiftScopeGranSourceC) {
    let source = |ops| unsafe { SiftScopeGranSourceC::new(p, ops) };
    (source(&OLD_OPS), source(&TAKEN_OPS))
}
