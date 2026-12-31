use crate::f2::consts::{SIFT_SMETA_LIST_CUBE, SIFT_SMETA_MEMBER_LIST_CUBE};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeOwnersC, SiftScopeRowsFullC};
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use crate::host::{
    sift_rs_slc_builder_add_fact, sift_rs_slc_builder_drop, sift_rs_slc_builder_finish, sift_rs_slc_builder_invalidate,
    sift_rs_slc_builder_new, sift_rs_slc_builder_set_day_bucketed, sift_rs_slc_builder_set_group_bins,
};
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_predicate_filter, sift_f2b_hook_cfg_predicate_want,
};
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
use crate::scope::store::ops_api::sift_f2s_exclude_absorbed;
use crate::scope::store::pg_leaf::{
    sift_host_current_mcxt, sift_pg_mcxt_create, sift_pg_stringinfo_init, sift_pg_stringinfo_init_set,
};
use crate::scope::store::scan_rt::{
    sift_f2b_hook_cursor_begin_pass_run, sift_f2b_hook_cursor_close_run, sift_f2b_hook_cursor_find_run,
    sift_f2b_hook_cursor_part_run,
};
use crate::scope::store::structs::{CScopeParts, ScopeHandle};
use crate::scope::store::syn_rt::CSiftF2ScopeLayout;
use crate::scope::store::types::CScopeCursor;
use crate::shared::CListCubeGroup;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT8,
};
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
use sift_pg_base::guard::opt_slice;
unsafe fn tags_exact_or_invalidate(
    v: &CGranuleView,
    ph: i32,
    n: u32,
    lcb: *mut c_void,
    mlcb: *mut u8,
    gi: u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let tok = sift_pg_granule_tags_exact(v, ph, n)?;
        if !tok {
            sift_rs_slc_builder_invalidate(lcb, gi);
            if !mlcb.is_null() {
                sift_rs_slc_builder_invalidate(mlcb.cast(), gi);
            }
        }
        Ok(tok)
    }
}
unsafe fn mark_want_leaf(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    leaf: u16,
    want: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    let mut phys = -1i32;
    let rs = unsafe { sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), i32::from(leaf), false, &mut phys) };
    if rs.is_ok() && phys >= 0 {
        want[phys as usize] = true;
    }
    rs
}
/* ---- 2. list_cube hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_list_cube_detect(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    cfg_ptr: *const CScopeCfgFull,
    groups: *mut CSiftScopeListCubeGroup,
) -> u16 {
    unsafe {
        let (st, cfg) = (&*st_ptr.cast::<CF2Store>(), &*cfg_ptr);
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
            if pd.kind != SIFT_COLK_GROUP || pd.parent >= 0 || !sift_f2b_hook_cfg_kept(st_ptr, cfg.spec, p) {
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
                    || !sift_f2b_hook_cfg_kept(st_ptr, cfg.spec, c)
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
                *groups.add(usize::from(ng)) = g;
                ng += 1;
            }
        }
        ng
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn slc_scan_grp(
    lcb: *mut c_void,
    mlcb: *mut u8,
    gi: u8,
    g: &CSiftScopeListCubeGroup,
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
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
        sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), i32::from(g.parent_leaf), false, &mut pp)?;
        let inval = |gi: u8| {
            sift_rs_slc_builder_invalidate(lcb, gi);
            if !mlcb.is_null() {
                sift_rs_slc_builder_invalidate(mlcb.cast(), gi);
            }
        };
        if pp < 0 {
            inval(gi);
            return Ok(());
        }
        let mut sp = [-1i32; SIFT_SLC_MAX_STR];
        let mut vp = [-1i32; SIFT_SLC_MAX_VAL];
        for (leaves, dst) in
            [(&g.str_leaf[..usize::from(g.nstr)], &mut sp[..]), (&g.val_leaf[..usize::from(g.nval)], &mut vp[..])]
        {
            for (j, &leaf) in leaves.iter().enumerate() {
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), i32::from(leaf), false, &mut dst[j])?;
                if dst[j] < 0 {
                    inval(gi);
                    return Ok(());
                }
            }
        }
        let mut len = vec![0i64; nr.max(1)];
        let mut ln = vec![false; nr.max(1)];
        sift_pg_granule_ints(v, pp, len.as_mut_ptr(), ln.as_mut_ptr())?;
        let tok = sift_pg_granule_tags_exact(v, pp, nr as u32)?;
        if !tok {
            inval(gi);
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
        let mut sc_vecs: [Vec<CSiftStrCell>; SIFT_SLC_MAX_STR] = Default::default();
        for j in 0..usize::from(g.nstr) {
            sc_vecs[j] = vec![sift_pg_base::zero::FromZeros::new_zeroed(); ne];
            sift_pg_granule_strs(v, sp[j], sc_vecs[j].as_mut_ptr())?;
            match tags_exact_or_invalidate(v, sp[j], ne as u32, lcb, mlcb, gi) {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut vf_vecs: [Vec<f64>; SIFT_SLC_MAX_VAL] = Default::default();
        let mut vi_vecs: [Vec<i64>; SIFT_SLC_MAX_VAL] = Default::default();
        let mut vn_vecs: [Vec<bool>; SIFT_SLC_MAX_VAL] = Default::default();
        for j in 0..usize::from(g.nval) {
            vn_vecs[j] = vec![false; ne];
            let rs = if g.val_is_float[j] != 0 {
                vf_vecs[j] = vec![0.0f64; ne];
                sift_pg_granule_f8(v, vp[j], vf_vecs[j].as_mut_ptr(), vn_vecs[j].as_mut_ptr())
            } else {
                vi_vecs[j] = vec![0i64; ne];
                sift_pg_granule_ints(v, vp[j], vi_vecs[j].as_mut_ptr(), vn_vecs[j].as_mut_ptr())
            };
            rs?;
            match tags_exact_or_invalidate(v, vp[j], ne as u32, lcb, mlcb, gi) {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let is_lookup = (g.complete & SLC_GRP_LIST_LOOKUP) != 0;
        let lk_meta = if is_lookup {
            let Some(lk) = lookup.filter(|l| l.group_idx == gi) else {
                inval(gi);
                return Ok(());
            };
            let Some(meta) = lk.read_granule_meta(p_ptr, s_ptr.cast(), v, nr, member_leaf, mem, mn)? else {
                inval(gi);
                return Ok(());
            };
            Some((lk, meta))
        } else {
            None
        };
        let p = &*p_ptr;
        let t_unit = (*p.sc).time_unit;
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
            elem_strs.clear();
            elem_vals.clear();
            for e in e0..e1 {
                let mut s_row: [Option<&[u8]>; SIFT_SLC_MAX_STR] = [None; SIFT_SLC_MAX_STR];
                for j in 0..usize::from(g.nstr) {
                    let cell = sc_vecs[j][e];
                    if !cell.isnull {
                        s_row[j] = Some(if cell.len == 0 || cell.p.is_null() {
                            &[][..]
                        } else {
                            sift_pg_base::guard::opt_slice(cell.p.cast::<u8>(), cell.len as usize)
                        });
                    }
                }
                let mut v_row: [Option<f64>; SIFT_SLC_MAX_VAL] = [None; SIFT_SLC_MAX_VAL];
                for j in 0..usize::from(g.nval) {
                    if !vn_vecs[j][e] {
                        v_row[j] = Some(if g.val_is_float[j] != 0 { vf_vecs[j][e] } else { vi_vecs[j][e] as f64 });
                    }
                }
                elem_strs.push(s_row);
                elem_vals.push(v_row);
            }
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
                        inval(gi);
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
            sift_rs_f2a_spm_owners(p.pm.cast(), mem[r], &mut it)?;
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
                sift_rs_f2a_spm_key_of(p.pm.cast(), ord, &mut sk)?;
                if let Some(gd) = gdims {
                    gd.add_fact_with_dims(
                        &mut *lcb.cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>(),
                        gi,
                        sk,
                        mem[r],
                        time_b,
                        r,
                        feed_strs,
                        feed_vals,
                    );
                } else {
                    sift_rs_slc_builder_add_fact(lcb, gi, sk, mem[r], time_b, feed_strs, feed_vals);
                }
            }
            if !mlcb.is_null() && owned && (ksn <= 1 || ((mem[r] as u64) % u64::from(ksn)) == u64::from(ksid)) {
                if let Some(gd) = gdims {
                    gd.add_fact_with_dims(
                        &mut *mlcb.cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>(),
                        gi,
                        mem[r],
                        mem[r],
                        time_b,
                        r,
                        feed_strs,
                        feed_vals,
                    );
                } else {
                    sift_rs_slc_builder_add_fact(mlcb.cast(), gi, mem[r], mem[r], time_b, feed_strs, feed_vals);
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
    buf: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_stringinfo_init(buf.cast())?;
        if scan_ptr.is_null() || first >= end {
            return Ok(());
        }
        let scan = &*scan_ptr.cast::<CScopeCursor>();
        if scan.pm.is_null() {
            return Ok(());
        }
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let mut ng = sift_f2b_hook_list_cube_detect(scan.store, scan.cfg.cast(), groups.as_mut_ptr());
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
        let lcb = sift_rs_slc_builder_new(
            {
                let ptr: *const CListCubeGroup = groups.as_ptr().cast();
                opt_slice(ptr, ng as usize)
            },
            ng,
        );
        let has_list_meas = !cfg_init.list_meas.is_null()
            && (*cfg_init.list_meas.cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>()).n > 0;
        let mlcb: *mut u8 = if has_list_meas {
            let ptr: *const CListCubeGroup = groups.as_ptr().cast();
            sift_rs_slc_builder_new(opt_slice(ptr, ng as usize), ng).cast()
        } else {
            ptr::null_mut()
        };
        sift_rs_slc_builder_set_day_bucketed(lcb, has_list_meas);
        let dim_cfg = SlcDimConfig::detect(cfg_init, has_list_meas);
        if let Some(ref dc) = dim_cfg {
            if !lcb.is_null() {
                dc.configure_builder(&mut *lcb.cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>());
            }
            if !mlcb.is_null() {
                dc.configure_builder(&mut *mlcb.cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>());
            }
        }
        if !mlcb.is_null() {
            sift_rs_slc_builder_set_day_bucketed(mlcb.cast(), true);
        }
        if has_list_meas {
            let lists = &*cfg_init.list_meas.cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>();
            for (gi, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                for v in 0..usize::from(grp.nval) {
                    let vleaf = grp.val_leaf[v];
                    for li in 0..usize::from(lists.n).min(lists.entry.len()) {
                        let lm = &lists.entry[li];
                        if lm.has_bins != 0 && lm.val_leaf == vleaf {
                            sift_rs_slc_builder_set_group_bins(lcb, gi as u8, v, lm.bin_cut);
                            if !mlcb.is_null() {
                                sift_rs_slc_builder_set_group_bins(mlcb.cast(), gi as u8, v, lm.bin_cut);
                            }
                            break;
                        }
                    }
                }
            }
        }
        let mut gcx = ptr::null_mut();
        if let Err(e) = crate::call_host_ptr(|err| {
            sift_pg_mcxt_create(parent_cx, c"sift scope list cube granule".as_ptr(), false, &mut gcx, err)
        }) {
            sift_rs_slc_builder_drop(lcb);
            if !mlcb.is_null() {
                sift_rs_slc_builder_drop(mlcb.cast());
            }
            return Err(e);
        }
        let res = (|| -> Result<(), sift_host::SiftError> {
            sift_f2b_hook_cursor_begin_pass_run(scan_ptr)?;
            let mut i = 0u32;
            if first != 0 {
                sift_f2b_hook_cursor_find_run(scan_ptr.cast(), first, &mut i)?;
            }
            let mut g = first;
            let cfg = &*scan.cfg.cast::<CScopeCfgFull>();
            loop {
                if g >= end {
                    break;
                }
                let mut p_ptr = ptr::null_mut();
                sift_f2b_hook_cursor_part_run(scan_ptr, i, &mut p_ptr)?;
                let p = &mut *p_ptr;
                let s_ptr = p.s.cast::<u8>();
                let s = &mut *p.s;
                let lim = end.min(s.base + s.ng);
                let mut part_ptr = ptr::null_mut();
                sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part_ptr)?;
                let (mut mp, mut tp, mut ep) = (-1i32, -1i32, -1i32);
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), cfg.member_leaf, false, &mut mp)?;
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), cfg.time_leaf, false, &mut tp)?;
                if excl_leaf >= 0 {
                    sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), excl_leaf, false, &mut ep)?;
                }
                p.excl_leaf = excl_leaf;
                s.end = lim - s.base;
                if mp >= 0 && tp >= 0 {
                    let ncols = usize::from((*part_ptr).hdr.ncols);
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
                            if !p.predicate.is_null() {
                                sift_f2b_hook_cfg_predicate_want(p_ptr, s_ptr.cast(), want.as_mut_ptr())?;
                            }
                            for grp in groups.iter().take(usize::from(ng)) {
                                mark_want_leaf(p_ptr, s_ptr.cast(), grp.parent_leaf, &mut want)?;
                                for &lf in &grp.str_leaf[..usize::from(grp.nstr)] {
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lf, &mut want)?;
                                }
                                for &lf in &grp.val_leaf[..usize::from(grp.nval)] {
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lf, &mut want)?;
                                }
                            }
                            if let Some(ref lk) = lookup {
                                if lk.fk_leaf >= 0 && lk.fk_leaf != cfg.member_leaf {
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lk.fk_leaf as u16, &mut want)?;
                                }
                                if lk.bypass_leaf >= 0 {
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lk.bypass_leaf as u16, &mut want)?;
                                }
                            }
                            if let Some(ref dc) = dim_cfg {
                                for d in &dc.descs {
                                    mark_want_leaf(p_ptr, s_ptr.cast(), d.leaf as u16, &mut want)?;
                                }
                            }
                            let mut gv: CF2sGranView = sift_pg_base::zero::FromZeros::new_zeroed();
                            sift_pg_view_open_project(&mut gv, p_ptr, s_ptr.cast(), gi, want.as_mut_ptr(), mp, ep)?;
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
                                sift_f2s_exclude_absorbed(
                                    p_ptr,
                                    s_ptr.cast(),
                                    gi,
                                    ptr::null(),
                                    nr as u32,
                                    (&raw mut rows).cast(),
                                );
                                let mut pass = true;
                                if !p.predicate.is_null() {
                                    sift_f2b_hook_cfg_predicate_filter(
                                        p_ptr,
                                        s_ptr.cast(),
                                        (&raw const gv.v).cast(),
                                        ptr::null(),
                                        (&raw mut rows).cast(),
                                        &mut pass,
                                    )?;
                                }
                                if pass {
                                    let gdims = if let Some(ref dc) = dim_cfg {
                                        let gd = GranuleDimValues::read_granule_dims(dc, p_ptr, p.s, &gv.v, nr)?;
                                        gd.apply_invalidations(
                                            &mut *lcb
                                                .cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>(),
                                        );
                                        if !mlcb.is_null() {
                                            gd.apply_invalidations(
                                                &mut *mlcb
                                                    .cast::<sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder>(
                                                    ),
                                            );
                                        }
                                        Some(gd)
                                    } else {
                                        None
                                    };
                                    for (k_i, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                                        slc_scan_grp(
                                            lcb,
                                            mlcb,
                                            k_i as u8,
                                            grp,
                                            p_ptr,
                                            s_ptr.cast(),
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
        let _ = sift_f2b_hook_cursor_close_run(scan_ptr.cast());
        sift_pg_base::pg::mcxt::pg_mcxt_delete(gcx.cast());
        let fin_res = res.and_then(|()| {
            let (mut wrote, mut out_ptr) = (false, ptr::null_mut());
            let (mut out_len, mut out_cap) = (0usize, 0usize);
            let (mut mwrote, mut mout_ptr) = (false, ptr::null_mut());
            let (mut mout_len, mut mout_cap) = (0usize, 0usize);
            let r =
                sift_rs_slc_builder_finish(lcb, &mut wrote, &mut out_ptr, &mut out_len, &mut out_cap).and_then(|()| {
                    if !mlcb.is_null() {
                        sift_rs_slc_builder_finish(
                            mlcb.cast(),
                            &mut mwrote,
                            &mut mout_ptr,
                            &mut mout_len,
                            &mut mout_cap,
                        )?;
                    }
                    if wrote || mwrote {
                        let s1 = if wrote { opt_slice(out_ptr, out_len) } else { &[] };
                        let s2 = if mwrote { opt_slice(mout_ptr, mout_len) } else { &[] };
                        let mut combined = Vec::with_capacity(s1.len() + s2.len());
                        combined.extend_from_slice(s1);
                        combined.extend_from_slice(s2);
                        sift_pg_stringinfo_init_set(buf.cast(), combined.as_ptr(), combined.len() as i32)?;
                        let data_p = *(buf.cast::<*const c_char>());
                        sift_pg_build_set_list_cube(
                            b,
                            if s1.is_empty() { ptr::null() } else { data_p },
                            s1.len() as u64,
                            if s2.is_empty() { ptr::null() } else { data_p.add(s1.len()) },
                            s2.len() as u64,
                        )?;
                    }
                    Ok(())
                });
            drop(sift_pg_base::guard::reclaim_vec(out_ptr, out_len, out_cap));
            drop(sift_pg_base::guard::reclaim_vec(mout_ptr, mout_len, mout_cap));
            r
        });
        sift_rs_slc_builder_drop(lcb);
        if !mlcb.is_null() {
            sift_rs_slc_builder_drop(mlcb.cast());
        }
        fin_res
    }
}
pub unsafe fn sift_f2b_hook_list_cube_clean(sc_ptr: *const ScopeHandle) -> bool {
    unsafe {
        let sc = &*sc_ptr;
        let p_ptr = sc.source.arg.cast::<crate::scope::store::structs::CScopeParts>();
        if sc.meta.list_cube.len == 0 || sc.nchanged > 0 || p_ptr.is_null() {
            return false;
        }
        let p = &*p_ptr.cast::<CScopeParts>();
        p.added.is_null()
            && !p.any_dirty
            && !p.has_replacements
            && p.nkey_edits == 0
            && !(p.meta_dual_excl && !p.meta_excl_covered)
    }
}
#[derive(Copy, Clone, Debug)]
pub struct ScopeSectionSlcSource {
    sec: crate::cube::abi::SiftScopeSectionC,
}

impl sift_f2_cube::list_cube::SlcRangeSource for ScopeSectionSlcSource {
    #[inline]
    fn len(&self) -> u64 {
        self.sec.len
    }

    #[inline]
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| sift_host::SiftError::corrupt_data("SLC range offset overflow"))?;
        if end > self.sec.len {
            return Err(sift_host::SiftError::corrupt_data("SLC range out of bounds"));
        }
        crate::scope::store::section_read_bytes(ptr::from_ref(&self.sec).cast(), off, dst)
    }
}

pub fn sift_f2b_hook_list_cube_open(
    sc: &ScopeHandle,
    member: bool,
) -> Option<sift_f2_cube::list_cube::ListCubeReader<ScopeSectionSlcSource>> {
    let (flag, sec) = if member {
        (SIFT_SMETA_MEMBER_LIST_CUBE, sc.meta.member_list_cube)
    } else {
        (SIFT_SMETA_LIST_CUBE, sc.meta.list_cube)
    };
    if (sc.meta.hdr.flags & flag) == 0 || sec.len == 0 {
        return None;
    }
    sift_f2_cube::list_cube::ListCubeReader::open_source(ScopeSectionSlcSource { sec }).ok()
}
pub(crate) unsafe fn sift_f2b_hook_list_cube_layout_run(
    meta_ptr: *const SiftScopeMetaC,
    out_ptr: *mut CSiftF2ScopeLayout,
) -> Result<(), sift_host::SiftError> {
    let (reader_opt, has_mlc, mlc_has_dim, out) = unsafe {
        let (meta, out) = (&*meta_ptr, &mut *out_ptr);
        out.nlist_cubes = 0;
        if (meta.hdr.flags & SIFT_SMETA_LIST_CUBE) == 0 || meta.list_cube.len == 0 {
            return Ok(());
        }
        let reader_opt =
            sift_f2_cube::list_cube::ListCubeReader::open_source(ScopeSectionSlcSource { sec: meta.list_cube }).ok();
        let has_mlc = (meta.hdr.flags & SIFT_SMETA_MEMBER_LIST_CUBE) != 0 && meta.member_list_cube.len > 0;
        let mlc_has_dim = has_mlc
            && sift_f2_cube::list_cube::ListCubeReader::open_source(ScopeSectionSlcSource {
                sec: meta.member_list_cube,
            })
            .ok()
            .is_some_and(|mr| mr.has_dim());
        (reader_opt, has_mlc, mlc_has_dim, out)
    };
    if let Some(reader) = reader_opt {
        let n = reader.groups.len().min(4);
        let has_pf = reader.is_day_bucketed() && reader.has_per_fact();
        let has_dim = reader.has_dim() && (!has_mlc || mlc_has_dim);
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
    }
    Ok(())
}
