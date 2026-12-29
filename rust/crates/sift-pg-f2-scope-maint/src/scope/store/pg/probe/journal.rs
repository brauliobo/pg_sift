use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::f2::cube::abi::{SiftScopeMemberKeyC, SiftScopePairMapC};
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::phase_stats::{
    sift_pg_w4_index_close_nolock, sift_pg_w4_table_close_nolock,
};
use crate::scope::store::pg::probe::*;
use crate::scope::store::spool::ScopeSpool;
use crate::scope::store::structs::CScopeParts;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn sift_pg_w5b_probe_via(
    via: *mut c_void,
    ix: *mut c_void,
    group_att: i16,
    member_att: i16,
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut HostSnap,
    groups: *mut ScopeSpool,
    pairs: *mut ScopeSpool,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    visits_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::ProbeVia.visit();
        let mut pr = match ProberState::init(
            via.cast(),
            ix.cast(),
            member_att,
            group_att,
            mm,
            ptr::null_mut(),
            snap,
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let mut cur_grp = 0i64;
        let mut cur_key = 0i64;
        let mut more = false;
        let mut st = host_try_copy(err, || {
            crate::scope::store::cow::api::sift_scope_spool_sort(groups);
            more = crate::scope::store::cow::api::sift_scope_spool_next(
                &mut *groups,
                &mut cur_grp,
                &mut cur_key,
            );
        });
        let mut end = 0u64;
        let mut grp_run = sift_f2_cube::pcontrib_order::ViaGroupRun::new();
        while st == SiftStatus::Ok && more {
            let g = cur_grp;
            Phase::NextGroup.visit();
            let start = end;
            grp_run.reset();
            while st == SiftStatus::Ok && more && cur_grp == g {
                st = sift_host_check_interrupts(err);
                if st != SiftStatus::Ok {
                    break;
                }
                grp_run.push_sorted(cur_key);
                end += 1;
                st = host_try_copy(err, || {
                    more = crate::scope::store::cow::api::sift_scope_spool_next(
                        &mut *groups,
                        &mut cur_grp,
                        &mut cur_key,
                    );
                });
            }
            if st != SiftStatus::Ok {
                break;
            }
            let has_more = more;
            st = pr.probe_key(
                g,
                |_grp, code, eb| {
                    if !filter_allows(filter, nfilter, code) {
                        return SiftStatus::Ok;
                    }
                    Phase::EmitKeys.visit();
                    if let Some(ents) = grp_run.materialized_ents() {
                        for chunk in ents.chunks(256) {
                            crate::try_status!(sift_host_check_interrupts(eb));
                            crate::try_status!(host_try_copy(eb, || {
                                for &sk in chunk {
                                    let (k0, k1) = if reverse { (sk, code) } else { (code, sk) };
                                    crate::scope::store::cow::api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                }
                            }));
                        }
                        return SiftStatus::Ok;
                    }
                    crate::try_status!(host_try_copy(eb, || {
                        crate::scope::store::cow::api::sift_scope_spool_seek(&mut *groups, start);
                    }));
                    let mut prev = 0i64;
                    for i in start..end {
                        crate::try_status!(sift_host_check_interrupts(eb));
                        let mut sg = 0i64;
                        let mut sk = 0i64;
                        let mut ok = false;
                        crate::try_status!(host_try_copy(eb, || {
                            ok = crate::scope::store::cow::api::sift_scope_spool_next(
                                &mut *groups,
                                &mut sg,
                                &mut sk,
                            );
                        }));
                        if !ok {
                            return crate::status_of(
                                eb,
                                crate::scope::store::pg::phase_stats::sift_pg_invariant_fail(
                                    c"short scope group run".as_ptr(),
                                ),
                            );
                        }
                        if i == start || sk != prev {
                            let (k0, k1) = if reverse { (sk, code) } else { (code, sk) };
                            crate::try_status!(host_try_copy(eb, || {
                                crate::scope::store::cow::api::sift_scope_spool_put(pairs, k0, k1);
                            }));
                        }
                        prev = sk;
                    }
                    if has_more {
                        return host_try_copy(eb, || {
                            crate::scope::store::cow::api::sift_scope_spool_seek(
                                &mut *groups,
                                end + 1,
                            );
                        });
                    }
                    SiftStatus::Ok
                },
                err,
            );
        }
        pr.end(err);
        *visits_out = pr.visits;
        st
    })
}
pub unsafe extern "C" fn sift_rs_f2b_journal_row_cb(
    arg: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    let j = unsafe { &mut *arg.cast::<JournalCtx>() };
    let mut ta_u1: u64 = 0;
    unsafe {
        pg_global::call(|eb| {
            crate::scope::store::pg::storage::sift_f2s_pg_conn_pred_test(
                (&raw mut j.pred).cast(),
                slot.cast(),
                &raw mut ta_u1,
                eb,
            )
        })
    };
    if ta_u1 == 0 {
        return true;
    }
    let mut ga_u1: u64 = 0;
    let mut ga_u2: u64 = 0;
    let mut ga_u3: u64 = 0;
    let mut ga_u4: u64 = 0;
    let mut ga_u5: u64 = 0;
    unsafe {
        pg_global::call(|eb| {
            crate::scope::store::pg::storage::sift_f2s_pg_slot_getattr(
                i64::from(j.att_a),
                i64::from(j.att_b),
                slot.cast(),
                &raw mut ga_u1,
                &raw mut ga_u2,
                &raw mut ga_u3,
                &raw mut ga_u4,
                &raw mut ga_u5,
                eb,
            )
        })
    };
    if ga_u3 != 0 {
        return true;
    }
    let mut ca = 0i64;
    let mut cb = 0i64;
    unsafe {
        pg_global::call(|eb| match ixscan_key_code(ga_u4 as u32, j.ma, ga_u1, eb) {
            Ok(v) => {
                ca = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
        pg_global::call(|eb| match ixscan_key_code(ga_u5 as u32, j.mb, ga_u2, eb) {
            Ok(v) => {
                cb = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    j.visits += 1;
    if !unsafe { filter_allows(j.filter, j.nfilter, cb) } {
        return true;
    }
    let (k0, k1) = if j.reverse { (cb, ca) } else { (ca, cb) };
    unsafe { crate::scope::store::cow::api::sift_scope_spool_put(j.out, k0, k1) };
    true
}
pub(crate) unsafe fn sift_pg_w5b_journal_probe(
    rel: *mut HostRel,
    journal: u32,
    btree: u32,
    att_a: i16,
    att_b: i16,
    probe_att: i16,
    ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut HostSnap,
    keys: *const i64,
    n: u32,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    out: *mut ScopeSpool,
    visits_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        crate::try_status!(unsafe { crate::status_of(err, keymap_hold_opt(ma, true)) });
        let st2 = unsafe { crate::status_of(err, keymap_hold_opt(mb, true)) };
        if st2 != SiftStatus::Ok {
            let _ = unsafe { keymap_hold_opt(ma, false) };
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
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_conn_probe_begin_on(
                i64::from(probe_att),
                rel.cast(),
                snap,
                codec.cast(),
                (&raw mut ctx.pred).cast(),
                keys.cast_mut().cast(),
                (&raw mut ctx).cast(),
                u64::from(journal),
                u64::from(btree),
                u64::from(n),
                err,
            )
        };
        let _ = unsafe { keymap_hold_opt(mb, false) };
        let _ = unsafe { keymap_hold_opt(ma, false) };
        *visits_out = ctx.visits;
        st
    })
}
pub(crate) unsafe fn sift_pg_ed_one_hop_scan(
    p_ptr: *mut CScopeParts,
    obj: *const SiftScopePairMapC,
    out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        unsafe {
            *out = ptr::null_mut();
            let p = &*p_ptr;
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let ow = if sc.owner.is_null() {
                p.rel
            } else {
                sc.owner.cast()
            };
            let (prel, ix, att_a, att_b) =
                match crate::scope::store::pg::probe::open_pair_rel_and_bt(
                    p.heap,
                    ow.cast(),
                    sc.spec,
                )
                .map_err(|e| crate::status_of(&mut *err, Err(e)))
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let ma = rel_attr_meta(prel.cast(), att_a);
            let ka = rel_attr_meta(prel.cast(), att_b);
            let mut inda_p1 = core::ptr::null_mut();
            let nkey = crate::scope::store::pg::reads::sift_f2s_pg_rel_indkey_find(
                ix.cast(),
                &raw mut inda_p1,
            ) as i32;
            let vals = inda_p1.cast::<i16>();
            let find_att = |att: i16| -> i16 {
                for i in 0..nkey.max(0) as usize {
                    if *vals.add(i) == att {
                        return (i + 1) as i16;
                    }
                }
                0
            };
            let mp = find_att(att_a);
            let kp = find_att(att_b);
            if mp == 0 || kp == 0 {
                sift_pg_w4_index_close_nolock(ix.cast());
                sift_pg_w4_table_close_nolock(prel.cast());
                return crate::status_of(
                    &mut *err,
                    crate::scope::store::pg::phase_stats::sift_pg_invariant_fail(
                        c"sift: btree missing col".as_ptr(),
                    ),
                );
            }
            let bm = mp == 1;
            let mm = crate::scope::store::mem_replace::sift_f2s_mem_map(sc.mem.cast());
            let st_h1 = crate::status_of(&mut *err, keymap_hold_opt(mm, true));
            if st_h1 != SiftStatus::Ok {
                sift_pg_w4_index_close_nolock(ix.cast());
                sift_pg_w4_table_close_nolock(prel.cast());
                return st_h1;
            }
            let st_h2 = crate::status_of(&mut *err, keymap_hold_opt(p.km, true));
            if st_h2 != SiftStatus::Ok {
                let _ = keymap_hold_opt(mm, false);
                sift_pg_w4_index_close_nolock(ix.cast());
                sift_pg_w4_table_close_nolock(prel.cast());
                return st_h2;
            }
            let mut scan = [0u64; 10];
            let mut sk = [[0u64; 9]; 2]; // ScanKeyData (72 bytes each)
            let msk_idx = usize::from(!bm);
            let ksk_idx = usize::from(bm);
            let mut ret_st = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
                if bm { 1 } else { 2 },
                i64::from(att_a),
                i64::from(att_b),
                scan.as_mut_ptr().cast(),
                prel.cast(),
                ix.cast(),
                p.snap,
                err,
            );
            let init_skey =
                |sk_ptr: *mut c_void, pos: i16, meta: AttrMeta, err: *mut SiftErrBuf| {
                    crate::scope::store::pg::storage::sift_f2s_pg_scope_key_eq_init(
                        i64::from(pos),
                        sk_ptr.cast(),
                        u64::from(meta.typid),
                        u64::from(meta.collation),
                        0,
                        err,
                    )
                };
            let set_skey_id = |sk_ptr: *mut c_void,
                               typid: u32,
                               km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
                               id: i64,
                               err: *mut SiftErrBuf|
             -> Result<u64, SiftStatus> {
                let d = ixscan_key_datum(typid, km, id, &mut *err)?;
                let _ =
                    crate::scope::store::pg::storage::sift_f2s_pg_probe_key(sk_ptr.cast(), d, err);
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
                ret_st = sift_host_check_interrupts(err);
                if ret_st != SiftStatus::Ok {
                    break;
                }
                let m = *p.pair_changed.add(i);
                let md = match set_skey_id(sk[msk_idx].as_mut_ptr().cast(), ma.typid, mm, m, err) {
                    Ok(d) => d,
                    Err(e) => {
                        ret_st = e;
                        break;
                    }
                };
                if bm {
                    ret_st = {
                        crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                            scan.as_mut_ptr().cast(),
                            sk.as_mut_ptr().cast(),
                            err,
                        )
                    };
                    while ret_st == SiftStatus::Ok {
                        let row = match crate::scope::store::pg::probe::ixscan::ixscan_next_checked(
                            scan.as_mut_ptr().cast(),
                            &mut *err,
                        ) {
                            Ok(Some(r)) => r,
                            Ok(None) => break,
                            Err(e) => {
                                ret_st = e;
                                break;
                            }
                        };
                        let (_, _, y, ny) = row;
                        if !ny {
                            match ixscan_key_code(ka.typid, p.km, y, &mut *err) {
                                Ok(k) => {
                                    if filter_allows(p.fkeys, p.nfkeys, k) {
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
                    for &fk in sift_pg_base::guard::opt_slice(p.fkeys, p.nfkeys as usize) {
                        let kd = match set_skey_id(
                            sk[ksk_idx].as_mut_ptr().cast(),
                            ka.typid,
                            p.km,
                            fk,
                            err,
                        ) {
                            Ok(d) => d,
                            Err(e) => {
                                ret_st = e;
                                break;
                            }
                        };
                        ret_st = {
                            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                                scan.as_mut_ptr().cast(),
                                sk.as_mut_ptr().cast(),
                                err,
                            )
                        };
                        if ret_st == SiftStatus::Ok {
                            match ixscan_next_row(scan.as_mut_ptr().cast(), &mut *err) {
                                Ok(Some(_)) => nw.push(SiftScopeMemberKeyC { member: m, key: fk }),
                                Ok(None) => {}
                                Err(e) => ret_st = e,
                            }
                        }
                        if !ka.byval && kd != 0 {
                            sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                                kd as usize,
                            ));
                        }
                        if ret_st != SiftStatus::Ok {
                            break;
                        }
                    }
                }
                if !ma.byval && md != 0 {
                    sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(md as usize));
                }
            }
            let _ = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
                scan.as_mut_ptr().cast(),
                err,
            );
            let _ = keymap_hold_opt(p.km, false);
            let _ = keymap_hold_opt(mm, false);
            sift_pg_w4_index_close_nolock(ix.cast());
            sift_pg_w4_table_close_nolock(prel.cast());
            sift_pg_base::try_status!(ret_st);
            sift_host::sort::sort_unstable_by_key(&mut nw[..], |x| (x.member, x.key));
            nw.dedup_by_key(|x| (x.member, x.key));
            let dummy_mk = SiftScopeMemberKeyC { member: 0, key: 0 };
            let nw_ptr = if nw.is_empty() {
                &raw const dummy_mk
            } else {
                nw.as_ptr()
            };
            let u = nw.len() as u32;
            let st_p = host_try_copy(err, || {
                *out = crate::f2::cube::api_io::sift_spm_patched(
                    obj,
                    p.pair_changed,
                    p.npair_changed,
                    nw_ptr,
                    u,
                )
            });
            drop(nw);
            st_p
        }
    })
}
