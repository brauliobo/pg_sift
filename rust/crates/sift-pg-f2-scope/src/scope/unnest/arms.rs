use crate::f2::consts::{SIFT_F2_PULL_MAX_CHILD, SIFT_POINT_MAX_VALUES};
use crate::f2::scope::unnest::format1::{Format1Source, ScanKeys, restrict_source};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::sift_f2_unnest_close;
use crate::f2::scope::unnest::run::rows::xtest_open_inner;
use crate::f2::scope::unnest::run::{
    unnest_batch_inner, unnest_open_run_inner, unnest_pull_begin_inner, unnest_pull_end_inner,
};
use crate::host::{
    desc_part_gen, sift_rs_map_preagg_cover as sift_rs_mc_cover,
    sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule,
};
use crate::shared::{
    CSiftAggSpec, CSiftColSchema, CSiftF2ElemStream, CSiftF2GranOffer, CSiftF2PullCol, CSiftF2PullGroup,
    CSiftF2PullMask, CSiftF2PullSpec, CSiftVec, CSiftVexprMaskIn, SiftColPred,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP, SIFT_COL_CMP_JSON_TYPE, SIFT_COL_CMP_KEY_EXISTS,
    SIFT_COL_CMP_SHAPE,
};
use sift_f2_agg::unnest::parallel_streams::{ArmGranSet, intersect_skip_gens, sorted_u64_contains};
use sift_pg_agg_exec::shared::f1_abi_src::SiftAggInColC;
use sift_pg_base::abi::consts_shared::SIFT_AGG_MAX_COLS;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;
struct SharedSpec {
    ps: CSiftF2PullSpec,
    cols: Vec<CSiftF2PullCol>,
    masks: Vec<CSiftF2PullMask>,
    groups: Vec<CSiftF2PullGroup>,
    preds: Vec<SiftColPred>,
    zones: Vec<CSiftColPrune>,
}
#[derive(Default)]
struct ArmMap {
    mask: Vec<usize>,
    group: Vec<usize>,
    child: Vec<[usize; SIFT_F2_PULL_MAX_CHILD]>,
    col: Vec<CSiftVec>,
    masks: Vec<CSiftVexprMaskIn>,
    elem: Vec<CSiftF2ElemStream>,
}
struct UnnestArmsCtx {
    n: usize,
    alone: *mut bool,
    u_arr: *mut CUnRun,
    maps: Vec<*mut c_void>,
    skip_gens: Vec<Vec<u64>>,
    served: Vec<ArmGranSet>,
    shared_preds: bool,
    cb_err: Option<sift_host::SiftError>,
}
fn same_col(a: &CSiftF2PullCol, b: &CSiftF2PullCol) -> bool {
    a.leaf == b.leaf
        && a.vec_type == b.vec_type
        && a.scale == b.scale
        && a.kind == b.kind
        && a.int_bits == b.int_bits
        && a.null_raises == b.null_raises
        && a.nan == b.nan
}
fn same_group(a: &CSiftF2PullGroup, b: &CSiftF2PullGroup) -> bool {
    (a.leaf, a.image, a.absent_empty, a.objects, a.null_arrays)
        == (b.leaf, b.image, b.absent_empty, b.objects, b.null_arrays)
}
fn union_col(sh: &mut SharedSpec, c: &CSiftF2PullCol) -> usize {
    if let Some(i) = sh.cols.iter().position(|x| same_col(x, c)) {
        return i;
    }
    sh.cols.push(*c);
    sh.cols.len() - 1
}
fn union_child(cols: &mut [CSiftF2PullCol; SIFT_F2_PULL_MAX_CHILD], n: &mut c_int, c: &CSiftF2PullCol) -> c_int {
    let nu = (*n).max(0) as usize;
    for (i, item) in cols.iter().enumerate().take(nu) {
        if same_col(item, c) {
            return i as c_int;
        }
    }
    if nu == SIFT_F2_PULL_MAX_CHILD {
        return -1;
    }
    cols[nu] = *c;
    *n += 1;
    nu as c_int
}
fn union_mask(sh: &mut SharedSpec, leaf: c_int) -> usize {
    if let Some(i) = sh.masks.iter().position(|x| x.leaf == leaf) {
        return i;
    }
    sh.masks.push(CSiftF2PullMask { leaf });
    sh.masks.len() - 1
}
fn groups_fit(sh: &SharedSpec, arm: &CSiftF2PullSpec) -> bool {
    for ag in unsafe { sift_pg_base::guard::opt_slice(arm.group, arm.ngroups.max(0) as usize) } {
        if let Some(existing) = sh.groups.iter().find(|sg| same_group(sg, ag)) {
            let mut tmp = *existing;
            for c in 0..(ag.nchild.max(0) as usize) {
                if union_child(&mut tmp.child, &mut tmp.nchild, &ag.child[c]) < 0 {
                    return false;
                }
            }
        }
    }
    true
}
fn union_group(sh: &mut SharedSpec, g: &CSiftF2PullGroup) -> (usize, [usize; SIFT_F2_PULL_MAX_CHILD]) {
    let k = match sh.groups.iter().position(|sg| same_group(sg, g)) {
        Some(idx) => idx,
        None => {
            sh.groups.push(CSiftF2PullGroup { nchild: 0, child: FromZeros::new_zeroed(), ..*g });
            sh.groups.len() - 1
        }
    };
    let mut child = [0usize; SIFT_F2_PULL_MAX_CHILD];
    let gk = &mut sh.groups[k];
    for c in 0..(g.nchild.max(0) as usize) {
        let idx = union_child(&mut gk.child, &mut gk.nchild, &g.child[c]);
        child[c] = idx.max(0) as usize;
    }
    (k, child)
}
fn same_pred_val(t: u8, op: u32, a: &SiftColValue, b: &SiftColValue) -> bool {
    if a.isnull != b.isnull {
        return false;
    }
    if a.isnull {
        return true;
    }
    if op == SIFT_COL_CMP_JSON_TYPE || op == SIFT_COL_CMP_KEY_EXISTS {
        return unsafe { a.v.i == b.v.i };
    }
    if t == UN_COLT_TEXT || t == UN_COLT_BYTEA {
        if a.len != b.len {
            return false;
        }
        if a.len == 0 {
            return true;
        }
        let sa = unsafe { crate::guard::opt_slice(a.v.s.cast::<u8>(), a.len as usize) };
        let sb = unsafe { crate::guard::opt_slice(b.v.s.cast::<u8>(), b.len as usize) };
        return sa == sb;
    }
    if t == UN_COLT_FLOAT4 || t == UN_COLT_FLOAT8 {
        return unsafe { a.v.f.to_bits() == b.v.f.to_bits() };
    }
    unsafe { a.v.i == b.v.i && a.lo == b.lo }
}
unsafe fn same_pred(sch: *const CSiftColSchema, a: &SiftColPred, b: &SiftColPred) -> bool {
    if a.col != b.col || a.op != b.op || a.nvals != b.nvals || a.collid != b.collid || a.exc_pass != b.exc_pass {
        return false;
    }
    if a.nvals == 0 {
        return true;
    }
    if a.op == SIFT_COL_CMP_SHAPE
        || a.op == SIFT_COL_CMP_ARR_OVERLAP
        || a.op == SIFT_COL_CMP_ARR_CONTAINS
        || sch.is_null()
        || a.col < 0
        || a.col >= unsafe { (&*sch).ncols }
    {
        return a.vals == b.vals;
    }
    let sch_ref = unsafe { &*sch };
    let t = unsafe { opt_slice(sch_ref.cols, sch_ref.ncols as usize)[a.col as usize].r#type };
    let av = unsafe { opt_slice(a.vals, a.nvals as usize) };
    let bv = unsafe { opt_slice(b.vals, a.nvals as usize) };
    for (va, vb) in av.iter().zip(bv) {
        if !same_pred_val(t, a.op, va, vb) {
            return false;
        }
    }
    true
}
unsafe fn same_prune(sch: *const CSiftColSchema, a: &CSiftColPrune, b: &CSiftColPrune) -> bool {
    unsafe {
        if a.npreds != b.npreds
            || a.any != b.any
            || a.nkids != b.nkids
            || a.range_head != b.range_head
            || a.range_type != b.range_type
            || a.sip != b.sip
            || a.nset != b.nset
            || a.key_col != b.key_col
        {
            return false;
        }
        if a.nset > 0 && a.set != b.set {
            if a.set.is_null() || b.set.is_null() {
                return false;
            }
            let sa = opt_slice(a.set, a.nset as usize);
            let sb = opt_slice(b.set, b.nset as usize);
            if sa != sb {
                return false;
            }
        }
        let npreds = a.npreds.max(0) as usize;
        let ap_p: *const SiftColPred = a.preds.cast();
        let bp_p: *const SiftColPred = b.preds.cast();
        let ap = opt_slice(ap_p, npreds);
        let bp = opt_slice(bp_p, npreds);
        for (pa, pb) in ap.iter().zip(bp) {
            if !same_pred(sch, pa, pb) {
                return false;
            }
        }
        let nkids = a.nkids.max(0) as usize;
        let ak = opt_slice(a.kids, nkids);
        let bk = opt_slice(b.kids, nkids);
        for (ka, kb) in ak.iter().zip(bk) {
            if !same_prune(sch, ka, kb) {
                return false;
            }
        }
        true
    }
}
unsafe fn union_arm(sh: &mut SharedSpec, u: &mut CUnRun, m: &mut ArmMap, sch: *const CSiftColSchema) -> bool {
    unsafe {
        if !groups_fit(sh, &u.ps) {
            return false;
        }
        let nc = u.ps.ncols.max(0) as usize;
        let nm = u.ps.nmasks.max(0) as usize;
        let ng = u.ps.ngroups.max(0) as usize;
        m.col = vec![FromZeros::new_zeroed(); nc];
        m.mask = vec![0usize; nm];
        m.masks = vec![FromZeros::new_zeroed(); nm];
        m.group = vec![0usize; ng];
        m.child = vec![[0usize; SIFT_F2_PULL_MAX_CHILD]; ng];
        m.elem = vec![FromZeros::new_zeroed(); ng];
        let ps_cols = opt_slice(u.ps.col, nc);
        let pcol = opt_slice_mut(u.pcol, nc);
        for (dst, col) in pcol.iter_mut().zip(ps_cols) {
            *dst = union_col(sh, col) as c_int;
        }
        for (dst, msk) in m.mask.iter_mut().zip(opt_slice(u.ps.mask, nm)) {
            *dst = union_mask(sh, msk.leaf);
        }
        for (g, grp) in opt_slice(u.ps.group, ng).iter().enumerate() {
            let (gi, ch) = union_group(sh, grp);
            m.group[g] = gi;
            m.child[g] = ch;
        }
        let upreds_p: *const SiftColPred = u.ps.pred.cast();
        let upreds = opt_slice(upreds_p, u.ps.npred.max(0) as usize);
        sh.preds.retain(|sp| upreds.iter().any(|up| same_pred(sch, sp, up)));
        let uzones = opt_slice(u.ps.zones, u.ps.nzones.max(0) as usize);
        sh.zones.retain(|sz| uzones.iter().any(|uz| same_prune(sch, sz, uz)));
        true
    }
}
/// Whether an arm over Format 1 can read from the scan of the other arms.
fn shares_format1(sh: &SharedSpec, spec: &CSiftAggSpec, u: &CUnRun) -> bool {
    !spec.tid_range && u.nst == 1 && sh.cols.len() + u.ncols as usize <= SIFT_AGG_MAX_COLS
}
/// Adds to the shared scan the columns that an arm brought, which has them at `places`.
fn share_columns(shared: &mut Format1Source, columns: &[SiftAggInColC], places: &[c_int]) {
    for (column, &place) in columns.iter().zip(places) {
        if place as usize == shared.columns().len() {
            shared.push_column(*column);
        }
    }
}
unsafe extern "C" fn arms_try_granule_cb(arg: *mut c_void, offer: *const sift_abi::handles::SiftF2GranOffer) -> bool {
    sift_pg_base::ffi_catch_keep!(false, {
        unsafe {
            let ctx = &mut *arg.cast::<UnnestArmsCtx>();
            if ctx.cb_err.is_some() {
                return false;
            }
            let o = &*offer.cast::<CSiftF2GranOffer>();
            let part_gen = desc_part_gen(o.desc.cast());
            let (g, mut all_done) = (o.g, true);
            let alone_s = opt_slice(ctx.alone, ctx.n);
            let u_s = opt_slice(ctx.u_arr, ctx.n);
            for i in 0..ctx.n {
                if alone_s[i] {
                    continue;
                }
                if ctx.maps[i].is_null() {
                    all_done = false;
                    continue;
                }
                if sorted_u64_contains(&ctx.skip_gens[i], part_gen) {
                    continue;
                }
                let ui = &u_s[i];
                let mut ao = *o;
                let offer_ptr = if (!ctx.shared_preds && ui.ps.npred > 0 && o.rows_pass) || ui.ps.npred != o.npreds {
                    ao.preds = ui.ps.pred.cast();
                    ao.npreds = ui.ps.npred;
                    ao.psets = ptr::null_mut();
                    ao.decided = ptr::null();
                    ao.zones = ptr::null();
                    ao.exceptions = ptr::null();
                    ao.rows_pass = false;
                    &ao as *const CSiftF2GranOffer
                } else {
                    o as *const CSiftF2GranOffer
                };
                let mut hit = false;
                if let Err(e) =
                    crate::call_host_ptr(|err| sift_rs_mc_try_granule(ctx.maps[i].cast(), offer_ptr, &mut hit, err))
                {
                    ctx.cb_err = Some(e);
                    return false;
                }
                if hit {
                    ctx.served[i].insert(part_gen, g);
                } else {
                    all_done = false;
                }
            }
            all_done
        }
    })
}
unsafe fn agg_unnest_run_arms_impl<const FORMAT1: bool>(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    alone: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = (&*cohort.cast::<CSiftAggFuseCohort>()).narms.max(0) as usize;
        let arms_p: *const CSiftAggScanArm = arms.cast();
        let arms_sl = opt_slice(arms_p, n);
        let u_raw = pg_alloc_rs(ptr::null_mut(), ptr::null_mut(), 0, n.max(1) * size_of::<CUnRun>(), 64, true)?;
        let u_arr = u_raw.cast::<CUnRun>();
        let u_s = opt_slice_mut(u_arr, n);
        let alone_s = opt_slice_mut(alone, n);
        let mut m_arr: Vec<ArmMap> = (0..n).map(|_| ArmMap::default()).collect();
        let mut maps: Vec<*mut c_void> = vec![ptr::null_mut(); n];
        let mut sh = SharedSpec {
            ps: FromZeros::new_zeroed(),
            cols: Vec::new(),
            masks: Vec::new(),
            groups: Vec::new(),
            preds: Vec::new(),
            zones: Vec::new(),
        };
        let mut sch: *const CSiftColSchema = ptr::null();
        let mut shared_source: *mut Format1Source = ptr::null_mut();
        if FORMAT1 {
            shared_source = Format1Source::new(if index.is_null() { heap } else { index }, index.is_null(), snap)?;
        } else if !index.is_null() {
            let lv = u_pg_host_leaves(index.cast(), false)?;
            sch = lv.schema;
        }
        let mut first_shared: c_int = -1;
        for i in 0..n {
            let (mut keys, mut nkeys) = (ptr::null_mut(), 0i32);
            if !arms_sl[i].star.is_null() && !index.is_null() {
                u_pg_star_scan_keys(
                    arms_sl[i].star.cast(),
                    index,
                    ptr::null_mut(),
                    0,
                    SIFT_POINT_MAX_VALUES as i32,
                    &mut keys,
                    &mut nkeys,
                )?;
            }
            let ui = &mut u_s[i];
            unnest_open_run_inner(
                ui,
                arms_sl[i].spec,
                arms_sl[i].group.cast(),
                ptr::null_mut(),
                heap,
                index,
                keys,
                nkeys,
                snap,
                arms_sl[i].stats,
                arms_sl[i].star.cast(),
                FORMAT1,
            )?;
            if ui.where_empty {
                alone_s[i] = true;
                continue;
            }
            if !FORMAT1 {
                xtest_open_inner(ui);
                maps[i] = u_pg_map_begin(ui)?;
            }
            if first_shared < 0 && ui.ps.npred > 0 && !ui.ps.pred.is_null() {
                let p: *const SiftColPred = ui.ps.pred.cast();
                sh.preds = opt_slice(p, ui.ps.npred as usize).to_vec();
            }
            if first_shared < 0 && ui.ps.nzones > 0 && !ui.ps.zones.is_null() {
                sh.zones = opt_slice(ui.ps.zones, ui.ps.nzones as usize).to_vec();
            }
            let ok = (!FORMAT1 || shares_format1(&sh, &*ui.spec, ui)) && union_arm(&mut sh, ui, &mut m_arr[i], sch);
            if FORMAT1 && ok {
                share_columns(&mut *shared_source, (*ui.format1).columns(), opt_slice(ui.pcol, ui.ncols as usize));
            } else if FORMAT1 {
                restrict_source(ui, ScanKeys { first: keys, n: nkeys }, false)?;
            }
            alone_s[i] = !ok;
            if ok && first_shared < 0 {
                first_shared = i as c_int;
            }
        }
        let mut skip_gens: Vec<Vec<u64>> = vec![Vec::new(); n];
        let (mut any_map, mut all_skip) = (false, true);
        let mut shared_plan: *const c_void = ptr::null();
        for i in 0..n {
            if alone_s[i] {
                continue;
            }
            if !maps[i].is_null() {
                let (gens_ptr, ngens, plan_ptr) =
                    crate::scope::leaf::call_host_init((ptr::null(), 0i32, ptr::null()), |(gp, ng, pp), err| {
                        sift_rs_mc_cover(maps[i].cast(), snap, gp, ng, pp, err)
                    })?;
                any_map = true;
                if shared_plan.is_null() && !plan_ptr.is_null() {
                    shared_plan = plan_ptr;
                }
                if ngens > 0 && !gens_ptr.is_null() {
                    skip_gens[i] = opt_slice(gens_ptr, ngens as usize).to_vec();
                } else {
                    all_skip = false;
                }
            } else {
                all_skip = false;
            }
        }
        let common_skip: Vec<u64>;
        if all_skip && first_shared >= 0 && !shared_plan.is_null() {
            let fs = first_shared as usize;
            let mut others: Vec<&[u64]> = Vec::new();
            for (i, sg) in skip_gens.iter().enumerate() {
                if !alone_s[i] && i != fs {
                    others.push(sg.as_slice());
                }
            }
            common_skip = intersect_skip_gens(&skip_gens[fs], &others);
            if !common_skip.is_empty() {
                sh.ps.plan = shared_plan;
                sh.ps.skip_gens = common_skip.as_ptr();
                sh.ps.nskip_gens = common_skip.len() as c_int;
            }
        }
        sh.ps.ncols = sh.cols.len() as c_int;
        sh.ps.col = opt_mut_ptr(&mut sh.cols);
        sh.ps.nmasks = sh.masks.len() as c_int;
        sh.ps.mask = opt_mut_ptr(&mut sh.masks);
        sh.ps.ngroups = sh.groups.len() as c_int;
        sh.ps.group = opt_mut_ptr(&mut sh.groups);
        sh.ps.npred = sh.preds.len() as c_int;
        sh.ps.pred = opt_ptr(&sh.preds).cast();
        sh.ps.nzones = sh.zones.len() as c_int;
        sh.ps.zones = opt_ptr(&sh.zones);
        let mut ctx = UnnestArmsCtx {
            n,
            alone,
            u_arr,
            maps: maps.clone(),
            skip_gens,
            served: vec![ArmGranSet::default(); n],
            shared_preds: sh.ps.npred > 0,
            cb_err: None,
        };
        if first_shared >= 0 {
            if any_map {
                sh.ps.gran_sink = Some(arms_try_granule_cb);
                sh.ps.gran_arg = (&raw mut ctx).cast();
            }
            sh.ps.router = sift_agg_scope_router(arms_sl[first_shared as usize].spec.cast()).cast();
            if let Some(source) = shared_source.as_mut() {
                source.bind_groups(&sh.groups, false)?;
            }
            let first = &mut u_s[first_shared as usize];
            first.format1 = shared_source;
            first.begin_source(Some(&sh.ps))?;
            let pull = first.pull;
            if let Some(e) = ctx.cb_err.take() {
                return Err(e);
            }
            for (ui, &is_alone) in u_s.iter_mut().zip(alone_s.iter()) {
                if !is_alone {
                    ui.pull = pull;
                    ui.format1 = shared_source;
                }
            }
            loop {
                let next = u_s[first_shared as usize].next_batch()?;
                if let Some(e) = ctx.cb_err.take() {
                    return Err(e);
                }
                let Some(b) = next else { break };
                let b = b.as_ref();
                let has_part = !b.part.is_null();
                let pgen = b.part.as_ref().map_or(0, |p| p.part_gen);
                let gran = b.granule;
                let b_cols = opt_slice(b.col, sh.cols.len());
                let b_masks = opt_slice(b.masks, sh.masks.len());
                let b_elems_p: *const CSiftF2ElemStream = b.elem.cast();
                let b_elems = opt_slice(b_elems_p, sh.groups.len());
                for i in 0..n {
                    if alone_s[i] {
                        continue;
                    }
                    if any_map
                        && has_part
                        && (sorted_u64_contains(&ctx.skip_gens[i], pgen) || ctx.served[i].contains(pgen, gran))
                    {
                        continue;
                    }
                    let ui = &mut u_s[i];
                    let mi = &mut m_arr[i];
                    let mut out_b = *b;
                    let ui_ncols = ui.ps.ncols.max(0) as usize;
                    for (dst, &pc) in mi.col[..ui_ncols].iter_mut().zip(opt_slice(ui.pcol, ui_ncols)) {
                        *dst = b_cols[pc as usize];
                    }
                    let ui_nmasks = ui.ps.nmasks.max(0) as usize;
                    for k in 0..ui_nmasks {
                        mi.masks[k] = b_masks[mi.mask[k]];
                    }
                    let ui_groups = opt_slice(ui.ps.group, mi.group.len());
                    for (g, ugrp) in ui_groups.iter().enumerate() {
                        let src = &b_elems[mi.group[g]];
                        mi.elem[g] = *src;
                        let nch = ugrp.nchild.max(0) as usize;
                        for c in 0..nch {
                            let sc = mi.child[g][c];
                            mi.elem[g].child_data[c] = src.child_data[sc];
                            mi.elem[g].child_valid[c] = src.child_valid[sc];
                            mi.elem[g].child_type[c] = src.child_type[sc];
                            mi.elem[g].child_dict[c] = src.child_dict[sc];
                        }
                    }
                    out_b.col = opt_ptr(&mi.col);
                    out_b.masks = opt_ptr(&mi.masks);
                    out_b.elem = opt_ptr(&mi.elem).cast();
                    unnest_batch_inner(ui, &out_b)?;
                }
            }
            unnest_pull_end_inner(&mut u_s[first_shared as usize])?;
        }
        for i in 0..n {
            let ui = &mut u_s[i];
            if alone_s[i] && !ui.where_empty {
                unnest_pull_begin_inner(ui, maps[i], snap)?;
                while let Some(b) = ui.next_batch()? {
                    unnest_batch_inner(ui, b.as_ref())?;
                }
                unnest_pull_end_inner(ui)?;
            }
            if !maps[i].is_null() {
                u_pg_map_end(maps[i])?;
            }
            sift_f2_unnest_close(core::ptr::from_mut(ui).cast());
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_unnest_run_arms<const FORMAT1: bool>(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    alone: *mut bool,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            agg_unnest_run_arms_impl::<FORMAT1>(cohort, arms, heap, index, snap, alone)
        });
    }
}
