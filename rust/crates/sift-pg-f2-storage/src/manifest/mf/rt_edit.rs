use crate::f2::manifest::tierdir::build_tier_inner;
use crate::guard::opt_slice;
use crate::manifest::CSiftPartTailView;
use crate::manifest::aux::{sift_rs_scopedir_format_page, sift_rs_scopedir_merge, sift_rs_scopedir_read};
use crate::manifest::mf::io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, SIFT_F2_FMT_2_1, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_SCOPE_ORD_MAX, disk_tail_blk, encode_tail, free_opt, is_tail_backed,
    rel_name_str, sift_mf_pg_phase_visit, write_image_inner, write_pages_inner,
};
use crate::manifest::mf::rt_parts::{bump_counter_inner, new_gen_inner, peek_head_inner, read_parts_vec, visit_list};
use crate::manifest::mf::rt_tail::part_tail_read_inner;
use crate::manifest::mf::rt_write::{find_entry_idx, find_leaf, read_leaves, run_change_inner};
use crate::manifest::ops::{
    sift_mf_fold_entry, sift_rs_mf_format_delta_page, sift_rs_mf_merge_bounds, sift_rs_mf_split_entry,
};
use crate::manifest::owners_batch::sift_rs_mf_split_empty;
use crate::manifest::pg_io::{XLOG_PAGE_LIMIT, pg_call_res, sift_f2_pg_rel_is_index};
use core::ffi::c_int;
use core::ops::ControlFlow;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::edit::{EditedList, PartListEdit, apply_fast_add_fold};
use sift_f2_manifest::partlist::format_partlist_checkpoint_page;
use sift_f2_manifest::tree_tail::{eval_fast_add_path, plan_tail_edit};
use sift_f2_manifest::wire::{
    SIFT_PARTLIST_CAP, SIFT_SCOPEDIR_CAP, SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::BLCKSZ;
use sift_pg_base::pg::RelFields as _;
use sift_host::{BlockNo, SiftError};
/// Writes a new part list; it holds one page of parts and the page images of one log record.
struct PartListWriter<'a> {
    rel: &'a sift_abi::HostRel,
    part_id: u64,
    generation: u64,
    anchor: Option<&'a SiftColDeltaAnchor>,
    blks: Vec<u32>,
    written: usize,
    imgs: Vec<[u8; BLCKSZ]>,
    parts: Vec<SiftPartDesc>,
}

impl<'a> PartListWriter<'a> {
    fn new(
        rel: &'a sift_abi::HostRel,
        ent: &SiftPartitionEntry,
        created: &mut MfCreated,
        anchor: Option<&'a SiftColDeltaAnchor>,
    ) -> Result<Self, SiftError> {
        let npages = (ent.nparts as usize).div_ceil(SIFT_PARTLIST_CAP);
        Ok(Self {
            rel,
            part_id: ent.part_id,
            generation: ent.manifest_gen,
            anchor,
            blks: (0..npages).map(|_| created.alloc_page(rel)).collect::<Result<_, _>>()?,
            written: 0,
            imgs: Vec::with_capacity(npages.min(XLOG_PAGE_LIMIT as usize)),
            parts: Vec::with_capacity(SIFT_PARTLIST_CAP),
        })
    }

    fn push(&mut self, part: &SiftPartDesc) -> Result<(), SiftError> {
        if self.parts.len() == SIFT_PARTLIST_CAP {
            self.end_page()?;
        }
        self.parts.push(*part);
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), SiftError> {
        let at = self.written + self.imgs.len();
        let next = self.blks.get(at + 1).copied().unwrap_or(INVALID_BLOCK_NUMBER);
        let anchor = self.anchor.filter(|_| at == 0);
        let mut img = [0u8; BLCKSZ];
        format_partlist_checkpoint_page(
            &mut img,
            self.part_id,
            self.generation,
            &self.parts,
            BlockNo::new(next),
            anchor,
        )?;
        self.parts.clear();
        self.imgs.push(img);
        if self.imgs.len() == XLOG_PAGE_LIMIT as usize { self.write() } else { Ok(()) }
    }

    fn write(&mut self) -> Result<(), SiftError> {
        let end = self.written + self.imgs.len();
        write_pages_inner(self.rel, &self.blks[self.written..end], self.imgs.as_flattened())?;
        self.written = end;
        self.imgs.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<u32, SiftError> {
        if !self.parts.is_empty() {
            self.end_page()?;
        }
        self.write()?;
        Ok(self.blks.first().copied().unwrap_or(INVALID_BLOCK_NUMBER))
    }
}

fn write_delta_inner(
    rel: &sift_abi::HostRel,
    part_id: u64,
    generation: u64,
    prev_blk: u32,
    prev_gen: u64,
    depth: u16,
    drop_gens: &[u64],
    add_parts: &[SiftPartDesc],
    upd_parts: &[SiftPartDesc],
    created: &mut MfCreated,
    anchor: Option<&SiftColDeltaAnchor>,
) -> Result<u32, SiftError> {
    let blk = created.alloc_page(rel)?;
    let mut img = [0u8; BLCKSZ];
    let anc_ptr = anchor.map_or(ptr::null(), |a| a as *const _);
    unsafe {
        sift_rs_mf_format_delta_page(
            img.as_mut_ptr(),
            part_id,
            generation,
            prev_blk,
            prev_gen,
            depth,
            drop_gens.as_ptr(),
            drop_gens.len() as i32,
            add_parts.as_ptr(),
            add_parts.len() as i32,
            upd_parts.as_ptr(),
            upd_parts.len() as i32,
            anc_ptr,
        )
    }?;
    write_image_inner(rel, blk, &img)?;
    Ok(blk)
}
pub(crate) fn build_scopes_inner(
    rel: &sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange<'_>,
    e: &CSiftManifestEdit,
    created: &mut MfCreated,
) -> Result<(), SiftError> {
    unsafe {
        let old_start = ch.old.len();
        let (mut cur, mut ncur, mut old_blks) = (ptr::null_mut(), 0i32, ptr::null_mut());
        let mut nold_blks = 0i32;
        sift_rs_scopedir_read(
            rel.as_ptr(),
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
            sift_pg_base::guard::opt_slice(e.update_scopes, e.nupdate_scopes.max(0) as usize)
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
        let merge_res = sift_rs_scopedir_merge(
            cur,
            ncur,
            e.update_scopes,
            e.nupdate_scopes,
            e.expect_scopes,
            &mut applied,
            &mut changed,
            &mut merged,
            &mut nmerged,
        );
        free_opt(cur);
        merge_res?;
        if !e.expect_scopes.is_null() && !e.scope_applied.is_null() {
            ptr::write_volatile(e.scope_applied, applied);
        }
        let write_res: Result<(), SiftError> = if !applied || (!e.relist_scopes && !changed) || nmerged == 0 {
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
                    let next = if p + 1 < npages { blks[p + 1] } else { INVALID_BLOCK_NUMBER };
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
fn note_key_edit(rel: &sift_abi::HostRel, ch: &mut MfChange<'_>, e: &CSiftManifestEdit) -> Result<(), SiftError> {
    if e.nadd == 0 {
        return Ok(());
    }
    if e.key_sig == 0 && !sift_f2_pg_rel_is_index(rel) {
        return Err(SiftError::invariant(format!(
            "sift_table \"{}\": an edit adds parts in no key",
            rel_name_str(rel)
        )));
    }
    ch.note_key_sig(e.key_sig);
    Ok(())
}
fn apply_tail_edit(
    rel: &sift_abi::HostRel,
    t: &MfTree,
    ch: &mut MfChange<'_>,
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
    let will_need =
        (if e.set_l0_slab { e.new_l0_slab_blk != INVALID_BLOCK_NUMBER } else { v.l0_head != INVALID_BLOCK_NUMBER })
            || (if e.set_pend_del {
                e.new_pend_del_blk != INVALID_BLOCK_NUMBER
            } else {
                v.pd_head != INVALID_BLOCK_NUMBER
            })
            || (if e.set_col_delta {
                e.new_col_delta.delta_head_blkno != INVALID_BLOCK_NUMBER
            } else {
                v.has_col_delta
            });
    let tail_gen = if will_need { new_gen_inner(rel, 1)? } else { 0 };
    let plan = plan_tail_edit(
        ent,
        v.to_core(),
        t.meta.common.format_minor,
        t.meta.common.compat_flags,
        e.set_l0_slab,
        e.new_l0_slab_blk,
        e.new_l0_pages,
        e.new_l0_rows,
        e.set_l0_bounds,
        e.new_l0_bounds,
        e.set_pend_del,
        e.new_pend_del_blk,
        e.new_pend_del_pages,
        e.new_pend_del_recs,
        e.set_col_delta,
        e.new_col_delta,
        tail_gen,
    )?;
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
    rel: &sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange<'_>,
    created: &mut MfCreated,
    e: &CSiftManifestEdit,
) -> Result<(), SiftError> {
    unsafe {
        let key_lo = &*e.key_lo.cast::<BoundBytes>();
        let idx = find_entry_idx(ch, e.part_id, key_lo)?;
        let before = ch.ents[idx];
        let mut ent = before;
        let edits_parts =
            e.relist || e.ndrop > 0 || e.nadd > 0 || e.nupdate > 0 || (!is_tail_backed(&ent) && e.set_col_delta);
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
                sift_pg_base::guard::opt_slice(e.add_parts, e.nadd.max(0) as usize)
            } else {
                &[]
            };
            let mut prev_depth = 0u16;
            let (prev_blk, prev_gen, mut did_fast) = (ent.manifest_blk, ent.manifest_gen, false);
            if f21 && !e.relist && ent.manifest_blk != INVALID_BLOCK_NUMBER {
                let (pd, cur_anchor, peek_pages) = peek_head_inner(rel, &ent)?;
                prev_depth = pd;
                if eval_fast_add_path(
                    f21,
                    &ent,
                    e.relist,
                    e.ndrop.max(0) as usize,
                    e.nupdate.max(0) as usize,
                    add_s,
                    t.meta.key_order_change_gen,
                    has_new_anchor,
                    prev_depth,
                )? {
                    t.state.pages_read += peek_pages;
                    note_key_edit(rel, ch, e)?;
                    if e.nupdate_scopes > 0 || e.relist_scopes {
                        build_scopes_inner(rel, t, ch, e, created)?;
                    }
                    build_tier_inner(rel, t, ch, e, &[], created)?;
                    apply_fast_add_fold(&mut ent, add_s, has_new_anchor);
                    ent.manifest_gen = new_gen_inner(rel, 1)?;
                    ent.manifest_blk = write_delta_inner(
                        rel,
                        ent.part_id,
                        ent.manifest_gen,
                        prev_blk,
                        prev_gen,
                        prev_depth + 1,
                        &[],
                        add_s,
                        &[],
                        created,
                        has_new_anchor.then_some(&cur_anchor),
                    )?;
                    did_fast = true;
                }
            }
            if !did_fast {
                let old = ent;
                let drops = opt_slice(e.drop_gens, e.ndrop.max(0) as usize);
                let updates = opt_slice(e.update_parts, e.nupdate.max(0) as usize);
                let expects = (!e.expect_parts.is_null()).then(|| opt_slice(e.expect_parts, e.nupdate.max(0) as usize));
                let edit = PartListEdit::new(&old, drops, updates, expects, add_s)?;
                let mut edited = EditedList::new(&edit, &old);
                let mut small =
                    ((old.nparts as usize) <= SIFT_PARTLIST_CAP).then(|| Vec::with_capacity(old.nparts as usize));
                let read = visit_list(&*rel, &old, None, &mut |part| {
                    if let Some(buf) = &mut small {
                        buf.push(*part);
                    }
                    edited.take(part)?;
                    Ok(ControlFlow::Continue(()))
                })?;
                t.state.pages_read += read.pages_read as i32;
                let new_anchor = e.set_col_delta.then_some(e.new_col_delta);
                let res = edited.finish(f21 && !e.relist, new_anchor, read.anchor, prev_depth)?;
                ent = res.entry;
                for d in &res.dropped {
                    if (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                        sift_mf_pg_phase_visit(19);
                        ch.ensure_owners().record_part_change(d, None);
                    }
                }
                for u in &res.applied_updates {
                    if ((u.prev.flags | u.updated.flags) & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                        sift_mf_pg_phase_visit(19);
                        ch.ensure_owners().record_part_change(&u.prev, Some(&u.updated));
                    }
                }
                note_key_edit(rel, ch, e)?;
                ch.set_cd_dir |= res.set_cd_dir;
                ch.note_list(res.least_gen);
                if e.nupdate_scopes > 0 || e.relist_scopes {
                    build_scopes_inner(rel, t, ch, e, created)?;
                }
                build_tier_inner(rel, t, ch, e, &res.expire_gens, created)?;
                ent.manifest_gen = new_gen_inner(rel, 1)?;
                if res.use_delta {
                    let merged_updates: Vec<SiftPartDesc> = res.applied_updates.iter().map(|u| u.updated).collect();
                    ent.manifest_blk = write_delta_inner(
                        rel,
                        ent.part_id,
                        ent.manifest_gen,
                        prev_blk,
                        prev_gen,
                        prev_depth + 1,
                        drops,
                        add_s,
                        &merged_updates,
                        created,
                        res.has_anchor.then_some(&res.anchor),
                    )?;
                } else {
                    ch.old.extend(read.blocks.iter().map(|b| b.as_u32()));
                    let mut list = PartListWriter::new(&*rel, &ent, created, res.has_anchor.then_some(&res.anchor))?;
                    if let Some(buf) = small {
                        for part in &buf {
                            if let Some(part) = edit.next_version(part, |_, _| {})? {
                                list.push(&part)?;
                            }
                        }
                    } else {
                        let again = visit_list(&*rel, &old, None, &mut |part| {
                            if let Some(part) = edit.next_version(part, |_, _| {})? {
                                list.push(&part)?;
                            }
                            Ok(ControlFlow::Continue(()))
                        })?;
                        t.state.pages_read += again.pages_read as i32;
                    }
                    add_s.iter().try_for_each(|part| list.push(part))?;
                    ent.manifest_blk = list.finish()?;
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
        ent.refresh_hot_active();
        ch.ents[idx] = ent;
        ch.account(&before, &ent);
        Ok(())
    }
}
fn entry_unsettled(rel: &sift_abi::HostRel, e: &SiftPartitionEntry) -> Result<bool, SiftError> {
    if is_tail_backed(e) {
        let mut v = CSiftPartTailView::none(true);
        part_tail_read_inner(rel, e, &mut v)?;
        return Ok(v.l0_head != INVALID_BLOCK_NUMBER || v.pd_head != INVALID_BLOCK_NUMBER || v.has_col_delta);
    }
    Ok(e.l0_slab_blk != INVALID_BLOCK_NUMBER
        || e.pend_del_blk != INVALID_BLOCK_NUMBER
        || (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
}
pub unsafe fn sift_manifest_split(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    split_key: *const u8,
) -> u64 {
    unsafe {
        pg_call_res(rel.as_ptr(), || {
            let new_id = bump_counter_inner(rel, true, 1)?;
            let klo = *key_lo.cast::<BoundBytes>();
            let _ = run_change_inner(rel, &[part_id, new_id], None, false, |rel, t, ch, _cr| {
                let lf = find_leaf(t, &klo);
                read_leaves(t, lf, 1, ch)?;
                let idx = find_entry_idx(ch, part_id, &klo)?;
                if entry_unsettled(rel, &ch.ents[idx])? {
                    return Err(SiftError::prereq(
                        format!(
                            "sift index \"{}\": partition {part_id} still holds a slab, pending deletes or a column delta chain",
                            rel_name_str(rel)
                        ),
                        "Flush its slab, fold its deletes and its column deltas first: only partitions made of parts split.",
                    ));
                }
                let parts = read_parts_vec(rel, &ch.ents[idx], None, None, Some(&mut t.state.pages_read), None)?
                    .unwrap_or_default();
                let mut neu = SiftPartitionEntry::default();
                let mut retired_tail = INVALID_BLOCK_NUMBER;
                let rname = &rel.name();
                (sift_rs_mf_split_entry(
                    rname,
                    &mut ch.ents[idx],
                    split_key,
                    new_id,
                    &parts,
                    parts.len() as i32,
                    &mut neu,
                    &mut retired_tail,
                ))?;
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
pub(crate) fn split_empty_inner(rel: &sift_abi::HostRel, keys: *const BoundBytes, n: c_int) -> Result<u64, SiftError> {
    let first_id = bump_counter_inner(rel, true, n as u64)?;
    let _ = run_change_inner(rel, &[], None, false, |_rel, t, ch, _cr| {
        read_leaves(t, 0, 1, ch)?;
        let before_n = ch.ents.len();
        ch.ents.resize(before_n + n as usize, SiftPartitionEntry::default());
        unsafe {
            sift_rs_mf_split_empty(t.meta.manifest_version, ch.ents.as_mut_ptr(), before_n as i32, keys, n, first_id)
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
        let rel = &*rel;
        pg_call_res(rel.as_ptr(), || {
            let (klo, dlo) = (*keep_lo.cast::<BoundBytes>(), *drop_lo.cast::<BoundBytes>());
            let _ = run_change_inner(rel, &[keep_id, drop_id], None, false, |rel, t, ch, cr| {
                let lk = find_leaf(t, &klo);
                let ld = find_leaf(t, &dlo);
                if lk.abs_diff(ld) > 1 {
                    return Err(SiftError::invalid(format!(
                        "sift index \"{}\": partitions {keep_id} and {drop_id} are not neighbours",
                        rel_name_str(rel)
                    )));
                }
                read_leaves(t, lk.min(ld), if lk == ld { 1 } else { 2 }, ch)?;
                let ki = find_entry_idx(ch, keep_id, &klo)?;
                let di = find_entry_idx(ch, drop_id, &dlo)?;
                if entry_unsettled(rel, &ch.ents[ki])? || entry_unsettled(rel, &ch.ents[di])? {
                    return Err(SiftError::prereq(
                        format!(
                            "sift index \"{}\": partitions {keep_id} and {drop_id} still hold a slab, pending deletes or a column delta chain",
                            rel_name_str(rel)
                        ),
                        "Flush their slabs, fold their deletes and their column deltas first: only partitions made of parts merge.",
                    ));
                }
                if di != ki + 1 && di + 1 != ki {
                    return Err(SiftError::invalid(format!(
                        "sift index \"{}\": partitions {keep_id} and {drop_id} are not neighbours",
                        rel_name_str(rel)
                    )));
                }
                let rname = &rel.name();
                let drop_ent = ch.ents[di];
                (sift_rs_mf_merge_bounds(rname, &mut ch.ents[ki], &drop_ent, di == ki + 1))?;
                for idx in [ki, di] {
                    let tblk = disk_tail_blk(&ch.ents[idx]);
                    if tblk != INVALID_BLOCK_NUMBER {
                        ch.struct_release.push(tblk);
                        ch.note_tail_bump(ch.ents[idx].part_id);
                        encode_tail(&mut ch.ents[idx], INVALID_BLOCK_NUMBER);
                        ch.ents[idx].flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                        ch.ents[idx].refresh_hot_active();
                    }
                }
                if ch.ents[di].nparts != 0 {
                    let (fi, si) = if ki < di { (ki, di) } else { (di, ki) };
                    let mut parts = read_parts_vec(
                        rel,
                        &ch.ents[fi],
                        None,
                        Some(&mut ch.old),
                        Some(&mut t.state.pages_read),
                        None,
                    )?
                    .unwrap_or_default();
                    let ps = read_parts_vec(
                        rel,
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
                        opt_slice(parts.as_ptr(), (parts.len() as i32).max(0) as usize),
                        parts.len() as i32,
                    );
                    ch.ents[ki].manifest_gen = new_gen_inner(rel, 1)?;
                    let mut list = PartListWriter::new(rel, &ch.ents[ki], cr, None)?;
                    parts.iter().try_for_each(|part| list.push(part))?;
                    ch.ents[ki].manifest_blk = list.finish()?;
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
