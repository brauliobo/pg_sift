use core::ptr;

use sift_abi::HostRel;
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

use super::{cluster, lend};
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::consts::{SIFT_L0_TO_L1_DIRECT_ROWS, SIFT_TIER_HOT_L0, SIFT_TIER_WARM_L1};
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
use crate::f2::storage::granule::part::write_abi::CPartAdmission;
use crate::f2::storage::granule::part::{SiftR3PartWriteRowsArgs, sift_r3_part_write_rows};
use crate::f2::storage::root::stor::part_io::sift_r3_pf_manifest_new_gen_try;

/// Writes `rows`, of which there is at least one, as a part of level 1 when there are enough of them, else of level 0.
/// `bulk` says whether it goes to the end of the relation; an `admission` decides whether it is written at all.
///
/// # Safety
/// `rel` must be open, `spec` that of its parts and `rows` made for it.
pub(crate) unsafe fn write_l0_part(
    rel: &HostRel,
    part_id: u64,
    spec: &CSiftPartSpec,
    rows: &mut Rows,
    bulk: bool,
    admission: Option<&CPartAdmission>,
) -> Result<CPartDesc, SiftError> {
    let rel = ptr::from_ref(rel).cast_mut();
    let compressed = rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize;
    let (level, tier) = if compressed { (1, SIFT_TIER_WARM_L1) } else { (0, SIFT_TIER_HOT_L0) };
    rows.sort()?;
    cluster(rows, spec, tier, None, true, None)?;
    let mut lent = lend(&*rows, spec)?;
    lent.admission = admission.map_or(ptr::null(), ptr::from_ref).cast();
    let mut part = CPartDesc::new_zeroed();
    // SAFETY: the caller promises an open relation, and the lent rows live until the part is written.
    unsafe {
        lent.bulk_tail = bulk && rows.len() >= sift_f2d_granule_rows() as usize;
        let part_gen = if admission.is_none() { sift_r3_pf_manifest_new_gen_try(&*rel)? } else { 0 };
        sift_r3_part_write_rows(SiftR3PartWriteRowsArgs {
            rel,
            part_id: part_id as u32,
            part_gen,
            level,
            tier,
            rows: ptr::from_ref(&*lent).cast(),
            memory: ptr::null_mut(),
            out: &mut part,
        })?;
    }
    Ok(part)
}
