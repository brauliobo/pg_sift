//! Lifetime-bound validated views over external C-ABI structs used across `preagg/` and `source/`.

use super::abi::{CSiftAggPreagg, CSiftDerivedBase, CSiftPreaggStored};
use crate::preagg::live::CLiveGranMap;
use core::ops::{Deref, DerefMut};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::shared_types::CColView;
use sift_pg_f2_storage::host::{CSiftPreaggQual, GranuleOffer};
use sift_pg_f2_storage::storage::abi::granule::CGranuleView;
use sift_pg_f2_storage::storage::l0::delvec::CDvGran;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
use sift_pg_table::types::{CSiftF2Store, CSiftPredSet};

#[repr(transparent)]
pub(crate) struct ValidRef<'a, T: ?Sized>(pub(crate) &'a T);
impl<T: ?Sized> Copy for ValidRef<'_, T> {}
impl<T: ?Sized> Clone for ValidRef<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<'a, T: ?Sized> ValidRef<'a, T> {
    pub(crate) fn new(raw: &'a T) -> Self {
        Self(raw)
    }
    pub(crate) fn raw(self) -> &'a T {
        self.0
    }
}
impl<T: ?Sized> Deref for ValidRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}

#[repr(transparent)]
pub(crate) struct ValidMut<'a, T: ?Sized>(pub(crate) &'a mut T);
impl<'a, T: ?Sized> ValidMut<'a, T> {
    pub(crate) fn new(raw: &'a mut T) -> Self {
        Self(raw)
    }
    pub(crate) fn reborrow(&mut self) -> ValidMut<'_, T> {
        ValidMut(self.0)
    }
    pub(crate) fn as_ref(&self) -> ValidRef<'_, T> {
        ValidRef(self.0)
    }
    pub(crate) fn raw(&mut self) -> &mut T {
        self.0
    }
    pub(crate) fn into_raw(self) -> &'a mut T {
        self.0
    }
}
impl<T: ?Sized> Deref for ValidMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}
impl<T: ?Sized> DerefMut for ValidMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0
    }
}

pub(crate) type StoredView<'a> = ValidRef<'a, CSiftPreaggStored>;
pub(crate) type StoredViewMut<'a> = ValidMut<'a, CSiftPreaggStored>;
pub(crate) type DerivedBaseRef<'a> = ValidRef<'a, CSiftDerivedBase>;
pub(crate) type SourceGranuleView<'a> = ValidRef<'a, CGranuleView>;
pub(crate) type PreaggGranRef<'a> = ValidRef<'a, CPreaggGran>;
pub(crate) type PreaggGranMut<'a> = ValidMut<'a, CPreaggGran>;
pub(crate) type LiveGranMapRef<'a> = ValidRef<'a, CLiveGranMap>;
pub(crate) type DvGranRef<'a> = ValidRef<'a, CDvGran>;
pub(crate) type AggSpecView<'a> = ValidRef<'a, CSiftAggSpec>;
pub(crate) type StoreView<'a> = ValidRef<'a, CSiftF2Store>;
pub(crate) type PredView<'a> = ValidRef<'a, SiftColPred>;
pub(crate) type PredSetView<'a> = ValidMut<'a, CSiftPredSet>;
pub(crate) type ColViewRef<'a> = ValidRef<'a, CColView>;
pub(crate) type QualRef<'a> = ValidRef<'a, CSiftPreaggQual>;

impl<'a> StoredView<'a> {
    pub(crate) fn binding(self) -> DerivedBaseRef<'a> {
        ValidRef(&self.0.binding)
    }
}
impl<'a> LiveGranMapRef<'a> {
    pub(crate) fn from_offer(o: &'a GranuleOffer<'_>) -> Option<Self> {
        o.patch().map(ValidRef)
    }
}
impl<'a> DvGranRef<'a> {
    pub(crate) fn from_offer_dead(o: &'a GranuleOffer<'_>) -> Option<Self> {
        o.dead().map(ValidRef)
    }
}
impl CSiftAggPreagg {
    pub(crate) fn stored_view(&self) -> StoredView<'_> {
        ValidRef(&self.stored)
    }
    pub(crate) fn stored_view_mut(&mut self) -> StoredViewMut<'_> {
        ValidMut(&mut self.stored)
    }
    pub(crate) fn month_stored_view_mut(&mut self) -> StoredViewMut<'_> {
        ValidMut(&mut self.month_stored)
    }
    pub(crate) fn spec_view(&self) -> AggSpecView<'_> {
        ValidRef(unsafe { &*self.spec })
    }
    #[inline]
    pub(crate) fn fcols(&self) -> Option<&crate::preagg::filter::SiftPreaggFcols> {
        unsafe { self.fc.cast::<crate::preagg::filter::SiftPreaggFcols>().as_ref() }
    }
    #[inline]
    pub(crate) fn first_att(&self, att: core::ffi::c_int) -> Option<core::ffi::c_int> {
        (!self.first.is_null() && att >= 0)
            .then(|| unsafe { sift_pg_base::guard::opt_slice(self.first, att as usize + 1)[att as usize] })
    }
}

#[repr(transparent)]
pub(crate) struct LiveGranuleView(CGranuleView);
impl LiveGranuleView {
    pub(crate) fn from_opened(view: CGranuleView) -> Self {
        Self(view)
    }
    pub(crate) fn raw(&self) -> &CGranuleView {
        &self.0
    }
}
