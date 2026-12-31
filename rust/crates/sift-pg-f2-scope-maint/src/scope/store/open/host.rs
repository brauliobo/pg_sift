use super::super::cur_rt::{SiftF2sPairEditsArgs, sift_f2s_pair_edits};
use super::super::ent_cb_rt::{sift_f2s_entity, sift_f2s_source};
use super::super::ent_rt::sift_f2s_parts_new;
use super::super::ops_api::{
    sift_f2s_mem_open, sift_f2s_mem_translate_stored, sift_f2s_mem_translate_transient, sift_f2s_parts_meta,
};
use super::super::pg::{
    pg_try_copy, sift_pg_w5b_col_meta_manifest_ver, sift_pg_w5b_refresh_for_edits, sift_pg_w5b_xs_add_added,
};
use super::super::slot_meta_rt::sift_f2s_stored_visibility;
use super::super::storage_api::sift_f2s_object_pairs;
use super::super::twohop_rt::{sift_f2s_load_pairs, sift_f2s_probe_pairs};
use super::Opener;
use super::layout::{
    key_cube_shape, meta_base_bins, schema_matches_store, sift_f2s_cfg_rings_of, sift_f2s_storage_cfg,
    sift_f2s_stored_measures,
};
use super::named::add_named_parts;
use crate::f2::consts::{SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_NULL_FILTERED};
use crate::f2::cube::abi::{SiftScopeEditC, SiftScopeL2RootC, SiftScopeNeedMaskC};
use crate::f2::cube::api_io::sift_scope_dirty_fast;
use crate::f2::cube::object::{
    sift_scope_dset_filter_meas, sift_scope_null_filter_leaf, sift_scope_serves_null_filter,
};
use crate::f2::cube::overlay::sift_scope_edit_free;
use crate::f2::cube::route_api::object::sift_scope_l2_find;
use crate::f2::cube::route_api::sift_scope_overlay_classify;
use crate::f2::scope::common::{SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, SIFT_SMETA_DSETS, SIFT_SMETA_OPEN_LAZY_TOPK};
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::cfg::maps::{sift_f2s_maps_match, sift_f2s_maps_of};
use crate::scope::store::cfg::structs::{CScopeMapMeasures, base_measures_of};
use crate::scope::store::common::meas_mask_low_bits;
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::dims::rt::sift_f2s_dims_of;
use crate::scope::store::list::meas_rt::sift_f2s_lists_of;
use crate::scope::store::over::rt::sift_f2s_overlay_open;
use crate::shared::SiftMeasMaskC;
use core::ptr;
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::ScopeOpenMasks;
use sift_f2_scope_store::scope_open::{MaskInputs, NamedParts, Need, ScopeOpenHost, SummaryDsets};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
impl Opener<'_> {
    /// Codes of the edited members, `None` past the edit limit.
    unsafe fn translate(&mut self, all_stored: Option<&mut bool>) -> Result<Option<u32>, SiftError> {
        // SAFETY: `take_edits` set the edited members.
        unsafe {
            let (cfg, limit) = (self.cfg.cast(), SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS);
            let (words, n) = self.edits;
            let (changed, nchanged) = (&mut (*self.sc).changed, &mut (*self.sc).nchanged);
            let fits = pg_try_copy(|| match all_stored {
                Some(all) => sift_f2s_mem_translate_stored(cfg, words, n, changed, nchanged, limit, all),
                None => sift_f2s_mem_translate_transient(cfg, words, n, changed, nchanged, limit),
            })?;
            if !fits {
                return Ok(None);
            }
            (*self.p).changed = (*self.sc).changed;
            (*self.p).nchanged = (*self.sc).nchanged;
            Ok(Some((*self.sc).nchanged))
        }
    }
}
impl ScopeOpenHost for Opener<'_> {
    type Error = SiftError;
    fn has_reference(&mut self) -> bool {
        !self.sref.is_null()
    }
    fn open_summary(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `load` allocated the handle and found the reference in the plan.
        unsafe {
            let meta = &raw mut (*self.sc).meta;
            let (owner, sref) = (self.owner, self.sref);
            pg_try_copy(|| {
                sift_f2_scope_open_ref(owner, sref, meta.cast(), SIFT_SMETA_OPEN_LAZY_TOPK);
            })?;
            Ok(schema_matches_store(self.store, &*meta))
        }
    }
    fn configure(&mut self) -> Result<SummaryDsets, SiftError> {
        let (read, store, cfg) = (self.read, self.store, self.cfg);
        let hdr = self.meta().hdr;
        let present = hdr.flags & SIFT_SMETA_DSETS != 0;
        // SAFETY: `load` allocated `cfg`, which the first call fills.
        unsafe {
            pg_try_copy(|| sift_f2s_storage_cfg(&read.storage, store, read.ord, cfg))?;
            let shape = &mut (*cfg).shape;
            let declared = u32::from(shape.ndsets);
            if !present {
                shape.ndsets = 0;
            }
            Ok(SummaryDsets { present, declared, filtered: hdr.dset_filter_meas_p1 != 0 })
        }
    }
    fn measures(&mut self) -> Result<Option<u32>, SiftError> {
        let (cfg, store, meta) = (self.cfg, self.store, ptr::from_ref(self.meta()));
        // SAFETY: `configure` filled `cfg` and `meta` is open.
        unsafe {
            pg_try_copy(|| {
                if !sift_f2s_maps_of(cfg.cast(), store.cast(), meta.cast()) || !sift_f2s_lists_of(cfg, store, meta) {
                    return None;
                }
                (*cfg).shape.nmeas = sift_f2s_stored_measures(cfg, meta);
                Some(u32::from((*cfg).shape.nmeas))
            })
        }
    }
    fn dset_filter_meas(&mut self) -> Result<Option<u32>, SiftError> {
        Ok(u32::try_from(sift_scope_dset_filter_meas(self.meta())).ok())
    }
    fn set_dsets(&mut self, filter: Option<u32>, ndsets: u32) {
        // SAFETY: `configure` filled `cfg`.
        unsafe {
            (*self.cfg).dset_filter_meas = filter.map_or(-1, |m| m as i32);
            (*self.cfg).shape.ndsets = ndsets as u8;
        }
    }
    fn mask_inputs(&mut self) -> MaskInputs {
        // SAFETY: `configure` filled `cfg`.
        let cfg = unsafe { &*self.cfg };
        let meta = self.meta();
        let rollups = meta.rollup_def.iter().take(usize::from(meta.nrollups_meta));
        MaskInputs {
            base_measures: base_measures_of(cfg).max(0) as u32,
            path_meas: cfg.path_meas,
            list_slots: cfg.list_slot_mask,
            float_meas: MeasMask { w: cfg.shape.float_meas.w },
            bin_meas: MeasMask { w: cfg.shape.bin_meas.w },
            base_bins: meta_base_bins(meta).map(|bins| MeasMask { w: bins.bin_meas.w }),
            rollups: rollups.map(|def| def.dim.iter().take(usize::from(def.nd)).copied().collect()).collect(),
        }
    }
    fn maps_match(&mut self) -> Result<bool, SiftError> {
        let (cfg, maps) = (self.cfg, self.read.maps);
        // SAFETY: `measures` bound the maps of `cfg`.
        unsafe { pg_try_copy(|| sift_f2s_maps_match(cfg, maps.cast())) }
    }
    fn apply_masks(&mut self, masks: &ScopeOpenMasks) {
        // SAFETY: `configure` filled `cfg`, and `map_meas` stores a `CScopeMapMeasures`.
        unsafe {
            let cfg = &mut *self.cfg;
            let base = base_measures_of(cfg).max(0) as usize;
            cfg.shape.float_meas.w = masks.cfg_float_meas.w;
            cfg.shape.bin_meas.w = masks.cfg_bin_meas.w;
            cfg.bin_cut[..base].fill([0.0, 0.0]);
            let slot_cut = (&raw mut (*self.sc).meta.map_meas).cast::<CScopeMapMeasures>();
            let slot_cut = &raw mut (*slot_cut).slot_cut;
            let Some(bins) = meta_base_bins(self.meta()) else {
                return;
            };
            for m in (0..base).filter(|&m| masks.applied_base_bins.test(m as u32)) {
                cfg.bin_cut[m] = bins.bin_cut[m];
                (*slot_cut)[m] = bins.bin_cut[m];
            }
        }
    }
    fn key_bins_base(&mut self, key: u32) -> Result<Option<bool>, SiftError> {
        let need = SiftScopeNeedMaskC { dim_bins: true, ..Default::default() };
        // SAFETY: `meta` is open and `configure` filled `cfg`.
        let (shape, base) = unsafe {
            let meta = self.meta();
            (pg_try_copy(|| key_cube_shape(meta, key, need))?, base_measures_of(&*self.cfg))
        };
        let base = meas_mask_low_bits(base.max(0) as u32);
        Ok(shape.map(|shape| MeasMask { w: shape.bin_meas.w }.and(base).any()))
    }
    fn summary_keys(&mut self) -> u32 {
        self.meta().hdr.nkeys
    }
    fn incomplete_maps(&mut self) -> Option<MeasMask> {
        // SAFETY: `measures` bound the maps of `cfg`.
        let maps = unsafe { (*self.cfg).map_meas.as_ref() }?;
        let mut incomplete = MeasMask::ZERO;
        for map in maps.entry.iter().take(usize::from(maps.n)).filter(|map| map.complete == 0) {
            incomplete.set(u32::from(map.slot));
        }
        Some(incomplete)
    }
    fn open_parts(&mut self, need: &Need) -> Result<(), SiftError> {
        let (read, rel, owner, heap) = (self.read, self.rel, self.owner, self.heap);
        let (store, cfg) = (self.store, self.cfg);
        // SAFETY: `load` and `configure` filled the handle and `cfg`, which outlive the parts.
        unsafe {
            let meta = &raw const (*self.sc).meta;
            self.p = pg_try_copy(|| {
                sift_f2s_cfg_rings_of(cfg, store, meta);
                sift_f2s_dims_of(cfg, store, meta);
                (*cfg).shape.dim_bins &= need.dim_bins;
                (*cfg).mem = sift_f2s_mem_open(heap, owner, store.cast(), cfg.cast(), false).cast();
                let nparts = (*meta).hdr.nparts as i32;
                let pairs = ptr::null_mut();
                sift_f2s_parts_new(rel, store.cast(), heap, cfg, read.snap, pairs, nparts)
            })?;
            (*self.sc).entity.arg = self.p;
            (*self.p).path_meas = need.path_meas;
            (*self.p).map_meas = need.map_meas;
            (*self.p).list_meas = need.list_meas;
            (*self.p).need_complete_maps = read.request.complete_maps;
            (*self.p).need = SiftScopeNeedMaskC {
                meas_mask: SiftMeasMaskC { w: need.meas.w },
                dim_mask: need.dim_mask,
                map_mask: SiftMeasMaskC { w: need.map.w },
                rollup_mask: need.rollup_mask,
                dset_mask: need.dset_mask,
                distinct: need.distinct,
                dim_bins: need.dim_bins,
                ..FromZeros::new_zeroed()
            };
            (*self.p).added_span = read.span;
            (*self.p).excl_leaf = match read.excl_col {
                col if col > 0 => *(*store).att_first.add(col as usize),
                _ => -1,
            };
            (*self.p).km = read.key_map;
            pg_try_copy(|| sift_f2s_parts_meta(self.p, meta.cast()))?;
            (*self.p).fkeys = read.keys.as_ptr();
            (*self.p).nfkeys = read.request.nkeys;
            Ok(())
        }
    }
    fn named_parts(&mut self) -> Result<NamedParts, SiftError> {
        // SAFETY: `open_parts` made the parts in the context of the reader.
        unsafe { add_named_parts(self.p, self.plan, self.meta()) }
    }
    fn manifest_moved(&mut self) -> Result<bool, SiftError> {
        let mut version = 0;
        // SAFETY: the relation is open and the plan is a snapshot of it.
        unsafe {
            sift_pg_w5b_col_meta_manifest_ver(self.rel, &mut version)?;
            Ok(version != (*self.plan).manifest_version)
        }
    }
    fn request_refresh(&mut self) -> Result<(), SiftError> {
        // SAFETY: the relation is open.
        unsafe { sift_pg_w5b_refresh_for_edits(self.owner, true) }
    }
    fn serves_null_filter(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `open_parts` made the parts.
        Ok(sift_scope_serves_null_filter(self.meta(), unsafe { (*self.p).excl_leaf }))
    }
    fn pair_edits(&mut self) -> Result<Option<u32>, SiftError> {
        // SAFETY: `meta` is open; the edits are allocated in the context of the reader.
        unsafe {
            let sc = &mut *self.sc;
            let args = SiftF2sPairEditsArgs {
                rel: self.owner,
                ord: self.read.ord,
                m: &sc.meta,
                snap: self.read.snap,
                keys: self.read.keys.as_ptr(),
                nkeys: self.read.request.nkeys,
                km: self.read.key_map,
                out: &mut sc.changed,
                nout: &mut sc.nchanged,
            };
            Ok(pg_try_copy(|| sift_f2s_pair_edits(args))?.then_some(sc.nchanged))
        }
    }
    fn stamp_generation(&mut self) {
        let epoch = self.meta().hdr.meta_epoch;
        // SAFETY: `open_parts` made the parts and `sref` is in the plan.
        unsafe {
            (*self.p).pair_gen = if self.read.request.live { (*self.sref).meta_gen } else { 0 };
            let has_epoch = self.owner != self.rel && epoch != 0;
            (*self.p).membership_epoch = if has_epoch { epoch } else { (*self.p).pair_gen };
        }
    }
    fn take_edits(&mut self) -> bool {
        // SAFETY: `open_parts` made the parts and opened the member codes of `cfg`.
        unsafe {
            self.edits = ((*self.sc).changed, (*self.sc).nchanged);
            (*self.p).changed = (*self.sc).changed;
            (*self.p).nchanged = (*self.sc).nchanged;
            !(*self.cfg).mem.is_null()
        }
    }
    fn translate_stored(&mut self) -> Result<Option<(u32, bool)>, SiftError> {
        let mut all_stored = false;
        // SAFETY: as for `translate`.
        let n = unsafe { self.translate(Some(&mut all_stored)) }?;
        Ok(n.map(|n| (n, all_stored)))
    }
    fn translate_transient(&mut self) -> Result<Option<u32>, SiftError> {
        // SAFETY: as for `translate`.
        unsafe { self.translate(None) }
    }
    fn object_pairs(&mut self) -> Result<(), SiftError> {
        // SAFETY: `open_parts` made the parts.
        unsafe {
            (*self.p).pm.set(pg_try_copy(|| sift_f2s_object_pairs(&*self.p))?);
        }
        Ok(())
    }
    fn probe_pairs(&mut self) -> Result<(), SiftError> {
        let (heap, owner, cfg, read) = (self.heap, self.owner, self.cfg, self.read);
        // SAFETY: the heap and the storage relation are open.
        unsafe {
            let pairs = pg_try_copy(|| {
                let (keys, nkeys, km) = (read.keys.as_ptr(), read.request.nkeys, read.key_map);
                let probed = sift_f2s_probe_pairs(heap, owner, cfg, read.snap, km, keys, nkeys);
                if probed.is_null() {
                    return sift_f2s_load_pairs(heap, owner, cfg, read.snap, km, false);
                }
                probed
            })?;
            (*self.p).pm.set(pairs.cast());
        }
        Ok(())
    }
    fn key_unmoved(&mut self, key: u32) -> Result<bool, SiftError> {
        // SAFETY: `key` is below the number of keys read, and the handle holds the edits.
        unsafe {
            let (sc, value) = (&*self.sc, self.read.keys[key as usize]);
            pg_try_copy(|| {
                let entity = sift_f2s_entity(&*self.p);
                let mut root = SiftScopeL2RootC::default();
                let mut edit = SiftScopeEditC::default();
                let root = sift_scope_l2_find(&sc.meta, value, &mut root);
                let (entity, kept) = ((&raw const entity).cast(), ptr::null());
                let (changed, n) = (sc.changed, sc.nchanged);
                sift_scope_overlay_classify(&sc.meta, root, value, entity, changed, kept, n, &mut edit);
                let unmoved = edit.exact && edit.nadded == 0 && edit.nremoved == 0;
                sift_scope_edit_free(&mut edit);
                unmoved
            })
        }
    }
    fn drop_edits(&mut self) {
        // SAFETY: `open_parts` made the parts.
        unsafe {
            (*self.sc).nchanged = 0;
            (*self.p).nchanged = 0;
        }
    }
    fn dirty_keys(&mut self) -> Result<(), SiftError> {
        // SAFETY: `load_edit_pairs` set the pairs of the edited members.
        unsafe {
            let sc = &*self.sc;
            let (pm, edits) = ((*self.p).pm.get().cast(), (&raw mut (*self.p).key_edits).cast());
            (*self.p).nkey_edits = pg_try_copy(|| sift_scope_dirty_fast(&sc.meta, pm, sc.changed, sc.nchanged, edits))?;
        }
        Ok(())
    }
    fn open_overlay(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `open_parts` made the parts and the plan is live.
        unsafe { pg_try_copy(|| sift_f2s_overlay_open(self.p, self.plan, self.meta())) }
    }
    fn finish(&mut self) -> Result<(), SiftError> {
        // SAFETY: every earlier step succeeded, so all of the read is set.
        unsafe {
            if let Some(added) = (*self.p).added.get().as_ref() {
                sift_pg_w5b_xs_add_added(added.n.into(), (added.nbufs + added.ncslabs).into());
            }
            if !self.read.request.live {
                pg_try_copy(|| sift_f2s_stored_visibility(self.p, self.plan))?;
            }
            self.mark_dirty();
            self.fill_handle();
        }
        Ok(())
    }
}
impl Opener<'_> {
    /// Marks the parts whose rows are not all visible and whose filter the summary lacks.
    unsafe fn mark_dirty(&mut self) {
        let (flags, null_leaf) = (self.meta().hdr.flags, sift_scope_null_filter_leaf(self.meta()));
        // SAFETY: `p` holds `n` slots.
        unsafe {
            (*self.p).meta_dual_excl = flags & SIFT_SMETA_DUAL_EXCL != 0;
            (*self.p).meta_excl_covered = flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED) != 0
                && (*self.p).excl_leaf >= 0
                && (*self.p).excl_leaf == null_leaf;
            (*self.p).need_summary_excl = (*self.p).excl_leaf >= 0 && !(*self.p).meta_excl_covered;
            (*self.p).any_dirty = (*self.p).need_summary_excl;
            for slot in sift_pg_base::guard::opt_slice_mut((*self.p).s, (*self.p).n.get().max(0) as usize) {
                let deleted = slot.d.dv_blk != INVALID_BLOCK_NUMBER || slot.unseen;
                slot.dirty = !slot.pruned && slot.part_gen != 0 && deleted;
                (*self.p).any_dirty |= slot.dirty;
            }
        }
    }
    unsafe fn fill_handle(&mut self) {
        // SAFETY: the handle, `cfg`, the parts and the store schema are live.
        unsafe {
            let (sc, cfg) = (&mut *self.sc, &*self.cfg);
            sc.rel = self.rel;
            sc.heap = self.heap;
            sc.cx = self.cx;
            sc.ord = self.read.ord;
            sc.snap = self.read.snap;
            sc.max_part_gen = sc.meta.hdr.max_part_gen;
            sc.entity = sift_f2s_entity(&*self.p);
            sc.source = sift_f2s_source(&*self.p);
            sc.member_leaf = cfg.member_leaf;
            sc.patched_leaves = (*self.p).patched_leaves.get();
            sc.dset_filter_meas = cfg.dset_filter_meas;
            sc.nrings = cfg.nrings;
            let cols = (*(*self.store).schema).cols;
            let leaves = core::iter::once(cfg.time_leaf).chain(cfg.ring_leaf);
            let nrings = cfg.nrings.max(0) as usize;
            for (col, leaf) in sc.ring_col.iter_mut().zip(leaves).take(nrings) {
                *col = (*cols.add(leaf as usize)).attno.into();
            }
        }
    }
}
