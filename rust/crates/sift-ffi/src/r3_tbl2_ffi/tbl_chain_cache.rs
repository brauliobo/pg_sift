//! Live C-ABI cutover for `src/table/f2/chain_cache.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::chain_cache`.

use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact,
};
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
pub(crate) use crate::r3_core_ffi::crt::cache_prog::{sift_cache_commit, sift_cache_room};
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;
use sift_table_am::chain_cache::{
    CHAIN_INVALID_BLOCK, CacheRelLocator, ChainCacheCore, ChainFitsFast, ChainKey, ChainPageStamp,
    ChainSlot, FitsMemo, PdHeadMemo, eval_chain_fits_fast, eval_chain_fits_rows,
};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPageStamp {
    pub blk: u32,
    pub page_gen: u64,
    pub lsn: u64,
    pub used: u16,
    pub crc: u32,
}

impl From<CPageStamp> for ChainPageStamp {
    fn from(s: CPageStamp) -> Self {
        Self {
            blk: s.blk,
            page_gen: s.page_gen,
            lsn: s.lsn,
            used: s.used,
            crc: s.crc,
        }
    }
}

#[inline]
fn to_cache_loc(loc: RelFileLocator) -> CacheRelLocator {
    CacheRelLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

type HostSlot = ChainSlot<*mut c_void, *mut c_void>;
type HostCache = ChainCacheCore<*mut c_void, *mut c_void>;

thread_local! {
    static CC: RefCell<HostCache> = RefCell::new(HostCache::new());
}

use crate::r3_tbl2_ffi::pg_leaf::cache::{
    cc_adopt_cached as sift_r3_cc_adopt_cached, cc_adopt_uncached as sift_r3_cc_adopt_uncached,
    cc_cd_create_try as sift_r3_cc_cd_create_try,
    cc_cd_fits_read_try as sift_r3_cc_cd_fits_read_try,
    cc_cd_follow_try as sift_r3_cc_cd_follow_try,
    cc_cd_watch_matches as sift_r3_cc_cd_watch_matches, cc_init_host as sift_r3_cc_init_host,
    cc_pd_load_try as sift_r3_cc_pd_load_try, cc_pd_set_probe_rel as sift_r3_cc_pd_set_probe_rel,
    cc_read_pd_head_try as sift_r3_cc_read_pd_head_try, cc_rel_info as sift_r3_cc_rel_info,
    cc_stamp_read_try as sift_r3_cc_stamp_read_try, cc_tv_info as sift_r3_cc_tv_info,
};

unsafe extern "C" {
    fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
    fn sift_f2_inval_hits(relhash: u32, hv: u32) -> bool;
}

#[inline]
fn delete_slot_cx(slot: Option<HostSlot>) {
    if let Some(s) = slot
        && !s.cx.is_null()
    {
        // SAFETY: deletes PG cache memory context owned by this evicted/dropped slot.
        unsafe { sift_cache_delete_context(s.cx.cast()) };
    }
}

fn install_uncached(is_cd: bool, slot: HostSlot) -> *const c_void {
    let prev = CC.with(|c| c.borrow_mut().take_uncached(is_cd));
    delete_slot_cx(prev);
    let log_ptr = slot.log;
    // SAFETY: adopts `slot.cx` into `TopTransactionContext` with reset callback.
    unsafe { sift_r3_cc_adopt_uncached(slot.cx, is_cd) };
    let old = CC.with(|c| c.borrow_mut().replace_uncached(is_cd, slot));
    delete_slot_cx(old);
    log_ptr
}

fn touch_key(key: &ChainKey) {
    let tick = sift_cache_tick();
    CC.with(|c| c.borrow_mut().touch(key, tick));
}

/// Callback invoked when uncached PG context resets/deletes.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cc_uncached_gone(is_cd: bool) {
    CC.with(|c| {
        let _ = c.borrow_mut().take_uncached(is_cd);
    });
}

/// Cache eviction callback: oldest tick.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cc_oldest(_ctx: *mut c_void) -> u64 {
    CC.with(|c| {
        // SAFETY: `sift_cache_used_in_xact` is a pure non-throwing tick comparison.
        c.borrow()
            .oldest_evictable_tick(|t| sift_cache_used_in_xact(t))
    })
}

/// Cache eviction callback: evict one.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cc_evict_one(_ctx: *mut c_void) -> bool {
    let victim = CC.with(|c| {
        // SAFETY: `sift_cache_used_in_xact` is a pure non-throwing tick comparison.
        c.borrow_mut().evict_one(|t| sift_cache_used_in_xact(t))
    });
    let had = victim.is_some();
    delete_slot_cx(victim);
    had
}

struct CcRelInfo {
    loc: CacheRelLocator,
    relhash: u32,
    part_id: u64,
    mgen: u64,
    recovery: bool,
    tail_backed: bool,
    tail_or_pd: u32,
    appends: u64,
}

unsafe fn read_cc_rel_info(rel: *mut c_void, entry: *const c_void) -> CcRelInfo {
    let mut raw_loc = RelFileLocator::default();
    let mut info = CcRelInfo {
        loc: CacheRelLocator::default(),
        relhash: 0,
        part_id: 0,
        mgen: 0,
        recovery: false,
        tail_backed: false,
        tail_or_pd: CHAIN_INVALID_BLOCK,
        appends: 0,
    };
    // SAFETY: reads relation & partition entry metadata.
    unsafe {
        sift_r3_cc_rel_info(
            rel,
            entry,
            &mut raw_loc,
            &mut info.relhash,
            &mut info.part_id,
            &mut info.mgen,
            &mut info.recovery,
            &mut info.tail_backed,
            &mut info.tail_or_pd,
            &mut info.appends,
        );
    }
    info.loc = to_cache_loc(raw_loc);
    info
}

fn find_ready_chain_slot(
    key: &ChainKey,
    is_cd: bool,
    mgen_match: Option<u64>,
) -> Option<(bool, HostSlot)> {
    let lookup = CC.with(|c| c.borrow_mut().find_ready(key, is_cd, mgen_match));
    delete_slot_cx(lookup.dropped_unready);
    lookup.found
}

/// Relcache invalidation callback.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cc_invalidate(hashvalue: u32) {
    let removed = CC.with(|c| {
        // SAFETY: `sift_f2_inval_hits` is a pure hash predicate.
        c.borrow_mut()
            .invalidate_matching(|rh| unsafe { sift_f2_inval_hits(rh, hashvalue) })
    });
    for s in removed {
        delete_slot_cx(Some(s));
    }
}

/// Entrypoint for `sift_pend_del_log`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_pend_del_log(
    rel: *mut c_void,
    entry: *const c_void,
    captured_version: u64,
    epoch: u64,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads relation & partition entry metadata.
        let info = unsafe { read_cc_rel_info(rel, entry) };
        let pd_head = if !info.tail_backed || info.tail_or_pd == CHAIN_INVALID_BLOCK {
            info.tail_or_pd
        } else {
            let memo_hit = if !info.recovery {
                CC.with(|c| {
                    c.borrow().pd_memo_lookup(
                        info.loc,
                        info.part_id,
                        info.tail_or_pd,
                        info.mgen,
                        info.appends,
                    )
                })
            } else {
                None
            };
            if let Some(h) = memo_hit {
                h
            } else {
                let mut h = CHAIN_INVALID_BLOCK;
                host_try(|eb| {
                    // SAFETY: reads part tail for `pd_head` inside `SIFT_HOST_TRY`.
                    unsafe { sift_r3_cc_read_pd_head_try(rel, entry, captured_version, &mut h, eb) }
                })?;
                if !info.recovery {
                    CC.with(|c| {
                        c.borrow_mut().pd_memo_store(PdHeadMemo {
                            loc: info.loc,
                            part_id: info.part_id,
                            manifest_gen: info.mgen,
                            appends: info.appends,
                            relhash: info.relhash,
                            tail_blk: info.tail_or_pd,
                            pd_head: h,
                            valid: true,
                        });
                    });
                }
                h
            }
        };

        if pd_head == CHAIN_INVALID_BLOCK {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = ptr::null() };
            return Ok(());
        }

        let key = ChainKey {
            part_id: info.part_id,
            loc: info.loc,
            head: pd_head,
        };

        if let Some((is_uncached, found)) = find_ready_chain_slot(&key, false, Some(info.mgen)) {
            if found.is_probe {
                // SAFETY: updates probe relation pointer for this backend lookup.
                unsafe { sift_r3_cc_pd_set_probe_rel(found.log, rel) };
            }
            if epoch != 0 && found.checked_epoch == epoch {
                if !is_uncached {
                    touch_key(&key);
                }
                // SAFETY: caller provides writable `out`.
                unsafe { *out = found.log };
                return Ok(());
            }
            let mut now_stamp = CPageStamp::default();
            host_try(|eb| {
                // SAFETY: reads page stamp inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cc_stamp_read_try(rel, found.stamp.blk, &mut now_stamp, eb) }
            })?;
            if ChainPageStamp::from(now_stamp) == found.stamp {
                if is_uncached {
                    CC.with(|c| {
                        if let Some(u) = &mut c.borrow_mut().uncached_pd {
                            u.checked_epoch = epoch;
                        }
                    });
                } else {
                    CC.with(|c| {
                        if let Some(s) = c.borrow_mut().get_mut(&key) {
                            s.checked_epoch = epoch;
                        }
                    });
                    touch_key(&key);
                }
                // SAFETY: caller provides writable `out`.
                unsafe { *out = found.log };
                return Ok(());
            }
            let dropped = CC.with(|c| {
                let mut st = c.borrow_mut();
                if is_uncached {
                    st.take_uncached(false)
                } else {
                    st.remove_slot(&key)
                }
            });
            delete_slot_cx(dropped);
        }

        let mut cx: *mut c_void = ptr::null_mut();
        let mut log_ptr: *mut c_void = ptr::null_mut();
        let mut stamp = CPageStamp::default();
        let mut is_probe = false;
        let mut stable = false;
        host_try(|eb| {
            // SAFETY: loads pending delete log or probe in fresh context inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cc_pd_load_try(
                    rel,
                    entry,
                    pd_head,
                    &mut cx,
                    &mut log_ptr,
                    &mut stamp,
                    &mut is_probe,
                    &mut stable,
                    eb,
                )
            }
        })?;
        let slot = HostSlot {
            key,
            cx,
            log: log_ptr,
            is_probe,
            ready: stable,
            relhash: info.relhash,
            manifest_gen: info.mgen,
            tail_seq: 0,
            stamp: stamp.into(),
            appends: 0,
            checked_epoch: epoch,
            tick: 0,
        };
        let ret_ptr = if !stable || is_probe {
            install_uncached(false, slot)
        } else {
            cc_commit_or_uncached(false, slot)
        };
        // SAFETY: caller provides writable `out`.
        unsafe { *out = ret_ptr };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_log_fits`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_log_fits(
    rel: *mut c_void,
    entry: *const c_void,
    anchor: *const CSiftColDeltaAnchor,
    fits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `anchor` is non-null.
        let (a, budget) = (unsafe { *anchor }, (sift_cache_limit_bytes() as u64) / 4);
        let fits = match eval_chain_fits_fast(a.npages, a.flags, budget) {
            ChainFitsFast::TooLarge => false,
            ChainFitsFast::Fits => true,
            ChainFitsFast::NeedRowCount => {
                // SAFETY: reads relation/entry metadata.
                let info = unsafe { read_cc_rel_info(rel, entry) };
                let hit = if !info.recovery {
                    CC.with(|c| {
                        c.borrow().fits_memo_lookup(
                            info.loc,
                            info.part_id,
                            a.delta_head_blkno,
                            u32::from(a.npages),
                            info.appends,
                            budget,
                        )
                    })
                } else {
                    None
                };
                if let Some(f) = hit {
                    f
                } else {
                    let mut rows = 0u64;
                    let mut ok = false;
                    host_try(|eb| {
                        // SAFETY: counts chain rows inside `SIFT_HOST_TRY`.
                        unsafe {
                            sift_r3_cc_cd_fits_read_try(rel, entry, anchor, &mut rows, &mut ok, eb)
                        }
                    })?;
                    let res = ok && eval_chain_fits_rows(a.npages, rows, budget);
                    if ok && !info.recovery {
                        CC.with(|c| {
                            c.borrow_mut().fits_memo_store(FitsMemo {
                                loc: info.loc,
                                part_id: info.part_id,
                                head_blk: a.delta_head_blkno,
                                npages: u32::from(a.npages),
                                appends: info.appends,
                                budget,
                                fits: res,
                                valid: true,
                            });
                        });
                    }
                    res
                }
            }
        };
        // SAFETY: caller provides writable `fits_out`.
        unsafe { *fits_out = fits };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_log`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_log(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    appends: u64,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads relation/entry metadata and `tv->tail_seq`.
        let (info, tail_seq) = unsafe {
            let mut ts = 0u64;
            let info = read_cc_rel_info(rel, entry);
            sift_r3_cc_tv_info(tv, &mut ts);
            (info, ts)
        };
        let key = ChainKey {
            part_id: info.part_id,
            loc: info.loc,
            head: CHAIN_INVALID_BLOCK,
        };

        if let Some((is_uncached, found)) = find_ready_chain_slot(&key, true, None) {
            if found.tail_seq == tail_seq
                && found.appends == appends
                && !info.recovery
                // SAFETY: checks watch match against entry and `tv->col_delta`.
                && unsafe { sift_r3_cc_cd_watch_matches(found.log, entry, tv) }
            {
                if !is_uncached {
                    touch_key(&key);
                }
                // SAFETY: caller provides writable `out`.
                unsafe { *out = found.log };
                return Ok(());
            }
            if is_uncached {
                CC.with(|c| {
                    if let Some(u) = &mut c.borrow_mut().uncached_cd {
                        u.ready = false;
                    }
                });
            } else {
                CC.with(|c| {
                    if let Some(s) = c.borrow_mut().get_mut(&key) {
                        s.ready = false;
                    }
                });
                touch_key(&key);
            }
            let mut extended = false;
            host_try(|eb| {
                // SAFETY: attempts incremental watch follow in `found.cx` inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_cc_cd_follow_try(rel, entry, tv, found.cx, found.log, &mut extended, eb)
                }
            })?;
            if extended {
                if is_uncached {
                    CC.with(|c| {
                        if let Some(u) = &mut c.borrow_mut().uncached_cd {
                            u.ready = true;
                            u.appends = appends;
                            u.tail_seq = tail_seq;
                        }
                    });
                    // SAFETY: caller provides writable `out`.
                    unsafe { *out = found.log };
                    return Ok(());
                }
                CC.with(|c| {
                    if let Some(s) = c.borrow_mut().get_mut(&key) {
                        s.ready = true;
                        s.appends = appends;
                        s.tail_seq = tail_seq;
                    }
                });
                touch_key(&key);
                // SAFETY: commits cache budget with `CC` unborrowed.
                let committed = sift_cache_limit_bytes() > 0 && unsafe { sift_cache_commit() };
                let ret_ptr: *const c_void = if committed {
                    found.log
                } else if let Some(removed) = CC.with(|c| c.borrow_mut().remove_slot(&key)) {
                    install_uncached(true, removed)
                } else {
                    found.log
                };
                // SAFETY: caller provides writable `out`.
                unsafe { *out = ret_ptr };
                return Ok(());
            }
            let dropped = CC.with(|c| {
                let mut st = c.borrow_mut();
                if is_uncached {
                    st.take_uncached(true)
                } else {
                    st.remove_slot(&key)
                }
            });
            delete_slot_cx(dropped);
        }

        let prev_u = CC.with(|c| c.borrow_mut().take_uncached(true));
        delete_slot_cx(prev_u);
        let mut cx: *mut c_void = ptr::null_mut();
        let mut log_ptr: *mut c_void = ptr::null_mut();
        host_try(|eb| {
            // SAFETY: creates fresh column delta log and reads chain inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cc_cd_create_try(rel, entry, tv, &mut cx, &mut log_ptr, eb) }
        })?;
        let slot = HostSlot {
            key,
            cx,
            log: log_ptr,
            is_probe: false,
            ready: true,
            relhash: info.relhash,
            manifest_gen: info.mgen,
            tail_seq,
            stamp: ChainPageStamp::default(),
            appends,
            checked_epoch: 0,
            tick: 0,
        };
        let ret_ptr = cc_commit_or_uncached(true, slot);
        // SAFETY: caller provides writable `out`.
        unsafe { *out = ret_ptr };
        Ok(())
    })
}

/// Inserts `s` into `CC` and commits cache budget with `CC` unborrowed so eviction
/// callbacks (`sift_rs_cc_oldest` / `sift_rs_cc_evict_one`) never re-borrow `CC`.
fn cc_commit_or_uncached(is_cd: bool, mut s: HostSlot) -> *const c_void {
    // SAFETY: reads slot bytes and checks cache room with `CC` unborrowed.
    let fits_budget = unsafe {
        let limit = sift_cache_limit_bytes();
        let bytes = sift_r3_host_mcxt_allocated(s.cx, true);
        limit > 0 && bytes <= limit && sift_cache_room(bytes)
    };
    if fits_budget {
        let need_init = CC.with(|c| !core::mem::replace(&mut c.borrow_mut().initialized, true));
        // SAFETY: initializes host hooks once, adopts context, and reads cache tick.
        s.tick = unsafe {
            if need_init {
                sift_r3_cc_init_host();
            }
            sift_r3_cc_adopt_cached(s.cx);
            sift_cache_tick()
        };
        let key = s.key;
        let log_ptr = s.log;
        let displaced = CC.with(|c| c.borrow_mut().insert_slot(s));
        delete_slot_cx(displaced);
        // SAFETY: commits cache budget (may evict older entries; `CC` is unborrowed).
        if unsafe { sift_cache_commit() } {
            return log_ptr;
        }
        if let Some(removed) = CC.with(|c| c.borrow_mut().remove_slot(&key)) {
            return install_uncached(is_cd, removed);
        }
        return log_ptr;
    }
    install_uncached(is_cd, s)
}
