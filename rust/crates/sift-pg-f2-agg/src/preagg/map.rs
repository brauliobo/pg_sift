use crate::consts::ASRC_MEAS;
use crate::preagg::cells::{sift_agg_preagg_try_meas_acc, view::StoredCell};
use crate::preagg::core::abi::CPartBind;
use crate::preagg::core::views::AggSpecView;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use core::ffi::CStr;
use sift_abi::acc::Acc;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::format::SIFT_PCUBE_LIST;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf::{self, pg_list_free, pg_list_len, pg_list_nth};

pub(crate) fn sift_agg_preagg_bind_map(
    spec: AggSpecView<'_>,
    leaves: &[i32],
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CPartBind,
) -> Result<bool, SiftError> {
    if cd.flags & SIFT_PCUBE_LIST != 0 || !(1..=2).contains(&cd.ndims) {
        return Ok(false);
    }
    let dim = usize::from(cd.ndims - 1);
    if cd.dim_kind[dim] != SIFT_PDIM_DICT32 {
        return Ok(false);
    }
    let mut parent = None;
    unsafe {
        for (j, ac) in spec.calls.iter().enumerate() {
            if ac.kind == SAGG_COUNT_STAR {
                continue;
            }
            let Some(col) = o.columns().get(leaves[j] as usize) else { return Ok(false) };
            let agg = &mut sift_pg_base::guard::opt_slice_mut(pb.agg, j + 1)[j];
            if ac.arg.jmember == 0
                || agg.src != ASRC_MEAS
                || i32::from(col.parent) < 0
                || parent.is_some_and(|p| p != col.parent)
            {
                return Ok(false);
            }
            parent = Some(col.parent);
            let path = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(crate::leaf::ops::preagg_direct::member_path(
                &*core::ptr::from_ref(spec.raw()).cast(),
                i32::from(ac.arg.jmember),
            )?);
            let n = pg_list_len(path.as_ref());
            if n == 0 {
                pg_list_free(path);
                return Ok(false);
            }
            let mut value = leaf::primitives::StrVal::new(pg_list_nth(path.as_ref(), n - 1).as_ptr().cast());
            let result = pg_try(|eb| value.call(eb));
            pg_list_free(path);
            result?;
            agg.member = value.arg0.cast();
        }
        let Some(parent) = parent else { return Ok(false) };
        let Some((_, key)) = o
            .columns()
            .iter()
            .enumerate()
            .find(|(i, d)| d.parent == parent && o.leaf(*i as i32) == i32::from(cd.dim_leaf[dim]))
        else {
            return Ok(false);
        };
        let path = key.path_bytes();
        if path.len() <= 4 || !path.ends_with(b"#key") {
            return Ok(false);
        }
        pb.map_dim = dim as i32;
        Ok(true)
    }
}

pub(crate) enum MapCell {
    Invalid,
    Skip,
    Matched,
}
pub(crate) fn map_cell(
    spec: AggSpecView<'_>,
    pb: &CPartBind,
    cell: StoredCell<'_>,
    out: &mut [Acc],
) -> Result<MapCell, SiftError> {
    if cell.is_null(pb.map_dim) {
        if pb.map_dim == 0 {
            return Ok(MapCell::Invalid);
        }
        crate::abi_readers::map_counts(spec.raw(), cell.row_count, out);
        return Ok(MapCell::Matched);
    }
    let dim = pb.map_dim as usize;
    let Some((data, len)) = crate::common::dict_lookup_str(&pb.dict[dim].d, cell.keys[dim]) else {
        return Ok(MapCell::Invalid);
    };
    unsafe {
        let key = sift_pg_base::guard::opt_slice(data.cast::<u8>(), len as usize);
        let mut matched = false;
        for (j, (call, slot)) in spec.calls.iter().zip(out).enumerate() {
            let agg = &sift_pg_base::guard::opt_slice(pb.agg, j + 1)[j];
            if agg.member.is_null() || CStr::from_ptr(agg.member).to_bytes() != key {
                continue;
            }
            if !sift_agg_preagg_try_meas_acc(call, cell.measure(agg.idx), slot) {
                crate::leaf::ops::sift_pg_map_float_overflow()?;
            }
            matched = true;
        }
        Ok(if matched { MapCell::Matched } else { MapCell::Skip })
    }
}
