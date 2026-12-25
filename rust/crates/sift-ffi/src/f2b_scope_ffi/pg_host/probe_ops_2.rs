//! Rust orchestration replacing ALL probing, caching, batching, two-hop
//! spooling, table/index conditional locking, covering-index search, and
//! journal probing loops from `f2_scope_pg_w5b_leaf.c` & `f2_scope_pg_v3_leaf.c`.

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMemberKeyC, SiftScopePairMapC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::flip7_core_root::cache_slot::{SiftCachePin, sift_pin_cache_unpin};
use crate::planner_ir_ffi::pl_cte_leaf::{
    p_bms_free, p_bms_members, p_list_free, p_list_len, p_list_nth_oid,
};

use super::super::cfg_structs::{CScopeCfgFull, CScopeSpec};
use super::super::scope_structs::CScopeParts;
use super::super::spool::ScopeSpool;
use super::super::twohop_rt::CMemberRead;
use super::leaves_a::{
    sift_pg_f2_gate, sift_pg_phase_visit_w5b, sift_pg_rel_oid, sift_pg_w4_index_close_nolock,
    sift_pg_w4_rel_close_nolock, sift_pg_w4_table_close_nolock, sift_pg_w5a_snap_is_mvcc,
    sift_pg_w5b_rel_is_scope_am, sift_pg_w6b_index_close_share,
};
use super::leaves_b::{sift_pg_w5b_rel_index, sift_pg_w6b_index_open_share};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_err_a, pg_q, pg_q_p};

#[allow(unused_imports)]
use super::probe_ops::*;

pub(super) unsafe fn ixscan_key_code(
    typid: u32,
    km: *mut c_void,
    datum: u64,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    unsafe { super::probe_ops::ixscan_key_op(7, typid, km, 0, datum, err) }.map(|a| a.i[0])
}

pub(super) unsafe fn ixscan_next_checked(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, bool, u64, bool)>, SiftStatus> {
    let row = unsafe { ixscan_next_row(scan, err) }?;
    if row.is_some() {
        let st = unsafe { sift_host_check_interrupts(err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok(row)
}

pub(super) unsafe fn ixscan_next_row(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, bool, u64, bool)>, SiftStatus> {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = scan;
    let st = unsafe { pg_b(38, &mut a, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if a.u[1] == 0 {
        Ok(None)
    } else {
        Ok(Some((a.u[2], (a.u[4] & 1) != 0, a.u[3], (a.u[4] & 2) != 0)))
    }
}

pub(super) unsafe fn keymap_hold_opt(
    km: *mut c_void,
    hold: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if km.is_null() {
        return SiftStatus::Ok;
    }
    unsafe {
        host_try_copy(
            || {
                if hold {
                    crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_hold(km.cast());
                } else {
                    crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_release(km.cast());
                }
            },
            err,
        )
    }
}

impl ProberState {
    pub(super) unsafe fn init(
        rel: *mut c_void,
        ix: *mut c_void,
        a_att: i16,
        b_att: i16,
        ma: *mut c_void,
        mb: *mut c_void,
        snap: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let a = unsafe { rel_attr_meta(rel, a_att) };
        let b = unsafe { rel_attr_meta(rel, b_att) };
        let mut ser = false;
        let mut mvcc = false;
        let mut hm = false;
        let mut ep = 0u64;
        let mut bo = 0u32;
        let mut so = 0u32;
        let mut inv = 0u64;
        let mut cid = 0u32;
        let mut scid = 0u32;
        unsafe {
            super::leaves_a::sift_pg_readiness_env(
                rel,
                ptr::null_mut(),
                snap,
                &mut ser,
                &mut mvcc,
                &mut hm,
                &mut ep,
                &mut bo,
                &mut so,
                &mut inv,
                &mut cid,
                &mut scid,
            );
        }
        let mut pr = Self {
            scan: [0u64; 10],
            rel,
            ix,
            snap,
            a,
            b,
            ma,
            mb,
            cacheable: ma.is_null()
                && mb.is_null()
                && unsafe { sift_pg_w5a_snap_is_mvcc(snap) }
                && !ser,
            sk: [0u64; 9],
            collected: Vec::new(),
            visits: 0,
        };
        let mut ia = F2ScopeArgs::default();
        ia.p[0] = pr.scan.as_mut_ptr().cast();
        ia.p[1] = rel;
        ia.p[2] = ix;
        ia.p[3] = snap;
        ia.i[0] = 1;
        ia.i[1] = i64::from(a.attnum);
        ia.i[2] = i64::from(b.attnum);
        let st = unsafe { pg_b(38, &mut ia, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut ska = F2ScopeArgs::default();
        ska.u[0] = 4;
        ska.p[0] = pr.sk.as_mut_ptr().cast();
        ska.i[0] = 1;
        ska.u[1] = u64::from(b.typid);
        ska.u[2] = u64::from(b.collation);
        let st2 = unsafe { pg_b(38, &mut ska, err) };
        if st2 != SiftStatus::Ok {
            let mut ea = F2ScopeArgs::default();
            ea.u[0] = 3;
            ea.p[0] = pr.scan.as_mut_ptr().cast();
            let _ = unsafe { pg_b(38, &mut ea, err) };
            return Err(st2);
        }
        let st3 = unsafe { keymap_hold_opt(mb, true, err) };
        if st3 != SiftStatus::Ok {
            return Err(st3);
        }
        let st4 = unsafe { keymap_hold_opt(ma, true, err) };
        if st4 != SiftStatus::Ok {
            let _ = unsafe { keymap_hold_opt(mb, false, err) };
            return Err(st4);
        }
        Ok(pr)
    }

    pub(super) unsafe fn end(&mut self, err: *mut SiftErrBuf) {
        let _ = unsafe { keymap_hold_opt(self.ma, false, err) };
        let _ = unsafe { keymap_hold_opt(self.mb, false, err) };
        let mut ea = F2ScopeArgs::default();
        ea.u[0] = 3;
        ea.p[0] = self.scan.as_mut_ptr().cast();
        let _ = unsafe { pg_b(38, &mut ea, err) };
    }

    pub(super) unsafe fn probe_key<F>(
        &mut self,
        key: i64,
        mut sink: F,
        err: *mut SiftErrBuf,
    ) -> SiftStatus
    where
        F: FnMut(i64, i64, *mut SiftErrBuf) -> SiftStatus,
    {
        if self.cacheable {
            let mut hit: *const i64 = ptr::null();
            let mut nhit = 0u32;
            let mut pin: *mut SiftCachePin = ptr::null_mut();
            let mut got = false;
            let st = unsafe {
                host_try_copy(
                    || {
                        got = super::super::scope_cow_api::sift_f2s_probe_cache_get(
                            self.rel,
                            self.ix,
                            self.a.attnum,
                            self.b.attnum,
                            key,
                            self.snap,
                            &mut hit,
                            &mut nhit,
                            (&raw mut pin).cast(),
                        );
                    },
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            if got {
                for i in 0..nhit as usize {
                    let st_s = sink(key, unsafe { *hit.add(i) }, err);
                    if st_s != SiftStatus::Ok {
                        unsafe { sift_pin_cache_unpin(pin) };
                        return st_s;
                    }
                }
                self.visits += u64::from(nhit);
                unsafe { sift_pin_cache_unpin(pin) };
                return SiftStatus::Ok;
            }
        }
        let arg_d = match unsafe { ixscan_key_datum(self.b.typid, self.mb, key, err) } {
            Ok(d) => d,
            Err(st) => return st,
        };
        let mut sa = F2ScopeArgs::default();
        sa.u[0] = 11;
        sa.p[0] = self.sk.as_mut_ptr().cast();
        sa.u[1] = arg_d;
        let _ = unsafe { pg_b(38, &mut sa, err) };
        let mut ra = F2ScopeArgs::default();
        ra.u[0] = 1;
        ra.p[0] = self.scan.as_mut_ptr().cast();
        ra.p[1] = self.sk.as_mut_ptr().cast();
        let st_r = unsafe { pg_b(38, &mut ra, err) };
        if st_r != SiftStatus::Ok {
            if !self.b.byval && arg_d != 0 {
                unsafe { sift_host_free(arg_d as usize as *mut c_void) };
            }
            return st_r;
        }
        let mut cache_this = self.cacheable;
        self.collected.clear();
        loop {
            let row = match unsafe { ixscan_next_row(self.scan.as_mut_ptr().cast(), err) } {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(st) => {
                    if !self.b.byval && arg_d != 0 {
                        unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                    }
                    return st;
                }
            };
            let st_i = unsafe { sift_host_check_interrupts(err) };
            if st_i != SiftStatus::Ok {
                if !self.b.byval && arg_d != 0 {
                    unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                }
                return st_i;
            }
            self.visits += 1;
            let (x, nx, y, ny) = row;
            if nx || ny {
                continue;
            }
            let cy = match unsafe { ixscan_key_code(self.b.typid, self.mb, y, err) } {
                Ok(v) => v,
                Err(st) => {
                    if !self.b.byval && arg_d != 0 {
                        unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                    }
                    return st;
                }
            };
            if cy != key {
                continue;
            }
            let code = match unsafe { ixscan_key_code(self.a.typid, self.ma, x, err) } {
                Ok(v) => v,
                Err(st) => {
                    if !self.b.byval && arg_d != 0 {
                        unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                    }
                    return st;
                }
            };
            let st_s = sink(key, code, err);
            if st_s != SiftStatus::Ok {
                if !self.b.byval && arg_d != 0 {
                    unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                }
                return st_s;
            }
            cache_this &= self.collected.len() < 65_536;
            if cache_this {
                self.collected.push(code);
            }
        }
        if cache_this {
            let ptr_c = self.collected.as_ptr();
            let len_c = self.collected.len() as u32;
            let st_p = unsafe {
                host_try_copy(
                    || {
                        super::super::over_probe_cache::sift_f2s_probe_cache_put(
                            self.rel,
                            self.ix,
                            self.a.attnum,
                            self.b.attnum,
                            key,
                            self.snap,
                            ptr_c,
                            len_c,
                        );
                    },
                    err,
                )
            };
            if st_p != SiftStatus::Ok {
                if !self.b.byval && arg_d != 0 {
                    unsafe { sift_host_free(arg_d as usize as *mut c_void) };
                }
                return st_p;
            }
        }
        if !self.b.byval && arg_d != 0 {
            unsafe { sift_host_free(arg_d as usize as *mut c_void) };
        }
        SiftStatus::Ok
    }
}

#[inline]
pub(super) unsafe fn filter_allows(filter: *const i64, nfilter: u32, code: i64) -> bool {
    if filter.is_null() {
        return true;
    }
    let slice = unsafe { core::slice::from_raw_parts(filter, nfilter as usize) };
    slice.binary_search(&code).is_ok()
}

/* ---- Scan Pairs / Probe Keys / Probe Via / Journal Probe / Ed One Hop ---- */

pub(crate) unsafe fn sift_pg_w5b_scan_pairs(
    btree: u32,
    rel: *mut c_void,
    a_att: i16,
    ma: *mut c_void,
    b_att: i16,
    mb: *mut c_void,
    snap: *mut c_void,
    mut out: *mut ScopeSpool,
    read: *mut CMemberRead,
    out_io: *mut *mut ScopeSpool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ix: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_w6b_index_open_share(btree, &mut ix, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let ta = unsafe { rel_attr_meta(rel, a_att) }.typid;
    let tb = unsafe { rel_attr_meta(rel, b_att) }.typid;
    let mut ka = F2ScopeArgs::default();
    ka.u[0] = 14;
    ka.p[0] = ix;
    let _ = unsafe { pg_q(20, &mut ka) };
    let ind0 = unsafe { *ka.p[1].cast::<i16>() };
    let indopt0 = unsafe { pg_q_p(20, 20, ix) };
    // INDOPTION_DESC = 0x0001
    if out.is_null() && (ind0 != a_att || (indopt0 & 1) != 0) {
        let st_sp = unsafe {
            host_try_copy(
                || {
                    out = super::super::scope_cow_api::sift_scope_spool_new(
                        (&raw mut (*read).mem).cast(),
                        0, // SIFT_RUN_READ
                    );
                },
                err,
            )
        };
        if st_sp != SiftStatus::Ok {
            unsafe { sift_pg_w4_index_close_nolock(ix) };
            return st_sp;
        }
    }
    let st_h1 = unsafe { keymap_hold_opt(ma, true, err) };
    if st_h1 != SiftStatus::Ok {
        unsafe { sift_pg_w4_index_close_nolock(ix) };
        return st_h1;
    }
    let st_h2 = unsafe { keymap_hold_opt(mb, true, err) };
    if st_h2 != SiftStatus::Ok {
        let _ = unsafe { keymap_hold_opt(ma, false, err) };
        unsafe { sift_pg_w4_index_close_nolock(ix) };
        return st_h2;
    }
    let mut scan = [0u64; 10];
    let mut ia = F2ScopeArgs::default();
    ia.p[0] = scan.as_mut_ptr().cast();
    ia.p[1] = rel;
    ia.p[2] = ix;
    ia.p[3] = snap;
    ia.i[1] = i64::from(a_att);
    ia.i[2] = i64::from(b_att);
    let mut ret_st = unsafe { pg_b(38, &mut ia, err) };
    if ret_st == SiftStatus::Ok {
        let mut ra = F2ScopeArgs::default();
        ra.u[0] = 1;
        ra.p[0] = scan.as_mut_ptr().cast();
        ret_st = unsafe { pg_b(38, &mut ra, err) };
    }
    while ret_st == SiftStatus::Ok {
        let row = match unsafe { ixscan_next_checked(scan.as_mut_ptr().cast(), err) } {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(st) => {
                ret_st = st;
                break;
            }
        };
        let (x, na, y, nb) = row;
        if na || nb {
            continue;
        }
        let code_b = match unsafe { ixscan_key_code(tb, mb, y, err) } {
            Ok(v) => v,
            Err(st) => {
                ret_st = st;
                break;
            }
        };
        let mut matched: *const i64 = ptr::null();
        if !read.is_null() {
            matched =
                unsafe { super::super::impact_members::sift_f2s_selected_key(read.cast(), code_b) };
            if matched.is_null() {
                continue;
            }
        }
        let code_a = match unsafe { ixscan_key_code(ta, ma, x, err) } {
            Ok(v) => v,
            Err(st) => {
                ret_st = st;
                break;
            }
        };
        if !out.is_null() {
            ret_st = unsafe {
                host_try_copy(
                    || {
                        super::super::scope_cow_api::sift_scope_spool_put(out, code_a, code_b);
                    },
                    err,
                )
            };
        } else {
            let mut cont = true;
            ret_st = unsafe {
                host_try_copy(
                    || {
                        cont = super::super::scope_io_api::sift_f2s_member_add(
                            read.cast(),
                            code_a,
                            matched,
                        );
                    },
                    err,
                )
            };
            if ret_st == SiftStatus::Ok && !cont {
                break;
            }
        }
    }
    let _ = unsafe { keymap_hold_opt(mb, false, err) };
    let _ = unsafe { keymap_hold_opt(ma, false, err) };
    if ret_st == SiftStatus::Ok && !read.is_null() {
        let mut ma_u = F2ScopeArgs::default();
        ma_u.u[0] = 5;
        ma_u.p[0] = unsafe { (&raw mut (*read).mem).cast() };
        let _ = unsafe { pg_a(11, &mut ma_u, err) };
    }
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 3;
    ea.p[0] = scan.as_mut_ptr().cast();
    let _ = unsafe { pg_b(38, &mut ea, err) };
    unsafe {
        sift_pg_w4_index_close_nolock(ix);
        *out_io = out;
    }
    ret_st
}

pub(crate) unsafe fn sift_pg_w5b_probe_keys(
    rel: *mut c_void,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    ma: *mut c_void,
    mb: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    pairs: *mut ScopeSpool,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    mem: *mut c_void,
    batch: bool,
    visits_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pr = match unsafe { ProberState::init(rel, ix, a_att, b_att, ma, mb, snap, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut st = SiftStatus::Ok;
    if batch && nkeys > 1 {
        let mut vals = [0usize; 512];
        let mut sk = pr.sk;
        let mut off = 0u32;
        while off < nkeys && st == SiftStatus::Ok {
            let cnt = (nkeys - off).min(512) as usize;
            let mut built = 0usize;
            for i in 0..cnt {
                match unsafe {
                    ixscan_key_datum(pr.b.typid, pr.mb, *keys.add(off as usize + i), err)
                } {
                    Ok(d) => {
                        vals[i] = d as usize;
                        built += 1;
                    }
                    Err(e) => {
                        st = e;
                        break;
                    }
                }
            }
            let mut arr: *mut c_void = ptr::null_mut();
            if st == SiftStatus::Ok {
                let mut aa = F2ScopeArgs::default();
                aa.u[0] = 5;
                aa.p[0] = sk.as_mut_ptr().cast();
                aa.p[1] = vals.as_mut_ptr().cast();
                aa.u[1] = u64::from(pr.b.typid);
                aa.u[2] = u64::from(pr.b.byval);
                aa.i[0] = built as i64;
                aa.i[1] = i64::from(pr.b.len);
                aa.i[2] = i64::from(pr.b.align);
                st = unsafe { pg_b(38, &mut aa, err) };
                arr = aa.p[2];
            }
            if st == SiftStatus::Ok {
                let mut ra = F2ScopeArgs::default();
                ra.u[0] = 1;
                ra.p[0] = pr.scan.as_mut_ptr().cast();
                ra.p[1] = sk.as_mut_ptr().cast();
                st = unsafe { pg_b(38, &mut ra, err) };
            }
            while st == SiftStatus::Ok {
                let row = match unsafe { ixscan_next_row(pr.scan.as_mut_ptr().cast(), err) } {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(e) => {
                        st = e;
                        break;
                    }
                };
                st = unsafe { sift_host_check_interrupts(err) };
                if st != SiftStatus::Ok {
                    break;
                }
                pr.visits += 1;
                let (x, na, y, nb) = row;
                if !na && !nb {
                    let key = match unsafe { ixscan_key_code(pr.b.typid, pr.mb, y, err) } {
                        Ok(v) => v,
                        Err(e) => {
                            st = e;
                            break;
                        }
                    };
                    let code = match unsafe { ixscan_key_code(pr.a.typid, pr.ma, x, err) } {
                        Ok(v) => v,
                        Err(e) => {
                            st = e;
                            break;
                        }
                    };
                    if unsafe { filter_allows(filter, nfilter, code) } {
                        let (k0, k1) = if reverse { (key, code) } else { (code, key) };
                        st = unsafe {
                            host_try_copy(
                                || {
                                    super::super::scope_cow_api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                },
                                err,
                            )
                        };
                    }
                }
            }
            if !arr.is_null() {
                unsafe { sift_host_free(arr) };
            }
            if !pr.b.byval {
                for &v in &vals[..built] {
                    if v != 0 {
                        unsafe { sift_host_free(v as *mut c_void) };
                    }
                }
            }
            off += cnt as u32;
        }
    } else {
        for k in 0..nkeys as usize {
            let key = unsafe { *keys.add(k) };
            st = unsafe {
                pr.probe_key(
                    key,
                    |ky, code, eb| {
                        if filter_allows(filter, nfilter, code) {
                            let (k0, k1) = if reverse { (ky, code) } else { (code, ky) };
                            host_try_copy(
                                || {
                                    super::super::scope_cow_api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                },
                                eb,
                            )
                        } else {
                            SiftStatus::Ok
                        }
                    },
                    err,
                )
            };
            if st != SiftStatus::Ok {
                break;
            }
        }
    }
    if st == SiftStatus::Ok && !mem.is_null() {
        let mut ma_u = F2ScopeArgs::default();
        ma_u.u[0] = 5;
        ma_u.p[0] = mem;
        let _ = unsafe { pg_a(11, &mut ma_u, err) };
    }
    unsafe {
        pr.end(err);
        *visits_out = pr.visits;
    }
    st
}
