use super::super::cur_rt::{SiftF2sPairEditsArgs, sift_f2s_pair_edits};
use super::super::ent_cb_rt::sift_f2s_source;
use super::super::ent_rt::sift_f2s_parts_new;
use super::super::mem_replace::{translate_stored, translate_transient};
use super::super::ops_api::sift_f2s_mem_open;
use super::super::pg::{pg_try_copy, sift_pg_w5b_col_meta_manifest_ver, sift_pg_w5b_xs_add_added};
use super::super::slot_meta_rt::sift_f2s_stored_visibility;
use super::super::twohop_rt::{load_pairs, probe_pairs};
use super::layout::{
    key_cube_shape, meta_base_bins, schema_matches_store, sift_f2s_cfg_rings_of, sift_f2s_storage_cfg,
    sift_f2s_stored_measures,
};
use super::named::add_named_parts;
use super::{Opener, unopened};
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
use crate::scope::store::pg::derived_relations::request_refresh_for_edits;
use crate::shared::SiftMeasMaskC;
use core::ptr;
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::ScopeOpenMasks;
use sift_f2_scope_store::scope_open::{MaskInputs, NamedParts, Need, ScopeOpenHost, SummaryDsets};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
impl Opener<'_, '_> {
    /// Codes of the edited members, `None` past the edit limit.
    unsafe fn translate(&mut self, all_stored: Option<&mut bool>) -> Result<Option<u32>, SiftError> {
        // SAFETY: the configuration is filled and the codes are allocated in `cx`.
        unsafe {
            let mut codes = crate::shared::SiftConnKeysC::default();
            codes.keys = self.sc.changed;
            codes.n = self.sc.nchanged;
            let limit = SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS;
            let fits = match all_stored {
                Some(all) => translate_stored(self.cfg, self.edits, &mut codes, limit, all)?,
                None => translate_transient(self.cfg, self.edits, &mut codes, limit)?,
            };
            if !fits {
                return Ok(None);
            }
            self.sc.changed = codes.keys;
            self.sc.nchanged = codes.n;
            let p = self.parts()?;
            p.changed = codes.keys;
            p.nchanged = codes.n;
            Ok(Some(codes.n))
        }
    }
}
impl ScopeOpenHost for Opener<'_, '_> {
    type Error = SiftError;
    fn has_reference(&mut self) -> bool {
        self.sref.is_some()
    }
    fn open_summary(&mut self) -> Result<bool, SiftError> {
        let (owner, sref) = (self.owner, self.sref.ok_or_else(|| SiftError::invariant("summary without a reference"))?);
        let meta = &mut self.sc.meta;
        // SAFETY: the reference is of the plan and the storage relation is open.
        unsafe {
            pg_try_copy(|| {
                let meta = ptr::from_mut(meta).cast();
                sift_f2_scope_open_ref(sift_pg_base::pg::held(owner), sref, meta, SIFT_SMETA_OPEN_LAZY_TOPK);
            })?;
            Ok(schema_matches_store(self.store, self.meta()))
        }
    }
    fn configure(&mut self) -> Result<SummaryDsets, SiftError> {
        let hdr = self.meta().hdr;
        let present = hdr.flags & SIFT_SMETA_DSETS != 0;
        let (read, store, cfg) = (self.read, ptr::from_ref(self.store), ptr::from_mut(self.cfg));
        // SAFETY: the call fills `cfg`.
        unsafe { pg_try_copy(|| sift_f2s_storage_cfg(&read.storage(), &*store, read.ord, cfg))? };
        let shape = &mut self.cfg.shape;
        let declared = u32::from(shape.ndsets);
        if !present {
            shape.ndsets = 0;
        }
        Ok(SummaryDsets { present, declared, filtered: hdr.dset_filter_meas_p1 != 0 })
    }
    fn measures(&mut self) -> Result<Option<u32>, SiftError> {
        let (cfg, store, meta) = (&mut *self.cfg, &*self.store, &self.sc.meta);
        // SAFETY: `configure` filled `cfg` and `meta` is open.
        unsafe {
            pg_try_copy(|| {
                if !sift_f2s_maps_of(cfg, store, meta) || !sift_f2s_lists_of(cfg, store, meta) {
                    return None;
                }
                cfg.shape.nmeas = sift_f2s_stored_measures(cfg, meta);
                Some(u32::from(cfg.shape.nmeas))
            })
        }
    }
    fn dset_filter_meas(&mut self) -> Result<Option<u32>, SiftError> {
        Ok(u32::try_from(sift_scope_dset_filter_meas(self.meta())).ok())
    }
    fn set_dsets(&mut self, filter: Option<u32>, ndsets: u32) {
        self.cfg.dset_filter_meas = filter.map_or(-1, |m| m as i32);
        self.cfg.shape.ndsets = ndsets as u8;
    }
    fn mask_inputs(&mut self) -> MaskInputs {
        let (cfg, meta) = (&*self.cfg, self.meta());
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
        let (cfg, maps) = (&*self.cfg, self.read.maps.map_or(ptr::null(), |maps| ptr::from_ref(maps.0)));
        // SAFETY: `measures` bound the maps of `cfg`.
        unsafe { pg_try_copy(|| sift_f2s_maps_match(cfg, maps.cast())) }
    }
    fn apply_masks(&mut self, masks: &ScopeOpenMasks) {
        let cfg = &mut *self.cfg;
        // SAFETY: `map_meas` of the meta stores a `CScopeMapMeasures`.
        let slot_cut = unsafe {
            let slot_cut = (&raw mut self.sc.meta.map_meas).cast::<CScopeMapMeasures>();
            &mut *(&raw mut (*slot_cut).slot_cut)
        };
        let base = base_measures_of(cfg).max(0) as usize;
        cfg.shape.float_meas.w = masks.cfg_float_meas.w;
        cfg.shape.bin_meas.w = masks.cfg_bin_meas.w;
        cfg.bin_cut[..base].fill([0.0, 0.0]);
        let Some(bins) = meta_base_bins(&self.sc.meta) else {
            return;
        };
        for m in (0..base).filter(|&m| masks.applied_base_bins.test(m as u32)) {
            cfg.bin_cut[m] = bins.bin_cut[m];
            slot_cut[m] = bins.bin_cut[m];
        }
    }
    fn key_bins_base(&mut self, key: u32) -> Result<Option<bool>, SiftError> {
        let need = SiftScopeNeedMaskC { dim_bins: true, ..Default::default() };
        let (meta, cfg) = (&self.sc.meta, &*self.cfg);
        // SAFETY: `meta` is open and `configure` filled `cfg`.
        let (shape, base) = unsafe { (pg_try_copy(|| key_cube_shape(meta, key, need))?, base_measures_of(cfg)) };
        let base = meas_mask_low_bits(base.max(0) as u32);
        Ok(shape.map(|shape| MeasMask { w: shape.bin_meas.w }.and(base).any()))
    }
    fn summary_keys(&mut self) -> u32 {
        self.meta().hdr.nkeys
    }
    fn incomplete_maps(&mut self) -> Option<MeasMask> {
        // SAFETY: `measures` bound the maps of `cfg`.
        let maps = unsafe { self.cfg.map_meas.as_ref() }?;
        let mut incomplete = MeasMask::ZERO;
        for map in maps.entry.iter().take(usize::from(maps.n)).filter(|map| map.complete == 0) {
            incomplete.set(u32::from(map.slot));
        }
        Some(incomplete)
    }
    fn open_parts(&mut self, need: &Need) -> Result<(), SiftError> {
        let (read, rel, owner, heap) = (self.read, self.rel, self.owner, self.heap);
        let (store, cfg, meta) = (&mut *self.store, &mut *self.cfg, &self.sc.meta);
        // SAFETY: the store, the configuration and the handle live in `cx` as long as the parts.
        unsafe {
            let parts = pg_try_copy(|| {
                sift_f2s_cfg_rings_of(cfg, store, meta);
                sift_f2s_dims_of(cfg, store, meta);
                cfg.shape.dim_bins &= need.dim_bins;
                cfg.mem = sift_f2s_mem_open(
                    sift_pg_base::pg::held(heap),
                    sift_pg_base::pg::held(owner),
                    ptr::from_ref(store).cast(),
                    cfg,
                    false,
                )
                .cast();
                sift_f2s_parts_new(
                    sift_pg_base::pg::held(rel),
                    &mut *ptr::from_mut(store).cast(),
                    &*heap,
                    cfg,
                    sift_pg_base::pg::held(read.snap.as_ptr()),
                    ptr::null_mut(),
                    meta.hdr.nparts as i32,
                )
            })?;
            let parts = &mut *parts;
            self.sc.parts = ptr::from_mut(parts);
            parts.path_meas = need.path_meas;
            parts.map_meas = need.map_meas;
            parts.list_meas = need.list_meas;
            parts.need_complete_maps = read.request.complete_maps;
            parts.need = SiftScopeNeedMaskC {
                meas_mask: SiftMeasMaskC { w: need.meas.w },
                dim_mask: need.dim_mask,
                map_mask: SiftMeasMaskC { w: need.map.w },
                rollup_mask: need.rollup_mask,
                dset_mask: need.dset_mask,
                distinct: need.distinct,
                dim_bins: need.dim_bins,
                ..FromZeros::new_zeroed()
            };
            parts.added_span = read.span;
            parts.excl_leaf = match read.excl_col {
                col if col > 0 => *self.store.att_first.add(col as usize),
                _ => -1,
            };
            parts.km = read.key_map();
            parts.bind_meta(&self.sc.meta)?;
            parts.read_keys(read.keys)?;
            self.p = Some(parts);
        }
        Ok(())
    }
    fn named_parts(&mut self) -> Result<NamedParts, SiftError> {
        let parts = self.p.as_deref_mut().ok_or_else(unopened)?;
        // SAFETY: `open_parts` made the parts in the context of the reader.
        unsafe { add_named_parts(parts, self.plan, &self.sc.meta) }
    }
    fn manifest_moved(&mut self) -> Result<bool, SiftError> {
        let mut version = 0;
        // SAFETY: the relation is open.
        unsafe { sift_pg_w5b_col_meta_manifest_ver(self.rel, &mut version)? };
        Ok(version != self.plan.manifest_version)
    }
    fn request_refresh(&mut self) -> Result<(), SiftError> {
        // SAFETY: the relation is open.
        request_refresh_for_edits(unsafe { &*self.owner }, true)
    }
    fn serves_null_filter(&mut self) -> Result<bool, SiftError> {
        let excl_leaf = self.parts()?.excl_leaf;
        Ok(sift_scope_serves_null_filter(self.meta(), excl_leaf))
    }
    fn pair_edits(&mut self) -> Result<Option<u32>, SiftError> {
        let sc = &mut *self.sc;
        let args = SiftF2sPairEditsArgs {
            rel: self.owner,
            ord: self.read.ord,
            m: &sc.meta,
            snap: self.read.snap.as_ptr(),
            keys: self.read.keys.as_ptr(),
            nkeys: self.read.keys.len() as u32,
            km: self.read.key_map(),
            out: &mut sc.changed,
            nout: &mut sc.nchanged,
        };
        // SAFETY: `meta` is open; the edits are allocated in the context of the reader.
        Ok(unsafe { pg_try_copy(|| sift_f2s_pair_edits(args))? }.then_some(self.sc.nchanged))
    }
    fn stamp_generation(&mut self) -> Result<(), SiftError> {
        let epoch = self.meta().hdr.meta_epoch;
        let pair_gen = match self.sref {
            Some(sref) if self.read.request.live => sref.meta_gen,
            _ => 0,
        };
        let has_epoch = self.owner != self.rel && epoch != 0;
        let parts = self.parts()?;
        parts.pair_gen = pair_gen;
        parts.membership_epoch = if has_epoch { epoch } else { pair_gen };
        Ok(())
    }
    fn take_edits(&mut self) -> Result<bool, SiftError> {
        let (changed, n) = (self.sc.changed, self.sc.nchanged);
        // SAFETY: the edits stay allocated in `cx` when the codes replace them.
        self.edits = unsafe { sift_pg_base::guard::opt_slice(changed, n as usize) };
        let has_codes = !self.cfg.mem.is_null();
        let parts = self.parts()?;
        parts.changed = changed;
        parts.nchanged = n;
        Ok(has_codes)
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
        let parts = self.parts()?;
        // SAFETY: the parts are open.
        unsafe { parts.pm.set(pg_try_copy(|| super::super::pairs_rt::object_pairs(parts))??.cast()) };
        Ok(())
    }
    fn probe_pairs(&mut self) -> Result<(), SiftError> {
        let (heap, owner, cfg, read) = (self.heap, self.owner, &*self.cfg, self.read);
        // SAFETY: the heap and the storage relation are open.
        let pairs = unsafe {
            let (heap, owner, snap) = (&*heap, &*owner, read.snap.as_ptr());
            let mut pairs = probe_pairs(heap, owner, cfg, snap, &mut *read.key_map(), read.keys)?;
            if pairs.is_null() {
                pairs = load_pairs(heap, owner, cfg, snap, &mut *read.key_map(), false)?;
            }
            pairs
        };
        self.parts()?.pm.set(pairs.cast());
        Ok(())
    }
    fn key_unmoved(&mut self, key: u32) -> Result<bool, SiftError> {
        let (sc, value) = (&*self.sc, self.read.keys[key as usize]);
        // SAFETY: the handle holds the edits.
        unsafe {
            pg_try_copy(|| {
                let entity = sc.entity();
                let mut root = SiftScopeL2RootC::default();
                let mut edit = SiftScopeEditC::default();
                let root = sift_scope_l2_find(&sc.meta, value, &mut root);
                let kept = ptr::null();
                let (changed, n) = (sc.changed, sc.nchanged);
                sift_scope_overlay_classify(&sc.meta, root.as_ref(), value, entity, changed, kept, n, &mut edit);
                let unmoved = edit.exact && edit.nadded == 0 && edit.nremoved == 0;
                sift_scope_edit_free(&mut edit);
                unmoved
            })
        }
    }
    fn drop_edits(&mut self) -> Result<(), SiftError> {
        self.sc.nchanged = 0;
        self.parts()?.nchanged = 0;
        Ok(())
    }
    fn dirty_keys(&mut self) -> Result<(), SiftError> {
        let (sc, parts) = (&*self.sc, self.p.as_deref_mut().ok_or_else(unopened)?);
        let (pm, edits) = (parts.pm.get().cast(), &raw mut parts.key_edits);
        // SAFETY: `load_edit_pairs` set the pairs of the edited members.
        parts.nkey_edits =
            unsafe { pg_try_copy(|| sift_scope_dirty_fast(&sc.meta, pm, sc.changed, sc.nchanged, edits))? };
        Ok(())
    }
    fn open_overlay(&mut self) -> Result<bool, SiftError> {
        let (plan, meta) = (self.plan, &self.sc.meta);
        let parts = self.p.as_deref_mut().ok_or_else(unopened)?;
        // SAFETY: `open_parts` made the parts and the plan is live.
        unsafe { pg_try_copy(|| sift_f2s_overlay_open(parts, plan, meta)) }
    }
    fn finish(&mut self) -> Result<(), SiftError> {
        let (plan, live) = (self.plan, self.read.request.live);
        let parts = self.parts()?;
        // SAFETY: every earlier step succeeded, so all of the read is set.
        unsafe {
            if let Some(added) = parts.added.get().as_ref() {
                sift_pg_w5b_xs_add_added(added.n.into(), (added.nbufs + added.ncslabs).into());
            }
            if !live {
                pg_try_copy(|| sift_f2s_stored_visibility(parts, plan))?;
            }
            self.mark_dirty()?;
            self.fill_handle()?;
        }
        Ok(())
    }
}
impl Opener<'_, '_> {
    /// Marks the parts whose rows are not all visible and whose filter the summary lacks.
    fn mark_dirty(&mut self) -> Result<(), SiftError> {
        let (flags, null_leaf) = (self.meta().hdr.flags, sift_scope_null_filter_leaf(self.meta()));
        let p = self.parts()?;
        p.meta_dual_excl = flags & SIFT_SMETA_DUAL_EXCL != 0;
        p.meta_excl_covered = flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED) != 0
            && p.excl_leaf >= 0
            && p.excl_leaf == null_leaf;
        p.need_summary_excl = p.excl_leaf >= 0 && !p.meta_excl_covered;
        p.any_dirty = p.need_summary_excl;
        // SAFETY: `s` holds `n` slots.
        for slot in unsafe { sift_pg_base::guard::opt_slice_mut(p.s, p.n.get().max(0) as usize) } {
            let deleted = slot.d.dv_blk != INVALID_BLOCK_NUMBER || slot.unseen.get();
            slot.dirty = !slot.pruned.get() && slot.part_gen != 0 && deleted;
            p.any_dirty |= slot.dirty;
        }
        Ok(())
    }
    unsafe fn fill_handle(&mut self) -> Result<(), SiftError> {
        // SAFETY: the handle, `cfg`, the parts and the store schema are live.
        unsafe {
            let (sc, cfg) = (&mut *self.sc, &*self.cfg);
            let p = self.p.as_deref().ok_or_else(unopened)?;
            sc.rel = self.rel;
            sc.heap = self.heap;
            sc.cx = self.cx;
            sc.ord = self.read.ord;
            sc.snap = self.read.snap.as_ptr();
            sc.max_part_gen = sc.meta.hdr.max_part_gen;
            sc.source = sift_f2s_source(p);
            sc.member_leaf = cfg.member_leaf;
            sc.patched_leaves = p.patched_leaves.get();
            sc.dset_filter_meas = cfg.dset_filter_meas;
            sc.nrings = cfg.nrings;
            let cols = (*self.store.schema).cols;
            let leaves = core::iter::once(cfg.time_leaf).chain(cfg.ring_leaf);
            let nrings = cfg.nrings.max(0) as usize;
            for (col, leaf) in sc.ring_col.iter_mut().zip(leaves).take(nrings) {
                *col = (*cols.add(leaf as usize)).attno.into();
            }
        }
        Ok(())
    }
}
