//! Pure-Rust scope configuration, option validation, attribute tracking, and
//! predicate dispatch (replaces 100% of `src/host_pg/f2_scope_pg_cfg.c`).

use crate::scope::store::Phase;
use crate::scope::store::pg::derived_relations::split_names;
use crate::scope::store::pg::pred::{clause_columns, index_column};
use core::ffi::{CStr, c_char};
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::cfg_plan::{parse_measure_token, select_auto_cfg_cols};
use sift_pg_base::pg::RelFields as _;

use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR, SIFT_COLS_VAR,
    SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8,
};
use sift_abi::pg::USECS_PER_DAY;

use crate::scope::store::cfg::hooks::{
    F2bCfgColMetaC, sift_rs_f2b_cfg_is_measure_leaf, sift_rs_f2b_cfg_is_member_ok, sift_rs_f2b_cfg_is_path_leaf,
    sift_rs_f2b_cfg_is_plain_leaf, sift_rs_f2b_cfg_ring_kind, sift_rs_f2b_cfg_validate_measures, to_cfg_meta,
};
use crate::scope::store::cfg::structs::{
    CColDef, CColRelScope, CF2Store, CScopeCfgFull, CScopeDimDesc, CScopeKeyDecl, CScopeMeasureOption, CScopeOptions,
    base_measures_of, sift_pg_bad_opt_err, sift_pg_col_value_lanes, sift_pg_f2_delta_attnum, sift_pg_list_append_int,
    sift_pg_list_append_ptr, sift_pg_list_has_int, sift_pg_list_has_str, sift_pg_list_len, sift_pg_rel_is_index,
    sift_pg_scope_spec_at, sift_pg_scope_time_leaf, sift_pg_store_is_table, sift_pg_unsupported_member_err,
};
use crate::scope::store::dims::rt::sift_f2s_dim_reads;
use crate::scope::store::list::meas_rt::{sift_f2s_list_reads, sift_f2s_list_value_leaf};
use crate::scope::store::mm_rt::{sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_reads};
use crate::scope::store::over::core::SIFT_SCOPE_MEAS_CAP;
use crate::scope::store::pg_leaf::sift_pg_bms_add_member;

use crate::f2::scope::common::SIFT_SCOPE_DIMS_CAP;

use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;

use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::f2::consts::SIFT_SCOPE_TOPK_RINGS_CAP;
use crate::f2::scope::common::{SIFT_RING_KIND_ORDINAL, SIFT_SDIM_INT};

#[inline]
pub(crate) fn col_meta(d: &CColDef, is_key_order: bool, kept: bool) -> F2bCfgColMetaC {
    let has_path = !d.path.is_null() && unsafe { *d.path != 0 };
    F2bCfgColMetaC {
        parent: i32::from(d.parent),
        flags: u32::from(d.flags),
        lanes: u16::from(d.lanes),
        lane: u16::from(d.lane),
        kind: d.kind,
        store: d.store,
        col_type: d.r#type,
        has_path,
        kept,
        is_key_order,
        pad: [0; 2],
    }
}

fn explicit_opt(value: Option<&CStr>) -> Option<&CStr> {
    value.filter(|value| !value.to_bytes().eq_ignore_ascii_case(b"auto"))
}
pub(crate) fn sift_f2b_hook_cfg_plain_leaf(d: &CColDef) -> bool {
    let m = col_meta(d, false, true);
    sift_rs_f2b_cfg_is_plain_leaf(&m)
}

pub(crate) fn sift_f2b_hook_cfg_ring_kind(d: &CColDef) -> i32 {
    let m = col_meta(d, false, true);
    sift_rs_f2b_cfg_ring_kind(&m)
}

pub(crate) fn sift_f2b_hook_cfg_measure_leaf(d: &CColDef) -> bool {
    let m = col_meta(d, false, true);
    sift_rs_f2b_cfg_is_measure_leaf(&m)
}

pub(crate) fn sift_f2b_hook_cfg_key_order_leaf(st: &CF2Store, lf: i32) -> bool {
    st.key_cols.iter().take(st.nkey.max(0) as usize).any(|col| i32::from(*col) == lf)
}

pub(crate) fn sift_f2b_hook_cfg_nscopes(st: &CF2Store) -> i32 {
    unsafe {
        if sift_pg_store_is_table(ptr::from_ref(st).cast()) {
            st.nscopes
        } else {
            (*st.host_data.cast::<CColRelScope>()).nscope
        }
    }
}

fn member_leaf_of(st: &CF2Store, ord: i32) -> i32 {
    unsafe {
        if sift_pg_store_is_table(ptr::from_ref(st).cast()) {
            (*st.scopes.add(ord as usize)).member_leaf
        } else {
            let sl = (*st.host_data.cast::<CColRelScope>()).scope_leaf[ord as usize];
            let attno = (*(*st.schema).cols.add(sl as usize)).attno;
            *st.att_first.add(attno as usize)
        }
    }
}

fn member_ok(st: &CF2Store, m: &CColDef) -> bool {
    let cm = col_meta(m, false, true);
    unsafe { sift_rs_f2b_cfg_is_member_ok(sift_pg_store_is_table(ptr::from_ref(st).cast()), &cm) }
}

pub(crate) fn sift_f2b_hook_cfg_supported(st: &CF2Store, ord: i32) -> bool {
    let ml = member_leaf_of(st, ord);
    let col = unsafe { &*(*st.schema).cols.add(ml as usize) };
    member_ok(st, col)
}

pub(crate) fn sift_f2b_hook_cfg_kept(st: &CF2Store, sp: Option<&CScopeKeyDecl>, lf: i32) -> bool {
    unsafe {
        if !{ sift_pg_store_is_table(ptr::from_ref(st).cast()) } {
            return true;
        }
        let Some(sp) = sp else {
            return true;
        };
        if sp.cols.is_null() {
            return true;
        }
        let name = { (*(*st.schema).cols.add(lf as usize)).name };
        {
            let name = core::ffi::CStr::from_ptr(name);
            sift_pg_list_has_str(sp.cols.cast::<sift_abi::PgList>().as_ref(), name)
        }
    }
}

pub(crate) fn sift_f2b_hook_cfg_fact_leaf(base: Option<&HostRel>, st: &CF2Store, att: i16) -> i32 {
    unsafe {
        if att <= 0 {
            return -1;
        }
        let Some(base_rel) = base else {
            return if i32::from(att) <= st.natts { *st.att_first.add(att as usize) } else { -1 };
        };
        if !{ sift_pg_rel_is_index(base_rel.as_ptr()) } {
            if i32::from(att) <= st.natts {
                return *st.att_first.add(att as usize);
            }
            return -1;
        }
        let column = index_column(base_rel, st.natts, att);
        column.map_or(-1, |at| *st.att_first.add(at + 1))
    }
}

pub(crate) fn sift_f2b_hook_cfg_measure_option(c: &CScopeCfgFull, lf: i32) -> Option<&CScopeMeasureOption> {
    unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<CScopeMeasureOption>(c.measure_options.cast())
            .map(|o| &*o)
            .find(|o| o.leaf == lf)
    }
}
pub(crate) fn sift_f2b_hook_cfg_map_selected(st: &CF2Store, c: &CScopeCfgFull, lf: i32) -> bool {
    if c.explicit_measures {
        sift_f2b_hook_cfg_measure_option(c, lf).is_some()
    } else {
        sift_f2b_hook_cfg_kept(st, unsafe { c.spec.as_ref() }, lf)
    }
}

pub(crate) fn sift_f2b_hook_cfg_measure_cuts(c: &CScopeCfgFull, lf: i32) -> Option<[f64; 2]> {
    if let Some(o) = sift_f2b_hook_cfg_measure_option(c, lf) {
        return o.has_bins.then_some(o.cut);
    }
    let b = unsafe { c.buckets.as_ref() }?;
    let i = b.bleaf[..(b.nbuckets.max(0) as usize).min(16)].iter().position(|&leaf| leaf == lf)?;
    Some(b.bcut[i])
}
fn find_leaf(st: &CF2Store, nm: &CStr) -> i32 {
    unsafe {
        let cols = { (*st.schema).cols };
        for (i, d) in { sift_pg_base::guard::opt_slice(cols, st.ncols.max(0) as usize) }.iter().enumerate() {
            if d.parent < 0
                && d.lane == 0
                && (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)) == 0
                && ((!d.name.is_null() && { CStr::from_ptr(d.name) == nm })
                    || (!d.path.is_null() && { *d.path != 0 && CStr::from_ptr(d.path) == nm }))
            {
                return i as i32;
            }
        }
        -1
    }
}

fn add_cfg_meas(st: &CF2Store, sc: &mut CScopeCfgFull, lf: i32, cut: Option<[f64; 2]>) {
    let m = usize::from(sc.shape.nmeas);
    if m >= SIFT_SCOPE_MEAS_CAP {
        return;
    }
    let d = unsafe { &*(*st.schema).cols.add(lf as usize) };
    sc.shape.nmeas += 1;
    let cm = col_meta(d, false, true);
    if sift_rs_f2b_cfg_is_path_leaf(&cm) {
        sc.path_meas.set(m as u32);
    }
    if d.r#type == SIFT_COLT_FLOAT4 || d.r#type == SIFT_COLT_FLOAT8 {
        sc.shape.float_meas.w[m >> 6] |= 1u64 << (m & 63);
    }
    sc.meas_leaf[m] = lf;
    if let Some(cut) = cut {
        sc.shape.bin_meas.w[m >> 6] |= 1u64 << (m & 63);
        sc.bin_cut[m] = cut;
    }
}

fn cfg_init(
    rel: Option<&HostRel>,
    st: &CF2Store,
    ord: i32,
    sp: Option<&CScopeKeyDecl>,
    ml: i32,
    tl: i32,
    sc: &mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let m = { &*(*st.schema).cols.add(ml as usize) };
        if !member_ok(st, m) {
            let kn = sp.and_then(|s| (!s.key_name.is_null()).then_some(s.key_name)).unwrap_or(c"".as_ptr());
            return {
                sift_pg_unsupported_member_err(
                    kn,
                    sift_pg_store_is_table(ptr::from_ref(st).cast()),
                    rel.map_or(ptr::null_mut(), |r| r.as_ptr()),
                )
            };
        }
        *sc = sift_pg_base::zero::FromZeros::new_zeroed();
        sc.ord = ord;
        sc.summary =
            rel.ok_or_else(|| sift_host::SiftError::invariant("scope configuration has no relation"))?.locator();
        sc.spec = sp.map_or(ptr::null(), ptr::from_ref);
        sc.member_leaf = i32::from(m.id);
        sc.time_leaf = tl;
        sc.time_unit = if tl >= 0 && { (*(*st.schema).cols.add(tl as usize)).r#type == SIFT_COLT_DATE } {
            USECS_PER_DAY
        } else {
            1
        };
        sc.dset_filter_meas = -1;
        sc.shape.minmax = true;
        #[cfg(feature = "testing")]
        {
            sc.shape.ndsets = if crate::scope::store::cfg::maps::sift_test_scope_no_dsets
                .load(core::sync::atomic::Ordering::Relaxed)
            {
                0
            } else {
                1
            };
        }
        #[cfg(not(feature = "testing"))]
        {
            sc.shape.ndsets = 1;
        }
        Ok(())
    }
}

fn cfg_auto(st: &CF2Store, sc: &mut CScopeCfgFull, ad: bool, am: bool) {
    unsafe {
        let ncols = st.ncols.max(0) as usize;
        let mut cols = Vec::with_capacity(ncols.max(1));
        let spec = { sc.spec.as_ref() };
        for i in 0..ncols {
            let d = { &*(*st.schema).cols.add(i) };
            let is_ko = sift_f2b_hook_cfg_key_order_leaf(st, i as i32);
            let kept = sift_f2b_hook_cfg_kept(st, spec, i as i32);
            cols.push(to_cfg_meta(&col_meta(d, is_ko, kept)));
        }
        let chosen = select_auto_cfg_cols(
            &cols,
            sc.member_leaf,
            sc.time_leaf,
            ad,
            am,
            usize::from(sc.shape.nmeas),
            usize::from(sc.shape.ndims),
            SIFT_SCOPE_MEAS_CAP,
            SIFT_SCOPE_DIMS_CAP,
        );
        for lf in chosen.meas_leaves {
            let cut = sift_f2b_hook_cfg_measure_cuts(sc, lf);
            add_cfg_meas(st, sc, lf, cut);
        }
        for lf in chosen.bool_dim_leaves {
            let d = usize::from(sc.shape.ndims);
            sc.dim_desc[d] = CScopeDimDesc { leaf: lf as i16, kind: SIFT_SDIM_INT, ..CScopeDimDesc::default() };
            sc.dim_leaf[d] = lf;
            sc.shape.ndims += 1;
        }
    }
}

fn parse_leaf_names(opt: &CStr, val: Option<&CStr>, lim: i32) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    unsafe {
        let Some(value) = explicit_opt(val) else {
            return Ok(ptr::null_mut());
        };
        let (parsed, names) = split_names(value)?;
        if !parsed || { sift_pg_list_len(names.cast()) } > lim {
            {
                sift_pg_bad_opt_err(opt.as_ptr(), value.as_ptr())?
            };
        }
        Ok(names.cast())
    }
}

fn parse_leaf_list(
    st: &CF2Store,
    opt: &CStr,
    val: Option<&CStr>,
    lim: i32,
    mok: bool,
) -> Result<Option<*mut sift_abi::PgList>, sift_host::SiftError> {
    unsafe {
        let nms = parse_leaf_names(opt, val, lim)?;
        let mut out: *mut sift_abi::PgList = ptr::null_mut();
        for nm in { sift_pg_base::pg::ast::list_iter_ptr::<c_char>(nms.cast()) } {
            let l = if nm.is_null() { -1 } else { find_leaf(st, { CStr::from_ptr(nm) }) };
            if l < 0 && mok {
                return Ok(None);
            }
            if l < 0 || { sift_pg_list_has_int(out.cast(), l) } {
                {
                    sift_pg_bad_opt_err(opt.as_ptr(), nm)?
                };
            }
            {
                sift_pg_list_append_int(&mut out, l)?
            };
        }
        Ok(Some(out))
    }
}

pub(crate) fn sift_f2b_hook_cfg_build(
    rel: &HostRel,
    st: &CF2Store,
    ord: i32,
    sc: &mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sp = { sift_pg_scope_spec_at(rel, ord).as_ref() };
        let ml = member_leaf_of(st, ord);
        let tl = if sift_pg_store_is_table(ptr::from_ref(st).cast()) {
            (*st.scopes.add(ord as usize)).time_leaf
        } else {
            sift_pg_scope_time_leaf((*st.schema).cols, st.ncols)
        };
        cfg_init(Some(rel), st, ord, sp, ml, tl, sc)?;
        sc.buckets = st.spec.preagg_decl.cast();
        cfg_auto(st, sc, true, true);
        Ok(())
    }
}

pub(crate) fn sift_f2b_hook_cfg_validate_opt(kind: i32, val: Option<&CStr>) -> Result<(), sift_host::SiftError> {
    if kind == 0 {
        parse_leaf_names(c"dims", val, SIFT_SCOPE_DIMS_CAP as i32)?;
    } else if kind == 1 {
        parse_leaf_names(c"ring_cols", val, SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1)?;
    } else if !sift_rs_f2b_cfg_validate_measures(val, SIFT_SCOPE_MEAS_CAP as u32) {
        unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), val.map_or(ptr::null(), CStr::as_ptr))? };
    }
    Ok(())
}

pub(crate) fn sift_f2b_hook_cfg_options_run(
    base: Option<&HostRel>,
    st: &CF2Store,
    ord: i32,
    opt: &CScopeOptions,
    sc: &mut CScopeCfgFull,
    mok: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mem = sift_f2b_hook_cfg_fact_leaf(base, st, opt.member);
        let tm = sift_f2b_hook_cfg_fact_leaf(base, st, opt.time);
        if mok && (mem < 0 || (opt.time != 0 && tm < 0)) {
            return Ok(false);
        }
        let bad_num = |what: &CStr, n: i32| {
            let s = sift_pg_base::cstr::cstring_lossy(n.to_string());
            sift_pg_bad_opt_err(what.as_ptr(), s.as_ptr())
        };
        if mem < 0 || !member_ok(st, &*(*st.schema).cols.add(mem as usize)) {
            bad_num(c"member column", i32::from(opt.member))?;
        }
        if opt.time != 0 {
            let rk = if tm >= 0 { sift_f2b_hook_cfg_ring_kind(&*((*st.schema).cols.add(tm as usize))) } else { 0 };
            if tm < 0 || rk == 0 || rk == SIFT_RING_KIND_ORDINAL as i32 {
                bad_num(c"time column", i32::from(opt.time))?;
            }
        }
        if opt.topk < 0 || opt.topk > SIFT_SCOPE_TOPK_CAP as i32 {
            bad_num(c"topk", opt.topk)?;
        }
        cfg_init(base, st, ord, opt.spec.cast::<CScopeKeyDecl>().as_ref(), mem, tm, sc)?;
        sc.topk = if opt.topk > 0 { opt.topk } else { SIFT_SCOPE_TOPK_CAP as i32 };
        sc.predicate = opt.predicate.cast();
        sc.store_l0 = true;
        let dims = (!opt.dims.is_null()).then(|| CStr::from_ptr(opt.dims));
        let rings = (!opt.ring_cols.is_null()).then(|| CStr::from_ptr(opt.ring_cols));
        sc.explicit_dims = explicit_opt(dims).is_some();
        sc.explicit_measures = explicit_opt((!opt.measures.is_null()).then(|| CStr::from_ptr(opt.measures))).is_some();
        sc.explicit_rings = explicit_opt(rings).is_some();
        cfg_auto(st, sc, !sc.explicit_dims, !sc.explicit_measures);
        if sc.explicit_dims {
            let Some(list) = parse_leaf_list(st, c"dims", dims, SIFT_SCOPE_DIMS_CAP as i32, mok)? else {
                return Ok(false);
            };
            sc.dims = list;
        }
        if sc.explicit_measures {
            let text = if opt.measures.is_null() { &[][..] } else { CStr::from_ptr(opt.measures).to_bytes() };
            let mut at = 0usize;
            let mut seen: Vec<i32> = Vec::new();
            loop {
                if at >= text.len() {
                    break;
                }
                let Some(token) = parse_measure_token(text, at) else {
                    sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures)?;
                    return Ok(false);
                };
                let (hb, cut) = (token.has_bins, token.cut);
                let nm_cs =
                    sift_pg_base::cstr::cstring_lossy(&text[token.name_start..token.name_start + token.name_len]);
                at = token.next_pos;
                let mut lf = -1i32;
                let mut el = false;
                for v in 0..(st.ncols.max(0) as usize) {
                    let d = &*(*st.schema).cols.add(v);
                    if d.parent >= 0
                        && d.lane == 0
                        && d.kind == SIFT_COLK_SCALAR
                        && !d.path.is_null()
                        && CStr::from_ptr(d.path) == nm_cs.as_c_str()
                    {
                        lf = v as i32;
                        el = true;
                        break;
                    }
                }
                if !el {
                    lf = find_leaf(st, nm_cs.as_c_str());
                }
                if lf < 0 && mok {
                    return Ok(false);
                }
                let invalid = lf < 0
                    || seen.contains(&lf)
                    || seen.len() == SIFT_SCOPE_MEAS_CAP
                    || if el {
                        sift_f2b_hook_mm_key_leaf(st, lf) < 0
                            && !sift_f2s_list_value_leaf(&*ptr::from_ref(st).cast(), lf)
                    } else {
                        !sift_f2b_hook_cfg_measure_leaf(&*((*st.schema).cols.add(lf as usize)))
                    };
                if invalid {
                    sift_pg_bad_opt_err(c"measures".as_ptr(), nm_cs.as_ptr())?;
                }
                seen.push(lf);
                if hb
                    && !crate::f2::preagg::decl::sift_preagg_bucket_check(
                        ((*st.schema).cols.add(lf as usize)).cast(),
                        nm_cs.as_ptr(),
                        cut.as_ptr(),
                    )
                    .is_null()
                {
                    sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures)?;
                }
                if el {
                    let mo = crate::f2::scope::store::common::host_palloc(size_of::<CScopeMeasureOption>(), false)?
                        .cast::<CScopeMeasureOption>();
                    *mo = CScopeMeasureOption { leaf: lf, has_bins: hb, _pad: [0; 3], cut };
                    sift_pg_list_append_ptr(&mut sc.measure_options, mo.cast())?;
                } else {
                    add_cfg_meas(st, sc, lf, hb.then_some(cut));
                }
            }
        }
        if sc.explicit_rings {
            let Some(rgs) = parse_leaf_list(st, c"ring_cols", rings, SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1, mok)? else {
                return Ok(false);
            };
            let rgs_it = sift_pg_base::pg::ast::list_iter_int(rgs.cast());
            let nr = rgs_it.len() as i32;
            if nr > 0 && tm < 0 {
                sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols)?;
            }
            sc.nrings = i32::from(tm >= 0) + nr;
            for (q, lf) in rgs_it.enumerate() {
                let col = (*st.schema).cols.add(lf as usize);
                if lf == tm || sift_f2b_hook_cfg_ring_kind(&*col) == 0 {
                    sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols)?;
                }
                sc.ring_leaf[q] = lf;
                sc.ring_unit[q] = if (*col).r#type == SIFT_COLT_DATE { USECS_PER_DAY } else { 1 };
            }
        }
        Ok(true)
    }
}

pub(crate) fn sift_f2b_hook_cfg_attrs_run(
    base: Option<&HostRel>,
    st: &CF2Store,
    c: &CScopeCfgFull,
    is_route: bool,
    wt: bool,
) -> Result<*mut sift_abi::PgBitmapset, sift_host::SiftError> {
    unsafe {
        let mut bms: *mut sift_abi::PgBitmapset = ptr::null_mut();
        if !is_route {
            Phase::ScopeAttrs.visit();
        }
        let add_leaf_att = |bms_ref: &mut *mut sift_abi::PgBitmapset, leaf: i32| -> Result<(), sift_host::SiftError> {
            let m = i32::from({ sift_pg_f2_delta_attnum(ptr::from_ref(st).cast(), leaf) }) - FIRST_LOW_INVALID_HEAP_ATT;
            sift_pg_bms_add_member(bms_ref, m)
        };
        if !c.predicate.is_null() {
            for att in { clause_columns(c.predicate.cast::<sift_abi::PgList>().as_ref()) }? {
                let l = sift_f2b_hook_cfg_predicate_col(base, st, att)?;
                for k in 0..(sift_pg_col_value_lanes((*st.schema).cols.add(l as usize))) {
                    add_leaf_att(&mut bms, l + k)?;
                }
            }
        }
        if is_route {
            if c.member_leaf >= 0 {
                add_leaf_att(&mut bms, c.member_leaf)?;
            }
            if wt && c.time_leaf >= 0 {
                add_leaf_att(&mut bms, c.time_leaf)?;
            }
        } else {
            let bm = base_measures_of(c);
            for l in 0..st.ncols {
                let mut rd = l == c.member_leaf
                    || l == c.time_leaf
                    || if c.explicit_dims {
                        sift_pg_list_has_int(c.dims.cast(), l)
                    } else {
                        sift_f2s_dim_reads(st, c, l)
                    }
                    || { sift_f2b_hook_mm_reads(st, c, l) }
                    || { sift_f2s_list_reads(st, c, l) };
                if !rd {
                    for m in 0..bm.max(0) as usize {
                        if c.meas_leaf[m] == l {
                            rd = true;
                            break;
                        }
                    }
                }
                if !rd {
                    for r in 1..c.nrings.max(1) as usize {
                        if c.ring_leaf[r - 1] == l {
                            rd = true;
                            break;
                        }
                    }
                }
                let extra_ring = !c.explicit_rings
                    && c.time_leaf >= 0
                    && sift_f2b_hook_cfg_ring_kind({ &*((*st.schema).cols.add(l as usize)) }) != 0;
                if rd || extra_ring {
                    add_leaf_att(&mut bms, l)?;
                }
            }
        }
        Ok(bms)
    }
}

pub(crate) fn sift_f2b_hook_cfg_predicate_col(
    rel: Option<&HostRel>,
    st: &CF2Store,
    att: i16,
) -> Result<i32, sift_host::SiftError> {
    unsafe {
        let l = sift_f2b_hook_cfg_fact_leaf(rel, st, att);
        let bad = if l < 0 {
            true
        } else {
            let d = { &*(*st.schema).cols.add(l as usize) };
            d.attno == 0
                || (!d.path.is_null() && { *d.path != 0 })
                || (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE)) != 0
                || d.kind != SIFT_COLK_SCALAR
                || d.store == SIFT_COLS_VAR
        };
        if bad {
            let s = sift_pg_base::cstr::cstring_lossy(att.to_string());
            {
                sift_pg_bad_opt_err(c"WHERE column".as_ptr(), s.as_ptr())?
            };
        }
        Ok(l)
    }
}
