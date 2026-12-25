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

pub(crate) unsafe fn sift_pg_w5b_probe_via(
    via: *mut c_void,
    ix: *mut c_void,
    group_att: i16,
    member_att: i16,
    mm: *mut c_void,
    snap: *mut c_void,
    groups: *mut ScopeSpool,
    pairs: *mut ScopeSpool,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    visits_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_w5b(4) };
    let mut pr = match unsafe {
        ProberState::init(
            via,
            ix,
            member_att,
            group_att,
            mm,
            ptr::null_mut(),
            snap,
            err,
        )
    } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut cur_grp = 0i64;
    let mut cur_key = 0i64;
    let mut more = false;
    let mut st = unsafe {
        host_try_copy(
            || {
                super::super::scope_cow_api::sift_scope_spool_sort(groups);
                more = super::super::scope_cow_api::sift_scope_spool_next(
                    groups,
                    &mut cur_grp,
                    &mut cur_key,
                );
            },
            err,
        )
    };
    let mut end = 0u64;
    while st == SiftStatus::Ok && more {
        let g = cur_grp;
        unsafe { sift_pg_phase_visit_w5b(1) };
        let start = end;
        while st == SiftStatus::Ok && more && cur_grp == g {
            st = unsafe { sift_host_check_interrupts(err) };
            if st != SiftStatus::Ok {
                break;
            }
            end += 1;
            st = unsafe {
                host_try_copy(
                    || {
                        more = super::super::scope_cow_api::sift_scope_spool_next(
                            groups,
                            &mut cur_grp,
                            &mut cur_key,
                        );
                    },
                    err,
                )
            };
        }
        if st != SiftStatus::Ok {
            break;
        }
        let has_more = more;
        st = unsafe {
            pr.probe_key(
                g,
                |_grp, code, eb| {
                    if !filter_allows(filter, nfilter, code) {
                        return SiftStatus::Ok;
                    }
                    sift_pg_phase_visit_w5b(2);
                    let st_sk = host_try_copy(
                        || {
                            super::super::scope_cow_api::sift_scope_spool_seek(groups, start);
                        },
                        eb,
                    );
                    if st_sk != SiftStatus::Ok {
                        return st_sk;
                    }
                    let mut prev = 0i64;
                    for i in start..end {
                        let st_i = sift_host_check_interrupts(eb);
                        if st_i != SiftStatus::Ok {
                            return st_i;
                        }
                        let mut sg = 0i64;
                        let mut sk = 0i64;
                        let mut ok = false;
                        let st_n = host_try_copy(
                            || {
                                ok = super::super::scope_cow_api::sift_scope_spool_next(
                                    groups, &mut sg, &mut sk,
                                );
                            },
                            eb,
                        );
                        if st_n != SiftStatus::Ok {
                            return st_n;
                        }
                        if !ok {
                            return super::leaves_a::sift_pg_invariant_fail(
                                c"short scope group run".as_ptr(),
                                eb,
                            );
                        }
                        if i == start || sk != prev {
                            let (k0, k1) = if reverse { (sk, code) } else { (code, sk) };
                            let st_p = host_try_copy(
                                || {
                                    super::super::scope_cow_api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                },
                                eb,
                            );
                            if st_p != SiftStatus::Ok {
                                return st_p;
                            }
                        }
                        prev = sk;
                    }
                    if has_more {
                        return host_try_copy(
                            || {
                                super::super::scope_cow_api::sift_scope_spool_seek(groups, end + 1);
                            },
                            eb,
                        );
                    }
                    SiftStatus::Ok
                },
                err,
            )
        };
    }
    unsafe {
        pr.end(err);
        *visits_out = pr.visits;
    }
    st
}

/// Callback invoked from `sift_conn_probe_keys` (`f2_scope_pg_b.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_journal_row_cb(arg: *mut c_void, slot: *mut c_void) -> bool {
    let j = unsafe { &mut *arg.cast::<JournalCtx>() };
    let mut ta = F2ScopeArgs::default();
    ta.u[0] = 1;
    ta.p[0] = (&raw mut j.pred).cast();
    ta.p[1] = slot;
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| pg_b(39, &mut ta, eb)) };
    if ta.u[1] == 0 {
        return true;
    }
    let mut ga = F2ScopeArgs::default();
    ga.u[0] = 2;
    ga.p[0] = slot;
    ga.i[0] = i64::from(j.att_a);
    ga.i[1] = i64::from(j.att_b);
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| pg_b(39, &mut ga, eb)) };
    if ga.u[3] != 0 {
        return true;
    }
    let mut ca = 0i64;
    let mut cb = 0i64;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            match ixscan_key_code(ga.u[4] as u32, j.ma, ga.u[1], eb) {
                Ok(v) => {
                    ca = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            match ixscan_key_code(ga.u[5] as u32, j.mb, ga.u[2], eb) {
                Ok(v) => {
                    cb = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    j.visits += 1;
    if !unsafe { filter_allows(j.filter, j.nfilter, cb) } {
        return true;
    }
    let (k0, k1) = if j.reverse { (cb, ca) } else { (ca, cb) };
    unsafe { super::super::scope_cow_api::sift_scope_spool_put(j.out, k0, k1) };
    true
}

pub(crate) unsafe fn sift_pg_w5b_journal_probe(
    rel: *mut c_void,
    journal: u32,
    btree: u32,
    att_a: i16,
    att_b: i16,
    probe_att: i16,
    ma: *mut c_void,
    mb: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    n: u32,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    out: *mut ScopeSpool,
    visits_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st1 = unsafe { keymap_hold_opt(ma, true, err) };
    if st1 != SiftStatus::Ok {
        return st1;
    }
    let st2 = unsafe { keymap_hold_opt(mb, true, err) };
    if st2 != SiftStatus::Ok {
        let _ = unsafe { keymap_hold_opt(ma, false, err) };
        return st2;
    }
    let mut ctx = JournalCtx {
        pred: [ptr::null_mut(); 2],
        att_a,
        att_b,
        ma,
        mb,
        filter,
        nfilter,
        reverse,
        out,
        visits: 0,
    };
    let codec = if probe_att == att_a && !ma.is_null() {
        ma
    } else if probe_att == att_b && !mb.is_null() {
        mb
    } else {
        ptr::null_mut()
    };
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = snap;
    a.p[2] = codec;
    a.p[3] = (&raw mut ctx.pred).cast();
    a.p[4] = keys.cast_mut().cast();
    a.p[5] = (&raw mut ctx).cast();
    a.u[1] = u64::from(journal);
    a.u[2] = u64::from(btree);
    a.u[3] = u64::from(n);
    a.i[0] = i64::from(probe_att);
    let st = unsafe { pg_b(39, &mut a, err) };
    let _ = unsafe { keymap_hold_opt(mb, false, err) };
    let _ = unsafe { keymap_hold_opt(ma, false, err) };
    unsafe { *visits_out = ctx.visits };
    st
}

pub(crate) unsafe fn sift_pg_ed_one_hop_scan(
    p_ptr: *mut c_void,
    obj: *const SiftScopePairMapC,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let ow = if sc.owner.is_null() { p.rel } else { sc.owner };
    let (prel, ix, att_a, att_b) =
        match unsafe { super::probe_ops::open_pair_rel_and_bt(p.heap, ow, sc.spec, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let ma = unsafe { rel_attr_meta(prel, att_a) };
    let ka = unsafe { rel_attr_meta(prel, att_b) };
    let mut inda = F2ScopeArgs::default();
    inda.u[0] = 14;
    inda.p[0] = ix;
    let nkey = unsafe { pg_q(20, &mut inda) as i32 };
    let vals = inda.p[1].cast::<i16>();
    let find_att = |att: i16| -> i16 {
        for i in 0..nkey.max(0) as usize {
            if unsafe { *vals.add(i) } == att {
                return (i + 1) as i16;
            }
        }
        0
    };
    let mp = find_att(att_a);
    let kp = find_att(att_b);
    if mp == 0 || kp == 0 {
        unsafe {
            sift_pg_w4_index_close_nolock(ix);
            sift_pg_w4_table_close_nolock(prel);
        }
        return unsafe {
            super::leaves_a::sift_pg_invariant_fail(c"sift: btree missing col".as_ptr(), err)
        };
    }
    let bm = mp == 1;
    let mm = unsafe { super::super::mem_replace::sift_f2s_mem_map(sc.mem.cast()) };
    let st_h1 = unsafe { keymap_hold_opt(mm, true, err) };
    if st_h1 != SiftStatus::Ok {
        unsafe {
            sift_pg_w4_index_close_nolock(ix);
            sift_pg_w4_table_close_nolock(prel);
        }
        return st_h1;
    }
    let st_h2 = unsafe { keymap_hold_opt(p.km, true, err) };
    if st_h2 != SiftStatus::Ok {
        let _ = unsafe { keymap_hold_opt(mm, false, err) };
        unsafe {
            sift_pg_w4_index_close_nolock(ix);
            sift_pg_w4_table_close_nolock(prel);
        }
        return st_h2;
    }
    let mut scan = [0u64; 10];
    let mut sk = [[0u64; 9]; 2]; // ScanKeyData (72 bytes each)
    let msk_idx = usize::from(!bm);
    let ksk_idx = usize::from(bm);
    let mut ia = F2ScopeArgs::default();
    ia.p[0] = scan.as_mut_ptr().cast();
    ia.p[1] = prel;
    ia.p[2] = ix;
    ia.p[3] = p.snap;
    ia.i[0] = if bm { 1 } else { 2 };
    ia.i[1] = i64::from(att_a);
    ia.i[2] = i64::from(att_b);
    let mut ret_st = unsafe { pg_b(38, &mut ia, err) };
    let init_skey = |sk_ptr: *mut c_void, pos: i16, meta: AttrMeta, err: *mut SiftErrBuf| {
        let mut s = F2ScopeArgs::default();
        s.u[0] = 4;
        s.p[0] = sk_ptr;
        s.i[0] = i64::from(pos);
        s.u[1] = u64::from(meta.typid);
        s.u[2] = u64::from(meta.collation);
        unsafe { pg_b(38, &mut s, err) }
    };
    let set_skey_id = |sk_ptr: *mut c_void,
                       typid: u32,
                       km: *mut c_void,
                       id: i64,
                       err: *mut SiftErrBuf|
     -> Result<u64, SiftStatus> {
        let d = unsafe { ixscan_key_datum(typid, km, id, err) }?;
        let mut s = F2ScopeArgs::default();
        s.u[0] = 11;
        s.p[0] = sk_ptr;
        s.u[1] = d;
        let _ = unsafe { pg_b(38, &mut s, err) };
        Ok(d)
    };
    if ret_st == SiftStatus::Ok {
        ret_st = init_skey(sk[msk_idx].as_mut_ptr().cast(), mp, ma, err);
    }
    if ret_st == SiftStatus::Ok {
        ret_st = init_skey(sk[ksk_idx].as_mut_ptr().cast(), kp, ka, err);
    }
    let mut nw = Vec::<SiftScopeMemberKeyC>::new();
    for i in 0..p.npair_changed as usize {
        if ret_st != SiftStatus::Ok {
            break;
        }
        ret_st = unsafe { sift_host_check_interrupts(err) };
        if ret_st != SiftStatus::Ok {
            break;
        }
        let m = unsafe { *p.pair_changed.add(i) };
        let md = match set_skey_id(sk[msk_idx].as_mut_ptr().cast(), ma.typid, mm, m, err) {
            Ok(d) => d,
            Err(e) => {
                ret_st = e;
                break;
            }
        };
        if bm {
            ret_st = unsafe {
                super::pg_ixscan_op(1, scan.as_mut_ptr().cast(), sk.as_mut_ptr().cast(), err)
            };
            while ret_st == SiftStatus::Ok {
                let row = match unsafe {
                    super::probe_ops_2::ixscan_next_checked(scan.as_mut_ptr().cast(), err)
                } {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(e) => {
                        ret_st = e;
                        break;
                    }
                };
                let (_, _, y, ny) = row;
                if !ny {
                    match unsafe { ixscan_key_code(ka.typid, p.km, y, err) } {
                        Ok(k) => {
                            if unsafe { filter_allows(p.fkeys, p.nfkeys, k) } {
                                nw.push(SiftScopeMemberKeyC { member: m, key: k });
                            }
                        }
                        Err(e) => {
                            ret_st = e;
                            break;
                        }
                    }
                }
            }
        } else {
            for k_idx in 0..p.nfkeys as usize {
                let fk = unsafe { *p.fkeys.add(k_idx) };
                let kd = match set_skey_id(sk[ksk_idx].as_mut_ptr().cast(), ka.typid, p.km, fk, err)
                {
                    Ok(d) => d,
                    Err(e) => {
                        ret_st = e;
                        break;
                    }
                };
                ret_st = unsafe {
                    super::pg_ixscan_op(1, scan.as_mut_ptr().cast(), sk.as_mut_ptr().cast(), err)
                };
                if ret_st == SiftStatus::Ok {
                    match unsafe { ixscan_next_row(scan.as_mut_ptr().cast(), err) } {
                        Ok(Some(_)) => nw.push(SiftScopeMemberKeyC { member: m, key: fk }),
                        Ok(None) => {}
                        Err(e) => ret_st = e,
                    }
                }
                if !ka.byval && kd != 0 {
                    unsafe { sift_host_free(kd as usize as *mut c_void) };
                }
                if ret_st != SiftStatus::Ok {
                    break;
                }
            }
        }
        if !ma.byval && md != 0 {
            unsafe { sift_host_free(md as usize as *mut c_void) };
        }
    }
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 3;
    ea.p[0] = scan.as_mut_ptr().cast();
    let _ = unsafe { pg_b(38, &mut ea, err) };
    let _ = unsafe { keymap_hold_opt(p.km, false, err) };
    let _ = unsafe { keymap_hold_opt(mm, false, err) };
    unsafe {
        sift_pg_w4_index_close_nolock(ix);
        sift_pg_w4_table_close_nolock(prel);
    }
    if ret_st != SiftStatus::Ok {
        return ret_st;
    }
    nw.sort_unstable_by_key(|x| (x.member, x.key));
    nw.dedup_by_key(|x| (x.member, x.key));
    let dummy_mk = SiftScopeMemberKeyC { member: 0, key: 0 };
    let nw_ptr = if nw.is_empty() {
        &raw const dummy_mk
    } else {
        nw.as_ptr()
    };
    let u = nw.len() as u32;
    let st_p = unsafe {
        host_try_copy(
            || {
                *out = crate::f2a_cube_ffi::api_io::sift_spm_patched(
                    obj,
                    p.pair_changed,
                    p.npair_changed,
                    nw_ptr,
                    u,
                );
            },
            err,
        )
    };
    drop(nw);
    st_p
}
