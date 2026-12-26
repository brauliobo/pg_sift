//! Snapshot loading, partlist reuse, and cache admission for `f2_cache_ffi`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_bytes,
};
use crate::f2d_storage_ffi::pg_prims::mf_read_parts;
use crate::guard::opt_slice;
use crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes;
use crate::r3_f2_pc_ffi::pg_mcxt_delete;

use super::*;

unsafe fn load_snap(
    s: *mut CSiftPlanSnapshot,
    prev: *const CSiftPlanSnapshot,
    rel: *mut c_void,
    registry: &CShmIndexMeta,
    is_unique: bool,
) -> Result<bool, SiftError> {
    let src = if !prev.is_null() {
        prev
    } else {
        s.cast_const()
    };
    unsafe { sift_f2s3_cache_step_visit(3, 1) };
    let mut at = *registry;
    let mut scopes = ptr::null_mut();
    let mut nscopes: c_int = 0;
    let mut scratch = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    crate::f2d_storage_ffi::check_eb(
        unsafe {
            sift_f2s3_chk_mcxt_create_try(
                c"sift plan snapshot read".as_ptr(),
                &mut scratch,
                &mut eb,
            )
        },
        &eb,
    )?;
    let caller = unsafe { sift_f2s3_chk_mcxt_switch(scratch) };
    let mut sread = [0u8; 256];
    let mut struct_active = false;

    let res = (|| -> Result<bool, SiftError> {
        let mut mr: CSiftManifestRead = unsafe { zeroed() };
        let st = unsafe {
            sift_f2s3_cache_read_dir_try(
                rel,
                &mut at,
                &mut mr,
                &mut scopes,
                &mut nscopes,
                true,
                sread.as_mut_ptr().cast(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        struct_active = true;

        let sn = usize::try_from(unsafe { (*src).npartitions }).unwrap_or(0);
        let nn = usize::try_from(mr.n).unwrap_or(0);
        let ns = usize::try_from(nscopes).unwrap_or(0);
        let mr_ents = unsafe { opt_slice(mr.entries, nn) };

        // admit_directory
        unsafe { sift_f2s3_cache_step_visit(2, 1) };
        let nper: Vec<u32> = mr_ents.iter().map(|e| e.nparts).collect();
        let dir_bytes = unsafe {
            sift_f2rs_admit_directory_bytes(
                mr.n,
                nscopes,
                nper.as_ptr(),
                size_of::<CSiftPlanSnapshot>(),
                size_of::<CSiftManifestScopeRef>(),
                size_of::<CPlanPartList>(),
                size_of::<CSiftPartitionEntry>(),
                size_of::<CSiftPartDesc>(),
            )
        };
        let mut room_ok = false;
        unsafe {
            sift_f2s3_cache_cx_ops(
                5,
                dir_bytes as usize as *mut c_void,
                ptr::null_mut(),
                &mut room_ok,
            )
        };
        let admitted = (dir_bytes as usize) <= sift_cache_limit_bytes() && room_ok;

        let scx = unsafe { (*s).cx };
        unsafe { sift_f2s3_chk_mcxt_switch(scx) };
        let lists = unsafe { alloc_in(scx, nn.max(1) * size_of::<CPlanPartList>(), true)? }
            .cast::<CPlanPartList>();
        let mut reused = vec![false; sn.max(1)];

        // reuse_lists
        if sn > 0 {
            let src_ref = unsafe { &*src };
            let mut old_pids = Vec::with_capacity(sn);
            let mut old_gens = Vec::with_capacity(sn);
            for k in 0..sn {
                let pid = if !src_ref.part_id_ht.is_null() {
                    unsafe { (*src_ref.partitions.add(k)).part_id }
                } else {
                    unsafe { (*src_ref.partlists.add(k)).part_id }
                };
                old_pids.push(pid);
                old_gens.push(unsafe { (*src_ref.partlists.add(k)).manifest_gen });
            }
            let new_pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
            let new_gens: Vec<u64> = mr_ents.iter().map(|e| e.manifest_gen).collect();
            let mut matches = vec![-1i32; nn.max(1)];
            let ht_len = if src_ref.part_id_ht.is_null() {
                0
            } else {
                src_ref.part_id_mask + 1
            };
            unsafe {
                sift_f2rs_match_reused_partlists(
                    old_pids.as_ptr(),
                    old_gens.as_ptr(),
                    sn as c_int,
                    src_ref.part_id_ht,
                    ht_len,
                    src_ref.part_id_mask,
                    new_pids.as_ptr(),
                    new_gens.as_ptr(),
                    nn as c_int,
                    matches.as_mut_ptr(),
                    reused.as_mut_ptr(),
                );
            }
            let do_copy = !prev.is_null();
            for (i, &m) in matches.iter().enumerate().take(nn) {
                if m >= 0 {
                    let k = m as usize;
                    reused[k] = true;
                    let mut pl = unsafe { *src_ref.partlists.add(k) };
                    pl.manifest_gen = mr_ents[i].manifest_gen;
                    if do_copy && !pl.parts.is_null() && pl.nparts > 0 {
                        let bytes = (pl.nparts as usize) * size_of::<CSiftPartDesc>();
                        let dup = unsafe { alloc_in(scx, bytes, false)? }.cast::<CSiftPartDesc>();
                        unsafe { ptr::copy_nonoverlapping(pl.parts, dup, pl.nparts as usize) };
                        pl.parts = dup;
                    }
                    unsafe { *lists.add(i) = pl };
                }
            }
        }

        for (i, ent) in mr_ents.iter().enumerate() {
            let pl = unsafe { &mut *lists.add(i) };
            if !pl.parts.is_null() {
                continue;
            }
            pl.part_id = ent.part_id;
            pl.manifest_gen = ent.manifest_gen;
            if ent.nparts == 0 {
                continue;
            }
            let (pptr, np) = unsafe { mf_read_parts(rel, ent)? };
            pl.parts = pptr.cast::<CSiftPartDesc>();
            pl.nparts = np;
            unsafe { sift_f2s3_cache_stat_bump(4, 1) };
        }

        unsafe { sift_f2s3_cache_struct_end(sread.as_mut_ptr().cast()) };
        struct_active = false;

        // next_scope_maps
        let sr = unsafe { &mut *s };
        let scope_maps = if sr.scope_maps.is_null() || ns == 0 {
            ptr::null_mut()
        } else {
            let elem_sz = unsafe { sift_f2s3_cache_scope_map_sizeof() };
            let next = unsafe { alloc_in(scx, ns * elem_sz, true)? };
            let nsm = usize::try_from(sr.nscope_maps).unwrap_or(0);
            if nsm > 0 {
                let mut old_loaded = vec![false; nsm];
                let mut old_ords = vec![0u16; nsm];
                let mut old_gens = vec![0u64; nsm];
                for k in 0..nsm {
                    let m = unsafe { sr.scope_maps.cast::<u8>().add(k * elem_sz).cast() };
                    unsafe {
                        sift_f2s3_cache_scope_map_key(
                            m,
                            &mut old_loaded[k],
                            &mut old_ords[k],
                            &mut old_gens[k],
                        );
                    }
                }
                let sc_sl = unsafe { opt_slice(scopes, ns) };
                let new_ords: Vec<u16> = sc_sl.iter().map(|r| r.scope_ord).collect();
                let new_gens: Vec<u64> = sc_sl.iter().map(|r| r.meta_gen).collect();
                let mut idx = vec![-1i32; ns];
                unsafe {
                    sift_f2rs_match_next_scope_maps(
                        old_loaded.as_ptr(),
                        old_ords.as_ptr(),
                        old_gens.as_ptr(),
                        nsm as c_int,
                        new_ords.as_ptr(),
                        new_gens.as_ptr(),
                        ns as c_int,
                        idx.as_mut_ptr(),
                    );
                }
                for (i, &k) in idx.iter().enumerate() {
                    if k >= 0 {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                sr.scope_maps.cast::<u8>().add((k as usize) * elem_sz),
                                next.cast::<u8>().add(i * elem_sz),
                                elem_sz,
                            );
                        }
                    }
                }
            }
            next
        };

        let entries =
            unsafe { alloc_in(scx, nn.max(1) * size_of::<CSiftPartitionEntry>(), false)? }
                .cast::<CSiftPartitionEntry>();
        let kept = unsafe { alloc_in(scx, ns.max(1) * size_of::<CSiftManifestScopeRef>(), false)? }
            .cast::<CSiftManifestScopeRef>();
        if nn > 0 {
            unsafe { ptr::copy_nonoverlapping(mr.entries, entries, nn) };
        }
        if ns > 0 {
            unsafe { ptr::copy_nonoverlapping(scopes, kept, ns) };
        }
        let mut part_id_ht = ptr::null_mut();
        let mut part_id_mask = 0u32;
        if mr.n > PART_ID_HT_MIN_PARTITIONS {
            let sz = sift_f2rs_part_id_table_len(mr.n);
            part_id_ht = unsafe { alloc_in(scx, (sz as usize) * size_of::<u32>(), true)? }.cast();
            part_id_mask = sz - 1;
            let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
            unsafe { sift_f2rs_build_part_id_table(pids.as_ptr(), mr.n, part_id_ht, sz) };
        }

        // keep_card_view
        let src_ref = unsafe { &*src };
        let mut new_nparts = 0u32;
        for i in 0..nn {
            new_nparts += unsafe { (*lists.add(i)).nparts.max(0) as u32 };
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
        for i in 0..nn {
            let pl = unsafe { &*lists.add(i) };
            for j in 0..usize::try_from(pl.nparts).unwrap_or(0) {
                let d = unsafe { &*pl.parts.add(j) };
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
        let keep_card = unsafe {
            sift_f2rs_should_keep_card_view(
                &km,
                reused.as_ptr(),
                src_ref.npartitions,
                sampled.as_ptr(),
                src_ref.card_nsampled,
                live.as_ptr(),
                live.len() as c_int,
                &mut new_card_version,
            )
        };

        // fingerprint
        let mut parts_fp = 0u64;
        let mut vis_fp = 0u64;
        if is_unique {
            unsafe { sift_f2s3_cache_step_visit(1, 1) };
            let pids: Vec<u64> = mr_ents.iter().map(|e| e.part_id).collect();
            let mut nper_fp = Vec::with_capacity(nn);
            let mut fp_parts = Vec::with_capacity(new_nparts as usize);
            for i in 0..nn {
                let pl = unsafe { &*lists.add(i) };
                let np = usize::try_from(pl.nparts).unwrap_or(0);
                nper_fp.push(np as u32);
                for j in 0..np {
                    let d = unsafe { &*pl.parts.add(j) };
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
            unsafe {
                sift_f2rs_fingerprint_plan_parts(
                    pids.as_ptr(),
                    nper_fp.as_ptr(),
                    mr.n,
                    fp_parts.as_ptr(),
                    fp_parts.len() as c_int,
                    &mut parts_fp,
                    &mut vis_fp,
                    &mut visited,
                );
                sift_f2s3_cache_step_visit(6, visited);
            }
        }

        if prev.is_null() {
            for k in 0..usize::try_from(sr.npartitions).unwrap_or(0) {
                if !reused[k] {
                    let pp = unsafe { (*sr.partlists.add(k)).parts };
                    if !pp.is_null() {
                        unsafe { pg_free(pp.cast()) };
                    }
                }
            }
            if keep_card {
                sr.card_version = new_card_version;
            }
        } else if keep_card {
            let p_mut = prev.cast_mut();
            let mut acts = empty_actions();
            let mut lst: CPlanViewState = unsafe { zeroed() };
            let mut more = false;
            let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
            let nact = unsafe {
                sift_rs_plan_cache_share_card(
                    ensure_lifecycle(p_mut),
                    ensure_lifecycle(s),
                    cache_cx,
                    &mut lst,
                    acts.as_mut_ptr(),
                    SIFT_PLAN_ACT_BATCH,
                    &mut more,
                )
            };
            unsafe {
                sync_lifecycle(s, &lst);
                apply_plan_actions(&acts[..nact], more);
            }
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
            unsafe { sift_plan_card_replace(s, ptr::null_mut()) };
            sr.card_view = ptr::null_mut();
            sr.card_built = false;
            sr.card_nsampled = 0;
        }
        for old_ptr in [
            sr.partlists.cast::<c_void>(),
            sr.partitions.cast::<c_void>(),
            sr.scopes.cast::<c_void>(),
            sr.part_id_ht.cast::<c_void>(),
            sr.scope_maps,
        ] {
            if !old_ptr.is_null() {
                unsafe { pg_free(old_ptr) };
            }
        }
        sr.scope_maps = scope_maps;
        sr.nscope_maps = if !scope_maps.is_null() { nscopes } else { 0 };
        if !sr.preagg.is_null() {
            unsafe { sift_f2s3_cache_preagg_free(sr.preagg) };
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

    if struct_active {
        unsafe { sift_f2s3_cache_struct_end(sread.as_mut_ptr().cast()) };
    }
    unsafe {
        sift_f2s3_chk_mcxt_switch(caller);
        pg_mcxt_delete(scratch);
    }
    let admitted = res?;
    let sz = unsafe { sift_f2s3_tail_mcxt_bytes((*s).cx, true) };
    unsafe { (*s).size = sz };
    Ok(admitted && sz <= sift_cache_limit_bytes())
}

pub(super) unsafe fn build_snap(
    mut s: *mut CSiftPlanSnapshot,
    prev: *const CSiftPlanSnapshot,
    rel: *mut c_void,
    meta: &CShmIndexMeta,
    mcxt: *mut c_void,
    env: &F2CacheEnv,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    let cold = s.is_null();
    let mut st: CPlanViewState = unsafe { zeroed() };
    if cold {
        let old = unsafe { sift_f2s3_chk_mcxt_switch(mcxt) };
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let cst = unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift cache plan snapshot".as_ptr(), &mut cx, &mut eb)
        };
        unsafe { sift_f2s3_chk_mcxt_switch(old) };
        if cst != SiftStatus::Ok {
            return Err(err_from_buf(cst, &eb));
        }
        s = unsafe { alloc_in(cx, size_of::<CSiftPlanSnapshot>(), true)? }.cast();
        let sr = unsafe { &mut *s };
        sr.locator = env.locator;
        sr.cx = cx;
        sr.lifecycle_id = unsafe { sift_rs_plan_cache_register(cx) };
        let rst = unsafe {
            sift_host_mcxt_register_cb(
                cx.cast::<HostMemCtx>(),
                snap_card_release_cb,
                s.cast(),
                &mut eb,
            )
        };
        if rst != SiftStatus::Ok {
            return Err(err_from_buf(rst, &eb));
        }
    } else {
        let id = unsafe { ensure_lifecycle(s) };
        if !sift_rs_plan_cache_is_retired(id) {
            CACHE.with(|c| c.borrow_mut().unlink(s));
        }
        if unsafe { sift_rs_plan_cache_unlink_for_refresh(id, &mut st) } {
            unsafe { sync_lifecycle(s, &st) };
        }
        unsafe {
            sift_f2s3_cache_cx_ops(0, (*s).cx, mcxt, ptr::null_mut());
            sift_f2s3_cache_stat_bump(1, 1);
        }
    }
    if unsafe { !load_snap(s, prev, rel, meta, env.is_unique)? } {
        if unsafe { sift_rs_plan_cache_mark_private(ensure_lifecycle(s), false, &mut st) } {
            unsafe { sync_lifecycle(s, &st) };
        }
        if cold {
            unsafe { sift_f2s3_cache_stat_bump(3, 1) };
        }
        return Ok(s);
    }
    let cache_cx = CACHE.with(|c| c.borrow().cache_cx);
    unsafe { sift_f2s3_cache_cx_ops(0, (*s).cx, cache_cx, ptr::null_mut()) };
    let key = LocKey::of(unsafe { (*s).locator });
    CACHE.with(|c| {
        let mut st_c = c.borrow_mut();
        st_c.by_loc.insert(key, s);
        st_c.touch(s);
    });
    if unsafe { sift_rs_plan_cache_mark_live(ensure_lifecycle(s), &mut st) } {
        unsafe { sync_lifecycle(s, &st) };
    }
    if cold {
        unsafe { sift_f2s3_cache_stat_bump(2, 1) };
    }
    if unsafe { sift_rs_plan_cache_pin(ensure_lifecycle(s), &mut st) } {
        unsafe { sync_lifecycle(s, &st) };
    }
    let mut committed = false;
    unsafe { sift_f2s3_cache_cx_ops(4, ptr::null_mut(), ptr::null_mut(), &mut committed) };
    if !committed {
        CACHE.with(|c| c.borrow_mut().unlink(s));
        if unsafe { sift_rs_plan_cache_mark_private(ensure_lifecycle(s), true, &mut st) } {
            unsafe { sync_lifecycle(s, &st) };
        }
        unsafe { sift_f2s3_cache_cx_ops(0, (*s).cx, mcxt, ptr::null_mut()) };
        return Ok(s);
    }
    let _ = unsafe { unpin_step(s) };
    unsafe { pin_snap(s, mcxt) }
}

/* ---- Direct C-ABI entrypoints ---- */
