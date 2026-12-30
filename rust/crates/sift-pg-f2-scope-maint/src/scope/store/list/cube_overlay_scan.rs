use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::host::{
    sift_rs_slc_builder_drop, sift_rs_slc_builder_finish, sift_rs_slc_builder_set_day_bucketed,
    sift_rs_slc_builder_set_group_bins,
};
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_predicate_filter, sift_f2b_hook_cfg_predicate_want,
};
use crate::scope::store::cfg::structs::{
    CF2sGranView, CScopeCfgFull, sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs,
    sift_pg_granule_tags_exact, sift_pg_rowbuf_is_group, sift_pg_slot_phys_direct,
    sift_pg_view_open_project,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::maps_rt::scale_time;
use crate::scope::store::ops_api::sift_f2s_exclude_absorbed;
use crate::scope::store::pg_leaf::sift_pg_mcxt_switch;
use crate::scope::store::slot_meta_rt::sift_f2s_granule_gone;
use crate::scope::store::slot_rt::sift_f2s_slot_of;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::shared::CRowBuf;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
use sift_pg_base::guard::opt_slice;
use std::collections::HashSet;

pub(super) const SLC_OVERLAY_MAX_ROWS: usize = 4096;

unsafe fn mark_leaf(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
    want: &mut [bool],
) -> Result<i32, sift_host::SiftError> {
    let mut phys = -1i32;
    unsafe { sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), leaf, false, &mut phys)? };
    if phys >= 0 && (phys as usize) < want.len() {
        want[phys as usize] = true;
    }
    Ok(phys)
}

unsafe fn mark_leaf_list(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaves: &[u16],
    want: &mut [bool],
    out: &mut [i32],
) -> Result<bool, sift_host::SiftError> {
    for (j, &lf) in leaves.iter().enumerate() {
        let ph = unsafe { mark_leaf(p_ptr, s_ptr, i32::from(lf), want)? };
        if ph < 0 {
            return Ok(false);
        }
        out[j] = ph;
    }
    Ok(true)
}

pub(super) unsafe fn replacement_touches_list_cube(
    p: &CScopeParts,
    cfg: &CScopeCfgFull,
    grp: &CSiftScopeListCubeGroup,
) -> bool {
    if !p.has_replacements {
        return false;
    }
    if p.patched_leaves.is_null() || !p.predicate.is_null() {
        return true;
    }
    let ncols = unsafe { (*p.store).ncols };
    let is_patched = |leaf: i32| -> bool {
        leaf >= 0 && leaf < ncols && unsafe { *p.patched_leaves.add(leaf as usize) }
    };
    is_patched(cfg.member_leaf)
        || is_patched(cfg.time_leaf)
        || is_patched(p.excl_leaf)
        || is_patched(i32::from(grp.parent_leaf))
        || grp.str_leaf[..usize::from(grp.nstr)]
            .iter()
            .any(|&lf| is_patched(i32::from(lf)))
        || grp.val_leaf[..usize::from(grp.nval)]
            .iter()
            .any(|&lf| is_patched(i32::from(lf)))
}

struct OpenedGranule {
    gv: CF2sGranView,
    nr: usize,
    mem: Vec<i64>,
    mn: Vec<bool>,
    tm: Vec<i64>,
    tn: Vec<bool>,
    ex_vec: Vec<u8>,
    rows: SiftScopeRowsFullC,
    pp: i32,
    sp: [i32; SIFT_SLC_MAX_STR],
    vp: [i32; SIFT_SLC_MAX_VAL],
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_granule_filtered(
    p_ptr: *mut CScopeParts,
    cfg: &CScopeCfgFull,
    excl_leaf: i32,
    grp: Option<&CSiftScopeListCubeGroup>,
    s_ptr: *mut CScopeSlot,
    g: u32,
    selected_rows: Option<&[u16]>,
    member_filter: Option<&[i64]>,
) -> Result<Option<OpenedGranule>, sift_host::SiftError> {
    unsafe {
        let p = &*p_ptr;
        let mut part_ptr = ptr::null_mut();
        sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part_ptr)?;
        let ncols = usize::from((*part_ptr).hdr.ncols);
        let mut want = vec![false; ncols.max(1)];
        let mp = mark_leaf(p_ptr, s_ptr, cfg.member_leaf, &mut want)?;
        let tp = mark_leaf(p_ptr, s_ptr, cfg.time_leaf, &mut want)?;
        if mp < 0 || tp < 0 {
            return Ok(None);
        }
        let ep = if excl_leaf >= 0 {
            mark_leaf(p_ptr, s_ptr, excl_leaf, &mut want)?
        } else {
            -1
        };
        if !p.predicate.is_null() {
            sift_f2b_hook_cfg_predicate_want(p_ptr, s_ptr.cast(), want.as_mut_ptr())?;
        }
        let (mut pp, mut sp, mut vp) =
            (-1i32, [-1i32; SIFT_SLC_MAX_STR], [-1i32; SIFT_SLC_MAX_VAL]);
        if let Some(ginfo) = grp {
            pp = mark_leaf(p_ptr, s_ptr, i32::from(ginfo.parent_leaf), &mut want)?;
            if pp < 0
                || !mark_leaf_list(
                    p_ptr,
                    s_ptr,
                    &ginfo.str_leaf[..usize::from(ginfo.nstr)],
                    &mut want,
                    &mut sp,
                )?
                || !mark_leaf_list(
                    p_ptr,
                    s_ptr,
                    &ginfo.val_leaf[..usize::from(ginfo.nval)],
                    &mut want,
                    &mut vp,
                )?
            {
                return Ok(None);
            }
        }
        let mut gv: CF2sGranView = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_view_open_project(&mut gv, p_ptr, s_ptr.cast(), g, want.as_mut_ptr(), mp, ep)?;
        let nr = usize::from(gv.gd.nrows);
        if nr == 0 {
            return Ok(Some(OpenedGranule {
                gv,
                nr: 0,
                mem: Vec::new(),
                mn: Vec::new(),
                tm: Vec::new(),
                tn: Vec::new(),
                ex_vec: Vec::new(),
                rows: SiftScopeRowsFullC::default(),
                pp,
                sp,
                vp,
            }));
        }
        let mut mem = vec![0i64; nr];
        let mut mn = vec![false; nr];
        sift_pg_granule_ints(&gv.v, mp, mem.as_mut_ptr(), mn.as_mut_ptr())?;
        if let Some(mf) = member_filter {
            let any_match = match selected_rows {
                Some(sel) => sel.iter().any(|&r| {
                    (r as usize) < nr
                        && !mn[r as usize]
                        && mf.binary_search(&mem[r as usize]).is_ok()
                }),
                None => (0..nr).any(|r| !mn[r] && mf.binary_search(&mem[r]).is_ok()),
            };
            if !any_match {
                return Ok(Some(OpenedGranule {
                    gv,
                    nr: 0,
                    mem,
                    mn,
                    tm: Vec::new(),
                    tn: Vec::new(),
                    ex_vec: Vec::new(),
                    rows: SiftScopeRowsFullC::default(),
                    pp,
                    sp,
                    vp,
                }));
            }
        }
        let mut tm = vec![0i64; nr];
        let mut tn = vec![false; nr];
        sift_pg_granule_ints(&gv.v, tp, tm.as_mut_ptr(), tn.as_mut_ptr())?;
        let mut rows = SiftScopeRowsFullC {
            n: nr as u32,
            ..SiftScopeRowsFullC::default()
        };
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
            g,
            ptr::null(),
            nr as u32,
            (&raw mut rows).cast(),
        );
        if !p.predicate.is_null() {
            let mut pass = true;
            sift_f2b_hook_cfg_predicate_filter(
                p_ptr,
                s_ptr.cast(),
                (&raw const gv.v).cast(),
                ptr::null(),
                (&raw mut rows).cast(),
                &mut pass,
            )?;
            if !pass {
                return Ok(Some(OpenedGranule {
                    gv,
                    nr: 0,
                    mem,
                    mn,
                    tm,
                    tn,
                    ex_vec,
                    rows,
                    pp,
                    sp,
                    vp,
                }));
            }
        }
        Ok(Some(OpenedGranule {
            gv,
            nr,
            mem,
            mn,
            tm,
            tn,
            ex_vec,
            rows,
            pp,
            sp,
            vp,
        }))
    }
}

pub(super) struct GranScanCtx<'a> {
    pub p_ptr: *mut CScopeParts,
    pub cfg: &'a CScopeCfgFull,
    pub grp: &'a CSiftScopeListCubeGroup,
    pub excl_leaf: i32,
    pub is_day: bool,
    pub ranged: bool,
    pub t_lo: i32,
    pub t_hi: i32,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub rows_used: usize,
}

impl<'a> GranScanCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn scan_granule<F>(
        &mut self,
        s_ptr: *mut CScopeSlot,
        g: u32,
        selected_rows: Option<&[u16]>,
        skip_dead: bool,
        member_filter: Option<&[i64]>,
        mut on_fact: F,
    ) -> Result<bool, sift_host::SiftError>
    where
        F: FnMut(
            i64,
            i32,
            &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
            &[[Option<f64>; SIFT_SLC_MAX_VAL]],
        ),
    {
        unsafe {
            let mut eb = SiftErrBuf::default();
            if !sift_host_check_interrupts(&mut eb).is_ok() {
                return Ok(false);
            }
            let p = &*self.p_ptr;
            let old = sift_pg_mcxt_switch(self.gcx);
            let res = (|| -> Result<bool, sift_host::SiftError> {
                let Some(og) = open_granule_filtered(
                    self.p_ptr,
                    self.cfg,
                    self.excl_leaf,
                    Some(self.grp),
                    s_ptr,
                    g,
                    selected_rows,
                    member_filter,
                )?
                else {
                    return Ok(false);
                };
                if og.nr == 0 {
                    return Ok(true);
                }
                let mut dead_ords_ptr = ptr::null();
                let dead_sl = if skip_dead {
                    let nd = sift_f2s_granule_gone(self.p_ptr, s_ptr, g, &mut dead_ords_ptr);
                    opt_slice(dead_ords_ptr, nd as usize)
                } else {
                    &[]
                };
                let t_unit = (*p.sc).time_unit;
                let mut matched_rows: Vec<usize> = Vec::new();
                let check_row = |r: usize, matched: &mut Vec<usize>| {
                    if r >= og.nr || og.mn[r] || og.tn[r] {
                        return;
                    }
                    if !og.ex_vec.is_empty() && og.ex_vec[r] != 0 {
                        return;
                    }
                    if !og.rows.excluded.is_null() && *og.rows.excluded.add(r) != 0 {
                        return;
                    }
                    if !dead_sl.is_empty() && dead_sl.binary_search(&(r as u16)).is_ok() {
                        return;
                    }
                    if let Some(mf) = member_filter
                        && mf.binary_search(&og.mem[r]).is_err()
                    {
                        return;
                    }
                    let time_b = if self.is_day {
                        scope_day_of(scale_time(og.tm[r], t_unit))
                    } else {
                        scope_month_of(scale_time(og.tm[r], t_unit))
                    };
                    if self.ranged && (time_b < self.t_lo || time_b > self.t_hi) {
                        return;
                    }
                    matched.push(r);
                };
                match selected_rows {
                    Some(sel) => {
                        for &r in sel {
                            check_row(r as usize, &mut matched_rows);
                        }
                    }
                    None => {
                        for r in 0..og.nr {
                            check_row(r, &mut matched_rows);
                        }
                    }
                }
                if matched_rows.is_empty() {
                    return Ok(true);
                }
                self.rows_used += matched_rows.len();
                if self.rows_used > SLC_OVERLAY_MAX_ROWS {
                    return Ok(false);
                }
                let mut len = vec![0i64; og.nr];
                let mut ln = vec![false; og.nr];
                sift_pg_granule_ints(&og.gv.v, og.pp, len.as_mut_ptr(), ln.as_mut_ptr())?;
                let mut tok = false;
                sift_pg_granule_tags_exact(&og.gv.v, og.pp, og.nr as u32, &mut tok)?;
                if !tok {
                    return Ok(false);
                }
                let mut eoff = vec![0u32; og.nr + 1];
                for r in 0..og.nr {
                    eoff[r + 1] = eoff[r] + if ln[r] { 0 } else { len[r] as u32 };
                }
                let ne = eoff[og.nr] as usize;
                if ne == 0 {
                    return Ok(true);
                }
                let mut sc_vecs: [Vec<CSiftStrCell>; SIFT_SLC_MAX_STR] = Default::default();
                for j in 0..usize::from(self.grp.nstr) {
                    sc_vecs[j] = vec![sift_pg_base::zero::FromZeros::new_zeroed(); ne];
                    sift_pg_granule_strs(&og.gv.v, og.sp[j], sc_vecs[j].as_mut_ptr())?;
                    let mut st_ok = false;
                    sift_pg_granule_tags_exact(&og.gv.v, og.sp[j], ne as u32, &mut st_ok)?;
                    if !st_ok {
                        return Ok(false);
                    }
                }
                let mut vf_vecs: [Vec<f64>; SIFT_SLC_MAX_VAL] = Default::default();
                let mut vi_vecs: [Vec<i64>; SIFT_SLC_MAX_VAL] = Default::default();
                let mut vn_vecs: [Vec<bool>; SIFT_SLC_MAX_VAL] = Default::default();
                for j in 0..usize::from(self.grp.nval) {
                    vn_vecs[j] = vec![false; ne];
                    if self.grp.val_is_float[j] != 0 {
                        vf_vecs[j] = vec![0.0f64; ne];
                        sift_pg_granule_f8(
                            &og.gv.v,
                            og.vp[j],
                            vf_vecs[j].as_mut_ptr(),
                            vn_vecs[j].as_mut_ptr(),
                        )?;
                    } else {
                        vi_vecs[j] = vec![0i64; ne];
                        sift_pg_granule_ints(
                            &og.gv.v,
                            og.vp[j],
                            vi_vecs[j].as_mut_ptr(),
                            vn_vecs[j].as_mut_ptr(),
                        )?;
                    }
                    let mut vt_ok = false;
                    sift_pg_granule_tags_exact(&og.gv.v, og.vp[j], ne as u32, &mut vt_ok)?;
                    if !vt_ok {
                        return Ok(false);
                    }
                }
                let mut elem_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
                let mut elem_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
                for r in matched_rows {
                    let (e0, e1) = (eoff[r] as usize, eoff[r + 1] as usize);
                    if e0 == e1 {
                        continue;
                    }
                    let time_b = if self.is_day {
                        scope_day_of(scale_time(og.tm[r], t_unit))
                    } else {
                        scope_month_of(scale_time(og.tm[r], t_unit))
                    };
                    elem_strs.clear();
                    elem_vals.clear();
                    for e in e0..e1 {
                        let mut s_row: [Option<&[u8]>; SIFT_SLC_MAX_STR] = [None; SIFT_SLC_MAX_STR];
                        for j in 0..usize::from(self.grp.nstr) {
                            let cell = sc_vecs[j][e];
                            if !cell.isnull {
                                s_row[j] = Some(if cell.len == 0 || cell.p.is_null() {
                                    &[][..]
                                } else {
                                    sift_pg_base::guard::opt_slice(
                                        cell.p.cast::<u8>(),
                                        cell.len as usize,
                                    )
                                });
                            }
                        }
                        let mut v_row: [Option<f64>; SIFT_SLC_MAX_VAL] = [None; SIFT_SLC_MAX_VAL];
                        for j in 0..usize::from(self.grp.nval) {
                            if !vn_vecs[j][e] {
                                v_row[j] = Some(if self.grp.val_is_float[j] != 0 {
                                    vf_vecs[j][e]
                                } else {
                                    vi_vecs[j][e] as f64
                                });
                            }
                        }
                        elem_strs.push(s_row);
                        elem_vals.push(v_row);
                    }
                    on_fact(og.mem[r], time_b, &elem_strs, &elem_vals);
                }
                Ok(true)
            })();
            let _ = sift_pg_mcxt_switch(old);
            sift_pg_base::pg::mcxt::pg_mcxt_reset(self.gcx.cast());
            res
        }
    }

    pub(super) unsafe fn collect_live_member_days(
        &self,
        base_refs: &[u32],
        probe_mems: &[i64],
    ) -> Option<HashSet<(i64, i32)>> {
        unsafe {
            let p = &*self.p_ptr;
            let t_unit = (*p.sc).time_unit;
            let mut live_md: HashSet<(i64, i32)> = HashSet::new();
            for &gidx in base_refs {
                let mut g = 0u32;
                let s_ptr = sift_f2s_slot_of(self.p_ptr, gidx, &mut g);
                if s_ptr.is_null() {
                    continue;
                }
                let old = sift_pg_mcxt_switch(self.gcx);
                let step_ok = (|| -> Result<bool, sift_host::SiftError> {
                    let Some(og) = open_granule_filtered(
                        self.p_ptr,
                        self.cfg,
                        self.excl_leaf,
                        None,
                        s_ptr,
                        g,
                        None,
                        Some(probe_mems),
                    )?
                    else {
                        return Ok(false);
                    };
                    if og.nr == 0 {
                        return Ok(true);
                    }
                    let mut dead_ords_ptr = ptr::null();
                    let nd = sift_f2s_granule_gone(self.p_ptr, s_ptr, g, &mut dead_ords_ptr);
                    let dead_sl = opt_slice(dead_ords_ptr, nd as usize);
                    for r in 0..og.nr {
                        if og.mn[r]
                            || og.tn[r]
                            || (!og.rows.excluded.is_null() && *og.rows.excluded.add(r) != 0)
                            || (!dead_sl.is_empty() && dead_sl.binary_search(&(r as u16)).is_ok())
                            || probe_mems.binary_search(&og.mem[r]).is_err()
                        {
                            continue;
                        }
                        let tb = if self.is_day {
                            scope_day_of(scale_time(og.tm[r], t_unit))
                        } else {
                            scope_month_of(scale_time(og.tm[r], t_unit))
                        };
                        live_md.insert((og.mem[r], tb));
                    }
                    Ok(true)
                })();
                let _ = sift_pg_mcxt_switch(old);
                sift_pg_base::pg::mcxt::pg_mcxt_reset(self.gcx.cast());
                if !matches!(step_ok, Ok(true)) {
                    return None;
                }
            }
            Some(live_md)
        }
    }
}

#[inline]
unsafe fn rowbuf_leaf_tagged(rb: &CRowBuf, leaf: usize, idx: usize) -> bool {
    unsafe {
        if rb.tag.is_null() {
            return false;
        }
        let tp = *rb.tag.add(leaf);
        !tp.is_null() && *tp.add(idx) != 0
    }
}

#[inline]
unsafe fn rowbuf_leaf_is_null(rb: &CRowBuf, leaf: usize, idx: usize) -> bool {
    unsafe {
        let nl = *rb.isnull.add(leaf);
        !nl.is_null() && *nl.add(idx)
    }
}

pub(super) unsafe fn extract_rowbuf_fact<'a>(
    rb_ptr: *const CRowBuf,
    r: usize,
    grp: &CSiftScopeListCubeGroup,
    elem_strs: &mut Vec<[Option<&'a [u8]>; SIFT_SLC_MAX_STR]>,
    elem_vals: &mut Vec<[Option<f64>; SIFT_SLC_MAX_VAL]>,
) -> bool {
    unsafe {
        let rb = &*rb_ptr;
        if r >= rb.n as usize {
            return false;
        }
        let pl = usize::from(grp.parent_leaf);
        if !sift_pg_rowbuf_is_group(rb_ptr.cast(), pl as i32) || rowbuf_leaf_tagged(rb, pl, r) {
            return false;
        }
        let es = *rb.estart.add(pl);
        if es.is_null() {
            return false;
        }
        let (e0, e1) = ((*es.add(r)) as usize, (*es.add(r + 1)) as usize);
        elem_strs.clear();
        elem_vals.clear();
        for e in e0..e1 {
            let mut s_row: [Option<&'a [u8]>; SIFT_SLC_MAX_STR] = [None; SIFT_SLC_MAX_STR];
            for j in 0..usize::from(grp.nstr) {
                let sl = usize::from(grp.str_leaf[j]);
                if rowbuf_leaf_tagged(rb, sl, e) {
                    return false;
                }
                if !rowbuf_leaf_is_null(rb, sl, e) {
                    let len = *(*rb.slen.add(sl)).add(e) as usize;
                    let ptr_b = *(*rb.s.add(sl)).add(e);
                    s_row[j] = Some(if len == 0 || ptr_b.is_null() {
                        &[][..]
                    } else {
                        sift_pg_base::guard::opt_slice(ptr_b.cast::<u8>(), len)
                    });
                }
            }
            let mut v_row: [Option<f64>; SIFT_SLC_MAX_VAL] = [None; SIFT_SLC_MAX_VAL];
            for j in 0..usize::from(grp.nval) {
                let vl = usize::from(grp.val_leaf[j]);
                if rowbuf_leaf_tagged(rb, vl, e) {
                    return false;
                }
                if !rowbuf_leaf_is_null(rb, vl, e) {
                    v_row[j] = Some(if grp.val_is_float[j] != 0 {
                        *(*rb.f.add(vl)).add(e)
                    } else {
                        *(*rb.i.add(vl)).add(e) as f64
                    });
                }
            }
            elem_strs.push(s_row);
            elem_vals.push(v_row);
        }
        true
    }
}

pub(super) unsafe fn configure_overlay_builder(
    lcb: *mut u8,
    grp: &CSiftScopeListCubeGroup,
    cfg: &CScopeCfgFull,
    is_day: bool,
) {
    unsafe {
        sift_rs_slc_builder_set_day_bucketed(lcb.cast(), is_day);
        if is_day && !cfg.list_meas.is_null() {
            let lists = &*cfg
                .list_meas
                .cast::<crate::scope::store::list::meas_exec::CSiftScopeListMeasures>();
            for v in 0..usize::from(grp.nval) {
                let vleaf = grp.val_leaf[v];
                for li in 0..usize::from(lists.n).min(lists.entry.len()) {
                    let lm = &lists.entry[li];
                    if lm.has_bins != 0 && lm.val_leaf == vleaf {
                        sift_rs_slc_builder_set_group_bins(lcb.cast(), 0, v, lm.bin_cut);
                        break;
                    }
                }
            }
        }
    }
}

pub(super) unsafe fn finish_overlay_builder(lcb: *mut u8) -> Option<Vec<u8>> {
    unsafe {
        let (mut wrote, mut out_ptr) = (false, ptr::null_mut());
        let (mut out_len, mut out_cap) = (0usize, 0usize);
        let ok = sift_rs_slc_builder_finish(
            lcb.cast(),
            &mut wrote,
            &mut out_ptr,
            &mut out_len,
            &mut out_cap,
        )
        .is_ok();
        sift_rs_slc_builder_drop(lcb.cast());
        if !ok {
            if !out_ptr.is_null() {
                drop(Vec::from_raw_parts(out_ptr, out_len, out_cap));
            }
            return None;
        }
        if wrote && !out_ptr.is_null() {
            Some(Vec::from_raw_parts(out_ptr, out_len, out_cap))
        } else {
            if !out_ptr.is_null() {
                drop(Vec::from_raw_parts(out_ptr, out_len, out_cap));
            }
            None
        }
    }
}
