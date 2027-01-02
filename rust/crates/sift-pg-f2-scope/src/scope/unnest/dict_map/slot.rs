use super::{UnDictMapState, copy_cell, resolve_todo_all, use_dict_inner};
use crate::f2::scope::unnest::par::UnParSlotFull;
use crate::f2::scope::unnest::run::abi::*;
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_DICT32;
use sift_host::SiftError;
use sift_vec::VEC_LEN;
fn alloc_vbuf(
    cx: Option<&sift_abi::HostMemCtx>,
    old: Option<&mut c_void>,
    ob: usize,
    nb: usize,
) -> Result<*mut c_void, SiftError> {
    let total = nb.checked_add(UN_VEC_PAD).ok_or_else(|| SiftError::oom("vector buffer size overflow", ""))?;
    let cx_p = cx.map_or(ptr::null_mut(), |p| p.as_ptr());
    unsafe {
        let p = pg_alloc_rs(cx_p, ptr::null_mut(), 0, total, UN_VEC_ALIGN, true)?;
        if let Some(old) = old {
            let old_p = ptr::from_mut(old);
            if ob > 0 {
                sift_pg_base::guard::copy_opt(old_p.cast::<u8>(), p.cast::<u8>(), ob);
            }
            crate::c::sift_host_free(old_p);
        }
        Ok(p.cast())
    }
}
/// Gives `sl` what a worker needs for each key of the dictionary. A slot that does not get it is for the scan.
///
/// # Safety
/// `u` is an open run, and `b` its current batch, whose elements have `first + nelems` keys.
pub fn dict_fill_slot_inner(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    sl: &mut UnParSlotFull,
    first: u32,
    nelems: u32,
) -> Result<(), SiftError> {
    unsafe {
        sl.serial_only = false;
        sl.has_dict = false;
        sl.dict_dim_mask = 0;
        let ndims = (*u.x).ndims.max(0) as usize;
        let nderive = (*u.spec).nderive.max(0) as usize;
        for d in 0..ndims {
            sl.kexpr[d].active = false;
        }
        sl.ndrv = nderive as i32;
        let mut ak = false;
        if !u.dict_map.is_null() {
            let dm = &*u.dict_map.cast::<UnDictMapState>();
            let mut m = dm.dim_mask;
            while m != 0 {
                let d = m.trailing_zeros() as usize;
                m &= m - 1;
                ak |= !dm.dims[d].dim_kexpr.is_null();
            }
        }
        let needs_serial = nderive > 0 || (ndims > 0 && ak);
        let stream = b
            .elem
            .cast::<CSiftF2ElemStream>()
            .as_ref()
            .filter(|es| !u.dict_map.is_null() && es.child_type[0] == SVEC_DICT32 && !es.child_dict[0].is_null());
        let Some(es) = stream else {
            sl.serial_only = needs_serial;
            return Ok(());
        };
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        let (dict, codes, valid) = (es.child_dict[0], es.child_data[0], es.child_valid[0]);
        if !use_dict_inner(u, dm, &*dict)? {
            sl.serial_only = needs_serial;
            return Ok(());
        }
        dm.dict = dict;
        dm.codes = codes.cast::<u32>();
        dm.valid0 = valid;
        let dn = (*dict).n;
        let cap = (dn as usize).checked_add(1).ok_or_else(|| SiftError::oom("dictionary capacity overflow", ""))?;
        sl.has_dict = true;
        sl.dict_n = dn;
        if sl.dict_codes.is_null() {
            sl.dict_codes = pg_alloc_rs(dm.cx, ptr::null_mut(), 0, 8192 * size_of::<u32>(), 0, false)?.cast();
        }
        if cap > sl.dict_cap as usize {
            let nc = cap.max((sl.dict_cap as usize).saturating_mul(2));
            let nc_u32 = u32::try_from(nc).map_err(|_| SiftError::oom("dictionary capacity exceeds u32", ""))?;
            let nw = nc.div_ceil(64) + 1;
            let ow = (sl.dict_cap as usize).div_ceil(64) + 1;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(dm.cx);
            let mut m = dm.dim_mask;
            while m != 0 {
                let d = m.trailing_zeros() as usize;
                m &= m - 1;
                let dd = &dm.dims[d];
                if dd.dim_1key {
                    let dim_row_bytes = nc
                        .checked_mul(size_of::<u32>())
                        .ok_or_else(|| SiftError::oom("dictionary row size overflow", ""))?;
                    sl.dim_row[d] = pg_alloc_rs(
                        dm.cx,
                        sl.dim_row[d].cast(),
                        (sl.dict_cap as usize) * size_of::<u32>(),
                        dim_row_bytes,
                        0,
                        true,
                    )?
                    .cast();
                    sl.dim_multi[d] =
                        pg_alloc_rs(dm.cx, sl.dim_multi[d].cast(), sl.dict_cap as usize, nc, 0, true)?.cast();
                }
                if !dd.dim_kexpr.is_null() {
                    let kexpr_bytes = nc
                        .checked_mul(dd.dim_kwidth)
                        .ok_or_else(|| SiftError::oom("kexpr buffer size overflow", ""))?;
                    sl.kexpr[d].data = alloc_vbuf(
                        dm.cx.as_ref(),
                        sl.kexpr[d].data.cast::<c_void>().as_mut(),
                        (sl.dict_cap as usize) * dd.dim_kwidth,
                        kexpr_bytes,
                    )?
                    .cast();
                    sl.kexpr[d].valid = pg_alloc_rs(
                        dm.cx,
                        sl.kexpr[d].valid.cast(),
                        ow * size_of::<u64>(),
                        nw * size_of::<u64>(),
                        0,
                        true,
                    )?
                    .cast();
                }
            }
            for k in 0..nderive {
                if dm.drv[k].active {
                    let drv_bytes = nc
                        .checked_mul(dm.drv[k].width)
                        .ok_or_else(|| SiftError::oom("derived buffer size overflow", ""))?;
                    sl.drv_data[k] = alloc_vbuf(
                        dm.cx.as_ref(),
                        sl.drv_data[k].as_mut(),
                        (sl.dict_cap as usize) * dm.drv[k].width,
                        drv_bytes,
                    )?;
                    sl.drv_valid[k] = pg_alloc_rs(
                        dm.cx,
                        sl.drv_valid[k].cast(),
                        ow * size_of::<u64>(),
                        nw * size_of::<u64>(),
                        0,
                        true,
                    )?
                    .cast();
                }
            }
            sl.dict_cap = nc_u32;
            drop(_mcxt);
        }
        let ne = nelems as usize;
        let scodes = crate::guard::opt_slice_mut(sl.dict_codes, ne);
        let end = first as usize + ne;
        let valid = crate::guard::opt_slice(dm.valid0, end.div_ceil(64));
        let codes = crate::guard::opt_slice(dm.codes, end);
        for (e, slot) in scodes.iter_mut().enumerate() {
            let idx = (first as usize) + e;
            let is_v = valid.is_empty() || ((valid[idx >> 6] >> (idx & 63)) & 1) != 0;
            *slot = if is_v { codes[idx] } else { dn };
        }
        let mut ntodo = 0usize;
        for code in scodes.iter().copied().chain(core::iter::once(dn)) {
            let sslot = &mut crate::guard::opt_slice_mut(dm.seen, cap)[code as usize];
            if *sslot == 0 {
                *sslot = 1;
                dm.todo[ntodo] = code;
                ntodo += 1;
                if ntodo == VEC_LEN {
                    resolve_todo_all(u, dm, ntodo as u32)?;
                    ntodo = 0;
                }
            }
        }
        if ntodo > 0 {
            resolve_todo_all(u, dm, ntodo as u32)?;
        }
        let words = cap.div_ceil(64) + 1;
        let copy_valid_cells = |vtype: u32,
                                typlen: i16,
                                typbyval: bool,
                                width: usize,
                                valid: *const u64,
                                dst: *mut u8,
                                src: *const u8,
                                strings: &sift_abi::HostMemCtx|
         -> Result<(), SiftError> {
            let vbits = crate::guard::opt_slice(valid, words);
            let dst_b = crate::guard::opt_slice_mut(dst, cap * width);
            let src_b = crate::guard::opt_slice(src, cap * width);
            for c in 0..cap {
                if ((vbits[c >> 6] >> (c & 63)) & 1) != 0 {
                    copy_cell(strings, vtype, typlen, typbyval, dst_b, c, src_b, c)?;
                }
            }
            Ok(())
        };
        for k in 0..nderive {
            if dm.drv[k].active {
                let dr = dm.drv[k];
                sl.drv_width[k] = dr.width;
                sl.drv_type[k] = dr.vtype;
                sift_pg_base::guard::copy_opt(dr.valid, sl.drv_valid[k], words);
                copy_valid_cells(
                    dr.vtype,
                    dr.typlen,
                    dr.typbyval,
                    dr.width,
                    dr.valid,
                    sl.drv_data[k].cast(),
                    dr.data.cast(),
                    &*sl.base.strings.cast(),
                )?;
            }
        }
        let mut m = dm.dim_mask;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            let dd = &dm.dims[d];
            if !dd.dim_kexpr.is_null() {
                sl.kexpr[d].active = true;
                sl.kexpr[d].width = dd.dim_kwidth;
                sl.kexpr[d].r#type = dd.dim_ktype;
                sl.kexpr[d].restype = (*dd.dim_kexpr.cast::<CSiftAggPgExprHdr>()).restype;
                sl.kexpr[d].typlen = dd.dim_ktyplen;
                sl.kexpr[d].typbyval = dd.dim_ktypbyval;
                sift_pg_base::guard::copy_opt(dd.kexpr_valid, sl.kexpr[d].valid, words);
                copy_valid_cells(
                    dd.dim_ktype,
                    dd.dim_ktyplen,
                    dd.dim_ktypbyval,
                    dd.dim_kwidth,
                    dd.kexpr_valid,
                    sl.kexpr[d].data.cast(),
                    dd.kexpr_data.cast(),
                    &*sl.base.strings.cast(),
                )?;
            }
            if dd.dim_1key {
                sl.dict_dim_mask |= 1u32 << d;
                sift_pg_base::guard::copy_opt(dd.dim_row, sl.dim_row[d], cap);
                sift_pg_base::guard::copy_opt(dd.dim_multi, sl.dim_multi[d], cap);
            }
        }
        Ok(())
    }
}
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn dict_drv_active(u: &CUnRun, k: usize) -> bool {
            if u.dict_map.is_null() {
            return false;
        }
        let nd = (*u.spec).nderive.max(0) as usize;
        if k >= nd {
            return false;
        }
        (*u.dict_map.cast::<UnDictMapState>()).drv[k].active

}
pub(crate) fn dict_dim_1key(u: &CUnRun, d: usize) -> bool {
    if u.dict_map.is_null() || d >= UN_STAR_MAX_DIMS {
        return false;
    }
    let dm = { &*u.dict_map.cast::<UnDictMapState>() };
    ((dm.dim_mask >> d) & 1) != 0 && dm.dims[d].dim_1key
}
pub(crate) fn dict_dim_2key(u: &CUnRun, d: usize) -> Option<(c_int, c_int, c_int)> {
    if u.dict_map.is_null() || d >= UN_STAR_MAX_DIMS {
        return None;
    }
    let dm = { &*u.dict_map.cast::<UnDictMapState>() };
    if ((dm.dim_mask >> d) & 1) == 0 || dm.dims[d].dim_1key {
        return None;
    }
    let dd = &dm.dims[d];
    Some((dd.attr_slot, dd.attr_key_idx, dd.elem_key_idx))
}
}
