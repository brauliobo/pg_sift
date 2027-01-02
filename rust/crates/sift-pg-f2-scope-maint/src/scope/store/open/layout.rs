//! The configuration a stored summary was built with and the layout the planner sees of it.
use super::super::cfg::api::{sift_f2s_cfg, sift_f2s_cfg_options_rs};
use super::super::cfg::maps::{
    kept, sift_f2s_bind_maps, sift_f2s_key_order_leaf, sift_f2s_map_cuts_match, sift_f2s_map_reads, sift_f2s_maps_of,
    sift_f2s_maps_possible, sift_f2s_measure_leaf, sift_f2s_nscopes, sift_f2s_plain_leaf, sift_f2s_ring_kind,
    sift_f2s_supported,
};
use super::super::cfg::structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, CScopeOptions, sift_pg_scope_spec_at, sift_pg_store_is_table,
};
use super::super::cow::api::sift_f2_scope_open_ref;
use super::super::dims::lin_rt::dims_layout;
use super::super::dims::rt::sift_f2s_dim_reads;
use super::super::list::cube::sift_rs_f2b_list_cube_layout;
use super::super::list::meas_exec::CSiftScopeListMeasures;
use super::super::list::meas_rt::{sift_f2s_list_reads, sift_f2s_lists_buckets_match, sift_f2s_lists_of};
use super::super::pack_open::sift_f2_scope_ref;
use super::super::pg::{
    pg_try_copy, sift_pg_w4_pair_types, sift_pg_w4_plan_map_put, sift_pg_w4_scope_am_options,
    sift_pg_w4_scope_ready_check,
};
use super::super::pg_leaf::sift_pg_bms_add_member;
use super::super::plan_synopsis::sift_rs_f2b_plan_synopsis_fill_layout;
use super::super::rt::scope_root_at;
use super::super::storage_rt::storage_ref;
use super::super::types::{sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_plan_cache_get};
use super::{CSiftScopeStorage, sift_pg_f2_store_open};
use crate::f2::consts::{SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeMetaC, SiftScopeNeedMaskC, SiftScopeShapeC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::object::sift_scope_dset_filter_meas;
use crate::f2::cube::route_api::object::sift_scope_key_cube_mask;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::f2::scope::common::{
    SIFT_SCOPE_NO_MONTH, SIFT_SDIM_ARR_FLAGS, SIFT_SMETA_DSETS, SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_OPEN_LAZY_TOPK,
};
use crate::host::{sift_f2_store_attr_leaves, sift_plan_scope_map_get};
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pg::fact_table::FactTable;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE};
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{HostRel, PgBitmapset};
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::base_bins_match;
use sift_f2_scope_store::cur_twohop_exec::apply_layout_base_bins;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::zero::FromZeros;
pub(crate) use sift_pg_f2_storage::host::CScopeLayoutFull;
const _: () = {
    assert!(size_of::<CScopeLayoutFull>() == 13216);
    assert!(offset_of!(CScopeLayoutFull, meas_col) == 36);
    assert!(offset_of!(CScopeLayoutFull, meas_path) == 548);
    assert!(offset_of!(CScopeLayoutFull, meas_key) == 1060);
    assert!(offset_of!(CScopeLayoutFull, float_meas) == 9256);
    assert!(offset_of!(CScopeLayoutFull, bin_cut) == 9304);
    assert!(offset_of!(CScopeLayoutFull, meas_scale) == 11352);
    assert!(offset_of!(CScopeLayoutFull, ndims) == 11480);
    assert!(offset_of!(CScopeLayoutFull, nrollups) == 13116);
    assert!(offset_of!(CScopeLayoutFull, nlist_cubes) == 13136);
};
fn open_store(rel: &HostRel) -> &CF2Store {
    let mut store = ptr::null_mut();
    unsafe {
        crate::pg_result(rel.as_ptr(), || sift_pg_f2_store_open(Some(rel), &mut store));
        &*store.cast()
    }
}
crate::scope::store::pg::pg_safe_fns! {
    /// The table of a summary keeps its columns: one of an index is rebuilt with them.
    pub(crate) schema_matches_store(store: &CF2Store, meta: &SiftScopeMetaC) -> bool => { !sift_pg_store_is_table(ptr::from_ref(store).cast()) || meta.hdr.schema_hash == u64::from((*store.schema).hash) };
}
/// The bins of the base measures, `None` when the summary does not record them.
pub(super) fn meta_base_bins(meta: &SiftScopeMetaC) -> Option<&SiftScopeBaseBinsC> {
    // SAFETY: `base_bins` is the storage of a `SiftScopeBaseBinsC`.
    meta.has_base_bins.then(|| unsafe { &*(&raw const meta.base_bins).cast() })
}
/// Shape of the cube of key `key`, `None` when the key has none.
pub(super) fn key_cube_shape(meta: &SiftScopeMetaC, key: u32, need: SiftScopeNeedMaskC) -> Option<SiftScopeShapeC> {
    let mut cube = SiftScopeCubeAccC::default();
    unsafe {
        let root = scope_root_at(meta, key);
        if !sift_scope_key_cube_mask(meta, &*((&raw const root).cast()), SIFT_SCOPE_NO_MONTH, need, &mut cube) {
            return None;
        }
        let shape = cube.shape;
        sift_scube_free(&mut cube);
        Some(shape)
    }
}
fn layout_dim_reads_leaf(store: &CF2Store, l: &CScopeLayoutFull, leaf: i32) -> bool {
    l.dims.iter().take(l.ndims.max(0) as usize).any(|dim| unsafe {
        let dim_leaf = match dim.path {
            path if path > 0 => path - 1,
            _ => *store.att_first.add(dim.col as usize),
        };
        dim_leaf == leaf
            || (dim.kind == SIFT_SDIM_ARR_FLAGS
                && (0..store.ncols).contains(&dim_leaf)
                && i32::from((*(*store.schema).cols.add(dim_leaf as usize)).parent) == leaf)
    })
}
/// Whether a change of `leaf` changes the summary; the dimensions are those of `layout`, or the
/// declared ones without it.
pub(crate) fn sift_f2s_reads_leaf(
    store: &CF2Store,
    sc: &CScopeCfgFull,
    layout: Option<&CScopeLayoutFull>,
    leaf: i32,
) -> bool {
    unsafe {
        let col = (*store.schema).cols.add(leaf as usize);
        let internal = u32::from(SIFT_COLD_DERIVED) | u32::from(SIFT_COLD_SCOPE);
        let reads_dim = || match layout {
            Some(layout) => layout_dim_reads_leaf(store, layout, leaf),
            None => sift_f2s_dim_reads(store, sc, leaf),
        };
        let measured = || {
            sift_f2s_measure_leaf(&*col)
                || sift_f2s_ring_kind(&*col) != 0
                || (sift_f2s_plain_leaf(&*col) && (*col).r#type == SIFT_COLT_BOOL)
        };
        leaf == sc.member_leaf
            || leaf == sc.time_leaf
            || sift_f2s_key_order_leaf(store, leaf)
            || u32::from((*col).flags) & internal != 0
            || sift_f2s_map_reads(store, sc, leaf)
            || sift_f2s_list_reads(store, sc, leaf)
            || reads_dim()
            || (kept(store, sc.spec.as_ref(), leaf) && measured())
    }
}
pub unsafe fn sift_f2_scope_reads_any(rel: *mut HostRel, leaves: *const i16, n: i32) -> bool {
    unsafe {
        let rel = { sift_pg_base::pg::held(rel) };
        let store = open_store(rel);
        let (nscopes, mut plan) = (sift_f2s_nscopes(store), ptr::null::<crate::shared::CPlanSnapshot>());
        if nscopes > 0 {
            {
                crate::pg_result(rel.as_ptr(), || sift_pg_plan_cache_get(Some(rel), &mut plan))
            };
        }
        let leaves = { opt_slice(leaves, n.max(0) as usize) };
        (0..nscopes).any(|ord| {
            if !sift_f2s_supported(store, ord) {
                return true;
            }
            let mut sc = CScopeCfgFull::default();
            sift_f2s_cfg(rel, store, ord, &mut sc);
            let mut layout: CScopeLayoutFull = FromZeros::new_zeroed();
            let stored =
                { sift_f2_scope_ref(plan.as_ref(), ord).is_some() } && sift_f2_scope_layout(rel, ord, &mut layout);
            let layout = stored.then_some(&layout);
            leaves.iter().any(|&leaf| sift_f2s_reads_leaf(store, &sc, layout, leaf.into()))
        })
    }
}
pub fn sift_f2s_pair_types(member: u32, key: u32) -> bool {
    sift_pg_w4_pair_types(member, key)
}
pub unsafe fn sift_f2_scope_keymap(rel: *mut HostRel, ord: i32) -> *mut CSiftKeyMap {
    unsafe {
        let rel = sift_pg_base::pg::held(rel);
        let fact = crate::pg_result_val(Some(rel), || FactTable::of(rel));
        crate::pg_result_val(Some(rel), || {
            super::super::pairs_rt::key_map(fact.as_ptr(), rel.as_ptr(), &*sift_pg_scope_spec_at(rel, ord), false)
        })
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_ready(rel: &HostRel, store: &CF2Store, ord: i32) -> bool => { sift_f2s_supported(store, ord) && (!sift_pg_store_is_table(ptr::from_ref(store).cast()) || crate::pg_result_val(Some(rel), || sift_pg_w4_scope_ready_check(rel, ord))) };
}
/// Sets the rings of the summary: the leaf of the time and up to three more.
pub(crate) fn sift_f2s_cfg_rings_of(cfg: &mut CScopeCfgFull, store: &CF2Store, meta: &SiftScopeMetaC) {
    unsafe {
        cfg.topk = meta.hdr.topk as i32;
        cfg.nrings = if cfg.time_leaf >= 0 { (meta.ntopk_rings as i32).max(1) } else { 0 };
        let mut extra = [0i16; 3];
        if meta.hdr.flags & SIFT_SMETA_MULTI_TOPK != 0 {
            let raw = meta.hdr.reserved[0].to_ne_bytes();
            extra = core::array::from_fn(|q| i16::from_ne_bytes([raw[2 + q * 2], raw[3 + q * 2]]));
        }
        let cols = { (*store.schema).cols };
        for (q, leaf) in extra.into_iter().enumerate().take((cfg.nrings - 1).max(0) as usize) {
            let is_date = { (*cols.add(leaf as usize)).r#type == SIFT_COLT_DATE };
            cfg.ring_leaf[q] = leaf.into();
            cfg.ring_unit[q] = if is_date { USECS_PER_DAY } else { 1 };
        }
    }
}
pub(crate) fn sift_f2s_base_bins_match(base: &CScopeCfgFull, meta: &SiftScopeMetaC) -> bool {
    let (base_mask, n) = (MeasMask { w: base.shape.bin_meas.w }, base.shape.nmeas.into());
    let Some(bins) = meta_base_bins(meta) else {
        return !base_mask.any();
    };
    let mask = MeasMask { w: bins.bin_meas.w };
    base_bins_match(true, mask, &bins.bin_cut, base_mask, &base.bin_cut, n)
}
crate::scope::store::pg::pg_safe_fns! {
    /// Whether the summary holds the bins and cuts of the measures that `declared` asks for.
    pub(crate) cuts_as_declared(declared: &CScopeCfgFull, store: &CF2Store, summary: &SiftScopeMetaC) -> bool => { sift_f2s_base_bins_match(declared, summary) && sift_f2s_map_cuts_match(declared, &*(&raw const summary.map_meas).cast::<CScopeMapMeasures>()) && sift_f2s_lists_buckets_match(store, declared, summary) };
}
/// Completes `cfg`, as declared, with the maps and lists the summary stores; `false` when the summary was built
/// with another layout. The measures bound decide the dataset filter, so it is compared last.
pub(crate) fn bind_summary(cfg: &mut CScopeCfgFull, store: &CF2Store, summary: &SiftScopeMetaC) -> bool {
    unsafe {
        let bound = summary.hdr.schema_hash == u64::from((*store.schema).hash)
            && cuts_as_declared(cfg, store, summary)
            && sift_f2s_maps_of(cfg, store, summary)
            && sift_f2s_lists_of(cfg, store, summary);
        let filter = if cfg.shape.ndsets >= 2 { cfg.dset_filter_meas } else { -1 };
        bound
            && sift_f2s_stored_measures(cfg, summary) == cfg.shape.nmeas
            && (summary.hdr.flags & SIFT_SMETA_DSETS != 0) == (cfg.shape.ndsets > 0)
            && sift_scope_dset_filter_meas(summary) == filter
    }
}
pub extern "C" fn sift_f2_nscopes(rel: Option<&HostRel>) -> i32 {
    rel.map_or(0, |rel| sift_f2s_nscopes(open_store(rel)))
}
pub unsafe extern "C" fn sift_f2_scoped(rel: *mut HostRel) -> bool {
    sift_f2s_nscopes(open_store(unsafe { sift_pg_base::pg::held(rel) })) > 0
}
fn list_meas_end(lists: &CSiftScopeListMeasures) -> u16 {
    let lists = lists.entry.iter().take(usize::from(lists.n));
    let ends = lists.flat_map(|m| {
        let enums = m.enums.iter().take(usize::from(m.nenums)).map(|e| e.slot + 1);
        enums.chain([m.avg_slot + 1, m.cnt_slot + 1])
    });
    ends.max().unwrap_or(0)
}
/// Measures of the summary: the base ones, then those of the maps and of the lists.
pub(crate) fn sift_f2s_stored_measures(sc: &CScopeCfgFull, meta: &SiftScopeMetaC) -> u16 {
    unsafe {
        let lists = &*(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>();
        let maps = &*(&raw const meta.map_meas).cast::<CScopeMapMeasures>();
        if lists.n != 0 {
            return list_meas_end(lists);
        }
        if maps.n != 0 {
            return maps.entry[0].slot + maps.n;
        }
        let keys = if sc.path_meas.any() { meta.hdr.nkeys } else { 0 };
        (0..keys)
            .find_map(|key| key_cube_shape(meta, key, SiftScopeNeedMaskC::default()))
            .map_or(sc.shape.nmeas, |shape| shape.nmeas)
    }
}
pub(crate) fn sift_f2s_storage_cfg_rs(
    storage: &CSiftScopeStorage,
    store: &CF2Store,
    ord: i32,
    cfg: &mut CScopeCfgFull,
) {
    unsafe {
        let base: &HostRel = sift_pg_base::pg::held(storage.base.cast());
        let summaries: &HostRel = sift_pg_base::pg::held(storage.summaries.cast());
        if summaries.as_ptr() == base.as_ptr() {
            return sift_f2s_cfg(base, store, ord, cfg);
        }
        let mut options: CScopeOptions = FromZeros::new_zeroed();
        crate::pg_result(summaries.as_ptr(), || sift_pg_w4_scope_am_options(summaries, &mut options));
        sift_f2s_cfg_options_rs(Some(base), store, ord, &*(&raw const options).cast(), cfg, false);
        cfg.summary = summaries.locator();
        cfg.owner = summaries.as_ptr().cast();
    }
}
pub extern "C" fn sift_f2s_storage_cfg(
    storage: &CSiftScopeStorage,
    store: &CF2Store,
    ord: i32,
    cfg: &mut CScopeCfgFull,
) {
    sift_f2s_storage_cfg_rs(storage, store, ord, cfg);
}
/// The leaf of column `col` when the column has exactly one.
fn single_leaf(store: &CF2Store, col: i32) -> Option<usize> {
    if !(1..=store.natts).contains(&col) || store.att_first.is_null() {
        return None;
    }
    unsafe {
        let leaf = usize::try_from(*store.att_first.add(col as usize)).ok()?;
        (sift_f2_store_attr_leaves(ptr::from_ref(store).cast(), col) == 1).then_some(leaf)
    }
}
pub extern "C" fn sift_f2_scope_ring_eligible(rel: Option<&HostRel>, col: i32) -> bool {
    let Some(rel) = rel else {
        return false;
    };
    let store = open_store(rel);
    single_leaf(store, col).is_some_and(|leaf| sift_f2s_ring_kind(unsafe { &*(*store.schema).cols.add(leaf) }) != 0)
}
pub extern "C" fn sift_f2_scope_excl_ok(rel: Option<&HostRel>, ord: i32, col: i32) -> bool {
    let Some(rel) = rel else {
        return false;
    };
    let store = open_store(rel);
    single_leaf(store, col).is_some_and(|leaf| unsafe {
        let (col, spec) = ((*store.schema).cols.add(leaf), sift_pg_scope_spec_at(rel, ord));
        sift_f2s_plain_leaf(&*col)
            && (*col).store == SIFT_COLS_INT
            && kept(store, spec.cast::<crate::scope::store::cfg::structs::CScopeKeyDecl>().as_ref(), leaf as i32)
    })
}
/// What a stored summary adds to the declared layout.
pub(crate) struct StoredLayout {
    pub(crate) dims: CScopeLayoutFull,
    pub(crate) has_base_bins: bool,
    pub(crate) base_bins: SiftScopeBaseBinsC,
    pub(crate) summary_gen: u64,
    pub(crate) topk: i32,
    pub(crate) rings: *mut PgBitmapset,
}
sift_pg_base::from_zeros!(StoredLayout);
struct LayoutReader<'a> {
    storage: &'a CSiftScopeStorage,
    ord: i32,
    rel: &'a HostRel,
    /// The relation the summary is stored in.
    owner: &'a HostRel,
    store: &'a CF2Store,
    cfg: CScopeCfgFull,
    maps: CScopeMapMeasures,
    stored: StoredLayout,
}
impl LayoutReader<'_> {
    fn separate(&self) -> bool {
        self.owner.as_ptr() != self.rel.as_ptr()
    }
    /// Reads the layout of the summary, from the cheapest place that has it; `false` without one.
    fn read(&mut self) -> Result<bool, SiftError> {
        unsafe {
            if self.separate() && self.read_synopsis()? {
                return Ok(true);
            }
            let (sref, owner_plan) = self.reference()?;
            let Some(sref) = sref else {
                return Ok(false);
            };
            if self.read_plan_cache({ &*owner_plan.cast() }, sref.meta_gen)? {
                return Ok(true);
            }
            let owner = self.owner;
            {
                sift_pg_horizon_vac_begin(owner.as_ptr())?
            };
            let read = { pg_try_copy(|| crate::pg_result_val(Some(owner), || self.read_summary())) };
            {
                sift_pg_horizon_vac_end(owner.as_ptr())
            };
            read
        }
    }
    fn read_synopsis(&mut self) -> Result<bool, SiftError> {
        let store = unsafe { &*ptr::from_ref(self.store).cast::<sift_pg_table::types::CSiftF2Store>() };
        sift_rs_f2b_plan_synopsis_fill_layout(self.rel, self.owner, store, self.cfg.time_leaf, &mut self.stored)
    }
    /// The reference to the summary and the plan of the relation that stores it.
    fn reference(&self) -> Result<(Option<CSiftManifestScopeRef>, *const u8), SiftError> {
        let (mut plan, mut owner_plan) = (ptr::null::<u8>(), ptr::null::<u8>());
        unsafe {
            sift_pg_plan_cache_get(Some(self.rel), &mut plan)?;
            if self.separate() {
                sift_pg_plan_cache_get(Some(self.owner), &mut owner_plan)?;
            } else {
                owner_plan = plan;
            }
            let sref = pg_try_copy(|| {
                storage_ref(self.storage, plan.cast::<crate::shared::CPlanSnapshot>().as_ref(), self.ord)
            })??;
            Ok((sref, owner_plan))
        }
    }
    fn bind_maps(&mut self) {
        {
            if sift_f2s_maps_possible(self.store, &self.cfg) {
                sift_f2s_bind_maps(&mut self.cfg, self.store, &self.maps);
            }
        }
    }
    fn read_plan_cache(&mut self, owner_plan: &sift_pg_sys::pg::Plan, summary_gen: u64) -> Result<bool, SiftError> {
        unsafe {
            let (mut schema_hash, s) = (0, &mut self.stored);
            if !sift_plan_scope_map_get(
                ptr::from_ref(owner_plan).cast(),
                self.ord,
                summary_gen,
                &mut schema_hash,
                (&raw mut self.maps).cast(),
                (&raw mut s.dims).cast(),
                &mut s.has_base_bins,
                (&raw mut s.base_bins).cast(),
            ) {
                return Ok(false);
            }
            let is_table = sift_pg_store_is_table(ptr::from_ref(self.store).cast());
            if is_table && schema_hash != (*self.store.schema).hash {
                self.stored = FromZeros::new_zeroed();
                return Ok(true);
            }
            pg_try_copy(|| self.bind_maps())?;
            if self.separate() {
                self.stored.summary_gen = summary_gen;
                self.stored.topk = self.cfg.topk;
                self.stored.rings = self.stored.dims.ring_cols.cast();
            }
            Ok(true)
        }
    }
    fn read_summary(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let (sref, owner_plan) = self.reference()?;
            let Some(sref) = sref.as_ref() else {
                return Ok(false);
            };
            let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
            sift_f2_scope_open_ref(self.owner, sref, &mut meta, SIFT_SMETA_OPEN_LAZY_TOPK);
            let read = self.read_meta(&meta, sref.meta_gen).and_then(|()| {
                let (s, hash) = (&self.stored, meta.hdr.schema_hash as u32);
                let maps: &CScopeMapMeasures = &*(&raw const meta.map_meas).cast();
                let plan: &sift_pg_sys::pg::Plan = &*owner_plan.cast();
                let bins = Some(&s.base_bins);
                let summary_gen = sref.meta_gen;
                let (has_bins, ord) = (s.has_base_bins, self.ord);
                sift_pg_w4_plan_map_put(plan, ord, summary_gen, hash, maps, &s.dims, has_bins, bins)
            });
            sift_scope_meta_close(&mut meta);
            read.map(|()| true)
        }
    }
    fn read_meta(&mut self, meta: &SiftScopeMetaC, summary_gen: u64) -> Result<(), SiftError> {
        unsafe {
            if !schema_matches_store(self.store, meta) {
                return Ok(());
            }
            self.maps = ptr::read((&raw const meta.map_meas).cast::<CScopeMapMeasures>());
            self.bind_maps();
            let flags = meta.hdr.flags;
            let dims = &mut self.stored.dims;
            dims_layout(self.store, meta, &mut *ptr::from_mut(dims).cast())?;
            dims.has_entity_month = flags & SIFT_SMETA_ENTITY_MONTH != 0 && meta.entity_month.len() > 0;
            dims.entity_month_pages = meta.entity_month.len().div_ceil(sift_abi::pg::BLCKSZ as u64) as u32;
            dims.has_em_day_masks = dims.has_entity_month && flags & SIFT_SMETA_EM_DAY_MASKS != 0;
            dims.has_dsets = flags & SIFT_SMETA_DSETS != 0;
            sift_rs_f2b_list_cube_layout(meta, &mut *ptr::from_mut(dims).cast())?;
            self.stored.has_base_bins = meta.has_base_bins;
            self.stored.base_bins = *(&raw const meta.base_bins).cast::<SiftScopeBaseBinsC>();
            if self.separate() {
                sift_f2s_cfg_rings_of(&mut self.cfg, self.store, meta);
                self.stored.summary_gen = summary_gen;
                self.stored.topk = self.cfg.topk;
                self.add_rings()?;
            }
            Ok(())
        }
    }
    fn add_rings(&mut self) -> Result<(), SiftError> {
        let leaves = core::iter::once(self.cfg.time_leaf).chain(self.cfg.ring_leaf);
        let rings = &mut self.stored.rings;
        for leaf in leaves.take(self.cfg.nrings.max(0) as usize) {
            unsafe {
                let attno = (*(*self.store.schema).cols.add(leaf as usize)).attno;
                sift_pg_bms_add_member(rings, attno.into())?;
            }
        }
        self.stored.dims.ring_cols = (*rings).cast();
        Ok(())
    }
    fn apply_base_bins(&mut self, nmeas: usize) {
        let (shape, s) = (&mut self.cfg.shape, &self.stored);
        let mut mask = MeasMask { w: shape.bin_meas.w };
        let bins = MeasMask { w: s.base_bins.bin_meas.w };
        let (from, to) = (&s.base_bins.bin_cut, &mut self.cfg.bin_cut);
        apply_layout_base_bins(nmeas, s.has_base_bins, bins, from, &mut mask, to);
        shape.bin_meas.w = mask.w;
    }
    fn write(&self, out: &mut CScopeLayoutFull) {
        unsafe {
            let (sc, s) = (&self.cfg, &self.stored);
            let attno = |leaf: i32| i32::from((*(*self.store.schema).cols.add(leaf as usize)).attno);
            *out = CScopeLayoutFull {
                summary_gen: s.summary_gen,
                ring_cols: s.rings.cast(),
                topk: s.topk,
                member_col: attno(sc.member_leaf),
                time_col: if sc.time_leaf >= 0 { attno(sc.time_leaf) } else { 0 },
                has_entity_month: s.dims.has_entity_month,
                entity_month_pages: s.dims.entity_month_pages,
                has_em_day_masks: s.dims.has_em_day_masks,
                has_dsets: s.dims.has_dsets,
                nmeas: sc.shape.nmeas.into(),
                float_meas: MeasMask { w: sc.shape.float_meas.w },
                ndims: s.dims.ndims,
                nrollups: s.dims.nrollups,
                nlist_cubes: s.dims.nlist_cubes,
                dims: s.dims.dims,
                rollups: s.dims.rollups,
                list_cubes: s.dims.list_cubes,
                ..FromZeros::new_zeroed()
            };
            let binned = MeasMask { w: sc.shape.bin_meas.w };
            for (m, &leaf) in sc.meas_leaf.iter().enumerate().take(sc.shape.nmeas.into()) {
                let is_path = sc.path_meas.test(m as u32);
                out.meas_col[m] = attno(leaf);
                out.meas_path[m] = if is_path { leaf + 1 } else { 0 };
                out.meas_scale[m] = (*(*self.store.schema).cols.add(leaf as usize)).scale as i8;
                if binned.test(m as u32) {
                    out.bin_meas.set(m as u32);
                    out.bin_cut[m] = sc.bin_cut[m];
                }
            }
            let nmaps = if sc.map_meas.is_null() { 0 } else { self.maps.n.into() };
            for map in self.maps.entry.iter().take(nmaps) {
                let slot = usize::from(map.slot);
                if map.key[0] == 0 {
                    out.meas_col[slot] = 0;
                    continue;
                }
                out.meas_path[slot] = i32::from(map.val_leaf) + 1;
                out.meas_key[slot] = map.key;
                if map.has_bins != 0 {
                    out.bin_meas.set(map.slot.into());
                    out.bin_cut[slot] = map.bin_cut;
                }
                if map.complete != 0 {
                    out.complete_map_meas.set(map.slot.into());
                }
            }
        }
    }
}
pub(crate) fn sift_f2_scope_layout_storage_rs(
    storage: &CSiftScopeStorage,
    ord: i32,
    out: &mut CScopeLayoutFull,
) -> bool {
    unsafe {
        let rel: &HostRel = { sift_pg_base::pg::held(storage.base.cast()) };
        let owner: &HostRel = { sift_pg_base::pg::held(storage.summaries.cast()) };
        let store = open_store(rel);
        if owner.as_ptr() == rel.as_ptr() && !sift_f2s_supported(store, ord) {
            return false;
        }
        let mut reader = LayoutReader {
            storage,
            ord,
            rel,
            owner,
            store,
            cfg: CScopeCfgFull::default(),
            maps: FromZeros::new_zeroed(),
            stored: FromZeros::new_zeroed(),
        };
        sift_f2s_storage_cfg_rs(storage, store, ord, &mut reader.cfg);
        let declared = reader.cfg.shape.nmeas.into();
        let stored = { crate::pg_result_val(Some(rel), || reader.read()) };
        if stored {
            reader.apply_base_bins(declared);
        } else if owner.as_ptr() != rel.as_ptr() {
            return false;
        }
        reader.write(out);
        true
    }
}
pub unsafe fn sift_f2_scope_layout_storage(
    storage: *const CSiftScopeStorage,
    ord: i32,
    out: *mut CScopeLayoutFull,
) -> bool {
    unsafe { sift_f2_scope_layout_storage_rs(&*storage, ord, &mut *out) }
}
pub(crate) fn sift_f2_scope_layout(rel: &HostRel, ord: i32, out: &mut CScopeLayoutFull) -> bool {
    let storage = CSiftScopeStorage::new(rel, rel);
    sift_f2_scope_layout_storage_rs(&storage, ord, out)
}
