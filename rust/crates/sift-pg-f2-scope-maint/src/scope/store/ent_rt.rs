use super::absorb::sift_f2s_patch_counted;
use super::absorb::sift_rs_f2b_exclude_absorbed;
use super::caches::CSiftScopeSpan;
use super::map_rows::sift_rs_f2b_maps_decode;
use super::mem_replace::sift_rs_f2b_mem_ints;
use super::pg_leaf::sift_pg_rel_locator_hash;
#[cfg(feature = "testing")]
use super::slot_abi::count_nonmember_decode;
use super::slot_abi::{
    CGranViewWrap, SiftScopeRowsFullC, count_member_first_skip, sift_pg_w5a_col_map_info, sift_pg_w5a_granule_point_f8,
    sift_pg_w5a_granule_point_ints, sift_pg_w5a_note_decoded, slot_part_open,
};
use super::slot_meta_rt::{sift_f2s_slot_gdir, sift_f2s_slot_phys, sift_f2s_slot_zone};
use super::slot_rt::{
    sift_f2s_members_any_owned, sift_f2s_slot_leaf_exact, sift_f2s_view_open, sift_f2s_view_project_all,
    sift_f2s_view_project_member,
};
use super::structs::{CScopeExcl, CScopeParts, CScopeSlot};
use super::twohop_rt::load_pairs;
#[cfg(feature = "testing")]
use crate::cube::abi::SiftScopePairProbeC;
pub(crate) use crate::f2::consts::SIFT_F2S_NEED_TIME;
use crate::f2::cube::abi::SiftScopeOwnersC;
use crate::f2::cube::abi::{SiftScopeNeedMaskC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners, sift_rs_f2a_spm_owns_key,
};
pub(crate) use crate::f2::scope::common::SIFT_F2S_NEED_MEMBER;
use crate::scope::store::Phase;
use crate::scope::store::cfg::maps::sift_rs_f2b_maps_want;
use crate::scope::store::cfg::structs::{
    CChunkRef, CGranuleView, CScopeCfgFull, base_measures_of, sift_pg_granule_f8, sift_pg_granule_ints,
    sift_pg_store_is_table,
};
use crate::scope::store::delta::rt::sift_pg_mcxt_of;
use crate::scope::store::dims::decode_rt::{sift_f2s_dims_decode, sift_f2s_dims_want};
use crate::scope::store::dims::ent_slot::{CLeafShapeAcc, sift_rs_f2b_leaf_shape_step, sift_rs_f2b_scale_i64_inplace};
use crate::scope::store::dims::slot_ent::{
    F2bDecodeSelInC, F2bDecodeSelPlanC, sift_rs_f2b_invert_nulls, sift_rs_f2b_plan_decode_sel,
};
use crate::scope::store::list::decode_rt::sift_f2s_lists_decode;
use crate::scope::store::list::meas_rt::{sift_f2s_lists_want, sift_pg_w4_granule_tags};
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::pg::pred::ScopePredicate;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::dims_slot_ent_exec::{ent_owns_any_mem, mark_project_want_base};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::RegisteredSnap;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
pub(crate) const SIFT_F2S_NEED_DIMS: u32 = 4;
pub(crate) const SIFT_F2S_NEED_MEAS: u32 = 8;
pub(crate) use crate::f2::scope::common::SIFT_F2S_NEED_ALL;
pub(crate) const DEC_BATCH: u32 = 1;
pub(crate) const DEC_MEMBER_FIRST: u32 = 2;
pub(crate) const DEC_REUSE_MEMBER: u32 = 4;
use crate::f2::scope::common::{SIFT_CHUNK_HAS_OVERFLOW, SIFT_CMAP_DIRECT};
impl CScopeParts {
    pub(crate) unsafe fn allocate(
        rel: &HostRel,
        store: &mut sift_pg_table::types::CSiftF2Store,
        heap: &HostRel,
        sc: &CScopeCfgFull,
        snap: &sift_abi::HostSnap,
        pm: *mut SiftScopePairMapC,
        nparts: i32,
    ) -> Result<*mut Self, sift_host::SiftError> {
        use sift_pg_base::pg::alloc_typed;
        let raw = alloc_typed::<Self>(1, true)?;
        let p = unsafe { &mut *raw };
        p.s = alloc_typed::<CScopeSlot>(nparts.max(1) as usize, false)?;
        p.excl_leaf = -1;
        let all = CSiftScopeSpan { lo: 0, hi: 0, all: true, hi_open: false, pad: [0; 6] };
        p.gone_span.set(all);
        p.added_span = all;
        p.need = crate::f2::cube::delta::need_all_mask();
        p.cap = nparts;
        p.cx = unsafe { sift_pg_mcxt_of(raw) };
        unsafe { p.bind_relation(rel) };
        p.heap = heap.as_ptr();
        unsafe { p.bind(store, sc) };
        p.snap = snap.as_ptr();
        p.pm.set(pm);
        for held in &p.xcache {
            held.set(CScopeExcl { slot: -1, ..held.get() });
        }
        unsafe {
            sift_pg_rel_locator_hash(Some(rel), &mut p.locator, &mut p.rel_hash);
            p.predicate = ScopePredicate::of(p)?;
        }
        Ok(raw)
    }
}
pub(crate) unsafe fn parts_new(
    rel: &HostRel,
    store: &mut sift_pg_table::types::CSiftF2Store,
    heap: &HostRel,
    sc: &CScopeCfgFull,
    snap: &sift_abi::HostSnap,
    pm: *mut SiftScopePairMapC,
    nparts: i32,
) -> *mut CScopeParts {
    unsafe { crate::pg_result_val(Some(rel), || CScopeParts::allocate(rel, store, heap, sc, snap, pm, nparts)) }
}
pub(crate) unsafe fn parts_pairs(p: &CScopeParts) -> *mut SiftScopePairMapC {
    unsafe {
        if p.pm.get().is_null() && p.pair_gen != 0 {
            p.pm.set(crate::pg_result_val(p.base_relation(), || super::pairs_rt::object_pairs(p)).cast());
        }
        if p.pm.get().is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            let sc = p.cfg();
            let owner = p.owner();
            let mut out_pm = ptr::null_mut();
            {
                crate::pg_try_fn(p.relation().as_ptr(), || {
                    let latest = if p.snap.is_null() { Some(RegisteredSnap::latest()?) } else { None };
                    let snap = latest.as_ref().map_or(p.snap, |snap| snap.as_ptr());
                    out_pm = load_pairs(&*p.heap, owner, sc, snap, p.km, false)?;
                    Ok(())
                });
                drop(_mcxt);
            }
            p.pm.set(out_pm);
        }
        p.pm.get()
    }
}

#[derive(Copy, Clone)]
struct RowSel<'a> {
    rows: Option<&'a [u16]>,
    n: u32,
}
impl RowSel<'_> {
    unsafe fn decode<T>(
        self,
        f: impl FnOnce(*mut T, *mut bool) -> Result<(), sift_host::SiftError>,
    ) -> (*const T, *const u8) {
        use crate::f2::scope::store::common::host_palloc;
        let cap = self.n.max(1) as usize;
        unsafe {
            crate::pg_result_val(None, || {
                let values = host_palloc(cap * size_of::<T>(), false)?.cast::<T>();
                let nulls = host_palloc(cap, false)?.cast::<bool>();
                f(values, nulls)?;
                Ok((values.cast_const(), nulls.cast_const().cast()))
            })
        }
    }
    unsafe fn ints(self, v: &CGranuleView, leaf: i32) -> (*const i64, *const u8) {
        unsafe {
            self.decode(|o, nl| match self.rows {
                Some(rows) => sift_pg_w5a_granule_point_ints(v, leaf, rows.as_ptr(), rows.len() as u16, o, nl),
                None => sift_pg_granule_ints(v, leaf, o, nl),
            })
        }
    }
    unsafe fn measure(self, v: &CGranuleView, leaf: i32, float: bool) -> (*const i64, *const u8) {
        unsafe {
            if !float {
                return self.ints(v, leaf);
            }
            let (values, nulls) = self.decode::<f64>(|o, nl| match self.rows {
                Some(rows) => sift_pg_w5a_granule_point_f8(v, leaf, rows.as_ptr(), rows.len() as u16, o, nl),
                None => sift_pg_granule_f8(v, leaf, o, nl),
            });
            (values.cast(), nulls)
        }
    }
    unsafe fn scaled(self, v: &CGranuleView, leaf: i32, unit: i64) -> (*const i64, *const u8) {
        unsafe {
            let (t, nulls) = self.ints(v, leaf);
            sift_rs_f2b_scale_i64_inplace(opt_slice_mut(t.cast_mut(), self.n as usize), self.n, unit);
            (t, nulls)
        }
    }
}
unsafe fn phys_cfg(p_ptr: &CScopeParts, s: &CScopeSlot) -> CScopeCfgFull {
    unsafe {
        let mut c: CScopeCfgFull = ptr::read(p_ptr.cfg());
        c.member_leaf = sift_f2s_slot_phys(p_ptr, s, c.member_leaf);
        if c.time_leaf >= 0 {
            c.time_leaf = sift_f2s_slot_phys(p_ptr, s, c.time_leaf);
        }
        for q in 1..(c.nrings.max(0) as usize).min(4) {
            c.ring_leaf[q - 1] = sift_f2s_slot_phys(p_ptr, s, c.ring_leaf[q - 1]);
        }
        for d in 0..usize::from(c.shape.ndims).min(8) {
            c.dim_leaf[d] = sift_f2s_slot_phys(p_ptr, s, c.dim_leaf[d]);
        }
        for m in 0..base_measures_of(&c).max(0) as usize {
            c.meas_leaf[m] = sift_f2s_slot_phys(p_ptr, s, c.meas_leaf[m]);
        }
        c
    }
}
pub(crate) unsafe fn sift_f2s_project_want(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    sc: &CScopeCfgFull,
    mask: SiftScopeNeedMaskC,
    need: u32,
    want_extra: u8,
    excl_phys: i32,
    want: &mut [bool],
) {
    unsafe {
        Phase::ProjectWant.visit();
        let part = slot_part_open(p_ptr, s);
        let ncols = u32::from((*part).hdr().ncols);
        mark_project_want_base(
            &mut want[..ncols as usize],
            sc.member_leaf,
            sc.time_leaf,
            excl_phys,
            (need & SIFT_F2S_NEED_MEMBER) != 0,
            (need & SIFT_F2S_NEED_TIME) != 0,
            (need & SIFT_F2S_NEED_MEAS) != 0,
            mask.meas_mask.to_wire(),
            &sc.meas_leaf[..base_measures_of(sc).max(0) as usize],
            &sc.ring_leaf[..(sc.nrings - 1).max(0) as usize],
            want_extra,
        );
        if (need & SIFT_F2S_NEED_DIMS) != 0 {
            sift_f2s_dims_want(p_ptr, s, mask.dim_mask, want);
        }
        if (need & SIFT_F2S_NEED_MEAS) != 0 {
            let mm = CSiftMeasMask { w: mask.map_mask.w };
            crate::pg_try_fn(p_ptr.relation().as_ptr(), || sift_rs_f2b_maps_want(p_ptr, s, mm, want));
            sift_f2s_lists_want(p_ptr, s, mm, want);
        }
    }
}
#[cfg(feature = "testing")]
pub(crate) fn with_probe_quiet<R>(p: &CScopeParts, f: impl FnOnce() -> R) -> R {
    unsafe {
        let pr =
            if !p.pm.get().is_null() { (*p.pm.get()).probe.cast::<SiftScopePairProbeC>() } else { ptr::null_mut() };
        let saved = if !pr.is_null() {
            let pr_ref = &mut *pr;
            let q = pr_ref.quiet;
            pr_ref.quiet = true;
            q
        } else {
            false
        };
        let r = f();
        if !pr.is_null() {
            (*pr).quiet = saved;
        }
        r
    }
}
unsafe fn decode_member_col(
    _part: u64,
    _g: u32,
    sc: &CScopeCfgFull,
    v: &CGranuleView,
    sel: RowSel<'_>,
) -> (*const i64, *const u8) {
    unsafe {
        #[cfg(feature = "testing")]
        super::pg_leaf::debug2_str(&format!("scope member decode: part={_part} g={_g}"));
        if !sc.mem.is_null() {
            let mut out = ptr::null();
            let mut nulls = ptr::null();
            crate::pg_try_fn(core::ptr::null_mut(), || {
                sift_rs_f2b_mem_ints(
                    sc.mem.cast(),
                    core::ptr::from_ref(v).cast(),
                    sc.member_leaf,
                    sel.rows.map_or(ptr::null(), <[u16]>::as_ptr),
                    sel.n,
                    &mut nulls,
                    &mut out,
                )
            });
            (out, nulls)
        } else {
            sel.ints(v, sc.member_leaf)
        }
    }
}
pub(crate) unsafe fn decode_sel(
    p: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    rows: Option<&[u16]>,
    need: u32,
    dflags: u32,
    r: &mut SiftScopeRowsFullC,
) {
    unsafe {
        Phase::DecodeSel.visit();
        let ph = phys_cfg(p, s);
        let part = slot_part_open(p, s);
        let ncols = (*part).hdr().ncols as usize;
        use sift_pg_base::pg::{McxtOps, McxtRef};
        let scratch = McxtRef::from_raw(ptr::null_mut());
        let mut want = crate::pg_result_val(p.base_relation(), || scratch.zeroed_slice::<bool>(ncols.max(1)));
        let want_extra = r.want_extra;
        let mask = if r.has_need { r.need } else { p.need };
        let em_needed = super::slot_rt::sift_f2s_em_needed(p);
        let gidx = s.base.wrapping_add(g.wrapping_sub(s.phys_first));
        let held_members = p.member_rows.held(gidx).filter(|held| !held.members.is_null());
        let din = F2bDecodeSelInC {
            need,
            dflags,
            excl_leaf: p.excl_leaf,
            g,
            phys_first: s.phys_first,
            base: s.base,
            mem_gidx: gidx,
            dset_filter_meas: ph.dset_filter_meas as i16,
            ndsets: ph.shape.ndsets,
            has_at: rows.is_some(),
            r_want_filter: r.want_filter,
            em_needed,
            has_mem_gidx: held_members.is_some(),
            has_pm: !p.pm.get().is_null(),
            has_mem_codec: !ph.mem.is_null(),
            pad: [0; 3],
            meas_mask: mask.meas_mask,
            map_mask: mask.map_mask,
        };
        let mut dp = F2bDecodeSelPlanC::default();
        sift_rs_f2b_plan_decode_sel(&din, &mut dp);
        let excl_phys = if dp.want_filter { sift_f2s_slot_phys(p, s, p.excl_leaf) } else { -1 };
        Phase::ProjectDecodeSel.visit();
        sift_f2s_project_want(p, s, &ph, mask, dp.project_need, want_extra, excl_phys, &mut want);
        let mut gv: CGranViewWrap = FromZeros::new_zeroed();
        crate::pg_result(p.relation().as_ptr(), || {
            sift_f2s_view_open(
                &mut gv,
                p,
                s,
                g,
                &mut want,
                dp.batch,
                dp.member_first,
                if dp.reuse { -1 } else { ph.member_leaf },
                excl_phys,
            )
        });
        let sel = RowSel { rows, n: rows.map_or(u32::from(gv.gd.nrows), |rows| rows.len() as u32) };
        *r = SiftScopeRowsFullC::default();
        r.n = sel.n;
        r.want_extra = want_extra;
        r.want_filter = dp.want_filter;
        r.dset_filter_meas_p1 = dp.dset_p1;
        if let (true, Some(held)) = (dp.reuse, held_members) {
            (r.member, r.member_null) = (held.members, held.nulls);
        }
        if excl_phys >= 0 {
            let (_, enl) = sel.ints(&gv.v, excl_phys);
            let mut ex: *mut u8 = ptr::null_mut();
            pg_rs_call(p.relation().as_ptr(), |eb| {
                ex = crate::f2::scope::store::common::host_alloc_cur(sel.n.max(1) as usize, false, eb).cast();
                if ex.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
            });
            sift_rs_f2b_invert_nulls(opt_slice(enl, sel.n as usize), sel.n, opt_slice_mut(ex, sel.n as usize));
            r.excluded = ex;
        } else if dp.want_filter {
            let mut mn = false;
            sift_pg_w5a_col_map_info(s.map.get(), p.excl_leaf, ptr::null_mut(), ptr::null_mut(), &mut mn);
            if !mn {
                mark_all_excluded(p.relation(), sel.n.max(1) as usize, r);
            }
        }
        crate::pg_try_fn(p.relation().as_ptr(), || sift_rs_f2b_exclude_absorbed(p, s, g, rows, sel.n, r));
        let rows_left = p.predicate().is_none_or(|predicate| {
            crate::pg_result_val(p.base_relation(), || {
                predicate.filter(p, s, &gv.v, rows, sel.n as usize, &mut r.excluded)
            })
        });
        if !rows_left {
            if dp.batch {
                r.n = 0;
                return;
            }
        }
        if dp.member_first {
            if r.member.is_null() {
                sift_f2s_view_project_member(&mut gv, ph.member_leaf);
                (r.member, r.member_null) = decode_member_col(s.part_id, g, &ph, &gv.v, sel);
            }
            if !sift_f2s_members_any_owned(p, r, true) {
                count_member_first_skip();
                sift_pg_w5a_note_decoded(s.part_id, r.n);
                return;
            }
        }
        sift_f2s_view_project_all(&mut gv);
        if (need & SIFT_F2S_NEED_MEMBER) != 0 && r.member.is_null() {
            (r.member, r.member_null) = decode_member_col(s.part_id, g, &ph, &gv.v, sel);
        }
        #[cfg(feature = "testing")]
        if dp.batch
            && rows.is_none()
            && !dp.member_first
            && (need & SIFT_F2S_NEED_MEMBER) != 0
            && (need & !SIFT_F2S_NEED_MEMBER) != 0
            && !p.pm.get().is_null()
            && !em_needed
            && !with_probe_quiet(p, || sift_f2s_members_any_owned(p, r, false))
        {
            count_nonmember_decode();
        }
        if ph.time_leaf >= 0 && (need & SIFT_F2S_NEED_TIME) != 0 {
            (r.time, r.time_null) = sel.scaled(&gv.v, ph.time_leaf, ph.time_unit);
        }
        for q in 1..(ph.nrings.max(0) as usize).min(4) {
            if ((want_extra >> (q - 1)) & 1) != 0 {
                (r.extra[q - 1], r.extra_null[q - 1]) = sel.scaled(&gv.v, ph.ring_leaf[q - 1], ph.ring_unit[q - 1]);
            }
        }
        if (need & SIFT_F2S_NEED_DIMS) != 0 {
            sift_f2s_dims_decode(p, s, &gv.v, rows, sel.n, mask.dim_mask, r);
        }
        let bm = base_measures_of(&ph).max(0) as usize;
        let meas_mm = CSiftMeasMask { w: mask.meas_mask.w };
        let float_mm = CSiftMeasMask { w: ph.shape.float_meas.w };
        if (need & SIFT_F2S_NEED_MEAS) != 0 {
            let chunks_hdr = gv.v.hdr.add(1).cast::<CChunkRef>();
            for m in 0..bm {
                let phys = ph.meas_leaf[m];
                if !meas_mm.test(m as u32) || phys < 0 {
                    continue;
                }
                (r.meas[m], r.meas_null[m]) = sel.measure(&gv.v, phys, float_mm.test(m as u32));
                if ((*chunks_hdr.add((phys + 1) as usize)).flags & SIFT_CHUNK_HAS_OVERFLOW) != 0 {
                    r.meas_null[m] = crate::pg_result_val(p.base_relation(), || {
                        let mut tag = scratch.zeroed_slice::<u8>(gv.gd.nrows.max(1) as usize)?;
                        sift_pg_w4_granule_tags(&gv.v, phys, tag.as_mut_ptr())?;
                        let un = scratch.alloc_zeroed_slice::<u8>(sel.n.max(1) as usize)?;
                        sift_f2_scope_store::ent_slot_alg::rewrite_overflow_nulls(
                            opt_slice(r.meas_null[m], sel.n as usize),
                            &tag[..gv.gd.nrows as usize],
                            rows,
                            &mut un[..sel.n as usize],
                        );
                        Ok(un.as_ptr())
                    });
                }
            }
            sift_f2s_patch_counted(p, s, g, rows, sel.n, meas_mm, r);
            let map_mm = CSiftMeasMask { w: mask.map_mask.w };
            if map_mm.any() {
                crate::pg_try_fn(p.relation().as_ptr(), || sift_rs_f2b_maps_decode(p, s, &gv.v, rows, map_mm, r));
                sift_f2s_lists_decode(p, s, &gv.v, rows, map_mm, r);
            }
        }
        sift_pg_w5a_note_decoded(s.part_id, r.n);
    }
}
pub(crate) unsafe fn sift_f2s_leaf_shape(p_ptr: &CScopeParts, leaf: i32, sh: *mut [u64; 4]) {
    unsafe {
        let (p, mut acc) = (p_ptr, CLeafShapeAcc::default());
        for i in 0..p.n.get().max(0) as usize {
            let s = &p.slots()[i];
            let gdir = sift_f2s_slot_gdir(p_ptr, s);
            let (pf, ng) = (s.phys_first, s.ng);
            for off in 0..ng {
                let g = pf + off;
                let z = sift_f2s_slot_zone(p_ptr, s, leaf, g);
                sift_rs_f2b_leaf_shape_step(
                    &mut acc,
                    u32::from((*gdir.add(g as usize)).nrows),
                    z.nnull,
                    z.flags,
                    z.lo_bits as i64,
                    z.hi_bits as i64,
                );
            }
        }
        *sh = [acc.nrows, acc.nnull, acc.nzones, acc.nrise];
    }
}
pub(crate) unsafe fn sift_f2s_leaf_direct(p: &CScopeParts, leaf: i32) -> bool {
    unsafe {
        if !sift_pg_store_is_table(p.store_ptr()) {
            return true;
        }
        for i in 0..p.n.get().max(0) as usize {
            let s = &p.slots()[i];
            let phys = sift_f2s_slot_phys(p, s, leaf);
            let mut mode = SIFT_CMAP_DIRECT as i32;
            sift_pg_w5a_col_map_info(s.map.get(), leaf, ptr::null_mut(), &mut mode, ptr::null_mut());
            if phys < 0 || mode != SIFT_CMAP_DIRECT as i32 || !sift_f2s_slot_leaf_exact(p, s, phys) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2s_parts_exact(p_ptr: &CScopeParts) -> bool {
    unsafe {
        let sc = p_ptr.cfg();
        if !sift_f2s_leaf_direct(p_ptr, sc.member_leaf)
            || (sc.time_leaf >= 0 && !sift_f2s_leaf_direct(p_ptr, sc.time_leaf))
        {
            return false;
        }
        for d in 0..usize::from(sc.shape.ndims).min(8) {
            if !sift_f2s_leaf_direct(p_ptr, sc.dim_leaf[d]) {
                return false;
            }
        }
        for m in 0..base_measures_of(sc).max(0) as usize {
            if !sift_f2s_leaf_direct(p_ptr, sc.meas_leaf[m]) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2s_owns(p: &CScopeParts, member: i64, key: i64) -> bool {
    unsafe {
        let pm = parts_pairs(p);
        let mut owns = false;
        crate::pg_result(p.relation().as_ptr(), || sift_rs_f2a_spm_owns_key(&*pm, member, key, &mut owns));
        owns
    }
}
/// Whether `member` belongs to one of the keys read.
pub(crate) unsafe fn sift_f2s_owns_any(p: &CScopeParts, member: i64) -> bool {
    // SAFETY: the parts are those of an open scope, and each array of the pairs has the length it says.
    unsafe {
        let (keys, pm_ptr) = (&p.keys[..], parts_pairs(p));
        let pm = &*pm_ptr;
        if pm.probe.is_null() && pm.base.is_null() {
            return ent_owns_any_mem(
                opt_slice(pm.member_ids, pm.nmembers as usize),
                opt_slice(pm.offsets, pm.nmembers as usize + 1),
                opt_slice(pm.key_ordinals, pm.npairs as usize),
                opt_slice(pm.scope_keys, pm.nkeys as usize),
                member,
                keys,
            );
        }
        crate::pg_result_val(p.base_relation(), || {
            let mut it: SiftScopeOwnersC = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_rs_f2a_spm_owners(&*pm_ptr, member, &mut it)?;
            if it.end - it.pos > keys.len() as u64 {
                for &key in keys {
                    let mut hit = false;
                    sift_rs_f2a_spm_owns_key(&*pm_ptr, member, key, &mut hit)?;
                    if hit {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            loop {
                let (mut ord, mut has, mut key) = (0, false, 0);
                sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has)?;
                if !has {
                    return Ok(false);
                }
                sift_rs_f2a_spm_key_of(&*pm_ptr, ord, &mut key)?;
                if keys.binary_search(&key).is_ok() {
                    return Ok(true);
                }
            }
        })
    }
}
unsafe fn mark_all_excluded(rel: &HostRel, n: usize, r: &mut SiftScopeRowsFullC) {
    unsafe {
        pg_rs_call(rel.as_ptr(), |eb| {
            let ex = super::common::host_alloc_cur(n.max(1), false, eb).cast::<u8>();
            if ex.is_null() {
                return SiftStatus::ErrOom;
            }
            sift_pg_base::guard::opt_slice_mut(ex.cast::<u8>(), n).fill(1);
            r.excluded = ex;
            SiftStatus::Ok
        });
    }
}
