use super::cube_overlay_scan::mark_leaf;
use crate::c::CAbiHost;
use crate::f2::consts::{SIFT_SMETA_LIST_CUBE, SIFT_SMETA_MEMBER_LIST_CUBE};
use crate::f2::cube::abi::{Section, SiftScopeMetaC, SiftScopeOwnersC, SiftScopeRowsFullC};
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use crate::scope::store::absorb::sift_rs_f2b_exclude_absorbed;
use crate::scope::store::cfg::rt::sift_f2b_hook_cfg_kept;
use crate::scope::store::cfg::structs::{
    CF2Store, CF2sGranView, CGranuleView, CScopeCfgFull, sift_pg_build_set_list_cube, sift_pg_def_map_key,
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_granule_tags_exact,
    sift_pg_slot_phys_direct, sift_pg_view_open_project,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
use crate::scope::store::list::cube_dim::{GranuleDimValues, SlcDimConfig};
use crate::scope::store::list::cube_lookup::{SLC_GRP_LIST_LOOKUP, SlcLookupState};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::maps_rt::scale_time;
use crate::scope::store::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use crate::scope::store::structs::{CScopeParts, CScopeSlot, ScopeHandle};
use crate::scope::store::syn_rt::CSiftF2ScopeLayout;
use crate::scope::store::types::CScopeCursor;
use core::ffi::c_char;
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT8,
};
use sift_f2_cube::list_cube::{ListCubeBuilder, ListCubeReader, SiftScopeListCubeGroup};
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
/// The list cubes of one build: one by scope key and, with list measures, one by member.
struct ListCubeBuilders {
    keys: ListCubeBuilder,
    members: Option<ListCubeBuilder>,
}

impl ListCubeBuilders {
    fn new(groups: &[CSiftScopeListCubeGroup], by_member: bool) -> Self {
        Self { keys: list_cube_builder(groups, by_member), members: by_member.then(|| list_cube_builder(groups, true)) }
    }
    fn each(&mut self) -> impl Iterator<Item = &mut ListCubeBuilder> {
        core::iter::once(&mut self.keys).chain(self.members.as_mut())
    }
    fn invalidate(&mut self, gi: u8) {
        self.each().for_each(|builder| builder.invalidate(gi));
    }
    fn finish(self) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>), sift_host::SiftError> {
        let keys = self.keys.finish(Some(&CAbiHost))?;
        let members = self.members.map(|builder| builder.finish(Some(&CAbiHost))).transpose()?;
        Ok((keys, members.flatten()))
    }
}

pub(super) fn list_cube_builder(groups: &[CSiftScopeListCubeGroup], by_day: bool) -> ListCubeBuilder {
    let groups: Vec<_> = groups.iter().map(SiftScopeListCubeGroup::from).collect();
    let mut builder = ListCubeBuilder::new(&groups);
    builder.set_day_bucketed(by_day);
    builder
}
use sift_pg_base::guard::opt_slice;
#[derive(Default)]
pub(super) struct ListElements {
    strings: [Vec<CSiftStrCell>; SIFT_SLC_MAX_STR],
    floats: [Vec<f64>; SIFT_SLC_MAX_VAL],
    ints: [Vec<i64>; SIFT_SLC_MAX_VAL],
    nulls: [Vec<bool>; SIFT_SLC_MAX_VAL],
}
impl ListElements {
    pub(super) unsafe fn read(
        v: &CGranuleView,
        g: &CSiftScopeListCubeGroup,
        sp: &[i32],
        vp: &[i32],
        n: usize,
    ) -> Result<Option<Self>, sift_host::SiftError> {
        let mut cols = Self::default();
        unsafe {
            for (j, &ph) in sp[..usize::from(g.nstr)].iter().enumerate() {
                cols.strings[j] = vec![sift_pg_base::zero::FromZeros::new_zeroed(); n];
                sift_pg_granule_strs(v, ph, cols.strings[j].as_mut_ptr())?;
                if !sift_pg_granule_tags_exact(v, ph, n as u32)? {
                    return Ok(None);
                }
            }
            for (j, &ph) in vp[..usize::from(g.nval)].iter().enumerate() {
                cols.nulls[j] = vec![false; n];
                let nulls = cols.nulls[j].as_mut_ptr();
                if g.val_is_float[j] != 0 {
                    cols.floats[j] = vec![0.0; n];
                    sift_pg_granule_f8(v, ph, cols.floats[j].as_mut_ptr(), nulls)?;
                } else {
                    cols.ints[j] = vec![0; n];
                    sift_pg_granule_ints(v, ph, cols.ints[j].as_mut_ptr(), nulls)?;
                }
                if !sift_pg_granule_tags_exact(v, ph, n as u32)? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(cols))
    }
    pub(super) unsafe fn rows<'a>(
        &'a self,
        range: core::ops::Range<usize>,
        strings: &mut Vec<[Option<&'a [u8]>; SIFT_SLC_MAX_STR]>,
        values: &mut Vec<[Option<f64>; SIFT_SLC_MAX_VAL]>,
    ) {
        strings.clear();
        values.clear();
        for e in range {
            strings.push(core::array::from_fn(|j| {
                let cell = self.strings[j].get(e)?;
                if cell.isnull {
                    None
                } else if cell.len == 0 || cell.p.is_null() {
                    Some(&[][..])
                } else {
                    Some(unsafe { opt_slice(cell.p.cast::<u8>(), cell.len as usize) })
                }
            }));
            values.push(core::array::from_fn(|j| {
                if *self.nulls[j].get(e)? {
                    None
                } else if self.floats[j].is_empty() {
                    Some(self.ints[j][e] as f64)
                } else {
                    Some(self.floats[j][e])
                }
            }));
        }
    }
}
/* ---- 2. list_cube hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_list_cube_detect(
    st_ptr: &CF2Store,
    cfg_ptr: &CScopeCfgFull,
    groups: &mut [CSiftScopeListCubeGroup],
) -> u16 {
    unsafe {
        let (st, cfg) = (st_ptr, cfg_ptr);
        if st.schema.is_null() || cfg.time_leaf < 0 || !cfg.mem.is_null() {
            return 0;
        }
        let cols = (*st.schema).cols;
        if (*cols.add(cfg.member_leaf as usize)).store != SIFT_COLS_INT {
            return 0;
        }
        let list_meas = if !cfg.list_meas.is_null() {
            let lm = &*cfg.list_meas.cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>();
            if lm.n > 0 { Some(lm) } else { None }
        } else {
            None
        };
        let mut ng = 0u16;
        for p in 0..st.ncols {
            if usize::from(ng) >= SIFT_SLC_MAX_GROUPS {
                break;
            }
            let pd = &*cols.add(p as usize);
            if pd.kind != SIFT_COLK_GROUP || pd.parent >= 0 || !sift_f2b_hook_cfg_kept(st, cfg.spec.as_ref(), p) {
                continue;
            }
            if let Some(lm) = list_meas {
                let n = usize::from(lm.n).min(lm.entry.len());
                if !(0..n).any(|li| lm.entry[li].parent_leaf == p as u16) {
                    continue;
                }
            }
            let has_mk = (0..st.ncols).any(|k| {
                let kd = &*cols.add(k as usize);
                i32::from(kd.parent) == p && sift_pg_def_map_key(kd)
            });
            if has_mk {
                continue;
            }
            let mut g =
                CSiftScopeListCubeGroup { parent_leaf: p as u16, complete: 1, ..CSiftScopeListCubeGroup::default() };
            let cols_s = sift_pg_base::guard::opt_slice(cols, (st.ncols) as usize);
            for c in 0..st.ncols {
                let cd = &cols_s[c as usize];
                if i32::from(cd.parent) != p
                    || !sift_f2b_hook_cfg_kept(st, cfg.spec.as_ref(), c)
                    || cd.kind != SIFT_COLK_SCALAR
                    || (cd.flags & SIFT_COLD_LOSSY) != 0
                {
                    continue;
                }
                if cd.store == SIFT_COLS_STR && !sift_pg_def_map_key(cd) && usize::from(g.nstr) < SIFT_SLC_MAX_STR {
                    g.str_leaf[usize::from(g.nstr)] = c as u16;
                    g.nstr += 1;
                } else if (cd.r#type == SIFT_COLT_FLOAT4
                    || cd.r#type == SIFT_COLT_FLOAT8
                    || (cd.r#type >= SIFT_COLT_INT2 && cd.r#type <= SIFT_COLT_INT8))
                    && usize::from(g.nval) < SIFT_SLC_MAX_VAL
                {
                    g.val_is_float[usize::from(g.nval)] =
                        u8::from(cd.store == SIFT_COLS_F4 || cd.store == SIFT_COLS_F8);
                    g.val_leaf[usize::from(g.nval)] = c as u16;
                    g.nval += 1;
                }
            }
            if g.nstr > 0 {
                groups[usize::from(ng)] = g;
                ng += 1;
            }
        }
        ng
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn slc_scan_grp(
    cubes: &mut ListCubeBuilders,
    gi: u8,
    g: &CSiftScopeListCubeGroup,
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    v: &CGranuleView,
    nr: usize,
    member_leaf: i32,
    mem: &[i64],
    mn: &[bool],
    tm: &[i64],
    tn: &[bool],
    ex: *const u8,
    ksid: u32,
    ksn: u32,
    day_bucketed: bool,
    lookup: Option<&SlcLookupState>,
    gdims: Option<&GranuleDimValues>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pp = -1i32;
        sift_pg_slot_phys_direct(p, s, i32::from(g.parent_leaf), false, &mut pp)?;
        if pp < 0 {
            cubes.invalidate(gi);
            return Ok(());
        }
        let mut sp = [-1i32; SIFT_SLC_MAX_STR];
        let mut vp = [-1i32; SIFT_SLC_MAX_VAL];
        for (leaves, dst) in
            [(&g.str_leaf[..usize::from(g.nstr)], &mut sp[..]), (&g.val_leaf[..usize::from(g.nval)], &mut vp[..])]
        {
            for (j, &leaf) in leaves.iter().enumerate() {
                sift_pg_slot_phys_direct(p, s, i32::from(leaf), false, &mut dst[j])?;
                if dst[j] < 0 {
                    cubes.invalidate(gi);
                    return Ok(());
                }
            }
        }
        let mut len = vec![0i64; nr.max(1)];
        let mut ln = vec![false; nr.max(1)];
        sift_pg_granule_ints(v, pp, len.as_mut_ptr(), ln.as_mut_ptr())?;
        let tok = sift_pg_granule_tags_exact(v, pp, nr as u32)?;
        if !tok {
            cubes.invalidate(gi);
            return Ok(());
        }
        let mut eoff = vec![0u32; nr + 1];
        for r in 0..nr {
            eoff[r + 1] = eoff[r] + if ln[r] { 0 } else { len[r] as u32 };
        }
        let ne = eoff[nr] as usize;
        if ne == 0 {
            return Ok(());
        }
        let Some(elements) = ListElements::read(v, g, &sp, &vp, ne)? else {
            cubes.invalidate(gi);
            return Ok(());
        };
        let is_lookup = (g.complete & SLC_GRP_LIST_LOOKUP) != 0;
        let lk_meta = if is_lookup {
            let Some(lk) = lookup.filter(|l| l.group_idx == gi) else {
                cubes.invalidate(gi);
                return Ok(());
            };
            let Some(meta) = lk.read_granule_meta(p, s, v, nr, member_leaf, mem, mn)? else {
                cubes.invalidate(gi);
                return Ok(());
            };
            Some((lk, meta))
        } else {
            None
        };
        let t_unit = p.cfg().time_unit;
        let mut elem_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
        let mut elem_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
        let mut mapped_arena: Vec<Vec<u8>> = Vec::new();
        for r in 0..nr {
            let (e0, e1) = (eoff[r] as usize, eoff[r + 1] as usize);
            if e0 == e1 || mn[r] || tn[r] || (!ex.is_null() && *ex.add(r) != 0) {
                continue;
            }
            let time_b = if day_bucketed {
                scope_day_of(scale_time(tm[r], t_unit))
            } else {
                scope_month_of(scale_time(tm[r], t_unit))
            };
            elements.rows(e0..e1, &mut elem_strs, &mut elem_vals);
            let mut mapped_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
            let mut mapped_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
            let (feed_strs, feed_vals): (&[[Option<&[u8]>; SIFT_SLC_MAX_STR]], &[[Option<f64>; SIFT_SLC_MAX_VAL]]) =
                if let Some((lk, (fks, fk_nulls, bypass))) = &lk_meta {
                    if !lk.map_fact_elems(
                        fks[r],
                        fk_nulls[r],
                        bypass[r],
                        &elem_strs,
                        &elem_vals,
                        &mut mapped_arena,
                        &mut mapped_strs,
                        &mut mapped_vals,
                    ) {
                        cubes.invalidate(gi);
                        return Ok(());
                    }
                    if mapped_strs.is_empty() {
                        continue;
                    }
                    (&mapped_strs, &mapped_vals)
                } else {
                    (&elem_strs, &elem_vals)
                };
            let mut it = SiftScopeOwnersC::default();
            sift_rs_f2a_spm_owners(&*p.pm.get().cast(), mem[r], &mut it)?;
            let mut ord = 0u32;
            let mut owned = false;
            loop {
                let mut has_next = false;
                sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has_next)?;
                if !has_next {
                    break;
                }
                owned = true;
                if ksn > 1 && (ord % ksn) != ksid {
                    continue;
                }
                let mut sk = 0i64;
                sift_rs_f2a_spm_key_of(&*p.pm.get().cast(), ord, &mut sk)?;
                if let Some(gd) = gdims {
                    gd.add_fact_with_dims(&mut cubes.keys, gi, sk, mem[r], time_b, r, feed_strs, feed_vals);
                } else {
                    cubes.keys.add_fact(gi, sk, mem[r], time_b, feed_strs, feed_vals);
                }
            }
            let in_shard = ksn <= 1 || (mem[r] as u64) % u64::from(ksn) == u64::from(ksid);
            if let Some(members) = cubes.members.as_mut().filter(|_| owned && in_shard) {
                if let Some(gd) = gdims {
                    gd.add_fact_with_dims(members, gi, mem[r], mem[r], time_b, r, feed_strs, feed_vals);
                } else {
                    members.add_fact(gi, mem[r], mem[r], time_b, feed_strs, feed_vals);
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_list_cube_attach_run(
    scan_ptr: *mut CScopeCursor,
    b: *mut crate::cube::abi::RustScopeBuild,
    excl_leaf: i32,
    first: u32,
    end: u32,
    ksid: u32,
    ksn: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if scan_ptr.is_null() || first >= end {
            return Ok(());
        }
        let scan = &mut *scan_ptr;
        if scan.pm.is_null() {
            return Ok(());
        }
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let mut ng = sift_f2b_hook_list_cube_detect(
            &*scan.store.cast::<CF2Store>(),
            &*scan.cfg.cast::<CScopeCfgFull>(),
            &mut groups,
        );
        if ng == 0 {
            return Ok(());
        }
        let cfg_init = &*scan.cfg.cast::<CScopeCfgFull>();
        let parent_cx = sift_host_current_mcxt();
        let lookup = SlcLookupState::try_open(
            cfg_init.owner.cast(),
            scan.rel,
            scan.store,
            scan.snap,
            parent_cx.cast(),
            &mut groups,
            &mut ng,
        );
        let has_list_meas = !cfg_init.list_meas.is_null()
            && (*cfg_init.list_meas.cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>()).n > 0;
        let mut cubes = ListCubeBuilders::new(&groups[..usize::from(ng)], has_list_meas);
        let dim_cfg = SlcDimConfig::detect(cfg_init, has_list_meas);
        if let Some(dims) = &dim_cfg {
            cubes.each().for_each(|builder| builder.configure_dims(&dims.descs));
        }
        if has_list_meas {
            let lists = &*cfg_init.list_meas.cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>();
            for (gi, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                for v in 0..usize::from(grp.nval) {
                    let vleaf = grp.val_leaf[v];
                    for li in 0..usize::from(lists.n).min(lists.entry.len()) {
                        let lm = &lists.entry[li];
                        if lm.has_bins != 0 && lm.val_leaf == vleaf {
                            cubes.each().for_each(|builder| builder.set_group_bins(gi as u8, v, lm.bin_cut));
                            break;
                        }
                    }
                }
            }
        }
        let mut gcx = ptr::null_mut();
        crate::call_host_ptr(|err| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(parent_cx),
                c"sift scope list cube granule".as_ptr(),
                false,
                &mut gcx,
                err,
            )
        })?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            scan.begin_pass()?;
            let mut i = 0u32;
            if first != 0 {
                i = scan.find(first)?;
            }
            let mut g = first;
            let cfg = &*scan.cfg.cast::<CScopeCfgFull>();
            loop {
                if g >= end {
                    break;
                }
                let p_ptr = scan.part_at(i)?;
                (*p_ptr).excl_leaf = excl_leaf;
                let p = &*p_ptr;
                let s = &p.slots()[0];
                let lim = end.min(s.base + s.ng);
                let mut part_ptr = ptr::null_mut();
                sift_pg_over_slot_part(&*p_ptr, s, &mut part_ptr)?;
                let (mut mp, mut tp, mut ep) = (-1i32, -1i32, -1i32);
                sift_pg_slot_phys_direct(&*p_ptr, s, cfg.member_leaf, false, &mut mp)?;
                sift_pg_slot_phys_direct(&*p_ptr, s, cfg.time_leaf, false, &mut tp)?;
                if excl_leaf >= 0 {
                    sift_pg_slot_phys_direct(&*p_ptr, s, excl_leaf, false, &mut ep)?;
                }
                s.end.set(lim - s.base);
                if mp >= 0 && tp >= 0 {
                    let ncols = usize::from((*part_ptr).hdr().ncols);
                    for gi in (g - s.base)..(lim - s.base) {
                        sift_pg_base::pg::error::check_interrupts()?;
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                        let gran_res = (|| -> Result<(), sift_host::SiftError> {
                            let mut want = vec![false; ncols.max(1)];
                            want[mp as usize] = true;
                            want[tp as usize] = true;
                            if ep >= 0 {
                                want[ep as usize] = true;
                            }
                            if let Some(predicate) = p.predicate() {
                                predicate.mark_read(p, s, &mut want)?;
                            }
                            for grp in groups.iter().take(usize::from(ng)) {
                                mark_leaf(p, s, i32::from(grp.parent_leaf), &mut want)?;
                                for &lf in &grp.str_leaf[..usize::from(grp.nstr)] {
                                    mark_leaf(p, s, i32::from(lf), &mut want)?;
                                }
                                for &lf in &grp.val_leaf[..usize::from(grp.nval)] {
                                    mark_leaf(p, s, i32::from(lf), &mut want)?;
                                }
                            }
                            if let Some(ref lk) = lookup {
                                if lk.fk_leaf >= 0 && lk.fk_leaf != cfg.member_leaf {
                                    mark_leaf(p, s, i32::from(lk.fk_leaf as u16), &mut want)?;
                                }
                                if lk.bypass_leaf >= 0 {
                                    mark_leaf(p, s, i32::from(lk.bypass_leaf as u16), &mut want)?;
                                }
                            }
                            if let Some(ref dc) = dim_cfg {
                                for d in &dc.descs {
                                    mark_leaf(p, s, i32::from(d.leaf as u16), &mut want)?;
                                }
                            }
                            let mut gv: CF2sGranView = sift_pg_base::zero::FromZeros::new_zeroed();
                            sift_pg_view_open_project(&mut gv, &*p_ptr, s, gi, want.as_mut_ptr(), mp, ep)?;
                            let nr = usize::from(gv.gd.nrows);
                            if nr > 0 {
                                let mut mem = vec![0i64; nr];
                                let mut tm = vec![0i64; nr];
                                let mut mn = vec![false; nr];
                                let mut tn = vec![false; nr];
                                let mut rows = SiftScopeRowsFullC { n: nr as u32, ..SiftScopeRowsFullC::default() };
                                sift_pg_granule_ints(&gv.v, mp, mem.as_mut_ptr(), mn.as_mut_ptr())?;
                                sift_pg_granule_ints(&gv.v, tp, tm.as_mut_ptr(), tn.as_mut_ptr())?;
                                let mut ex_vec: Vec<u8> = Vec::new();
                                if ep >= 0 {
                                    let mut ev = vec![0i64; nr];
                                    let mut enl = vec![false; nr];
                                    sift_pg_granule_ints(&gv.v, ep, ev.as_mut_ptr(), enl.as_mut_ptr())?;
                                    ex_vec.extend(enl.iter().map(|&n| u8::from(!n)));
                                    rows.excluded = ex_vec.as_mut_ptr();
                                }
                                sift_rs_f2b_exclude_absorbed(p, s, gi, None, nr as u32, &mut rows)?;
                                let pass = match p.predicate() {
                                    Some(predicate) => predicate.filter(p, s, &gv.v, None, nr, &mut rows.excluded)?,
                                    None => true,
                                };
                                if pass {
                                    let gdims = if let Some(ref dc) = dim_cfg {
                                        let gd = GranuleDimValues::read_granule_dims(dc, &*p_ptr, s, &gv.v, nr)?;
                                        cubes.each().for_each(|builder| gd.apply_invalidations(builder));
                                        Some(gd)
                                    } else {
                                        None
                                    };
                                    for (k_i, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                                        slc_scan_grp(
                                            &mut cubes,
                                            k_i as u8,
                                            grp,
                                            &*p_ptr,
                                            s,
                                            &gv.v,
                                            nr,
                                            cfg.member_leaf,
                                            &mem,
                                            &mn,
                                            &tm,
                                            &tn,
                                            rows.excluded,
                                            ksid,
                                            ksn,
                                            has_list_meas,
                                            lookup.as_ref(),
                                            gdims.as_ref(),
                                        )?;
                                    }
                                }
                            }
                            Ok(())
                        })();
                        drop(_mcxt);
                        sift_pg_base::pg::mcxt::pg_mcxt_reset(gcx.cast());
                        gran_res?;
                    }
                }
                g = lim;
                i += 1;
            }
            Ok(())
        })();
        let closed = scan.close();
        sift_pg_base::pg::mcxt::pg_mcxt_delete(gcx.cast());
        res?;
        closed?;
        let (keys, members) = cubes.finish()?;
        if (keys.is_none() && members.is_none()) || b.is_null() {
            return Ok(());
        }
        let bufs = (keys.unwrap_or_default(), members.unwrap_or_default());
        let (owned, _) = sift_pg_base::pg::mcxt::pg_own_box((*b).mcxt, bufs)?;
        let (keys, members) = &*owned;
        let start = |bytes: &Vec<u8>| if bytes.is_empty() { ptr::null() } else { bytes.as_ptr().cast::<c_char>() };
        sift_pg_build_set_list_cube(b, start(keys), keys.len() as u64, start(members), members.len() as u64)
    }
}
pub unsafe fn list_cube_clean(sc: &ScopeHandle) -> bool {
    unsafe {
        let p_ptr = sc.source.parts();
        if sc.meta.list_cube.len() == 0 || sc.nchanged > 0 || p_ptr.is_null() {
            return false;
        }
        let p = &*p_ptr.cast::<CScopeParts>();
        p.added.get().is_null()
            && !p.any_dirty
            && !p.has_replacements.get()
            && p.nkey_edits == 0
            && !(p.meta_dual_excl && !p.meta_excl_covered)
    }
}
pub fn open_list_cube(
    meta: &SiftScopeMetaC,
    member: bool,
) -> Result<Option<ListCubeReader<Section<'_>>>, sift_host::SiftError> {
    let (flag, sec) = if member {
        (SIFT_SMETA_MEMBER_LIST_CUBE, meta.member_list_cube.get())
    } else {
        (SIFT_SMETA_LIST_CUBE, meta.list_cube.get())
    };
    if meta.hdr.flags & flag == 0 || sec.is_empty() {
        return Ok(None);
    }
    ListCubeReader::open_source(sec).map(Some)
}
pub(crate) fn sift_f2b_hook_list_cube_layout_run(
    meta_ptr: &SiftScopeMetaC,
    out_ptr: &mut CSiftF2ScopeLayout,
) -> Result<(), sift_host::SiftError> {
    let (meta, out) = (meta_ptr, &mut *out_ptr);
    out.nlist_cubes = 0;
    let Some(reader) = open_list_cube(meta, false)? else { return Ok(()) };
    let members = open_list_cube(meta, true)?;
    let has_mlc = members.is_some();
    let has_dim = reader.has_dim() && members.as_ref().is_none_or(|mr| mr.has_dim());
    let n = reader.groups.len().min(4);
    let has_pf = reader.is_day_bucketed() && reader.has_per_fact();
    let extra_bits =
        if has_pf { 4u8 } else { 0u8 } | if has_dim { 8u8 } else { 0u8 } | if has_mlc { 16u8 } else { 0u8 };
    out.nlist_cubes = n as u8;
    for (dst, src) in out.list_cubes.iter_mut().zip(reader.groups.iter()).take(n) {
        dst.parent_leaf = src.parent_leaf;
        dst.nstr = src.nstr;
        dst.nval = src.nval;
        dst.complete = (src.complete & 3) | extra_bits;
        dst.str_leaf = src.str_leaf;
        dst.val_leaf = src.val_leaf;
        dst.val_is_float = src.val_is_float;
    }
    Ok(())
}
