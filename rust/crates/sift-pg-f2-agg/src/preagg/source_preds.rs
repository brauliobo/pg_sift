pub(crate) use crate::leaf::ops::sift_f2e_pg_bms_is_member;
use crate::preagg::elem::preds::sift_agg_preagg_pred_on_dim;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::source::pred::CSiftPredSet;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PCUBE_KIND;
use sift_pg_base::abi::sift_types::SiftColDef;
pub use sift_pg_f2_scope::shared::CSiftPreaggBindLayout;
use sift_pg_f2_storage::host::GranuleOffer;
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, ZoneVerdict, sift_f2_zone_verdict};
/// Whether a stored aggregate can answer the filters of a plan.
#[derive(Copy, Clone, Debug)]
pub(crate) struct PlanPredQuery<'a> {
    pub(crate) offer: Option<&'a GranuleOffer<'a>>,
    /// The columns when there is no offer.
    pub(crate) columns: &'a [SiftColDef],
    pub(crate) preds: &'a [SiftColPred],
    pub(crate) implied: *const sift_abi::PgBitmapset,
    pub(crate) psets: *mut CSiftPredSet,
    pub(crate) want_kind: Option<u8>,
    pub(crate) reject_all_uncovered_without_zones: bool,
}

impl PlanPredQuery<'_> {
    /// Whether the scan offers what it found out about these very filters.
    fn is_offered(&self, o: &GranuleOffer<'_>, k: usize) -> bool {
        ptr::eq(o.preds().as_ptr(), self.preds.as_ptr()) && k < o.preds().len()
    }

    /// Whether the zone maps may still decide filter `k`, which no dimension of the cube holds.
    fn zones_decide(&self, o: &GranuleOffer<'_>, k: usize, def: &SiftColDef) -> bool {
        unsafe {
            if !self.is_offered(o, k) {
                return o.gd().is_some();
            }
            if o.is_decided(k) {
                return true;
            }
            let (Some(gd), zone) = (o.gd(), o.zones().get(k)) else {
                return false;
            };
            let excepted = o.exceptions().get(k).copied().unwrap_or(false);
            let pset = if self.psets.is_null() {
                (o.pred_set(k)).map_or(core::ptr::null_mut(), core::ptr::from_mut)
            } else {
                sift_pg_base::guard::opt_slice_mut(self.psets, self.preds.len())
                    .get_mut(k)
                    .map_or(core::ptr::null_mut(), core::ptr::from_mut)
            };
            match zone {
                None => true,
                Some(None) => false,
                // SAFETY: the set is null or that of filter `k`.
                Some(Some(z)) => {
                    sift_f2_zone_verdict(def, &self.preds[k], *z, u32::from(gd.nrows), excepted, pset.cast())
                        == ZoneVerdict::ZAll
                }
            }
        }
    }

    fn cube_holds(&self, cd: &CSiftPreaggCubeDesc, k: usize, def: &SiftColDef) -> bool {
        let p = &self.preds[k];
        let phys = self.offer.map_or(p.col, |o| o.leaf(p.col));
        cd.dim_leaf.iter().zip(&cd.dim_kind).take(usize::from(cd.ndims)).any(|(&leaf, &kind)| {
            // SAFETY: both are references.
            c_int::from(leaf) == phys
                && sift_agg_preagg_pred_on_dim(def, crate::preagg::core::views::PredView::new(p), u32::from(kind))
        })
    }

    /// How many filters `cd` does not hold itself, or `None` when it cannot answer one of them.
    fn uncovered(&self, cd: &CSiftPreaggCubeDesc) -> Option<usize> {
        let columns = self.offer.map_or(self.columns, |o| o.columns());
        let mut uncovered = 0;
        for (k, p) in self.preds.iter().enumerate() {
            // SAFETY: the set of implied filters is null or valid.
            if unsafe { sift_f2e_pg_bms_is_member(k as c_int, self.implied) } {
                continue;
            }
            let def = columns.get(usize::try_from(p.col).ok()?)?;
            if !self.cube_holds(cd, k, def) {
                self.offer.filter(|o| self.zones_decide(o, k, def))?;
                uncovered += 1;
            }
        }
        Some(uncovered)
    }

    pub(crate) fn answers(&self, cd: &CSiftPreaggCubeDesc) -> bool {
        if self.want_kind.is_some_and(|kind| (cd.flags & SIFT_PCUBE_KIND) != kind) {
            return false;
        }
        if self.preds.is_empty() || self.offer.is_some_and(|o| o.rows_pass()) {
            return true;
        }
        let looked = self.offer.is_some_and(|o| {
            o.preds().len() == self.preds.len()
                && (!o.decided().is_empty() || (!o.zones().is_empty() && self.is_offered(o, 0) && o.gd().is_some()))
        });
        self.uncovered(cd).is_some_and(|n| looked || !self.reject_all_uncovered_without_zones || n < self.preds.len())
    }
}
