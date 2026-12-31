use crate::c::CAbiHost;
use crate::f2::manifest::core_ext_vis::sift_rs_extlist_write_guarded;
use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::fsm::rehome_coalesce::move_meta_below;
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_init,
};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::page::Page;
use crate::manifest::CSiftExtent;
use crate::manifest::mf::io::{
    CSiftManifestEntryDelta, CSiftManifestExtent, MfChange, MfCreated, MfTree, OWNER_LEAVES, OWNER_RUN,
    SIFT_COMPAT_PACK_OWNERS, SIFT_MC_MAX_RELEASE, SIFT_OWNER_HEIGHT, ZERO_BOUND, rel_name_str,
    sift_mf_pg_combine_available, sift_mf_pg_combine_submit_try, sift_mf_pg_limit, sift_mf_pg_owner_spill_op_try,
    sift_mf_pg_owner_visit_cb_try, sift_mf_pg_phase_visit, sift_mf_pg_usage, sift_owner_stats, write_image_inner,
};
use crate::manifest::mf::rt_parts::new_gen_inner;
use crate::manifest::mf::rt_read::{StructReadGuard, read_tree_paths_inner};
use crate::manifest::mf::rt_write::{
    find_entry_idx, find_leaf, read_leaves, retire_one, retry_publish_loop, run_change_inner,
};
use crate::manifest::pg_io::{
    pg_call_res, pg_check_interrupts, sift_f2_pg_buf_page, sift_f2_pg_col_meta_read_try, sift_f2_pg_rel_is_index,
    sift_f2_pg_struct_epoch_attach,
};
use crate::manifest::rt::io_meta::f2_pages;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::edit::{apply_combined_entry_delta, combine_is_entry_only};
use sift_f2_manifest::owners_ops::{OwnerRewriteHost, OwnerSpillHost, rewrite_owner_tree_spilled, walk_owner_tree_ops};
use sift_f2_manifest::partdir::dedup_sorted_leaves;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartitionEntry};
use sift_f2_part::read_extlist;
use sift_f2_wire::page::{BLCKSZ, SiftPageType};
use sift_host::Host as _;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
/* ---- PackOwners host adapters ---- */
struct RsOwnerRewriteHost<'a, 'c> {
    rel: &'a HostRel,
    ch: core::cell::RefCell<&'a mut MfChange<'c>>,
    created: core::cell::RefCell<&'a mut MfCreated>,
}
fn read_checked_owner_page(
    rel: &HostRel,
    blk: u32,
    pt: SiftPageType,
    generation: u64,
    magic: u32,
) -> Result<[u8; BLCKSZ], SiftError> {
    let mut buf = [0u8; BLCKSZ];
    CAbiHost.read_page(sift_host::RelHandle::from_raw(rel.as_ptr()), blk, &mut buf)?;
    let reader = sift_f2_wire::page::PageReader::open(&buf)?;
    reader.check_header(pt, generation, 0)?;
    reader.verify_sum()?;
    let payload = reader.payload();
    let got = if payload.len() >= 4 { u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) } else { 0 };
    if got != magic {
        return Err(SiftError::corrupt_index(format!(
            "Block {blk}: the magic or the checksum of the manifest page is wrong."
        )));
    }
    Ok(buf)
}
impl OwnerRewriteHost for RsOwnerRewriteHost<'_, '_> {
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
        let (_, w0) = sift_mf_pg_usage();
        write_image_inner(self.rel, blk, img)?;
        let (_, w1) = sift_mf_pg_usage();
        unsafe {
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
            CSiftExtent { start: blk, nblocks: 1 },
            structural,
        )
    }
}
struct RsOwnerSpill;
impl OwnerSpillHost for RsOwnerSpill {
    type Run = *mut c_void;
    fn create_run(&mut self) -> Result<Self::Run, SiftError> {
        let mut run = ptr::null_mut();
        unsafe { sift_mf_pg_owner_spill_op_try(0, &mut run, ptr::null_mut(), 0)? };
        Ok(run)
    }
    fn write_run(&mut self, run: &mut Self::Run, data: &[u8]) -> Result<(), SiftError> {
        unsafe { sift_mf_pg_owner_spill_op_try(1, run, data.as_ptr().cast_mut(), data.len()) }
    }
    fn rewind_run(&mut self, run: &mut Self::Run) -> Result<(), SiftError> {
        unsafe { sift_mf_pg_owner_spill_op_try(2, run, ptr::null_mut(), 0) }
    }
    fn read_run(&mut self, run: &mut Self::Run, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe { sift_mf_pg_owner_spill_op_try(3, run, dst.as_mut_ptr(), dst.len()) }
    }
    fn close_run(&mut self, mut run: Self::Run) {
        unsafe {
            let _ = sift_mf_pg_owner_spill_op_try(4, &mut run, ptr::null_mut(), 0);
        }
    }
}
pub(crate) fn require_owners_inner(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let meta = sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| {
            sift_f2_pg_col_meta_read_try(rel.as_ptr(), output, eb)
        })?;
        if (meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
            let is_idx = sift_f2_pg_rel_is_index(rel);
            return Err(SiftError::unsupported(
                format!("sift relation \"{}\" has no packed ownership directory", rel_name_str(rel)),
                if is_idx {
                    "Rebuild the index with REINDEX before replacing packed parts.".to_owned()
                } else {
                    "Rewrite the table with VACUUM FULL before replacing packed parts.".to_owned()
                },
            ));
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_manifest_require_owners(rel: *mut HostRel) {
    pg_call_res(rel, || require_owners_inner(unsafe { &*rel }));
}
pub(crate) fn prepare_owners_inner(
    rel: &HostRel,
    t: &MfTree,
    ch: &mut MfChange<'_>,
    created: &mut MfCreated,
) -> Result<bool, SiftError> {
    unsafe {
        let _guard = if sift_f2_pg_struct_epoch_attach()? { Some(StructReadGuard::begin(rel)?) } else { None };
        sift_mf_pg_phase_visit(21);
        let run_size = sift_mf_pg_limit(1, OWNER_RUN) as usize;
        {
            let buf = PgBuf::lock_meta(rel, Lock::Share)?;
            let meta = buf.page().index_meta();
            if meta.manifest_version != t.meta.manifest_version || meta.partdir_root_blk != t.meta.partdir_root_blk {
                return Ok(false);
            }
            if (meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
                drop(buf);
                require_owners_inner(rel)?;
                return Ok(false);
            }
            ch.old_owners = *buf.page().owner_root();
        }
        sift_mf_pg_phase_visit(22);
        let old_root = ch.old_owners;
        let mut edits = ch.owners.take().unwrap_or_default();
        let host =
            RsOwnerRewriteHost { rel, ch: core::cell::RefCell::new(ch), created: core::cell::RefCell::new(created) };
        let mut spill = RsOwnerSpill;
        let (new_root, st) = rewrite_owner_tree_spilled(&host, &mut spill, old_root, &mut edits, run_size)?;
        let ch = host.ch.into_inner();
        ch.owners = Some(edits);
        ch.new_owners = new_root;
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
        if let Some(r) = ch.retire.as_deref_mut() {
            r.packed += st.packed_retired;
        }
        Ok(true)
    }
}
fn walk_owners_root(
    rel: &HostRel,
    seek: u64,
    cut: u32,
    visit_all: bool,
    visit_cb: Option<crate::manifest::core_f2::OwnerVisit>,
    arg: *mut c_void,
) -> Result<(bool, u32, i32), SiftError> {
    sift_mf_pg_phase_visit(13);
    let mbuf = unsafe { crate::manifest::mf::rt_read::sift_struct_read_meta(rel.as_ptr()) };
    // SAFETY: the reader holds the pin and the lock of the metapage.
    let page = unsafe { &*sift_f2_pg_buf_page(mbuf).cast::<Page>() };
    let (m, oroot) = (page.index_meta(), *page.owner_root());
    if (m.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 || oroot.blk == INVALID_BLOCK_NUMBER {
        return Ok((false, 0, 0));
    }
    let mut visited_blks = Vec::new();
    let target = walk_owner_tree_ops(
        oroot,
        seek,
        cut,
        visit_all,
        |blk, g| read_checked_owner_page(rel, blk, SiftPageType::PackOwners, g, sift_f2_manifest::owners::OWNER_MAGIC),
        pg_check_interrupts,
        |blk| visited_blks.push(blk),
    )?;
    if let Some(visit_cb) = visit_cb {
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
    rel: &HostRel,
    visit_cb: Option<crate::manifest::core_f2::OwnerVisit>,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let _ = walk_owners_root(rel, 0, 0, true, visit_cb, arg)?;
    Ok(())
}
pub(crate) fn rehome_owners_inner(
    rel: &HostRel,
    cut: u32,
    cursor: *mut u64,
    moved: *mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let seek = *cursor;
        let (found, leaf_prefix, moved_nodes) = {
            let _guard = StructReadGuard::lock(rel)?;
            walk_owners_root(rel, seek, cut, false, None, ptr::null_mut())?
        };
        *moved = moved_nodes;
        if found {
            if moved_nodes > 0 {
                let pages = SIFT_OWNER_HEIGHT + 1 - (moved_nodes as u32);
                let _ = move_meta_below(rel, cut, pages)?;
                let _ = run_change_inner(rel, &[], Some(&ZERO_BOUND), false, |_rel, t, ch, _cr| {
                    read_leaves(t, 0, 1, ch)?;
                    let o = ch.ensure_owners();
                    o.push(leaf_prefix, 0, false, 0);
                    o.rehome = true;
                    Ok(())
                })?;
            }
            *cursor = u64::from(leaf_prefix) + u64::from(OWNER_LEAVES);
        }
        Ok(!found)
    }
}
pub unsafe fn sift_manifest_rehome_owners(rel: &HostRel, cut: u32, cursor: *mut u64, moved: *mut c_int) -> bool {
    pg_call_res(rel.as_ptr(), || rehome_owners_inner(rel, cut, cursor, moved))
}
/* ---- Commit Combiner (`combine.c`) ---- */
struct CombineCtx<'a> {
    tries: usize,
    rel: &'a HostRel,
    committed: Option<&'a Cell<bool>>,
    caller_created: &'a mut MfCreated,
    combined_committed: &'a mut bool,
}
unsafe extern "C" fn publish_batch_cb(ctx: *mut c_void, deltas: *const *const CSiftManifestEntryDelta, n: u32) -> u64 {
    sift_pg_base::ffi_catch_keep!(0, {
        unsafe {
            let c = &mut *ctx.cast::<CombineCtx<'_>>();
            let rel = c.rel;
            let delta_ptrs = opt_slice(deltas, n as usize);
            let mut keys = Vec::with_capacity(n as usize);
            for &dp in delta_ptrs {
                let d = &*dp;
                let mut k = [0u8; 40];
                k.copy_from_slice(&d.entry[8..48]);
                keys.push(k);
            }
            let mut created = MfCreated::new();
            let batch_committed = Cell::new(false);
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
                        let d = &*dp;
                        let ent: SiftPartitionEntry = ptr::read_unaligned(d.entry.as_ptr().cast());
                        leaves.push(find_leaf(&t, &ent.key_lo) as i32);
                    }
                    let nleaves = dedup_sorted_leaves(&mut leaves);
                    leaves.truncate(nleaves);
                    let mut ch = MfChange { committed: Some(&batch_committed), span: nleaves, ..MfChange::default() };
                    let mut offsets = Vec::with_capacity(nleaves + 1);
                    for &lf in &leaves {
                        offsets.push(ch.ents.len() as i32);
                        let Some(Some(ents)) = t.state.leaf_entries.get(lf as usize) else {
                            return Err(SiftError::invariant(format!("missing leaf {lf}")));
                        };
                        ch.ents.extend_from_slice(ents);
                    }
                    offsets.push(ch.ents.len() as i32);
                    ch.leaves = Some(leaves);
                    ch.offsets = Some(offsets);
                    for &dp in delta_ptrs {
                        let d = &*dp;
                        let after: SiftPartitionEntry = ptr::read_unaligned(d.entry.as_ptr().cast());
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
                        ch.note_key_sig(d.key_sig);
                        ch.note_list(d.key_least_gen);
                        if (d.nrelease as usize) <= SIFT_MC_MAX_RELEASE {
                            for j in 0..d.nrelease as usize {
                                ch.release
                                    .push(CSiftExtent { start: d.release[j].start, nblocks: d.release[j].nblocks });
                            }
                        } else {
                            let n = d.nrelease as usize;
                            let list = read_extlist(&f2_pages(rel), d.release_blk, 0, d.part_id as u32, n)?;
                            ch.release.extend(list.extents);
                        }
                    }
                    crate::manifest::mf::rt_write::mf_publish_inner(rel, &mut t, &mut ch, created, version, publish)
                },
            );
            if let Err(e) = res {
                if batch_committed.get() {
                    if let Some(committed) = c.committed {
                        committed.set(true);
                    }
                    c.caller_created.blks.clear();
                    *c.combined_committed = true;
                    if n > 1 {
                        note_orphans(rel);
                        return version;
                    }
                }
                created.free_created(rel, true);
                if !batch_committed.get() {
                    note_orphans(rel);
                }
                drop((keys, created));
                pg_call_res(rel.as_ptr(), || Err(e))
            } else {
                if let Some(committed) = c.committed {
                    committed.set(true);
                }
                c.caller_created.blks.clear();
                *c.combined_committed = true;
                version
            }
        }
    })
}

pub(crate) fn commit_combined_inner(
    rel: &HostRel,
    ch: &MfChange<'_>,
    created: &mut MfCreated,
    combined_committed: &mut bool,
    part_id: u64,
    key_lo: &[u8; 40],
    version: &mut u64,
    tries: usize,
) -> Result<bool, SiftError> {
    unsafe {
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
        if !entry_only || !sift_mf_pg_combine_available()? {
            return Ok(false);
        }
        let idx = find_entry_idx(ch, part_id, key_lo)?;
        let mut d = CSiftManifestEntryDelta {
            part_id,
            key_least_gen: if ch.key_lists > 0 { ch.key_least_gen } else { 0 },
            nrelease: (ch.old.len() + ch.release.len()) as u32,
            key_sig: ch.key_sig,
            entry: [0u8; 192],
            release: [CSiftManifestExtent::default(); SIFT_MC_MAX_RELEASE],
            release_blk: INVALID_BLOCK_NUMBER,
            pad: 0,
        };
        sift_pg_base::guard::copy_opt(
            (&raw const ch.ents[idx]).cast::<u8>(),
            d.entry.as_mut_ptr(),
            size_of::<SiftPartitionEntry>(),
        );
        if (d.nrelease as usize) <= SIFT_MC_MAX_RELEASE {
            for (i, &b) in ch.old.iter().enumerate() {
                d.release[i] = CSiftManifestExtent { start: b, nblocks: 1 };
            }
            for (i, e) in ch.release.iter().enumerate() {
                d.release[ch.old.len() + i] = CSiftManifestExtent { start: e.start, nblocks: e.nblocks };
            }
        }
        let mut guard = Box::new(<CSiftUncommittedGuard as sift_pg_base::zero::FromZeros>::new_zeroed());
        sift_uncommitted_guard_init(&mut *guard, rel.as_ptr());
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
                ext.push(CSiftExtent { start: b, nblocks: 1 });
            }
            ext.extend_from_slice(&ch.release);
            let mut rel_blk = INVALID_BLOCK_NUMBER;
            (sift_rs_extlist_write_guarded(
                rel.as_ptr(),
                0,
                part_id as u32,
                ext.as_ptr(),
                ext.len() as c_int,
                (&raw mut *guard).cast(),
                &mut rel_blk,
            ))?;
            d.release_blk = rel_blk;
        }
        let mut cctx = CombineCtx { tries, rel, committed: ch.committed, caller_created: created, combined_committed };
        (host_result!(sift_mf_pg_combine_submit_try(
            rel.as_ptr(),
            &d,
            publish_batch_cb,
            (&raw mut cctx).cast(),
            version
        )))?;
        *cctx.combined_committed = true;
        drop(_ga);
        ch.note_committed();
        created.blks.clear();
        Ok(true)
    }
}
