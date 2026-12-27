//! Live C-ABI cutover for `src/agg/first/ffi.h` and `src/agg/order/latest.c`
//! (replaces `src/host_pg/agg_exec_first_latest.c`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::hooks::pg_op;
use sift_pg_agg_abi::exec_first_exec::{CSiftAggFirstKeys, CSiftAggFirstStats};

use crate::plan::node::{
    pg_gucs, pg_lappend, pg_lappend_int, pg_list_len, pg_list_nth, pg_list_nth_int, rs_out, rs_void,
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
        let a = ca::Sortref {
            oid0: 3,
            index0: i as i32,
            arg0: pathtarget,
            ..Default::default()
        }
        .run()?;
        if a.oid1 == sref {
            return Ok((i + 1) as i16);
        }
    }
    Ok(0)
}

pub fn sgc_meta(sgc: *mut c_void) -> Result<(u32, u32, u32, bool), SiftError> {
    let a = ca::Sortref {
        oid0: 3,
        arg1: sgc,
        ..Default::default()
    }
    .run()?;
    Ok((a.oid2, a.oid3, a.oid4, a.flag0))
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
        let mut ha = ca::Column::default();
        ha.oid0 = 1;
        ha.oid1 = eqop;
        ha.execute()?;
        if !ha.flag1 || sortop == 0 {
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
        let a = ca::Ownership {
            index0: i,
            arg0: root.cast(),
            ..Default::default()
        }
        .run()?;
        if a.flag1 {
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
    let mut a = ca::PathTarget::default();
    a.arg3 = lim_cnt;
    a.arg4 = lim_off;
    a.execute()?;
    let bound = a.number0;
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
    let ca = ca::PathTarget {
        arg0: child,
        ..Default::default()
    }
    .run()?;
    if !ca.flag0 {
        return Ok(None);
    }
    let pathtarget = ca.arg1;
    let exprs = ca.arg2;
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
    let hash_budget = gucs.value0 / 2;
    let work_budget = gucs.value1 / 2;
    let blcksz = gucs.index1 as f64;
    let [cpu_op, cpu_tup, seq_pg, rand_pg] = [gucs.cost0, gucs.cost1, gucs.cost2, gucs.cost3];

    let mut ea = ca::PathRuntime::default();
    ea.oid0 = 4;
    ea.arg0 = root.cast();
    ea.arg1 = key_exprs;
    ea.cost0 = ca.cost0;
    ea.execute()?;
    let width = f64::from(ca.index0) + FIRST_ENTRY_OVERHEAD;
    let ndv = ea.cost0.max(1.0);
    let limit = hash_budget as f64;
    let outside = if ndv * width > limit {
        1.0 - limit / (ndv * width)
    } else {
        0.0
    };
    let groups = ndv.min(ca.cost0.max(1.0));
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
    let total = ca.cost1
        + ca.cost0 * cpu_op * f64::from(keys.nkey + keys.nord + 1)
        + groups * cpu_tup
        + scost
        + outside * (2.0 * seq_pg * (ca.cost0 * width / blcksz).ceil() + 2.0 * cpu_tup * ca.cost0);
    let rows = if bound > 0 {
        groups.min(f64::from(bound))
    } else {
        groups
    };
    let packed = keys_pack(&keys)?;
    let mut ma = ca::FirstPath::default();
    ma.arg0 = root.cast();
    ma.arg1 = rel;
    ma.arg2 = child;
    ma.arg4 = packed;
    ma.index1 = bound;
    ma.cost0 = total;
    ma.cost1 = rows;
    ma.flag0 = partial;
    ma.flag1 = add;
    ma.execute()?;
    Ok(Some((ma.arg3, rows, ca.index1)))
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
        if !gucs.flag0 {
            return Ok(());
        }
        let mut a = ca::Paths::default();
        a.arg0 = root.cast();
        a.arg4 = input_rel.cast();
        a.execute()?;
        let q = a.arg1;
        let fl = pg_op(21, q as usize as u64, 0, 9)?;
        if ((fl >> 6) & 1) == 0 || !reads_owned_table(root, a.index0)? {
            return Ok(());
        }
        let bound = worker_bound(q, a.arg6, a.arg7)?;
        if !a.arg2.is_null() {
            let _ = make_first_path(root, output_rel.cast(), q, a.arg2, bound, false, true)?;
        }
        if !a.arg3.is_null() {
            let partial = a.arg3;
            let pa = ca::PathTarget {
                arg0: partial,
                ..Default::default()
            }
            .run()?;
            if pa.flag0 {
                if bound > 0 {
                    if let Some((local, lrows, pworkers)) =
                        make_first_path(root, input_rel.cast(), q, partial, bound, true, false)?
                    {
                        let rows = lrows * f64::from(pworkers + i32::from(gucs.flag2));
                        let mut ga = ca::Gather::default();
                        ga.arg0 = root.cast();
                        ga.arg1 = input_rel.cast();
                        ga.arg2 = local;
                        ga.cost0 = rows;
                        ga.flag0 = true;
                        ga.execute()?;
                        let _ = make_first_path(
                            root,
                            output_rel.cast(),
                            q,
                            ga.arg3,
                            bound,
                            false,
                            true,
                        )?;
                    }
                }
                let mut ga = ca::Gather::default();
                ga.arg0 = root.cast();
                ga.arg1 = input_rel.cast();
                ga.arg2 = partial;
                ga.execute()?;
                let _ = make_first_path(root, output_rel.cast(), q, ga.arg3, bound, false, true)?;
            }
        }
        if !a.arg5.is_null() {
            let _ = make_first_path(root, output_rel.cast(), q, a.arg5, bound, false, true)?;
        }
        Ok(())
    });
}
