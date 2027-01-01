//! What an open scope holds for one key, read into cubes that free themselves.
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::cube::extrema::shape_bin_ord;
use crate::f2::scope::common::{ScopeRecView, check_interrupts_rs, ci128_to_i128, scope_rec_size, scope_rec_view};
use crate::f2::scope::exec::dimensions::sift_f2_scope_select_dim;
use crate::f2::scope::exec::run::abi::{DIST_FALLBACK_MAX_MEMBERS, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::scope::exec::run::cube::OwnedCube;
use crate::f2::scope::exec::run::dim_fetch::read_cube;
use crate::f2::scope::exec::run::exec::mm_test;
use crate::f2::scope::exec::run::pg::{
    pg_pfree, scope_dict_find, scope_dict_get_raw, scope_entity_month_cube, scope_l2_find, scube_dset_ids,
};
use crate::f2::scope::exec::run::time_member::key_months;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{SiftScopeDimC, SiftScopeLeafAggC, SiftScopeShapeC};
use core::ptr;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};

/// A cube in a memory context that is neither reset nor deleted for `'m`.
pub(crate) struct ScopeCube<'m> {
    raw: OwnedCube,
    cx: McxtRef<'m>,
}

impl<'m> ScopeCube<'m> {
    pub(crate) fn shape(&self) -> &SiftScopeShapeC {
        &self.raw.shape
    }
    pub(crate) fn rows(&self) -> u64 {
        self.raw.row_count
    }
    /// The aggregates of the measures over all rows.
    pub(crate) fn leaves(&self) -> &[SiftScopeLeafAggC] {
        // SAFETY: a filled cube holds one leaf for each measure of its shape, or none at all.
        unsafe { opt_slice(self.raw.leaf, usize::from(self.raw.shape.nmeas)) }
    }
    /// The number of members in distinct set `d`; `None` when the set was dropped for its size.
    pub(crate) fn member_count(&self, d: usize) -> Option<u32> {
        // SAFETY: a set of a filled cube is null or lives as long as the cube.
        let set = unsafe { self.raw.dset.get(d).filter(|_| d < usize::from(self.raw.shape.ndsets))?.as_ref() };
        set.map_or(Some(0), |set| (!set.overflow).then_some(set.n))
    }
    /// The members of distinct set `d`, in order.
    pub(crate) fn members(&mut self, d: usize) -> &[i64] {
        assert!(d < usize::from(self.raw.shape.ndsets), "distinct set {d} of a scope cube");
        let mut n = 0;
        // SAFETY: the exclusive borrow lets the set be put in order in place; it then holds `n` members.
        unsafe {
            let ids = scube_dset_ids(self.raw.raw_mut(), d as u32, &mut n);
            opt_slice(ids, n as usize)
        }
    }
    pub(crate) fn merge(&mut self, other: &Self) -> Result<(), SiftError> {
        self.cx.switch(|| self.raw.merge(&other.raw))
    }
    /// The smallest stored grouping that has every dimension of `dims`.
    pub(crate) fn level(&self, dims: u32) -> Option<DimLevel<'_>> {
        let (dim, nk, _, slots) = sift_f2_scope_select_dim(&self.raw, -1, dims)?;
        Some(DimLevel { shape: &self.raw.shape, dim, nk, slots })
    }
}

/// The groups of a cube over some of its dimensions.
pub(crate) struct DimLevel<'c> {
    shape: &'c SiftScopeShapeC,
    dim: &'c SiftScopeDimC,
    nk: u32,
    slots: [i32; SIFT_SCOPE_DIMS_CAP],
}

/// The aggregates of one measure in a group.
#[derive(Copy, Clone)]
pub(crate) struct GroupMeasure {
    pub(crate) nonnull: u64,
    pub(crate) sum: i128,
    pub(crate) sum_f: f64,
    pub(crate) minmax: Option<(i64, i64)>,
}

impl<'c> DimLevel<'c> {
    pub(crate) fn len(&self) -> usize {
        self.dim.ngroups as usize
    }
    /// Where the value of each dimension is in the keys of a group; negative when it is not kept.
    pub(crate) fn slots(&self) -> &[i32; SIFT_SCOPE_DIMS_CAP] {
        &self.slots
    }
    pub(crate) fn groups(&self) -> impl Iterator<Item = LevelGroup<'c>> + use<'c> {
        let (shape, nk, groups) = (self.shape, self.nk, self.dim.groups.cast::<u8>());
        let size = scope_rec_size(shape, nk);
        // SAFETY: the grouping holds `ngroups` records of this size, which live as long as the cube.
        (0..self.len()).map(move |i| unsafe {
            let rec = scope_rec_view(shape, groups.add(i * size), nk);
            LevelGroup { shape, rec, keys: opt_slice(rec.keys, nk as usize) }
        })
    }
}

pub(crate) struct LevelGroup<'c> {
    shape: &'c SiftScopeShapeC,
    rec: ScopeRecView,
    pub(crate) keys: &'c [i64],
}

impl LevelGroup<'_> {
    pub(crate) fn rows(&self) -> u64 {
        self.rec.cnt
    }
    pub(crate) fn measure(&self, slot: usize) -> GroupMeasure {
        assert!(slot < usize::from(self.shape.nmeas), "measure {slot} of a scope group");
        // SAFETY: a record holds a value, and with `minmax` a range, for each measure of the shape.
        unsafe {
            let m = &*self.rec.gm.add(slot);
            let minmax = self.shape.minmax.then(|| &*self.rec.ge.add(slot)).map(|ext| (ext.min, ext.max));
            GroupMeasure { nonnull: m.nn, sum: ci128_to_i128(m.val.sum), sum_f: m.val.sum_f, minmax }
        }
    }
    /// The bin counts of a measure; `None` when the shape keeps none for it.
    pub(crate) fn bins(&self, slot: usize) -> Option<[u64; 5]> {
        let slot = slot as u32;
        // SAFETY: a record holds the bins of each measure that the shape names for them, in order.
        (self.shape.dim_bins && mm_test(self.shape.bin_meas, slot))
            .then(|| unsafe { (*self.rec.gb.add(shape_bin_ord(self.shape, slot) as usize)).bin_n })
    }
}

/// The text of a code in the dictionary of the summary.
pub(crate) fn scope_text(scope: &ScopeHandle, code: u32) -> Result<Option<Vec<u8>>, SiftError> {
    // SAFETY: the summary is open; the text found is copied before it is freed.
    unsafe {
        let Some((text, len, owned)) = scope_dict_get_raw(scope.meta(), code)? else { return Ok(None) };
        let text = opt_slice(text.cast(), len as usize).to_vec();
        pg_pfree(owned);
        Ok(Some(text))
    }
}

/// A key of an open scope.
pub(crate) struct OpenKey<'s> {
    scope: &'s ScopeHandle,
    key: i64,
    root: Option<SiftScopeL2RootC>,
}

pub(crate) enum KeyCube<'m> {
    /// The summary does not hold the answer.
    Inexact,
    Empty,
    Cube(ScopeCube<'m>),
}

impl<'s> OpenKey<'s> {
    pub(crate) fn find(scope: &'s ScopeHandle, key: i64) -> Result<Self, SiftError> {
        let mut found = SiftScopeL2RootC::default();
        // SAFETY: a root found is the scratch one or belongs to the open summary.
        let root = unsafe { scope_l2_find(scope.meta(), key, &mut found)?.as_ref().copied() };
        Ok(Self { scope, key, root })
    }
    fn root(&self) -> *const SiftScopeL2RootC {
        self.root.as_ref().map_or(ptr::null(), ptr::from_ref)
    }
    /// The months that have rows, in order; `None` when the summary cannot tell.
    pub(crate) fn months(&self, needs: &CSiftScopeQueryNeeds) -> Result<Option<Vec<i32>>, SiftError> {
        let mut inexact = false;
        // SAFETY: the root is null or that of the key in the open scope.
        let months = unsafe { key_months(self.scope, self.root(), self.key, needs, None, &mut inexact)? };
        Ok((!inexact).then_some(months))
    }
    /// The rows of the key in `window`.
    pub(crate) fn cube<'m>(
        &self,
        cx: McxtRef<'m>,
        needs: &CSiftScopeQueryNeeds,
        window: &ScopeMonthWindowC,
    ) -> Result<KeyCube<'m>, SiftError> {
        let mut inexact = false;
        // SAFETY: the root is null or that of the key in the open scope.
        let cube =
            cx.switch(|| unsafe { read_cube(self.scope, self.root(), self.key, *needs, window, &mut inexact) })?;
        Ok(match cube {
            _ if inexact => KeyCube::Inexact,
            Some(raw) => KeyCube::Cube(ScopeCube { raw, cx }),
            None => KeyCube::Empty,
        })
    }
    /// The code of a text in the dictionary of the summary.
    pub(crate) fn code_of(&self, text: &[u8]) -> Result<Option<i64>, SiftError> {
        // SAFETY: the summary is open and the text is borrowed for the call.
        let code = unsafe { scope_dict_find(self.scope.meta(), text.as_ptr().cast(), text.len() as u32)? };
        Ok((code >= 0).then_some(code))
    }
    /// Whether the months of each member of `cube` are stored and hold every live row.
    pub(crate) fn has_member_months(&self, cube: &ScopeCube<'_>) -> bool {
        let meta = self.scope.meta();
        self.scope.changed().is_empty()
            && meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH != 0
            && meta.entity_month.len() != 0
            && !self.scope.any_dirty()
            && !self.scope.has_added()
            && cube.member_count(0).is_some_and(|n| (1..=DIST_FALLBACK_MAX_MEMBERS).contains(&n))
    }
    /// The measure whose rows alone fill the second distinct set.
    pub(crate) fn filtered_measure(&self) -> Option<usize> {
        usize::try_from(self.scope.dset_filter_meas()).ok()
    }
    /// The rows of one member in the months from `first` to `last`, in the shape asked for.
    pub(crate) fn member_cube<'m>(
        &self,
        cx: McxtRef<'m>,
        member: i64,
        (first, last): (i32, i32),
        excluded: bool,
        shape: &SiftScopeShapeC,
    ) -> Result<Option<ScopeCube<'m>>, SiftError> {
        check_interrupts_rs()?;
        let mut raw = OwnedCube::default();
        // SAFETY: the summary is that of the open scope, and the reader fills an empty cube.
        let found = cx.switch(|| unsafe {
            scope_entity_month_cube(self.scope.meta(), member, first, last, true, excluded, *shape, raw.raw_mut())
        })?;
        Ok(found.then_some(ScopeCube { raw, cx }))
    }
}
