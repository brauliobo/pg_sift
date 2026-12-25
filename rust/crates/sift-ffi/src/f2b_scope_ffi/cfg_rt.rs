//! Pure-Rust scope configuration, option validation, attribute tracking, and
//! predicate dispatch (replaces 100% of `src/host_pg/f2_scope_pg_cfg.c`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR,
    SIFT_COLS_VAR, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8,
};
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};

use super::cfg_hooks_ffi::{
    F2bCfgColMetaC, sift_rs_f2b_cfg_is_measure_leaf, sift_rs_f2b_cfg_is_member_ok,
    sift_rs_f2b_cfg_is_path_leaf, sift_rs_f2b_cfg_is_plain_leaf,
    sift_rs_f2b_cfg_parse_measure_token, sift_rs_f2b_cfg_ring_kind, sift_rs_f2b_cfg_select_auto,
    sift_rs_f2b_cfg_validate_measures,
};
use super::cfg_structs::{
    CColDef, CColRelScope, CF2Store, CScopeCfgFull, CScopeDimDesc, CScopeMeasureOption,
    CScopeOptions, CScopeSpec, base_measures_of, sift_pg_bad_opt_err, sift_pg_col_value_lanes,
    sift_pg_f2_delta_attnum, sift_pg_list_append_int, sift_pg_list_append_ptr,
    sift_pg_list_has_int, sift_pg_list_has_str, sift_pg_list_len, sift_pg_list_nth_int,
    sift_pg_list_nth_ptr, sift_pg_phase_visit_cfg, sift_pg_preagg_bucket_check,
    sift_pg_pred_filter, sift_pg_pred_init, sift_pg_pred_slab, sift_pg_pred_want,
    sift_pg_pull_var_attnos, sift_pg_rel_indkey_find, sift_pg_rel_is_index, sift_pg_scope_spec_at,
    sift_pg_scope_time_leaf, sift_pg_split_ident, sift_pg_store_is_table,
    sift_pg_unsupported_member_err,
};
use super::dims_rt::sift_f2s_dim_reads;
use super::list_meas_rt::{sift_f2s_list_reads, sift_f2s_list_value_leaf};
use super::mm_rt::{sift_f2b_hook_mm_key_leaf, sift_f2b_hook_mm_reads};
use super::over_core::SIFT_SCOPE_MEAS_CAP;
use super::pg_leaf::sift_pg_bms_add_member;
use super::store_structs::sift_pg_rel_locator_copy;

const SIFT_SCOPE_DIMS_CAP: usize = 8;
const SIFT_SCOPE_TOPK_CAP: i32 = 64;
const SIFT_SCOPE_TOPK_RINGS_CAP: i32 = 4;
const SIFT_RING_KIND_ORDINAL: i32 = 3;
const SIFT_SDIM_INT: u8 = 0;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;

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
        col_type: d.col_type,
        has_path,
        kept,
        is_key_order,
        pad: [0; 2],
    }
}

#[inline]
unsafe fn cstr_eq(a: *const c_char, b: *const c_char) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe { CStr::from_ptr(a) == CStr::from_ptr(b) }
}

#[inline]
fn is_auto_opt(o: *const c_char) -> bool {
    if o.is_null() {
        return true;
    }
    unsafe { CStr::from_ptr(o) }
        .to_bytes()
        .eq_ignore_ascii_case(b"auto")
}

pub(crate) unsafe fn sift_f2b_hook_cfg_plain_leaf(d: *const c_void) -> bool {
    let m = unsafe { col_meta(&*d.cast::<CColDef>(), false, true) };
    unsafe { sift_rs_f2b_cfg_is_plain_leaf(&m) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_ring_kind(d: *const c_void) -> i32 {
    let m = unsafe { col_meta(&*d.cast::<CColDef>(), false, true) };
    unsafe { sift_rs_f2b_cfg_ring_kind(&m) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_leaf(d: *const c_void) -> bool {
    let m = unsafe { col_meta(&*d.cast::<CColDef>(), false, true) };
    unsafe { sift_rs_f2b_cfg_is_measure_leaf(&m) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_key_order_leaf(st_ptr: *const c_void, lf: i32) -> bool {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    for k in 0..(st.nkey.max(0) as usize).min(8) {
        if i32::from(st.key_cols[k]) == lf {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn sift_f2b_hook_cfg_nscopes(st_ptr: *const c_void) -> i32 {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    if unsafe { sift_pg_store_is_table(st_ptr) } {
        st.nscopes
    } else {
        unsafe { (*st.host_data.cast::<CColRelScope>()).nscope }
    }
}

unsafe fn member_leaf_of(st_ptr: *const c_void, ord: i32) -> i32 {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    if unsafe { sift_pg_store_is_table(st_ptr) } {
        unsafe { (*st.scopes.add(ord as usize)).member_leaf }
    } else {
        let sl = unsafe { (*st.host_data.cast::<CColRelScope>()).scope_leaf[ord as usize] };
        let attno = unsafe { (*(*st.schema).cols.add(sl as usize)).attno };
        unsafe { *st.att_first.add(attno as usize) }
    }
}

unsafe fn member_ok(st_ptr: *const c_void, m: &CColDef) -> bool {
    let cm = unsafe { col_meta(m, false, true) };
    unsafe { sift_rs_f2b_cfg_is_member_ok(sift_pg_store_is_table(st_ptr), &cm) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_supported(
    _rel: *mut c_void,
    st_ptr: *const c_void,
    ord: i32,
) -> bool {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let ml = unsafe { member_leaf_of(st_ptr, ord) };
    let col = unsafe { &*(*st.schema).cols.add(ml as usize) };
    unsafe { member_ok(st_ptr, col) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_kept(
    st_ptr: *const c_void,
    sp_ptr: *const c_void,
    lf: i32,
) -> bool {
    if !unsafe { sift_pg_store_is_table(st_ptr) } || sp_ptr.is_null() {
        return true;
    }
    let sp = unsafe { &*sp_ptr.cast::<CScopeSpec>() };
    if sp.cols.is_null() {
        return true;
    }
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let name = unsafe { (*(*st.schema).cols.add(lf as usize)).name };
    unsafe { sift_pg_list_has_str(sp.cols, name) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_fact_leaf(
    base: *mut c_void,
    st_ptr: *const c_void,
    att: i16,
) -> i32 {
    if att <= 0 {
        return -1;
    }
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    if !unsafe { sift_pg_rel_is_index(base) } {
        if i32::from(att) <= st.natts {
            return unsafe { *st.att_first.add(att as usize) };
        }
        return -1;
    }
    let idx = unsafe { sift_pg_rel_indkey_find(base, st.natts, att) };
    if idx >= 0 {
        unsafe { *st.att_first.add((idx + 1) as usize) }
    } else {
        -1
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_option(
    c_ptr: *const c_void,
    lf: i32,
) -> *const c_void {
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    let n = unsafe { sift_pg_list_len(c.measure_options) };
    for i in 0..n {
        let o = unsafe { sift_pg_list_nth_ptr(c.measure_options, i) }.cast::<CScopeMeasureOption>();
        if unsafe { (*o).leaf } == lf {
            return o.cast();
        }
    }
    ptr::null()
}

pub(crate) unsafe fn sift_f2b_hook_cfg_map_selected(
    st_ptr: *const c_void,
    c_ptr: *const c_void,
    lf: i32,
) -> bool {
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    if c.explicit_measures {
        !unsafe { sift_f2b_hook_cfg_measure_option(c_ptr, lf) }.is_null()
    } else {
        unsafe { sift_f2b_hook_cfg_kept(st_ptr, c.spec.cast(), lf) }
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_cuts(c_ptr: *const c_void, lf: i32) -> *const f64 {
    let o = unsafe { sift_f2b_hook_cfg_measure_option(c_ptr, lf) }.cast::<CScopeMeasureOption>();
    if !o.is_null() {
        return if unsafe { (*o).has_bins } {
            unsafe { (*o).cut.as_ptr() }
        } else {
            ptr::null()
        };
    }
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    if !c.buckets.is_null() {
        let b = unsafe { &*c.buckets };
        for i in 0..(b.nbuckets.max(0) as usize).min(16) {
            if b.bleaf[i] == lf {
                return b.bcut[i].as_ptr();
            }
        }
    }
    ptr::null()
}

unsafe fn find_leaf(st: &CF2Store, nm: *const c_char) -> i32 {
    let cols = unsafe { (*st.schema).cols };
    for i in 0..(st.ncols.max(0) as usize) {
        let d = unsafe { &*cols.add(i) };
        if d.parent < 0
            && d.lane == 0
            && (d.flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)) == 0
            && (unsafe { cstr_eq(d.name, nm) }
                || (!d.path.is_null() && unsafe { *d.path != 0 && cstr_eq(d.path, nm) }))
        {
            return i as i32;
        }
    }
    -1
}

unsafe fn add_cfg_meas(st: &CF2Store, sc: &mut CScopeCfgFull, lf: i32, cut: *const f64) {
    let m = usize::from(sc.shape.nmeas);
    if m >= SIFT_SCOPE_MEAS_CAP {
        return;
    }
    let d = unsafe { &*(*st.schema).cols.add(lf as usize) };
    sc.shape.nmeas += 1;
    let cm = unsafe { col_meta(d, false, true) };
    if unsafe { sift_rs_f2b_cfg_is_path_leaf(&cm) } {
        sc.path_meas.set(m as u32);
    }
    if d.col_type == SIFT_COLT_FLOAT4 || d.col_type == SIFT_COLT_FLOAT8 {
        sc.shape.float_meas.w[m >> 6] |= 1u64 << (m & 63);
    }
    sc.meas_leaf[m] = lf;
    if !cut.is_null() {
        sc.shape.bin_meas.w[m >> 6] |= 1u64 << (m & 63);
        unsafe {
            sc.bin_cut[m][0] = *cut;
            sc.bin_cut[m][1] = *cut.add(1);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn cfg_init(
    rel: *mut c_void,
    st_ptr: *const c_void,
    ord: i32,
    sp: *const CScopeSpec,
    ml: i32,
    tl: i32,
    sc: &mut CScopeCfgFull,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let m = unsafe { &*(*st.schema).cols.add(ml as usize) };
    if !unsafe { member_ok(st_ptr, m) } {
        let kn = if sp.is_null() || unsafe { (*sp).key_name.is_null() } {
            c"".as_ptr()
        } else {
            unsafe { (*sp).key_name }
        };
        return unsafe {
            sift_pg_unsupported_member_err(kn, sift_pg_store_is_table(st_ptr), rel, err)
        };
    }
    unsafe { ptr::write_bytes(sc as *mut CScopeCfgFull, 0, 1) };
    sc.ord = ord;
    unsafe { sift_pg_rel_locator_copy(rel, &mut sc.summary) };
    sc.spec = sp;
    sc.member_leaf = i32::from(m.id);
    sc.time_leaf = tl;
    sc.time_unit =
        if tl >= 0 && unsafe { (*(*st.schema).cols.add(tl as usize)).col_type == SIFT_COLT_DATE } {
            USECS_PER_DAY
        } else {
            1
        };
    sc.dset_filter_meas = -1;
    sc.shape.minmax = true;
    #[cfg(feature = "testing")]
    {
        sc.shape.ndsets = if super::cfg_maps_ffi::sift_test_scope_no_dsets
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
    SiftStatus::Ok
}

unsafe fn cfg_auto(st_ptr: *const c_void, sc: &mut CScopeCfgFull, ad: bool, am: bool) {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let ncols = st.ncols.max(0) as usize;
    let mut cols = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let d = unsafe { &*(*st.schema).cols.add(i) };
        let is_ko = unsafe { sift_f2b_hook_cfg_key_order_leaf(st_ptr, i as i32) };
        let kept = unsafe { sift_f2b_hook_cfg_kept(st_ptr, sc.spec.cast(), i as i32) };
        cols.push(unsafe { col_meta(d, is_ko, kept) });
    }
    let mut meas_out = [0i32; SIFT_SCOPE_MEAS_CAP];
    let mut dims_out = [0i32; SIFT_SCOPE_DIMS_CAP];
    let (mut nmeas, mut ndims) = (0u32, 0u32);
    unsafe {
        sift_rs_f2b_cfg_select_auto(
            cols.as_ptr(),
            ncols as u32,
            sc.member_leaf,
            sc.time_leaf,
            ad,
            am,
            u32::from(sc.shape.nmeas),
            u32::from(sc.shape.ndims),
            SIFT_SCOPE_MEAS_CAP as u32,
            SIFT_SCOPE_DIMS_CAP as u32,
            meas_out.as_mut_ptr(),
            &mut nmeas,
            dims_out.as_mut_ptr(),
            &mut ndims,
        );
    }
    for &lf in &meas_out[..nmeas as usize] {
        let cut =
            unsafe { sift_f2b_hook_cfg_measure_cuts((sc as *const CScopeCfgFull).cast(), lf) };
        unsafe { add_cfg_meas(st, sc, lf, cut) };
    }
    for &lf in &dims_out[..ndims as usize] {
        let d = usize::from(sc.shape.ndims);
        sc.dim_desc[d] = CScopeDimDesc {
            leaf: lf as i16,
            kind: SIFT_SDIM_INT,
            ..CScopeDimDesc::default()
        };
        sc.dim_leaf[d] = lf;
        sc.shape.ndims += 1;
    }
}

unsafe fn parse_leaf_names(
    opt: *const c_char,
    val: *const c_char,
    lim: i32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if is_auto_opt(val) {
        return Ok(ptr::null_mut());
    }
    let mut list: *mut c_void = ptr::null_mut();
    let mut ok = false;
    let st = unsafe { sift_pg_split_ident(val, &mut list, &mut ok, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !ok || unsafe { sift_pg_list_len(list) } > lim {
        return Err(unsafe { sift_pg_bad_opt_err(opt, val, err) });
    }
    Ok(list)
}

unsafe fn parse_leaf_list(
    st: &CF2Store,
    opt: *const c_char,
    val: *const c_char,
    lim: i32,
    mok: bool,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let nms = unsafe { parse_leaf_names(opt, val, lim, err)? };
    *out = ptr::null_mut();
    let n = unsafe { sift_pg_list_len(nms) };
    for i in 0..n {
        let nm = unsafe { sift_pg_list_nth_ptr(nms, i) }.cast::<c_char>();
        let l = unsafe { find_leaf(st, nm) };
        if l < 0 && mok {
            return Ok(false);
        }
        if l < 0 || unsafe { sift_pg_list_has_int(*out, l) } {
            return Err(unsafe { sift_pg_bad_opt_err(opt, nm, err) });
        }
        let rs = unsafe { sift_pg_list_append_int(out, l, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_build(
    rel: *mut c_void,
    st_ptr: *const c_void,
    ord: i32,
    sc_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let sc = unsafe { &mut *sc_ptr.cast::<CScopeCfgFull>() };
    let sp = unsafe { sift_pg_scope_spec_at(rel, ord) };
    let ml = unsafe { member_leaf_of(st_ptr, ord) };
    let tl = if unsafe { sift_pg_store_is_table(st_ptr) } {
        unsafe { (*st.scopes.add(ord as usize)).time_leaf }
    } else {
        unsafe { sift_pg_scope_time_leaf((*st.schema).cols, st.ncols) }
    };
    let rs = unsafe { cfg_init(rel, st_ptr, ord, sp, ml, tl, sc, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    sc.buckets = st.spec.preagg_decl;
    unsafe { cfg_auto(st_ptr, sc, true, true) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cfg_validate_opt(
    kind: i32,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if kind == 0 {
        match unsafe { parse_leaf_names(c"dims".as_ptr(), val, SIFT_SCOPE_DIMS_CAP as i32, err) } {
            Ok(_) => SiftStatus::Ok,
            Err(st) => st,
        }
    } else if kind == 1 {
        match unsafe {
            parse_leaf_names(
                c"ring_cols".as_ptr(),
                val,
                SIFT_SCOPE_TOPK_RINGS_CAP - 1,
                err,
            )
        } {
            Ok(_) => SiftStatus::Ok,
            Err(st) => st,
        }
    } else if !unsafe { sift_rs_f2b_cfg_validate_measures(val, SIFT_SCOPE_MEAS_CAP as u32) } {
        unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), val, err) }
    } else {
        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cfg_options_run(
    base: *mut c_void,
    st_ptr: *const c_void,
    ord: i32,
    opt_ptr: *const c_void,
    sc_ptr: *mut c_void,
    mok: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let opt = unsafe { &*opt_ptr.cast::<CScopeOptions>() };
    let sc = unsafe { &mut *sc_ptr.cast::<CScopeCfgFull>() };
    let mem = unsafe { sift_f2b_hook_cfg_fact_leaf(base, st_ptr, opt.member) };
    let tm = unsafe { sift_f2b_hook_cfg_fact_leaf(base, st_ptr, opt.time) };
    unsafe { *ok_out = true };
    if mok && (mem < 0 || (opt.time != 0 && tm < 0)) {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let bad_num = |what: &CStr, n: i32| {
        let s = CString::new(n.to_string()).unwrap();
        unsafe { sift_pg_bad_opt_err(what.as_ptr(), s.as_ptr(), err) }
    };
    if mem < 0 || !unsafe { member_ok(st_ptr, &*(*st.schema).cols.add(mem as usize)) } {
        return bad_num(c"member column", i32::from(opt.member));
    }
    if opt.time != 0 {
        let rk = if tm >= 0 {
            unsafe { sift_f2b_hook_cfg_ring_kind((*st.schema).cols.add(tm as usize).cast()) }
        } else {
            0
        };
        if tm < 0 || rk == 0 || rk == SIFT_RING_KIND_ORDINAL {
            return bad_num(c"time column", i32::from(opt.time));
        }
    }
    if opt.topk < 0 || opt.topk > SIFT_SCOPE_TOPK_CAP {
        return bad_num(c"topk", opt.topk);
    }
    let rs = unsafe { cfg_init(base, st_ptr, ord, opt.spec, mem, tm, sc, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    sc.topk = if opt.topk > 0 {
        opt.topk
    } else {
        SIFT_SCOPE_TOPK_CAP
    };
    sc.predicate = opt.predicate;
    sc.store_l0 = true;
    sc.explicit_dims = !is_auto_opt(opt.dims);
    sc.explicit_measures = !is_auto_opt(opt.measures);
    sc.explicit_rings = !is_auto_opt(opt.ring_cols);
    unsafe { cfg_auto(st_ptr, sc, !sc.explicit_dims, !sc.explicit_measures) };
    if sc.explicit_dims {
        match unsafe {
            parse_leaf_list(
                st,
                c"dims".as_ptr(),
                opt.dims,
                SIFT_SCOPE_DIMS_CAP as i32,
                mok,
                &mut sc.dims,
                err,
            )
        } {
            Ok(true) => {}
            Ok(false) => {
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            Err(e) => return e,
        }
    }
    if sc.explicit_measures {
        let mut at = opt.measures;
        let mut seen: Vec<i32> = Vec::new();
        while !at.is_null() && unsafe { *at != 0 } {
            let (mut ns, mut nl, mut nx) = (0usize, 0usize, 0usize);
            let mut hb = false;
            let mut cut = [0.0f64; 2];
            if !unsafe {
                sift_rs_f2b_cfg_parse_measure_token(
                    at,
                    &mut ns,
                    &mut nl,
                    &mut nx,
                    &mut hb,
                    cut.as_mut_ptr(),
                )
            } {
                return unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures, err) };
            }
            let nm_bytes = unsafe { core::slice::from_raw_parts(at.add(ns).cast::<u8>(), nl) };
            let nm_cs = CString::new(nm_bytes).unwrap();
            at = unsafe { at.add(nx) };
            let mut lf = -1i32;
            let mut el = false;
            for v in 0..(st.ncols.max(0) as usize) {
                let d = unsafe { &*(*st.schema).cols.add(v) };
                if d.parent >= 0
                    && d.lane == 0
                    && d.kind == SIFT_COLK_SCALAR
                    && unsafe { cstr_eq(d.path, nm_cs.as_ptr()) }
                {
                    lf = v as i32;
                    el = true;
                    break;
                }
            }
            if !el {
                lf = unsafe { find_leaf(st, nm_cs.as_ptr()) };
            }
            if lf < 0 && mok {
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            let invalid = lf < 0
                || seen.contains(&lf)
                || seen.len() == SIFT_SCOPE_MEAS_CAP
                || if el {
                    unsafe {
                        sift_f2b_hook_mm_key_leaf(st_ptr, lf) < 0
                            && !sift_f2s_list_value_leaf(st_ptr.cast(), lf)
                    }
                } else {
                    !unsafe {
                        sift_f2b_hook_cfg_measure_leaf((*st.schema).cols.add(lf as usize).cast())
                    }
                };
            if invalid {
                return unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), nm_cs.as_ptr(), err) };
            }
            seen.push(lf);
            if hb
                && !unsafe {
                    sift_pg_preagg_bucket_check(
                        (*st.schema).cols.add(lf as usize),
                        nm_cs.as_ptr(),
                        cut.as_ptr(),
                    )
                }
                .is_null()
            {
                return unsafe { sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures, err) };
            }
            if el {
                let mo = unsafe {
                    sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        size_of::<CScopeMeasureOption>(),
                        0,
                        false,
                        err,
                    )
                }
                .cast::<CScopeMeasureOption>();
                if mo.is_null() {
                    return SiftStatus::ErrOom;
                }
                unsafe {
                    *mo = CScopeMeasureOption {
                        leaf: lf,
                        has_bins: hb,
                        _pad: [0; 3],
                        cut,
                    };
                }
                let rs =
                    unsafe { sift_pg_list_append_ptr(&mut sc.measure_options, mo.cast(), err) };
                if rs != SiftStatus::Ok {
                    return rs;
                }
            } else {
                unsafe { add_cfg_meas(st, sc, lf, if hb { cut.as_ptr() } else { ptr::null() }) };
            }
        }
    }
    if sc.explicit_rings {
        let mut rgs: *mut c_void = ptr::null_mut();
        match unsafe {
            parse_leaf_list(
                st,
                c"ring_cols".as_ptr(),
                opt.ring_cols,
                SIFT_SCOPE_TOPK_RINGS_CAP - 1,
                mok,
                &mut rgs,
                err,
            )
        } {
            Ok(true) => {}
            Ok(false) => {
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            Err(e) => return e,
        }
        let nr = unsafe { sift_pg_list_len(rgs) };
        if nr > 0 && tm < 0 {
            return unsafe { sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols, err) };
        }
        sc.nrings = i32::from(tm >= 0) + nr;
        for q in 0..nr {
            let lf = unsafe { sift_pg_list_nth_int(rgs, q) };
            let col = unsafe { (*st.schema).cols.add(lf as usize) };
            if lf == tm || unsafe { sift_f2b_hook_cfg_ring_kind(col.cast()) } == 0 {
                return unsafe { sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols, err) };
            }
            sc.ring_leaf[q as usize] = lf;
            sc.ring_unit[q as usize] = if unsafe { (*col).col_type == SIFT_COLT_DATE } {
                USECS_PER_DAY
            } else {
                1
            };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cfg_attrs_run(
    base: *mut c_void,
    st_ptr: *const c_void,
    c_ptr: *const c_void,
    is_route: bool,
    wt: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    let mut bms: *mut c_void = ptr::null_mut();
    if !is_route {
        unsafe { sift_pg_phase_visit_cfg(1) };
    }
    let add_leaf_att = |bms_ref: &mut *mut c_void, leaf: i32| -> SiftStatus {
        let m = i32::from(unsafe { sift_pg_f2_delta_attnum(st_ptr, leaf) })
            - FIRST_LOW_INVALID_HEAP_ATT;
        unsafe { sift_pg_bms_add_member(*bms_ref, m, bms_ref, err) }
    };
    if !c.predicate.is_null() {
        let mut atts: *mut i32 = ptr::null_mut();
        let mut natts = 0i32;
        let rs = unsafe { sift_pg_pull_var_attnos(c.predicate, &mut atts, &mut natts, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        for i in 0..natts {
            let att = unsafe { *atts.add(i as usize) } as i16;
            let mut l = -1i32;
            let rs = unsafe { sift_f2b_hook_cfg_predicate_col(base, st_ptr, att, &mut l, err) };
            if rs != SiftStatus::Ok {
                unsafe { sift_host_free(atts.cast()) };
                return rs;
            }
            let ln = unsafe { sift_pg_col_value_lanes((*st.schema).cols.add(l as usize)) };
            for k in 0..ln {
                let rs = add_leaf_att(&mut bms, l + k);
                if rs != SiftStatus::Ok {
                    unsafe { sift_host_free(atts.cast()) };
                    return rs;
                }
            }
        }
        if !atts.is_null() {
            unsafe { sift_host_free(atts.cast()) };
        }
    }
    if is_route {
        if c.member_leaf >= 0 {
            let rs = add_leaf_att(&mut bms, c.member_leaf);
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
        if wt && c.time_leaf >= 0 {
            let rs = add_leaf_att(&mut bms, c.time_leaf);
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
    } else {
        let bm = unsafe { base_measures_of(c) };
        for l in 0..st.ncols {
            let mut rd = l == c.member_leaf
                || l == c.time_leaf
                || if c.explicit_dims {
                    unsafe { sift_pg_list_has_int(c.dims, l) }
                } else {
                    unsafe { sift_f2s_dim_reads(st_ptr.cast(), c_ptr.cast(), l) }
                }
                || unsafe { sift_f2b_hook_mm_reads(st_ptr, c_ptr, l) }
                || unsafe { sift_f2s_list_reads(st_ptr.cast(), c_ptr.cast(), l) };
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
                && unsafe { sift_f2b_hook_cfg_ring_kind((*st.schema).cols.add(l as usize).cast()) }
                    != 0;
            if rd || extra_ring {
                let rs = add_leaf_att(&mut bms, l);
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
        }
    }
    unsafe { *out = bms };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_col(
    rel: *mut c_void,
    st_ptr: *const c_void,
    att: i16,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let l = unsafe { sift_f2b_hook_cfg_fact_leaf(rel, st_ptr, att) };
    let bad = if l < 0 {
        true
    } else {
        let d = unsafe { &*(*st.schema).cols.add(l as usize) };
        d.attno == 0
            || (!d.path.is_null() && unsafe { *d.path != 0 })
            || (d.flags
                & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE))
                != 0
            || d.kind != SIFT_COLK_SCALAR
            || d.store == SIFT_COLS_VAR
    };
    if bad {
        let s = CString::new(att.to_string()).unwrap();
        return unsafe { sift_pg_bad_opt_err(c"WHERE column".as_ptr(), s.as_ptr(), err) };
    }
    unsafe { *out = l };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_init(
    p: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_pred_init(p, out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_want(
    p: *mut c_void,
    s: *mut c_void,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_pred_want(p, s, want, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_slab(
    p: *mut c_void,
    rb: *const c_void,
    row: i32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_pred_slab(p, rb, row, ok, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_filter(
    p: *mut c_void,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    r: *mut c_void,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_pred_filter(p, s, v, at, r, any_out, err) }
}
