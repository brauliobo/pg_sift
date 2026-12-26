//! Pure-Rust scope pair-map pin cache, B-tree probe/overlay, and paged
//! FileSet pair-map reader/builder (replaces 100% of
//! `src/host_pg/f2_scope_pg_pairs.c`).

use super::pg_host::{
    sift_pg_ed_one_hop_scan, sift_pg_key_map_open_rel, sift_pg_pck2_overlay_pm, sift_pg_rel_oid,
    sift_pg_v3_all_pair_edits, sift_pg_v3_probe_edited, sift_pg_v3_probe_pairs,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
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
use crate::host::sift_pin_cache_bytes;
use crate::host::sift_pin_cache_claim;
use crate::host::sift_pin_cache_drop;
use crate::host::sift_pin_cache_drop_all;
use crate::host::sift_pin_cache_fill;
use crate::host::sift_pin_cache_pin;
use crate::host::sift_pin_cache_victim;
use crate::shared::SiftCacheSlot;
use crate::shared::SiftPinCache;

use super::cfg_hooks::{sift_rs_f2b_merge_unique_i64, sift_rs_f2b_pair_cache_bytes};
use super::cfg_structs::CScopeCfgFull;
use super::delta_rt::{sift_pg_cache_create_cx, sift_pg_cache_room, sift_pg_mcxt_of};
use super::hooks_exec2::{sift_rs_f2b_obj_from_meta_flat, sift_rs_f2b_sort_dedup_mkeys};
use super::hot_cache::{
    SiftCacheCounts, register_pin_cache_kind, sift_cache_adopt, sift_cache_commit,
    sift_cache_delete_context,
};
use super::mem_replace::sift_f2s_mem_transient;
use super::pg_leaf::sift_pg_mcxt_switch;
use super::query_rt::sift_pg_over_pairs_array;
use super::route_reader::sift_rs_f2b_i64_in_sorted;
use super::structs::{CScopeKeyDecl, CScopeParts};
use super::v3_rt::{sift_pg_pairs_multiset, sift_pg_v3_load_pairs};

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

struct PairsCacheState {
    slots: Box<[PairsCacheEntry; 16]>,
    pool: Box<SiftPinCache>,
    counts: Box<SiftCacheCounts>,
    registered: bool,
}

thread_local! {
    static PAIRS_CACHE: core::cell::RefCell<Option<PairsCacheState>> =
        const { core::cell::RefCell::new(None) };
}

pub(crate) unsafe extern "C" fn pairs_oldest_cb(ctx: *mut c_void) -> u64 {
    let v = unsafe { sift_pin_cache_victim(ctx.cast()) };
    if v.is_null() { 0 } else { unsafe { (*v).used } }
}

pub(crate) unsafe extern "C" fn pairs_evict_one_cb(ctx: *mut c_void) -> bool {
    let v = unsafe { sift_pin_cache_victim(ctx.cast()) };
    if v.is_null() {
        return false;
    }
    unsafe { sift_pin_cache_drop(ctx.cast(), v) };
    true
}

unsafe extern "C" fn pairs_evict_all_cb(ctx: *mut c_void) {
    unsafe { sift_pin_cache_drop_all(ctx.cast()) };
}

unsafe extern "C" fn pairs_bytes_cb(ctx: *mut c_void) -> usize {
    unsafe { sift_pin_cache_bytes(ctx.cast()) }
}

fn with_pairs_cache<R>(f: impl FnOnce(&mut PairsCacheState) -> R) -> R {
    PAIRS_CACHE.with(|cell| {
        let mut opt = cell.borrow_mut();
        let st = opt.get_or_insert_with(|| {
            let mut slots: Box<[PairsCacheEntry; 16]> = Box::new(unsafe { core::mem::zeroed() });
            let mut pool: Box<SiftPinCache> = Box::new(unsafe { core::mem::zeroed() });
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

#[inline]
unsafe fn sift_keymap_transient_n(map: *const c_void) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_keymap_transient_n(map.cast()) }
}

/* ---- 1. pairs.c hooks ---- */

unsafe fn patch_with(
    o: *const SiftScopePairMapC,
    ch: *const i64,
    nch: u32,
    nw: &mut [SiftScopeMemberKeyC],
    err: *mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    let u = unsafe { sift_rs_f2b_sort_dedup_mkeys(nw.as_mut_ptr().cast(), nw.len() as u32) };
    let mut pm: *mut SiftScopePairMapC = ptr::null_mut();
    let rs = unsafe { sift_rs_f2a_spm_patched(o, ch, nch, nw.as_ptr(), u, &mut pm, err) };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(pm)
    }
}

unsafe fn obj_from_meta(
    p: &CScopeParts,
    live: *const SiftScopePairMapC,
    probed: bool,
    ch: *const i64,
    nch: u32,
    exact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let ow = if sc.owner.is_null() { p.rel } else { sc.owner };
    let ms = unsafe { sift_pg_pairs_multiset(ow, sc.spec.cast()) };
    *exact = false;
    if nch == 0 {
        *exact = true;
        return Ok(live.cast_mut());
    }
    if live.is_null() || p.meta.is_null() {
        return Ok(live.cast_mut());
    }
    let lv = unsafe { &*live };
    let mt = unsafe { &*p.meta };
    if !lv.base.is_null()
        || !lv.probe.is_null()
        || (mt.pair_ckpt_v2.len == 0 && mt.member_keys.len == 0)
        || (ms && !unsafe { sift_scope_member_keys_exact(p.meta.cast()) })
    {
        return Ok(live.cast_mut());
    }
    let mut op: Vec<SiftScopeMemberKeyC> = Vec::new();
    let mut kb = vec![0i64; 64];
    for i in 0..(nch as usize) {
        let m_id = unsafe { *ch.add(i) };
        let mut nk = 0u32;
        let rs = unsafe {
            sift_rs_f2a_scope_member_keys(
                p.meta.cast(),
                m_id,
                kb.as_mut_ptr(),
                kb.len() as u32,
                &mut nk,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if (nk as usize) > kb.len() {
            kb.resize(nk as usize, 0);
            let rs = unsafe {
                sift_rs_f2a_scope_member_keys(
                    p.meta.cast(),
                    m_id,
                    kb.as_mut_ptr(),
                    nk,
                    &mut nk,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
        }
        for &k in kb.iter().take(nk as usize) {
            if !probed || unsafe { sift_rs_f2b_i64_in_sorted(p.fkeys, p.nfkeys, k) } {
                op.push(SiftScopeMemberKeyC {
                    member: m_id,
                    key: k,
                });
            }
        }
    }
    let cap = (lv.npairs + op.len() as u64).max(1) as usize;
    let mut flat = vec![SiftScopeMemberKeyC { member: 0, key: 0 }; cap];
    let tot = unsafe {
        sift_rs_f2b_obj_from_meta_flat(
            lv.member_ids,
            lv.nmembers,
            lv.offsets,
            lv.key_ordinals,
            lv.npairs,
            lv.scope_keys,
            lv.nkeys,
            ch,
            nch,
            op.as_ptr().cast(),
            op.len() as u32,
            flat.as_mut_ptr().cast(),
        )
    };
    let out = unsafe { sift_spm_build(flat.as_mut_ptr(), tot, ms) };
    *exact = true;
    Ok(out)
}

unsafe fn read_pairs(
    p: &CScopeParts,
    pr: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftScopePairMapC, SiftStatus> {
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let ow = if sc.owner.is_null() { p.rel } else { sc.owner };
    let mut pm: *mut SiftScopePairMapC = ptr::null_mut();
    let rs = unsafe {
        sift_pg_v3_probe_pairs(
            p.heap,
            ow,
            p.sc.cast(),
            p.snap,
            p.km,
            p.fkeys,
            p.nfkeys,
            &mut pm,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    *pr = !pm.is_null();
    if !pm.is_null() {
        return Ok(pm);
    }
    let rs = unsafe {
        sift_pg_v3_load_pairs(p.heap, ow, p.sc.cast(), p.snap, p.km, false, &mut pm, err)
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(pm)
    }
}

pub(crate) unsafe fn sift_f2b_hook_object_pairs_run(
    p_ptr: *mut c_void,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rdr = unsafe { sift_pg_mcxt_of(p_ptr) };
    let old = unsafe { sift_pg_mcxt_switch(rdr) };
    let rs = unsafe { object_pairs_in_rdr(p_ptr, rdr, pm_out, err) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    rs
}

unsafe fn object_pairs_in_rdr(
    p_ptr: *mut c_void,
    rdr: *mut c_void,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let ow = if sc.owner.is_null() { p.rel } else { sc.owner };
    let oid = unsafe { sift_pg_rel_oid(ow) };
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
                        && unsafe {
                            slice::from_raw_parts(s.keys, s.nkeys as usize)
                                == slice::from_raw_parts(p.fkeys, p.nfkeys as usize)
                        }))
                && (p.nfkeys > 0 || s.nunknown == 0)
            {
                found = Some(i);
                break;
            }
        }
        if let Some(idx) = found {
            st.counts.hits += 1;
            let s = &mut st.slots[idx];
            unsafe {
                let _ = sift_pin_cache_pin(&raw mut *st.pool, &raw mut s.slot, rdr.cast());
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
            let ms = unsafe {
                crate::f2::scope::store::common::host_alloc_cur(
                    ((p.nchanged + cnunk) as usize) * 8,
                    false,
                    err,
                )
            }
            .cast::<i64>();
            if ms.is_null() {
                return SiftStatus::ErrOom;
            }
            p.pair_changed = ms;
            p.npair_changed =
                unsafe { sift_rs_f2b_merge_unique_i64(cunk, cnunk, p.changed, p.nchanged, ms) };
        }
        if p.npair_changed == 0 {
            cpm
        } else if p.nfkeys == 0 || unsafe { sift_pg_pairs_multiset(ow, sc.spec.cast()) } {
            match unsafe { read_pairs(p, &mut pr, err) } {
                Ok(v) => v,
                Err(st) => return st,
            }
        } else if unsafe { (*sc.spec.cast::<CScopeKeyDecl>()).joined.is_null() } {
            // one-hop (`spec->joined == NULL`): scan via C leaf
            let mut out_pm: *mut SiftScopePairMapC = ptr::null_mut();
            let rs = unsafe { sift_pg_ed_one_hop_scan(p_ptr, cpm, &mut out_pm, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            out_pm
        } else {
            let mut lv: *mut SiftScopePairMapC = ptr::null_mut();
            let rs = unsafe { sift_pg_v3_probe_edited(p_ptr, &mut lv, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            pr = !lv.is_null();
            if !pr {
                lv = match unsafe { read_pairs(p, &mut pr, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            }
            let mut nw: Vec<SiftScopeMemberKeyC> = Vec::new();
            for i in 0..(p.npair_changed as usize) {
                let m = unsafe { *p.pair_changed.add(i) };
                let mut it: SiftScopeOwnersC = unsafe { core::mem::zeroed() };
                let rs = unsafe { sift_rs_f2a_spm_owners(lv, m, &mut it, err) };
                if rs != SiftStatus::Ok {
                    return rs;
                }
                loop {
                    let (mut o, mut has) = (0u32, false);
                    let rs = unsafe { sift_rs_f2a_spm_next(&mut it, &mut o, &mut has, err) };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    if !has {
                        break;
                    }
                    let mut k = 0i64;
                    let rs = unsafe { sift_rs_f2a_spm_key_of(lv, o, &mut k, err) };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    if pr || unsafe { sift_rs_f2b_i64_in_sorted(p.fkeys, p.nfkeys, k) } {
                        nw.push(SiftScopeMemberKeyC { member: m, key: k });
                    }
                }
            }
            let _ = unsafe { sift_rs_f2a_spm_free(lv, err) };
            match unsafe { patch_with(cpm, p.pair_changed, p.npair_changed, &mut nw, err) } {
                Ok(v) => v,
                Err(st) => return st,
            }
        }
    } else if p.nchanged == 0
        && p.nfkeys == 0
        && !p.meta.is_null()
        && unsafe { (*p.meta).pair_ckpt_v2.len > 0 }
        && {
            let mut ex_ok = false;
            let rs = unsafe { sift_rs_f2a_pck2_exact(&(*p.meta).pair_ckpt_v2, &mut ex_ok, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            ex_ok
        }
    {
        p.pair_changed = ptr::null();
        p.npair_changed = 0;
        p.pair_unknown = ptr::null();
        p.npair_unknown = 0;
        let mut ov_pm: *mut SiftScopePairMapC = ptr::null_mut();
        let rs = unsafe {
            sift_pg_pck2_overlay_pm(
                (&raw const (*p.meta).pair_ckpt_v2).cast(),
                (*p.meta).hdr.nkeys,
                &mut ov_pm,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        p.pm_object = ov_pm.cast();
        ov_pm
    } else {
        let mut ex = false;
        let pm_live = match unsafe { read_pairs(p, &mut pr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        p.pair_changed = p.changed;
        p.npair_changed = p.nchanged;
        let opm =
            match unsafe { obj_from_meta(p, pm_live, pr, p.changed, p.nchanged, &mut ex, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        p.pm_object = opm.cast();
        p.pair_unknown = if ex { ptr::null() } else { p.changed };
        p.npair_unknown = if ex { 0 } else { p.nchanged };
        let live_has_probe = !unsafe { (*pm_live).probe }.is_null();
        let skip_cache = (live_has_probe && (pr || p.nfkeys == 0))
            || unsafe { sift_f2s_mem_transient(sc.mem.cast()) }
            || (!p.km.is_null() && unsafe { sift_keymap_transient_n(p.km) } > 0);
        if !skip_cache {
            let mut ach: *mut i64 = ptr::null_mut();
            let mut unk = if ex { ptr::null() } else { p.changed };
            let mut nunk = if ex { 0 } else { p.nchanged };
            let mut nk = if pr { p.nfkeys } else { 0 };
            let mut spm: *const SiftScopePairMapC = if pr { opm } else { pm_live };
            let mut reb: *mut SiftScopePairMapC = ptr::null_mut();
            let mut keep_ok = true;
            if !pr {
                let mut got_all = false;
                if !live_has_probe {
                    let rs = unsafe {
                        sift_pg_v3_all_pair_edits(p_ptr, &mut ach, &mut nunk, &mut got_all, err)
                    };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                if got_all {
                    unk = ach;
                    if nunk > 0 {
                        let mut rex = false;
                        reb =
                            match unsafe { obj_from_meta(p, spm, false, ach, nunk, &mut rex, err) }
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
                    let opm_r = unsafe { &*opm };
                    let cp = if !opm_r.probe.is_null() {
                        SIFT_PAIR_RUN_ROWS
                    } else {
                        opm_r.npairs
                    };
                    let mut fl_raw: *mut c_void = ptr::null_mut();
                    let rs = unsafe {
                        sift_pg_over_pairs_array(
                            cp,
                            size_of::<SiftScopeMemberKeyC>(),
                            &mut fl_raw,
                            err,
                        )
                    };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let fl = fl_raw.cast::<SiftScopeMemberKeyC>();
                    let mut nn = 0u64;
                    let mut ovf = false;
                    for i in 0..opm_r.nmembers {
                        if ovf {
                            break;
                        }
                        let rs = unsafe { sift_host_check_interrupts(err) };
                        if rs != SiftStatus::Ok {
                            unsafe { sift_host_free(fl_raw) };
                            return rs;
                        }
                        let mut sp: SiftScopeMemberSpanC = unsafe { core::mem::zeroed() };
                        let rs = unsafe { sift_rs_f2a_spm_member_at(opm, i, &mut sp, err) };
                        if rs != SiftStatus::Ok {
                            unsafe { sift_host_free(fl_raw) };
                            return rs;
                        }
                        for q in sp.first..sp.end {
                            let (mut ord, mut k) = (0u32, 0i64);
                            let rs = unsafe { sift_rs_f2a_spm_ordinal_at(opm, q, &mut ord, err) };
                            if rs != SiftStatus::Ok {
                                unsafe { sift_host_free(fl_raw) };
                                return rs;
                            }
                            let rs = unsafe { sift_rs_f2a_spm_key_of(opm, ord, &mut k, err) };
                            if rs != SiftStatus::Ok {
                                unsafe { sift_host_free(fl_raw) };
                                return rs;
                            }
                            if unsafe { sift_rs_f2b_i64_in_sorted(p.fkeys, p.nfkeys, k) } {
                                if !opm_r.probe.is_null() && nn == cp {
                                    ovf = true;
                                    break;
                                }
                                unsafe {
                                    *fl.add(nn as usize) = SiftScopeMemberKeyC {
                                        member: sp.id,
                                        key: k,
                                    };
                                }
                                nn += 1;
                            }
                        }
                    }
                    if ovf {
                        unsafe { sift_host_free(fl_raw) };
                        keep_ok = false;
                    } else {
                        let ms = unsafe { sift_pg_pairs_multiset(ow, sc.spec.cast()) };
                        reb = unsafe { sift_spm_build(fl, nn, ms) };
                        unsafe { sift_host_free(fl_raw) };
                        spm = reb;
                        nk = p.nfkeys;
                        unk = if ex { ptr::null() } else { p.changed };
                        nunk = if ex { 0 } else { p.nchanged };
                    }
                }
            }
            if keep_ok && nunk > 0 && unsafe { sift_pg_pairs_multiset(ow, sc.spec.cast()) } {
                keep_ok = false;
            }
            let sr = unsafe { &*spm };
            let need_b = sift_rs_f2b_pair_cache_bytes(
                size_of::<SiftScopePairMapC>(),
                sr.nmembers,
                sr.nkeys,
                sr.npairs,
                nk,
                nunk,
            );
            if keep_ok && unsafe { sift_pg_cache_room(need_b) } {
                let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
                let rs = unsafe {
                    sift_pg_cache_create_cx(c"sift cache scope pairs".as_ptr(), &mut cx, err)
                };
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let copy_arr = |bytes: usize,
                                src: *const u8,
                                len_copy: usize|
                 -> Result<*mut c_void, SiftStatus> {
                    let dst = unsafe {
                        sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, false, err)
                    };
                    if dst.is_null() {
                        return Err(SiftStatus::ErrOom);
                    }
                    if len_copy > 0 {
                        unsafe { ptr::copy_nonoverlapping(src, dst.cast(), len_copy) };
                    }
                    Ok(dst)
                };
                let c_raw = unsafe {
                    sift_host_alloc(
                        cx,
                        ptr::null_mut(),
                        size_of::<SiftScopePairMapC>(),
                        0,
                        true,
                        err,
                    )
                };
                if c_raw.is_null() {
                    unsafe { sift_cache_delete_context(cx) };
                    return SiftStatus::ErrOom;
                }
                let c = unsafe { &mut *c_raw.cast::<SiftScopePairMapC>() };
                c.nmembers = sr.nmembers;
                c.npairs = sr.npairs;
                c.nkeys = sr.nkeys;
                c.from_btree = sr.from_btree;
                let mem_b = (sr.nmembers as usize) * 8;
                let off_b = (sr.nmembers as usize + 1) * 8;
                let ord_b = (sr.npairs as usize) * 4;
                let key_b = (sr.nkeys as usize) * 8;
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
                        unsafe { sift_cache_delete_context(cx) };
                        return st;
                    }
                    Ok((ks, ku)) => {
                        with_pairs_cache(|st| unsafe {
                            let sl =
                                sift_pin_cache_claim(&raw mut *st.pool).cast::<PairsCacheEntry>();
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
                let _ = unsafe { sift_rs_f2a_spm_free(reb, err) };
            }
        }
        pm_live
    };
    unsafe { *pm_out = pm.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_key_map_run(
    heap: *mut c_void,
    ix: *mut c_void,
    spec: *const c_void,
    write: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_key_map_open_rel(heap, ix, spec, write, out, err) }
}
