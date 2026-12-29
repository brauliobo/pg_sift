//! Pure-Rust scope configuration, option validation, attribute tracking, and
//! predicate dispatch (replaces 100% of `src/host_pg/f2_scope_pg_cfg.c`).

use crate::scope::store::Phase;
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR,
    SIFT_COLS_VAR, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8,
};
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;

use crate::scope::store::cfg::hooks::F2bCfgColMetaC;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_measure_leaf;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_member_ok;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_path_leaf;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_is_plain_leaf;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_parse_measure_token;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_ring_kind;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_select_auto;
use crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_validate_measures;
use crate::scope::store::cfg::structs::CColDef;
use crate::scope::store::cfg::structs::CColRelScope;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::CScopeDimDesc;
use crate::scope::store::cfg::structs::CScopeKeyDecl;
use crate::scope::store::cfg::structs::CScopeMeasureOption;
use crate::scope::store::cfg::structs::CScopeOptions;
use crate::scope::store::cfg::structs::base_measures_of;
use crate::scope::store::cfg::structs::sift_pg_bad_opt_err;
use crate::scope::store::cfg::structs::sift_pg_col_value_lanes;
use crate::scope::store::cfg::structs::sift_pg_f2_delta_attnum;
use crate::scope::store::cfg::structs::sift_pg_list_append_int;
use crate::scope::store::cfg::structs::sift_pg_list_append_ptr;
use crate::scope::store::cfg::structs::sift_pg_list_has_int;
use crate::scope::store::cfg::structs::sift_pg_list_has_str;
use crate::scope::store::cfg::structs::sift_pg_list_len;
use crate::scope::store::cfg::structs::sift_pg_list_nth_int;
use crate::scope::store::cfg::structs::sift_pg_list_nth_ptr;
use crate::scope::store::cfg::structs::sift_pg_pred_filter;
use crate::scope::store::cfg::structs::sift_pg_pred_init;
use crate::scope::store::cfg::structs::sift_pg_pred_slab;
use crate::scope::store::cfg::structs::sift_pg_pred_want;
use crate::scope::store::cfg::structs::sift_pg_pull_var_attnos;
use crate::scope::store::cfg::structs::sift_pg_rel_indkey_find;
use crate::scope::store::cfg::structs::sift_pg_rel_is_index;
use crate::scope::store::cfg::structs::sift_pg_scope_spec_at;
use crate::scope::store::cfg::structs::sift_pg_scope_time_leaf;
use crate::scope::store::cfg::structs::sift_pg_split_ident;
use crate::scope::store::cfg::structs::sift_pg_store_is_table;
use crate::scope::store::cfg::structs::sift_pg_unsupported_member_err;
use crate::scope::store::dims::rt::sift_f2s_dim_reads;
use crate::scope::store::list::meas_rt::sift_f2s_list_reads;
use crate::scope::store::list::meas_rt::sift_f2s_list_value_leaf;
use crate::scope::store::mm_rt::sift_f2b_hook_mm_key_leaf;
use crate::scope::store::mm_rt::sift_f2b_hook_mm_reads;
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

pub(crate) unsafe fn sift_f2b_hook_cfg_plain_leaf(d: *const CColDef) -> bool {
    let m = unsafe { col_meta(&*d, false, true) };
    sift_rs_f2b_cfg_is_plain_leaf(&m)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_ring_kind(d: *const CColDef) -> i32 {
    let m = unsafe { col_meta(&*d, false, true) };
    sift_rs_f2b_cfg_ring_kind(&m)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_leaf(d: *const CColDef) -> bool {
    let m = unsafe { col_meta(&*d, false, true) };
    sift_rs_f2b_cfg_is_measure_leaf(&m)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_key_order_leaf(st_ptr: *const CF2Store, lf: i32) -> bool {
    let st = unsafe { &*st_ptr };
    for k in 0..(st.nkey.max(0) as usize).min(8) {
        if i32::from(st.key_cols[k]) == lf {
            return true;
        }
    }
    false
}

pub unsafe fn sift_f2b_hook_cfg_nscopes(st_ptr: *const sift_pg_table::types::CSiftF2Store) -> i32 {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    if unsafe { sift_pg_store_is_table(st_ptr) } {
        st.nscopes
    } else {
        unsafe { (*st.host_data.cast::<CColRelScope>()).nscope }
    }
}

unsafe fn member_leaf_of(st_ptr: *const sift_pg_table::types::CSiftF2Store, ord: i32) -> i32 {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    if unsafe { sift_pg_store_is_table(st_ptr) } {
        unsafe { (*st.scopes.add(ord as usize)).member_leaf }
    } else {
        let sl = unsafe { (*st.host_data.cast::<CColRelScope>()).scope_leaf[ord as usize] };
        let attno = unsafe { (*(*st.schema).cols.add(sl as usize)).attno };
        unsafe { *st.att_first.add(attno as usize) }
    }
}

unsafe fn member_ok(st_ptr: *const sift_pg_table::types::CSiftF2Store, m: &CColDef) -> bool {
    let cm = unsafe { col_meta(m, false, true) };
    unsafe { sift_rs_f2b_cfg_is_member_ok(sift_pg_store_is_table(st_ptr), &cm) }
}

pub unsafe fn sift_f2b_hook_cfg_supported(
    _rel: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
) -> bool {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let ml = unsafe { member_leaf_of(st_ptr, ord) };
    let col = unsafe { &*(*st.schema).cols.add(ml as usize) };
    unsafe { member_ok(st_ptr, col) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_kept(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    sp_ptr: *const CScopeKeyDecl,
    lf: i32,
) -> bool {
    if !unsafe { sift_pg_store_is_table(st_ptr) } || sp_ptr.is_null() {
        return true;
    }
    let sp = unsafe { &*sp_ptr };
    if sp.cols.is_null() {
        return true;
    }
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let name = unsafe { (*(*st.schema).cols.add(lf as usize)).name };
    unsafe { sift_pg_list_has_str(sp.cols.cast(), name) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_fact_leaf(
    base: *mut c_void,
    st_ptr: *const CF2Store,
    att: i16,
) -> i32 {
    if att <= 0 {
        return -1;
    }
    let st = unsafe { &*st_ptr };
    if !unsafe { sift_pg_rel_is_index(base.cast()) } {
        if i32::from(att) <= st.natts {
            return unsafe { *st.att_first.add(att as usize) };
        }
        return -1;
    }
    let idx = unsafe { sift_pg_rel_indkey_find(base.cast(), st.natts, att) };
    if idx >= 0 {
        unsafe { *st.att_first.add((idx + 1) as usize) }
    } else {
        -1
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_option(
    c_ptr: *const CScopeCfgFull,
    lf: i32,
) -> *const c_void {
    let c = unsafe { &*c_ptr };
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
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *const c_void,
    lf: i32,
) -> bool {
    let c = unsafe { &*c_ptr.cast::<CScopeCfgFull>() };
    if c.explicit_measures {
        !unsafe { sift_f2b_hook_cfg_measure_option(c_ptr.cast(), lf) }.is_null()
    } else {
        unsafe { sift_f2b_hook_cfg_kept(st_ptr, c.spec, lf) }
    }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_measure_cuts(c_ptr: *const c_void, lf: i32) -> *const f64 {
    let o =
        unsafe { sift_f2b_hook_cfg_measure_option(c_ptr.cast(), lf) }.cast::<CScopeMeasureOption>();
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
    for (i, d) in unsafe { sift_pg_base::guard::opt_slice(cols, st.ncols.max(0) as usize) }
        .iter()
        .enumerate()
    {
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
    if sift_rs_f2b_cfg_is_path_leaf(&cm) {
        sc.path_meas.set(m as u32);
    }
    if d.r#type == SIFT_COLT_FLOAT4 || d.r#type == SIFT_COLT_FLOAT8 {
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

unsafe fn cfg_init(
    rel: *mut HostRel,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    sp: *const CScopeKeyDecl,
    ml: i32,
    tl: i32,
    sc: &mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let st = unsafe { &*st_ptr.cast::<CF2Store>() };
        let m = unsafe { &*(*st.schema).cols.add(ml as usize) };
        if !unsafe { member_ok(st_ptr, m) } {
            let kn = if sp.is_null() || unsafe { (*sp).key_name.is_null() } {
                c"".as_ptr()
            } else {
                unsafe { (*sp).key_name }
            };
            return unsafe {
                crate::status_of(
                    err,
                    sift_pg_unsupported_member_err(kn, sift_pg_store_is_table(st_ptr), rel),
                )
            };
        }
        unsafe { ptr::write_bytes(sc as *mut CScopeCfgFull, 0, 1) };
        sc.ord = ord;
        unsafe { sift_pg_rel_locator_copy(rel, &mut sc.summary) };
        sc.spec = sp;
        sc.member_leaf = i32::from(m.id);
        sc.time_leaf = tl;
        sc.time_unit = if tl >= 0
            && unsafe { (*(*st.schema).cols.add(tl as usize)).r#type == SIFT_COLT_DATE }
        {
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
        SiftStatus::Ok
    })
}

unsafe fn cfg_auto(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    sc: &mut CScopeCfgFull,
    ad: bool,
    am: bool,
) {
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let ncols = st.ncols.max(0) as usize;
    let mut cols = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let d = unsafe { &*(*st.schema).cols.add(i) };
        let is_ko = unsafe { sift_f2b_hook_cfg_key_order_leaf(st_ptr.cast(), i as i32) };
        let kept = unsafe { sift_f2b_hook_cfg_kept(st_ptr, sc.spec, i as i32) };
        cols.push(unsafe { col_meta(d, is_ko, kept) });
    }
    let mut meas_out = [0i32; SIFT_SCOPE_MEAS_CAP];
    let mut dims_out = [0i32; SIFT_SCOPE_DIMS_CAP];
    let (mut nmeas, mut ndims) = (0u32, 0u32);
    unsafe {
        sift_rs_f2b_cfg_select_auto(
            &cols[..ncols],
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
        let cut = unsafe { sift_f2b_hook_cfg_measure_cuts(core::ptr::from_ref(sc).cast(), lf) };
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
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if is_auto_opt(val) {
        return Ok(ptr::null_mut());
    }
    let mut list = ptr::null_mut();
    let mut ok = false;
    crate::check_status(unsafe {
        crate::status_of(err, sift_pg_split_ident(val, &mut list, &mut ok))
    })?;
    if !ok || unsafe { sift_pg_list_len(list.cast()) } > lim {
        return Err(unsafe { crate::status_of(err, sift_pg_bad_opt_err(opt, val)) });
    }
    Ok(list)
}

unsafe fn parse_leaf_list(
    st: &CF2Store,
    opt: *const c_char,
    val: *const c_char,
    lim: i32,
    mok: bool,
    out: &mut *mut sift_abi::PgList,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let nms = unsafe { parse_leaf_names(opt, val, lim, err)? };
    *out = ptr::null_mut();
    let n = unsafe { sift_pg_list_len(nms.cast()) };
    for i in 0..n {
        let nm = unsafe { sift_pg_list_nth_ptr(nms.cast(), i) }.cast::<c_char>();
        let l = unsafe { find_leaf(st, nm) };
        if l < 0 && mok {
            return Ok(false);
        }
        if l < 0 || unsafe { sift_pg_list_has_int((*out).cast(), l) } {
            return Err(unsafe { crate::status_of(err, sift_pg_bad_opt_err(opt, nm)) });
        }
        crate::check_status(unsafe { crate::status_of(err, sift_pg_list_append_int(out, l)) })?;
    }
    Ok(true)
}

pub(crate) unsafe fn sift_f2b_hook_cfg_build(
    rel: *mut HostRel,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    sc_ptr: *mut CScopeCfgFull,
) -> Result<(), sift_host::SiftError> {
    let (st, sc) = unsafe { (&*st_ptr.cast::<CF2Store>(), &mut *sc_ptr) };
    let sp = unsafe { sift_pg_scope_spec_at(rel, ord) };
    let ml = unsafe { member_leaf_of(st_ptr, ord) };
    let tl = if unsafe { sift_pg_store_is_table(st_ptr) } {
        unsafe { (*st.scopes.add(ord as usize)).time_leaf }
    } else {
        unsafe { sift_pg_scope_time_leaf((*st.schema).cols, st.ncols) }
    };
    unsafe { cfg_init(rel, st_ptr, ord, sp, ml, tl, sc) }?;
    sc.buckets = st.spec.preagg_decl.cast();
    unsafe { cfg_auto(st_ptr, sc, true, true) };
    Ok(())
}

pub(crate) unsafe fn sift_f2b_hook_cfg_validate_opt(
    kind: i32,
    val: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        if kind == 0 {
            match unsafe {
                parse_leaf_names(c"dims".as_ptr(), val, SIFT_SCOPE_DIMS_CAP as i32, err)
            } {
                Ok(_) => SiftStatus::Ok,
                Err(st) => st,
            }
        } else if kind == 1 {
            match unsafe {
                parse_leaf_names(
                    c"ring_cols".as_ptr(),
                    val,
                    SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1,
                    err,
                )
            } {
                Ok(_) => SiftStatus::Ok,
                Err(st) => st,
            }
        } else if !unsafe { sift_rs_f2b_cfg_validate_measures(val, SIFT_SCOPE_MEAS_CAP as u32) } {
            unsafe { crate::status_of(err, sift_pg_bad_opt_err(c"measures".as_ptr(), val)) }
        } else {
            SiftStatus::Ok
        }
    })
}

pub(crate) unsafe fn sift_f2b_hook_cfg_options_run(
    base: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    ord: i32,
    opt_ptr: *const CScopeOptions,
    sc_ptr: *mut CScopeCfgFull,
    mok: bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let (st, opt, sc) = (&*st_ptr.cast::<CF2Store>(), &*opt_ptr, &mut *sc_ptr);
            let mem = sift_f2b_hook_cfg_fact_leaf(base, st_ptr.cast(), opt.member);
            let tm = sift_f2b_hook_cfg_fact_leaf(base, st_ptr.cast(), opt.time);
            *ok_out = true;
            if mok && (mem < 0 || (opt.time != 0 && tm < 0)) {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            let bad_num = |what: &CStr, n: i32| {
                let s = CString::new(n.to_string()).unwrap();
                crate::status_of(&mut *err, sift_pg_bad_opt_err(what.as_ptr(), s.as_ptr()))
            };
            if mem < 0 || !member_ok(st_ptr, &*(*st.schema).cols.add(mem as usize)) {
                return bad_num(c"member column", i32::from(opt.member));
            }
            if opt.time != 0 {
                let rk = if tm >= 0 {
                    sift_f2b_hook_cfg_ring_kind((*st.schema).cols.add(tm as usize))
                } else {
                    0
                };
                if tm < 0 || rk == 0 || rk == SIFT_RING_KIND_ORDINAL as i32 {
                    return bad_num(c"time column", i32::from(opt.time));
                }
            }
            if opt.topk < 0 || opt.topk > SIFT_SCOPE_TOPK_CAP as i32 {
                return bad_num(c"topk", opt.topk);
            }
            crate::try_status!(crate::status_of(
                &mut *err,
                cfg_init(base.cast(), st_ptr, ord, opt.spec.cast(), mem, tm, sc)
            ));
            sc.topk = if opt.topk > 0 {
                opt.topk
            } else {
                SIFT_SCOPE_TOPK_CAP as i32
            };
            sc.predicate = opt.predicate.cast();
            sc.store_l0 = true;
            sc.explicit_dims = !is_auto_opt(opt.dims);
            sc.explicit_measures = !is_auto_opt(opt.measures);
            sc.explicit_rings = !is_auto_opt(opt.ring_cols);
            cfg_auto(st_ptr, sc, !sc.explicit_dims, !sc.explicit_measures);
            if sc.explicit_dims {
                match parse_leaf_list(
                    st,
                    c"dims".as_ptr(),
                    opt.dims,
                    SIFT_SCOPE_DIMS_CAP as i32,
                    mok,
                    &mut sc.dims,
                    &mut *err,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        *ok_out = false;
                        return SiftStatus::Ok;
                    }
                    Err(e) => return e,
                }
            }
            if sc.explicit_measures {
                let mut at = opt.measures;
                let mut seen: Vec<i32> = Vec::new();
                while !at.is_null() && *at != 0 {
                    let (mut ns, mut nl, mut nx) = (0usize, 0usize, 0usize);
                    let mut hb = false;
                    let mut cut = [0.0f64; 2];
                    if !sift_rs_f2b_cfg_parse_measure_token(
                        at,
                        &mut ns,
                        &mut nl,
                        &mut nx,
                        &mut hb,
                        cut.as_mut_ptr(),
                    ) {
                        return crate::status_of(
                            &mut *err,
                            sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures),
                        );
                    }
                    let nm_bytes = core::slice::from_raw_parts(at.add(ns).cast::<u8>(), nl);
                    let nm_cs = CString::new(nm_bytes).unwrap();
                    at = at.add(nx);
                    let mut lf = -1i32;
                    let mut el = false;
                    for v in 0..(st.ncols.max(0) as usize) {
                        let d = &*(*st.schema).cols.add(v);
                        if d.parent >= 0
                            && d.lane == 0
                            && d.kind == SIFT_COLK_SCALAR
                            && cstr_eq(d.path, nm_cs.as_ptr())
                        {
                            lf = v as i32;
                            el = true;
                            break;
                        }
                    }
                    if !el {
                        lf = find_leaf(st, nm_cs.as_ptr());
                    }
                    if lf < 0 && mok {
                        *ok_out = false;
                        return SiftStatus::Ok;
                    }
                    let invalid = lf < 0
                        || seen.contains(&lf)
                        || seen.len() == SIFT_SCOPE_MEAS_CAP
                        || if el {
                            sift_f2b_hook_mm_key_leaf(st_ptr.cast(), lf) < 0
                                && !sift_f2s_list_value_leaf(st_ptr.cast(), lf)
                        } else {
                            !sift_f2b_hook_cfg_measure_leaf((*st.schema).cols.add(lf as usize))
                        };
                    if invalid {
                        return crate::status_of(
                            &mut *err,
                            sift_pg_bad_opt_err(c"measures".as_ptr(), nm_cs.as_ptr()),
                        );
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
                        return crate::status_of(
                            &mut *err,
                            sift_pg_bad_opt_err(c"measures".as_ptr(), opt.measures),
                        );
                    }
                    if el {
                        let mo = crate::f2::scope::store::common::host_alloc_cur(
                            size_of::<CScopeMeasureOption>(),
                            false,
                            err,
                        )
                        .cast::<CScopeMeasureOption>();
                        if mo.is_null() {
                            return SiftStatus::ErrOom;
                        }

                        *mo = CScopeMeasureOption {
                            leaf: lf,
                            has_bins: hb,
                            _pad: [0; 3],
                            cut,
                        };

                        let rs = crate::status_of(
                            &mut *err,
                            sift_pg_list_append_ptr(&mut sc.measure_options, mo.cast()),
                        );
                        sift_pg_base::try_status!(rs);
                    } else {
                        add_cfg_meas(st, sc, lf, if hb { cut.as_ptr() } else { ptr::null() });
                    }
                }
            }
            if sc.explicit_rings {
                let mut rgs = ptr::null_mut();
                match parse_leaf_list(
                    st,
                    c"ring_cols".as_ptr(),
                    opt.ring_cols,
                    SIFT_SCOPE_TOPK_RINGS_CAP as i32 - 1,
                    mok,
                    &mut rgs,
                    &mut *err,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        *ok_out = false;
                        return SiftStatus::Ok;
                    }
                    Err(e) => return e,
                }
                let nr = sift_pg_list_len(rgs);
                if nr > 0 && tm < 0 {
                    return crate::status_of(
                        &mut *err,
                        sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols),
                    );
                }
                sc.nrings = i32::from(tm >= 0) + nr;
                for q in 0..nr {
                    let lf = sift_pg_list_nth_int(rgs, q);
                    let col = (*st.schema).cols.add(lf as usize);
                    if lf == tm || sift_f2b_hook_cfg_ring_kind(col) == 0 {
                        return crate::status_of(
                            &mut *err,
                            sift_pg_bad_opt_err(c"ring_cols".as_ptr(), opt.ring_cols),
                        );
                    }
                    sc.ring_leaf[q as usize] = lf;
                    sc.ring_unit[q as usize] = if (*col).r#type == SIFT_COLT_DATE {
                        USECS_PER_DAY
                    } else {
                        1
                    };
                }
            }
            SiftStatus::Ok
        }
    })
}

pub(crate) unsafe fn sift_f2b_hook_cfg_attrs_run(
    base: *mut c_void,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    c_ptr: *const c_void,
    is_route: bool,
    wt: bool,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (st, c) = unsafe { (&*st_ptr.cast::<CF2Store>(), &*c_ptr.cast::<CScopeCfgFull>()) };
        let mut bms = ptr::null_mut();
        if !is_route {
            Phase::ScopeAttrs.visit();
        }
        let add_leaf_att = |bms_ref: &mut *mut c_void, leaf: i32| -> SiftStatus {
            let m = i32::from(unsafe { sift_pg_f2_delta_attnum(st_ptr, leaf) })
                - FIRST_LOW_INVALID_HEAP_ATT;
            unsafe {
                crate::status_of(
                    &mut *err,
                    sift_pg_bms_add_member(
                        (*bms_ref).cast(),
                        m,
                        (bms_ref as *mut *mut c_void).cast(),
                    ),
                )
            }
        };
        if !c.predicate.is_null() {
            let mut atts = ptr::null_mut();
            let mut natts = 0i32;
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_pg_pull_var_attnos(c.predicate, &mut atts, &mut natts),
                )
            });
            for i in 0..natts {
                let att = unsafe { *atts.add(i as usize) } as i16;
                let mut l = -1i32;
                let rs = unsafe {
                    crate::status_of(
                        err,
                        sift_f2b_hook_cfg_predicate_col(base.cast(), st_ptr, att, &mut l),
                    )
                };
                if rs != SiftStatus::Ok {
                    unsafe { sift_host_free(atts) };
                    return rs;
                }
                let ln = unsafe { sift_pg_col_value_lanes((*st.schema).cols.add(l as usize)) };
                for k in 0..ln {
                    let rs = add_leaf_att(&mut bms, l + k);
                    if rs != SiftStatus::Ok {
                        unsafe { sift_host_free(atts) };
                        return rs;
                    }
                }
            }
            if !atts.is_null() {
                unsafe { sift_host_free(atts) };
            }
        }
        if is_route {
            if c.member_leaf >= 0 {
                crate::try_status!(add_leaf_att(&mut bms, c.member_leaf));
            }
            if wt && c.time_leaf >= 0 {
                crate::try_status!(add_leaf_att(&mut bms, c.time_leaf));
            }
        } else {
            let bm = base_measures_of(c);
            for l in 0..st.ncols {
                let mut rd = l == c.member_leaf
                    || l == c.time_leaf
                    || if c.explicit_dims {
                        unsafe { sift_pg_list_has_int(c.dims.cast(), l) }
                    } else {
                        unsafe { sift_f2s_dim_reads(st_ptr.cast(), c_ptr.cast(), l) }
                    }
                    || unsafe { sift_f2b_hook_mm_reads(st_ptr, c_ptr.cast(), l) }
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
                    && unsafe { sift_f2b_hook_cfg_ring_kind((*st.schema).cols.add(l as usize)) }
                        != 0;
                if rd || extra_ring {
                    crate::try_status!(add_leaf_att(&mut bms, l));
                }
            }
        }
        unsafe { *out = bms };
        SiftStatus::Ok
    })
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_col(
    rel: *mut HostRel,
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    att: i16,
    out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let st = unsafe { &*st_ptr.cast::<CF2Store>() };
        let l = unsafe { sift_f2b_hook_cfg_fact_leaf(rel.cast(), st_ptr.cast(), att) };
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
            return unsafe {
                crate::status_of(
                    &mut *err,
                    sift_pg_bad_opt_err(c"WHERE column".as_ptr(), s.as_ptr()),
                )
            };
        }
        *out = l;
        SiftStatus::Ok
    })
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_init(
    p: *const c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_pred_init(p.cast(), out) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_want(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    want: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_pred_want(p, s.cast(), want) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_slab(
    p: *mut c_void,
    rb: *const c_void,
    row: i32,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_pred_slab(p.cast(), rb, row, ok) }
}

pub(crate) unsafe fn sift_f2b_hook_cfg_predicate_filter(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    r: *mut c_void,
    any_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_pred_filter(p, s.cast(), v.cast(), at, r.cast(), any_out) }
}
