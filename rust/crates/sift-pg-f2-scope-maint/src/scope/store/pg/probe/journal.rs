use crate::c::sift_host_free;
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
use sift_abi::{HostRel, HostSnap, SiftErrBuf};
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
    unsafe {
        Phase::ProbeVia.visit();
        let mut pr = ProberState::init(
            via.cast(),
            ix.cast(),
            member_att,
            group_att,
            mm,
            ptr::null_mut(),
            snap,
        )?;
        let res: Result<(), sift_host::SiftError> = (|| {
            let mut cur_grp = 0i64;
            let mut cur_key = 0i64;
            let mut more = false;
            sift_pg_base::guard::call_host(|err| {
                host_try_copy(err, || {
                    crate::scope::store::cow::api::sift_scope_spool_sort(groups);
                    more = crate::scope::store::cow::api::sift_scope_spool_next(
                        &mut *groups,
                        &mut cur_grp,
                        &mut cur_key,
                    );
                })
            })?;
            let mut end = 0u64;
            let mut grp_run = sift_f2_cube::pcontrib_order::ViaGroupRun::new();
            while more {
                let g = cur_grp;
                Phase::NextGroup.visit();
                let start = end;
                grp_run.reset();
                while more && cur_grp == g {
                    sift_pg_base::pg::error::check_interrupts()?;
                    grp_run.push_sorted(cur_key);
                    end += 1;
                    sift_pg_base::guard::call_host(|err| {
                        host_try_copy(err, || {
                            more = crate::scope::store::cow::api::sift_scope_spool_next(
                                &mut *groups,
                                &mut cur_grp,
                                &mut cur_key,
                            );
                        })
                    })?;
                }
                let has_more = more;
                pr.probe_key(g, |_grp, code| {
                    if !filter_allows(filter, nfilter, code) {
                        return Ok(());
                    }
                    Phase::EmitKeys.visit();
                    if let Some(ents) = grp_run.materialized_ents() {
                        for chunk in ents.chunks(256) {
                            sift_pg_base::pg::error::check_interrupts()?;
                            sift_pg_base::guard::call_host(|err| {
                                host_try_copy(err, || {
                                    for &sk in chunk {
                                        let (k0, k1) =
                                            if reverse { (sk, code) } else { (code, sk) };
                                        crate::scope::store::cow::api::sift_scope_spool_put(
                                            pairs, k0, k1,
                                        );
                                    }
                                })
                            })?;
                        }
                        return Ok(());
                    }
                    sift_pg_base::guard::call_host(|err| {
                        host_try_copy(err, || {
                            crate::scope::store::cow::api::sift_scope_spool_seek(
                                &mut *groups,
                                start,
                            );
                        })
                    })?;
                    let mut prev = 0i64;
                    for i in start..end {
                        sift_pg_base::pg::error::check_interrupts()?;
                        let mut sg = 0i64;
                        let mut sk = 0i64;
                        let mut ok = false;
                        sift_pg_base::guard::call_host(|err| {
                            host_try_copy(err, || {
                                ok = crate::scope::store::cow::api::sift_scope_spool_next(
                                    &mut *groups,
                                    &mut sg,
                                    &mut sk,
                                );
                            })
                        })?;
                        if !ok {
                            return crate::scope::store::pg::phase_stats::sift_pg_invariant_fail(
                                c"short scope group run".as_ptr(),
                            );
                        }
                        if i == start || sk != prev {
                            let (k0, k1) = if reverse { (sk, code) } else { (code, sk) };
                            sift_pg_base::guard::call_host(|err| {
                                host_try_copy(err, || {
                                    crate::scope::store::cow::api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                })
                            })?;
                        }
                        prev = sk;
                    }
                    if has_more {
                        sift_pg_base::guard::call_host(|err| {
                            host_try_copy(err, || {
                                crate::scope::store::cow::api::sift_scope_spool_seek(
                                    &mut *groups,
                                    end + 1,
                                );
                            })
                        })?;
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })();
        pr.end();
        *visits_out = pr.visits;
        res
    }
}
pub unsafe extern "C" fn sift_rs_f2b_journal_row_cb(
    arg: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        let j = &mut *arg.cast::<JournalCtx>();
        let mut ta_u1: u64 = 0;
        pg_global::call(|eb| {
            crate::scope::store::pg::storage::sift_f2s_pg_conn_pred_test(
                (&raw mut j.pred).cast(),
                slot.cast(),
                &raw mut ta_u1,
                eb,
            )
        });
        if ta_u1 == 0 {
            return true;
        }
        let mut ga_u1: u64 = 0;
        let mut ga_u2: u64 = 0;
        let mut ga_u3: u64 = 0;
        let mut ga_u4: u64 = 0;
        let mut ga_u5: u64 = 0;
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
        });
        if ga_u3 != 0 {
            return true;
        }
        let mut ca = 0i64;
        let mut cb = 0i64;
        pg_global::result(|| {
            ca = ixscan_key_code(ga_u4 as u32, j.ma, ga_u1)?;
            cb = ixscan_key_code(ga_u5 as u32, j.mb, ga_u2)?;
            Ok(())
        });
        j.visits += 1;
        if !filter_allows(j.filter, j.nfilter, cb) {
            return true;
        }
        let (k0, k1) = if j.reverse { (cb, ca) } else { (ca, cb) };
        crate::scope::store::cow::api::sift_scope_spool_put(j.out, k0, k1);
        true
    }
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
    unsafe { keymap_hold_opt(ma, true) }?;
    if let Err(e) = unsafe { keymap_hold_opt(mb, true) } {
        let _ = unsafe { keymap_hold_opt(ma, false) };
        return Err(e);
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
    let res = sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_conn_probe_begin_on(
            i64::from(probe_att),
            rel.cast(),
            snap,
            codec.cast(),
            (&raw mut ctx.pred).cast(),
            keys.cast(),
            (&raw mut ctx).cast(),
            u64::from(journal),
            u64::from(btree),
            u64::from(n),
            err,
        )
    });
    let _ = unsafe { keymap_hold_opt(mb, false) };
    let _ = unsafe { keymap_hold_opt(ma, false) };
    *visits_out = ctx.visits;
    res
}
pub(crate) unsafe fn sift_pg_ed_one_hop_scan(
    p_ptr: *mut CScopeParts,
    obj: *const SiftScopePairMapC,
    out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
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
            crate::scope::store::pg::probe::open_pair_rel_and_bt(p.heap, ow.cast(), sc.spec)?;
        let ma = rel_attr_meta(prel.cast(), att_a);
        let ka = rel_attr_meta(prel.cast(), att_b);
        let mut inda_p1 = core::ptr::null_mut();
        let nkey = crate::scope::store::pg::reads::sift_f2s_pg_rel_indkey_find(
            ix.cast(),
            &raw mut inda_p1,
        ) as i32;
        let vals = inda_p1.cast::<i16>();
        let find_att = |att: i16| -> i16 {
            let vals_s = sift_pg_base::guard::opt_slice(vals, nkey.max(0) as usize);
            for i in 0..nkey.max(0) as usize {
                if vals_s[i] == att {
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
            return crate::scope::store::pg::phase_stats::sift_pg_invariant_fail(
                c"sift: btree missing col".as_ptr(),
            );
        }
        let bm = mp == 1;
        let mm = crate::scope::store::mem_replace::sift_f2s_mem_map(sc.mem.cast());
        if let Err(e) = keymap_hold_opt(mm, true) {
            sift_pg_w4_index_close_nolock(ix.cast());
            sift_pg_w4_table_close_nolock(prel.cast());
            return Err(e);
        }
        if let Err(e) = keymap_hold_opt(p.km, true) {
            let _ = keymap_hold_opt(mm, false);
            sift_pg_w4_index_close_nolock(ix.cast());
            sift_pg_w4_table_close_nolock(prel.cast());
            return Err(e);
        }
        let mut scan = [0u64; 10];
        let mut sk = [[0u64; 9]; 2]; // ScanKeyData (72 bytes each)
        let msk_idx = usize::from(!bm);
        let ksk_idx = usize::from(bm);
        let mut nw = Vec::<SiftScopeMemberKeyC>::new();
        let res: Result<(), sift_host::SiftError> = (|| {
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
                    if bm { 1 } else { 2 },
                    i64::from(att_a),
                    i64::from(att_b),
                    scan.as_mut_ptr().cast(),
                    prel.cast(),
                    ix.cast(),
                    p.snap,
                    err,
                )
            })?;
            let init_skey = |sk_ptr: *mut c_void, pos: i16, meta: AttrMeta| {
                sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_scope_key_eq_init(
                        i64::from(pos),
                        sk_ptr.cast(),
                        u64::from(meta.typid),
                        u64::from(meta.collation),
                        0,
                        err,
                    )
                })
            };
            let set_skey_id = |sk_ptr: *mut c_void,
                               typid: u32,
                               km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
                               id: i64|
             -> Result<u64, sift_host::SiftError> {
                let d = ixscan_key_datum(typid, km, id)?;
                let mut ign = SiftErrBuf::default();
                let _ = crate::scope::store::pg::storage::sift_f2s_pg_probe_key(
                    sk_ptr.cast(),
                    d,
                    &mut ign,
                );
                Ok(d)
            };
            init_skey(sk[msk_idx].as_mut_ptr().cast(), mp, ma)?;
            init_skey(sk[ksk_idx].as_mut_ptr().cast(), kp, ka)?;
            let pair_changed_s =
                sift_pg_base::guard::opt_slice(p.pair_changed, p.npair_changed as usize);
            for i in 0..p.npair_changed as usize {
                sift_pg_base::pg::error::check_interrupts()?;
                let m = pair_changed_s[i];
                let md = set_skey_id(sk[msk_idx].as_mut_ptr().cast(), ma.typid, mm, m)?;
                let item_res: Result<(), sift_host::SiftError> = (|| {
                    if bm {
                        sift_pg_base::guard::call_host(|err| {
                            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                                scan.as_mut_ptr().cast(),
                                sk.as_mut_ptr().cast(),
                                err,
                            )
                        })?;
                        while let Some((_, _, y, ny)) =
                            crate::scope::store::pg::probe::ixscan::ixscan_next_checked(
                                scan.as_mut_ptr().cast(),
                            )?
                        {
                            if !ny {
                                let k = ixscan_key_code(ka.typid, p.km, y)?;
                                if filter_allows(p.fkeys, p.nfkeys, k) {
                                    nw.push(SiftScopeMemberKeyC { member: m, key: k });
                                }
                            }
                        }
                    } else {
                        for &fk in sift_pg_base::guard::opt_slice(p.fkeys, p.nfkeys as usize) {
                            let kd =
                                set_skey_id(sk[ksk_idx].as_mut_ptr().cast(), ka.typid, p.km, fk)?;
                            let fk_res: Result<(), sift_host::SiftError> = (|| {
                                sift_pg_base::guard::call_host(|err| {
                                    crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                                        scan.as_mut_ptr().cast(),
                                        sk.as_mut_ptr().cast(),
                                        err,
                                    )
                                })?;
                                if ixscan_next_row(scan.as_mut_ptr().cast())?.is_some() {
                                    nw.push(SiftScopeMemberKeyC { member: m, key: fk });
                                }
                                Ok(())
                            })(
                            );
                            if !ka.byval && kd != 0 {
                                sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                                    kd as usize,
                                ));
                            }
                            fk_res?;
                        }
                    }
                    Ok(())
                })();
                if !ma.byval && md != 0 {
                    sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(md as usize));
                }
                item_res?;
            }
            Ok(())
        })();
        let mut ign = SiftErrBuf::default();
        let _ = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
            scan.as_mut_ptr().cast(),
            &mut ign,
        );
        let _ = keymap_hold_opt(p.km, false);
        let _ = keymap_hold_opt(mm, false);
        sift_pg_w4_index_close_nolock(ix.cast());
        sift_pg_w4_table_close_nolock(prel.cast());
        res?;
        sift_host::sort::sort_unstable_by_key(&mut nw[..], |x| (x.member, x.key));
        nw.dedup_by_key(|x| (x.member, x.key));
        let dummy_mk = SiftScopeMemberKeyC { member: 0, key: 0 };
        let nw_ptr = if nw.is_empty() {
            &raw const dummy_mk
        } else {
            nw.as_ptr()
        };
        let u = nw.len() as u32;
        let ret = sift_pg_base::guard::call_host(|err| {
            host_try_copy(err, || {
                *out = crate::f2::cube::api_io::sift_spm_patched(
                    obj,
                    p.pair_changed,
                    p.npair_changed,
                    nw_ptr,
                    u,
                )
            })
        });
        drop(nw);
        ret
    }
}
