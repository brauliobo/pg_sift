//! Pure-Rust scope configuration, option validation, attribute tracking, and
//! predicate dispatch (replaces 100% of `src/host_pg/f2_scope_pg_cfg.c`).

use crate::scope::store::Phase;
use crate::scope::store::pg::derived_relations::split_names;
use crate::scope::store::pg::pred::{clause_columns, index_column};
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::cfg_plan::{parse_measure_token, select_auto_cfg_cols};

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
use crate::scope::store::types::sift_pg_rel_locator_copy;

use crate::f2::scope::common::SIFT_SCOPE_DIMS_CAP;

use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;

use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::f2::consts::SIFT_SCOPE_TOPK_RINGS_CAP;
use crate::f2::scope::common::{SIFT_RING_KIND_ORDINAL, SIFT_SDIM_INT};

#[inline]
pub(crate) unsafe fn col_meta(d: &CColDef, is_key_order: bool, kept: bool) -> F2bCfgColMetaC {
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
pub(crate) unsafe fn sift_f2b_hook_cfg_plain_leaf(d: &CColDef) -> bool {
    let m = unsafe { col_meta(d, false, true) };
    sift_rs_f2b_cfg_is_plain_leaf(&m)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_ring_kind(d: &CColDef) -> i32 {
    let m = unsafe { col_meta(d, false, true) };
    sift_rs_f2b_cfg_ring_kind(&m)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_leaf(d: &CColDef) -> bool {
    let m = unsafe { col_meta(d, false, true) };
    sift_rs_f2b_cfg_is_measure_leaf(&m)
}

pub(crate) fn sift_f2b_hook_cfg_key_order_leaf(st: &CF2Store, lf: i32) -> bool {
    st.key_cols.iter().take(st.nkey.max(0) as usize).any(|col| i32::from(*col) == lf)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_nscopes(st: &CF2Store) -> i32 {
    if unsafe { sift_pg_store_is_table(ptr::from_ref(st).cast()) } {
        st.nscopes
    } else {
        unsafe { (*st.host_data.cast::<CColRelScope>()).nscope }
    }
}

unsafe fn member_leaf_of(st: &CF2Store, ord: i32) -> i32 {
    if unsafe { sift_pg_store_is_table(ptr::from_ref(st).cast()) } {
        unsafe { (*st.scopes.add(ord as usize)).member_leaf }
    } else {
        let sl = unsafe { (*st.host_data.cast::<CColRelScope>()).scope_leaf[ord as usize] };
        let attno = unsafe { (*(*st.schema).cols.add(sl as usize)).attno };
        unsafe { *st.att_first.add(attno as usize) }
    }
}

unsafe fn member_ok(st: &CF2Store, m: &CColDef) -> bool {
    let cm = unsafe { col_meta(m, false, true) };
    unsafe { sift_rs_f2b_cfg_is_member_ok(sift_pg_store_is_table(ptr::from_ref(st).cast()), &cm) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_supported(st: &CF2Store, ord: i32) -> bool {
    let ml = unsafe { member_leaf_of(st, ord) };
    let col = unsafe { &*(*st.schema).cols.add(ml as usize) };
    unsafe { member_ok(st, col) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_kept(st: &CF2Store, sp_ptr: *const CScopeKeyDecl, lf: i32) -> bool {
    if !unsafe { sift_pg_store_is_table(ptr::from_ref(st).cast()) } || sp_ptr.is_null() {
        return true;
    }
    let sp = unsafe { &*sp_ptr };
    if sp.cols.is_null() {
        return true;
    }
    let name = unsafe { (*(*st.schema).cols.add(lf as usize)).name };
    unsafe { sift_pg_list_has_str(sp.cols.cast(), name) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_fact_leaf(base: *mut c_void, st: &CF2Store, att: i16) -> i32 {
    if att <= 0 {
        return -1;
    }
    if !unsafe { sift_pg_rel_is_index(base.cast()) } {
        if i32::from(att) <= st.natts {
            return unsafe { *st.att_first.add(att as usize) };
        }
        return -1;
    }
    let column = index_column(unsafe { &*base.cast() }, st.natts, att);
    column.map_or(-1, |at| unsafe { *st.att_first.add(at + 1) })
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_option(c: &CScopeCfgFull, lf: i32) -> Option<&CScopeMeasureOption> {
    unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<CScopeMeasureOption>(c.measure_options.cast())
            .map(|o| &*o)
            .find(|o| o.leaf == lf)
    }
}
pub(crate) unsafe fn sift_f2b_hook_cfg_map_selected(st: &CF2Store, c: &CScopeCfgFull, lf: i32) -> bool {
    if c.explicit_measures {
        unsafe { sift_f2b_hook_cfg_measure_option(c, lf) }.is_some()
    } else {
        unsafe { sift_f2b_hook_cfg_kept(st, c.spec, lf) }
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_cuts(c: &CScopeCfgFull, lf: i32) -> Option<[f64; 2]> {
    if let Some(o) = unsafe { sift_f2b_hook_cfg_measure_option(c, lf) } {
        return o.has_bins.then_some(o.cut);
    }
    let b = unsafe { c.buckets.as_ref() }?;
    let i = b.bleaf[..(b.nbuckets.max(0) as usize).min(16)].iter().position(|&leaf| leaf == lf)?;
    Some(b.bcut[i])
}
unsafe fn find_leaf(st: &CF2Store, nm: &CStr) -> i32 {
    let cols = unsafe { (*st.schema).cols };
    for (i, d) in unsafe { sift_pg_base::guard::opt_slice(cols, st.ncols.max(0) as usize) }.iter().enumerate() {
        if d.parent < 0
            && d.lane == 0
            && (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)) == 0
            && (!d.name.is_null() && unsafe { CStr::from_ptr(d.name) == nm }
                || (!d.path.is_null() && unsafe { *d.path != 0 && CStr::from_ptr(d.path) == nm }))
        {
            return i as i32;
        }
    }
    -1
}

unsafe fn add_cfg_meas(st: &CF2Store, sc: &mut CScopeCfgFull, lf: i32, cut: Option<[f64; 2]>) {
    let m = usize::from(sc.shape.nmeas);
    if m >= SIFT_SCOPE_MEAS_CAP {
        return;
    }
    let d = unsafe { &*(*st.schema).cols.add(lf as usize) };
    sc.shape.nmeas += 1;
    let cm = unsafe { col_meta(d, false, true) };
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

unsafe fn cfg_init(
    rel: Option<&HostRel>,
    st: &CF2Store,
    ord: i32,
    sp: *const CScopeKeyDecl,
    ml: i32,
    tl: i32,
    sc: &mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    let m = unsafe { &*(*st.schema).cols.add(ml as usize) };
    if !unsafe { member_ok(st, m) } {
        let kn =
            if sp.is_null() || unsafe { (*sp).key_name.is_null() } { c"".as_ptr() } else { unsafe { (*sp).key_name } };
        return unsafe {
            sift_pg_unsupported_member_err(
                kn,
                sift_pg_store_is_table(ptr::from_ref(st).cast()),
                rel.map_or(ptr::null_mut(), |r| r.as_ptr()),
            )
        };
    }
    unsafe { *(sc as *mut CScopeCfgFull) = sift_pg_base::zero::FromZeros::new_zeroed() };
    sc.ord = ord;
    unsafe { sift_pg_rel_locator_copy(rel.map_or(ptr::null_mut(), |r| r.as_ptr()), &mut sc.summary) };
    sc.spec = sp;
    sc.member_leaf = i32::from(m.id);
    sc.time_leaf = tl;
    sc.time_unit = if tl >= 0 && unsafe { (*(*st.schema).cols.add(tl as usize)).r#type == SIFT_COLT_DATE } {
        USECS_PER_DAY
    } else {
        1
    };
    sc.dset_filter_meas = -1;
    sc.shape.minmax = true;
    #[cfg(feature = "testing")]
    {
        sc.shape.ndsets =
            if crate::scope::store::cfg::maps::sift_test_scope_no_dsets.load(core::sync::atomic::Ordering::Relaxed) {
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

unsafe fn cfg_auto(st: &CF2Store, sc: &mut CScopeCfgFull, ad: bool, am: bool) {
    let ncols = st.ncols.max(0) as usize;
    let mut cols = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let d = unsafe { &*(*st.schema).cols.add(i) };
        let is_ko = sift_f2b_hook_cfg_key_order_leaf(st, i as i32);
        let kept = unsafe { sift_f2b_hook_cfg_kept(st, sc.spec, i as i32) };
        cols.push(to_cfg_meta(&unsafe { col_meta(d, is_ko, kept) }));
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
        let cut = unsafe { sift_f2b_hook_cfg_measure_cuts(sc, lf) };
        unsafe { add_cfg_meas(st, sc, lf, cut) };
    }
    for lf in chosen.bool_dim_leaves {
        let d = usize::from(sc.shape.ndims);
        sc.dim_desc[d] = CScopeDimDesc { leaf: lf as i16, kind: SIFT_SDIM_INT, ..CScopeDimDesc::default() };
        sc.dim_leaf[d] = lf;
        sc.shape.ndims += 1;
    }
}

unsafe fn parse_leaf_names(opt: &CStr, val: Option<&CStr>, lim: i32) -> Result<*mut c_void, sift_host::SiftError> {
    let Some(value) = explicit_opt(val) else {
        return Ok(ptr::null_mut());
    };
    let (parsed, names) = split_names(value)?;
    if !parsed || unsafe { sift_pg_list_len(names.cast()) } > lim {
        unsafe { sift_pg_bad_opt_err(opt.as_ptr(), value.as_ptr())? };
    }
    Ok(names.cast())
}

unsafe fn parse_leaf_list(
    st: &CF2Store,
    opt: &CStr,
    val: Option<&CStr>,
    lim: i32,
    mok: bool,
    out: &mut *mut sift_abi::PgList,
) -> Result<bool, sift_host::SiftError> {
    let nms = unsafe { parse_leaf_names(opt, val, lim)? };
    *out = ptr::null_mut();
    for nm in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_char>(nms.cast()) } {
        let l = if nm.is_null() { -1 } else { unsafe { find_leaf(st, CStr::from_ptr(nm)) } };
        if l < 0 && mok {
            return Ok(false);
        }
        if l < 0 || unsafe { sift_pg_list_has_int((*out).cast(), l) } {
            unsafe { sift_pg_bad_opt_err(opt.as_ptr(), nm)? };
        }
        unsafe { sift_pg_list_append_int(out, l)? };
    }
    Ok(true)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_build(
    rel: &HostRel,
    st: &CF2Store,
    ord: i32,
    sc: &mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    let sp = unsafe { sift_pg_scope_spec_at(rel, ord) };
    let ml = unsafe { member_leaf_of(st, ord) };
    let tl = if unsafe { sift_pg_store_is_table(ptr::from_ref(st).cast()) } {
        unsafe { (*st.scopes.add(ord as usize)).time_leaf }
    } else {
        unsafe { sift_pg_scope_time_leaf((*st.schema).cols, st.ncols) }
    };
    unsafe { cfg_init(Some(rel), st, ord, sp, ml, tl, sc) }?;
    sc.buckets = st.spec.preagg_decl.cast();
    unsafe { cfg_auto(st, sc, true, true) };
    Ok(())
}

pub(crate) unsafe fn sift_f2b_hook_cfg_validate_opt(kind: i32, val: Option<&CStr>) -> Result<(), sift_host::SiftError> {
    if kind == 0 {
        unsafe { parse_leaf_names(c"dims", val, SIFT_SCOPE_DIMS_CAP as i32) }?;
    } else if kind == 1 {
        unsafe { parse_leaf_names(c"ring_cols", val, SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1) }?;
    } else if !sift_rs_f2b_cfg_validate_measures(val, SIFT_SCOPE_MEAS_CAP as u32) {
        unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), val.map_or(ptr::null(), CStr::as_ptr)) }?;
    }
    Ok(())
}

pub(crate) unsafe fn sift_f2b_hook_cfg_options_run(
    base: *mut c_void,
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    ord: i32,
    opt_ptr: *const CScopeOptions,
    sc_ptr: &mut CScopeCfgFull,
    mok: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (st, opt, sc) = (&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), &*opt_ptr, &mut *sc_ptr);
        let mem = sift_f2b_hook_cfg_fact_leaf(base, st, opt.member);
        let tm = sift_f2b_hook_cfg_fact_leaf(base, st, opt.time);
        *ok_out = true;
        if mok && (mem < 0 || (opt.time != 0 && tm < 0)) {
            *ok_out = false;
            return Ok(());
        }
        let bad_num = |what: &CStr, n: i32| {
            let s = sift_pg_base::cstr::cstring_lossy(n.to_string());
            sift_pg_bad_opt_err(what.as_ptr(), s.as_ptr())
        };
        if mem < 0 || !member_ok(st, &*(*st.schema).cols.add(mem as usize)) {
            return bad_num(c"member column", i32::from(opt.member));
        }
        if opt.time != 0 {
            let rk = if tm >= 0 { sift_f2b_hook_cfg_ring_kind(&*((*st.schema).cols.add(tm as usize))) } else { 0 };
            if tm < 0 || rk == 0 || rk == SIFT_RING_KIND_ORDINAL as i32 {
                return bad_num(c"time column", i32::from(opt.time));
            }
        }
        if opt.topk < 0 || opt.topk > SIFT_SCOPE_TOPK_CAP as i32 {
            return bad_num(c"topk", opt.topk);
        }
        cfg_init(base.cast::<sift_abi::HostRel>().as_ref(), st, ord, opt.spec.cast(), mem, tm, sc)?;
        sc.topk = if opt.topk > 0 { opt.topk } else { SIFT_SCOPE_TOPK_CAP as i32 };
        sc.predicate = opt.predicate.cast();
        sc.store_l0 = true;
        let dims = (!opt.dims.is_null()).then(|| CStr::from_ptr(opt.dims));
        let rings = (!opt.ring_cols.is_null()).then(|| CStr::from_ptr(opt.ring_cols));
        sc.explicit_dims = explicit_opt(dims).is_some();
        sc.explicit_measures = explicit_opt((!opt.measures.is_null()).then(|| CStr::from_ptr(opt.measures))).is_some();
        sc.explicit_rings = explicit_opt(rings).is_some();
        cfg_auto(st, sc, !sc.explicit_dims, !sc.explicit_measures);
        if sc.explicit_dims && !parse_leaf_list(st, c"dims", dims, SIFT_SCOPE_DIMS_CAP as i32, mok, &mut sc.dims)? {
            *ok_out = false;
            return Ok(());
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
                    return sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures);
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
                    *ok_out = false;
                    return Ok(());
                }
                let invalid = lf < 0
                    || seen.contains(&lf)
                    || seen.len() == SIFT_SCOPE_MEAS_CAP
                    || if el {
                        sift_f2b_hook_mm_key_leaf(&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), lf) < 0
                            && !sift_f2s_list_value_leaf(core::ptr::from_ref(st_ptr).cast(), lf)
                    } else {
                        !sift_f2b_hook_cfg_measure_leaf(&*((*st.schema).cols.add(lf as usize)))
                    };
                if invalid {
                    return sift_pg_bad_opt_err(c"measures".as_ptr(), nm_cs.as_ptr());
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
                    return sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures);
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
            let mut rgs = ptr::null_mut();
            if !parse_leaf_list(st, c"ring_cols", rings, SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1, mok, &mut rgs)? {
                *ok_out = false;
                return Ok(());
            }
            let rgs_it = sift_pg_base::pg::ast::list_iter_int(rgs.cast());
            let nr = rgs_it.len() as i32;
            if nr > 0 && tm < 0 {
                return sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols);
            }
            sc.nrings = i32::from(tm >= 0) + nr;
            for (q, lf) in rgs_it.enumerate() {
                let col = (*st.schema).cols.add(lf as usize);
                if lf == tm || sift_f2b_hook_cfg_ring_kind(&*col) == 0 {
                    return sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols);
                }
                sc.ring_leaf[q] = lf;
                sc.ring_unit[q] = if (*col).r#type == SIFT_COLT_DATE { USECS_PER_DAY } else { 1 };
            }
        }
        Ok(())
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_attrs_run(
    base: *mut HostRel,
    st_ptr: &sift_pg_table::types::CSiftF2Store,
    c_ptr: &CScopeCfgFull,
    is_route: bool,
    wt: bool,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let (st, c) = unsafe { (&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), c_ptr) };
    let mut bms = ptr::null_mut();
    if !is_route {
        Phase::ScopeAttrs.visit();
    }
    let add_leaf_att = |bms_ref: &mut *mut c_void, leaf: i32| -> Result<(), sift_host::SiftError> {
        let m = i32::from(unsafe { sift_pg_f2_delta_attnum(st_ptr, leaf) }) - FIRST_LOW_INVALID_HEAP_ATT;
        unsafe { sift_pg_bms_add_member((*bms_ref).cast(), m, (bms_ref as *mut *mut c_void).cast()) }
    };
    if !c.predicate.is_null() {
        for att in unsafe { clause_columns(c.predicate) }? {
            let mut l = -1i32;
            unsafe { sift_f2b_hook_cfg_predicate_col(base.cast::<sift_abi::HostRel>().as_ref(), st, att, &mut l) }?;
            for k in 0..unsafe { sift_pg_col_value_lanes((*st.schema).cols.add(l as usize)) } {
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
                    unsafe { sift_pg_list_has_int(c.dims.cast(), l) }
                } else {
                    unsafe { sift_f2s_dim_reads(&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), c_ptr, l) }
                }
                || unsafe { sift_f2b_hook_mm_reads(&*core::ptr::from_ref(st_ptr).cast::<CF2Store>(), c_ptr, l) }
                || unsafe {
                    sift_f2s_list_reads(
                        &*core::ptr::from_ref(st_ptr).cast::<CF2Store>(),
                        &*core::ptr::from_ref(c_ptr).cast(),
                        l,
                    )
                };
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
                && unsafe { sift_f2b_hook_cfg_ring_kind(&*((*st.schema).cols.add(l as usize))) } != 0;
            if rd || extra_ring {
                add_leaf_att(&mut bms, l)?;
            }
        }
    }
    unsafe { *out = bms };
    Ok(())
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_col(
    rel: Option<&HostRel>,
    st: &CF2Store,
    att: i16,
    out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let l = unsafe { sift_f2b_hook_cfg_fact_leaf(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), st, att) };
    let bad = if l < 0 {
        true
    } else {
        let d = unsafe { &*(*st.schema).cols.add(l as usize) };
        d.attno == 0
            || (!d.path.is_null() && unsafe { *d.path != 0 })
            || (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE)) != 0
            || d.kind != SIFT_COLK_SCALAR
            || d.store == SIFT_COLS_VAR
    };
    if bad {
        let s = sift_pg_base::cstr::cstring_lossy(att.to_string());
        return unsafe { sift_pg_bad_opt_err(c"WHERE column".as_ptr(), s.as_ptr()) };
    }
    *out = l;
    Ok(())
}
