use crate::f2::manifest::tierdir::build_tier_inner;
use crate::guard::opt_slice;
use crate::manifest::CSiftPartTailView;
use crate::manifest::aux::{
    SiftRsScopedirMergeArgs, sift_rs_scopedir_format_page, sift_rs_scopedir_merge,
    sift_rs_scopedir_read,
};
use crate::manifest::core::sift_rs_partlist_format_page;
use crate::manifest::mf::io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, SIFT_F2_FMT_2_1, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_SCOPE_ORD_MAX, disk_tail_blk, encode_tail, free_opt,
    is_tail_backed, older_active, rel_name_str, sift_mf_pg_phase_visit, write_image_inner,
    write_pages_inner,
};
use crate::manifest::mf::rt_parts::{
    bump_counter_inner, new_gen_inner, peek_head_inner, read_parts_vec,
};
use crate::manifest::mf::rt_tail::part_tail_read_inner;
use crate::manifest::mf::rt_write::{find_entry_idx, find_leaf, read_leaves, run_change_inner};
use crate::manifest::ops::{
    SiftRsMfFormatDeltaPageArgs, SiftRsMfSplitEntryArgs, sift_mf_fold_entry,
    sift_mf_refresh_hot_active, sift_rs_mf_format_delta_page, sift_rs_mf_merge_bounds,
    sift_rs_mf_split_entry,
};
use crate::manifest::owners_batch::sift_rs_mf_split_empty;
use crate::manifest::pg_io::{pg_call_res, sift_f2_pg_rel_is_index, sift_f2_pg_rel_name};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::edit::{
    ApplyFullPartlistEditArgs, apply_fast_add_fold, apply_full_partlist_edit,
};
use sift_f2_manifest::tree_tail::{
    EvalFastAddPathArgs, PlanTailEditArgs, eval_fast_add_path, plan_tail_edit,
};
use sift_f2_manifest::wire::{
    SIFT_PARTLIST_CAP, SIFT_SCOPEDIR_CAP, SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
fn write_partlist_inner(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    generation: u64,
    parts: &[SiftPartDesc],
    created: &mut MfCreated,
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<u32, SiftError> {
    if parts.is_empty() {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let npages = parts.len().div_ceil(SIFT_PARTLIST_CAP);
    let mut blks = Vec::with_capacity(npages);
    for _ in 0..npages {
        blks.push(created.alloc_page(rel)?);
    }
    let mut imgs = vec![0u8; npages * BLCKSZ];
    for p in 0..npages {
        let from = p * SIFT_PARTLIST_CAP;
        let cnt = SIFT_PARTLIST_CAP.min(parts.len() - from);
        let next = if p + 1 < npages {
            blks[p + 1]
        } else {
            INVALID_BLOCK_NUMBER
        };
        let anc_ptr = if from == 0 {
            anchor
                .filter(|a| a.delta_head_blkno != INVALID_BLOCK_NUMBER)
                .map_or(ptr::null(), |a| a as *const _)
        } else {
            ptr::null()
        };
        unsafe {
            sift_rs_partlist_format_page(
                imgs.as_mut_ptr().add(p * BLCKSZ),
                part_id,
                generation,
                next,
                parts.as_ptr().add(from),
                cnt as i32,
                anc_ptr,
            )
        }?;
    }
    write_pages_inner(rel, &blks, &imgs)?;
    Ok(blks[0])
}
struct WriteDeltaInnerArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    generation: u64,
    prev_blk: u32,
    prev_gen: u64,
    depth: u16,
    drop_gens: &'a0 [u64],
    add_parts: &'a1 [SiftPartDesc],
    upd_parts: &'a2 [SiftPartDesc],
    created: &'a3 mut MfCreated,
    anchor: Option<&'a4 SiftColDeltaAnchor>,
}
fn write_delta_inner(
    WriteDeltaInnerArgs {
        rel,
        part_id,
        generation,
        prev_blk,
        prev_gen,
        depth,
        drop_gens,
        add_parts,
        upd_parts,
        created,
        anchor,
    }: WriteDeltaInnerArgs<'_, '_, '_, '_, '_>,
) -> Result<u32, SiftError> {
    let blk = created.alloc_page(rel)?;
    let mut img = [0u8; BLCKSZ];
    let anc_ptr = anchor.map_or(ptr::null(), |a| a as *const _);
    unsafe {
        sift_rs_mf_format_delta_page(SiftRsMfFormatDeltaPageArgs {
            img: img.as_mut_ptr(),
            part_id,
            generation,
            prev_blk,
            prev_gen,
            depth,
            drop_gens: drop_gens.as_ptr(),
            ndrop: drop_gens.len() as i32,
            add_parts: add_parts.as_ptr(),
            nadd: add_parts.len() as i32,
            upd_parts: upd_parts.as_ptr(),
            nupdate: upd_parts.len() as i32,
            anchor: anc_ptr,
        })
    }?;
    write_image_inner(rel, blk, &img)?;
    Ok(blk)
}
pub(crate) fn build_scopes_inner(
    rel: *mut sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange,
    e: &CSiftManifestEdit,
    created: &mut MfCreated,
) -> Result<(), SiftError> {
    unsafe {
        let old_start = ch.old.len();
        let (mut cur, mut ncur, mut old_blks) = (ptr::null_mut(), 0i32, ptr::null_mut());
        let mut nold_blks = 0i32;
        sift_rs_scopedir_read(
            rel,
            &t.meta,
            &mut cur,
            &mut ncur,
            &mut old_blks,
            &mut nold_blks,
            &mut t.state.pages_read,
        )?;
        if !old_blks.is_null() {
            for i in 0..nold_blks as usize {
                ch.old.push(*old_blks.add(i));
            }
            free_opt(old_blks);
        }
        let upd_slice = if e.nupdate_scopes > 0 && !e.update_scopes.is_null() {
            core::slice::from_raw_parts(e.update_scopes, e.nupdate_scopes as usize)
        } else {
            &[]
        };
        for u in upd_slice {
            if u.scope_ord > SIFT_SCOPE_ORD_MAX {
                free_opt(cur);
                return Err(SiftError::invalid(format!(
                    "sift index \"{}\": scope ordinal {} is out of range",
                    rel_name_str(rel),
                    u.scope_ord
                )));
            }
        }
        let (mut applied, mut changed, mut merged) = (false, false, ptr::null_mut());
        let mut nmerged = 0i32;
        let merge_res = sift_rs_scopedir_merge(SiftRsScopedirMergeArgs {
            existing: cur,
            nexisting: ncur,
            updates: e.update_scopes,
            nupdates: e.nupdate_scopes,
            expect: e.expect_scopes,
            out_applied: &mut applied,
            out_changed: &mut changed,
            out_merged: &mut merged,
            out_nmerged: &mut nmerged,
        });
        free_opt(cur);
        merge_res?;
        if !e.expect_scopes.is_null() && !e.scope_applied.is_null() {
            ptr::write_volatile(e.scope_applied, applied);
        }
        let write_res: Result<(), SiftError> =
            if !applied || (!e.relist_scopes && !changed) || nmerged == 0 {
                ch.old.truncate(old_start);
                Ok(())
            } else {
                (|| {
                    let gen_v = new_gen_inner(rel, 1)?;
                    let (ver, n) = (t.meta.manifest_version + 1, nmerged as usize);
                    let npages = n.div_ceil(SIFT_SCOPEDIR_CAP);
                    let mut blks = Vec::with_capacity(npages);
                    for _ in 0..npages {
                        blks.push(created.alloc_page(rel)?);
                    }
                    let mut imgs = vec![0u8; npages * BLCKSZ];
                    for p in 0..npages {
                        let from = p * SIFT_SCOPEDIR_CAP;
                        let cnt = SIFT_SCOPEDIR_CAP.min(n - from);
                        let next = if p + 1 < npages {
                            blks[p + 1]
                        } else {
                            INVALID_BLOCK_NUMBER
                        };
                        sift_rs_scopedir_format_page(
                            imgs.as_mut_ptr().add(p * BLCKSZ),
                            gen_v,
                            ver,
                            next,
                            merged.add(from),
                            cnt as i32,
                        )?;
                    }
                    write_pages_inner(rel, &blks, &imgs)?;
                    ch.set_scopes = true;
                    ch.nscopes = nmerged as u32;
                    ch.scope_dir_gen = gen_v;
                    ch.scope_dir_blk = blks[0];
                    Ok(())
                })()
            };
        free_opt(merged);
        write_res
    }
}
fn note_key_edit(
    rel: *mut sift_abi::HostRel,
    ch: &mut MfChange,
    e: &CSiftManifestEdit,
) -> Result<(), SiftError> {
    if e.nadd == 0 {
        return Ok(());
    }
    if e.key_sig == 0 && !unsafe { sift_f2_pg_rel_is_index(rel) } {
        return Err(SiftError::invariant(format!(
            "sift_table \"{}\": an edit adds parts in no key",
            rel_name_str(rel)
        )));
    }
    ch.note_key_sig(e.key_sig);
    Ok(())
}
fn apply_tail_edit(
    rel: *mut sift_abi::HostRel,
    t: &MfTree,
    ch: &mut MfChange,
    created: &mut MfCreated,
    ent: &mut SiftPartitionEntry,
    e: &CSiftManifestEdit,
) -> Result<(), SiftError> {
    for i in 0..e.nstruct_release.max(0) as usize {
        ch.struct_release.push(unsafe { *e.struct_release.add(i) });
    }
    let old_tail = disk_tail_blk(ent);
    if !(e.set_l0_slab
        || e.set_l0_bounds
        || e.set_pend_del
        || e.set_col_delta
        || (e.relist && old_tail != INVALID_BLOCK_NUMBER))
    {
        return Ok(());
    }
    let mut v = CSiftPartTailView::none(true);
    part_tail_read_inner(rel, ent, &mut v)?;
    let will_need = (if e.set_l0_slab {
        e.new_l0_slab_blk != INVALID_BLOCK_NUMBER
    } else {
        v.l0_head != INVALID_BLOCK_NUMBER
    }) || (if e.set_pend_del {
        e.new_pend_del_blk != INVALID_BLOCK_NUMBER
    } else {
        v.pd_head != INVALID_BLOCK_NUMBER
    }) || (if e.set_col_delta {
        e.new_col_delta.delta_head_blkno != INVALID_BLOCK_NUMBER
    } else {
        v.has_col_delta
    });
    let tail_gen = if will_need { new_gen_inner(rel, 1)? } else { 0 };
    let plan = plan_tail_edit(PlanTailEditArgs {
        ent,
        view: v.to_core(),
        meta_format_minor: t.meta.common.format_minor,
        meta_compat_flags: t.meta.common.compat_flags,
        set_l0_slab: e.set_l0_slab,
        new_l0_blk: e.new_l0_slab_blk,
        new_l0_pages: e.new_l0_pages,
        new_l0_rows: e.new_l0_rows,
        set_l0_bounds: e.set_l0_bounds,
        new_l0_bounds: e.new_l0_bounds,
        set_pend_del: e.set_pend_del,
        new_pd_blk: e.new_pend_del_blk,
        new_pd_pages: e.new_pend_del_pages,
        new_pd_recs: e.new_pend_del_recs,
        set_col_delta: e.set_col_delta,
        new_col_delta: e.new_col_delta,
        tail_gen,
    })?;
    let mut new_tail = INVALID_BLOCK_NUMBER;
    if plan.need_new_tail {
        new_tail = created.alloc_page(rel)?;
        write_image_inner(rel, new_tail, &plan.new_tail_img)?;
    }
    encode_tail(ent, new_tail);
    if plan.has_col_delta {
        ent.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
    } else {
        ent.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
    }
    if plan.new_min_xid != 0 {
        ch.new_min_xid = older_active(ch.new_min_xid, plan.new_min_xid);
    }
    ch.set_cd_dir |= plan.set_cd_dir;
    ch.set_part_tail |= plan.set_part_tail;
    ch.set_ptal_v2 |= plan.set_ptal_v2;
    if old_tail != INVALID_BLOCK_NUMBER {
        ch.struct_release.push(old_tail);
    }
    if plan.need_new_tail || old_tail != INVALID_BLOCK_NUMBER {
        ch.note_tail_bump(ent.part_id);
    }
    Ok(())
}
pub(crate) fn apply_edit_inner(
    rel: *mut sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange,
    created: &mut MfCreated,
    e: &CSiftManifestEdit,
) -> Result<(), SiftError> {
    unsafe {
        let key_lo = &*e.key_lo.cast::<BoundBytes>();
        let idx = find_entry_idx(ch, e.part_id, key_lo)?;
        let before = ch.ents[idx];
        let mut ent = before;
        let edits_parts = e.relist
            || e.ndrop > 0
            || e.nadd > 0
            || e.nupdate > 0
            || (!is_tail_backed(&ent) && e.set_col_delta);
        if edits_parts {
            sift_mf_pg_phase_visit(7);
            let f21 = t.meta.common.format_minor >= SIFT_F2_FMT_2_1;
            let has_new_anchor = !is_tail_backed(&ent)
                && if e.set_col_delta {
                    e.new_col_delta.delta_head_blkno != INVALID_BLOCK_NUMBER
                } else {
                    (ent.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
                };
            let add_s = if e.nadd > 0 && !e.add_parts.is_null() {
                core::slice::from_raw_parts(e.add_parts, e.nadd as usize)
            } else {
                &[]
            };
            let mut prev_depth = 0u16;
            let mut cur_anchor = SiftColDeltaAnchor::none();
            let (prev_blk, prev_gen, mut did_fast) = (ent.manifest_blk, ent.manifest_gen, false);
            if f21 && !e.relist && ent.manifest_blk != INVALID_BLOCK_NUMBER {
                let (pd, anc, peek_pages) = peek_head_inner(rel, &ent)?;
                prev_depth = pd;
                cur_anchor = anc;
                if let Some(fast_min_xid) = eval_fast_add_path(EvalFastAddPathArgs {
                    f21,
                    ent: &ent,
                    relist: e.relist,
                    ndrop: e.ndrop.max(0) as usize,
                    nupdate: e.nupdate.max(0) as usize,
                    add_parts: add_s,
                    key_order_change_gen: t.meta.key_order_change_gen,
                    has_new_anchor,
                    prev_depth,
                })? {
                    t.state.pages_read += peek_pages;
                    note_key_edit(rel, ch, e)?;
                    ch.new_min_xid = older_active(ch.new_min_xid, fast_min_xid);
                    if e.nupdate_scopes > 0 || e.relist_scopes {
                        build_scopes_inner(rel, t, ch, e, created)?;
                    }
                    build_tier_inner(rel, t, ch, e, &[], created)?;
                    apply_fast_add_fold(&mut ent, add_s, has_new_anchor);
                    ent.manifest_gen = new_gen_inner(rel, 1)?;
                    ent.manifest_blk = write_delta_inner(WriteDeltaInnerArgs {
                        rel,
                        part_id: ent.part_id,
                        generation: ent.manifest_gen,
                        prev_blk,
                        prev_gen,
                        depth: prev_depth + 1,
                        drop_gens: &[],
                        add_parts: add_s,
                        upd_parts: &[],
                        created,
                        anchor: has_new_anchor.then_some(&cur_anchor),
                    })?;
                    did_fast = true;
                }
            }
            if !did_fast {
                let mut old_blks = Vec::new();
                let cur_parts = read_parts_vec(
                    rel,
                    &ent,
                    None,
                    Some(&mut old_blks),
                    Some(&mut t.state.pages_read),
                    Some(&mut cur_anchor),
                )?
                .unwrap_or_default();
                let drops = opt_slice(e.drop_gens, e.ndrop.max(0) as usize);
                let updates = opt_slice(e.update_parts, e.nupdate.max(0) as usize);
                let expects = (!e.expect_parts.is_null())
                    .then(|| opt_slice(e.expect_parts, e.nupdate.max(0) as usize));
                let res = apply_full_partlist_edit(ApplyFullPartlistEditArgs {
                    f21,
                    relist: e.relist,
                    entry: &mut ent,
                    cur_parts,
                    drop_gens: drops,
                    update_parts: updates,
                    expect_parts: expects,
                    add_parts: add_s,
                    set_col_delta: e.set_col_delta,
                    new_col_delta: e.new_col_delta,
                    cur_anchor,
                    prev_depth,
                })?;
                for d in &res.dropped {
                    if (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                        sift_mf_pg_phase_visit(19);
                        ch.ensure_owners().record_part_change(d, None);
                    }
                }
                for u in &res.applied_updates {
                    if ((u.prev.flags | u.updated.flags) & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0
                    {
                        sift_mf_pg_phase_visit(19);
                        ch.ensure_owners()
                            .record_part_change(&u.prev, Some(&u.updated));
                    }
                }
                note_key_edit(rel, ch, e)?;
                if res.new_min_xid != 0 {
                    ch.new_min_xid = older_active(ch.new_min_xid, res.new_min_xid);
                }
                ch.set_cd_dir |= res.set_cd_dir;
                ch.note_list(res.least_gen);
                if e.nupdate_scopes > 0 || e.relist_scopes {
                    build_scopes_inner(rel, t, ch, e, created)?;
                }
                build_tier_inner(rel, t, ch, e, &res.expire_gens, created)?;
                ent.manifest_gen = new_gen_inner(rel, 1)?;
                if res.use_delta {
                    let merged_updates: Vec<SiftPartDesc> =
                        res.applied_updates.iter().map(|u| u.updated).collect();
                    ent.manifest_blk = write_delta_inner(WriteDeltaInnerArgs {
                        rel,
                        part_id: ent.part_id,
                        generation: ent.manifest_gen,
                        prev_blk,
                        prev_gen,
                        depth: prev_depth + 1,
                        drop_gens: drops,
                        add_parts: add_s,
                        upd_parts: &merged_updates,
                        created,
                        anchor: res.has_anchor.then_some(&res.anchor),
                    })?;
                } else {
                    ch.old.extend_from_slice(&old_blks);
                    ent.manifest_blk = write_partlist_inner(
                        rel,
                        ent.part_id,
                        ent.manifest_gen,
                        &res.parts,
                        created,
                        res.has_anchor.then_some(&res.anchor),
                    )?;
                }
            }
        } else {
            if e.nupdate_scopes > 0 || e.relist_scopes {
                build_scopes_inner(rel, t, ch, e, created)?;
            }
            build_tier_inner(rel, t, ch, e, &[], created)?;
        }
        if is_tail_backed(&ent) {
            apply_tail_edit(rel, t, ch, created, &mut ent, e)?;
        } else {
            if e.set_l0_slab {
                ent.l0_slab_blk = e.new_l0_slab_blk;
            }
            if e.set_pend_del {
                ent.pend_del_blk = e.new_pend_del_blk;
            }
            for i in 0..e.nstruct_release.max(0) as usize {
                ch.struct_release.push(*e.struct_release.add(i));
            }
        }
        sift_mf_refresh_hot_active(&mut ent);
        ch.ents[idx] = ent;
        ch.account(&before, &ent);
        Ok(())
    }
}
fn entry_unsettled(rel: *mut sift_abi::HostRel, e: &SiftPartitionEntry) -> Result<bool, SiftError> {
    if is_tail_backed(e) {
        let mut v = CSiftPartTailView::none(true);
        part_tail_read_inner(rel, e, &mut v)?;
        return Ok(v.l0_head != INVALID_BLOCK_NUMBER
            || v.pd_head != INVALID_BLOCK_NUMBER
            || v.has_col_delta);
    }
    Ok(e.l0_slab_blk != INVALID_BLOCK_NUMBER
        || e.pend_del_blk != INVALID_BLOCK_NUMBER
        || (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
}
pub unsafe extern "C" fn sift_manifest_split(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    split_key: *const u8,
) -> u64 {
    unsafe {
        pg_call_res(rel, || {
            let new_id = bump_counter_inner(rel, true, 1)?;
            let klo = *key_lo.cast::<BoundBytes>();
            let _ = run_change_inner(rel, &[part_id, new_id], None, false, |rel, t, ch, _cr| {
                let lf = find_leaf(t, klo.as_ptr());
                read_leaves(t, lf, 1, ch)?;
                let idx = find_entry_idx(ch, part_id, &klo)?;
                if entry_unsettled(rel.cast(), &ch.ents[idx])? {
                    return Err(SiftError::prereq(
                        format!(
                            "sift index \"{}\": partition {part_id} still holds a slab, pending deletes or a column delta chain",
                            rel_name_str(rel.cast())
                        ),
                        "Flush its slab, fold its deletes and its column deltas first: only partitions made of parts split.",
                    ));
                }
                let parts = read_parts_vec(
                    rel.cast(),
                    &ch.ents[idx],
                    None,
                    None,
                    Some(&mut t.state.pages_read),
                    None,
                )?
                .unwrap_or_default();
                let mut neu = SiftPartitionEntry::default();
                let mut retired_tail = INVALID_BLOCK_NUMBER;
                let rname = sift_f2_pg_rel_name(rel.cast());
                (sift_rs_mf_split_entry(SiftRsMfSplitEntryArgs {
                    rel_name: rname,
                    ent: &mut ch.ents[idx],
                    split_key,
                    new_id,
                    parts: &parts,
                    _nparts: parts.len() as i32,
                    out_new: &mut neu,
                    out_retired_tail: &mut retired_tail,
                }))?;
                if retired_tail != INVALID_BLOCK_NUMBER {
                    ch.struct_release.push(retired_tail);
                    ch.note_tail_bump(ch.ents[idx].part_id);
                }
                ch.ents.insert(idx + 1, neu);
                ch.d_partitions = 1;
                Ok(())
            })?;
            Ok(new_id)
        })
    }
}
pub(crate) fn split_empty_inner(
    rel: *mut sift_abi::HostRel,
    keys: *const BoundBytes,
    n: c_int,
) -> Result<u64, SiftError> {
    let first_id = bump_counter_inner(rel, true, n as u64)?;
    let _ = run_change_inner(rel, &[], None, false, |_rel, t, ch, _cr| {
        read_leaves(t, 0, 1, ch)?;
        let before_n = ch.ents.len();
        ch.ents
            .resize(before_n + n as usize, SiftPartitionEntry::default());
        unsafe {
            sift_rs_mf_split_empty(
                t.meta.manifest_version,
                ch.ents.as_mut_ptr(),
                before_n as i32,
                keys,
                n,
                first_id,
            )
        }?;
        ch.d_partitions = n;
        Ok(())
    })?;
    Ok(first_id)
}
pub unsafe extern "C" fn sift_manifest_merge(
    rel: *mut sift_abi::HostRel,
    keep_id: u64,
    keep_lo: *const u8,
    drop_id: u64,
    drop_lo: *const u8,
) {
    unsafe {
        pg_call_res(rel, || {
            let (klo, dlo) = (*keep_lo.cast::<BoundBytes>(), *drop_lo.cast::<BoundBytes>());
            let _ = run_change_inner(rel, &[keep_id, drop_id], None, false, |rel, t, ch, cr| {
                let lk = find_leaf(t, klo.as_ptr());
                let ld = find_leaf(t, dlo.as_ptr());
                if lk.abs_diff(ld) > 1 {
                    return Err(SiftError::invalid(format!(
                        "sift index \"{}\": partitions {keep_id} and {drop_id} are not neighbours",
                        rel_name_str(rel.cast())
                    )));
                }
                read_leaves(t, lk.min(ld), if lk == ld { 1 } else { 2 }, ch)?;
                let ki = find_entry_idx(ch, keep_id, &klo)?;
                let di = find_entry_idx(ch, drop_id, &dlo)?;
                if entry_unsettled(rel.cast(), &ch.ents[ki])?
                    || entry_unsettled(rel.cast(), &ch.ents[di])?
                {
                    return Err(SiftError::prereq(
                        format!(
                            "sift index \"{}\": partitions {keep_id} and {drop_id} still hold a slab, pending deletes or a column delta chain",
                            rel_name_str(rel.cast())
                        ),
                        "Flush their slabs, fold their deletes and their column deltas first: only partitions made of parts merge.",
                    ));
                }
                if di != ki + 1 && di + 1 != ki {
                    return Err(SiftError::invalid(format!(
                        "sift index \"{}\": partitions {keep_id} and {drop_id} are not neighbours",
                        rel_name_str(rel.cast())
                    )));
                }
                let rname = sift_f2_pg_rel_name(rel.cast());
                let drop_ent = ch.ents[di];
                (sift_rs_mf_merge_bounds(rname, &mut ch.ents[ki], &drop_ent, di == ki + 1))?;
                for idx in [ki, di] {
                    let tblk = disk_tail_blk(&ch.ents[idx]);
                    if tblk != INVALID_BLOCK_NUMBER {
                        ch.struct_release.push(tblk);
                        ch.note_tail_bump(ch.ents[idx].part_id);
                        encode_tail(&mut ch.ents[idx], INVALID_BLOCK_NUMBER);
                        ch.ents[idx].flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                        sift_mf_refresh_hot_active(&mut ch.ents[idx]);
                    }
                }
                if ch.ents[di].nparts != 0 {
                    let (fi, si) = if ki < di { (ki, di) } else { (di, ki) };
                    let mut parts = read_parts_vec(
                        rel.cast(),
                        &ch.ents[fi],
                        None,
                        Some(&mut ch.old),
                        Some(&mut t.state.pages_read),
                        None,
                    )?
                    .unwrap_or_default();
                    let ps = read_parts_vec(
                        rel.cast(),
                        &ch.ents[si],
                        None,
                        Some(&mut ch.old),
                        Some(&mut t.state.pages_read),
                        None,
                    )?
                    .unwrap_or_default();
                    parts.extend_from_slice(&ps);
                    let before_k = ch.ents[ki];
                    let drop_e = ch.ents[di];
                    ch.account(&drop_e, &SiftPartitionEntry::default());
                    sift_mf_fold_entry(
                        &mut ch.ents[ki],
                        opt_slice(parts.as_ptr(), (parts.len() as i32) as usize),
                        parts.len() as i32,
                    );
                    ch.ents[ki].manifest_gen = new_gen_inner(rel.cast(), 1)?;
                    ch.ents[ki].manifest_blk = write_partlist_inner(
                        rel.cast(),
                        ch.ents[ki].part_id,
                        ch.ents[ki].manifest_gen,
                        &parts,
                        cr,
                        None,
                    )?;
                    let after_k = ch.ents[ki];
                    ch.account(&before_k, &after_k);
                }
                ch.ents.remove(di);
                ch.d_partitions = -1;
                Ok(())
            })?;
            Ok(())
        });
    }
}
