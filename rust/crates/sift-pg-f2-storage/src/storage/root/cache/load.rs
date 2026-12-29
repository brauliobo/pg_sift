use super::*;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::root::pg_prims::mf_read_parts;
use crate::f2::storage::root::tail::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_bytes,
};
use crate::guard::opt_slice;
use crate::host::sift_cache_limit_bytes;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SIFT_PARTENTRY_HAS_COL_DELTA;
use sift_pg_base::zero::FromZeros;
#[inline]
fn partlist_unchanged(old_e: &CSiftPartitionEntry, new_e: &CSiftPartitionEntry) -> bool {
    old_e.nparts == new_e.nparts
        && old_e.total_rows == new_e.total_rows
        && old_e.total_dead == new_e.total_dead
        && old_e.total_bytes == new_e.total_bytes
        && old_e.l0_count == new_e.l0_count
        && old_e.l1_count_low == new_e.l1_count_low
        && (old_e.flags & !SIFT_PARTENTRY_HAS_COL_DELTA)
            == (new_e.flags & !SIFT_PARTENTRY_HAS_COL_DELTA)
}
unsafe fn load_snap(
    s: *mut CSiftPlanSnapshot,
    prev: *const CSiftPlanSnapshot,
    rel: *mut HostRel,
    registry: &CShmIndexMeta,
    is_unique: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let src = if !prev.is_null() {
            prev
        } else {
            s.cast_const()
        };
        leaf::f2r_visit_load();
        let mut at = *registry;
        let mut scopes = ptr::null_mut();
        let mut nscopes: c_int = 0;
        let mut scratch = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        crate::f2::storage::common::check_eb(
            sift_f2s3_chk_mcxt_create_try(
                c"sift plan snapshot read".as_ptr(),
                &mut scratch,
                &mut eb,
            ),
            &eb,
        )?;
        let caller = sift_f2s3_chk_mcxt_switch(scratch);
        let res = (|| -> Result<bool, SiftError> {
            let struct_guard = crate::f2::manifest::mf::rt_read::StructReadGuard::begin(rel)?;
            let mut mr: CSiftManifestRead = FromZeros::new_zeroed();
            sift_f2s3_cache_read_dir_try(rel, &mut at, &mut mr, &mut scopes, &mut nscopes)?;
            let sn = usize::try_from((*src).npartitions).unwrap_or(0);
            let nn = usize::try_from(mr.n).unwrap_or(0);
            let ns = usize::try_from(nscopes).unwrap_or(0);
            let mr_ents = opt_slice(mr.entries, nn);
            leaf::f2r_visit_admit_directory();
            let nper: Vec<u32> = mr_ents.iter().map(|e| e.nparts).collect();
            let dir_bytes = sift_f2rs_admit_directory_bytes(
                mr.n,
                nscopes,
                nper.as_ptr(),
                size_of::<CSiftPlanSnapshot>(),
                size_of::<CSiftManifestScopeRef>(),
                size_of::<CPlanPartList>(),
                size_of::<CSiftPartitionEntry>(),
                size_of::<CSiftPartDesc>(),
            );
            let room_ok = leaf::f2r_cache_room(dir_bytes as usize);
            let admitted = (dir_bytes as usize) <= sift_cache_limit_bytes() && room_ok;
            let scx = (*s).cx;
            sift_f2s3_chk_mcxt_switch(scx.cast());
            let lists = alloc_in(scx.cast(), nn.max(1) * size_of::<CPlanPartList>(), true)?
                .cast::<CPlanPartList>();
            let mut reused = vec![false; sn.max(1)];
            if sn > 0 {
                let src_ref = &*src;
                let mut old_pids = Vec::with_capacity(sn);
                let mut old_gens = Vec::with_capacity(sn);
                for k in 0..sn {
                    let pid = if !src_ref.part_id_ht.is_null() {
                        (*src_ref.partitions.add(k)).part_id
                    } else {
                        (*src_ref.partlists.add(k)).part_id
                    };
                    old_pids.push(pid);
                    old_gens.push((*src_ref.partlists.add(k)).manifest_gen);
                }
                let new_pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                let new_gens: Vec<u64> = mr_ents.iter().map(|e| e.manifest_gen).collect();
                let mut matches = vec![-1i32; nn.max(1)];
                let ht_len = if src_ref.part_id_ht.is_null() {
                    0
                } else {
                    src_ref.part_id_mask + 1
                };
                sift_f2_agg::f2_root::cache_plan::match_reused_partlists(
                    &old_pids,
                    &old_gens,
                    (ht_len > 0).then(|| {
                        (
                            opt_slice(src_ref.part_id_ht, ht_len as usize),
                            src_ref.part_id_mask,
                        )
                    }),
                    &new_pids,
                    &new_gens,
                    &mut matches[..nn],
                    &mut reused[..sn],
                );
                if !src_ref.partitions.is_null() {
                    let old_ents = opt_slice(src_ref.partitions, sn);
                    let ht_opt = (ht_len > 0).then(|| {
                        (
                            opt_slice(src_ref.part_id_ht, ht_len as usize),
                            src_ref.part_id_mask,
                        )
                    });
                    for (i, m) in matches.iter_mut().enumerate().take(nn) {
                        if *m >= 0 {
                            continue;
                        }
                        let k_opt = if let Some((ht, mask)) = ht_opt {
                            sift_f2_agg::f2_root::cache_plan::lookup_part_id(
                                &old_pids,
                                ht,
                                mask,
                                new_pids[i],
                            )
                        } else {
                            old_pids.iter().position(|&pid| pid == new_pids[i])
                        };
                        if let Some(k) = k_opt
                            && !reused[k]
                            && partlist_unchanged(&old_ents[k], &mr_ents[i])
                        {
                            *m = k as i32;
                            reused[k] = true;
                        }
                    }
                }
                let do_copy = !prev.is_null();
                for (i, &m) in matches.iter().enumerate().take(nn) {
                    if m >= 0 {
                        let k = m as usize;
                        reused[k] = true;
                        let mut pl = *src_ref.partlists.add(k);
                        pl.manifest_gen = mr_ents[i].manifest_gen;
                        if do_copy && !pl.parts.is_null() && pl.nparts > 0 {
                            let bytes = (pl.nparts as usize) * size_of::<CSiftPartDesc>();
                            let dup = alloc_in(scx.cast(), bytes, false)?.cast::<CSiftPartDesc>();
                            ptr::copy_nonoverlapping(pl.parts, dup, pl.nparts as usize);
                            pl.parts = dup;
                        }
                        *lists.add(i) = pl;
                    }
                }
            }
            for (i, ent) in mr_ents.iter().enumerate() {
                let pl = &mut *lists.add(i);
                if !pl.parts.is_null() {
                    continue;
                }
                pl.part_id = ent.part_id;
                pl.manifest_gen = ent.manifest_gen;
                if ent.nparts == 0 {
                    continue;
                }
                let (pptr, np) = mf_read_parts(rel, ent)?;
                pl.parts = pptr.cast::<CSiftPartDesc>();
                pl.nparts = np;
                leaf::f2r_count_partlists_read();
            }
            drop(struct_guard);
            let sr = &mut *s;
            let scope_maps = if sr.scope_maps.is_null() || ns == 0 {
                ptr::null_mut()
            } else {
                let elem_sz = sift_f2s3_cache_scope_map_sizeof();
                let next = alloc_in(scx.cast(), ns * elem_sz, true)?;
                let nsm = usize::try_from(sr.nscope_maps).unwrap_or(0);
                if nsm > 0 {
                    let mut old_loaded = vec![false; nsm];
                    let mut old_ords = vec![0u16; nsm];
                    let mut old_gens = vec![0u64; nsm];
                    for k in 0..nsm {
                        let m = sr.scope_maps.byte_add(k * elem_sz);
                        sift_f2s3_cache_scope_map_key(
                            m,
                            &mut old_loaded[k],
                            &mut old_ords[k],
                            &mut old_gens[k],
                        );
                    }
                    let sc_sl = opt_slice(scopes, ns);
                    let new_ords: Vec<u16> = sc_sl.iter().map(|r| r.scope_ord).collect();
                    let new_gens: Vec<u64> = sc_sl.iter().map(|r| r.meta_gen).collect();
                    let mut idx = vec![-1i32; ns];
                    sift_f2_agg::f2_root::cache_plan::match_next_scope_maps(
                        &old_loaded,
                        &old_ords,
                        &old_gens,
                        &new_ords,
                        &new_gens,
                        &mut idx,
                    );
                    for (i, &k) in idx.iter().enumerate() {
                        if k >= 0 {
                            ptr::copy_nonoverlapping(
                                sr.scope_maps.cast::<u8>().add((k as usize) * elem_sz),
                                next.cast::<u8>().add(i * elem_sz),
                                elem_sz,
                            );
                        }
                    }
                }
                next
            };
            let entries = alloc_in(
                scx.cast(),
                nn.max(1) * size_of::<CSiftPartitionEntry>(),
                false,
            )?
            .cast::<CSiftPartitionEntry>();
            let kept = alloc_in(
                scx.cast(),
                ns.max(1) * size_of::<CSiftManifestScopeRef>(),
                false,
            )?
            .cast::<CSiftManifestScopeRef>();
            if nn > 0 {
                ptr::copy_nonoverlapping(mr.entries, entries, nn);
            }
            if ns > 0 {
                ptr::copy_nonoverlapping(scopes, kept, ns);
            }
            let mut part_id_ht = ptr::null_mut();
            let mut part_id_mask = 0u32;
            if mr.n > PART_ID_HT_MIN_PARTITIONS {
                let sz = sift_f2rs_part_id_table_len(mr.n);
                part_id_ht = alloc_in(scx.cast(), (sz as usize) * size_of::<u32>(), true)?.cast();
                part_id_mask = sz - 1;
                let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                sift_f2_agg::f2_root::cache_plan::build_part_id_table(
                    &pids,
                    crate::guard::opt_slice_mut(part_id_ht, sz as usize),
                );
            }
            let src_ref = &*src;
            let mut new_nparts = 0u32;
            for i in 0..nn {
                new_nparts += (*lists.add(i)).nparts.max(0) as u32;
            }
            let mut sampled = [F2RsPartKeyC {
                part_gen: 0,
                header_blk: 0,
            }; 16];
            let nsam = src_ref.card_nsampled.clamp(0, 16) as usize;
            for k in 0..nsam {
                sampled[k] = F2RsPartKeyC {
                    part_gen: src_ref.card_sampled[k].part_gen,
                    header_blk: src_ref.card_sampled[k].header_blk,
                };
            }
            let mut live = Vec::with_capacity(new_nparts as usize);
            for pl in opt_slice(lists, nn) {
                for j in 0..usize::try_from(pl.nparts).unwrap_or(0) {
                    let d = &*pl.parts.add(j);
                    live.push(F2RsPartKeyC {
                        part_gen: d.part_gen,
                        header_blk: d.header_blk,
                    });
                }
            }
            let km = F2RsCardKeepMetaC {
                card_built: src_ref.card_built,
                card_view_present: !src_ref.card_view.is_null(),
                card_version: src_ref.card_version,
                card_live_rows: src_ref.card_live_rows,
                card_nparts: src_ref.card_nparts,
                old_manifest_version: src_ref.manifest_version,
                old_total_rows: src_ref.total_rows,
                old_total_dead: src_ref.total_dead,
                old_total_bytes: src_ref.total_bytes,
                new_manifest_version: at.manifest_version,
                new_total_rows: at.total_rows,
                new_total_dead: at.total_dead,
                new_total_bytes: at.total_bytes,
                old_npartitions: src_ref.npartitions.max(0) as u32,
                new_npartitions: mr.n.max(0) as u32,
                new_nparts,
            };
            let mut new_card_version = 0u64;
            let keep_card = sift_f2rs_should_keep_card_view(
                &km,
                &reused[..sn],
                &sampled[..nsam],
                &live,
                &mut new_card_version,
            );
            let mut parts_fp = 0u64;
            let mut vis_fp = 0u64;
            if is_unique {
                leaf::f2r_visit_fingerprint();
                let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                let mut nper_fp = Vec::with_capacity(nn);
                let mut fp_parts = Vec::with_capacity(new_nparts as usize);
                for pl in opt_slice(lists, nn) {
                    let np = usize::try_from(pl.nparts).unwrap_or(0);
                    nper_fp.push(np as u32);
                    for d in opt_slice(pl.parts, np) {
                        fp_parts.push(F2RsPartFpEntryC {
                            part_gen: d.part_gen,
                            header_blk: d.header_blk,
                            min_xid: d.min_xid,
                            dv_blk: d.dv_blk,
                            dv_gen: d.dv_gen,
                            flags: d.flags,
                            ext_flags: d.ext_flags,
                        });
                    }
                }
                let mut visited = 0u64;
                sift_f2rs_fingerprint_plan_parts(
                    &pids,
                    &nper_fp,
                    &fp_parts,
                    &mut parts_fp,
                    &mut vis_fp,
                    &mut visited,
                );
                leaf::f2r_count_unique_warm_fp_part(visited);
            }
            if prev.is_null() {
                for k in 0..usize::try_from(sr.npartitions).unwrap_or(0) {
                    if !reused[k] {
                        let pp = (*sr.partlists.add(k)).parts;
                        if !pp.is_null() {
                            pg_free(pp);
                        }
                    }
                }
                if keep_card {
                    sr.card_version = new_card_version;
                }
            } else if keep_card {
                let p_mut = prev.cast_mut();
                let mut acts = empty_actions();
                let mut lst = CPlanViewState::default();
                let mut more = false;
                let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
                let nact = sift_rs_plan_cache_share_card(
                    ensure_lifecycle(p_mut),
                    ensure_lifecycle(s),
                    cache_cx,
                    &mut lst,
                    acts.as_mut_ptr(),
                    SIFT_PLAN_ACT_BATCH,
                    &mut more,
                );
                sync_lifecycle(&mut *s, &lst);
                apply_plan_actions(&acts[..nact], more);
                sr.card_view = src_ref.card_view;
                sr.card_built = src_ref.card_built;
                sr.card_schema_hash = src_ref.card_schema_hash;
                sr.card_version = new_card_version;
                sr.card_live_rows = src_ref.card_live_rows;
                sr.card_nparts = src_ref.card_nparts;
                sr.card_nsampled = src_ref.card_nsampled;
                if nsam > 0 {
                    sr.card_sampled[..nsam].copy_from_slice(&src_ref.card_sampled[..nsam]);
                }
            }
            if !keep_card {
                sift_plan_card_replace(s, ptr::null_mut());
                sr.card_view = ptr::null_mut();
                sr.card_built = false;
                sr.card_nsampled = 0;
            }
            for old_ptr in [
                sr.partlists.cast(),
                sr.partitions.cast(),
                sr.scopes.cast(),
                sr.part_id_ht.cast(),
                sr.scope_maps,
            ] {
                if !old_ptr.is_null() {
                    pg_free(old_ptr);
                }
            }
            sr.scope_maps = scope_maps;
            sr.nscope_maps = if !scope_maps.is_null() { nscopes } else { 0 };
            if !sr.preagg.is_null() {
                sift_f2s3_cache_preagg_free(sr.preagg.cast());
                sr.preagg = ptr::null_mut();
            }
            sr.part_id_ht = part_id_ht;
            sr.part_id_mask = part_id_mask;
            sr.partitions = entries;
            sr.partlists = lists;
            sr.npartitions = mr.n;
            sr.fingerprinted = is_unique;
            if is_unique {
                sr.parts_fp = parts_fp;
                sr.visibility_fp = vis_fp;
            }
            sr.tails = ptr::null_mut();
            sr.tail_stats_cached = false;
            sr.scopes = kept;
            sr.nscopes = nscopes;
            sr.manifest_version = at.manifest_version;
            sr.scope_dir_gen = at.scope_dir_gen;
            sr.total_rows = at.total_rows;
            sr.total_dead = at.total_dead;
            sr.total_bytes = at.total_bytes;
            Ok(admitted)
        })();
        sift_f2s3_chk_mcxt_switch(caller);
        pg_mcxt_delete(scratch);
        let admitted = res?;
        let sz = sift_f2s3_tail_mcxt_bytes((*s).cx.cast(), true);
        (*s).size = sz;
        Ok(admitted && sz <= sift_cache_limit_bytes())
    }
}
pub(super) unsafe fn build_snap(
    mut s: *mut CSiftPlanSnapshot,
    prev: *const CSiftPlanSnapshot,
    rel: *mut HostRel,
    meta: &CShmIndexMeta,
    mcxt: *mut sift_abi::HostMemCtx,
    env: &F2CacheEnv,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    let cold = s.is_null();
    let mut st = CPlanViewState::default();
    if cold {
        let old = unsafe { sift_f2s3_chk_mcxt_switch(mcxt) };
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let cst = unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift cache plan snapshot".as_ptr(), &mut cx, &mut eb)
        };
        unsafe { sift_f2s3_chk_mcxt_switch(old) };
        sift_pg_base::pg::error::check_status(cst, &eb)?;
        s = unsafe { alloc_in(cx, size_of::<CSiftPlanSnapshot>(), true)? }.cast();
        let sr = unsafe { &mut *s };
        sr.locator = env.locator;
        sr.cx = cx.cast();
        sr.lifecycle_id = unsafe { sift_rs_plan_cache_register(cx) };
        let rst =
            unsafe { sift_host_mcxt_register_cb(cx, snap_card_release_cb, s.cast(), &mut eb) };
        sift_pg_base::pg::error::check_status(rst, &eb)?;
    } else {
        let id = unsafe { ensure_lifecycle(s) };
        if !sift_rs_plan_cache_is_retired(id) {
            CACHE.with(|c| c.borrow_mut().unlink(s));
        }
        if unsafe { sift_rs_plan_cache_unlink_for_refresh(id, &mut st) } {
            unsafe { sync_lifecycle(&mut *s, &st) };
        }
        unsafe {
            leaf::f2r_cache_adopt_in((*s).cx, mcxt);
            leaf::f2r_count_refreshes();
        }
    }
    if unsafe { !load_snap(s, prev, rel, meta, env.is_unique)? } {
        if unsafe { sift_rs_plan_cache_mark_private(ensure_lifecycle(s), false, &mut st) } {
            unsafe { sync_lifecycle(&mut *s, &st) };
        }
        if cold {
            unsafe { leaf::f2r_count_private_builds() };
        }
        return Ok(s);
    }
    let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
    unsafe { leaf::f2r_cache_adopt_in((*s).cx, cache_cx) };
    let key = LocKey::of(unsafe { (*s).locator });
    CACHE.with(|c| {
        let mut st_c = c.borrow_mut();
        st_c.by_loc.insert(key, s);
        st_c.touch(s);
    });
    if unsafe { sift_rs_plan_cache_mark_live(ensure_lifecycle(s), &mut st) } {
        unsafe { sync_lifecycle(&mut *s, &st) };
    }
    if cold {
        unsafe { leaf::f2r_count_builds() };
    }
    if unsafe { sift_rs_plan_cache_pin(ensure_lifecycle(s), &mut st) } {
        unsafe { sync_lifecycle(&mut *s, &st) };
    }
    let committed = unsafe { leaf::f2r_cache_commit() };
    if !committed {
        CACHE.with(|c| c.borrow_mut().unlink(s));
        if unsafe { sift_rs_plan_cache_mark_private(ensure_lifecycle(s), true, &mut st) } {
            unsafe { sync_lifecycle(&mut *s, &st) };
        }
        unsafe { leaf::f2r_cache_adopt_in((*s).cx, mcxt) };
        return Ok(s);
    }
    let _ = unsafe { unpin_step(s) };
    unsafe { pin_snap(s, mcxt) }
}
/* ---- Direct C-ABI entrypoints ---- */
