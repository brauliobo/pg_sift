use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::sift_f2_inval_hits;
pub use crate::host::{sift_cache_commit, sift_cache_room};
use crate::host::{sift_cache_delete_context, sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact};
use crate::types::{CSiftPartTailView, CSiftPartitionEntry};
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated;
use sift_shm::RelFileLocator;
use sift_table_am::chain_cache::{
    CHAIN_INVALID_BLOCK, CacheRelLocator, ChainCacheCore, ChainFitsFast, ChainKey, ChainPageStamp, ChainSlot, FitsMemo,
    PdHeadMemo, eval_chain_fits_fast, eval_chain_fits_rows,
};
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
        Self { blk: s.blk, page_gen: s.page_gen, lsn: s.lsn, used: s.used, crc: s.crc }
    }
}
#[inline]
fn to_cache_loc(loc: RelFileLocator) -> CacheRelLocator {
    CacheRelLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
}
type HostSlot = ChainSlot<*mut u8, *mut u8>;
type HostCache = ChainCacheCore<*mut u8, *mut u8>;
sift_pg_base::pg_backend_local! {
    static CC: RefCell<HostCache> = RefCell::new(HostCache::new());
}
use crate::leaf::cache::{
    CacheKind, ColDeltaLogRs, PendDelLogRs, cc_adopt_cached, cc_adopt_uncached, cc_cd_create_try, cc_cd_fits_read_try,
    cc_cd_follow_try, cc_cd_watch_matches, cc_pd_load_try, cc_pd_set_probe_rel, cc_read_pd_head_try, cc_rel_info,
    cc_stamp_read_try,
};
#[inline]
fn delete_slot_cx(slot: Option<HostSlot>) {
    if let Some(s) = slot
        && !s.cx.is_null()
    {
        unsafe { sift_cache_delete_context(s.cx.cast()) };
    }
}
fn install_uncached(is_cd: bool, slot: HostSlot) -> Result<(), SiftError> {
    let prev = CC.with(|c| c.borrow_mut().take_uncached(is_cd));
    delete_slot_cx(prev);
    if let Err(error) = unsafe { cc_adopt_uncached(&*slot.cx.cast(), is_cd) } {
        delete_slot_cx(Some(slot));
        return Err(error);
    }
    let old = CC.with(|c| c.borrow_mut().replace_uncached(is_cd, slot));
    delete_slot_cx(old);
    Ok(())
}
fn touch_key(key: &ChainKey) {
    let tick = sift_cache_tick();
    CC.with(|c| c.borrow_mut().touch(key, tick));
}
pub fn sift_rs_cc_uncached_gone(is_cd: bool) {
    CC.with(|c| {
        let _ = c.borrow_mut().take_uncached(is_cd);
    });
}
pub extern "C" fn sift_rs_cc_oldest(_ctx: *mut c_void) -> u64 {
    CC.with(|c| c.borrow().oldest_evictable_tick(|t| sift_cache_used_in_xact(t)))
}
pub extern "C" fn sift_rs_cc_evict_one(_ctx: *mut c_void) -> bool {
    let victim = CC.with(|c| c.borrow_mut().evict_one(|t| sift_cache_used_in_xact(t)));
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
unsafe fn read_cc_rel_info(rel: &HostRel, entry: &CSiftPartitionEntry) -> CcRelInfo {
    let raw = unsafe { cc_rel_info(rel, entry) };
    CcRelInfo {
        loc: to_cache_loc(raw.loc),
        relhash: raw.relhash,
        part_id: raw.part_id,
        mgen: raw.mgen,
        recovery: raw.recovery,
        tail_backed: raw.tail_backed,
        tail_or_pd: raw.tail_or_pd,
        appends: raw.appends,
    }
}
fn find_ready_chain_slot(key: &ChainKey, is_cd: bool, mgen_match: Option<u64>) -> Option<(bool, HostSlot)> {
    let lookup = CC.with(|c| c.borrow_mut().find_ready(key, is_cd, mgen_match));
    delete_slot_cx(lookup.dropped_unready);
    lookup.found
}
pub extern "C" fn sift_rs_cc_invalidate(hashvalue: u32) {
    let removed = CC.with(|c| c.borrow_mut().invalidate_matching(|rh| unsafe { sift_f2_inval_hits(rh, hashvalue) }));
    for s in removed {
        delete_slot_cx(Some(s));
    }
}
pub(crate) unsafe fn with_pending_log<T>(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    captured_version: u64,
    epoch: u64,
    run: impl FnOnce(Option<&mut PendDelLogRs>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let info = read_cc_rel_info(rel, entry);
        let pd_head = if !info.tail_backed || info.tail_or_pd == CHAIN_INVALID_BLOCK {
            info.tail_or_pd
        } else {
            let memo_hit = if !info.recovery {
                CC.with(|c| c.borrow().pd_memo_lookup(info.loc, info.part_id, info.tail_or_pd, info.mgen, info.appends))
            } else {
                None
            };
            if let Some(h) = memo_hit {
                h
            } else {
                let h = cc_read_pd_head_try(rel, entry, captured_version)?;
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
            return run(None);
        }
        let key = ChainKey { part_id: info.part_id, loc: info.loc, head: pd_head };
        if let Some((is_uncached, found)) = find_ready_chain_slot(&key, false, Some(info.mgen)) {
            if found.is_probe {
                cc_pd_set_probe_rel(&mut *found.log.cast(), rel);
            }
            if epoch != 0 && found.checked_epoch == epoch {
                if !is_uncached {
                    touch_key(&key);
                }
                return run(found.log.cast::<PendDelLogRs>().as_mut());
            }
            let now_stamp = cc_stamp_read_try(rel, found.stamp.blk)?;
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
                return run(found.log.cast::<PendDelLogRs>().as_mut());
            }
            let dropped = CC.with(|c| {
                let mut st = c.borrow_mut();
                if is_uncached { st.take_uncached(false) } else { st.remove_slot(&key) }
            });
            delete_slot_cx(dropped);
        }
        let loaded = cc_pd_load_try(&*rel, entry, pd_head)?;
        let (cx, log_ptr, stamp, is_probe, stable) =
            (loaded.cx, loaded.log, loaded.stamp, loaded.is_probe, loaded.stable);
        let slot = HostSlot {
            key,
            cx: cx.cast(),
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
        if !stable || is_probe {
            install_uncached(false, slot)?;
        } else {
            cc_commit_or_uncached(false, slot)?;
        }
        run(log_ptr.cast::<PendDelLogRs>().as_mut())
    }
}
pub(crate) unsafe fn col_delta_log_fits(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    a: &CSiftColDeltaAnchor,
) -> Result<bool, SiftError> {
    unsafe {
        let budget = (sift_cache_limit_bytes() as u64) / 4;
        let fits = match eval_chain_fits_fast(a.npages, a.flags, budget) {
            ChainFitsFast::TooLarge => false,
            ChainFitsFast::Fits => true,
            ChainFitsFast::NeedRowCount => {
                let info = read_cc_rel_info(rel, entry);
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
                    let rows = cc_cd_fits_read_try(rel, entry, a)?;
                    let res = rows.is_some_and(|n| eval_chain_fits_rows(a.npages, n, budget));
                    if rows.is_some() && !info.recovery {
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
        if !fits {
            let has_any = CC.with(|c| {
                let st = c.borrow();
                !st.is_empty() || st.uncached_cd.is_some()
            });
            if has_any {
                let info = read_cc_rel_info(rel, entry);
                let key = ChainKey { part_id: info.part_id, loc: info.loc, head: CHAIN_INVALID_BLOCK };
                let (d1, d2) = CC.with(|c| {
                    let mut st = c.borrow_mut();
                    let d1 = st.remove_slot(&key);
                    let d2 = if st.uncached_cd.as_ref().is_some_and(|u| u.key == key) {
                        st.take_uncached(true)
                    } else {
                        None
                    };
                    (d1, d2)
                });
                delete_slot_cx(d1);
                delete_slot_cx(d2);
            }
        }
        Ok(fits)
    }
}
pub(crate) unsafe fn with_delta_log(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    appends: u64,
    run: impl FnOnce(&ColDeltaLogRs),
) -> Result<(), SiftError> {
    unsafe {
        let info = read_cc_rel_info(rel, entry);
        let tail_seq = tv.tail_seq;
        let key = ChainKey { part_id: info.part_id, loc: info.loc, head: CHAIN_INVALID_BLOCK };
        if let Some((is_uncached, found)) = find_ready_chain_slot(&key, true, None) {
            if found.tail_seq == tail_seq
                && found.appends == appends
                && !info.recovery
                && cc_cd_watch_matches(&*found.log.cast(), entry, tv)?
            {
                if !is_uncached {
                    touch_key(&key);
                }
                run(&*found.log.cast());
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
            if cc_cd_follow_try(rel, entry, tv, &mut *found.log.cast())? {
                if is_uncached {
                    CC.with(|c| {
                        if let Some(u) = &mut c.borrow_mut().uncached_cd {
                            u.ready = true;
                            u.appends = appends;
                            u.tail_seq = tail_seq;
                        }
                    });
                    run(&*found.log.cast());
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
                let committed = sift_cache_limit_bytes() > 0 && sift_cache_commit();
                if !committed && let Some(removed) = CC.with(|c| c.borrow_mut().remove_slot(&key)) {
                    install_uncached(true, removed)?;
                }
                run(&*found.log.cast());
                return Ok(());
            }
            let dropped = CC.with(|c| {
                let mut st = c.borrow_mut();
                if is_uncached { st.take_uncached(true) } else { st.remove_slot(&key) }
            });
            delete_slot_cx(dropped);
        }
        let prev_u = CC.with(|c| c.borrow_mut().take_uncached(true));
        delete_slot_cx(prev_u);
        let loaded = cc_cd_create_try(rel, entry, tv)?;
        let slot = HostSlot {
            key,
            cx: loaded.context.cast(),
            log: loaded.log.cast(),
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
        cc_commit_or_uncached(true, slot)?;
        run(&*loaded.log);
        Ok(())
    }
}
fn cc_commit_or_uncached(is_cd: bool, mut s: HostSlot) -> Result<(), SiftError> {
    unsafe {
        let fits_budget = {
            let limit = sift_cache_limit_bytes();
            let bytes = sift_r3_host_mcxt_allocated(s.cx.cast(), true);
            limit > 0 && bytes <= limit && sift_cache_room(bytes)
        };
        if fits_budget {
            let need_init = CC.with(|c| !c.borrow().initialized);
            s.tick = {
                if need_init {
                    if let Err(error) = CacheKind::Chains.init() {
                        delete_slot_cx(Some(s));
                        return Err(error);
                    }
                    CC.with(|c| c.borrow_mut().initialized = true);
                }
                cc_adopt_cached(&*s.cx.cast());
                sift_cache_tick()
            };
            let key = s.key;
            let displaced = CC.with(|c| c.borrow_mut().insert_slot(s));
            delete_slot_cx(displaced);
            if sift_cache_commit() {
                return Ok(());
            }
            if let Some(removed) = CC.with(|c| c.borrow_mut().remove_slot(&key)) {
                return install_uncached(is_cd, removed);
            }
            return Ok(());
        }
        install_uncached(is_cd, s)
    }
}
