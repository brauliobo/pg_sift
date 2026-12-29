use super::hooks_exec2::{sift_rs_f2b_obj_from_meta_flat, sift_rs_f2b_sort_dedup_mkeys};
use super::hot_cache::{
    SiftCacheCounts, register_pin_cache_kind, sift_cache_adopt, sift_cache_commit,
    sift_cache_delete_context,
};
use super::mem_replace::sift_f2s_mem_transient;
use super::pg_leaf::sift_pg_mcxt_switch;
use super::query_rt::sift_pg_over_pairs_array;
use super::route_reader::sift_rs_f2b_i64_in_sorted;
use super::structs::CScopeParts;
use super::v3_rt::{sift_pg_pairs_multiset, sift_pg_v3_load_pairs};
use crate::c::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
use crate::f2::cube::abi::{
    SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeOwnersC, SiftScopePairMapC,
};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at, sift_rs_f2a_spm_next,
    sift_rs_f2a_spm_ordinal_at, sift_rs_f2a_spm_owners, sift_rs_f2a_spm_patched, sift_spm_build,
};
use crate::f2::cube::route::sift_rs_f2a_scope_member_keys;
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::host::{
    sift_pin_cache_bytes, sift_pin_cache_claim, sift_pin_cache_drop, sift_pin_cache_drop_all,
    sift_pin_cache_fill, sift_pin_cache_pin, sift_pin_cache_victim,
};
use crate::scope::store::cfg::hooks::sift_rs_f2b_merge_unique_i64;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::delta::rt::{
    sift_pg_cache_create_cx, sift_pg_cache_room, sift_pg_mcxt_of,
};
use crate::scope::store::pg::{
    sift_pg_ed_one_hop_scan, sift_pg_pck2_overlay_pm, sift_pg_rel_oid, sift_pg_v3_all_pair_edits,
    sift_pg_v3_probe_edited, sift_pg_v3_probe_pairs,
};
use crate::shared::{SiftCacheSlot, SiftPinCache};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
const SIFT_PAIR_RUN_ROWS: u64 = 2048;
#[repr(C)]
struct PairsCacheEntry {
    slot: SiftCacheSlot,
    index: u32,
    relnumber: u32,
    gen_id: u64,
    pm: *mut SiftScopePairMapC,
    keys: *mut i64,
    nkeys: u32,
    _pad0: u32,
    unknown: *mut i64,
    nunknown: u32,
    _pad1: u32,
}
sift_pg_base::from_zeros!(PairsCacheEntry);
struct PairsCacheState {
    slots: Box<[PairsCacheEntry; 16]>,
    pool: Box<SiftPinCache>,
    counts: Box<SiftCacheCounts>,
    registered: bool,
}
sift_pg_base::pg_backend_local! {
    static PAIRS_CACHE: core::cell::RefCell<Option<PairsCacheState>> =
        const { core::cell::RefCell::new(None) };
}
pub(crate) unsafe extern "C" fn pairs_oldest_cb(ctx: *mut c_void) -> u64 {
    unsafe {
        let v = sift_pin_cache_victim(ctx.cast());
        if v.is_null() { 0 } else { (*v).used }
    }
}
pub(crate) unsafe extern "C" fn pairs_evict_one_cb(ctx: *mut c_void) -> bool {
    unsafe {
        let v = sift_pin_cache_victim(ctx.cast());
        if v.is_null() {
            return false;
        }
        sift_pin_cache_drop(ctx.cast(), v);
        true
    }
}
unsafe extern "C" fn pairs_evict_all_cb(ctx: *mut c_void) {
    unsafe { sift_pin_cache_drop_all(ctx) };
}
unsafe extern "C" fn pairs_bytes_cb(ctx: *mut c_void) -> usize {
    unsafe { sift_pin_cache_bytes(ctx) }
}
fn with_pairs_cache<R>(f: impl FnOnce(&mut PairsCacheState) -> R) -> R {
    {
        PAIRS_CACHE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let st = opt.get_or_insert_with(|| {
                let mut slots: Box<[PairsCacheEntry; 16]> = Box::new(FromZeros::new_zeroed());
                let mut pool: Box<SiftPinCache> = Box::new(FromZeros::new_zeroed());
                pool.slots = slots.as_mut_ptr().cast();
                pool.stride = size_of::<PairsCacheEntry>();
                pool.n = 16;
                let counts = Box::new(SiftCacheCounts::default());
                PairsCacheState {
                    slots,
                    pool,
                    counts,
                    registered: false,
                }
            });
            if !st.registered {
                st.registered = true;
                register_pin_cache_kind(
                    c"scope_pairs",
                    Some(pairs_oldest_cb),
                    Some(pairs_evict_one_cb),
                    Some(pairs_evict_all_cb),
                    Some(pairs_bytes_cb),
                    (&raw mut *st.counts).cast(),
                    (&raw mut *st.pool).cast(),
                    None,
                );
            }
            f(st)
        })
    }
}
use crate::host::sift_keymap_transient_n;
/* ---- 1. pairs.c hooks ---- */
unsafe fn patch_with(
    o: *const SiftScopePairMapC,
    ch: *const i64,
    nch: u32,
    nw: &mut [SiftScopeMemberKeyC],
    err: &mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    unsafe {
        let u = sift_rs_f2b_sort_dedup_mkeys(
            opt_slice_mut(nw.as_mut_ptr().cast(), (nw.len() as u32) as usize),
            nw.len() as u32,
        );
        let mut pm = ptr::null_mut();
        let rs = crate::status_of(
            err,
            sift_rs_f2a_spm_patched(o, ch, nch, nw.as_ptr(), u, &mut pm),
        );
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(pm)
        }
    }
}
unsafe fn obj_from_meta(
    p: &CScopeParts,
    live: *const SiftScopePairMapC,
    probed: bool,
    ch: *const i64,
    nch: u32,
    exact: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    unsafe {
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let ow = if sc.owner.is_null() {
            p.rel
        } else {
            sc.owner.cast()
        };
        let ms = sift_pg_pairs_multiset(ow.cast(), sc.spec.cast());
        *exact = false;
        if nch == 0 {
            *exact = true;
            return Ok(live.cast_mut());
        }
        if live.is_null() || p.meta.is_null() {
            return Ok(live.cast_mut());
        }
        let (lv, mt) = (&*live, &*p.meta);
        if !lv.base.is_null()
            || !lv.probe.is_null()
            || (mt.pair_ckpt_v2.len == 0 && mt.member_keys.len == 0)
            || (ms && !sift_scope_member_keys_exact(p.meta))
        {
            return Ok(live.cast_mut());
        }
        let mut op: Vec<SiftScopeMemberKeyC> = Vec::new();
        let mut kb = vec![0i64; 64];
        for &m_id in opt_slice(ch, nch as usize) {
            let mut nk = 0u32;
            crate::check_status(crate::status_of(
                err,
                sift_rs_f2a_scope_member_keys(
                    p.meta.cast(),
                    m_id,
                    kb.as_mut_ptr(),
                    kb.len() as u32,
                    &mut nk,
                ),
            ))?;
            if (nk as usize) > kb.len() {
                kb.resize(nk as usize, 0);
                crate::check_status(crate::status_of(
                    err,
                    sift_rs_f2a_scope_member_keys(
                        p.meta.cast(),
                        m_id,
                        kb.as_mut_ptr(),
                        nk,
                        &mut nk,
                    ),
                ))?;
            }
            for &k in kb.iter().take(nk as usize) {
                if !probed || sift_rs_f2b_i64_in_sorted(opt_slice(p.fkeys, p.nfkeys as usize), k) {
                    op.push(SiftScopeMemberKeyC {
                        member: m_id,
                        key: k,
                    });
                }
            }
        }
        let cap = (lv.npairs + op.len() as u64).max(1) as usize;
        let mut flat = vec![SiftScopeMemberKeyC { member: 0, key: 0 }; cap];
        let tot = sift_rs_f2b_obj_from_meta_flat(
            opt_slice(lv.member_ids, lv.nmembers as usize),
            opt_slice(lv.offsets, lv.nmembers as usize + 1),
            opt_slice(lv.key_ordinals, lv.npairs as usize),
            opt_slice(lv.scope_keys, lv.nkeys as usize),
            opt_slice(ch, nch as usize),
            opt_slice(op.as_ptr().cast(), (op.len() as u32) as usize),
            flat.as_mut_ptr().cast(),
        );
        let out = sift_spm_build(flat.as_mut_ptr(), tot, ms);
        *exact = true;
        Ok(out)
    }
}
unsafe fn read_pairs(
    p: &CScopeParts,
    pr: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    unsafe {
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let ow = if sc.owner.is_null() {
            p.rel
        } else {
            sc.owner.cast()
        };
        let mut pm = ptr::null_mut();
        crate::check_status(crate::status_of(
            err,
            sift_pg_v3_probe_pairs(
                p.heap,
                ow,
                p.sc.cast(),
                p.snap,
                p.km,
                p.fkeys,
                p.nfkeys,
                &mut pm,
            ),
        ))?;
        *pr = !pm.is_null();
        if !pm.is_null() {
            return Ok(pm);
        }
        let rs = crate::status_of(
            err,
            sift_pg_v3_load_pairs(p.heap, ow, p.sc.cast(), p.snap, p.km, false, &mut pm),
        );
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(pm)
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_object_pairs_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pm_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let rdr = sift_pg_mcxt_of(p_ptr);
        let old = sift_pg_mcxt_switch(rdr);
        let rs = crate::status_of(err, object_pairs_in_rdr(p_ptr, rdr, pm_out));
        let _ = sift_pg_mcxt_switch(old);
        rs
    })
}
unsafe fn object_pairs_in_rdr(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    rdr: *mut HostMemCtx,
    pm_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let p = &mut *p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let ow = if sc.owner.is_null() {
            p.rel
        } else {
            sc.owner.cast()
        };
        let oid = sift_pg_rel_oid(ow);
        let hit = with_pairs_cache(|st| {
            let mut found: Option<usize> = None;
            for (i, s) in st.slots.iter().enumerate() {
                let live = s.slot.cx != ptr::null_mut() && !s.slot.stale;
                if live
                    && s.index == oid
                    && s.relnumber == sc.summary.rel_number
                    && s.gen_id == p.membership_epoch
                    && (s.nkeys == 0
                        || (s.nkeys == p.nfkeys
                            && slice::from_raw_parts(s.keys, s.nkeys as usize)
                                == slice::from_raw_parts(p.fkeys, p.nfkeys as usize)))
                    && (p.nfkeys > 0 || s.nunknown == 0)
                {
                    found = Some(i);
                    break;
                }
            }
            if let Some(idx) = found {
                st.counts.hits += 1;
                let s = &mut st.slots[idx];
                {
                    let _ = sift_pin_cache_pin(&raw mut *st.pool, &raw mut s.slot, rdr);
                    let _ = sift_cache_commit();
                }
                Some((s.pm, s.unknown, s.nunknown))
            } else {
                st.counts.misses += 1;
                None
            }
        });
        let mut pr = false;
        let pm: *mut SiftScopePairMapC = if let Some((cpm, cunk, cnunk)) = hit {
            p.pm_object = cpm.cast();
            p.pair_unknown = cunk;
            p.npair_unknown = cnunk;
            p.pair_changed = p.changed;
            p.npair_changed = p.nchanged;
            if cnunk > 0 {
                let ms = crate::f2::scope::store::common::host_alloc_cur(
                    ((p.nchanged + cnunk) as usize) * 8,
                    false,
                    err,
                )
                .cast::<i64>();
                if ms.is_null() {
                    return SiftStatus::ErrOom;
                }
                p.pair_changed = ms;
                p.npair_changed = sift_rs_f2b_merge_unique_i64(
                    opt_slice(cunk, cnunk as usize),
                    opt_slice(p.changed, p.nchanged as usize),
                    ms,
                );
            }
            if p.npair_changed == 0 {
                cpm
            } else if p.nfkeys == 0 || sift_pg_pairs_multiset(ow.cast(), sc.spec.cast()) {
                match read_pairs(p, &mut pr, &mut *err) {
                    Ok(v) => v,
                    Err(st) => return st,
                }
            } else if (*sc.spec).joined.is_null() {
                let mut out_pm = ptr::null_mut();
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_ed_one_hop_scan(p_ptr, cpm, &mut out_pm)
                ));
                out_pm
            } else {
                let mut lv = ptr::null_mut();
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_pg_v3_probe_edited(p_ptr, &mut lv)
                ));
                pr = !lv.is_null();
                if !pr {
                    lv = match read_pairs(p, &mut pr, &mut *err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                }
                let mut nw: Vec<SiftScopeMemberKeyC> = Vec::new();
                for &m in opt_slice(p.pair_changed, p.npair_changed as usize) {
                    let mut it = SiftScopeOwnersC::default();
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_rs_f2a_spm_owners(lv, m, &mut it)
                    ));
                    loop {
                        let (mut o, mut has) = (0u32, false);
                        crate::try_status!(crate::status_of(
                            &mut *err,
                            sift_rs_f2a_spm_next(&mut it, &mut o, &mut has)
                        ));
                        if !has {
                            break;
                        }
                        let mut k = 0i64;
                        crate::try_status!(crate::status_of(
                            &mut *err,
                            sift_rs_f2a_spm_key_of(lv, o, &mut k)
                        ));
                        if pr || sift_rs_f2b_i64_in_sorted(opt_slice(p.fkeys, p.nfkeys as usize), k)
                        {
                            nw.push(SiftScopeMemberKeyC { member: m, key: k });
                        }
                    }
                }
                let _ = crate::status_of(&mut *err, sift_rs_f2a_spm_free(lv));
                match patch_with(cpm, p.pair_changed, p.npair_changed, &mut nw, &mut *err) {
                    Ok(v) => v,
                    Err(st) => return st,
                }
            }
        } else if p.nchanged == 0
            && p.nfkeys == 0
            && !p.meta.is_null()
            && (*p.meta).pair_ckpt_v2.len > 0
            && {
                let mut ex_ok = false;
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_rs_f2a_pck2_exact(&(*p.meta).pair_ckpt_v2, &mut ex_ok)
                ));
                ex_ok
            }
        {
            p.pair_changed = ptr::null();
            p.npair_changed = 0;
            p.pair_unknown = ptr::null();
            p.npair_unknown = 0;
            let mut ov_pm = ptr::null_mut();
            crate::try_status!(crate::status_of(
                &mut *err,
                sift_pg_pck2_overlay_pm(
                    (&raw const (*p.meta).pair_ckpt_v2).cast(),
                    (*p.meta).hdr.nkeys,
                    &mut ov_pm
                )
            ));
            p.pm_object = ov_pm.cast();
            ov_pm
        } else {
            let mut ex = false;
            let pm_live = sift_pg_base::try_status!(value, read_pairs(p, &mut pr, &mut *err));
            p.pair_changed = p.changed;
            p.npair_changed = p.nchanged;
            let opm = sift_pg_base::try_status!(
                value,
                obj_from_meta(p, pm_live, pr, p.changed, p.nchanged, &mut ex, &mut *err)
            );
            p.pm_object = opm.cast();
            p.pair_unknown = if ex { ptr::null() } else { p.changed };
            p.npair_unknown = if ex { 0 } else { p.nchanged };
            let live_has_probe = !(*pm_live).probe.is_null();
            let skip_cache = (live_has_probe && (pr || p.nfkeys == 0))
                || sift_f2s_mem_transient(sc.mem.cast())
                || (!p.km.is_null() && sift_keymap_transient_n(p.km) > 0);
            if !skip_cache {
                let mut ach = ptr::null_mut();
                let mut unk = if ex { ptr::null() } else { p.changed };
                let mut nunk = if ex { 0 } else { p.nchanged };
                let mut nk = if pr { p.nfkeys } else { 0 };
                let mut spm: *const SiftScopePairMapC = if pr { opm } else { pm_live };
                let mut reb: *mut SiftScopePairMapC = ptr::null_mut();
                let mut keep_ok = true;
                if !pr {
                    let mut got_all = false;
                    if !live_has_probe {
                        crate::try_status!(crate::status_of(
                            &mut *err,
                            sift_pg_v3_all_pair_edits(p_ptr, &mut ach, &mut nunk, &mut got_all)
                        ));
                    }
                    if got_all {
                        unk = ach;
                        if nunk > 0 {
                            let mut rex = false;
                            reb = match obj_from_meta(p, spm, false, ach, nunk, &mut rex, &mut *err)
                            {
                                Ok(v) => v,
                                Err(st) => return st,
                            };
                            if rex {
                                spm = reb;
                                unk = ptr::null();
                                nunk = 0;
                            }
                        }
                    } else if p.nfkeys == 0 {
                        keep_ok = false;
                    } else {
                        let opm_r = &*opm;
                        let cp = if !opm_r.probe.is_null() {
                            SIFT_PAIR_RUN_ROWS
                        } else {
                            opm_r.npairs
                        };
                        let mut fl_raw = ptr::null_mut();
                        crate::try_status!(crate::status_of(
                            &mut *err,
                            sift_pg_over_pairs_array(
                                cp,
                                size_of::<SiftScopeMemberKeyC>(),
                                &mut fl_raw
                            )
                        ));
                        let fl = fl_raw.cast::<SiftScopeMemberKeyC>();
                        let (mut nn, mut ovf) = (0u64, false);
                        for i in 0..opm_r.nmembers {
                            if ovf {
                                break;
                            }
                            let rs = sift_host_check_interrupts(err);
                            if rs != SiftStatus::Ok {
                                sift_host_free(fl_raw);
                                return rs;
                            }
                            let mut sp = SiftScopeMemberSpanC::default();
                            let rs = crate::status_of(
                                &mut *err,
                                sift_rs_f2a_spm_member_at(&*opm, i, &mut sp),
                            );
                            if rs != SiftStatus::Ok {
                                sift_host_free(fl_raw);
                                return rs;
                            }
                            for q in sp.first..sp.end {
                                let (mut ord, mut k) = (0u32, 0i64);
                                let rs = crate::status_of(
                                    &mut *err,
                                    sift_rs_f2a_spm_ordinal_at(&*opm, q, &mut ord),
                                );
                                if rs != SiftStatus::Ok {
                                    sift_host_free(fl_raw);
                                    return rs;
                                }
                                let rs = crate::status_of(
                                    &mut *err,
                                    sift_rs_f2a_spm_key_of(opm, ord, &mut k),
                                );
                                if rs != SiftStatus::Ok {
                                    sift_host_free(fl_raw);
                                    return rs;
                                }
                                if sift_rs_f2b_i64_in_sorted(
                                    opt_slice(p.fkeys, p.nfkeys as usize),
                                    k,
                                ) {
                                    if !opm_r.probe.is_null() && nn == cp {
                                        ovf = true;
                                        break;
                                    }
                                    *fl.add(nn as usize) = SiftScopeMemberKeyC {
                                        member: sp.id,
                                        key: k,
                                    };
                                    nn += 1;
                                }
                            }
                        }
                        if ovf {
                            sift_host_free(fl_raw);
                            keep_ok = false;
                        } else {
                            let ms = sift_pg_pairs_multiset(ow.cast(), sc.spec.cast());
                            reb = sift_spm_build(fl, nn, ms);
                            sift_host_free(fl_raw);
                            spm = reb;
                            nk = p.nfkeys;
                            unk = if ex { ptr::null() } else { p.changed };
                            nunk = if ex { 0 } else { p.nchanged };
                        }
                    }
                }
                if keep_ok && nunk > 0 && sift_pg_pairs_multiset(ow.cast(), sc.spec.cast()) {
                    keep_ok = false;
                }
                let sr = &*spm;
                let need_b = sift_f2_scope_store::hooks_exec2::pair_cache_entry_bytes(
                    size_of::<SiftScopePairMapC>(),
                    sr.nmembers,
                    sr.nkeys,
                    sr.npairs,
                    nk,
                    nunk,
                );
                if keep_ok && sift_pg_cache_room(need_b) {
                    let mut cx = ptr::null_mut();
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_pg_cache_create_cx(c"sift cache scope pairs".as_ptr(), &mut cx)
                    ));
                    let copy_arr = |bytes: usize,
                                    src: *const u8,
                                    len_copy: usize|
                     -> Result<*mut c_void, SiftStatus> {
                        let dst = sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, false, err);
                        if dst.is_null() {
                            return Err(SiftStatus::ErrOom);
                        }
                        if len_copy > 0 {
                            ptr::copy_nonoverlapping(src, dst.cast(), len_copy);
                        }
                        Ok(dst.cast())
                    };
                    let c_raw = sift_host_alloc(
                        cx,
                        ptr::null_mut(),
                        size_of::<SiftScopePairMapC>(),
                        0,
                        true,
                        err,
                    );
                    if c_raw.is_null() {
                        sift_cache_delete_context(cx);
                        return SiftStatus::ErrOom;
                    }
                    let c = &mut *c_raw.cast::<SiftScopePairMapC>();
                    c.nmembers = sr.nmembers;
                    c.npairs = sr.npairs;
                    c.nkeys = sr.nkeys;
                    c.from_btree = sr.from_btree;
                    let mem_b = (sr.nmembers as usize) * 8;
                    let off_b = (sr.nmembers as usize + 1) * 8;
                    let (ord_b, key_b) = ((sr.npairs as usize) * 4, (sr.nkeys as usize) * 8);
                    let res_alloc = (|| -> Result<(*mut i64, *mut i64), SiftStatus> {
                        c.member_ids = copy_arr(mem_b, sr.member_ids.cast(), mem_b)?.cast();
                        c.offsets = copy_arr(off_b, sr.offsets.cast(), off_b)?.cast();
                        c.key_ordinals = copy_arr(ord_b, sr.key_ordinals.cast(), ord_b)?.cast();
                        c.scope_keys = copy_arr(key_b, sr.scope_keys.cast(), key_b)?.cast();
                        let ks = if nk > 0 {
                            copy_arr((nk as usize) * 8, p.fkeys.cast(), (nk as usize) * 8)?.cast()
                        } else {
                            ptr::null_mut()
                        };
                        let ku = if nunk > 0 {
                            copy_arr((nunk as usize) * 8, unk.cast(), (nunk as usize) * 8)?.cast()
                        } else {
                            ptr::null_mut()
                        };
                        Ok((ks, ku))
                    })();
                    match res_alloc {
                        Err(st) => {
                            sift_cache_delete_context(cx);
                            return st;
                        }
                        Ok((ks, ku)) => {
                            with_pairs_cache(|st| {
                                let sl = sift_pin_cache_claim(&raw mut *st.pool)
                                    .cast::<PairsCacheEntry>();
                                if sl.is_null() {
                                    sift_cache_delete_context(cx);
                                } else {
                                    sift_cache_adopt(cx);
                                    sift_pin_cache_fill(&raw mut *st.pool, &raw mut (*sl).slot, cx);
                                    (*sl).index = oid;
                                    (*sl).relnumber = sc.summary.rel_number;
                                    (*sl).gen_id = p.membership_epoch;
                                    (*sl).pm = c;
                                    (*sl).keys = ks;
                                    (*sl).nkeys = nk;
                                    (*sl).unknown = ku;
                                    (*sl).nunknown = nunk;
                                    if !sift_cache_commit() {
                                        sift_pin_cache_drop(&raw mut *st.pool, &raw mut (*sl).slot);
                                    }
                                }
                            });
                        }
                    }
                }
                let keep_pm = if pr { opm } else { pm_live };
                if !reb.is_null() && reb != keep_pm {
                    let _ = crate::status_of(&mut *err, sift_rs_f2a_spm_free(reb));
                }
            }
            pm_live
        };
        *pm_out = pm.cast();
        SiftStatus::Ok
    })
}
pub(crate) use crate::scope::store::pg::sift_pg_key_map_open_rel as sift_f2b_hook_key_map_run;
