//! What a scope keeps, as declared and as its stored summary was built, for a query that decides whether to read it.
use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::cfg::maps::{sift_f2s_maps_of, sift_f2s_supported};
use super::super::cfg::structs::{CF2Store, CScopeCfgFull};
use super::super::dims::rt::sift_f2s_dims_of;
use super::super::list::meas_exec::CSiftScopeListMeasures;
use super::super::list::meas_rt::{sift_f2s_list_value_leaf, sift_f2s_lists_of, sift_f2s_lists_possible};
use super::super::pg::pg_try_copy;
use super::super::scan_storage::base_readiness;
use super::super::state::CSiftScopeListMeasure;
use super::super::storage_api::sift_scope_storage_open;
use super::super::types::{sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end};
use super::CSiftScopeStorage;
use super::layout::{sift_f2_scope_excl_ok, sift_f2s_storage_cfg};
use crate::f2::consts::SIFT_SCOPE_READY;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::f2::scope::common::{SIFT_SDIM_DICT, SIFT_SDIM_INT};
use core::ptr::{self};
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::{HostRel, HostSnap, PgList};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::CColDef;

/// How a scope keeps the values of a dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DimensionKind {
    Int,
    Text,
    Flags,
}

#[derive(Clone, Copy, Debug)]
pub struct TimeLeaf {
    pub leaf: i32,
    /// The units in a day.
    pub unit: i64,
    pub is_date: bool,
}

/// The columns and measures of a scope.
#[derive(Debug)]
pub struct ScopeLayout {
    pub member_leaf: i32,
    pub time: Option<TimeLeaf>,
    /// The leaf and the kind of each dimension, in the order of the cube keys.
    pub dims: Vec<(i32, DimensionKind)>,
    pub lists: Vec<CSiftScopeListMeasure>,
    /// The condition that every row of the scope meets, in the memory context of the reader.
    pub predicate: *mut PgList,
}

impl ScopeLayout {
    /// The leaf of a time column that holds dates.
    pub fn date_leaf(&self) -> Option<i32> {
        self.time.filter(|time| time.is_date).map(|time| time.leaf)
    }
    /// The dimension of a leaf whose values a group can give back, and whether they are text.
    pub fn dim(&self, leaf: i32) -> Option<(usize, bool)> {
        let at = self.dims.iter().position(|(held, kind)| *held == leaf && *kind != DimensionKind::Flags)?;
        Some((at, self.dims[at].1 == DimensionKind::Text))
    }
}

/// Scope `ord` of an index and the relation that stores its summary, open and locked for `'r`.
#[derive(Debug)]
pub struct ScopeSource<'r> {
    storage: CSiftScopeStorage,
    store: &'r CF2Store,
    ord: i32,
}

impl<'r> ScopeSource<'r> {
    /// The scope of `base` whose summary `summaries` stores: `None` for the index itself.
    pub fn of(base: &'r HostRel, summaries: Option<&'r HostRel>, ord: i32) -> Result<Self, SiftError> {
        let (base, summaries) = (base.as_ptr(), summaries.unwrap_or(base).as_ptr());
        let mut store = ptr::null_mut();
        let storage = CSiftScopeStorage::new(base, summaries);
        // SAFETY: the index is open; its store lives with it.
        let store = unsafe {
            sift_pg_f2_store_open(base.cast::<sift_abi::HostRel>().as_ref(), &mut store)?;
            store.cast::<CF2Store>().as_ref()
        };
        Ok(Self { storage, store: store.ok_or_else(|| SiftError::invariant("an index without a store"))?, ord })
    }
    /// The build of the summary that `stored` read last.
    pub const fn generation(&self) -> u64 {
        self.storage.summary_gen
    }
    /// Whether the scope can answer for `snap` and its layout can be read.
    pub fn is_ready(&self, snap: &HostSnap) -> Result<bool, SiftError> {
        let base = self.storage.base;
        // SAFETY: the relation is open and the snapshot live.
        unsafe {
            let readiness = pg_try_copy(|| base_readiness(base, snap.as_ptr()))??;
            Ok(readiness == SIFT_SCOPE_READY
                && (self.storage.summaries != base || pg_try_copy(|| sift_f2s_supported(self.store, self.ord))?))
        }
    }
    fn columns(&self) -> &[CColDef] {
        // SAFETY: an open store has a schema of `ncols` columns.
        unsafe { self.store.schema.as_ref().map_or(&[], |schema| opt_slice(schema.cols, schema.ncols.max(0) as usize)) }
    }
    /// The first leaf of column `attno`; `None` for a column that the index does not have.
    pub fn leaf(&self, attno: i32) -> Option<i32> {
        let known = (1..=self.store.natts).contains(&attno) && !self.store.att_first.is_null();
        // SAFETY: a store has a first leaf for each column, and one more.
        known.then(|| unsafe { *self.store.att_first.add(attno as usize) }).filter(|leaf| *leaf >= 0)
    }
    /// The column of `leaf` when the scope leaves out exactly the rows where it is not null.
    pub fn excludes(&self, leaf: i32) -> Result<Option<i32>, SiftError> {
        let column = usize::try_from(leaf).ok().and_then(|leaf| self.columns().get(leaf));
        let column = column.filter(|column| column.parent < 0 && self.storage.summaries == self.storage.base);
        let Some(attno) = column.map(|column| i32::from(column.attno)) else { return Ok(None) };
        // SAFETY: the relation is open.
        let kept = unsafe { pg_try_copy(|| sift_f2_scope_excl_ok(self.storage.base, self.ord, attno))? };
        Ok(kept.then_some(attno))
    }
    /// The layout that the index declares; `None` when its lists cannot keep the numbers of `leaf`.
    pub fn declared(&self, leaf: i32) -> Result<Option<ScopeLayout>, SiftError> {
        let cfg = self.config()?;
        let of = &*cfg;
        // SAFETY: the store and the configuration are borrowed for the calls.
        let keeps = unsafe {
            pg_try_copy(|| sift_f2s_lists_possible(self.store, of) && sift_f2s_list_value_leaf(self.store, leaf))?
        };
        Ok(keeps.then(|| self.layout(of, Vec::new())))
    }
    /// The layout that the stored summary was built with; `None` without a summary that fits the declaration.
    pub fn stored(&mut self) -> Result<Option<ScopeLayout>, SiftError> {
        let summaries = self.storage.summaries;
        // SAFETY: the relation is open.
        unsafe {
            sift_pg_horizon_vac_begin(summaries)?;
            let layout = self.read_summary();
            sift_pg_horizon_vac_end(summaries);
            layout
        }
    }
    fn read_summary(&mut self) -> Result<Option<ScopeLayout>, SiftError> {
        let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
        // SAFETY: the relations are open, and `meta` is closed once after it was opened.
        unsafe {
            if !pg_try_copy(|| sift_scope_storage_open(&self.storage, self.ord, (&raw mut meta).cast(), 0))? {
                return Ok(None);
            }
            let layout = self.built_layout(&meta);
            pg_try_copy(|| sift_scope_meta_close(&mut meta))?;
            self.storage.summary_gen = meta.hdr.meta_epoch;
            layout
        }
    }
    fn built_layout(&self, meta: &SiftScopeMetaC) -> Result<Option<ScopeLayout>, SiftError> {
        let (mut cfg, store) = (self.config()?, ptr::from_ref(self.store));
        let cfg_ptr = &raw mut *cfg;
        // SAFETY: the store, the configuration and the open summary are borrowed for the calls.
        unsafe {
            let fits = pg_try_copy(|| {
                let fits = sift_f2s_maps_of(&mut *cfg_ptr, self.store, meta) && sift_f2s_lists_of(cfg_ptr, store, meta);
                if fits {
                    sift_f2s_dims_of(&mut *cfg_ptr, self.store, meta);
                }
                fits
            })?;
            let lists = &*(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>();
            Ok(fits.then(|| self.layout(&cfg, lists.entry.iter().take(lists.n.into()).copied().collect())))
        }
    }
    fn config(&self) -> Result<Box<CScopeCfgFull>, SiftError> {
        let mut cfg: Box<CScopeCfgFull> = Box::new(FromZeros::new_zeroed());
        let out = &raw mut *cfg;
        // SAFETY: the relations are open, and `out` is written for the call.
        unsafe { pg_try_copy(|| sift_f2s_storage_cfg(&self.storage, self.store, self.ord, out))? };
        Ok(cfg)
    }
    fn layout(&self, cfg: &CScopeCfgFull, lists: Vec<CSiftScopeListMeasure>) -> ScopeLayout {
        let is_date = |leaf: i32| self.columns().get(leaf as usize).is_some_and(|c| c.r#type == SIFT_COLT_DATE);
        let kind = |kind| match kind {
            SIFT_SDIM_INT => DimensionKind::Int,
            SIFT_SDIM_DICT => DimensionKind::Text,
            _ => DimensionKind::Flags,
        };
        let dims = cfg.dim_leaf.iter().zip(&cfg.dim_desc).take(cfg.shape.ndims.into());
        ScopeLayout {
            member_leaf: cfg.member_leaf,
            time: (cfg.time_leaf >= 0).then(|| TimeLeaf {
                leaf: cfg.time_leaf,
                unit: cfg.time_unit,
                is_date: is_date(cfg.time_leaf),
            }),
            dims: dims.map(|(leaf, desc)| (*leaf, kind(desc.kind))).collect(),
            lists,
            predicate: cfg.predicate.cast_mut().cast(),
        }
    }
}
