use sift_abi::acc::Acc;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::handles::SiftPart;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_f2_storage::consts::SEC_ZONES;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::base::CPartHeaderData;
use sift_pg_f2_storage::storage::abi::{PartSection, PartViewRef, SiftZone};
#[inline]
pub(crate) fn part_hdr_dims(hdr: &CPartHeaderData) -> (u32, u32) {
    (hdr.ncols as u32, hdr.ngranules)
}
#[inline]
pub(crate) fn time_bound_zone_safe(
    safe_type: u32,
    safe_allow_inf: bool,
    safe_lo: i64,
    safe_hi: i64,
    zmin: i64,
    zmax: i64,
) -> bool {
    sift_plan_ir::agg2_time_bounds::time_bound_zone_safe(safe_type, true, safe_allow_inf, safe_lo, safe_hi, zmin, zmax)
}
#[inline]
pub(crate) const fn partentry_l0_blk(e: &sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry) -> u32 {
    if (e.flags & sift_f2_manifest::SIFT_PARTENTRY_TAIL_BACKED) != 0 { e.pend_del_blk } else { e.l0_slab_blk }
}
unsafe extern "C" {
    pub(crate) fn sift_f2e_pg_part_read_sec(
        rel: *mut HostRel,
        part: *const SiftPart,
        zs: *const CSiftSecDirEntry,
        off: u64,
        len: u64,
        dst: *mut u8,
        err: *mut SiftErrBuf,
    ) -> bool;
}
pub(crate) fn zone_section(part: PartViewRef<'_>) -> Option<PartSection<'_>> {
    let section = part.section(SEC_ZONES)?;
    let bytes = u64::from(part.ncols()) * u64::from(part.ngranules()) * size_of::<SiftZone>() as u64;
    (section.entry().len == bytes).then_some(section)
}
pub(crate) fn read_zone_at(
    rel: &HostRel,
    section: PartSection<'_>,
    leaf: i32,
    g: u32,
) -> Result<Option<SiftZone>, SiftError> {
    let part = section.part();
    if leaf as u32 >= u32::from(part.ncols()) || g >= part.ngranules() {
        return Ok(None);
    }
    let off = (u64::from(leaf as u32) * u64::from(part.ngranules()) + u64::from(g)) * size_of::<SiftZone>() as u64;
    let mut raw = [0u8; size_of::<SiftZone>()];
    section.read_at(rel, off, &mut raw)?;
    Ok(Some(SiftZone {
        min_bits: sift_abi::bytes::u64_at(&raw, 0),
        max_bits: sift_abi::bytes::u64_at(&raw, 8),
        nnull: sift_abi::bytes::u32_at(&raw, 16),
        flags: sift_abi::bytes::u32_at(&raw, 20),
    }))
}
pub(crate) fn residual_has_zones_sec(or: &GranuleOffer<'_>) -> bool {
    core::ptr::NonNull::new((or.record().part).cast_mut())
        .map(sift_pg_col::host::types::OpenPart::from_non_null)
        .map(PartViewRef::from)
        .and_then(zone_section)
        .is_some()
}
#[inline]
pub(crate) fn plain_aggregate(s: &CSiftAggSpec) -> bool {
    !s.calls.is_empty()
        && s.vqual.is_null()
        && s.keys.is_empty()
        && s.sets.is_empty()
        && s.nbins == 0
        && s.nfilters == 0
        && s.nderive == 0
        && !s.affine
        && s.ext.is_null()
}
#[inline]
pub(crate) fn map_counts(spec: &CSiftAggSpec, rows: u64, acc: &mut [Acc]) {
    for (call, out) in spec.calls.iter().zip(acc) {
        if call.kind == sift_abi::agg::SAGG_COUNT_STAR {
            out.n = rows as i64;
        }
    }
}
#[inline]
pub(crate) fn star_gather_col(
    dim: &CSiftStarDim,
    slot: i32,
    rows: &[u32],
    data: sift_pg_agg_abi::svec_typed::SvecMut<'_>,
    valid: &mut [u64; sift_vec::VEC_WORDS],
) -> Result<(), SiftError> {
    use sift_pg_agg_abi::svec_typed::SvecMut;
    use sift_pg_agg_plan::plan::star::probe::{sift_star_gather_bits, sift_star_gather_str};
    valid.fill(0);
    unsafe {
        match data {
            SvecMut::StrView(out) => sift_star_gather_str(
                dim,
                slot,
                rows,
                sift_pg_base::guard::opt_slice_mut(out.as_mut_ptr().cast(), out.len()),
                valid,
            ),
            SvecMut::I64(out) => sift_star_gather_bits(
                dim,
                slot,
                rows,
                sift_pg_base::guard::opt_slice_mut(out.as_mut_ptr().cast(), out.len()),
                valid,
            ),
            _ => return Err(SiftError::invariant("invalid star gather output type")),
        }
    }
    Ok(())
}
