use crate::c::sift_host_check_interrupts;
use crate::f2::consts::SIFT_SMETA_LIST_CUBE;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeOwnersC, SiftScopeRowsFullC};
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};
use crate::host::{
    sift_rs_slc_builder_add_fact, sift_rs_slc_builder_drop, sift_rs_slc_builder_finish,
    sift_rs_slc_builder_invalidate, sift_rs_slc_builder_new,
    sift_rs_slc_builder_set_day_bucketed, sift_rs_slc_builder_set_group_bins,
    sift_rs_slc_read_header,
};
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_predicate_filter, sift_f2b_hook_cfg_predicate_want,
};
use crate::scope::store::cfg::structs::{
    CF2Store, CF2sGranView, CGranuleView, CScopeCfgFull, sift_pg_build_set_list_cube,
    sift_pg_def_map_key, sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs,
    sift_pg_granule_tags_exact, sift_pg_slot_phys_direct, sift_pg_view_open_project,
};
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::maps_rt::scale_time;
use crate::scope::store::ops_api::sift_f2s_exclude_absorbed;
use crate::scope::store::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
    sift_pg_stringinfo_init, sift_pg_stringinfo_init_set,
};
use crate::scope::store::scan_rt::{
    sift_f2b_hook_cursor_begin_pass_run, sift_f2b_hook_cursor_close_run,
    sift_f2b_hook_cursor_find_run, sift_f2b_hook_cursor_part_run,
};
use crate::scope::store::structs::{CScopeHandle, CScopeParts};
use crate::scope::store::syn_rt::CSiftF2ScopeLayout;
use crate::scope::store::types::CScopeCursor;
use crate::shared::{CListCubeGroup, CListCubeHdr};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT8,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
use sift_pg_base::guard::opt_slice;
unsafe fn tags_exact_or_invalidate(
    v: &CGranuleView,
    ph: i32,
    n: u32,
    lcb: *mut c_void,
    gi: u8,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut tok = false;
        crate::check_status(crate::status_of(
            err,
            sift_pg_granule_tags_exact(v, ph, n, &mut tok),
        ))?;
        if !tok {
            sift_rs_slc_builder_invalidate(lcb, gi);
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
    sift_pg_base::guard::call_host(|err| {
        let mut phys = -1i32;
        let rs = unsafe {
            crate::status_of(
                err,
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), i32::from(leaf), false, &mut phys),
            )
        };
        if rs == SiftStatus::Ok && phys >= 0 {
            want[phys as usize] = true;
        }
        rs
    })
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
        let mut ng = 0u16;
        for p in 0..st.ncols {
            if usize::from(ng) >= SIFT_SLC_MAX_GROUPS {
                break;
            }
            let pd = &*cols.add(p as usize);
            if pd.kind != SIFT_COLK_GROUP
                || pd.parent >= 0
                || !sift_f2b_hook_cfg_kept(st_ptr, cfg.spec, p)
            {
                continue;
            }
            let has_mk = (0..st.ncols).any(|k| {
                let kd = &*cols.add(k as usize);
                i32::from(kd.parent) == p && sift_pg_def_map_key(kd)
            });
            if has_mk {
                continue;
            }
            let mut g = CSiftScopeListCubeGroup {
                parent_leaf: p as u16,
                complete: 1,
                ..CSiftScopeListCubeGroup::default()
            };
            for c in 0..st.ncols {
                let cd = &*cols.add(c as usize);
                if i32::from(cd.parent) != p
                    || !sift_f2b_hook_cfg_kept(st_ptr, cfg.spec, c)
                    || cd.kind != SIFT_COLK_SCALAR
                    || (cd.flags & SIFT_COLD_LOSSY) != 0
                {
                    continue;
                }
                if cd.store == SIFT_COLS_STR
                    && !sift_pg_def_map_key(cd)
                    && usize::from(g.nstr) < SIFT_SLC_MAX_STR
                {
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
unsafe fn slc_scan_grp(
    lcb: *mut c_void,
    gi: u8,
    g: &CSiftScopeListCubeGroup,
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    v: &CGranuleView,
    nr: usize,
    mem: &[i64],
    mn: &[bool],
    tm: &[i64],
    tn: &[bool],
    ex: *const u8,
    ksid: u32,
    ksn: u32,
    day_bucketed: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut pp = -1i32;
        crate::try_status!(crate::status_of(
            err,
            sift_pg_slot_phys_direct(
                p_ptr,
                s_ptr.cast(),
                i32::from(g.parent_leaf),
                false,
                &mut pp
            )
        ));
        if pp < 0 {
            sift_rs_slc_builder_invalidate(lcb, gi);
            return SiftStatus::Ok;
        }
        let mut sp = [-1i32; SIFT_SLC_MAX_STR];
        let mut vp = [-1i32; SIFT_SLC_MAX_VAL];
        for (leaves, dst) in [
            (&g.str_leaf[..usize::from(g.nstr)], &mut sp[..]),
            (&g.val_leaf[..usize::from(g.nval)], &mut vp[..]),
        ] {
            for (j, &leaf) in leaves.iter().enumerate() {
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_slot_phys_direct(
                        p_ptr,
                        s_ptr.cast(),
                        i32::from(leaf),
                        false,
                        &mut dst[j]
                    )
                ));
                if dst[j] < 0 {
                    sift_rs_slc_builder_invalidate(lcb, gi);
                    return SiftStatus::Ok;
                }
            }
        }
        let mut len = vec![0i64; nr.max(1)];
        let mut ln = vec![false; nr.max(1)];
        crate::try_status!(crate::status_of(
            err,
            sift_pg_granule_ints(v, pp, len.as_mut_ptr(), ln.as_mut_ptr())
        ));
        let mut tok = false;
        crate::try_status!(crate::status_of(
            err,
            sift_pg_granule_tags_exact(v, pp, nr as u32, &mut tok)
        ));
        if !tok {
            sift_rs_slc_builder_invalidate(lcb, gi);
            return SiftStatus::Ok;
        }
        let mut eoff = vec![0u32; nr + 1];
        for r in 0..nr {
            eoff[r + 1] = eoff[r] + if ln[r] { 0 } else { len[r] as u32 };
        }
        let ne = eoff[nr] as usize;
        if ne == 0 {
            return SiftStatus::Ok;
        }
        let mut sc_vecs: [Vec<CSiftStrCell>; SIFT_SLC_MAX_STR] = Default::default();
        for j in 0..usize::from(g.nstr) {
            sc_vecs[j] = vec![core::mem::zeroed(); ne];
            crate::try_status!(crate::status_of(
                err,
                sift_pg_granule_strs(v, sp[j], sc_vecs[j].as_mut_ptr())
            ));
            match tags_exact_or_invalidate(v, sp[j], ne as u32, lcb, gi, err) {
                Ok(true) => {}
                Ok(false) => return SiftStatus::Ok,
                Err(e) => return e,
            }
        }
        let mut vf_vecs: [Vec<f64>; SIFT_SLC_MAX_VAL] = Default::default();
        let mut vi_vecs: [Vec<i64>; SIFT_SLC_MAX_VAL] = Default::default();
        let mut vn_vecs: [Vec<bool>; SIFT_SLC_MAX_VAL] = Default::default();
        for j in 0..usize::from(g.nval) {
            vn_vecs[j] = vec![false; ne];
            let rs = if g.val_is_float[j] != 0 {
                vf_vecs[j] = vec![0.0f64; ne];
                crate::status_of(
                    err,
                    sift_pg_granule_f8(v, vp[j], vf_vecs[j].as_mut_ptr(), vn_vecs[j].as_mut_ptr()),
                )
            } else {
                vi_vecs[j] = vec![0i64; ne];
                crate::status_of(
                    err,
                    sift_pg_granule_ints(
                        v,
                        vp[j],
                        vi_vecs[j].as_mut_ptr(),
                        vn_vecs[j].as_mut_ptr(),
                    ),
                )
            };
            sift_pg_base::try_status!(rs);
            match tags_exact_or_invalidate(v, vp[j], ne as u32, lcb, gi, err) {
                Ok(true) => {}
                Ok(false) => return SiftStatus::Ok,
                Err(e) => return e,
            }
        }
        let p = &*p_ptr;
        let t_unit = (*p.sc).time_unit;
        let mut elem_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
        let mut elem_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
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
                            core::slice::from_raw_parts(cell.p.cast::<u8>(), cell.len as usize)
                        });
                    }
                }
                let mut v_row: [Option<f64>; SIFT_SLC_MAX_VAL] = [None; SIFT_SLC_MAX_VAL];
                for j in 0..usize::from(g.nval) {
                    if !vn_vecs[j][e] {
                        v_row[j] = Some(if g.val_is_float[j] != 0 {
                            vf_vecs[j][e]
                        } else {
                            vi_vecs[j][e] as f64
                        });
                    }
                }
                elem_strs.push(s_row);
                elem_vals.push(v_row);
            }
            let mut it = SiftScopeOwnersC::default();
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_spm_owners(p.pm.cast(), mem[r], &mut it)
            ));
            let mut ord = 0u32;
            loop {
                let mut has_next = false;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has_next)
                ));
                if !has_next {
                    break;
                }
                if ksn > 1 && (ord % ksn) != ksid {
                    continue;
                }
                let mut sk = 0i64;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_spm_key_of(p.pm.cast(), ord, &mut sk)
                ));
                sift_rs_slc_builder_add_fact(lcb, gi, sk, mem[r], time_b, &elem_strs, &elem_vals);
            }
        }
        SiftStatus::Ok
    })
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
    sift_pg_base::guard::call_host(|err| unsafe {
        let rs = crate::status_of(err, sift_pg_stringinfo_init(buf.cast()));
        if rs != SiftStatus::Ok || scan_ptr.is_null() || first >= end {
            return rs;
        }
        let scan = &*scan_ptr.cast::<CScopeCursor>();
        if scan.pm.is_null() {
            return SiftStatus::Ok;
        }
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let ng = sift_f2b_hook_list_cube_detect(scan.store, scan.cfg.cast(), groups.as_mut_ptr());
        if ng == 0 {
            return SiftStatus::Ok;
        }
        let lcb = sift_rs_slc_builder_new(
            opt_slice(groups.as_ptr().cast::<CListCubeGroup>(), ng as usize),
            ng,
        );
        let cfg_init = &*scan.cfg.cast::<CScopeCfgFull>();
        let has_list_meas = !cfg_init.list_meas.is_null()
            && (*cfg_init
                .list_meas
                .cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>())
            .n > 0;
        sift_rs_slc_builder_set_day_bucketed(lcb, has_list_meas);
        if has_list_meas {
            let lists = &*cfg_init
                .list_meas
                .cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>();
            for (gi, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                for v in 0..usize::from(grp.nval) {
                    let vleaf = grp.val_leaf[v];
                    for li in 0..usize::from(lists.n).min(lists.entry.len()) {
                        let lm = &lists.entry[li];
                        if lm.has_bins != 0 && lm.val_leaf == vleaf {
                            sift_rs_slc_builder_set_group_bins(lcb, gi as u8, v, lm.bin_cut);
                            break;
                        }
                    }
                }
            }
        }
        let parent_cx = sift_host_current_mcxt();
        let mut gcx = ptr::null_mut();
        let rs = sift_pg_mcxt_create(
            parent_cx,
            c"sift scope list cube granule".as_ptr(),
            false,
            &mut gcx,
            err,
        );
        if rs != SiftStatus::Ok {
            sift_rs_slc_builder_drop(lcb);
            return rs;
        }
        let mut status = crate::status_of(err, sift_f2b_hook_cursor_begin_pass_run(scan_ptr));
        let mut i = 0u32;
        if status == SiftStatus::Ok && first != 0 {
            status = crate::status_of(
                err,
                sift_f2b_hook_cursor_find_run(scan_ptr.cast(), first, &mut i),
            );
        }
        let mut g = first;
        let cfg = &*scan.cfg.cast::<CScopeCfgFull>();
        while g < end && status == SiftStatus::Ok {
            let mut p_ptr = ptr::null_mut();
            status = crate::status_of(err, sift_f2b_hook_cursor_part_run(scan_ptr, i, &mut p_ptr));
            if status != SiftStatus::Ok {
                break;
            }
            let p = &mut *p_ptr;
            let s_ptr = p.s.cast::<u8>();
            let s = &mut *p.s;
            let lim = end.min(s.base + s.ng);
            let mut part_ptr = ptr::null_mut();
            status = crate::status_of(
                err,
                sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part_ptr),
            );
            if status != SiftStatus::Ok {
                break;
            }
            let (mut mp, mut tp, mut ep) = (-1i32, -1i32, -1i32);
            status = crate::status_of(
                err,
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), cfg.member_leaf, false, &mut mp),
            );
            if status == SiftStatus::Ok {
                status = crate::status_of(
                    err,
                    sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), cfg.time_leaf, false, &mut tp),
                );
            }
            if status == SiftStatus::Ok && excl_leaf >= 0 {
                status = crate::status_of(
                    err,
                    sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), excl_leaf, false, &mut ep),
                );
            }
            if status != SiftStatus::Ok {
                break;
            }
            p.excl_leaf = excl_leaf;
            s.end = lim - s.base;
            if mp >= 0 && tp >= 0 {
                let ncols = usize::from((*part_ptr).hdr.ncols);
                for gi in (g - s.base)..(lim - s.base) {
                    status = sift_host_check_interrupts(err);
                    if status != SiftStatus::Ok {
                        break;
                    }
                    let old = sift_pg_mcxt_switch(gcx);
                    let mut want = vec![false; ncols.max(1)];
                    want[mp as usize] = true;
                    want[tp as usize] = true;
                    if ep >= 0 {
                        want[ep as usize] = true;
                    }
                    if !p.predicate.is_null() {
                        status = crate::status_of(
                            err,
                            sift_f2b_hook_cfg_predicate_want(
                                p_ptr,
                                s_ptr.cast(),
                                want.as_mut_ptr(),
                            ),
                        );
                    }
                    for grp in groups.iter().take(usize::from(ng)) {
                        if status == SiftStatus::Ok {
                            status = crate::status_of(
                                err,
                                mark_want_leaf(p_ptr, s_ptr.cast(), grp.parent_leaf, &mut want),
                            );
                        }
                        for &lf in &grp.str_leaf[..usize::from(grp.nstr)] {
                            if status == SiftStatus::Ok {
                                status = crate::status_of(
                                    err,
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lf, &mut want),
                                );
                            }
                        }
                        for &lf in &grp.val_leaf[..usize::from(grp.nval)] {
                            if status == SiftStatus::Ok {
                                status = crate::status_of(
                                    err,
                                    mark_want_leaf(p_ptr, s_ptr.cast(), lf, &mut want),
                                );
                            }
                        }
                    }
                    let mut gv: CF2sGranView = core::mem::zeroed();
                    if status == SiftStatus::Ok {
                        status = crate::status_of(
                            err,
                            sift_pg_view_open_project(
                                &mut gv,
                                p_ptr,
                                s_ptr.cast(),
                                gi,
                                want.as_mut_ptr(),
                                mp,
                                ep,
                            ),
                        );
                    }
                    let nr = usize::from(gv.gd.nrows);
                    if status == SiftStatus::Ok && nr > 0 {
                        let mut mem = vec![0i64; nr];
                        let mut tm = vec![0i64; nr];
                        let mut mn = vec![false; nr];
                        let mut tn = vec![false; nr];
                        let mut rows = SiftScopeRowsFullC::default();
                        rows.n = nr as u32;
                        status = crate::status_of(
                            err,
                            sift_pg_granule_ints(&gv.v, mp, mem.as_mut_ptr(), mn.as_mut_ptr()),
                        );
                        if status == SiftStatus::Ok {
                            status = crate::status_of(
                                err,
                                sift_pg_granule_ints(&gv.v, tp, tm.as_mut_ptr(), tn.as_mut_ptr()),
                            );
                        }
                        let mut ex_vec: Vec<u8> = Vec::new();
                        if status == SiftStatus::Ok && ep >= 0 {
                            let mut ev = vec![0i64; nr];
                            let mut enl = vec![false; nr];
                            status = crate::status_of(
                                err,
                                sift_pg_granule_ints(&gv.v, ep, ev.as_mut_ptr(), enl.as_mut_ptr()),
                            );
                            if status == SiftStatus::Ok {
                                ex_vec.extend(enl.iter().map(|&n| u8::from(!n)));
                                rows.excluded = ex_vec.as_mut_ptr();
                            }
                        }
                        if status == SiftStatus::Ok {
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
                                status = crate::status_of(
                                    err,
                                    sift_f2b_hook_cfg_predicate_filter(
                                        p_ptr,
                                        s_ptr.cast(),
                                        (&raw const gv.v).cast(),
                                        ptr::null(),
                                        (&raw mut rows).cast(),
                                        &mut pass,
                                    ),
                                );
                            }
                            if status == SiftStatus::Ok && pass {
                                for (k_i, grp) in groups.iter().take(usize::from(ng)).enumerate() {
                                    status = crate::status_of(
                                        err,
                                        slc_scan_grp(
                                            lcb,
                                            k_i as u8,
                                            grp,
                                            p_ptr,
                                            s_ptr.cast(),
                                            &gv.v,
                                            nr,
                                            &mem,
                                            &mn,
                                            &tm,
                                            &tn,
                                            rows.excluded,
                                            ksid,
                                            ksn,
                                            has_list_meas,
                                        ),
                                    );
                                    if status != SiftStatus::Ok {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    let _ = sift_pg_mcxt_switch(old);
                    let _ = sift_host_pg_mcxt_reset(gcx, err);
                    if status != SiftStatus::Ok {
                        break;
                    }
                }
            }
            g = lim;
            i += 1;
        }
        let _ = crate::status_of(err, sift_f2b_hook_cursor_close_run(scan_ptr.cast()));
        let _ = sift_host_pg_mcxt_delete(gcx, err);
        if status == SiftStatus::Ok {
            let (mut wrote, mut out_ptr) = (false, ptr::null_mut());
            let (mut out_len, mut out_cap) = (0usize, 0usize);
            status = crate::guard::run_ffi(err, || {
                sift_rs_slc_builder_finish(
                    lcb,
                    &mut wrote,
                    &mut out_ptr,
                    &mut out_len,
                    &mut out_cap,
                )
            });
            if status == SiftStatus::Ok && wrote {
                status = crate::status_of(
                    err,
                    sift_pg_stringinfo_init_set(buf.cast(), out_ptr, out_len as i32),
                );
                if status == SiftStatus::Ok {
                    let data_p = *(buf.cast::<*const c_char>());
                    status = crate::status_of(
                        err,
                        sift_pg_build_set_list_cube(b, data_p, out_len as u64),
                    );
                }
            }
            if !out_ptr.is_null() {
                drop(Vec::from_raw_parts(out_ptr, out_len, out_cap));
            }
        }
        sift_rs_slc_builder_drop(lcb);
        status
    })
}
pub unsafe fn sift_f2b_hook_list_cube_clean(sc_ptr: *const CScopeHandle) -> bool {
    unsafe {
        let sc = &*sc_ptr;
        let p_ptr = sc.source_arg;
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
pub unsafe fn sift_f2b_hook_list_cube_read_raw(sc_ptr: *const CScopeHandle) -> Option<Vec<u8>> {
    unsafe {
        let sc = &*sc_ptr;
        if (sc.meta.hdr.flags & SIFT_SMETA_LIST_CUBE) == 0 || sc.meta.list_cube.len == 0 {
            return None;
        }
        let mut raw = vec![0u8; sc.meta.list_cube.len as usize];
        crate::scope::store::section_read_bytes(
            (&raw const sc.meta.list_cube).cast(),
            0,
            &mut raw,
        )
        .ok()?;
        Some(raw)
    }
}
pub(crate) unsafe fn sift_f2b_hook_list_cube_layout_run(
    meta_ptr: *const SiftScopeMetaC,
    out_ptr: *mut CSiftF2ScopeLayout,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let (meta, out) = unsafe { (&*meta_ptr, &mut *out_ptr) };
        out.nlist_cubes = 0;
        if (meta.hdr.flags & SIFT_SMETA_LIST_CUBE) == 0 || meta.list_cube.len == 0 {
            return SiftStatus::Ok;
        }
        let mut raw = vec![0u8; meta.list_cube.len as usize];
        let st = crate::scope::store::section_read_bytes(
            (&raw const meta.list_cube).cast(),
            0,
            &mut raw,
        );
        if let Err(e) = st {
            return crate::scope::store::run_eb(err, |_| e.status());
        }
        let mut lch = CListCubeHdr::default();
        let mut lcg = [CListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        if unsafe {
            sift_rs_slc_read_header(
                opt_slice(raw.as_ptr(), (raw.len() as u64) as usize),
                raw.len() as u64,
                &mut lch,
                lcg.as_mut_ptr(),
            )
        } {
            let n = usize::from(lch.ngroups).min(4);
            out.nlist_cubes = n as u8;
            for (dst, src) in out.list_cubes.iter_mut().zip(lcg.iter()).take(n) {
                dst.parent_leaf = src.parent_leaf;
                dst.nstr = src.nstr;
                dst.nval = src.nval;
                dst.complete = src.complete;
                dst.str_leaf = src.str_leaf;
                dst.val_leaf = src.val_leaf;
                dst.val_is_float = src.val_is_float;
            }
        }
        SiftStatus::Ok
    })
}
