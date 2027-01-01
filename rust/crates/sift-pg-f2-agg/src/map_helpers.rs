#[cfg(feature = "host-pg")]
use crate::consts::{SIFT_PDIM_DATE_DAY, SIFT_PDIM_MONTH};
#[cfg(feature = "host-pg")]
use crate::map::abi::{CPreaggPart, CSiftPreaggBindLayout};
use crate::preagg::dist::verify::cell_period_start;
use crate::preagg::elem_month;
#[cfg(feature = "host-pg")]
use crate::preagg::elem_month::plan::set_period;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::handles::SiftPart;
#[cfg(feature = "host-pg")]
use sift_f2_agg::abi_consts::SIFT_PDIM_DATE_MONTH;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn set_bits_range(words: &mut [u64], rows: core::ops::Range<usize>) {
    if let Some(last) = rows.end.checked_sub(1).filter(|&l| l >= rows.start) {
        let ((w0, w1), m0, m1) =
            ((rows.start >> 6, last >> 6), !0u64 << (rows.start & 63), !0u64 >> (63 - (last & 63)));
        if w0 == w1 {
            words[w0] |= m0 & m1;
        } else {
            (words[w0] |= m0, words[w0 + 1..w1].fill(u64::MAX), words[w1] |= m1);
        }
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn preagg_day_dim_for_col(col_type: u8) -> u32 {
    if col_type == sift_abi::col::SIFT_COLT_DATE { SIFT_PDIM_DATE_DAY as u32 } else { 0 }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn preagg_is_date_month_dim(dim_kind: u8) -> bool {
    dim_kind == SIFT_PDIM_MONTH || dim_kind == SIFT_PDIM_DATE_MONTH
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_cell_dims_rs(
    mr: &mut crate::map::abi::CMapPreagg<'_>,
    cell: crate::preagg::cells::view::StoredCell<'_>,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut dims = mr.dims & ((1u64 << mr.run.nel().max(0)) - 1);
        while dims != 0 {
            let c = dims.trailing_zeros() as usize;
            dims &= dims - 1;
            if mr.pb.cdim[c] >= 0 {
                let d = mr.pb.cdim[c] as usize;
                if cell.is_null(d as i32) {
                    continue;
                }
                crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                    &mut mr.ev[c],
                    Some(&mr.pb.dict[d]),
                    cell.keys[d],
                    n,
                )?;
                *mr.ev[c].valid_mut_ptr().add((n as usize) >> 6) |= 1u64 << ((n as usize) & 63);
            }
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            let run = mr.run;
            let month = if mr.has_const_month { Some(mr.const_month) } else { cell_period_start(cell, &mr.pb.eb) };
            if let Some(month) = month {
                run.out().put_i64(run.key_slot(mr.month_key_idx), n as usize, month);
            }
        }
        if mr.has_period_row {
            let (dim, pays, lane) = (mr.run.dim(mr.range_dim), &mr.rpay[..mr.run.nkeys()], n as usize);
            set_period(dim, mr.period_row, pays, &mut mr.rvec, lane..lane + 1)?;
        }
        crate::map::dpred::map_dim_cell(mr, cell, n)
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_bin_value_range(
    mr: &mut crate::map::abi::CMapPreagg<'_>,
    cd: &elem_month::CSiftPreaggCubeDesc,
    b: core::ffi::c_int,
    rows: core::ops::Range<usize>,
) -> Result<(), sift_host::SiftError> {
    if b == 5 || rows.is_empty() {
        return Ok(());
    }
    unsafe {
        let (v, cut) = (&mut mr.ev[mr.pb.bcol as usize], cd.bin_cut);
        let bits = if v.ty() == sift_abi::agg::SVEC_F64 {
            match b {
                0 => f64::NEG_INFINITY,
                1 => cut[0],
                2 => cut[0] / 2.0 + cut[1] / 2.0,
                3 => cut[1],
                _ => f64::INFINITY,
            }
            .to_bits()
        } else {
            let (c0, c1) = (cut[0] as i64, cut[1] as i64);
            (match b {
                0 => c0.wrapping_sub(1),
                1 => c0,
                2 => c0.wrapping_add(1),
                3 => c1,
                _ => c1.wrapping_add(1),
            }) as u64
        };
        let mut dst = sift_pg_agg_abi::svec_typed::SvecMut::from_raw(v.ty(), v.data_mut_ptr(), rows.end)?;
        dst.fill_scalars(rows.clone(), || bits)?;
        set_bits_range(sift_pg_base::guard::opt_slice_mut(v.valid_mut_ptr(), rows.end.div_ceil(64)), rows);
        Ok(())
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::two::core::abi_ops::stored_slot as map_stored_slot;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn dim_keys_plain_slot_ok(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    fslot: &[core::ffi::c_int],
    slot: core::ffi::c_int,
    ncols: core::ffi::c_int,
    has_special: bool,
) -> bool {
    if slot < 0 || slot >= ncols || has_special {
        return false;
    }
    unsafe { dim.as_ref() }.is_some_and(|dim| crate::preagg::dist::sift_agg_preagg_dim_keys_ok(dim, fslot, slot))
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn map_preagg_preferred(sr: &sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec) -> u32 {
    if sr.derived_preagg != 0 { sr.derived_preagg } else { sr.derived_list_preagg }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn map_key_bin(
    spec: &sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    key: core::ffi::c_int,
) -> *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggBin {
    let sr = spec;
    for b in 0..(sr.nbins.clamp(0, 32) as usize) {
        if sr.bin[b].key == key {
            return ptr::addr_of!(sr.bin[b]);
        }
    }
    ptr::null()
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn map_date_day_dim(kind: u8) -> bool {
    kind == 1 || kind == 12
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn map_month_dim(kind: u8) -> bool {
    kind == 4 || kind == 13
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn map_any_month_dim(kind: u8) -> bool {
    kind == 4 || kind == 13 || kind == 16
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn map_vatt_is_json(attno: core::ffi::c_int) -> bool {
    attno >= (3 << 13)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn map_vatt_leaf(attno: core::ffi::c_int) -> core::ffi::c_int {
    (attno - (3 << 13)) % 1024
}
#[cfg(feature = "host-pg")]
pub(crate) fn map_bind_same_layout(layout: &CSiftPreaggBindLayout, part: Option<&CPreaggPart>) -> bool {
    layout_cubes(layout) == part.map_or(&[][..], part_cubes)
}
#[cfg(feature = "host-pg")]
pub(crate) fn map_bind_save_layout(layout: &mut CSiftPreaggBindLayout, part: Option<&CPreaggPart>) {
    let cubes = part.map_or(&[][..], part_cubes);
    layout.ncubes = cubes.len() as core::ffi::c_int;
    layout.cube[..cubes.len()].copy_from_slice(cubes);
}
#[cfg(feature = "host-pg")]
pub(crate) fn layout_cubes(layout: &CSiftPreaggBindLayout) -> &[elem_month::CSiftPreaggCubeDesc] {
    &layout.cube[..(layout.ncubes.max(0) as usize).min(layout.cube.len())]
}
#[cfg(feature = "host-pg")]
pub(crate) fn part_cubes(part: &CPreaggPart) -> &[elem_month::CSiftPreaggCubeDesc] {
    &part.cube[..usize::from(part.hdr.ncubes).min(part.cube.len())]
}
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_f2e_pg_read_sec_in_cx(
        rel: *mut sift_abi::HostRel,
        part: *const SiftPart,
        tag: u16,
        cx: *mut sift_abi::HostMemCtx,
        len_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> *mut core::ffi::c_void;
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_ensure_part_exc(
    mr: &mut crate::map::abi::CMapPreagg<'_>,
    o: &sift_pg_f2_storage::host::GranuleOffer<'_>,
) -> Result<(), sift_host::SiftError> {
    use sift_pg_f2_storage::consts::SEC_VARIANT_EXC;
    const VARIANT_EXC_ENTRY_SIZE: usize = 8;
    unsafe {
        if mr.part_exc_loaded {
            return Ok(());
        }
        let mut len = 0u64;
        let exc = crate::common::call_eb(|eb| {
            sift_f2e_pg_read_sec_in_cx(
                o.record().rel,
                o.record().part.cast(),
                SEC_VARIANT_EXC,
                mr.pcx.cast(),
                &mut len,
                eb,
            )
        })?;
        mr.part_preds.exc = exc;
        mr.part_preds.nexc =
            if !exc.is_null() { (len as usize / VARIANT_EXC_ENTRY_SIZE) as core::ffi::c_int } else { 0 };
        mr.part_exc_loaded = true;
        Ok(())
    }
}
