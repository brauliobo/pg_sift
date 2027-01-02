use crate::consts::SIFT_PSCOPE_NONE;
use crate::preagg::core::sift_agg_preagg_row_dim;
use crate::preagg::dist::sift_agg_preagg_find_dim_kind;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PREAGG_MAX_DIMS};
use crate::source::table_arms::sift_f2_agg_unit_weights;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftAggSpec;
use sift_pg_agg_plan::plan::scope::scan::sift_agg_scope_weight_str;
use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_scale_acc;
use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_weight_i64;
use sift_pg_base::abi::agg_types::{CSiftAggSpec, CSiftScopeWeights};
use sift_pg_f2_scope::preagg::path::sift_preagg_dimension_kind;
use sift_pg_f2_storage::host::GranuleOffer;
const SIFT_PSCOPE_MEMBERSHIP: u32 = 1;
const SIFT_PSCOPE_MULTIPLICITY: u32 = 2;
pub use sift_pg_f2_scope::shared::CSiftKeyDict;
/// C-ABI mirror of `SiftPreaggGroupHdr` (`src/col/f2/preagg/v2.h`, 144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGroupHdr {
    pub row_count: u64,
    pub dim_null_mask: u16,
    pub flags: u8,
    pub pad: u8,
    pub pad2: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}
pub use sift_pg_f2_scope::shared::CSiftPreaggScopeBind;
const _: () = {
    assert!(size_of::<CSiftKeyDict>() == 48);
    assert!(size_of::<CSiftPreaggGroupHdr>() == 144);
    assert!(size_of::<CSiftPreaggScopeBind>() == 16);
};
pub fn sift_agg_preagg_scope_bind(
    weights: Option<&CSiftScopeWeights>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    raw_leaf: c_int,
) -> Option<CSiftPreaggScopeBind> {
    let Some(weights) = weights else {
        return Some(CSiftPreaggScopeBind { mode: SIFT_PSCOPE_NONE, scope_dim: -1, weights: ptr::null() });
    };
    let sd = o.columns().get(raw_leaf as usize)?;
    if !sift_agg_preagg_row_dim(sd) {
        return None;
    }
    let skind = sift_preagg_dimension_kind(sd);
    if skind != u32::from(SIFT_PDIM_INT64) && skind != u32::from(SIFT_PDIM_DICT32) {
        return None;
    }
    let phys = o.leaf(raw_leaf);
    if phys < 0 {
        return None;
    }
    let scope_dim = sift_agg_preagg_find_dim_kind(cd, phys, skind);
    if scope_dim < 0 {
        return None;
    }
    let unit = sift_f2_agg_unit_weights(weights);
    Some(CSiftPreaggScopeBind {
        mode: if unit { SIFT_PSCOPE_MEMBERSHIP } else { SIFT_PSCOPE_MULTIPLICITY },
        scope_dim,
        weights: ptr::from_ref(weights).cast(),
    })
}
pub extern "C" fn sift_agg_preagg_scope_cell_mult(
    sb: Option<&CSiftPreaggScopeBind>,
    cd: Option<&CSiftPreaggCubeDesc>,
    dicts: Option<&[CSiftKeyDict; SIFT_PREAGG_MAX_DIMS]>,
    grp: Option<&CSiftPreaggGroupHdr>,
) -> u32 {
    let Some(sbr) = sb else {
        return 1;
    };
    if sbr.mode == SIFT_PSCOPE_NONE || sbr.weights.is_null() {
        return 1;
    }
    let (Some(cdr), Some(gr)) = (cd, grp) else {
        return 0;
    };
    let Ok(sd) = usize::try_from(sbr.scope_dim) else {
        return 0;
    };
    if sd >= SIFT_PREAGG_MAX_DIMS || ((gr.dim_null_mask >> sd) & 1) != 0 {
        return 0;
    }
    // SAFETY: `sbr.weights` is non-null and live when `sbr.mode != SIFT_PSCOPE_NONE`.
    let weights = unsafe { &*sbr.weights };
    let w = if cdr.dim_kind[sd] == SIFT_PDIM_DICT32 {
        let Some(dicts) = dicts else {
            return 0;
        };
        let d = &dicts[sd].d;
        let key = gr.keys[sd];
        if key < 0 || (key as u64) >= u64::from(d.n) || d.off.is_null() || d.bytes.is_null() {
            return 0;
        }
        let dict = sift_pg_agg_exec::views::DictView::new(d);
        sift_agg_scope_weight_str(weights, dict.entry(key as usize))
    } else {
        sift_agg_scope_weight_i64(weights, gr.keys[sd])
    };
    if sbr.mode == SIFT_PSCOPE_MEMBERSHIP { u32::from(w > 0) } else { w }
}
pub unsafe extern "C" fn sift_agg_preagg_scope_scale_cell(
    sb: Option<&CSiftPreaggScopeBind>,
    spec: &SiftAggSpec,
    acc: *mut sift_abi::acc::Acc,
    mult: u32,
) -> bool {
    let Some(sbr) = sb else {
        return true;
    };
    if sbr.mode != SIFT_PSCOPE_MULTIPLICITY || mult <= 1 {
        return true;
    }
    unsafe {
        let calls = &(*ptr::from_ref(spec).cast::<CSiftAggSpec>()).calls;
        calls.iter().enumerate().all(|(j, call)| {
            call.kind == sift_abi::agg::SAGG_COUNT_DISTINCT
                || sift_agg_scope_scale_acc(call, &mut sift_pg_base::guard::opt_slice_mut(acc, j + 1)[j], mult)
        })
    }
}
