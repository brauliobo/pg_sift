use super::*;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::root::tail::prims::{sift_f2s3_chk_mcxt_create_try, sift_f2s3_tail_mcxt_bytes};
use crate::guard::opt_slice;
use crate::host::sift_cache_limit_bytes;
use crate::manifest::mf::rt_parts::visit_parts;
use core::ffi::c_int;
use core::mem::size_of;
use core::ops::ControlFlow;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
fn read_plan_list(
    snap: &CSiftPlanSnapshot,
    rel: &HostRel,
    pi: usize,
    visit: &mut dyn FnMut(&CSiftPartDesc) -> ControlFlow<()>,
) -> Result<ControlFlow<()>, SiftError> {
    unsafe {
        let entry = &*snap.partitions.add(pi).cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
        let bytes = entry.nparts as usize * size_of::<CSiftPartDesc>();
        let cache = snap.pins > 0
            && !snap.retired
            && !snap.slabs_in_memory
            && sift_f2s3_tail_mcxt_bytes(snap.cx.cast(), true).saturating_add(bytes) <= sift_cache_limit_bytes()
            && leaf::f2r_cache_room(bytes);
        leaf::f2r_count_partlists_read();
        let mut flow = ControlFlow::Continue(());
        if !cache {
            visit_parts(rel, entry, &mut |d| {
                flow = visit(&*ptr::from_ref(d).cast());
                Ok(flow)
            })?;
            return Ok(flow);
        }
        let buf = alloc_in(McxtRef::from_raw(snap.cx.cast()), bytes, false)?.cast::<CSiftPartDesc>();
        let mut count = 0;
        if let Err(e) = visit_parts(rel, entry, &mut |d| {
            buf.add(count).write(*ptr::from_ref(d).cast::<CSiftPartDesc>());
            count += 1;
            Ok(ControlFlow::Continue(()))
        }) {
            pg_free(buf);
            return Err(e);
        }
        leaf::f2r_cache_resync_context(snap.cx);
        let admitted = leaf::f2r_cache_commit();
        if admitted {
            (*snap.raw_partlists().add(pi)).parts = buf;
        }
        for d in opt_slice(buf, count) {
            flow = visit(d);
            if flow.is_break() {
                break;
            }
        }
        if !admitted {
            pg_free(buf);
            leaf::f2r_cache_resync_context(snap.cx);
        }
        Ok(flow)
    }
}

unsafe fn load_snap(
    sr: &mut CSiftPlanSnapshot,
    mut prev: Option<&mut CSiftPlanSnapshot>,
    rel: &HostRel,
    registry: &CShmIndexMeta,
    is_unique: bool,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_table::types::register_plan_partlist_visitor(read_plan_list);
        leaf::f2r_visit_load();
        let mut at = *registry;
        let mut scopes = ptr::null_mut();
        let mut nscopes: c_int = 0;
        let mut scratch = ptr::null_mut();
        sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift plan snapshot read".as_ptr(), &mut scratch))?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let res = (|| -> Result<bool, SiftError> {
            let struct_guard = crate::f2::manifest::mf::rt_read::StructReadGuard::begin(rel)?;
            let mut mr: CSiftManifestRead = FromZeros::new_zeroed();
            sift_f2s3_cache_read_dir_try(rel, &mut at, &mut mr, Some((&mut scopes, &mut nscopes)))?;
            let sn = usize::try_from(prev.as_deref().unwrap_or(sr).npartitions).unwrap_or(0);
            let nn = usize::try_from(mr.n).unwrap_or(0);
            let ns = usize::try_from(nscopes).unwrap_or(0);
            let mr_ents = opt_slice(mr.entries, nn);
            leaf::f2r_visit_admit_directory();
            let nper = vec![0u32; nn];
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
            let scx = McxtRef::from_raw(sr.cx.cast());
            let _scx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx.as_ptr());
            let lists = alloc_in(scx, nn.max(1) * size_of::<CPlanPartList>(), true)?.cast::<CPlanPartList>();
            let mut reused = vec![false; sn.max(1)];
            if sn > 0 {
                let src_ref = prev.as_deref().unwrap_or(sr);
                let mut old_pids = Vec::with_capacity(sn);
                let mut old_gens = Vec::with_capacity(sn);
                for k in 0..sn {
                    let pid = if !src_ref.part_id_ht.is_null() {
                        (*src_ref.partitions.add(k)).part_id
                    } else {
                        (*src_ref.raw_partlists().add(k)).part_id
                    };
                    old_pids.push(pid);
                    old_gens.push((*src_ref.raw_partlists().add(k)).manifest_gen);
                }
                let new_pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                let new_gens: Vec<u64> = mr_ents.iter().map(|e| e.manifest_gen).collect();
                let mut matches = vec![-1i32; nn.max(1)];
                let ht_len = if src_ref.part_id_ht.is_null() { 0 } else { src_ref.part_id_mask + 1 };
                sift_f2_agg::f2_root::cache_plan::match_reused_partlists(
                    &old_pids,
                    &old_gens,
                    (ht_len > 0).then(|| (opt_slice(src_ref.part_id_ht, ht_len as usize), src_ref.part_id_mask)),
                    &new_pids,
                    &new_gens,
                    &mut matches[..nn],
                    &mut reused[..sn],
                );
                for (i, &m) in matches.iter().enumerate().take(nn) {
                    if m >= 0 {
                        let k = m as usize;
                        let old = &*src_ref.partitions.add(k);
                        reused[k] = old.manifest_blk == mr_ents[i].manifest_blk && old.nparts == mr_ents[i].nparts;
                        if reused[k] && prev.is_none() {
                            (*lists.add(i)).parts = (*src_ref.raw_partlists().add(k)).parts;
                        }
                    }
                }
            }
            for (i, ent) in mr_ents.iter().enumerate() {
                let pl = &mut *lists.add(i);
                pl.part_id = ent.part_id;
                pl.manifest_gen = ent.manifest_gen;
                pl.nparts =
                    i32::try_from(ent.nparts).map_err(|_| SiftError::corrupt_index("invalid partition part count"))?;
            }
            drop(struct_guard);
            let scope_maps = if sr.scope_maps.is_null() || ns == 0 {
                ptr::null_mut()
            } else {
                let elem_sz = f2r_scope_map_size();
                let next = alloc_in(scx, ns * elem_sz, true)?;
                let nsm = usize::try_from(sr.nscope_maps).unwrap_or(0);
                if nsm > 0 {
                    let mut old_loaded = vec![false; nsm];
                    let mut old_ords = vec![0u16; nsm];
                    let mut old_gens = vec![0u64; nsm];
                    for k in 0..nsm {
                        let c = cache_scope_map_key(opt_slice(sr.scope_maps.cast::<u8>().add(k * elem_sz), elem_sz));
                        old_loaded[k] = c.loaded;
                        old_ords[k] = c.ord;
                        old_gens[k] = c.meta_gen;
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
                            sift_pg_base::guard::copy_opt(
                                sr.scope_maps.cast::<u8>().add((k as usize) * elem_sz),
                                next.cast::<u8>().add(i * elem_sz),
                                elem_sz,
                            );
                        }
                    }
                }
                next
            };
            let entries =
                alloc_in(scx, nn.max(1) * size_of::<CSiftPartitionEntry>(), false)?.cast::<CSiftPartitionEntry>();
            let kept =
                alloc_in(scx, ns.max(1) * size_of::<CSiftManifestScopeRef>(), false)?.cast::<CSiftManifestScopeRef>();
            if nn > 0 {
                sift_pg_base::guard::copy_opt(mr.entries, entries, nn);
            }
            if ns > 0 {
                sift_pg_base::guard::copy_opt(scopes, kept, ns);
            }
            let mut part_id_ht = ptr::null_mut();
            let mut part_id_mask = 0u32;
            if mr.n > PART_ID_HT_MIN_PARTITIONS {
                let sz = sift_f2rs_part_id_table_len(mr.n);
                part_id_ht = alloc_in(scx, (sz as usize) * size_of::<u32>(), true)?.cast();
                part_id_mask = sz - 1;
                let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                sift_f2_agg::f2_root::cache_plan::build_part_id_table(
                    &pids,
                    crate::guard::opt_slice_mut(part_id_ht, sz as usize),
                );
            }
            let mut new_nparts = 0u32;
            for i in 0..nn {
                new_nparts += (*lists.add(i)).nparts.max(0) as u32;
            }
            let mut sampled = [F2RsPartKeyC { part_gen: 0, header_blk: 0 }; 16];
            let (nsam, km) = {
                let src_ref = prev.as_deref().unwrap_or(sr);
                let nsam = src_ref.card_nsampled.clamp(0, 16) as usize;
                for k in 0..nsam {
                    sampled[k] = F2RsPartKeyC {
                        part_gen: src_ref.card_sampled[k].part_gen,
                        header_blk: src_ref.card_sampled[k].header_blk,
                    };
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
                (nsam, km)
            };
            let mut next = CSiftPlanSnapshot::new_zeroed();
            next.partitions = entries;
            next.npartitions = mr.n;
            next.set_raw_partlists(lists);
            let mut live = Vec::new();
            if km.card_built && km.card_view_present && nsam > 0 && !(nn == sn && reused[..sn].iter().all(|&r| r)) {
                for i in 0..nn {
                    let _ = next.visit_parts(rel, i, |d| {
                        if sampled[..nsam].iter().any(|k| k.part_gen == d.part_gen && k.header_blk == d.header_blk) {
                            live.push(F2RsPartKeyC { part_gen: d.part_gen, header_blk: d.header_blk });
                        }
                        ControlFlow::Continue::<()>(())
                    })?;
                }
            }
            let mut new_card_version = 0u64;
            let keep_card =
                sift_f2rs_should_keep_card_view(&km, &reused[..sn], &sampled[..nsam], &live, &mut new_card_version);
            let mut parts_fp = 0u64;
            let mut vis_fp = 0u64;
            if is_unique {
                leaf::f2r_visit_fingerprint();
                let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
                let mut nper_fp = Vec::with_capacity(nn);
                let mut fp_parts = Vec::with_capacity(new_nparts as usize);
                for i in 0..nn {
                    let np = next.partition_nparts(i);
                    nper_fp.push(np as u32);
                    let _ = next.visit_parts(rel, i, |d| {
                        fp_parts.push(F2RsPartFpEntryC {
                            part_gen: d.part_gen,
                            header_blk: d.header_blk,
                            min_xid: d.min_xid,
                            dv_blk: d.dv_blk,
                            dv_gen: d.dv_gen,
                            flags: d.flags,
                            ext_flags: d.ext_flags,
                        });
                        ControlFlow::Continue::<()>(())
                    })?;
                }
                let mut visited = 0u64;
                sift_f2rs_fingerprint_plan_parts(&pids, &nper_fp, &fp_parts, &mut parts_fp, &mut vis_fp, &mut visited);
                leaf::f2r_count_unique_warm_fp_part(visited);
            }
            if let Some(p_mut) = prev.as_deref_mut() {
                if keep_card {
                    let mut acts = empty_actions();
                    let mut lst = CPlanViewState::default();
                    let mut more = false;
                    let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
                    let nact = sift_rs_plan_cache_share_card(
                        ensure_lifecycle(p_mut),
                        ensure_lifecycle(sr),
                        cache_cx,
                        &mut lst,
                        acts.as_mut_ptr(),
                        SIFT_PLAN_ACT_BATCH,
                        &mut more,
                    );
                    sync_lifecycle(sr, &lst);
                    apply_plan_actions(&acts[..nact], more);
                    sr.card_view = p_mut.card_view;
                    sr.card_built = p_mut.card_built;
                    sr.card_schema_hash = p_mut.card_schema_hash;
                    sr.card_version = new_card_version;
                    sr.card_live_rows = p_mut.card_live_rows;
                    sr.card_nparts = p_mut.card_nparts;
                    sr.card_nsampled = p_mut.card_nsampled;
                    if nsam > 0 {
                        sr.card_sampled[..nsam].copy_from_slice(&p_mut.card_sampled[..nsam]);
                    }
                }
            } else {
                for k in 0..usize::try_from(sr.npartitions).unwrap_or(0) {
                    if !reused[k] {
                        let pp = (*sr.raw_partlists().add(k)).parts;
                        if !pp.is_null() {
                            pg_free(pp);
                        }
                    }
                }
                if keep_card {
                    sr.card_version = new_card_version;
                }
            }
            if !keep_card {
                sift_plan_card_replace(sr, None);
                sr.card_view = ptr::null_mut();
                sr.card_built = false;
                sr.card_nsampled = 0;
            }
            for old_ptr in
                [sr.raw_partlists().cast(), sr.partitions.cast(), sr.scopes.cast(), sr.part_id_ht.cast(), sr.scope_maps]
            {
                if !old_ptr.is_null() {
                    pg_free(old_ptr);
                }
            }
            sr.scope_maps = scope_maps;
            sr.nscope_maps = if !scope_maps.is_null() { nscopes } else { 0 };
            if let Some(pa) = sr.preagg.cast::<prims::PlanPreaggHdr>().as_mut() {
                sift_f2s3_cache_preagg_free(pa);
                sr.preagg = ptr::null_mut();
            }
            sr.part_id_ht = part_id_ht;
            sr.part_id_mask = part_id_mask;
            sr.partitions = entries;
            sr.set_raw_partlists(lists);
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
        drop(_mcxt);
        pg_mcxt_delete(scratch);
        let admitted = res?;
        let sz = sift_f2s3_tail_mcxt_bytes(sr.cx.cast(), true);
        sr.size = sz;
        Ok(admitted && sz <= sift_cache_limit_bytes())
    }
}
pub(super) unsafe fn build_snap(
    s: Option<&mut CSiftPlanSnapshot>,
    prev: Option<&mut CSiftPlanSnapshot>,
    rel: &HostRel,
    meta: &CShmIndexMeta,
    mcxt: McxtRef<'_>,
    env: &F2CacheEnv,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let cold = s.is_none();
        let mut st = CPlanViewState::default();
        let sr = if let Some(sr) = s {
            let id = ensure_lifecycle(sr);
            if !sift_rs_plan_cache_is_retired(id) {
                CACHE.with(|c| c.borrow_mut().unlink(sr));
            }
            if sift_rs_plan_cache_unlink_for_refresh(id, &mut st) {
                sync_lifecycle(sr, &st);
            }
            leaf::f2r_cache_adopt_in(sr.cx, mcxt.as_ptr());
            leaf::f2r_count_refreshes();
            sr
        } else {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
            let mut cx = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            let cst = sift_f2s3_chk_mcxt_create_try(c"sift cache plan snapshot".as_ptr(), &mut cx, &mut eb);
            drop(_mcxt);
            sift_pg_base::pg::error::check_status(cst, &eb)?;
            let ptr_s =
                alloc_in(McxtRef::from_raw(cx), size_of::<CSiftPlanSnapshot>(), true)?.cast::<CSiftPlanSnapshot>();
            let sr = &mut *ptr_s;
            sr.locator = env.locator;
            sr.cx = cx.cast();
            sr.lifecycle_id = sift_rs_plan_cache_register(cx);
            sift_pg_base::host_result!(sift_host_mcxt_register_cb(cx, snap_card_release_cb, ptr::from_mut(sr).cast()))?;
            sr
        };
        if !load_snap(sr, prev, rel, meta, env.is_unique)? {
            if sift_rs_plan_cache_mark_private(ensure_lifecycle(sr), false, &mut st) {
                sync_lifecycle(sr, &st);
            }
            if cold {
                leaf::f2r_count_private_builds();
            }
            return Ok(ptr::from_ref(sr));
        }
        let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
        leaf::f2r_cache_adopt_in(sr.cx, cache_cx);
        let key = LocKey::of(sr.locator);
        let s_ptr = ptr::from_mut(sr);
        CACHE.with(|c| {
            let mut st_c = c.borrow_mut();
            st_c.by_loc.insert(key, s_ptr);
            st_c.touch(sr);
        });
        if sift_rs_plan_cache_mark_live(ensure_lifecycle(sr), &mut st) {
            sync_lifecycle(sr, &st);
        }
        if cold {
            leaf::f2r_count_builds();
        }
        if sift_rs_plan_cache_pin(ensure_lifecycle(sr), &mut st) {
            sync_lifecycle(sr, &st);
        }
        let committed = leaf::f2r_cache_commit();
        if !committed {
            CACHE.with(|c| c.borrow_mut().unlink(sr));
            if sift_rs_plan_cache_mark_private(ensure_lifecycle(sr), true, &mut st) {
                sync_lifecycle(sr, &st);
            }
            leaf::f2r_cache_adopt_in(sr.cx, mcxt.as_ptr());
            return Ok(ptr::from_ref(sr));
        }
        let _ = unpin_step(sr);
        pin_snap(sr, mcxt)
    }
}
/* ---- Direct C-ABI entrypoints ---- */
