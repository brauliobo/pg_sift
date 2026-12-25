//! Slot-advance and lookup entrypoint for `src/table/f2/col_delta/mapcache.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::{HashMap, HashSet};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::cd_maint_orch::mc_build_slot_rs;
use crate::r3_tbl2_ffi::cd_mapcache::{
    ALL_ATTRS, BLCKSZ, CMapCacheReqInfo, CMapGenResult, CMapTailInfo, CSiftColDeltaWatch, MC,
    MapKey, MapSlot, MapWriters, PG_UINT32_MAX, SettledCtx, advance_max, settled_keep_cb,
    sift_cache_room, sift_col_delta_part_map_unref, sift_r3_mc_cache_commit, sift_r3_mc_map_ref,
    sift_r3_mc_map_ref_checked, sift_r3_mc_register_hooks, sift_r3_mc_req_info_try,
    sift_r3_mc_tail_info_try, slot_hit, slot_settled_for,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC,
};

fn watch_ahead(from: &CSiftColDeltaWatch, s: &CSiftColDeltaWatch) -> bool {
    from.npages > s.npages
        || (from.npages == s.npages
            && from.blk == s.blk
            && from.head_gen == s.head_gen
            && from.head_used > s.head_used)
}

#[allow(clippy::too_many_arguments)]
fn advance_slot(
    rel: *mut c_void,
    entry: *const c_void,
    view_tail: *const c_void,
    ver: u64,
    vis: *mut c_void,
    info: &CMapCacheReqInfo,
    anchor: &CSiftColDeltaAnchor,
    key: MapKey,
    req_part_gen: u64,
    ngranules: u32,
    granule: u32,
) -> Result<(bool, *mut c_void), sift_host::SiftError> {
    let (mut watch, built_bloom, base_map, base_gens, base_st, base_recent, has_bytes) =
        MC.with(|c| {
            let mut st = c.borrow_mut();
            let Some(s) = st.slots.get_mut(&key) else {
                return Err(sift_host::SiftError::InvalidParam {
                    msg: "mapcache slot missing".to_owned(),
                });
            };
            s.building = true;
            let bgens: Vec<CMapGenResult> = if key.part_gen == 0 {
                s.part_maps
                    .iter()
                    .map(|(&part_gen, &(map, map_bytes))| CMapGenResult {
                        part_gen,
                        map,
                        map_bytes,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok((
                s.watch,
                s.built_bloom,
                s.get_map(req_part_gen),
                bgens,
                s.writers.settled_through,
                s.writers.recent.clone(),
                s.map_bytes() > 0,
            ))
        })?;
    struct BuildGuard(MapKey);
    impl Drop for BuildGuard {
        fn drop(&mut self) {
            MC.with(|c| {
                if let Some(s) = c.borrow_mut().slots.get_mut(&self.0) {
                    s.building = false;
                }
            });
        }
    }
    let _bg = BuildGuard(key);

    if has_bytes {
        // SAFETY: requests cache budget room.
        let _ = unsafe { sift_cache_room(512 * 1024) };
    }
    let mut sctx = SettledCtx {
        vis,
        snap_type: info.snap_type,
        snap_xmin: info.snap_xmin,
        scan_bytes: info.scan_bytes,
        base_recent: &base_recent,
        added: HashSet::new(),
        last: 0,
        last_is_cur: false,
        last_settled: false,
        own: false,
    };
    let mut out_gens: *mut CMapGenResult = ptr::null_mut();
    let mut out_ngens: c_int = 0;
    let mut skipped_bloom = 0u64;
    let mut cut = false;
    let mut settled_through = base_st;
    let mut own = false;
    let mut stmt_map: *mut c_void = ptr::null_mut();
    let mut advanced = false;
    // SAFETY: runs watch read and collector merge directly in Rust.
    host_try(|eb| unsafe {
        mc_build_slot_rs(
            rel,
            entry,
            view_tail,
            ver,
            vis,
            anchor,
            key.part_gen,
            req_part_gen,
            ngranules,
            granule,
            key.granule,
            built_bloom,
            &mut watch,
            base_map,
            if base_gens.is_empty() {
                ptr::null()
            } else {
                base_gens.as_ptr()
            },
            base_gens.len() as c_int,
            base_st,
            (&raw mut sctx).cast(),
            settled_keep_cb,
            &mut out_gens,
            &mut out_ngens,
            &mut skipped_bloom,
            &mut cut,
            &mut settled_through,
            &mut own,
            &mut stmt_map,
            &mut advanced,
            eb,
        )
    })?;
    let gens_vec = if !out_gens.is_null() && out_ngens > 0 {
        // SAFETY: `out_gens` holds `out_ngens` results from host callback.
        let v = unsafe { core::slice::from_raw_parts(out_gens, out_ngens as usize) }.to_vec();
        // SAFETY: frees temporary PG array.
        unsafe { crate::c_host::sift_host_free(out_gens.cast()) };
        v
    } else {
        Vec::new()
    };
    let mut ok = advanced;
    MC.with(|c| {
        let mut st = c.borrow_mut();
        if let Some(s) = st.slots.get_mut(&key)
            && ok
        {
            for g in gens_vec {
                s.set_map(g.part_gen, g.map, g.map_bytes);
            }
            s.watch = watch;
            s.skipped_bloom |= skipped_bloom;
            advance_max(&mut s.writers.settled_through, settled_through);
            for x in sctx.added {
                s.writers.add(x);
            }
            if key.mvcc {
                s.writers.prune(info.snap_xmin);
            }
            s.own = s.own || own || sctx.own;
            s.cut = cut;
            if s.doomed {
                if !stmt_map.is_null() {
                    // SAFETY: releases discarded map reference.
                    unsafe { sift_col_delta_part_map_unref(stmt_map) };
                    stmt_map = ptr::null_mut();
                }
                ok = false;
            }
        }
    });
    Ok((ok, stmt_map))
}

fn new_empty_slot(key: MapKey, relhash: u32, built_bloom: u64) -> MapSlot {
    MapSlot {
        key,
        relhash,
        own: false,
        map: ptr::null_mut(),
        map_bytes: 0,
        part_maps: HashMap::new(),
        part_maps_bytes: 0,
        watch: CSiftColDeltaWatch::default(),
        built_bloom,
        skipped_bloom: 0,
        writers: MapWriters::default(),
        cut: false,
        appends: 0,
        tail_blk: 0,
        tail_seq: 0,
        counted: false,
        building: false,
        doomed: false,
        tick: 0,
    }
}

/// Entrypoint for `sift_col_delta_mapcache_get`.
///
/// # Safety
/// All pointers must match `sift_col_delta_mapcache_get` ABI.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_mapcache_get(
    rel: *mut c_void,
    entry: *const c_void,
    view_tail: *const c_void,
    ver: u64,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    scope: u32,
    vis: *mut c_void,
    attnum_bloom: u64,
    map_out: *mut *mut c_void,
    settled_out: *mut bool,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut info = CMapCacheReqInfo {
            loc: RelFileLocator::default(),
            relhash: 0,
            part_id: 0,
            entry_flags: 0,
            manifest_blk: 0,
            manifest_gen: 0,
            disk_tail_blk: 0,
            appends: 0,
            recovery: false,
            snap_type: 0,
            serializable: false,
            snap_xmin: 0,
            snap_xmax: 0,
            suboverflowed: false,
            xcnt: 0,
            subxcnt: 0,
            xip: ptr::null(),
            subxip: ptr::null(),
            cache_limit: 0,
            scan_bytes: 0,
        };
        crate::guard::host_try(|eb| {
            // SAFETY: reads request metadata inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_mc_req_info_try(rel, entry, vis, &mut info, eb) }
        })?;
        let snap_ok = !info.serializable
            && (info.snap_type == SNAPSHOT_MVCC
                || info.snap_type == SNAPSHOT_ANY
                || info.snap_type == SNAPSHOT_DIRTY);
        if (view_tail.is_null() && (info.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
            || info.recovery
            || !snap_ok
        {
            // SAFETY: caller provides writable `hit_out`.
            unsafe { *hit_out = false };
            return Ok(());
        }

        let want = if attnum_bloom == 0 {
            ALL_ATTRS
        } else {
            attnum_bloom
        };
        let mvcc = info.snap_type == SNAPSHOT_MVCC;
        let shared_cap = info.cache_limit / 2;
        let mut tail_info = CMapTailInfo::default();
        let mut have_tail = false;
        if !view_tail.is_null() {
            // SAFETY: extracts tail view info.
            host_try(|eb| unsafe {
                sift_r3_mc_tail_info_try(rel, entry, view_tail, &mut tail_info, eb)
            })?;
            have_tail = true;
        }
        let shared = scope == PG_UINT32_MAX
            && mvcc
            && (!have_tail || usize::from(tail_info.anchor.npages) * BLCKSZ <= shared_cap);
        let mut key = MapKey {
            part_id: info.part_id,
            part_gen: if shared { 0 } else { part_gen },
            loc: info.loc,
            granule: scope,
            mvcc,
        };

        let fast_hit = MC.with(|c| {
            let mut st = c.borrow_mut();
            let s = st.slots.get(&key)?;
            if (have_tail || key.mvcc)
                && slot_hit(
                    s,
                    entry,
                    &info,
                    if have_tail { Some(&tail_info) } else { None },
                )
                && (want & s.skipped_bloom) == 0
                && slot_settled_for(s, &info, vis)
            {
                let mut pm_ref: *mut c_void = ptr::null_mut();
                // SAFETY: checks `ngranules` and takes map ref.
                if !unsafe {
                    sift_r3_mc_map_ref_checked(s.get_map(part_gen), ngranules, &mut pm_ref)
                } {
                    return Some(None);
                }
                if let Some(sm) = st.slots.get_mut(&key) {
                    sm.widen(want);
                }
                st.touch(&key);
                return Some(Some(pm_ref));
            }
            None
        });
        if let Some(res) = fast_hit {
            // SAFETY: caller provides writable outputs.
            unsafe {
                match res {
                    Some(pm) => {
                        *map_out = pm;
                        *settled_out = true;
                        *hit_out = true;
                    }
                    None => *hit_out = false,
                }
            }
            return Ok(());
        }

        if !have_tail {
            crate::guard::host_try(|eb| {
                // SAFETY: reads part tail inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_mc_tail_info_try(rel, entry, ptr::null(), &mut tail_info, eb) }
            })?;
        }
        if !tail_info.has_col_delta || !tail_info.anchor_ok {
            // SAFETY: caller provides writable `hit_out`.
            unsafe { *hit_out = false };
            return Ok(());
        }

        let need_init = MC.with(|c| !core::mem::replace(&mut c.borrow_mut().initialized, true));
        if need_init {
            // SAFETY: registers PG cache/inval/xact callbacks once.
            unsafe { sift_r3_mc_register_hooks() };
        }

        if shared && usize::from(tail_info.anchor.npages) * BLCKSZ > shared_cap {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
            key.part_gen = part_gen;
        }

        let mut need_open = false;
        let settled_ok = MC.with(|c| {
            let mut st = c.borrow_mut();
            if let Some(s) = st.slots.get(&key)
                && (s.watch.npages > c_int::from(tail_info.anchor.npages)
                    || s.tail_blk != tail_info.tail_blk)
            {
                st.drop_slot(&key);
            }
            if let Some(s) = st.slots.get_mut(&key) {
                if !slot_settled_for(s, &info, vis) {
                    return false;
                }
                s.widen(want);
            } else {
                need_open = true;
            }
            true
        });
        if !settled_ok {
            // SAFETY: caller provides writable `hit_out`.
            unsafe { *hit_out = false };
            return Ok(());
        }
        if need_open {
            if !key.mvcc && key.granule != PG_UINT32_MAX {
                MC.with(|c| c.borrow_mut().cap_evict(None, true, shared_cap / 16));
            }
            // SAFETY: reserves cache room.
            let _ = unsafe { sift_cache_room(512 * 1024) };
            MC.with(|c| {
                let mut st = c.borrow_mut();
                st.slots
                    .insert(key, new_empty_slot(key, info.relhash, want));
                st.lru.push_back(key);
            });
        }

        let other_key = MapKey {
            mvcc: !key.mvcc,
            ..key
        };
        MC.with(|c| {
            let mut st = c.borrow_mut();
            let from_opt = st.slots.get(&other_key).cloned();
            let Some(from) = from_opt else { return };
            let Some(s) = st.slots.get_mut(&key) else {
                return;
            };
            if (from.own && s.key.mvcc)
                || ((s.built_bloom | want) & !from.built_bloom) != 0
                || (want & from.skipped_bloom) != 0
                || !watch_ahead(&from.watch, &s.watch)
                || from.watch.npages > c_int::from(tail_info.anchor.npages)
                || !slot_settled_for(&from, &info, vis)
            {
                return;
            }
            s.clear_maps();
            if s.key.part_gen != 0 {
                // SAFETY: takes additional ref on shared map.
                let r = unsafe { sift_r3_mc_map_ref(from.map) };
                s.set_map(s.key.part_gen, r, from.map_bytes);
            } else {
                for (&pg, &(m, mb)) in &from.part_maps {
                    if !m.is_null() {
                        // SAFETY: takes additional ref on shared map.
                        let r = unsafe { sift_r3_mc_map_ref(m) };
                        s.set_map(pg, r, mb);
                    }
                }
            }
            s.watch = from.watch;
            s.built_bloom = from.built_bloom;
            s.skipped_bloom = from.skipped_bloom;
            s.writers.clear();
            s.writers.settled_through = from.writers.settled_through;
            if from.writers.max_recent != 0 {
                advance_max(&mut s.writers.settled_through, from.writers.max_recent);
            }
            s.own = from.own;
            s.cut = from.cut;
            s.appends = from.appends;
            s.counted = from.counted;
        });

        let hit_now = MC.with(|c| {
            let st = c.borrow();
            st.slots
                .get(&key)
                .is_some_and(|s| slot_hit(s, entry, &info, Some(&tail_info)))
        });
        let mut result_map: *mut c_void = ptr::null_mut();
        let mut advanced = true;
        if hit_now {
            let ok = MC.with(|c| {
                let st = c.borrow();
                st.slots.get(&key).is_some_and(|s| {
                    // SAFETY: checks `ngranules` and takes ref.
                    unsafe {
                        sift_r3_mc_map_ref_checked(s.get_map(part_gen), ngranules, &mut result_map)
                    }
                })
            });
            if !ok {
                // SAFETY: caller provides writable `hit_out`.
                unsafe { *hit_out = false };
                return Ok(());
            }
        } else {
            MC.with(|c| c.borrow_mut().touch(&key));
            let (ok1, m1) = advance_slot(
                rel,
                entry,
                view_tail,
                ver,
                vis,
                &info,
                &tail_info.anchor,
                key,
                part_gen,
                ngranules,
                granule,
            )?;
            advanced = ok1;
            result_map = m1;
            let retry_want = if !advanced {
                MC.with(|c| {
                    let st = c.borrow();
                    st.slots
                        .get(&key)
                        .filter(|s| s.watch.npages > 0)
                        .map(|s| s.built_bloom)
                })
            } else {
                None
            };
            if let Some(rw) = retry_want {
                MC.with(|c| {
                    let mut st = c.borrow_mut();
                    st.drop_slot(&key);
                    st.slots.insert(key, new_empty_slot(key, info.relhash, rw));
                    st.lru.push_back(key);
                });
                let (ok2, m2) = advance_slot(
                    rel,
                    entry,
                    view_tail,
                    ver,
                    vis,
                    &info,
                    &tail_info.anchor,
                    key,
                    part_gen,
                    ngranules,
                    granule,
                )?;
                advanced = ok2;
                result_map = m2;
            }
        }
        if !advanced {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
            // SAFETY: caller provides writable `hit_out`.
            unsafe { *hit_out = false };
            return Ok(());
        }
        let (is_cut, is_pt, s_bytes) = MC.with(|c| {
            let mut st = c.borrow_mut();
            if !hit_now && let Some(s) = st.slots.get_mut(&key) {
                s.appends = info.appends;
                s.tail_blk = tail_info.tail_blk;
                s.tail_seq = tail_info.tail_seq;
                s.counted = true;
            }
            st.touch(&key);
            let s = &st.slots[&key];
            (s.cut, s.is_point(), s.map_bytes())
        });
        if is_pt {
            MC.with(|c| c.borrow_mut().cap_evict(Some(&key), true, shared_cap / 16));
        }
        MC.with(|c| c.borrow_mut().cap_evict(Some(&key), false, shared_cap));
        // SAFETY: commits cache budget accounting.
        if s_bytes > shared_cap || !unsafe { sift_r3_mc_cache_commit() } {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
        }
        // SAFETY: caller provides writable outputs.
        unsafe {
            *map_out = result_map;
            *settled_out = !is_cut;
            *hit_out = true;
        }
        Ok(())
    })
}
