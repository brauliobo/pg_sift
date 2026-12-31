use core::ops::Range;

use sift_alloc::BudgetVec;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::{GranuleBatch, encode_batches};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

use super::lend::{LentRows, lend};
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::consts::SIFT_L0_BATCH_HDR_SIZE;
use crate::f2::storage::abi::granule::{CGranuleIn, CStringInfoData};
use crate::f2::storage::granule::core::sift_colin_slice;
use crate::f2::storage::granule::enc::{sb_append, sb_free, sb_init, sb_zeroed};
use crate::f2::storage::granule::part::sift_r3_rows_granule_len;
use crate::f2::storage::granule::put::{sift_rs_granule_encode, sift_rs_granule_has_wide_str};

/// The rows as slab batches, or `None` when one of them would be too large for any slab.
pub fn slab_batches(rows: &Rows) -> Result<Option<Vec<BudgetVec<u8>>>, SiftError> {
    let spec = CSiftPartSpec { ncols: rows.layout().ncols() as i32, ..CSiftPartSpec::new_zeroed() };
    let mut lent = None;
    encode_batches(rows, |span| {
        if lent.is_none() {
            lent = Some(lend(rows, &spec)?);
        }
        lent.as_ref().map_or(Ok(None), |lent| granule_batch(rows, lent, span))
    })
}

fn granule_batch(rows: &Rows, lent: &LentRows<'_>, span: Range<usize>) -> Result<GranuleBatch, SiftError> {
    let mut room = 0;
    // SAFETY: the lent arrays hold the rows of `span`, which is not empty.
    unsafe {
        sift_r3_rows_granule_len((&raw const **lent).cast(), span.start as i32, &raw mut room)?;
        let end = span.end.min(span.start + room as usize);
        let first = |group: u16| match usize::from(group).checked_sub(1) {
            Some(group) => *lent.cols[group].eoff.add(span.start) as i32,
            None => span.start as i32,
        };
        let cols: Vec<_> = lent.cols.iter().map(|col| sift_colin_slice(col, first(col.group1))).collect();
        let granule = CGranuleIn {
            nrows: (end - span.start) as i32,
            ncols: cols.len() as i32,
            tid: rows.tids()[span.start..].as_ptr(),
            cols: cols.as_ptr(),
            ..CGranuleIn::new_zeroed()
        };
        let mut is_wide = false;
        sift_rs_granule_has_wide_str(&granule, &mut is_wide)?;
        if is_wide {
            return Ok(None);
        }
        let mut buf = sb_zeroed();
        sb_init(&mut buf)?;
        let batch = encode(&mut buf, &granule).and_then(|()| {
            let bytes = opt_slice(buf.data.cast::<u8>(), buf.len as usize);
            Ok(BudgetVec::collect(rows.budget(), bytes.len(), bytes.iter().copied())?)
        });
        sb_free(&mut buf);
        Ok(Some((end, batch?)))
    }
}

/// Writes the granule after room for the header of its batch.
fn encode(to: &mut CStringInfoData, granule: &CGranuleIn) -> Result<(), SiftError> {
    sb_append(to, &[0; SIFT_L0_BATCH_HDR_SIZE])?;
    let mut desc = CGranuleDesc::default();
    // SAFETY: the arrays of `granule` hold its rows.
    unsafe { sift_pg_base::host_result!(sift_rs_granule_encode(to, granule, &mut desc)) }
}
