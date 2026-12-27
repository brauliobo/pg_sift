//! Format 2 Manifest CoW publish, retry harness, and commit entrypoints
//! (split from `mf_rt_edit.rs` and `mf_rt_owners.rs` to stay well under 1000 LOC).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_CAP, SIFT_FSM_QUEUE_CAP,
};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::partlist_stream::stamp_manifest_meta_change;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2::manifest::tierdir::apply_tier_inner;
use crate::manifest::CSiftExtent;
use crate::manifest::batch::sift_manifest_batch_next;
use crate::manifest::batch::sift_manifest_batch_packed_next;
use crate::manifest::batch::sift_manifest_batch_packed_rewind;
use crate::manifest::batch::sift_manifest_batch_rewind;
use crate::manifest::fsm::rt_reclaim::release_room_inner;
use crate::manifest::fsm::rt_release::prepare_release_inner;
use crate::manifest::fsm::rt_release::prepare_struct_release_inner;
use crate::manifest::fsm::rt_release::reserve_release_inner;
use crate::manifest::fsm::rt_struct::attach_batches_inner;
use crate::manifest::fsm::rt_struct::stage_batch_inner;
use crate::manifest::fsm::rt_struct::struct_release_room_inner;
use crate::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::manifest::mf::io::CSiftManifestEdit;
use crate::manifest::mf::io::MfChange;
use crate::manifest::mf::io::MfCreated;
use crate::manifest::mf::io::MfTree;
use crate::manifest::mf::io::PublishGuard;
use crate::manifest::mf::io::SIFT_F2_FMT_2_1;
use crate::manifest::mf::io::SIFT_META_INLINE_MAX_PARTS;
use crate::manifest::mf::io::SIFT_RETRY_TRIES;
use crate::manifest::mf::io::SIFT_ROCOMPAT_PACK_COUNTS;
use crate::manifest::mf::io::ScratchMcxtGuard;
use crate::manifest::mf::io::ZERO_BOUND;
use crate::manifest::mf::io::older_active;
use crate::manifest::mf::io::owner_root_mut;
use crate::manifest::mf::io::owner_root_ref;
use crate::manifest::mf::io::sift_mf_pg_bump_appends;
use crate::manifest::mf::io::sift_mf_pg_col_meta_set_inline;
use crate::manifest::mf::io::sift_mf_pg_gate_try;
use crate::manifest::mf::io::sift_mf_pg_get_top_xid_try;
use crate::manifest::mf::io::sift_mf_pg_limit;
use crate::manifest::mf::io::sift_mf_pg_part_lock_release;
use crate::manifest::mf::io::sift_mf_pg_part_lock_try;
use crate::manifest::mf::io::sift_mf_pg_phase_visit;
use crate::manifest::mf::io::sift_mf_pg_rel_unshared;
use crate::manifest::mf::io::sift_mf_pg_split_lock_try;
use crate::manifest::mf::io::sift_mf_pg_split_unlock;
use crate::manifest::mf::io::sift_mf_pg_test_fault_try;
use crate::manifest::mf::io::sift_mf_pg_test_postwal_fault;
use crate::manifest::mf::io::sift_mf_pg_usage;
use crate::manifest::mf::io::sift_mf_pg_waits_own_xid;
use crate::manifest::mf::io::sift_owner_stats;
use crate::manifest::mf::io::write_pages_inner;
use crate::manifest::mf::rt_edit::apply_edit_inner;
use crate::manifest::mf::rt_owners::commit_combined_inner;
use crate::manifest::mf::rt_owners::prepare_owners_inner;
use crate::manifest::mf::rt_parts::new_gen_inner;
use crate::manifest::mf::rt_read::find_key_ver_inner;
use crate::manifest::mf::rt_read::lock_part_inner;
use crate::manifest::mf::rt_read::read_tree_paths_inner;
use crate::manifest::ops::sift_rs_mf_int_search;
use crate::manifest::ops::sift_rs_mf_leaf_search;
use crate::manifest::pg_io::BUFFER_LOCK_EXCLUSIVE;
use crate::manifest::pg_io::CReleaseBatch;
use crate::manifest::pg_io::CSiftRetire;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::PgXlog;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::pg_check_interrupts;
use crate::manifest::pg_io::sift_f2_pg_buf_page;
use crate::manifest::pg_io::sift_f2_pg_next_fxid;
use crate::manifest::pg_io::sift_f2_pg_note_block0_x;
use crate::manifest::pg_io::sift_f2_pg_rel_locator;
use crate::manifest::pg_io::sift_f2_pg_struct_epoch_attach;

const SIFT_B0_PUBLISH: c_int = 3;

pub(crate) use crate::manifest::mf::rt_edit::build_scopes_inner;

/* ---- Leaf & entry helpers ---- */

pub(crate) fn read_leaves(
    t: &MfTree,
    first: usize,
    span: usize,
    ch: &mut MfChange,
) -> Result<(), SiftError> {
    ch.first = first;
    ch.span = span;
    ch.ents.clear();
    for i in 0..span {
        let Some(Some(ents)) = t.state.leaf_entries.get(first + i) else {
            return Err(SiftError::Invariant {
                msg: format!("leaf {} was not loaded into PartDirTreeState", first + i),
            });
        };
        ch.ents.extend_from_slice(ents);
    }
    Ok(())
}

pub(crate) fn find_leaf(t: &MfTree, key_lo: *const u8) -> usize {
    unsafe {
        sift_rs_mf_int_search(t.state.leaves.as_ptr(), t.state.leaves.len() as i32, key_lo) as usize
    }
}

pub(crate) fn find_entry_idx(
    ch: &MfChange,
    part_id: u64,
    key_lo: &[u8; 40],
) -> Result<usize, SiftError> {
    let i = unsafe {
        sift_rs_mf_leaf_search(ch.ents.as_ptr(), ch.ents.len() as i32, key_lo.as_ptr()) as usize
    };
    if i < ch.ents.len() && ch.ents[i].part_id == part_id && ch.ents[i].key_lo == *key_lo {
        return Ok(i);
    }
    Err(SiftError::HostSqlState {
        sqlstate: make_sqlstate(b'P', b'0', b'0', b'0', b'2') as u32,
        msg: format!("sift: partition {part_id} with that lower bound is not in the manifest"),
        detail: String::new(),
        hint: String::new(),
    })
}

/* ---- Retirement & release batch staging ---- */

fn retire_init(ch: &mut MfChange) {
    sift_mf_pg_phase_visit(5);
    let mut r = Box::<CSiftRetire>::default();
    let ext_ptr = r.ext.as_mut_ptr();
    r.structural.ext = ext_ptr;
    r.payload.ext = unsafe { ext_ptr.add(SIFT_FSM_PAGE_CAP) };
    r.structural.cls = SIFT_FSM_CLASS_STRUCT_Q;
    r.payload.cls = SIFT_FSM_CLASS_QUEUE;
    r.structural.head = INVALID_BLOCK_NUMBER;
    r.payload.head = INVALID_BLOCK_NUMBER;
    ch.retire = Some(r);
}

fn release_capacity(batch: &CReleaseBatch) -> c_int {
    let cap = sift_mf_pg_limit(0, SIFT_FSM_PAGE_CAP as i64) as c_int;
    if batch.cls == SIFT_FSM_CLASS_QUEUE {
        cap.min(SIFT_FSM_QUEUE_CAP as c_int)
    } else {
        cap
    }
}

fn stage_batch(
    rel: *mut sift_abi::HostRel,
    b: &mut CReleaseBatch,
    created: &mut MfCreated,
) -> Result<(), SiftError> {
    let blk = created.stage_block(rel, false)?;
    let (mut p0, mut w0) = (0u64, 0u64);
    sift_mf_pg_usage(&mut p0, &mut w0);
    stage_batch_inner(rel, b, blk)?;
    unsafe {
        let (mut p1, mut w1) = (0u64, 0u64);
        sift_mf_pg_usage(&mut p1, &mut w1);
        sift_owner_stats.queue_pages += p1.saturating_sub(p0);
        sift_owner_stats.queue_wal += w1.saturating_sub(w0);
        sift_owner_stats.staged += 1;
    }
    Ok(())
}

pub(crate) fn retire_one(
    rel: *mut sift_abi::HostRel,
    ch: &mut MfChange,
    created: &mut MfCreated,
    extent: CSiftExtent,
    structural: bool,
) -> Result<(), SiftError> {
    let use_struct = structural && sift_f2_pg_struct_epoch_attach();
    let r = ch.retire.as_deref_mut().expect("retire initialized");
    let b = if use_struct {
        &mut r.structural
    } else {
        &mut r.payload
    };
    if b.used == release_capacity(b) {
        stage_batch(rel, b, created)?;
    }
    unsafe { *b.ext.add(b.used as usize) = extent };
    b.used += 1;
    b.count += 1;
    b.blocks += u64::from(extent.nblocks);
    Ok(())
}

fn prepare_retire(
    rel: *mut sift_abi::HostRel,
    ch: &mut MfChange,
    created: &mut MfCreated,
) -> Result<(), SiftError> {
    sift_mf_pg_phase_visit(6);
    let struct_blks = core::mem::take(&mut ch.struct_release);
    for blk in &struct_blks {
        retire_one(
            rel,
            ch,
            created,
            CSiftExtent {
                start: *blk,
                nblocks: 1,
            },
            true,
        )?;
    }
    ch.struct_release = struct_blks;
    let old_blks = core::mem::take(&mut ch.old);
    for blk in &old_blks {
        retire_one(
            rel,
            ch,
            created,
            CSiftExtent {
                start: *blk,
                nblocks: 1,
            },
            false,
        )?;
    }
    ch.old = old_blks;
    let rel_exts = core::mem::take(&mut ch.release);
    for ext in &rel_exts {
        retire_one(rel, ch, created, *ext, false)?;
    }
    ch.release = rel_exts;
    if !ch.batch.is_null() {
        let mut left = unsafe { sift_manifest_batch_rewind(ch.batch) };
        let r = ch.retire.as_deref_mut().expect("retire initialized");
        let cap = release_capacity(&r.payload);
        while left > 0 {
            if r.payload.used == cap {
                stage_batch(rel, &mut r.payload, created)?;
            }
            let n = unsafe {
                sift_manifest_batch_next(
                    ch.batch,
                    r.payload.ext.add(r.payload.used as usize),
                    cap - r.payload.used,
                )
            };
            if n <= 0 || (n as u64) > left {
                return Err(SiftError::Invariant {
                    msg: "manifest batch retirement stream length mismatch".to_owned(),
                });
            }
            for i in 0..n as usize {
                let nb = unsafe { (*r.payload.ext.add(r.payload.used as usize + i)).nblocks };
                r.payload.blocks += u64::from(nb);
            }
            r.payload.used += n;
            r.payload.count += n;
            left -= n as u64;
        }
    }
    let r = ch.retire.as_deref_mut().expect("retire initialized");
    if r.structural.count > 0 {
        prepare_struct_release_inner(rel, r.structural.count)?;
    }
    if r.structural.head != INVALID_BLOCK_NUMBER {
        stage_batch(rel, &mut r.structural, created)?;
    }
    if r.payload.used > 0 && r.payload.head != INVALID_BLOCK_NUMBER {
        stage_batch(rel, &mut r.payload, created)?;
    }
    Ok(())
}

/* ---- Core publish & retry loop ---- */

fn lock_release_room(
    rel: *mut sift_abi::HostRel,
    n: c_int,
    nstruct: c_int,
) -> Result<PgBuf, SiftError> {
    if n > 0 {
        prepare_release_inner(rel, n)?;
    }
    let buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let ok = (n == 0 || release_room_inner(rel, n)?)
        && (nstruct == 0 || struct_release_room_inner(rel, nstruct, false)?);
    if ok {
        return Ok(buf0);
    }
    drop(buf0);
    let raw = reserve_release_inner(rel, n, nstruct)?;
    Ok(PgBuf {
        buf: raw,
        page: unsafe { sift_f2_pg_buf_page(raw) },
    })
}

pub(crate) fn mf_publish_inner(
    rel: *mut sift_abi::HostRel,
    t: &mut MfTree,
    ch: &mut MfChange,
    created: &mut MfCreated,
    version: &mut u64,
    publish: &mut PublishGuard,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let new_version = t.meta.manifest_version + 1;
        let mut locked_start = 0u64;
        sift_mf_pg_phase_visit(3);
        if !ch.batch.is_null() {
            sift_mf_pg_phase_visit(20);
            let mut left = sift_manifest_batch_packed_rewind(ch.batch);
            let mut blk = 0u32;
            let mut slot = 0u16;
            let mut gen_v = 0u64;
            while sift_manifest_batch_packed_next(ch.batch, &mut blk, &mut slot, &mut gen_v) {
                sift_mf_pg_phase_visit(19);
                ch.ensure_owners().push(blk, slot, false, gen_v);
                left -= 1;
            }
            if left != 0 {
                return Err(SiftError::Invariant {
                    msg: "manifest batch packed slot stream length mismatch".to_owned(),
                });
            }
        }
        retire_init(ch);
        if ch.owners.is_some() {
            if !sift_f2_pg_struct_epoch_attach() && publish.0.lock.is_null() {
                publish.acquire(rel, true)?;
                let mut w = 0u64;
                sift_mf_pg_usage(&mut locked_start, &mut w);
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
            retire_one(
                rel,
                ch,
                created,
                CSiftExtent {
                    start: blk,
                    nblocks: 1,
                },
                true,
            )?;
        }
        for i in 0..ch.span {
            let leaf = ch.leaves.as_ref().map_or(ch.first + i, |v| v[i] as usize);
            let cblk = t.state.leaves[leaf].child_blk;
            retire_one(
                rel,
                ch,
                created,
                CSiftExtent {
                    start: cblk,
                    nblocks: 1,
                },
                true,
            )?;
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
                let mut w = 0u64;
                sift_mf_pg_usage(&mut locked_start, &mut w);
            }
        }
        let (p_used, s_used) = {
            let r = ch.retire.as_ref().expect("retire initialized");
            (r.payload.used, r.structural.used)
        };
        let buf0 = lock_release_room(rel, p_used, s_used)?;
        sift_f2_pg_note_block0_x(SIFT_B0_PUBLISH);
        let m0 = &*buf0
            .page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>();
        let o0 = *owner_root_ref(buf0.page);
        if m0.manifest_version != t.meta.manifest_version
            || m0.partdir_root_blk != t.meta.partdir_root_blk
            || (ch.owners.is_some() && o0 != ch.old_owners)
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
            sx = sift_f2_pg_next_fxid();
        }
        sift_mf_pg_test_fault_try(0)?;
        sift_mf_pg_test_fault_try(1)?;
        let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
        let p0 = x.register_owned(buf0, 0)?;
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        m.manifest_version = new_version;
        m.partdir_root_blk = root;
        m.partdir_level = u32::from(level);
        if ch.owners.is_some() {
            *owner_root_mut(p0) = ch.new_owners;
        }
        m.common.ro_compat_flags |= SIFT_ROCOMPAT_PACK_COUNTS;
        let inl_n = if !t.state.sparse
            && ch.first == 0
            && ch.span == t.state.leaves.len()
            && ch.ents.len() <= SIFT_META_INLINE_MAX_PARTS
        {
            ch.ents.len() as c_int
        } else {
            -1
        };
        sift_mf_pg_col_meta_set_inline(p0, ch.ents.as_ptr(), inl_n);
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
            m.common.format_minor >= SIFT_F2_FMT_2_1,
            ch.key_sig,
            ch.key_mixed,
            ch.key_cut,
            ch.key_lists,
            ch.key_least_gen,
        )?;
        if ch.set_tier {
            apply_tier_inner(m, ch);
        }
        m.oldest_active_xid = older_active(m.oldest_active_xid, ch.new_min_xid);
        let sz = m.common.struct_size as usize;
        meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
        let r = ch.retire.as_deref_mut().expect("retire initialized");
        if r.payload.count > 0 || r.structural.count > 0 {
            let (mut p_b, mut w_b) = (0u64, 0u64);
            sift_mf_pg_usage(&mut p_b, &mut w_b);
            attach_batches_inner(rel, &mut x.raw, r, sx)?;
            {
                let (mut p_a, mut w_a) = (0u64, 0u64);
                sift_mf_pg_usage(&mut p_a, &mut w_a);
                sift_owner_stats.queue_pages += p_a.saturating_sub(p_b);
                sift_owner_stats.queue_wal += w_a.saturating_sub(w_b);
            }
        }
        x.finish()?;
        if ch.owners.is_some() {
            let (mut p_a, mut w_a) = (0u64, 0u64);

            sift_mf_pg_usage(&mut p_a, &mut w_a);
            sift_owner_stats.publications += 1;
            sift_owner_stats.retired += r.packed;
            sift_owner_stats.locked_pages += p_a.saturating_sub(locked_start);
        }
        if !ch.tail_bump_parts.is_empty() {
            sift_mf_pg_bump_appends(
                rel,
                ch.tail_bump_parts.as_ptr(),
                ch.tail_bump_parts.len() as c_int,
            );
        }
        created.mark_published();
        *version = new_version;
        if !ch.committed.is_null() {
            ptr::write_volatile(ch.committed, true);
        }
        created.commit_staged();
        sift_mf_pg_test_postwal_fault()?;
        Ok(true)
    }
}

/* ---- run_change retry harness ---- */

pub(crate) fn retry_publish_loop<F>(
    rel: *mut sift_abi::HostRel,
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
                // `created.staged` lives in `scratch`; discard it before `scratch` drops.
                created.discard_staged(rel);
                return Err(e);
            }
        }
    }
    Err(SiftError::Invariant {
        msg: "manifest publish retry loop exhausted".to_owned(),
    })
}

pub(crate) fn run_change_inner<F>(
    rel: *mut sift_abi::HostRel,
    lock_ids: &[u64],
    path_key: Option<&BoundBytes>,
    combine: bool,
    mut build: F,
) -> Result<u64, SiftError>
where
    F: FnMut(*mut c_void, &mut MfTree, &mut MfChange, &mut MfCreated) -> Result<(), SiftError>,
{
    let topology = lock_ids.len() == 2;
    let ordered: Vec<u64> = if lock_ids.len() == 2 {
        let (a, b) = (lock_ids[0].min(lock_ids[1]), lock_ids[0].max(lock_ids[1]));
        if a == b { vec![a] } else { vec![a, b] }
    } else {
        lock_ids.to_vec()
    };
    struct ChangeLocks {
        rel: *mut sift_abi::HostRel,
        ids: Vec<u64>,
        locked: usize,
        topology: bool,
    }
    impl Drop for ChangeLocks {
        fn drop(&mut self) {
            for i in (0..self.locked).rev() {
                unsafe { sift_mf_pg_part_lock_release(self.rel, self.ids[i], true) };
            }
            if self.topology {
                unsafe { sift_mf_pg_split_unlock(self.rel, true) };
            }
        }
    }
    if topology {
        unsafe { sift_mf_pg_split_lock_try(rel, true) }?;
    }
    let mut locks = ChangeLocks {
        rel,
        ids: ordered,
        locked: 0,
        topology,
    };
    for i in 0..locks.ids.len() {
        let id = locks.ids[i];
        unsafe { sift_mf_pg_part_lock_try(rel, id, true) }?;
        locks.locked += 1;
    }
    let mut created = MfCreated::new();
    let mut combined_committed = false;
    let mut version = 0u64;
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
            build(rel.cast(), &mut t, &mut ch, created)?;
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
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
        return Err(e);
    }
    Ok(version)
}

/* ---- Public commit entrypoints ---- */

pub fn manifest_commit_inner(
    rel: *mut sift_abi::HostRel,
    edit: &CSiftManifestEdit,
) -> Result<u64, SiftError> {
    sift_mf_pg_gate_try(0)?;
    let key_lo = unsafe { &*edit.key_lo.cast::<BoundBytes>() };
    run_change_inner(
        rel,
        &[edit.part_id],
        Some(key_lo),
        true,
        |rel, t, ch, created| {
            ch.committed = edit.committed;
            let lf = find_leaf(t, edit.key_lo);
            read_leaves(t, lf, 1, ch)?;
            apply_edit_inner(rel.cast(), t, ch, created, edit)?;
            if edit.scope_applied.is_null() || unsafe { ptr::read_volatile(edit.scope_applied) } {
                let rs = if edit.nrelease > 0 && !edit.release.is_null() {
                    unsafe { core::slice::from_raw_parts(edit.release, edit.nrelease as usize) }
                } else {
                    &[]
                };
                ch.release.extend_from_slice(rs);
            }
            Ok(())
        },
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_commit(
    rel: *mut sift_abi::HostRel,
    edit: *const CSiftManifestEdit,
) -> u64 {
    pg_call_res(rel, || manifest_commit_inner(rel, unsafe { &*edit }))
}

pub unsafe fn sift_manifest_commit_directory(
    rel: *mut sift_abi::HostRel,
    ed: &mut CSiftManifestEdit,
) -> u64 {
    pg_call_res(rel, || {
        let (_, e0) = find_key_ver_inner(rel, Some(&ZERO_BOUND), false)?;
        let mut locked = e0.part_id;
        let ent = lock_part_inner(rel, &mut locked, &ZERO_BOUND)?;
        struct UnlockPart(*mut c_void, u64);
        impl Drop for UnlockPart {
            fn drop(&mut self) {
                unsafe { sift_mf_pg_part_lock_release(self.0.cast(), self.1, true) };
            }
        }
        let _ul = UnlockPart(rel.cast(), locked);
        ed.part_id = ent.part_id;
        ed.key_lo = ent.key_lo.as_ptr();
        manifest_commit_inner(rel, ed)
    })
}

pub(crate) fn commit_many_inner(
    rel: *mut sift_abi::HostRel,
    edits: *const CSiftManifestEdit,
    n: c_int,
) -> Result<u64, SiftError> {
    sift_mf_pg_gate_try(0)?;
    if n <= 0 {
        return Ok(0);
    }
    let es = unsafe { core::slice::from_raw_parts(edits, n as usize) };
    let mut all_rel = Vec::new();
    for e in es {
        if e.nrelease > 0 && !e.release.is_null() {
            all_rel.extend_from_slice(unsafe {
                core::slice::from_raw_parts(e.release, e.nrelease as usize)
            });
        }
    }
    run_change_inner(rel, &[], None, false, |rel, t, ch, created| {
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        for e in es {
            let lf = find_leaf(t, e.key_lo);
            lo = lo.min(lf);
            hi = hi.max(lf);
        }
        read_leaves(t, lo, hi - lo + 1, ch)?;
        ch.committed = es[0].committed;
        for e in es {
            apply_edit_inner(rel.cast(), t, ch, created, e)?;
        }
        ch.release.extend_from_slice(&all_rel);
        Ok(())
    })
}

pub(crate) use commit_many_inner as manifest_commit_many_inner;
