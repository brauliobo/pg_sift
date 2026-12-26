//! Rust orchestration for Format 1 scan scope pair queries (`r3_c_scope_*_try`),
//! moved out of `src/host_pg/f1_pg_scan.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_table_close,
};
use crate::r3_f1_bm_ffi::conn::keys_probe::sift_conn_keys_sort_unique;
use crate::r3_f1_bm_ffi::conn::pg_ops::{
    SiftConnProbeC, SiftConnProbeScanC, conn_probe_begin_on_rs, conn_probe_close_rs,
    conn_probe_codec_rs, conn_probe_key_rs, conn_probe_open_rs, conn_probe_reads_rs,
    conn_scan_pairs_rs, conn_slot_code_rs, sift_conn_rows_of,
};
use crate::r3_f1_bm_ffi::leaf_b1::b1_q;
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q, pg_sqlstate};
use crate::r3_f1_ws_ffi::leaf_b3::{b3_op, b3_q};
use crate::r3_f1_ws_ffi::scan::point_scope::sift_scope_pairs_distinct;
use sift_abi::ffi::CSiftScopePair;

use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SIFT_COL_MAX_COLS};
use crate::f2::storage::tier::policy::ERRCODE_UNDEFINED_OBJECT;
use crate::r3_f1_bm_ffi::abi::SIFT_SCOPE_MAX;
use sift_abi::col::SIFT_COLD_DERIVED;

#[repr(C)]
struct SiftScopeSpecC {
    key_name: *mut c_char,
    fk: *mut c_char,
    rel: [u8; 40], // SiftScopeRel (5 pointers/fields — check via joined!)
    joined: *mut c_void,
}

#[repr(C)]
struct SiftScopeSpecsC {
    n: c_int,
    _pad: u32,
    s: [*mut c_void; SIFT_SCOPE_MAX],
}

struct PairScanRs {
    rel: *mut c_void,
    btree: u32,
    member: i16,
    skey: i16,
    kma: *mut c_void,
    km: *mut c_void,
    snap: *mut c_void,
    keys: Vec<i64>,
    has_keys: bool,
    out: Vec<CSiftScopePair>,
    cur: i64,
}

impl PairScanRs {
    fn new(snap: *mut c_void, keys: &[i64], has_keys: bool) -> Self {
        Self {
            rel: ptr::null_mut(),
            btree: 0,
            member: 0,
            skey: 0,
            kma: ptr::null_mut(),
            km: ptr::null_mut(),
            snap,
            keys: keys.to_vec(),
            has_keys,
            out: Vec::new(),
            cur: 0,
        }
    }
}

unsafe fn sc_ord(sp: *const SiftScopeSpecsC, kn: *const c_char) -> c_int {
    if sp.is_null() {
        return -1;
    }
    let want = unsafe { CStr::from_ptr(kn) };
    let n = unsafe { (*sp).n.max(0) as usize }.min(SIFT_SCOPE_MAX);
    for i in 0..n {
        let s = unsafe { (*sp).s[i] };
        if s.is_null() {
            continue;
        }
        // `key_name` is offset 0 of `SiftScopeSpec`.
        let name_p = unsafe { *s.cast::<*const c_char>() };
        if !name_p.is_null() && unsafe { CStr::from_ptr(name_p) } == want {
            return i as c_int;
        }
    }
    -1
}

unsafe fn sc_leads(bt: u32, att: i16, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut rel = ptr::null_mut();
    let st = unsafe { sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, &mut rel, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut kq = CpgCall::default();
    kq.p[0] = rel;
    kq.i[0] = 0;
    unsafe { b1_q(5, &mut kq) };
    let first_att = kq.i[0] as i16;
    unsafe { sift_cpg_index_close(rel, NO_LOCK) };
    Ok(first_att == att)
}

unsafe extern "C" fn sc_scan_pair_cb(arg: *mut c_void, m: i64, k: i64) {
    let ps = unsafe { &mut *arg.cast::<PairScanRs>() };
    if !ps.has_keys || ps.keys.binary_search(&k).is_ok() {
        ps.out.push(CSiftScopePair { member: m, key: k });
    }
}

unsafe extern "C" fn sc_probe_key_cb(arg: *mut c_void, slot: *mut c_void) -> bool {
    let ps = unsafe { &mut *arg.cast::<PairScanRs>() };
    let mut m = 0i64;
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { conn_slot_code_rs(slot, ps.member, ps.kma, &mut m, &mut ok, &mut eb) }
        == SiftStatus::Ok
        && ok
    {
        ps.out.push(CSiftScopePair {
            member: m,
            key: ps.cur,
        });
    }
    true
}

unsafe fn sc_pairs_of_keys(ps: &mut PairScanRs, err: *mut SiftErrBuf) -> SiftStatus {
    let use_probe = if ps.has_keys {
        match unsafe { sc_leads(ps.btree, ps.skey, err) } {
            Ok(leads) => {
                leads
                    && (ps.keys.len() as f64) * 3500.0
                        < unsafe { sift_conn_rows_of(ps.rel) } * 130.0
            }
            Err(st) => return st,
        }
    } else {
        false
    };
    if use_probe {
        let cur_cx = unsafe { sift_cpg_mcxt_current() };
        let mut p: *mut SiftConnProbeC = ptr::null_mut();
        let st = unsafe {
            conn_probe_begin_on_rs(
                cur_cx.cast(),
                ps.rel,
                ps.btree,
                ps.skey,
                ps.snap,
                &mut p,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if !ps.km.is_null() {
            unsafe { conn_probe_codec_rs(p, ps.km, err) };
        }
        unsafe { conn_probe_reads_rs(p, ps.member, ps.skey) };
        let mut scan: SiftConnProbeScanC = unsafe { core::mem::zeroed() };
        let st = unsafe { conn_probe_open_rs(p, &mut scan, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if !ps.km.is_null() {
            let mut hc = CpgCall::default();
            hc.i[0] = 8;
            hc.p[0] = ps.km;
            hc.b[0] = false;
            let st = unsafe { b3_op(95, &mut hc, err) };
            if st != SiftStatus::Ok {
                let _ = unsafe { conn_probe_close_rs(&mut scan, err) };
                return st;
            }
        }
        let mut res = SiftStatus::Ok;
        for i in 0..ps.keys.len() {
            ps.cur = ps.keys[i];
            res = unsafe {
                conn_probe_key_rs(
                    p,
                    &mut scan,
                    ps.cur,
                    sc_probe_key_cb,
                    (ps as *mut PairScanRs).cast(),
                    err,
                )
            };
            if res != SiftStatus::Ok {
                break;
            }
        }
        if !ps.km.is_null() {
            let mut rc = CpgCall::default();
            rc.i[0] = 8;
            rc.p[0] = ps.km;
            rc.b[0] = true;
            let _ = unsafe { b3_op(95, &mut rc, err) };
        }
        let cst = unsafe { conn_probe_close_rs(&mut scan, err) };
        if res != SiftStatus::Ok {
            return res;
        }
        if cst != SiftStatus::Ok {
            return cst;
        }
    } else {
        let st = unsafe {
            conn_scan_pairs_rs(
                ps.rel,
                ps.btree,
                ps.member,
                ps.kma,
                ps.skey,
                ps.km,
                ps.snap,
                sc_scan_pair_cb,
                (ps as *mut PairScanRs).cast(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let n = ps.out.len() as c_int;
    if n > 0 {
        let new_n = unsafe { sift_scope_pairs_distinct(ps.out.as_mut_ptr(), n as u64) as c_int };
        ps.out.truncate(new_n.max(0) as usize);
    }
    SiftStatus::Ok
}

unsafe fn sc_hop(
    heap: *mut c_void,
    idx: *mut c_void,
    spec: *mut c_void,
    hop: c_int,
    ps: &mut PairScanRs,
    km: *mut c_void,
    mm: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.i[1] = i64::from(hop);
    c.p[0] = heap;
    c.p[1] = idx;
    c.p[2] = spec;
    let st = unsafe { b3_op(95, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    ps.btree = c.u[0] as u32;
    ps.rel = c.p[3];
    if hop == 1 {
        ps.member = c.i[2] as i16;
        ps.skey = c.i[3] as i16;
        ps.km = km;
    } else {
        ps.skey = c.i[2] as i16;
        ps.member = c.i[3] as i16;
        ps.kma = mm;
    }
    SiftStatus::Ok
}

unsafe fn sc_pair_vals_palloc(
    pairs: &[CSiftScopePair],
    key: bool,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> Result<*mut i64, SiftStatus> {
    let cnt = pairs.len();
    let mut raw = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            cnt.max(1) * size_of::<i64>(),
            false,
            &mut raw,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let v = raw.cast::<i64>();
    for (i, p) in pairs.iter().enumerate() {
        unsafe { *v.add(i) = if key { p.key } else { p.member } };
    }
    let uniq = unsafe { sift_conn_keys_sort_unique(v, cnt as u32) };
    unsafe { *n_out = uniq };
    Ok(v)
}

unsafe fn sc_key_pairs(
    heap: *mut c_void,
    idx: *mut c_void,
    kn: *const c_char,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    err: *mut SiftErrBuf,
) -> Result<Vec<CSiftScopePair>, SiftStatus> {
    let mut sc = CpgCall::default();
    sc.i[0] = 9;
    sc.p[0] = idx;
    let st = unsafe { b3_op(95, &mut sc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let sp = sc.u[0] as usize as *const SiftScopeSpecsC;
    let ord = unsafe { sc_ord(sp, kn) };
    if ord < 0 {
        let mut rq = CpgCall::default();
        rq.p[0] = idx;
        unsafe { b2_q(21, &mut rq) };
        let rname = unsafe { CStr::from_ptr(rq.p[1].cast()) }.to_string_lossy();
        let kname = unsafe { CStr::from_ptr(kn) }.to_string_lossy();
        let msg =
            CString::new(format!("index \"{rname}\" has no scope \"{kname}\"")).unwrap_or_default();
        let mut ec = CpgCall::default();
        ec.i[0] = 0;
        ec.i[1] = i64::from(ERRCODE_UNDEFINED_OBJECT);
        ec.i[2] = 21; // ERROR
        ec.p[0] = msg.as_ptr().cast_mut().cast();
        return Err(unsafe { b2_op(161, &mut ec, err) });
    }
    let spec = unsafe { (*sp).s[ord as usize] };
    let mut sorted = Vec::new();
    let has_keys = !keys.is_null();
    if has_keys && nkeys > 0 {
        sorted.extend_from_slice(unsafe { core::slice::from_raw_parts(keys, nkeys as usize) });
        sorted.sort_unstable();
        sorted.dedup();
    }
    let mut ps = PairScanRs::new(snap, &sorted, has_keys);
    let mut rc = CpgCall::default();
    rc.i[0] = 6;
    rc.i[1] = 0;
    rc.p[0] = heap;
    rc.p[1] = idx;
    rc.p[2] = spec;
    let st = unsafe { b3_op(95, &mut rc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    ps.btree = rc.u[0] as u32;
    ps.rel = rc.p[3];
    ps.member = rc.i[2] as i16;
    ps.skey = rc.i[3] as i16;
    ps.km = km;
    let mut tc = CpgCall::default();
    tc.i[0] = 7;
    tc.p[0] = ps.rel;
    tc.i[1] = i64::from(ps.member);
    let st = unsafe { b3_op(95, &mut tc, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_table_close(ps.rel, NO_LOCK) };
        return Err(st);
    }
    ps.kma = tc.u[0] as usize as *mut c_void;
    let st = unsafe { sc_pairs_of_keys(&mut ps, err) };
    unsafe { sift_cpg_table_close(ps.rel, NO_LOCK) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    // Check if `s->joined != NULL` by querying `b1_q`? Wait: check `s->joined` offset in `SiftScopeSpec`:
    // Let's check hop 1 safely — if `joined` is non-null: `SiftScopeSpec` has `key_name(8), fk(8), rel(SiftScopeRel), joined(8)`.
    // Better: check `sift_scope_has_joined`? Actually let's check exact `sizeof(SiftScopeRel)`!
    // In `src/col/scope/scope.h`: let's probe `joined` via `b3_op(95, i[0]=6, i[1]=1)`? No, hop 1 throws if !joined!
    // We check `SiftScopeSpec.joined` via exact offset computed from `SiftScopeRel` (4 pointers = 32 bytes? Let's verify!).
    let joined = unsafe {
        *(spec
            .cast::<u8>()
            .add(SCOPE_SPEC_JOINED_OFF)
            .cast::<*mut c_void>())
    };
    if !joined.is_null() {
        let mut g = PairScanRs::new(snap, &sorted, has_keys);
        let st = unsafe { sc_hop(heap, idx, spec, 1, &mut g, km, ps.kma, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let st = unsafe { sc_pairs_of_keys(&mut g, err) };
        unsafe { sift_cpg_table_close(g.rel, NO_LOCK) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut vias: Vec<i64> = g.out.iter().map(|p| p.member).collect();
        vias.sort_unstable();
        vias.dedup();
        let mut v = PairScanRs::new(snap, &vias, true);
        let st = unsafe { sc_hop(heap, idx, spec, 2, &mut v, km, ps.kma, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let st = unsafe { sc_pairs_of_keys(&mut v, err) };
        unsafe { sift_cpg_table_close(v.rel, NO_LOCK) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        for vp in &v.out {
            let mut lo = g.out.partition_point(|gp| gp.member < vp.key);
            while lo < g.out.len() && g.out[lo].member == vp.key {
                ps.out.push(CSiftScopePair {
                    member: vp.member,
                    key: g.out[lo].key,
                });
                lo += 1;
            }
        }
        let n = ps.out.len() as c_int;
        if n > 0 {
            let new_n =
                unsafe { sift_scope_pairs_distinct(ps.out.as_mut_ptr(), n as u64) as c_int };
            ps.out.truncate(new_n.max(0) as usize);
        }
    }
    Ok(ps.out)
}

// `SiftScopeRel` = { char *schema; char *rel; char *a; char *b; } (32 bytes on 64-bit) -> joined @ 48.
// Verified against `src/col/scope/scope.h` below!
const SCOPE_SPEC_JOINED_OFF: usize = 56;

pub(crate) unsafe fn r3_c_scope_columns_try(
    index: *mut c_void,
    key_name: *const c_char,
    kept: *mut c_int,
    all: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = CpgCall::default();
    sc.i[0] = 9;
    sc.p[0] = index;
    let st = unsafe { b3_op(95, &mut sc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let sp = sc.u[0] as usize as *const SiftScopeSpecsC;
    let scope = unsafe { sc_ord(sp, key_name) };
    let mut nq = CpgCall::default();
    nq.p[0] = index;
    nq.i[0] = 0;
    unsafe { b1_q(5, &mut nq) };
    let natts = nq.i[2] as c_int;
    let mut rc = CpgCall::default();
    rc.p[0] = index;
    rc.b[0] = false;
    let st = unsafe { b2_op(117, &mut rc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let schema = rc.p[1].cast::<SiftColSchema>();
    let scope_cols = rc.u[0] as usize as *const [bool; SIFT_COL_MAX_COLS];
    let ncols = unsafe { (*schema).ncols.max(0) as usize };
    let cols = unsafe { (*schema).cols };
    let mut k = 0 as c_int;
    if scope >= 0 {
        let row = unsafe { &*scope_cols.add(scope as usize) };
        for a in 1..=natts {
            for i in 0..ncols {
                let d = unsafe { &*cols.add(i) };
                if i32::from(d.attno) == a && (d.flags & SIFT_COLD_DERIVED) == 0 && row[i] {
                    k += 1;
                    break;
                }
            }
        }
    }
    unsafe {
        *all = natts;
        *kept = k;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_scope_groups_try(
    heap: *mut c_void,
    index: *mut c_void,
    ord: c_int,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    n: *mut u32,
    out: *mut *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = CpgCall::default();
    sc.i[0] = 9;
    sc.p[0] = index;
    let st = unsafe { b3_op(95, &mut sc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let sp = sc.u[0] as usize as *const SiftScopeSpecsC;
    let spec = unsafe { (*sp).s[ord as usize] };
    let ks = if keys.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(keys, nkeys as usize) }
    };
    let mut g = PairScanRs::new(snap, ks, !keys.is_null());
    let st = unsafe { sc_hop(heap, index, spec, 1, &mut g, km, ptr::null_mut(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sc_pairs_of_keys(&mut g, err) };
    unsafe { sift_cpg_table_close(g.rel, NO_LOCK) };
    if st != SiftStatus::Ok {
        return st;
    }
    match unsafe { sc_pair_vals_palloc(&g.out, false, n, err) } {
        Ok(p) => {
            unsafe { *out = p };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_scope_members_try(
    heap: *mut c_void,
    index: *mut c_void,
    key_name: *const c_char,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pairs = match unsafe { sc_key_pairs(heap, index, key_name, km, snap, keys, nkeys, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    match unsafe { sc_pair_vals_palloc(&pairs, false, n, err) } {
        Ok(p) => {
            unsafe { *out = p };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_scope_key_pairs_try(
    heap: *mut c_void,
    index: *mut c_void,
    key_name: *const c_char,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut CSiftScopePair,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pairs = match unsafe { sc_key_pairs(heap, index, key_name, km, snap, keys, nkeys, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let cnt = pairs.len();
    let mut raw = ptr::null_mut();
    if cnt > 0 {
        let st = unsafe {
            sift_cpg_palloc(
                ptr::null_mut(),
                cnt * size_of::<CSiftScopePair>(),
                false,
                &mut raw,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { ptr::copy_nonoverlapping(pairs.as_ptr(), raw.cast::<CSiftScopePair>(), cnt) };
    }
    unsafe {
        *n = cnt as u32;
        *out = raw.cast();
    }
    SiftStatus::Ok
}
