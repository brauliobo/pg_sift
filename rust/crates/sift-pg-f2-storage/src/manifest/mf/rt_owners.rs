//! Format 2 Manifest PackOwners tree rewrite/walk, CommitCombiner batch publisher,
//! and ManifestBatch public entrypoints (split from `mf_rt_write.rs`).
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::edit::apply_combined_entry_delta;
use sift_f2_manifest::edit::combine_is_entry_only;
use sift_f2_manifest::owners_ops::{
    OwnerRewriteHost, OwnerSpillHost, rewrite_owner_tree_spilled, walk_owner_tree_ops,
};
use sift_f2_manifest::partlist_stream::collect_partlist_blocks_with;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{Host, SiftError};

use crate::c::CAbiHost;
use crate::f2::manifest::core_ext_vis::{sift_rs_extlist_read, sift_rs_extlist_write_guarded};
use crate::f2::manifest::fsm::rehome_coalesce::sift_rs_fsm_move_meta_below;
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_init,
};
use crate::manifest::CSiftExtent;
use crate::manifest::batch::sift_manifest_batch_retire;
use crate::manifest::batch::sift_rs_mf_batch_entry_current;
use crate::manifest::batch::sift_rs_mf_batch_flush_final;
use crate::manifest::batch::sift_rs_mf_batch_free;
use crate::manifest::batch::sift_rs_mf_batch_meta;
use crate::manifest::batch::sift_rs_mf_batch_new;
use crate::manifest::batch::sift_rs_mf_batch_put;
use crate::manifest::batch::sift_rs_mf_batch_set_owner;
use crate::manifest::batch::sift_rs_mf_batch_state;
use crate::manifest::batch::sift_rs_mf_batch_vector_at;
use crate::manifest::fsm::rt_release::sift_fsm_release_unpublished_blocks_quiet;
use crate::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::manifest::mf::io::CSiftManifestEdit;
use crate::manifest::mf::io::CSiftManifestEntryDelta;
use crate::manifest::mf::io::CSiftManifestExtent;
use crate::manifest::mf::io::MfChange;
use crate::manifest::mf::io::MfCreated;
use crate::manifest::mf::io::MfTree;
use crate::manifest::mf::io::OWNER_LEAVES;
use crate::manifest::mf::io::OWNER_RUN;
use crate::manifest::mf::io::SIFT_COMPAT_PACK_OWNERS;
use crate::manifest::mf::io::SIFT_MC_MAX_RELEASE;
use crate::manifest::mf::io::SIFT_OWNER_HEIGHT;
use crate::manifest::mf::io::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::manifest::mf::io::ZERO_BOUND;
use crate::manifest::mf::io::free_opt;
use crate::manifest::mf::io::is_tail_backed;
use crate::manifest::mf::io::older_active;
use crate::manifest::mf::io::owner_root_ref;
use crate::manifest::mf::io::rel_name_str;
use crate::manifest::mf::io::sift_mf_pg_combine_available;
use crate::manifest::mf::io::sift_mf_pg_combine_submit_try;
use crate::manifest::mf::io::sift_mf_pg_dv_stream_len_try;
use crate::manifest::mf::io::sift_mf_pg_gate_try;
use crate::manifest::mf::io::sift_mf_pg_limit;
use crate::manifest::mf::io::sift_mf_pg_owner_spill_op_try;
use crate::manifest::mf::io::sift_mf_pg_owner_visit_cb_try;
use crate::manifest::mf::io::sift_mf_pg_phase_visit;
use crate::manifest::mf::io::sift_mf_pg_rs_own_try;
use crate::manifest::mf::io::sift_mf_pg_rs_owned_drop;
use crate::manifest::mf::io::sift_mf_pg_usage;
use crate::manifest::mf::io::sift_owner_stats;
use crate::manifest::mf::io::write_image_inner;
use crate::manifest::mf::rt_parts::new_gen_inner;
use crate::manifest::mf::rt_parts::read_col_delta_inner;
use crate::manifest::mf::rt_read::StructReadGuard;
use crate::manifest::mf::rt_read::read_tree_paths_inner;
use crate::manifest::mf::rt_write::build_scopes_inner;
use crate::manifest::mf::rt_write::find_entry_idx;
use crate::manifest::mf::rt_write::find_leaf;
use crate::manifest::mf::rt_write::read_leaves;
use crate::manifest::mf::rt_write::retire_one;
use crate::manifest::mf::rt_write::retry_publish_loop;
use crate::manifest::mf::rt_write::run_change_inner;
use crate::manifest::ops::sift_mf_refresh_hot_active;
use crate::manifest::ops::sift_rs_mf_dedup_leaves;
use crate::manifest::ops::sift_rs_mf_leaf_search;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::pg_check_interrupts;
use crate::manifest::pg_io::rel_nblocks;
use crate::manifest::pg_io::sift_f2_pg_buf_page;
use crate::manifest::pg_io::sift_f2_pg_col_meta_read_try;
use crate::manifest::pg_io::sift_f2_pg_log;
use crate::manifest::pg_io::sift_f2_pg_rel_is_index;
use crate::manifest::pg_io::sift_f2_pg_rel_locator;
use crate::manifest::pg_io::sift_f2_pg_struct_epoch_attach;

/* ---- PackOwners host adapters ---- */

struct RsOwnerRewriteHost<'a> {
    rel: *mut HostRel,
    ch: core::cell::RefCell<&'a mut MfChange>,
    created: core::cell::RefCell<&'a mut MfCreated>,
}

fn read_checked_owner_page(
    rel: *mut HostRel,
    blk: u32,
    pt: SiftPageType,
    generation: u64,
    magic: u32,
) -> Result<[u8; BLCKSZ], SiftError> {
    let mut buf = [0u8; BLCKSZ];
    CAbiHost.read_page(sift_host::RelHandle::from_raw(rel), blk, &mut buf)?;
    let reader = sift_f2_wire::page::PageReader::open(&buf)?;
    reader.expect(pt, generation, 0)?;
    reader.verify_sum()?;
    let payload = reader.payload();
    let got = if payload.len() >= 4 {
        u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
    } else {
        0
    };
    if got != magic {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: the magic or the checksum of the manifest page is wrong."),
            detail: String::new(),
        });
    }
    Ok(buf)
}

impl OwnerRewriteHost for RsOwnerRewriteHost<'_> {
    fn read_owner_page(&self, blk: u32, generation: u64) -> Result<[u8; BLCKSZ], SiftError> {
        read_checked_owner_page(
            self.rel,
            blk,
            SiftPageType::PackOwners,
            generation,
            sift_f2_manifest::owners::OWNER_MAGIC,
        )
    }
    fn read_packed_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
        read_checked_owner_page(self.rel, blk, SiftPageType::PackedPart, 0, 0x5346_504B)
    }
    fn alloc_and_write_owner_node(&self, img: &[u8; BLCKSZ], _gen: u64) -> Result<u32, SiftError> {
        let blk = self.created.borrow_mut().stage_block(self.rel, true)?;
        let (mut p0, mut w0) = (0u64, 0u64);
        sift_mf_pg_usage(&mut p0, &mut w0);
        write_image_inner(self.rel, blk, img)?;
        let (mut p1, mut w1) = (0u64, 0u64);
        unsafe {
            sift_mf_pg_usage(&mut p1, &mut w1);
            sift_owner_stats.node_wal += w1.saturating_sub(w0);
        }
        Ok(blk)
    }
    fn new_gen(&self) -> Result<u64, SiftError> {
        new_gen_inner(self.rel, 1)
    }
    fn retire_block(&self, blk: u32, structural: bool) -> Result<(), SiftError> {
        retire_one(
            self.rel,
            &mut self.ch.borrow_mut(),
            &mut self.created.borrow_mut(),
            CSiftExtent {
                start: blk,
                nblocks: 1,
            },
            structural,
        )
    }
}

struct RsOwnerSpill;
impl OwnerSpillHost for RsOwnerSpill {
    type Run = *mut c_void;
    fn create_run(&mut self) -> Result<Self::Run, SiftError> {
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_mf_pg_owner_spill_op_try(0, output, ptr::null_mut(), 0, eb)
        })
    }
    fn write_run(&mut self, run: &mut Self::Run, data: &[u8]) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_mf_pg_owner_spill_op_try(
                1,
                run,
                data.as_ptr().cast_mut(),
                data.len()
            ))
        }
    }
    fn rewind_run(&mut self, run: &mut Self::Run) -> Result<(), SiftError> {
        unsafe { host_result!(sift_mf_pg_owner_spill_op_try(2, run, ptr::null_mut(), 0)) }
    }
    fn read_run(&mut self, run: &mut Self::Run, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_mf_pg_owner_spill_op_try(
                3,
                run,
                dst.as_mut_ptr(),
                dst.len()
            ))
        }
    }
    fn close_run(&mut self, mut run: Self::Run) {
        let mut eb = SiftErrBuf::zeroed();
        unsafe {
            let _ = sift_mf_pg_owner_spill_op_try(4, &mut run, ptr::null_mut(), 0, &mut eb);
        }
    }
}

pub(crate) fn require_owners_inner(rel: *mut HostRel) -> Result<(), SiftError> {
    let meta =
        sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
            sift_f2_pg_col_meta_read_try(rel, output, eb)
        })?;
    if (meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
        let is_idx = unsafe { sift_f2_pg_rel_is_index(rel) };
        return Err(SiftError::Unsupported {
            msg: format!(
                "sift relation \"{}\" has no packed ownership directory",
                rel_name_str(rel)
            ),
            detail: String::new(),
            hint: if is_idx {
                "Rebuild the index with REINDEX before replacing packed parts.".to_owned()
            } else {
                "Rewrite the table with VACUUM FULL before replacing packed parts.".to_owned()
            },
        });
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_require_owners(rel: *mut HostRel) {
    pg_call_res(rel, || require_owners_inner(rel));
}

pub(crate) fn prepare_owners_inner(
    rel: *mut HostRel,
    t: &MfTree,
    ch: &mut MfChange,
    created: &mut MfCreated,
) -> Result<bool, SiftError> {
    let _guard = if sift_f2_pg_struct_epoch_attach() {
        Some(StructReadGuard::begin(rel)?)
    } else {
        None
    };
    sift_mf_pg_phase_visit(21);
    let run_size = sift_mf_pg_limit(1, OWNER_RUN) as usize;
    {
        let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
        let meta = unsafe {
            &*buf
                .page
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>()
        };
        if meta.manifest_version != t.meta.manifest_version
            || meta.partdir_root_blk != t.meta.partdir_root_blk
        {
            return Ok(false);
        }
        if (meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
            drop(buf);
            require_owners_inner(rel)?;
            return Ok(false);
        }
        ch.old_owners = unsafe { *owner_root_ref(buf.page) };
    }
    sift_mf_pg_phase_visit(22);
    let old_root = ch.old_owners;
    let mut edits = ch.owners.take().unwrap_or_default();
    let host = RsOwnerRewriteHost {
        rel,
        ch: core::cell::RefCell::new(ch),
        created: core::cell::RefCell::new(created),
    };
    let mut spill = RsOwnerSpill;
    let (new_root, st) =
        rewrite_owner_tree_spilled(&host, &mut spill, old_root, &mut edits, run_size)?;
    let ch = host.ch.into_inner();
    ch.owners = Some(edits);
    ch.new_owners = new_root;
    unsafe {
        sift_owner_stats.probes += st.probes;
        sift_owner_stats.checks += st.checks;
        sift_owner_stats.reads += st.reads;
        sift_owner_stats.writes += st.writes;
        sift_owner_stats.spill_read += st.spill_read;
        sift_owner_stats.spill_written += st.spill_written;
        if st.peak > sift_owner_stats.peak {
            sift_owner_stats.peak = st.peak;
        }
        for _ in 0..st.visit_apply_page {
            sift_mf_pg_phase_visit(23);
        }
        for _ in 0..st.visit_rewrite_node {
            sift_mf_pg_phase_visit(24);
        }
    }
    if let Some(r) = ch.retire.as_deref_mut() {
        r.packed += st.packed_retired;
    }
    Ok(true)
}

fn walk_owners_root(
    rel: *mut HostRel,
    seek: u64,
    cut: u32,
    visit_all: bool,
    visit_cb: *const c_void,
    arg: *mut c_void,
) -> Result<(bool, u32, i32), SiftError> {
    sift_mf_pg_phase_visit(13);
    let mbuf = unsafe { crate::manifest::mf::rt_read::sift_struct_read_meta(rel) };
    let page = unsafe { sift_f2_pg_buf_page(mbuf) };
    let m = unsafe {
        &*page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>()
    };
    let oroot = unsafe { *owner_root_ref(page) };
    if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 || oroot.blk == INVALID_BLOCK_NUMBER {
        return Ok((false, 0, 0));
    }
    let mut visited_blks = Vec::new();
    let target = walk_owner_tree_ops(
        oroot,
        seek,
        cut,
        visit_all,
        |blk, g| {
            read_checked_owner_page(
                rel,
                blk,
                SiftPageType::PackOwners,
                g,
                sift_f2_manifest::owners::OWNER_MAGIC,
            )
        },
        pg_check_interrupts,
        |blk| visited_blks.push(blk),
    )?;
    if !visit_cb.is_null() {
        for blk in visited_blks {
            unsafe { sift_mf_pg_owner_visit_cb_try(visit_cb, arg, blk) }?;
        }
    }
    for _ in 0..target.nodes_visited {
        sift_mf_pg_phase_visit(14);
    }
    Ok((target.found, target.leaf_prefix, target.moved_nodes))
}

pub(crate) fn walk_owners_inner(
    rel: *mut HostRel,
    visit_cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let _ = walk_owners_root(rel, 0, 0, true, visit_cb, arg)?;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_walk_owners(
    rel: *mut HostRel,
    visit_cb: *const c_void,
    arg: *mut c_void,
) {
    pg_call_res(rel, || walk_owners_inner(rel, visit_cb, arg));
}

pub(crate) fn rehome_owners_inner(
    rel: *mut HostRel,
    cut: u32,
    cursor: *mut u64,
    moved: *mut c_int,
) -> Result<bool, SiftError> {
    let seek = unsafe { *cursor };
    let (found, leaf_prefix, moved_nodes) = {
        let _guard = StructReadGuard::lock(rel)?;
        walk_owners_root(rel, seek, cut, false, ptr::null(), ptr::null_mut())?
    };
    unsafe { *moved = moved_nodes };
    if found {
        if moved_nodes > 0 {
            let pages = SIFT_OWNER_HEIGHT + 1 - (moved_nodes as u32);
            let mut _moved_meta = false;
            unsafe { sift_rs_fsm_move_meta_below(rel, cut, pages, &mut _moved_meta) }?;
            let _ = run_change_inner(rel, &[], Some(&ZERO_BOUND), false, |_rel, t, ch, _cr| {
                read_leaves(t, 0, 1, ch)?;
                let o = ch.ensure_owners();
                o.push(leaf_prefix, 0, false, 0);
                o.rehome = true;
                Ok(())
            })?;
        }
        unsafe { *cursor = u64::from(leaf_prefix) + u64::from(OWNER_LEAVES) };
    }
    Ok(!found)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_rehome_owners(
    rel: *mut HostRel,
    cut: u32,
    cursor: *mut u64,
    moved: *mut c_int,
) -> bool {
    pg_call_res(rel, || rehome_owners_inner(rel, cut, cursor, moved))
}

/* ---- Commit Combiner (`combine.c`) ---- */

struct CombineCtx<'a> {
    tries: usize,
    rel: *mut HostRel,
    committed: *mut bool,
    caller_created: &'a mut MfCreated,
    combined_committed: &'a mut bool,
}

unsafe extern "C" fn publish_batch_cb(
    ctx: *mut c_void,
    deltas: *const *const CSiftManifestEntryDelta,
    n: u32,
) -> u64 {
    let c = unsafe { &mut *ctx.cast::<CombineCtx<'_>>() };
    let rel = c.rel;
    let delta_ptrs = unsafe { core::slice::from_raw_parts(deltas, n as usize) };
    let mut keys = Vec::with_capacity(n as usize);
    for &dp in delta_ptrs {
        let d = unsafe { &*dp };
        let mut k = [0u8; 40];
        k.copy_from_slice(&d.entry[8..48]);
        keys.push(k);
    }
    let mut created = MfCreated::new();
    let mut batch_committed = false;
    let mut version = 0u64;
    let res = retry_publish_loop(
        rel,
        c"sift manifest batch",
        c.tries,
        &mut created,
        &mut version,
        |_, created, publish, version| {
            let mut t = read_tree_paths_inner(rel, &keys)?;
            let mut leaves: Vec<i32> = Vec::with_capacity(n as usize);
            for &dp in delta_ptrs {
                let d = unsafe { &*dp };
                let ent: SiftPartitionEntry =
                    unsafe { ptr::read_unaligned(d.entry.as_ptr().cast()) };
                leaves.push(find_leaf(&t, ent.key_lo.as_ptr()) as i32);
            }
            let nleaves = unsafe { sift_rs_mf_dedup_leaves(leaves.as_mut_ptr(), n) } as usize;
            leaves.truncate(nleaves);
            let mut ch = MfChange {
                committed: &raw mut batch_committed,
                span: nleaves,
                ..MfChange::default()
            };
            let mut offsets = Vec::with_capacity(nleaves + 1);
            for &lf in &leaves {
                offsets.push(ch.ents.len() as i32);
                let Some(Some(ents)) = t.state.leaf_entries.get(lf as usize) else {
                    return Err(SiftError::Invariant {
                        msg: format!("missing leaf {lf}"),
                    });
                };
                ch.ents.extend_from_slice(ents);
            }
            offsets.push(ch.ents.len() as i32);
            ch.leaves = Some(leaves);
            ch.offsets = Some(offsets);
            for &dp in delta_ptrs {
                let d = unsafe { &*dp };
                let after: SiftPartitionEntry =
                    unsafe { ptr::read_unaligned(d.entry.as_ptr().cast()) };
                let idx = find_entry_idx(&ch, after.part_id, &after.key_lo)?;
                let before = ch.ents[idx];
                ch.ents[idx] = after;
                let (dr, dd, db, dl0, tb) = apply_combined_entry_delta(&before, &after);
                ch.d_rows += dr;
                ch.d_dead += dd;
                ch.d_bytes += db;
                ch.d_l0 += dl0;
                if tb {
                    ch.note_tail_bump(after.part_id);
                }
                ch.new_min_xid = older_active(ch.new_min_xid, d.min_xid);
                ch.note_key_sig(d.key_sig);
                ch.note_list(d.key_least_gen);
                if (d.nrelease as usize) <= SIFT_MC_MAX_RELEASE {
                    for j in 0..d.nrelease as usize {
                        ch.release.push(CSiftExtent {
                            start: d.release[j].start,
                            nblocks: d.release[j].nblocks,
                        });
                    }
                } else {
                    let mut ext = ptr::null_mut();
                    unsafe {
                        sift_rs_extlist_read(
                            rel,
                            d.release_blk,
                            0,
                            d.part_id as u32,
                            d.nrelease as c_int,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut ext,
                        )
                    }?;
                    let sl = unsafe { core::slice::from_raw_parts(ext, d.nrelease as usize) };
                    ch.release.extend_from_slice(sl);
                    unsafe { free_opt(ext) };
                }
            }
            crate::manifest::mf::rt_write::mf_publish_inner(
                rel, &mut t, &mut ch, created, version, publish,
            )
        },
    );
    if let Err(e) = res {
        if batch_committed {
            if !c.committed.is_null() {
                unsafe { ptr::write_volatile(c.committed, true) };
            }
            c.caller_created.blks.clear();
            *c.combined_committed = true;
            if n > 1 {
                unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
                return version;
            }
        }
        created.free_created(rel, true);
        if !batch_committed {
            unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
        }
        pg_call_res(rel, || Err(e))
    } else {
        if !c.committed.is_null() {
            unsafe { ptr::write_volatile(c.committed, true) };
        }
        c.caller_created.blks.clear();
        *c.combined_committed = true;
        version
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_combined_inner(
    rel: *mut HostRel,
    ch: &MfChange,
    created: &mut MfCreated,
    combined_committed: &mut bool,
    part_id: u64,
    key_lo: &[u8; 40],
    version: &mut u64,
    tries: usize,
) -> Result<bool, SiftError> {
    let entry_only = combine_is_entry_only(
        ch.owners.is_some(),
        ch.set_scopes,
        ch.set_tier,
        ch.set_cd_dir,
        ch.set_part_tail,
        ch.set_ptal_v2,
        ch.d_partitions,
        ch.struct_release.len() as i32,
    );
    if !entry_only || !sift_mf_pg_combine_available() {
        return Ok(false);
    }
    let idx = find_entry_idx(ch, part_id, key_lo)?;
    let mut d = CSiftManifestEntryDelta {
        part_id,
        min_xid: ch.new_min_xid,
        key_least_gen: if ch.key_lists > 0 {
            ch.key_least_gen
        } else {
            0
        },
        nrelease: (ch.old.len() + ch.release.len()) as u32,
        key_sig: ch.key_sig,
        entry: [0u8; 192],
        release: [CSiftManifestExtent::default(); SIFT_MC_MAX_RELEASE],
        release_blk: INVALID_BLOCK_NUMBER,
        pad: 0,
    };
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const ch.ents[idx]).cast::<u8>(),
            d.entry.as_mut_ptr(),
            size_of::<SiftPartitionEntry>(),
        );
    }
    if (d.nrelease as usize) <= SIFT_MC_MAX_RELEASE {
        for (i, &b) in ch.old.iter().enumerate() {
            d.release[i] = CSiftManifestExtent {
                start: b,
                nblocks: 1,
            };
        }
        for (i, e) in ch.release.iter().enumerate() {
            d.release[ch.old.len() + i] = CSiftManifestExtent {
                start: e.start,
                nblocks: e.nblocks,
            };
        }
    }
    let mut guard = Box::new(unsafe { core::mem::zeroed::<CSiftUncommittedGuard>() });
    unsafe { sift_uncommitted_guard_init(&mut *guard, rel) };
    struct GuardAbort(*mut CSiftUncommittedGuard);
    impl Drop for GuardAbort {
        fn drop(&mut self) {
            unsafe { sift_uncommitted_guard_abort_quiet(self.0) };
        }
    }
    let _ga = GuardAbort(&raw mut *guard);
    if (d.nrelease as usize) > SIFT_MC_MAX_RELEASE {
        let mut ext = Vec::with_capacity(d.nrelease as usize);
        for &b in &ch.old {
            ext.push(CSiftExtent {
                start: b,
                nblocks: 1,
            });
        }
        ext.extend_from_slice(&ch.release);
        let mut rel_blk = INVALID_BLOCK_NUMBER;
        unsafe {
            sift_rs_extlist_write_guarded(
                rel,
                0,
                part_id as u32,
                ext.as_ptr(),
                ext.len() as c_int,
                (&raw mut *guard).cast(),
                &mut rel_blk,
            )
        }?;
        d.release_blk = rel_blk;
    }
    let mut cctx = CombineCtx {
        tries,
        rel,
        committed: ch.committed,
        caller_created: created,
        combined_committed,
    };
    unsafe {
        host_result!(sift_mf_pg_combine_submit_try(
            rel,
            &d,
            publish_batch_cb,
            (&raw mut cctx).cast(),
            version
        ))
    }?;
    *cctx.combined_committed = true;
    drop(_ga);
    if !ch.committed.is_null() {
        unsafe { ptr::write_volatile(ch.committed, true) };
    }
    created.blks.clear();
    Ok(true)
}

/* ---- ManifestBatch public entrypoints ---- */

pub(crate) fn batch_begin_inner(
    rel: *mut HostRel,
    before: *const SiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> Result<*mut c_void, SiftError> {
    let b = unsafe { &*before };
    let anchor = if !is_tail_backed(b) {
        read_col_delta_inner(rel, b)?
    } else {
        SiftColDeltaAnchor::none()
    };
    sift_mf_pg_phase_visit(8);
    let gen_v = new_gen_inner(rel, 1)?;
    let rs = unsafe { sift_rs_mf_batch_new(rel, before, version, key_sig, gen_v, &anchor) };
    let mut owned = ptr::null_mut();
    unsafe { sift_mf_pg_rs_own_try(rs, sift_rs_mf_batch_free, &mut owned) }?;
    unsafe { sift_rs_mf_batch_set_owner(rs, owned) };
    Ok(rs)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_begin(
    rel: *mut HostRel,
    before: *const SiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> *mut c_void {
    pg_call_res(rel, || batch_begin_inner(rel, before, version, key_sig))
}

fn batch_rel(b: *mut c_void) -> *mut c_void {
    let mut rel = ptr::null_mut();
    unsafe {
        let _ = sift_rs_mf_batch_state(
            b,
            &mut rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    rel.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_put(b: *mut c_void, part: *const SiftPartDesc) {
    pg_call_res(batch_rel(b).cast(), || unsafe {
        sift_rs_mf_batch_put(b, part)
    });
}

pub(crate) fn batch_publish_inner(b: *mut c_void, committed: *mut bool) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rel = batch_rel(b);
        let mut before = SiftPartitionEntry::default();
        let mut nvectors = 0usize;

        sift_rs_mf_batch_meta(
            b,
            &mut before,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut nvectors,
        );

        let mut flushed = false;
        sift_rs_mf_batch_flush_final(b, committed, &mut flushed)?;
        if !flushed && (before.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            return Ok(false);
        }
        sift_mf_pg_phase_visit(10);
        let nb = rel_nblocks(rel.cast())?;
        let mut reader = |blk: sift_host::BlockNo,
                          pt: SiftPageType,
                          magic: u32,
                          g: u64,
                          pid: u32,
                          buf: &mut [u8; BLCKSZ]| {
            crate::manifest::mf::io::read_image_inner(
                rel.cast(),
                blk.as_u32(),
                pt as u16,
                magic,
                g,
                pid,
                buf,
            )
        };
        let (blks, descs) = collect_partlist_blocks_with(&before, nb as usize, &mut reader)?;

        sift_owner_stats.list_pages += blks.len() as u64;
        sift_owner_stats.descriptors += descs;

        for blk in &blks {
            let e = CSiftExtent {
                start: blk.as_u32(),
                nblocks: 1,
            };
            sift_manifest_batch_retire(b, &e, 1);
        }
        sift_mf_pg_gate_try(0)?;
        let _ = run_change_inner(
            rel.cast(),
            &[before.part_id],
            Some(&before.key_lo),
            false,
            |rel, t, ch, cr| {
                let mut b_before = SiftPartitionEntry::default();
                let mut b_after = SiftPartitionEntry::default();
                let mut key_sig = 0u32;
                let mut least = 0u64;
                let mut oldest = 0u64;
                let mut has_scope = false;
                let mut scope_ref = SiftManifestScopeRef::default();
                let mut nvecs = 0usize;
                let mut comm_ptr = ptr::null_mut();
                {
                    let _ = sift_rs_mf_batch_state(
                        b,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut comm_ptr,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    sift_rs_mf_batch_meta(
                        b,
                        &mut b_before,
                        &mut b_after,
                        &mut key_sig,
                        &mut least,
                        &mut oldest,
                        &mut has_scope,
                        &mut scope_ref,
                        &mut nvecs,
                    );
                }
                let lf = find_leaf(t, b_before.key_lo.as_ptr());
                read_leaves(t, lf, 1, ch)?;
                let idx = sift_rs_mf_leaf_search(
                    ch.ents.as_ptr(),
                    ch.ents.len() as i32,
                    b_before.key_lo.as_ptr(),
                ) as usize;
                sift_mf_pg_phase_visit(9);
                if idx >= ch.ents.len()
                    || !sift_rs_mf_batch_entry_current(b, &ch.ents[idx], t.meta.manifest_version)
                {
                    ch.conflict = true;
                    return Ok(());
                }
                for k in 0..nvecs {
                    let (mut vblk, mut vlen) = (0u32, 0u32);
                    if sift_rs_mf_batch_vector_at(b, k, &mut vblk, &mut vlen) {
                        let mut cur_len = 0u32;
                        sift_mf_pg_dv_stream_len_try(rel.cast(), vblk, &mut cur_len)?;
                        if cur_len != vlen {
                            ch.conflict = true;
                            return Ok(());
                        }
                    }
                }
                sift_mf_refresh_hot_active(&mut b_after);
                ch.ents[idx] = b_after;
                ch.committed = comm_ptr;
                ch.batch = b;
                ch.new_min_xid = oldest;
                if has_scope {
                    let se = CSiftManifestEdit {
                        update_scopes: &scope_ref,
                        nupdate_scopes: 1,
                        ..CSiftManifestEdit::default()
                    };
                    build_scopes_inner(rel.cast(), t, ch, &se, cr)?;
                }
                ch.note_key_sig(key_sig);
                ch.note_list(least);
                ch.account(&b_before, &b_after);
                Ok(())
            },
        )?;
        let mut ncreated = 0usize;
        {
            let _ = sift_rs_mf_batch_state(
                b,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut ncreated,
            );
        }
        let comm = ptr::read_volatile(committed);
        if let Ok(cs) = std::ffi::CString::new(format!(
            "sift vacuum publication: retired={} written={} vectors={} committed={}",
            blks.len(),
            ncreated,
            nvectors,
            i32::from(comm)
        )) {
            sift_f2_pg_log(0, cs.as_ptr());
        }
        Ok(comm)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_publish(b: *mut c_void, committed: *mut bool) -> bool {
    let rel = batch_rel(b);
    pg_call_res(rel.cast(), || batch_publish_inner(b, committed))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_end(b: *mut c_void) {
    sift_mf_pg_phase_visit(11);
    let mut rel = ptr::null_mut();
    let mut owned = ptr::null_mut();
    let mut pending = INVALID_BLOCK_NUMBER;
    let mut committed = ptr::null_mut();
    let mut n = 0usize;
    let created = unsafe {
        sift_rs_mf_batch_state(
            b,
            &mut rel,
            &mut pending,
            &mut committed,
            &mut owned,
            &mut n,
        )
    };
    if committed.is_null() || !unsafe { ptr::read_volatile(committed) } {
        if pending != INVALID_BLOCK_NUMBER {
            let mut one = 1i32;
            unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, &pending, &mut one) };
        }
        for &blk in unsafe { sift_pg_base::guard::opt_slice(created, n) } {
            let mut one = 1i32;
            unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, &blk, &mut one) };
        }
    }
    if !owned.is_null() {
        unsafe { sift_mf_pg_rs_owned_drop(owned) };
    } else {
        unsafe { sift_rs_mf_batch_free(b) };
    }
}
