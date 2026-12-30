use crate::abi_readers::{part_hdr_dims, read_zone_at};
use crate::preagg::elem_month;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::handles::SiftPart;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn preagg_day_dim_for_col(col_type: u8) -> u32 {
    use sift_abi::col::{SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ};
    const PDIM_DATE_DAY: u32 = 12;
    const PDIM_TS_DAY: u32 = 15;
    if col_type == SIFT_COLT_DATE {
        PDIM_DATE_DAY
    } else if col_type == SIFT_COLT_TIMESTAMP || col_type == SIFT_COLT_TIMESTAMPTZ {
        PDIM_TS_DAY
    } else {
        0
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn preagg_is_month_dim_for_col(dk: u8, col_type: u8) -> bool {
    use sift_abi::col::{SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ};
    const PDIM_MONTH: u8 = 4;
    const PDIM_DATE_MONTH: u8 = 13;
    const PDIM_TS_MONTH: u8 = 16;
    if col_type == SIFT_COLT_DATE {
        dk == PDIM_MONTH || dk == PDIM_DATE_MONTH
    } else if col_type == SIFT_COLT_TIMESTAMP || col_type == SIFT_COLT_TIMESTAMPTZ {
        dk == PDIM_TS_MONTH
    } else {
        dk == PDIM_MONTH || dk == PDIM_DATE_MONTH || dk == PDIM_TS_MONTH
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn star_dense_row(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    key: i64,
) -> u32 {
    unsafe {
        let d = &*dim;
        let s = (key as u64).wrapping_sub(d.dbase as u64);
        if s < u64::from(d.dcap)
            && !d.dhas.is_null()
            && ((*d.dhas.add((s >> 6) as usize) >> (s & 63)) & 1) != 0
        {
            (s as u32) + 1
        } else {
            0
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_cell_dims_rs(
    m: *mut crate::map::abi::CMapPreagg,
    grp: *const crate::preagg::scope::CSiftPreaggGroupHdr,
    n: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mr = &mut *m;
        let gr = &*grp;
        let mut dims = mr.dims & ((1u64 << (*mr.u).nel.max(0)) - 1);
        while dims != 0 {
            let c = dims.trailing_zeros() as usize;
            dims &= dims - 1;
            if mr.pb.cdim[c] >= 0 {
                let d = mr.pb.cdim[c] as usize;
                if ((gr.dim_null_mask >> d) & 1) != 0 {
                    continue;
                }
                let put = crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                    &mut mr.ev[c],
                    &mr.pb.dict[d],
                    gr.keys[d],
                    n,
                );
                if crate::common::result_to_status(err, put) != sift_abi::SiftStatus::Ok {
                    return;
                }
                *mr.ev[c].valid.add((n as usize) >> 6) |= 1u64 << ((n as usize) & 63);
            }
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            let slot = *(*(*mr.u).pipe).key_slot.add(mr.month_key_idx as usize) as usize;
            let cd = mr
                .pb
                .pp
                .add(40)
                .cast::<elem_month::CSiftPreaggCubeDesc>()
                .add(mr.pb.cube as usize);
            crate::preagg::dist::verify::sift_agg_preagg_month_vec_put(
                *(*mr.u).em.out_data.add(slot).cast(),
                *(*mr.u).em.out_valid.add(slot),
                false,
                cd,
                ptr::addr_of!(mr.pb.eb).cast(),
                mr.has_const_month,
                mr.const_month,
                grp,
                n,
            );
        }
        if mr.has_period_row {
            let rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
            let put = crate::preagg::elem_month::plan::sift_agg_preagg_range_set_period_row(
                rdim,
                mr.period_row,
                mr.rpay.as_ptr(),
                (*mr.spec).nkeys,
                mr.rvec.as_mut_ptr(),
                mr.rvalid.as_mut_ptr(),
                n,
            );
            if crate::common::result_to_status(err, put) != sift_abi::SiftStatus::Ok {
                return;
            }
        }
        crate::source::qual_dim::sift_r3_rs_map_dim_cell(m.cast(), grp.cast(), n, err);
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_bin_value_rs(
    m: *mut crate::map::abi::CMapPreagg,
    cd: *const elem_month::CSiftPreaggCubeDesc,
    b: core::ffi::c_int,
    n: u32,
) {
    use sift_abi::agg::SVEC_F64;
    if b == 5 {
        return;
    }
    unsafe {
        let mr = &mut *m;
        let v = &mut mr.ev[mr.pb.bcol as usize];
        let cut = (*cd).bin_cut;
        if v.r#type == SVEC_F64 {
            let val = match b {
                0 => f64::NEG_INFINITY,
                1 => cut[0],
                2 => cut[0] / 2.0 + cut[1] / 2.0,
                3 => cut[1],
                _ => f64::INFINITY,
            };
            core::ptr::write_unaligned(v.data.cast::<f64>().add(n as usize), val);
        } else {
            let c0 = cut[0] as i64;
            let c1 = cut[1] as i64;
            let val = match b {
                0 => c0.wrapping_sub(1),
                1 => c0,
                2 => c0.wrapping_add(1),
                3 => c1,
                _ => c1.wrapping_add(1),
            };
            core::ptr::write_unaligned(v.data.cast::<i64>().add(n as usize), val);
        }
        *v.valid.add((n as usize) >> 6) |= 1u64 << ((n as usize) & 63);
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_offer_int_zone_at(
    m: *mut crate::map::abi::CMapPreagg,
    o: *const elem_month::CSiftF2GranOffer,
    phys: core::ffi::c_int,
    g: u32,
    out: &mut sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone,
) -> bool {
    use sift_pg_f2_storage::consts::{SEC_ZONES, SIFT_SEC_FLAG_INLINE};
    const MAP_LDIM_ZONES_MAX_BYTES: u64 = 64 * 1024;
    if o.is_null() || phys < 0 {
        return false;
    }
    unsafe {
        let or = &*o;
        if or.part.is_null() || or.gd.is_null() {
            return false;
        }
        let (_ncols, ng) = part_hdr_dims(or.part.cast());
        if g >= ng {
            return false;
        }
        let mr = &mut *m;
        let mut slot = -1isize;
        for i in 0..mr.zone_cache.len() {
            if mr.zone_cache_loaded[i] && mr.zone_cache_leaf[i] == phys {
                if mr.zone_cache[i].is_null() {
                    return false;
                }
                let zv = *mr.zone_cache[i].add(g as usize);
                *out = zv;
                return (zv.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT))
                    == 0;
            } else if !mr.zone_cache_loaded[i] && slot < 0 {
                slot = i as isize;
            }
        }
        let zs =
            sift_pg_f2_storage::storage::part::base::read::sift_part_section(or.part, SEC_ZONES);
        if zs.is_null() {
            return false;
        }
        let zsz =
            core::mem::size_of::<sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone>() as u64;
        if ((*zs).flags & SIFT_SEC_FLAG_INLINE) != 0 {
            if !read_zone_at(or.rel, or.part.cast(), zs.cast(), phys, g, out) {
                return false;
            }
            let zv = *out;
            return (zv.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT))
                == 0;
        }
        if u64::from(ng) * zsz > MAP_LDIM_ZONES_MAX_BYTES {
            return false;
        }
        let si = if slot < 0 {
            mr.zone_cache.len() - 1
        } else {
            slot as usize
        };
        let zptr = crate::preagg::dist::sift_agg_preagg_read_zones(o, mr.pcx.cast(), phys);
        mr.zone_cache[si] = zptr;
        mr.zone_cache_leaf[si] = phys;
        mr.zone_cache_loaded[si] = true;
        if zptr.is_null() {
            return false;
        }
        let zv = *zptr.add(g as usize);
        *out = zv;
        (zv.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT)) == 0
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_offer_dim_overlap(
    m: *mut crate::map::abi::CMapPreagg,
    o: *const elem_month::CSiftF2GranOffer,
    phys: core::ffi::c_int,
) -> bool {
    if o.is_null() {
        return false;
    }
    unsafe {
        let or = &*o;
        if or.part.is_null() {
            return false;
        }
        let (_nc, ng) = part_hdr_dims(or.part.cast());
        if ng < 2 {
            return false;
        }
        let mut z0 = sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone::default();
        let mut zn = sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone::default();
        map_offer_int_zone_at(m, o, phys, 0, &mut z0)
            && map_offer_int_zone_at(m, o, phys, ng - 1, &mut zn)
            && (z0.min_bits as i64) <= (zn.max_bits as i64)
            && (zn.min_bits as i64) <= (z0.max_bits as i64)
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_spec_nvec(
    sr: &sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
) -> usize {
    unsafe {
        let naggs = sr.naggs.max(0) as usize;
        let mut at = 2 * naggs;
        for i in 0..naggs {
            at += (*sr.agg.add(i)).nxcols.max(0) as usize;
        }
        at + sr.nfcols.max(0) as usize
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::two::core::abi_ops::stored_slot as map_stored_slot;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn dim_keys_plain_slot_ok(
    dim: *const core::ffi::c_void,
    fslot: *const core::ffi::c_int,
    slot: core::ffi::c_int,
    ncols: core::ffi::c_int,
    has_special: bool,
) -> bool {
    if slot < 0 || slot >= ncols || has_special {
        return false;
    }
    unsafe { crate::preagg::dist::sift_agg_preagg_dim_keys_ok(dim, fslot, slot) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_preagg_preferred(
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
) -> u32 {
    if spec.is_null() {
        return 0;
    }
    let sr = unsafe { &*spec };
    if sr.derived_preagg != 0 {
        sr.derived_preagg
    } else {
        sr.derived_list_preagg
    }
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
pub(crate) unsafe fn map_set_corrupt(err: *mut SiftErrBuf, msg: &[u8]) {
    if err.is_null() {
        return;
    }
    unsafe {
        let er = &mut *err;
        er.status = sift_abi::SiftStatus::ErrCorruptData as u32;
        er.arg0 = 0;
        er.arg1 = 0;
        let n = msg.len().min(er.msg.len() - 1);
        er.msg_len = n as u32;
        er.detail_len = 0;
        er.hint_len = 0;
        er.msg[..n].copy_from_slice(&msg[..n]);
        er.msg[n] = 0;
        er.detail[0] = 0;
        er.hint[0] = 0;
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_bind_same_layout(
    layout: &crate::map::abi::CMapBindLayout,
    pp: *const crate::map::abi::CMapPreaggPart,
) -> bool {
    unsafe {
        let lr = &*layout;
        if pp.is_null() {
            return lr.ncubes == 0;
        }
        let pr = &*pp;
        if lr.ncubes != core::ffi::c_int::from(pr.ncubes) {
            return false;
        }
        let nc = lr.ncubes.clamp(0, 48) as usize;
        for c in 0..nc {
            let a = &lr.cube[c];
            let b = &pr.cube[c];
            let a_bytes = sift_pg_base::guard::opt_slice(
                ptr::addr_of!(*a).cast::<u8>(),
                core::mem::size_of::<elem_month::CSiftPreaggCubeDesc>(),
            );
            let b_bytes = crate::guard::opt_slice(
                ptr::addr_of!(*b).cast::<u8>(),
                core::mem::size_of::<elem_month::CSiftPreaggCubeDesc>(),
            );
            if a_bytes != b_bytes {
                return false;
            }
        }
        true
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn map_bind_save_layout(
    layout: &mut crate::map::abi::CMapBindLayout,
    pp: *const crate::map::abi::CMapPreaggPart,
) {
    unsafe {
        let lr = &mut *layout;
        if pp.is_null() {
            lr.ncubes = 0;
            return;
        }
        let pr = &*pp;
        let nc = (pr.ncubes as usize).min(48);
        lr.ncubes = nc as core::ffi::c_int;
        for c in 0..nc {
            lr.cube[c] = pr.cube[c];
        }
    }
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
    mr: &mut crate::map::abi::CMapPreagg,
    o: *const elem_month::CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    use sift_pg_f2_storage::consts::SEC_VARIANT_EXC;
    const VARIANT_EXC_ENTRY_SIZE: usize = 8;
    unsafe {
        if mr.part_exc_loaded {
            return;
        }
        let mut len = 0u64;
        let exc = sift_f2e_pg_read_sec_in_cx(
            (*o).rel,
            (*o).part.cast(),
            SEC_VARIANT_EXC,
            mr.pcx.cast(),
            &mut len,
            err,
        );
        if crate::common::err_failed(err) {
            return;
        }
        mr.part_preds.exc = exc;
        mr.part_preds.nexc = if !exc.is_null() {
            (len as usize / VARIANT_EXC_ENTRY_SIZE) as core::ffi::c_int
        } else {
            0
        };
        mr.part_exc_loaded = true;
    }
}
