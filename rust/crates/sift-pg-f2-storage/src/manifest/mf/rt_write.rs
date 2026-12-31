use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::{release_room, struct_release_room};
use crate::f2::manifest::fsm::rt_release::{prepare_release, prepare_struct_release, reserve_release};
use crate::f2::manifest::fsm::rt_struct::{ReleaseBatch, Retire, attach_batches, stage_batch as write_batch_page};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::tierdir::apply_tier_inner;
use crate::manifest::CSiftExtent;
use crate::manifest::mf::io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, PublishGuard, SIFT_F2_FMT_2_1, SIFT_META_INLINE_MAX_PARTS,
    SIFT_RETRY_TRIES, SIFT_ROCOMPAT_PACK_COUNTS, ScratchMcxtGuard, ZERO_BOUND, sift_mf_pg_bump_appends,
    sift_mf_pg_col_meta_set_inline, sift_mf_pg_gate_try, sift_mf_pg_get_top_xid_try, sift_mf_pg_limit,
    sift_mf_pg_phase_visit, sift_mf_pg_rel_unshared, sift_mf_pg_test_fault_try, sift_mf_pg_test_postwal_fault,
    sift_mf_pg_usage, sift_mf_pg_waits_own_xid, sift_owner_stats, split_lock, write_pages_inner,
};
use crate::manifest::mf::rt_edit::apply_edit_inner;
use crate::manifest::mf::rt_owners::{commit_combined_inner, prepare_owners_inner};
use crate::manifest::mf::rt_parts::new_gen_inner;
use crate::manifest::mf::rt_read::{find_key_ver_inner, lock_part_inner, read_tree_paths_inner};
use crate::manifest::pg_io::{
    pg_call_res, pg_check_interrupts, sift_f2_pg_note_block0_x, sift_f2_pg_struct_epoch_attach,
};
use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_fsm::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_CAP, SIFT_FSM_QUEUE_CAP};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::partdir::{int_search, leaf_search};
use sift_f2_manifest::partlist_stream::stamp_manifest_meta_change;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock, xact};
const SIFT_B0_PUBLISH: c_int = 3;
pub(crate) use crate::manifest::mf::rt_edit::build_scopes_inner;
/* ---- Leaf & entry helpers ---- */
pub(crate) fn read_leaves(t: &MfTree, first: usize, span: usize, ch: &mut MfChange<'_>) -> Result<(), SiftError> {
    ch.first = first;
    ch.span = span;
    ch.ents.clear();
    for i in 0..span {
        let Some(Some(ents)) = t.state.leaf_entries.get(first + i) else {
            return Err(SiftError::invariant(format!("leaf {} was not loaded into PartDirTreeState", first + i)));
        };
        ch.ents.extend_from_slice(ents);
    }
    Ok(())
}
pub(crate) fn find_leaf(t: &MfTree, key_lo: &BoundBytes) -> usize {
    int_search(&t.state.leaves, key_lo)
}
pub(crate) fn find_entry_idx(ch: &MfChange<'_>, part_id: u64, key_lo: &[u8; 40]) -> Result<usize, SiftError> {
    let i = leaf_search(&ch.ents, key_lo);
    if i < ch.ents.len() && ch.ents[i].part_id == part_id && ch.ents[i].key_lo == *key_lo {
        return Ok(i);
    }
    Err(SiftError::host_sqlstate(
        make_sqlstate(b'P', b'0', b'0', b'0', b'2') as u32,
        format!("sift: partition {part_id} with that lower bound is not in the manifest"),
    ))
}
/* ---- Retirement & release batch staging ---- */
fn release_capacity(batch: &ReleaseBatch) -> usize {
    let cap = sift_mf_pg_limit(0, SIFT_FSM_PAGE_CAP as i64) as usize;
    if batch.size_class == SIFT_FSM_CLASS_QUEUE { cap.min(SIFT_FSM_QUEUE_CAP) } else { cap }
}
fn stage_batch(rel: &HostRel, b: &mut ReleaseBatch, created: &mut MfCreated) -> Result<(), SiftError> {
    let blk = created.stage_block(rel, false)?;
    let (p0, w0) = sift_mf_pg_usage();
    write_batch_page(rel, b, blk)?;
    let (p1, w1) = sift_mf_pg_usage();
    unsafe {
        sift_owner_stats.queue_pages += p1.saturating_sub(p0);
        sift_owner_stats.queue_wal += w1.saturating_sub(w0);
        sift_owner_stats.staged += 1;
    }
    Ok(())
}
impl MfChange<'_> {
    pub(crate) fn retired(&mut self) -> Result<&mut Retire, SiftError> {
        self.retire.as_deref_mut().ok_or_else(|| SiftError::invariant("retire not initialized"))
    }
}
pub(crate) fn retire_one(
    rel: &HostRel,
    ch: &mut MfChange<'_>,
    created: &mut MfCreated,
    extent: CSiftExtent,
    structural: bool,
) -> Result<(), SiftError> {
    let use_struct = structural && sift_f2_pg_struct_epoch_attach()?;
    let r = ch.retired()?;
    let b = if use_struct { &mut r.structural } else { &mut r.payload };
    if b.extents.len() == release_capacity(b) {
        stage_batch(rel, b, created)?;
    }
    b.push(&[extent]);
    Ok(())
}
fn prepare_retire(rel: &HostRel, ch: &mut MfChange<'_>, created: &mut MfCreated) -> Result<(), SiftError> {
    sift_mf_pg_phase_visit(6);
    let struct_blks = core::mem::take(&mut ch.struct_release);
    for &start in &struct_blks {
        retire_one(rel, ch, created, CSiftExtent { start, nblocks: 1 }, true)?;
    }
    ch.struct_release = struct_blks;
    let old_blks = core::mem::take(&mut ch.old);
    for &start in &old_blks {
        retire_one(rel, ch, created, CSiftExtent { start, nblocks: 1 }, false)?;
    }
    ch.old = old_blks;
    let rel_exts = core::mem::take(&mut ch.release);
    for ext in &rel_exts {
        retire_one(rel, ch, created, *ext, false)?;
    }
    ch.release = rel_exts;
    for &(start, nblocks) in ch.batch.map_or(&[][..], |batch| &batch.retired) {
        retire_one(rel, ch, created, CSiftExtent { start, nblocks }, false)?;
    }
    let r = ch.retired()?;
    if r.structural.count > 0 {
        prepare_struct_release(rel, r.structural.count)?;
    }
    if r.structural.has_pages() {
        stage_batch(rel, &mut r.structural, created)?;
    }
    if !r.payload.extents.is_empty() && r.payload.has_pages() {
        stage_batch(rel, &mut r.payload, created)?;
    }
    Ok(())
}
/* ---- Core publish & retry loop ---- */
fn lock_release_room(rel: &HostRel, n: u32, nstruct: u32) -> Result<PgBuf, SiftError> {
    if n > 0 {
        prepare_release(rel, n)?;
    }
    let meta = PgBuf::lock_meta(rel, Lock::Exclusive)?;
    if (n == 0 || release_room(rel, n)?) && (nstruct == 0 || struct_release_room(rel, nstruct, false)?) {
        return Ok(meta);
    }
    drop(meta);
    reserve_release(rel, n, nstruct)
}
pub(crate) fn mf_publish_inner(
    rel: &sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange<'_>,
    created: &mut MfCreated,
    version: &mut u64,
    publish: &mut PublishGuard,
) -> Result<bool, SiftError> {
    unsafe {
        let new_version = t.meta.manifest_version + 1;
        let mut locked_start = 0u64;
        sift_mf_pg_phase_visit(3);
        if let Some(batch) = ch.batch {
            sift_mf_pg_phase_visit(20);
            for &(part_gen, blk, slot) in &batch.packed {
                sift_mf_pg_phase_visit(19);
                ch.ensure_owners().push(blk, slot, false, part_gen);
            }
        }
        sift_mf_pg_phase_visit(5);
        ch.retire = Some(Box::default());
        if ch.owners.is_some() {
            if !sift_f2_pg_struct_epoch_attach()? && publish.0.lock.is_null() {
                publish.acquire(rel, true)?;
                locked_start = sift_mf_pg_usage().0;
            }
            if !prepare_owners_inner(rel, t, ch, created)? {
                sift_owner_stats.conflicts += 1;
                publish.unlock();
                return Ok(false);
            }
        }
        let explicit = match (ch.leaves.as_deref(), ch.offsets.as_deref()) {
            (Some(l), Some(o)) => Some((l, o)),
            _ => None,
        };
        let (root, level, dead) = t.state.build_cow_directory(
            new_version,
            ch.first,
            ch.span,
            explicit,
            &ch.ents,
            || created.alloc_page(rel),
            |blks, imgs| write_pages_inner(rel, blks, imgs),
        )?;
        for blk in dead {
            retire_one(rel, ch, created, CSiftExtent { start: blk, nblocks: 1 }, true)?;
        }
        for i in 0..ch.span {
            let leaf = ch.leaves.as_ref().map_or(ch.first + i, |v| v[i] as usize);
            let cblk = t.state.leaves[leaf].child_blk;
            retire_one(rel, ch, created, CSiftExtent { start: cblk, nblocks: 1 }, true)?;
        }
        prepare_retire(rel, ch, created)?;
        let payload_count = ch.retire.as_ref().map_or(0, |r| r.payload.count);
        let safexid = if sift_mf_pg_waits_own_xid(rel, payload_count) {
            let mut x = 0u64;
            sift_mf_pg_get_top_xid_try(&mut x)?;
            x
        } else {
            0
        };
        if ch.key_sig != 0
            && (t.meta.active_key_order_hash != ch.key_sig || ch.key_mixed)
            && (t.meta.active_key_order_hash != 0 || ch.key_mixed)
        {
            ch.key_cut = new_gen_inner(rel, 1)?;
        }
        if publish.0.lock.is_null() {
            publish.acquire(rel, true)?;
            if ch.owners.is_some() {
                locked_start = sift_mf_pg_usage().0;
            }
        }
        let (p_used, s_used) = {
            let r = ch.retired()?;
            (r.payload.extents.len() as u32, r.structural.extents.len() as u32)
        };
        let buf0 = lock_release_room(rel, p_used, s_used)?;
        sift_f2_pg_note_block0_x(SIFT_B0_PUBLISH);
        let m0 = buf0.page().index_meta();
        if m0.manifest_version != t.meta.manifest_version
            || m0.partdir_root_blk != t.meta.partdir_root_blk
            || (ch.owners.is_some() && *buf0.page().owner_root() != ch.old_owners)
        {
            drop(buf0);
            if ch.owners.is_some() {
                sift_owner_stats.conflicts += 1;
            }
            publish.unlock();
            return Ok(false);
        }
        let mut sx = safexid;
        if payload_count > 0 && sx == 0 && !sift_mf_pg_rel_unshared(rel) {
            sx = xact::next_full_xid();
        }
        sift_mf_pg_test_fault_try(0)?;
        sift_mf_pg_test_fault_try(1)?;
        let mut x = PgXlog::start(rel)?;
        let meta = x.register(buf0)?;
        let page = x.page_mut(meta);
        let m = page.index_meta_mut();
        m.manifest_version = new_version;
        m.partdir_root_blk = root;
        m.partdir_level = u32::from(level);
        if ch.owners.is_some() {
            *page.owner_root_mut() = ch.new_owners;
        }
        let m = page.index_meta_mut();
        m.common.ro_compat_flags |= SIFT_ROCOMPAT_PACK_COUNTS;
        let inl_n = if !t.state.sparse
            && ch.first == 0
            && ch.span == t.state.leaves.len()
            && ch.ents.len() <= SIFT_META_INLINE_MAX_PARTS
        {
            ch.ents.len() as i32
        } else {
            -1
        };
        sift_mf_pg_col_meta_set_inline(page.as_mut_ptr(), ch.ents.as_ptr(), inl_n);
        let m = page.index_meta_mut();
        let is_f21 = m.common.format_minor >= SIFT_F2_FMT_2_1;
        stamp_manifest_meta_change(
            m,
            &ch.ents,
            i64::from(ch.d_partitions),
            ch.d_rows,
            ch.d_dead,
            ch.d_bytes,
            ch.d_l0,
            ch.set_scopes,
            ch.scope_dir_blk,
            ch.nscopes,
            ch.scope_dir_gen,
            ch.set_cd_dir,
            ch.set_part_tail,
            ch.set_ptal_v2,
            is_f21,
            ch.key_sig,
            ch.key_mixed,
            ch.key_cut,
            ch.key_lists,
            ch.key_least_gen,
        )?;
        if ch.set_tier {
            apply_tier_inner(m, ch);
        }
        page.seal_index_meta();
        let r = ch.retired()?;
        if r.payload.count > 0 || r.structural.count > 0 {
            let (p_b, w_b) = sift_mf_pg_usage();
            attach_batches(rel, &mut x, r, sx)?;
            let (p_a, w_a) = sift_mf_pg_usage();
            sift_owner_stats.queue_pages += p_a.saturating_sub(p_b);
            sift_owner_stats.queue_wal += w_a.saturating_sub(w_b);
        }
        let packed = r.packed;
        x.finish()?;
        if ch.owners.is_some() {
            let (p_a, _) = sift_mf_pg_usage();
            sift_owner_stats.publications += 1;
            sift_owner_stats.retired += packed;
            sift_owner_stats.locked_pages += p_a.saturating_sub(locked_start);
        }
        if !ch.tail_bump_parts.is_empty() {
            sift_mf_pg_bump_appends(rel, ch.tail_bump_parts.as_ptr(), ch.tail_bump_parts.len() as i32);
        }
        created.mark_published();
        *version = new_version;
        ch.note_committed();
        created.commit_staged();
        sift_mf_pg_test_postwal_fault()?;
        Ok(true)
    }
}
/* ---- run_change retry harness ---- */
pub(crate) fn retry_publish_loop<F>(
    rel: &sift_abi::HostRel,
    mcxt_name: &core::ffi::CStr,
    tries: usize,
    created: &mut MfCreated,
    version: &mut u64,
    mut attempt_fn: F,
) -> Result<(), SiftError>
where
    F: FnMut(usize, &mut MfCreated, &mut PublishGuard, &mut u64) -> Result<bool, SiftError>,
{
    let scratch = ScratchMcxtGuard::enter(mcxt_name)?;
    let mut publish = PublishGuard::empty();
    for attempt in 0..tries {
        pg_check_interrupts()?;
        *created = MfCreated::new();
        match attempt_fn(attempt, created, &mut publish, version) {
            Ok(true) => return Ok(()),
            Ok(false) => {
                created.free_created(rel, false);
                *created = MfCreated::new();
                scratch.reset();
            }
            Err(e) => {
                created.discard_staged(rel);
                return Err(e);
            }
        }
    }
    Err(SiftError::invariant("manifest publish retry loop exhausted"))
}
pub(crate) fn run_change_inner<'c, F>(
    rel: &sift_abi::HostRel,
    lock_ids: &[u64],
    path_key: Option<&BoundBytes>,
    combine: bool,
    mut build: F,
) -> Result<u64, SiftError>
where
    F: FnMut(&sift_abi::HostRel, &mut MfTree, &mut MfChange<'c>, &mut MfCreated) -> Result<(), SiftError>,
{
    let topology = lock_ids.len() == 2;
    let ordered: Vec<u64> = if lock_ids.len() == 2 {
        let (a, b) = (lock_ids[0].min(lock_ids[1]), lock_ids[0].max(lock_ids[1]));
        if a == b { vec![a] } else { vec![a, b] }
    } else {
        lock_ids.to_vec()
    };
    let _split = topology.then(|| split_lock(rel).hold(LockMode::EXCLUSIVE)).transpose()?;
    let _parts = ordered
        .iter()
        .map(|&id| PartLock::Change.of(rel, id).hold(LockMode::EXCLUSIVE))
        .collect::<Result<Vec<_>, _>>()?;
    let mut created = MfCreated::new();
    let (mut combined_committed, mut version) = (false, 0u64);
    let res = retry_publish_loop(
        rel,
        c"sift manifest change",
        SIFT_RETRY_TRIES,
        &mut created,
        &mut version,
        |attempt, created, publish, version| {
            let mut t = match path_key {
                Some(k) => read_tree_paths_inner(rel, core::slice::from_ref(k))?,
                None => read_tree_paths_inner(rel, &[])?,
            };
            let mut ch = MfChange::default();
            build(rel, &mut t, &mut ch, created)?;
            if ch.conflict {
                return Ok(true);
            }
            sift_mf_pg_gate_try(1)?;
            if publish.0.lock.is_null()
                && combine
                && let Some(pk) = path_key
                && commit_combined_inner(
                    rel,
                    &ch,
                    created,
                    &mut combined_committed,
                    lock_ids[0],
                    pk,
                    version,
                    SIFT_RETRY_TRIES - attempt,
                )?
            {
                created.blks.clear();
                return Ok(true);
            }
            mf_publish_inner(rel, &mut t, &mut ch, created, version, publish)
        },
    );
    if let Err(e) = res {
        if !combined_committed {
            created.free_created(rel, true);
        }
        note_orphans(rel);
        return Err(e);
    }
    Ok(version)
}
/* ---- Public commit entrypoints ---- */
pub fn manifest_commit_inner(rel: &sift_abi::HostRel, edit: &CSiftManifestEdit) -> Result<u64, SiftError> {
    unsafe {
        sift_mf_pg_gate_try(0)?;
        let key_lo = &*edit.key_lo.cast::<BoundBytes>();
        let committed = edit.committed.cast::<Cell<bool>>().as_ref();
        run_change_inner(rel, &[edit.part_id], Some(key_lo), true, |rel, t, ch, created| {
            ch.committed = committed;
            let lf = find_leaf(t, key_lo);
            read_leaves(t, lf, 1, ch)?;
            apply_edit_inner(rel, t, ch, created, edit)?;
            if edit.scope_applied.is_null() || { ptr::read_volatile(edit.scope_applied) } {
                let rs = if edit.nrelease > 0 && !edit.release.is_null() {
                    sift_pg_base::guard::opt_slice(edit.release, edit.nrelease.max(0) as usize)
                } else {
                    &[]
                };
                ch.release.extend_from_slice(rs);
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_manifest_commit(rel: *mut sift_abi::HostRel, edit: *const CSiftManifestEdit) -> u64 {
    pg_call_res(rel, || manifest_commit_inner(unsafe { &*rel }, unsafe { &*edit }))
}
pub unsafe fn sift_manifest_commit_directory(rel: &sift_abi::HostRel, ed: &mut CSiftManifestEdit) -> u64 {
    pg_call_res(rel.as_ptr(), || {
        let (_, e0) = find_key_ver_inner(rel, Some(&ZERO_BOUND), false)?;
        let mut locked = e0.part_id;
        let (ent, _lock) = lock_part_inner(rel, &mut locked, &ZERO_BOUND)?;
        ed.part_id = ent.part_id;
        ed.key_lo = ent.key_lo.as_ptr();
        manifest_commit_inner(rel, ed)
    })
}
pub(crate) fn commit_many_inner(
    rel: &sift_abi::HostRel,
    edits: *const CSiftManifestEdit,
    n: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        sift_mf_pg_gate_try(0)?;
        if n <= 0 {
            return Ok(0);
        }
        let es = sift_pg_base::guard::opt_slice(edits, n.max(0) as usize);
        let mut all_rel = Vec::new();
        for e in es {
            if e.nrelease > 0 && !e.release.is_null() {
                all_rel.extend_from_slice(sift_pg_base::guard::opt_slice(e.release, e.nrelease.max(0) as usize));
            }
        }
        let committed = es[0].committed.cast::<Cell<bool>>().as_ref();
        run_change_inner(rel, &[], None, false, |rel, t, ch, created| {
            let mut lo = usize::MAX;
            let mut hi = 0usize;
            for e in es {
                let lf = find_leaf(t, &*e.key_lo.cast::<BoundBytes>());
                lo = lo.min(lf);
                hi = hi.max(lf);
            }
            read_leaves(t, lo, hi - lo + 1, ch)?;
            ch.committed = committed;
            for e in es {
                apply_edit_inner(rel, t, ch, created, e)?;
            }
            ch.release.extend_from_slice(&all_rel);
            Ok(())
        })
    }
}
pub(crate) use commit_many_inner as manifest_commit_many_inner;
