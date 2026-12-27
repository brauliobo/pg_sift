//! Live C-ABI cutover for `src/agg/first/ffi.h` and `src/agg/order/latest.c`
//! (replaces `src/host_pg/agg_exec_first_latest.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::hooks::pg_op;
use sift_pg_agg_abi::exec_first_exec::{CSiftAggFirstKeys, CSiftAggFirstStats};

use crate::plan::node::{
    CoreAArgs, ca_op, pg_gucs, pg_lappend, pg_lappend_int, pg_list_len, pg_list_nth,
    pg_list_nth_int, rs_out, rs_void,
};

const FIRST_ENTRY_OVERHEAD: f64 = 48.0;
const UPPERREL_DISTINCT: u32 = 5;

/// C-ABI mirror of `SiftAggDistinctOn` (`src/agg/first/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDistinctOn {
    pub input: *const c_void,
    pub nkey: c_int,
    pub key_att: *const i16,
    pub key_eqop: *const u32,
    pub key_coll: *const u32,
    pub first: CSiftAggFirstKeys,
}

impl Default for CSiftAggDistinctOn {
    fn default() -> Self {
        Self {
            input: ptr::null(),
            nkey: 0,
            key_att: ptr::null(),
            key_eqop: ptr::null(),
            key_coll: ptr::null(),
            first: CSiftAggFirstKeys::default(),
        }
    }
}

#[derive(Debug)]
pub struct FirstExecState {
    pub child: *mut c_void,
    pub keys: CSiftAggFirstKeys,
    pub cx: *mut c_void,
    pub first: *mut c_void,
    pub sorted: *mut c_void,
    pub done: CSiftAggFirstStats,
    pub bound: i32,
    pub emitted: i32,
    pub ran: bool,
}

use core::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    pub static FIRST_STATES: RefCell<HashMap<usize, Box<FirstExecState>>> = RefCell::new(HashMap::new());
}

fn target_att(pathtarget: *mut c_void, exprs: *mut c_void, sref: u32) -> Result<i16, SiftError> {
    let n = pg_list_len(exprs)?;
    for i in 0..n {
        let a = crate::plan::node::ca_call(32, 3, i as i32, pathtarget, ptr::null_mut())?;
        if a.w[1] == sref {
            return Ok((i + 1) as i16);
        }
    }
    Ok(0)
}

pub fn sgc_meta(sgc: *mut c_void) -> Result<(u32, u32, u32, bool), SiftError> {
    let a = crate::plan::node::ca_call(32, 3, 0, ptr::null_mut(), sgc)?;
    Ok((a.w[2], a.w[3], a.w[4], a.b[0]))
}

fn first_col(
    pathtarget: *mut c_void,
    exprs: *mut c_void,
    sgc: *mut c_void,
) -> Result<Option<(i16, u32)>, SiftError> {
    let (sref, _, _, _) = sgc_meta(sgc)?;
    let att = target_att(pathtarget, exprs, sref)?;
    if att == 0 {
        return Ok(None);
    }
    let expr = pg_list_nth(exprs, (att - 1) as usize)?;
    let coll = pg_op(6, expr as usize as u64, 0, 2)? as u32;
    Ok(Some((att, coll)))
}

fn first_keys(
    q: *mut c_void,
    pathtarget: *mut c_void,
    exprs: *mut c_void,
) -> Result<Option<CSiftAggFirstKeys>, SiftError> {
    let dist = pg_op(21, q as usize as u64, 0, 5)? as usize as *const c_void;
    let sort = pg_op(21, q as usize as u64, 0, 6)? as usize as *const c_void;
    let nd = pg_list_len(dist)?;
    let ns = pg_list_len(sort)?;
    // SAFETY: static C string.
    let max_cols = unsafe { sift_host_limit_get(c"first_cols".as_ptr(), 32) }.clamp(0, 32) as usize;
    if nd > max_cols || ns > max_cols {
        return Ok(None);
    }
    let mut k = CSiftAggFirstKeys::default();
    for i in 0..nd {
        let sgc = pg_list_nth(dist, i)?;
        let Some((att, coll)) = first_col(pathtarget, exprs, sgc)? else {
            return Ok(None);
        };
        let (_, eqop, sortop, nf) = sgc_meta(sgc)?;
        let mut ha = CoreAArgs::default();
        ha.w[0] = 1;
        ha.w[1] = eqop;
        ca_op(17, &mut ha)?;
        if !ha.b[1] || sortop == 0 {
            return Ok(None);
        }
        let idx = k.nkey as usize;
        k.key_att[idx] = att;
        k.key_coll[idx] = coll;
        k.key_sortop[idx] = sortop;
        k.key_nulls_first[idx] = nf;
        k.key_eqop[idx] = eqop;
        k.nkey += 1;
    }
    for i in 0..ns {
        let sgc = pg_list_nth(sort, i)?;
        let sidx = k.nsort as usize;
        if sidx >= max_cols {
            return Ok(None);
        }
        let Some((att, coll)) = first_col(pathtarget, exprs, sgc)? else {
            return Ok(None);
        };
        let (_, _, sortop, nf) = sgc_meta(sgc)?;
        if i >= nd {
            let oidx = k.nord as usize;
            k.ord_att[oidx] = att;
            k.ord_coll[oidx] = coll;
            k.ord_sortop[oidx] = sortop;
            k.ord_nulls_first[oidx] = nf;
            k.nord += 1;
        }
        k.sort_att[sidx] = att;
        k.sort_coll[sidx] = coll;
        k.sort_op[sidx] = sortop;
        k.sort_nulls_first[sidx] = nf;
        k.nsort += 1;
    }
    Ok(Some(k))
}

fn keys_pack(k: &CSiftAggFirstKeys) -> Result<*mut c_void, SiftError> {
    let mut l = ptr::null_mut();
    l = pg_lappend_int(l, k.nkey)?;
    l = pg_lappend_int(l, k.nord)?;
    for i in 0..(k.nkey as usize) {
        l = pg_lappend_int(l, i32::from(k.key_att[i]))?;
        l = pg_lappend_int(l, k.key_eqop[i] as i32)?;
        l = pg_lappend_int(l, k.key_coll[i] as i32)?;
        l = pg_lappend_int(l, k.key_sortop[i] as i32)?;
        l = pg_lappend_int(l, i32::from(k.key_nulls_first[i]))?;
    }
    for i in 0..(k.nord as usize) {
        l = pg_lappend_int(l, i32::from(k.ord_att[i]))?;
        l = pg_lappend_int(l, k.ord_sortop[i] as i32)?;
        l = pg_lappend_int(l, k.ord_coll[i] as i32)?;
        l = pg_lappend_int(l, i32::from(k.ord_nulls_first[i]))?;
    }
    l = pg_lappend_int(l, k.nsort)?;
    for i in 0..(k.nsort as usize) {
        l = pg_lappend_int(l, i32::from(k.sort_att[i]))?;
        l = pg_lappend_int(l, k.sort_op[i] as i32)?;
        l = pg_lappend_int(l, k.sort_coll[i] as i32)?;
        l = pg_lappend_int(l, i32::from(k.sort_nulls_first[i]))?;
    }
    Ok(l)
}

pub fn keys_unpack(l: *const c_void) -> Result<CSiftAggFirstKeys, SiftError> {
    let mut k = CSiftAggFirstKeys::default();
    k.nkey = pg_list_nth_int(l, 0)?;
    k.nord = pg_list_nth_int(l, 1)?;
    let mut at = 2usize;
    for i in 0..(k.nkey as usize) {
        k.key_att[i] = pg_list_nth_int(l, at)? as i16;
        k.key_eqop[i] = pg_list_nth_int(l, at + 1)? as u32;
        k.key_coll[i] = pg_list_nth_int(l, at + 2)? as u32;
        k.key_sortop[i] = pg_list_nth_int(l, at + 3)? as u32;
        k.key_nulls_first[i] = pg_list_nth_int(l, at + 4)? != 0;
        at += 5;
    }
    for i in 0..(k.nord as usize) {
        k.ord_att[i] = pg_list_nth_int(l, at)? as i16;
        k.ord_sortop[i] = pg_list_nth_int(l, at + 1)? as u32;
        k.ord_coll[i] = pg_list_nth_int(l, at + 2)? as u32;
        k.ord_nulls_first[i] = pg_list_nth_int(l, at + 3)? != 0;
        at += 4;
    }
    k.nsort = pg_list_nth_int(l, at)?;
    at += 1;
    for i in 0..(k.nsort as usize) {
        k.sort_att[i] = pg_list_nth_int(l, at)? as i16;
        k.sort_op[i] = pg_list_nth_int(l, at + 1)? as u32;
        k.sort_coll[i] = pg_list_nth_int(l, at + 2)? as u32;
        k.sort_nulls_first[i] = pg_list_nth_int(l, at + 3)? != 0;
        at += 4;
    }
    Ok(k)
}

pub fn distinct_on_res(p: *const c_void, d: *mut CSiftAggDistinctOn) -> Result<bool, SiftError> {
    let p0 = crate::plan::node::snapshot::plan_tree(p.cast_mut(), ptr::null_mut())?;
    let p2 = crate::plan::node::snapshot::sort_keys(p.cast_mut(), false)?;
    if !p2.collations.is_null() {
        // Unique (only Unique populates p2.collations = uniqCollations)
        // SAFETY: caller guarantees `d` is valid.
        unsafe {
            *d = CSiftAggDistinctOn {
                input: p0.left,
                nkey: p2.count,
                key_att: p2.columns.cast::<i16>(),
                key_eqop: p2.operators.cast::<u32>(),
                key_coll: p2.collations.cast::<u32>(),
                first: CSiftAggFirstKeys::default(),
            };
        }
        return Ok(true);
    }
    let p1 = crate::plan::node::snapshot::plan_details(p.cast_mut())?;
    if !p1.first {
        return Ok(false);
    }
    let first = keys_unpack(pg_list_nth(p1.secondary, 0)?)?;
    let input = pg_list_nth(p1.chain_or_operators, 0)?;
    // SAFETY: caller guarantees `d` is valid; point slices into `(*d).first`.
    unsafe {
        *d = CSiftAggDistinctOn::default();
        (*d).first = first;
        (*d).input = input;
        (*d).nkey = (*d).first.nkey;
        (*d).key_att = (*d).first.key_att.as_ptr();
        (*d).key_eqop = (*d).first.key_eqop.as_ptr();
        (*d).key_coll = (*d).first.key_coll.as_ptr();
    }
    Ok(true)
}

/// Inspects a `Unique` or `Sift Distinct On` plan node (`sift_agg_distinct_on`).
///
/// # Safety
/// `p` and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_distinct_on(
    p: *const c_void,
    d: *mut CSiftAggDistinctOn,
) -> bool {
    rs_out(|| distinct_on_res(p, d))
}

fn reads_owned_table(root: *mut sift_abi::HostPlannerInfo, nrels: i32) -> Result<bool, SiftError> {
    for i in 1..nrels {
        let a = crate::plan::node::ca_call(32, 1, i, root.cast(), ptr::null_mut())?;
        if a.b[1] {
            return Ok(true);
        }
    }
    Ok(false)
}

fn worker_bound(
    q: *mut c_void,
    lim_cnt: *mut c_void,
    lim_off: *mut c_void,
) -> Result<i32, SiftError> {
    let fl = pg_op(21, q as usize as u64, 0, 9)?;
    let sort = pg_op(21, q as usize as u64, 0, 6)?;
    let is_select = (fl & 1) != 0;
    let has_rowmarks = ((fl >> 5) & 1) != 0;
    let has_srfs = ((fl >> 7) & 1) != 0;
    let is_with_ties = ((fl >> 8) & 1) != 0;
    let has_setops = ((fl >> 9) & 1) != 0;
    if !is_select || sort == 0 || has_srfs || has_rowmarks || has_setops || is_with_ties {
        return Ok(0);
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 2;
    a.p[3] = lim_cnt;
    a.p[4] = lim_off;
    ca_op(32, &mut a)?;
    let bound = a.i[0];
    if bound > 0 && bound <= i64::from(i32::MAX / 2) {
        Ok(bound as i32)
    } else {
        Ok(0)
    }
}

fn make_first_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    q: *mut c_void,
    child: *mut c_void,
    bound: i32,
    partial: bool,
    add: bool,
) -> Result<Option<(*mut c_void, f64, i32)>, SiftError> {
    let ca = crate::plan::node::ca_call(32, 2, 0, child, ptr::null_mut())?;
    if !ca.b[0] {
        return Ok(None);
    }
    let pathtarget = ca.p[1];
    let exprs = ca.p[2];
    let Some(keys) = first_keys(q, pathtarget, exprs)? else {
        return Ok(None);
    };
    let mut key_exprs = ptr::null_mut();
    for i in 0..(keys.nkey as usize) {
        key_exprs = pg_lappend(
            key_exprs,
            pg_list_nth(exprs, (keys.key_att[i] - 1) as usize)?,
        )?;
    }
    let gucs = pg_gucs()?;
    let hash_budget = gucs.u[0] / 2;
    let work_budget = gucs.u[1] / 2;
    let blcksz = gucs.s[1] as f64;
    let [cpu_op, cpu_tup, seq_pg, rand_pg, ..] = gucs.f;

    let mut ea = CoreAArgs::default();
    ea.w[0] = 4;
    ea.p[0] = root.cast();
    ea.p[1] = key_exprs;
    ea.f[0] = ca.f[0];
    ca_op(32, &mut ea)?;
    let width = f64::from(ca.s[0]) + FIRST_ENTRY_OVERHEAD;
    let ndv = ea.f[0].max(1.0);
    let limit = hash_budget as f64;
    let outside = if ndv * width > limit {
        1.0 - limit / (ndv * width)
    } else {
        0.0
    };
    let groups = ndv.min(ca.f[0].max(1.0));
    let sbytes = groups.max(1.0) * width;
    let spages = (sbytes / blcksz).ceil();
    let log_arg = if bound > 0 {
        groups.min(2.0 * f64::from(bound)).max(2.0)
    } else {
        groups.max(2.0)
    };
    let mut scost = 2.0 * cpu_op * groups.max(1.0) * log_arg.log2();
    let eff_bytes = if bound == 0 {
        sbytes
    } else {
        sbytes.min(2.0 * f64::from(bound) * width)
    };
    if eff_bytes > (work_budget as f64) {
        scost += 2.0 * spages * (0.75 * seq_pg + 0.25 * rand_pg);
    }
    let total = ca.f[1]
        + ca.f[0] * cpu_op * f64::from(keys.nkey + keys.nord + 1)
        + groups * cpu_tup
        + scost
        + outside * (2.0 * seq_pg * (ca.f[0] * width / blcksz).ceil() + 2.0 * cpu_tup * ca.f[0]);
    let rows = if bound > 0 {
        groups.min(f64::from(bound))
    } else {
        groups
    };
    let packed = keys_pack(&keys)?;
    let mut ma = CoreAArgs::default();
    ma.w[0] = 5;
    ma.p[0] = root.cast();
    ma.p[1] = rel;
    ma.p[2] = child;
    ma.p[4] = packed;
    ma.s[1] = bound;
    ma.f[0] = total;
    ma.f[1] = rows;
    ma.b[0] = partial;
    ma.b[1] = add;
    ca_op(32, &mut ma)?;
    Ok(Some((ma.p[3], rows, ca.s[1])))
}

/// Adds Sift Distinct On paths during `UPPERREL_DISTINCT` (`sift_agg_first_upper_paths`).
///
/// # Safety
/// `root`, `input_rel`, and `output_rel` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_first_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    _extra: *mut c_void,
) {
    rs_void(|| {
        if stage != UPPERREL_DISTINCT {
            return Ok(());
        }
        let gucs = pg_gucs()?;
        if !gucs.b[0] {
            return Ok(());
        }
        let mut a = CoreAArgs::default();
        a.w[0] = 0;
        a.p[0] = root.cast();
        a.p[4] = input_rel.cast();
        ca_op(32, &mut a)?;
        let q = a.p[1];
        let fl = pg_op(21, q as usize as u64, 0, 9)?;
        if ((fl >> 6) & 1) == 0 || !reads_owned_table(root, a.s[0])? {
            return Ok(());
        }
        let bound = worker_bound(q, a.p[6], a.p[7])?;
        if !a.p[2].is_null() {
            let _ = make_first_path(root, output_rel.cast(), q, a.p[2], bound, false, true)?;
        }
        if !a.p[3].is_null() {
            let partial = a.p[3];
            let pa = crate::plan::node::ca_call(32, 2, 0, partial, ptr::null_mut())?;
            if pa.b[0] {
                if bound > 0 {
                    if let Some((local, lrows, pworkers)) =
                        make_first_path(root, input_rel.cast(), q, partial, bound, true, false)?
                    {
                        let rows = lrows * f64::from(pworkers + i32::from(gucs.b[2]));
                        let mut ga = CoreAArgs::default();
                        ga.w[0] = 6;
                        ga.p[0] = root.cast();
                        ga.p[1] = input_rel.cast();
                        ga.p[2] = local;
                        ga.f[0] = rows;
                        ga.b[0] = true;
                        ca_op(32, &mut ga)?;
                        let _ = make_first_path(
                            root,
                            output_rel.cast(),
                            q,
                            ga.p[3],
                            bound,
                            false,
                            true,
                        )?;
                    }
                }
                let mut ga = CoreAArgs::default();
                ga.w[0] = 6;
                ga.p[0] = root.cast();
                ga.p[1] = input_rel.cast();
                ga.p[2] = partial;
                ca_op(32, &mut ga)?;
                let _ = make_first_path(root, output_rel.cast(), q, ga.p[3], bound, false, true)?;
            }
        }
        if !a.p[5].is_null() {
            let _ = make_first_path(root, output_rel.cast(), q, a.p[5], bound, false, true)?;
        }
        Ok(())
    });
}
