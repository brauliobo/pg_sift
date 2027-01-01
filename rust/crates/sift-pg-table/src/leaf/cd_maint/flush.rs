use crate::leaf::cd_maint::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, PartLock};
/* ---- Flush / Relocate / Fallback (`cd_flush.rs` + `sift_delta_writer`) ---- */
pub unsafe fn cdf_item_part_id(cd: &CSiftColDeltaStage, index: c_int) -> u64 {
    unsafe { opt_slice(cd.items, cd.n as usize)[index as usize].part_id }
}
pub unsafe fn cdf_conflict_in_try(rel: &HostRel, pages: &[u32]) -> Result<(), SiftError> {
    unsafe { sift_r3_stage_conflict_in(rel.as_ptr(), pages) }
}
pub unsafe fn cdf_compact_stage_try(cd: &mut CSiftColDeltaStage, pr: bool) -> Result<(), SiftError> {
    let before = if !cd.records.is_null() { unsafe { crate::leaf::cd_mcxt_allocated(&*cd.records) } } else { 0 };
    if !pr && cd.bytes != 0 {
        return Err(SiftError::invariant("a full column delta flush left staged records"));
    }
    unsafe { sift_col_delta_stage_compact(cd) };
    if before > 0 {
        let after = if !cd.records.is_null() { unsafe { crate::leaf::cd_mcxt_allocated(&*cd.records) } } else { 0 };
        if before > after {
            sift_mem_release_os(before - after);
        }
    }
    sift_mem_trim_if_free(256 * 1024);
    Ok(())
}
unsafe fn cdf_relocate_stale(
    rel: &sift_abi::HostRel,
    store: &crate::types::CSiftF2Store,
    ts: &mut CTxnStage,
    cd: &mut CSiftColDeltaStage,
    ord: &[c_int],
    lo: c_int,
    parts: &[CSiftPartDesc],
    mgen: u64,
) -> Result<c_int, SiftError> {
    let (cd_p, hi) = (ptr::from_mut(cd), ord.len() as c_int);
    unsafe {
        let rfl = crate::leaf::rel_flags(rel);
        let is_idx = (rfl & (1 << 4)) != 0;
        let live = sift_col_delta_sorted_gens(parts.iter().map(|p| p.part_gen));
        let mut moved = 0i32;
        let cd = &mut *cd_p;
        let run = (|| -> Result<c_int, SiftError> {
            for k in lo..hi {
                crate::leaf::check_interrupts()?;
                let oi = ord[k as usize];
                let it = &mut *cd.items.add(oi as usize);
                let mut h: CSiftColDeltaEntryHdr = core::ptr::read_unaligned(it.rec.cast());
                if sift_rs_all_gens_present_sorted(core::slice::from_ref(&h.part_gen), &live) {
                    it.manifest_gen = mgen;
                    continue;
                }
                let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
                let found = if is_idx {
                    sift_cdi_locate_published(
                        rel,
                        ptr::from_ref(store).cast_mut(),
                        ptr::from_mut(ts).cast(),
                        it.anchor_tid,
                        ptr::from_mut(&mut loc),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                } else {
                    locate_checked_packed_res(
                        rel,
                        ptr::from_ref(store).cast_mut(),
                        h.tid(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::from_mut(&mut loc),
                        ptr::null_mut(),
                    )?
                };
                if !found {
                    sift_col_delta_stage_release(cd_p, oi);
                    continue;
                }
                let gb = &*loc.gb.cast::<CSiftF2GranuleBuf>();
                h.part_gen = (*gb.pin).part_gen;
                h.granule_id = gb.granule_id;
                h.row_ordinal = loc.row;
                core::ptr::write_unaligned(it.rec.cast(), h);
                if loc.entry.part_id != it.part_id {
                    sift_col_delta_stage_book(cd_p, it, -i64::from(h.rec_bytes), -1);
                    it.part_id = loc.entry.part_id;
                    it.manifest_gen = loc.entry.manifest_gen;
                    it.key_lo = loc.entry.key_lo;
                    sift_col_delta_stage_book(cd_p, it, i64::from(h.rec_bytes), 1);
                    moved += 1;
                } else {
                    it.manifest_gen = loc.entry.manifest_gen;
                }
                sift_f2_gbuf_unref(loc.gb);
            }
            Ok(moved)
        })();

        run
    }
}
fn cdf_append_locked(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    b: &mut CSiftColDeltaBatch,
    next: u64,
    out: &mut CSiftColDeltaAnchor,
) -> Result<u32, SiftError> {
    let b = ptr::from_mut(b);
    unsafe {
        let raw_a = sift_manifest_read_col_delta(rel, ptr::from_ref(e).cast());
        let mut a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&raw_a).cast());
        let mut maxp = crate::c::limit_of(c"col_delta_max_pages", i64::from(SIFT_COL_DELTA_MAX_PAGES)) as u32;
        let rfl = crate::leaf::rel_flags(rel);
        if (rfl & (1 << 4)) != 0 {
            let pc = index_max_pages(e.total_bytes, maxp);
            if pc < maxp {
                let fxid = crate::leaf::lock_top_fxid_if_assigned();
                let tg = if fxid != 0 { fxid } else { sift_f2d_read_next_fxid() };
                let hz = sift_horizon(rel.as_ptr()).value;
                if hz < tg {
                    maxp = pc;
                }
            }
        }
        let mut d = DiskChainRs::new(rel, e, None);
        let w = sift_col_delta_disk_writer(&mut d);
        let rem = sift_pg_base::pg::pg_try_call(|| {
            sift_col_delta_chain_append(ptr::from_ref(&w).cast(), ptr::from_mut(&mut a).cast(), b, next, maxp)
        })?;
        *out = a;
        Ok(rem)
    }
}
fn outermost_sub<'a>(items: impl Iterator<Item = &'a crate::types::CSiftStageColDelta>) -> u32 {
    items.filter(|item| !item.rec.is_null()).map(|item| item.subxid).min().unwrap_or(0)
}
struct HeldLocation(CSiftF2Loc);
impl HeldLocation {
    unsafe fn hold(loc: CSiftF2Loc) -> Result<Self, SiftError> {
        hold_location(&loc)?;
        Ok(Self(loc))
    }
}
impl Drop for HeldLocation {
    fn drop(&mut self) {
        unsafe { sift_f2_gbuf_unhold(self.0.gb.cast()) };
    }
}
fn cdf_table_fallback(
    rel: &sift_abi::HostRel,
    store: &crate::types::CSiftF2Store,
    cd: &CSiftColDeltaStage,
    ord: &[c_int],
    lo: c_int,
) -> Result<(), SiftError> {
    let store_p = ptr::from_ref(store).cast_mut();
    unsafe {
        let mut ts = ptr::null_mut();
        sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&store.spec).cast(), &mut ts)?;
        let cur = sift_r3_mcxt_current();
        let mut rcx = sift_pg_base::pg::PgMemCtx::growing(&*cur, c"sift col_delta fallback row")?;
        let bag = crate::leaf::FlushBag::open(rel)?;
        let (fs, vs) = bag.slots();
        let natts = crate::leaf::slot_inspect(vs).natts as usize;
        let ncols = store.ncols.max(1) as usize;
        let mut cells = vec![CSiftCell::default(); ncols];
        let mut elem = if store.has_groups { vec![ptr::null_mut::<CSiftCell>(); ncols] } else { Vec::new() };
        let mut remap = std::collections::HashMap::<u64, u64>::new();
        let store_ref = sift_pg_base::pg::borrow::PgRef::from_raw(store_p)
            .ok_or_else(|| SiftError::invariant("missing TID store"))?;
        let allocator = TidAllocator::new(rel, store)?;
        for &index in &ord[lo as usize..] {
            let it = &*cd.items.add(index as usize);
            if it.rec.is_null() {
                continue;
            }
            crate::leaf::check_interrupts()?;
            let h: CSiftColDeltaEntryHdr = core::ptr::read_unaligned(it.rec.cast());
            let mut by: CStageBy = FromZeros::new_zeroed();
            by.xid = h.xmin;
            by.cid = h.cid;
            by.sub = it.subxid;
            let ot = h.tid();
            let mut ct = ot;
            while let Some(&nx) = remap.get(&ct) {
                ct = nx;
            }
            let Some(loc) = locate_cached(rel, store_ref, ct)? else {
                continue;
            };
            let mut held = HeldLocation::hold(loc)?;
            let rs = row_state_at_inner(rel, ct, Some(&held.0))?;
            if (sift_f2_pg_xid_flags(rs.xmax) & 1) != 0 {
                continue;
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rcx.mcxt().as_ptr().cast());
            let row_res = (|| -> Result<(), SiftError> {
                if !sift_rs_tbl_f2_store_locked_row(rel, store_ref, &mut held.0, fs)? {
                    return Ok(());
                }
                slot_get_all_attrs(fs, store.natts)?;
                drop(held);
                crate::leaf::cd_flush_bag_copy_slot(fs, vs)?;
                let attrs = slot_get_all_attrs(vs, store.natts)?;
                let ok;
                let nks = (store.spec.nsort.max(0) as usize).min(SIFT_BOUND_COMPS);
                if nks == 0 {
                    ok = row_key(&store.spec, &[], Some(ct))?;
                } else {
                    let mut kc = vec![CSiftCell::default(); ncols];
                    for i in 0..nks {
                        let l = usize::from(*store.spec.sort_cols.add(i));
                        let a = c_int::from(*store.leaf_attno.add(l));
                        let au = (a - 1) as usize;
                        let datum = attrs.datum(au);
                        kc[l].isnull = datum.is_none();
                        if let Some(value) = datum {
                            cell_of_datum(None, store, Some(vs), a as u32, value, &mut kc[l])?;
                        }
                    }
                    ok = row_key(&store.spec, &kc, Some(ct))?;
                }
                let mut p: *const u8 = it.rec.add(size_of::<CSiftColDeltaEntryHdr>());
                let end: *const u8 = it.rec.add(usize::from(h.rec_bytes));
                for _ in 0..h.ncols {
                    let mut pt: CSiftColDeltaPatch = FromZeros::new_zeroed();
                    p = sift_col_delta_decode_col(p, end, ptr::from_mut(&mut pt));
                    if p.is_null() {
                        return Err(SiftError::invariant("invalid staged column delta record in fallback"));
                    }
                    let a = c_int::from(pt.attnum);
                    if a >= 1 && (a as usize) <= natts {
                        let au = (a - 1) as usize;
                        if (pt.flags & SIFT_CDCOL_IS_NULL) != 0 {
                            attrs.set_datum(au, None);
                        } else {
                            let lf = *store.att_first.add(a as usize);
                            let sc = if lf >= 0 { *store.scales.add(lf as usize) } else { 0 };
                            let kind = c_int::from((pt.flags & SIFT_CDCOL_KIND_MASK) >> 1);
                            let val =
                                crate::leaf::cd_slot_patch_datum(rel, a as u32, store, kind, sc, &pt, rcx.mcxt())?;
                            attrs.set_datum(au, Some(val));
                        }
                    }
                }
                let nip = allocator.next()?;
                let nt = nip.to_u64();
                let mut nk = [0u8; SIFT_BOUND_BYTES];
                sift_f2_store_pack_row(
                    rel.as_ptr(),
                    store_p,
                    rcx.mcxt().as_ptr().cast(),
                    ptr::from_ref(&nip).cast(),
                    attrs.values.cast(),
                    attrs.isnull,
                    true,
                    cells.as_mut_ptr(),
                    if elem.is_empty() { ptr::null_mut() } else { elem.as_mut_ptr() },
                    nk.as_mut_ptr(),
                );
                crate::leaf::stage_add_packed(rel, &mut *ts, &nk, nt, by, &cells, &elem)?;
                sift_r3_stage_delete_update(ts, ok.as_ptr(), ct, nt, by)?;
                sift_tbl_f2_record_update(rel, ct, nt, by.xid, by.cid);
                crate::leaf::dml::dml_publish_staged_try(rel, store, nt, &by, 0)?;
                slot_set_tid(vs, nt, allocator.relid);
                bag.insert_indexes()?;
                remap.insert(ot, nt);
                Ok(())
            })();
            drop(_old_mcxt);
            row_res.and(crate::leaf::cd_flush_bag_clear_slots(fs, vs))?;
            rcx.reset()?;
        }
        bag.flush_indexes()
    }
}
fn cdf_run_stable(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    cd: &CSiftColDeltaStage,
    ord: &[c_int],
    lo: c_int,
    locked: &mut CSiftPartitionEntry,
    preads: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut found = false;
        (sift_r3_del_manifest_find_entry_try(
            rel.as_ptr(),
            e.part_id,
            e.key_lo.as_ptr(),
            ptr::from_mut(locked).cast(),
            &mut found,
        ))?;
        if !found {
            return Ok(false);
        }
        if locked.manifest_gen == e.manifest_gen {
            return Ok(true);
        }
        let parts = read_parts_vec(rel, &*ptr::from_ref(locked).cast::<SiftPartitionEntry>(), None, None, None, None)?
            .unwrap_or_default();
        let live = sift_col_delta_sorted_gens(parts.iter().map(|p| p.part_gen));
        *preads += 1;
        Ok(sift_rs_cdf_run_gens_in(cd, &ord[lo as usize..], &live))
    }
}
fn cdf_release_and_gate(cd: &mut CSiftColDeltaStage, ord: &[c_int], lo: c_int) -> Result<(), SiftError> {
    unsafe {
        sift_rs_cdf_release_run(cd, &ord[lo as usize..])?;
        crate::leaf::cd_note_phase(0);
        sift_pg_base::pg::pg_try_call(|| sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA))
    }
}
#[derive(Debug)]
pub struct CdfFlushPartReq<'a0, 'a1, 'a2> {
    pub rel: &'a0 sift_abi::HostRel,
    pub store_p: *mut crate::types::CSiftF2Store,
    pub ts: *mut crate::types::CTxnStage,
    pub cd: &'a0 mut CSiftColDeltaStage,
    pub ord: &'a0 [c_int],
    pub next_u64: u64,
    pub mo: &'a0 mut c_int,
    pub re: &'a1 mut u64,
    pub pr: &'a2 mut u64,
}
pub unsafe fn cdf_flush_part_try(
    CdfFlushPartReq { rel, store_p, ts, cd, ord, next_u64, mo, re, pr }: CdfFlushPartReq<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut lo = 0i32;
        let first_it = &*cd.items.add(ord[0] as usize);
        let pid = first_it.part_id;
        let klo = first_it.key_lo;
        let mut anchor = CSiftColDeltaAnchor::default();
        let (mut moved, mut pbytes) = (0i32, 0u64);
        crate::leaf::cd_visit_id(18);
        *re = 0;
        *pr = 0;
        let is_idx = crate::leaf::rel_is_index(rel);
        let mut done_early = false;
        for attempt in 0..SIFT_RETRY_TRIES {
            let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
            let mut locked: CSiftPartitionEntry = FromZeros::new_zeroed();
            let mut found = false;
            if attempt == 0 {
                sift_r3_del_manifest_find_entry_try(
                    rel.as_ptr(),
                    pid,
                    klo.as_ptr(),
                    ptr::from_mut(&mut e).cast(),
                    &mut found,
                )?;
            }
            let fast = attempt == 0 && found && sift_rs_cdf_run_fast_check(cd, &ord[lo as usize..], e.manifest_gen);
            if fast {
                moved = 0;
            } else {
                *pr += 1;
                let parts_opt = {
                    let _g = StructReadGuard::begin(rel)?;
                    sift_r3_del_manifest_find_entry_try(
                        rel.as_ptr(),
                        pid,
                        klo.as_ptr(),
                        ptr::from_mut(&mut e).cast(),
                        &mut found,
                    )?;
                    if found {
                        read_parts_vec(rel, &*ptr::from_ref(&e).cast::<SiftPartitionEntry>(), None, None, None, None)?
                    } else {
                        None
                    }
                };
                let hp = parts_opt.is_some();
                let parts_vec: Vec<CSiftPartDesc> = parts_opt
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| core::ptr::read(ptr::from_ref(&p).cast()))
                    .collect();
                moved = cdf_relocate_stale(rel, &*store_p, &mut *ts, cd, ord, lo, &parts_vec, e.manifest_gen)?;
                if moved != 0 || !hp {
                    break;
                }
            }
            let mut b = CSiftColDeltaBatch::default();
            sift_rs_cdf_build_batch(cd, &ord[lo as usize..], next_u64, &mut b)?;
            pbytes = e.total_bytes;
            let mut stable = false;
            {
                let mut done = false;
                let share_res = (|| -> Result<(), SiftError> {
                    sift_pg_base::pg::pg_try_call(|| sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA_RUN))?;
                    let _lock = PartLock::Change.of(rel, pid).hold(LockMode::SHARE)?;
                    if b.nentries > 0 {
                        stable = cdf_run_stable(rel, &e, cd, ord, lo, &mut locked, &mut *pr)?;
                        if stable {
                            let raw_a = sift_manifest_read_col_delta(rel, ptr::from_ref(&locked).cast());
                            let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&raw_a).cast());
                            let mut dc = DiskChainRs::new(rel, &locked, None);
                            done = sift_rs_col_delta_disk_append_in_place(&mut dc, &a, &mut b, next_u64)?;
                            anchor = a;
                        }
                    } else {
                        stable = true;
                    }
                    if done {
                        cdf_release_and_gate(cd, ord, lo)?;
                    }
                    Ok(())
                })();
                if let Err(err) = share_res {
                    let cap = b.cap as usize;
                    sift_col_delta_batch_free(ptr::from_mut(&mut b));
                    sift_mem_release_os(cap);
                    return Err(err);
                }
                if done {
                    let cap = b.cap as usize;
                    sift_col_delta_batch_free(ptr::from_mut(&mut b));
                    sift_mem_release_os(cap);
                    break;
                }
            }
            if stable {
                let mut fallback_lo: Option<c_int> = None;
                let excl_res = (|| -> Result<(), SiftError> {
                    let _lock = PartLock::Change.of(rel, pid).hold(LockMode::EXCLUSIVE)?;
                    stable = cdf_run_stable(rel, &e, cd, ord, lo, &mut locked, &mut *pr)?;
                    if stable {
                        let rem = if b.nentries == 0 {
                            0
                        } else {
                            cdf_append_locked(rel, &locked, &mut b, next_u64, &mut anchor)?
                        };
                        if rem > 0 {
                            let sp = lo + sift_rs_cdf_split_fallback(cd, &ord[lo as usize..], rem)? as i32;
                            fallback_lo = Some(sp);
                            return Ok(());
                        }
                        cdf_release_and_gate(cd, ord, lo)?;
                    }
                    Ok(())
                })();
                let cap = b.cap as usize;
                sift_col_delta_batch_free(ptr::from_mut(&mut b));
                sift_mem_release_os(cap);
                excl_res?;
                if let Some(sp) = fallback_lo {
                    lo = sp;
                    let run = &ord[lo as usize..];
                    cd.half_moved = outermost_sub(run.iter().map(|&at| &*cd.items.add(at as usize)));
                    if is_idx {
                        sift_cdi_fallback(rel, ts, cd, run)?;
                    } else {
                        cdf_table_fallback(rel, &*store_p, cd, ord, lo)?;
                    }
                    sift_rs_cdf_release_run(cd, run)?;
                    cd.half_moved = 0;
                    *mo = 0;
                    done_early = true;
                    break;
                }
            } else {
                let cap = b.cap as usize;
                sift_col_delta_batch_free(ptr::from_mut(&mut b));
                sift_mem_release_os(cap);
            }
            if stable {
                break;
            }
            *re += 1;
        }
        if !done_early {
            if sift_f2_fold_due(rel.as_ptr(), core::ptr::read(ptr::from_ref(&anchor)), pbytes) {
                let hi_p = anchor.npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;
                sift_f2_maint_request_tier(
                    rel.as_ptr(),
                    if hi_p { SIFT_MK_COMPACT_PART as i32 } else { SIFT_MK_COMPACT_L2 },
                    if hi_p { SIFT_TIER_P1 } else { SIFT_TIER_P2 },
                    pid,
                    klo.as_ptr(),
                );
            }
            *mo = moved;
        }
        Ok(())
    }
}
