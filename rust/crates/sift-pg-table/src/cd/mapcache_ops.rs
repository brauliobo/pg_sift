use crate::cd::maint_orch::{McBuildSlotCtx, mc_build_slot_rs};
use crate::cd::mapcache::{
    ALL_ATTRS, BLCKSZ, CMapCacheReqInfo, CMapGenResult, CSiftColDeltaWatch, MC, MapKey, MapSlot, PG_UINT32_MAX,
    SettledCtx, advance_max, sift_cache_room, sift_r3_mc_cache_commit, sift_r3_mc_map_ref, sift_r3_mc_map_ref_checked,
    sift_r3_mc_register_hooks, sift_r3_mc_req_info_try, sift_r3_mc_tail_info_try, slot_hit, slot_settled_for,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{SIFT_PARTENTRY_HAS_COL_DELTA, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::borrow::PgRef;
use std::collections::{HashMap, HashSet};
fn watch_ahead(from: &CSiftColDeltaWatch, s: &CSiftColDeltaWatch) -> bool {
    from.npages > s.npages
        || (from.npages == s.npages
            && from.blk == s.blk
            && from.head.generation == s.head.generation
            && from.head.used > s.head.used)
}
unsafe fn advance_slot(
    rel: &sift_abi::HostRel,
    entry_tail: (*const c_void, *const c_void),
    ver_vis: (u64, *mut c_void),
    info: &CMapCacheReqInfo,
    anchor: &CSiftColDeltaAnchor,
    key: MapKey,
    target: (u64, u32, u32),
) -> Result<(bool, *mut c_void), sift_host::SiftError> {
    let (entry, view_tail) = entry_tail;
    let (ver, vis) = ver_vis;
    let (req_part_gen, ngranules, granule) = target;
    unsafe {
        let (mut watch, built_bloom, base_map, base_gens, base_st, base_recent, has_bytes) = MC.with(|c| {
            let mut st = c.borrow_mut();
            let Some(s) = st.slots.get_mut(&key) else {
                return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::InvalidParam {
                    msg: "mapcache slot missing".to_owned(),
                }));
            };
            s.building = true;
            let bgens: Vec<CMapGenResult> = if key.part_gen == 0 {
                s.part_maps
                    .iter()
                    .map(|(&part_gen, &(map, map_bytes))| CMapGenResult { part_gen, map, map_bytes })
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
            let _ = sift_cache_room(512 * 1024);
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
            error: None,
        };
        let build = {
            mc_build_slot_rs(McBuildSlotCtx {
                rel: rel.as_ptr(),
                e: entry,
                vt: view_tail,
                ver,
                vis,
                a: anchor,
                spg: key.part_gen,
                rpg: req_part_gen,
                ng: ngranules,
                g: granule,
                sg: key.granule,
                bbloom: built_bloom,
                w: &mut watch,
                bmap: base_map,
                bgens: &base_gens,
                bst: base_st,
                sk: &mut sctx,
            })?
        };
        let Some(mut build) = build else {
            return Ok((false, ptr::null_mut()));
        };
        if let Some(error) = build.keep_error.take() {
            return Err(error);
        }
        let ok = MC.with(|c| {
            let mut st = c.borrow_mut();
            let Some(s) = st.slots.get_mut(&key) else { return false };
            for g in build.gens.drain(..) {
                s.set_map(g.part_gen, g.map, g.map_bytes);
            }
            s.watch = watch;
            s.skipped_bloom |= build.skipped_bloom;
            advance_max(&mut s.writers.settled_through, build.settled_through);
            for x in build.added.drain() {
                s.writers.add(x);
            }
            if key.mvcc {
                s.writers.prune(info.snap_xmin);
            }
            s.own |= build.own;
            s.cut = build.cut;
            !s.doomed
        });
        let stmt_map = if ok { core::mem::take(&mut build.stmt_map) } else { ptr::null_mut() };
        Ok((ok, stmt_map))
    }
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
        watch: crate::cd::mapcache::CSiftColDeltaWatch::default(),
        built_bloom,
        skipped_bloom: 0,
        writers: crate::cd::mapcache::MapWriters::default(),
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
#[derive(Debug)]
pub struct ColDeltaMapcacheGetReq<'a0, 'a1> {
    pub rel: *mut sift_abi::HostRel,
    pub entry: *const c_void,
    pub view_tail: *const c_void,
    pub ver: u64,
    pub part_gen: u64,
    pub ngranules: u32,
    pub granule: u32,
    pub scope: u32,
    pub vis: *mut c_void,
    pub attnum_bloom: u64,
    pub map_out: &'a0 mut *mut c_void,
    pub settled_out: &'a1 mut bool,
    pub hit_out: *mut bool,
}
pub fn sift_rs_col_delta_mapcache_get(
    ColDeltaMapcacheGetReq {
        rel,
        entry,
        view_tail,
        ver,
        part_gen,
        ngranules,
        granule,
        scope,
        vis,
        attnum_bloom,
        map_out,
        settled_out,
        hit_out,
    }: ColDeltaMapcacheGetReq<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let info = sift_r3_mc_req_info_try(&*rel, &*entry.cast(), &*vis.cast());
        let snap_ok = !info.serializable
            && (info.snap_type == SNAPSHOT_MVCC || info.snap_type == SNAPSHOT_ANY || info.snap_type == SNAPSHOT_DIRTY);
        if (view_tail.is_null() && (info.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0) || info.recovery || !snap_ok
        {
            *hit_out = false;
            return Ok(());
        }
        let want = if attnum_bloom == 0 { ALL_ATTRS } else { attnum_bloom };
        let mvcc = info.snap_type == SNAPSHOT_MVCC;
        let shared_cap = info.cache_limit / 2;
        let mut tail_info = crate::cd::mapcache::CMapTailInfo::default();
        let mut have_tail = false;
        if !view_tail.is_null() {
            tail_info = sift_r3_mc_tail_info_try(&*rel, &*entry.cast(), Some(&*view_tail.cast()))?;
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
            let Some(s) = st.slots.get(&key) else { return Ok(None) };
            if (have_tail || key.mvcc)
                && slot_hit(s, &*entry.cast(), &info, if have_tail { Some(&tail_info) } else { None })
                && (want & s.skipped_bloom) == 0
                && slot_settled_for(s, &info, &*vis.cast())?
            {
                let pm_ref = s.get_map(part_gen);
                if !sift_r3_mc_map_ref_checked(PgRef::from_raw(pm_ref.cast()), ngranules) {
                    return Ok(Some(None));
                }
                if let Some(sm) = st.slots.get_mut(&key) {
                    sm.widen(want);
                }
                st.touch(&key);
                return Ok(Some(Some(pm_ref)));
            }
            Ok::<_, sift_host::SiftError>(None)
        })?;
        if let Some(res) = fast_hit {
            match res {
                Some(pm) => {
                    *map_out = pm;
                    *settled_out = true;
                    *hit_out = true;
                }
                None => *hit_out = false,
            }
            return Ok(());
        }
        if !have_tail {
            tail_info = sift_r3_mc_tail_info_try(&*rel, &*entry.cast(), None)?;
        }
        if !tail_info.has_col_delta || !tail_info.anchor_ok {
            *hit_out = false;
            return Ok(());
        }
        let need_init = MC.with(|c| !core::mem::replace(&mut c.borrow_mut().initialized, true));
        if need_init {
            sift_r3_mc_register_hooks();
        }
        if shared && usize::from(tail_info.anchor.npages) * BLCKSZ > shared_cap {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
            key.part_gen = part_gen;
        }
        let mut need_open = false;
        let settled_ok = MC.with(|c| {
            let mut st = c.borrow_mut();
            if let Some(s) = st.slots.get(&key)
                && (s.watch.npages > c_int::from(tail_info.anchor.npages) || s.tail_blk != tail_info.tail_blk)
            {
                st.drop_slot(&key);
            }
            if let Some(s) = st.slots.get_mut(&key) {
                if !slot_settled_for(s, &info, &*vis.cast())? {
                    return Ok(false);
                }
                s.widen(want);
            } else {
                need_open = true;
            }
            Ok::<_, sift_host::SiftError>(true)
        })?;
        if !settled_ok {
            *hit_out = false;
            return Ok(());
        }
        if need_open {
            if !key.mvcc && key.granule != PG_UINT32_MAX {
                MC.with(|c| c.borrow_mut().cap_evict(None, true, shared_cap / 16));
            }
            let _ = sift_cache_room(512 * 1024);
            MC.with(|c| {
                let mut st = c.borrow_mut();
                st.slots.insert(key, new_empty_slot(key, info.relhash, want));
                st.lru.push_back(key);
            });
        }
        let other_key = MapKey { mvcc: !key.mvcc, ..key };
        MC.with(|c| {
            let mut st = c.borrow_mut();
            let from_opt = st.slots.get(&other_key).cloned();
            let Some(from) = from_opt else { return Ok(()) };
            let Some(s) = st.slots.get_mut(&key) else {
                return Ok(());
            };
            if (from.own && s.key.mvcc)
                || ((s.built_bloom | want) & !from.built_bloom) != 0
                || (want & from.skipped_bloom) != 0
                || !watch_ahead(&from.watch, &s.watch)
                || from.watch.npages > c_int::from(tail_info.anchor.npages)
                || !slot_settled_for(&from, &info, &*vis.cast())?
            {
                return Ok(());
            }
            s.clear_maps();
            if s.key.part_gen != 0 {
                sift_r3_mc_map_ref(PgRef::from_raw(from.map.cast()));
                s.set_map(s.key.part_gen, from.map, from.map_bytes);
            } else {
                for (&pg, &(m, mb)) in &from.part_maps {
                    if !m.is_null() {
                        sift_r3_mc_map_ref(PgRef::from_raw(m.cast()));
                        s.set_map(pg, m, mb);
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
            Ok::<_, sift_host::SiftError>(())
        })?;
        let hit_now = MC.with(|c| {
            let st = c.borrow();
            st.slots.get(&key).is_some_and(|s| slot_hit(s, &*entry.cast(), &info, Some(&tail_info)))
        });
        let (mut result_map, mut advanced) = (ptr::null_mut(), true);
        if hit_now {
            let ok = MC.with(|c| {
                let st = c.borrow();
                st.slots.get(&key).is_some_and(|s| {
                    result_map = s.get_map(part_gen);
                    sift_r3_mc_map_ref_checked(PgRef::from_raw(result_map.cast()), ngranules)
                })
            });
            if !ok {
                *hit_out = false;
                return Ok(());
            }
        } else {
            MC.with(|c| c.borrow_mut().touch(&key));
            let (ok1, m1) = advance_slot(
                sift_pg_base::pg::held(rel),
                (entry, view_tail),
                (ver, vis),
                &info,
                &tail_info.anchor,
                key,
                (part_gen, ngranules, granule),
            )?;
            advanced = ok1;
            result_map = m1;
            let retry_want = if !advanced {
                MC.with(|c| {
                    let st = c.borrow();
                    st.slots.get(&key).filter(|s| s.watch.npages > 0).map(|s| s.built_bloom)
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
                    &*rel,
                    (entry, view_tail),
                    (ver, vis),
                    &info,
                    &tail_info.anchor,
                    key,
                    (part_gen, ngranules, granule),
                )?;
                advanced = ok2;
                result_map = m2;
            }
        }
        if !advanced {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
            *hit_out = false;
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
        if s_bytes > shared_cap || !sift_r3_mc_cache_commit() {
            MC.with(|c| c.borrow_mut().drop_slot(&key));
        }
        *map_out = result_map;
        *settled_out = !is_cut;
        *hit_out = true;
        Ok(())
    }
}
