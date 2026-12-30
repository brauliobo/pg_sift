use super::{UnDictMapState, copy_cell, resolve_todo_all, use_dict_inner};
use crate::f2::scope::unnest::par::UnParSlotFull;
use crate::f2::scope::unnest::run::abi::*;
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_DICT32;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;
unsafe fn alloc_vbuf(
    cx: *mut sift_abi::HostMemCtx,
    old: *mut c_void,
    ob: usize,
    nb: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let p = unsafe {
        u_pg_alloc(
            cx,
            ptr::null_mut(),
            0,
            nb + UN_VEC_PAD,
            UN_VEC_ALIGN,
            true,
            err,
        )
    };
    if p.is_null() {
        return ptr::null_mut();
    }
    if !old.is_null() {
        if ob > 0 {
            unsafe { sift_pg_base::guard::copy_opt(old.cast::<u8>(), p.cast::<u8>(), ob) };
        }
        unsafe { crate::c::sift_host_free(old) };
    }
    p
}
pub(crate) unsafe fn dict_fill_slot_inner(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    sl: &mut UnParSlotFull,
    first: u32,
    nelems: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sl.serial_only = false;
        sl.has_dict = false;
        sl.dict_dim_mask = 0;
        let ndims = (*u.x).ndims.max(0) as usize;
        let nderive = (*u.spec).nderive.max(0) as usize;
        for d in 0..ndims {
            sl.kexpr[d].active = false;
        }
        sl.ndrv = nderive as i32;
        let es = b.elem.cast::<CSiftF2ElemStream>();
        if u.dict_map.is_null()
            || es.is_null()
            || (*es).child_type[0] != SVEC_DICT32
            || (*es).child_dict[0].is_null()
        {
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
            if nderive > 0 || (ndims > 0 && ak) {
                sl.serial_only = true;
            }
            return SiftStatus::Ok;
        }
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        let dict = (*es).child_dict[0];
        let mut ok = false;
        crate::try_status!(crate::status_of(err, use_dict_inner(u, dm, dict, &mut ok)));
        if !ok {
            return SiftStatus::Ok;
        }
        dm.dict = dict;
        dm.codes = (*es).child_data[0].cast::<u32>();
        dm.valid0 = (*es).child_valid[0];
        let dn = (*dict).n;
        let cap = (dn + 1) as usize;
        sl.has_dict = true;
        sl.dict_n = dn;
        if sl.dict_codes.is_null() {
            sl.dict_codes = u_pg_alloc(
                dm.cx,
                ptr::null_mut(),
                0,
                8192 * size_of::<u32>(),
                0,
                false,
                err,
            )
            .cast();
            if sl.dict_codes.is_null() {
                return status_from_err(err);
            }
        }
        if cap > sl.dict_cap as usize {
            let nc = cap.max((sl.dict_cap as usize) * 2);
            let nw = nc.div_ceil(64) + 1;
            let ow = (sl.dict_cap as usize).div_ceil(64) + 1;
            let old_cx = u_pg_mcxt_ctx(dm.cx, 2);
            let mut m = dm.dim_mask;
            while m != 0 {
                let d = m.trailing_zeros() as usize;
                m &= m - 1;
                let dd = &dm.dims[d];
                if dd.dim_1key {
                    sl.dim_row[d] = u_pg_alloc(
                        dm.cx,
                        sl.dim_row[d].cast(),
                        (sl.dict_cap as usize) * size_of::<u32>(),
                        nc * size_of::<u32>(),
                        0,
                        true,
                        err,
                    )
                    .cast();
                    sl.dim_multi[d] = u_pg_alloc(
                        dm.cx,
                        sl.dim_multi[d].cast(),
                        sl.dict_cap as usize,
                        nc,
                        0,
                        true,
                        err,
                    )
                    .cast();
                    if sl.dim_row[d].is_null() || sl.dim_multi[d].is_null() {
                        u_pg_mcxt_ctx(old_cx, 2);
                        return status_from_err(err);
                    }
                }
                if !dd.dim_kexpr.is_null() {
                    sl.kexpr[d].data = (alloc_vbuf(
                        dm.cx,
                        sl.kexpr[d].data.cast(),
                        (sl.dict_cap as usize) * dd.dim_kwidth,
                        nc * dd.dim_kwidth,
                        err,
                    ))
                    .cast();
                    sl.kexpr[d].valid = u_pg_alloc(
                        dm.cx,
                        sl.kexpr[d].valid.cast(),
                        ow * size_of::<u64>(),
                        nw * size_of::<u64>(),
                        0,
                        true,
                        err,
                    )
                    .cast();
                    if sl.kexpr[d].data.is_null() || sl.kexpr[d].valid.is_null() {
                        u_pg_mcxt_ctx(old_cx, 2);
                        return status_from_err(err);
                    }
                }
            }
            for k in 0..nderive {
                if dm.drv[k].active {
                    sl.drv_data[k] = alloc_vbuf(
                        dm.cx,
                        sl.drv_data[k],
                        (sl.dict_cap as usize) * dm.drv[k].width,
                        nc * dm.drv[k].width,
                        err,
                    );
                    sl.drv_valid[k] = u_pg_alloc(
                        dm.cx,
                        sl.drv_valid[k].cast(),
                        ow * size_of::<u64>(),
                        nw * size_of::<u64>(),
                        0,
                        true,
                        err,
                    )
                    .cast();
                    if sl.drv_data[k].is_null() || sl.drv_valid[k].is_null() {
                        u_pg_mcxt_ctx(old_cx, 2);
                        return status_from_err(err);
                    }
                }
            }
            sl.dict_cap = nc as u32;
            u_pg_mcxt_ctx(old_cx, 2);
        }
        let ne = nelems as usize;
        let scodes = crate::guard::opt_slice_mut(sl.dict_codes, ne);
        for (e, slot) in scodes.iter_mut().enumerate() {
            let idx = (first as usize) + e;
            let is_v = dm.valid0.is_null() || ((*dm.valid0.add(idx >> 6) >> (idx & 63)) & 1) != 0;
            *slot = if is_v { *dm.codes.add(idx) } else { dn };
        }
        let mut ntodo = 0usize;
        for code in scodes.iter().copied().chain(core::iter::once(dn)) {
            let sslot = &mut *dm.seen.add(code as usize);
            if *sslot == 0 {
                *sslot = 1;
                dm.todo[ntodo] = code;
                ntodo += 1;
                if ntodo == VEC_LEN {
                    crate::try_status!(crate::status_of(
                        err,
                        resolve_todo_all(u, dm, ntodo as u32)
                    ));
                    ntodo = 0;
                }
            }
        }
        if ntodo > 0 {
            crate::try_status!(crate::status_of(err, resolve_todo_all(u, dm, ntodo as u32)));
        }
        let words = cap.div_ceil(64) + 1;
        for k in 0..nderive {
            if dm.drv[k].active {
                let dr = dm.drv[k];
                sl.drv_width[k] = dr.width;
                sl.drv_type[k] = dr.vtype;
                sift_pg_base::guard::copy_opt(dr.valid, sl.drv_valid[k], words);
                for c in 0..cap {
                    if ((*dr.valid.add(c >> 6) >> (c & 63)) & 1) != 0 {
                        crate::try_status!(crate::status_of(
                            err,
                            copy_cell(
                                sl.base.strings.cast(),
                                dr.vtype,
                                dr.typlen,
                                dr.typbyval,
                                (sl.drv_data[k]).cast(),
                                c,
                                dr.data.cast(),
                                c
                            )
                        ));
                    }
                }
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
                for c in 0..cap {
                    if ((*dd.kexpr_valid.add(c >> 6) >> (c & 63)) & 1) != 0 {
                        crate::try_status!(crate::status_of(
                            err,
                            copy_cell(
                                sl.base.strings.cast(),
                                dd.dim_ktype,
                                dd.dim_ktyplen,
                                dd.dim_ktypbyval,
                                (sl.kexpr[d].data).cast(),
                                c,
                                dd.kexpr_data.cast(),
                                c
                            )
                        ));
                    }
                }
            }
            if dd.dim_1key {
                sl.dict_dim_mask |= 1u32 << d;
                sift_pg_base::guard::copy_opt(dd.dim_row, sl.dim_row[d], cap);
                sift_pg_base::guard::copy_opt(dd.dim_multi, sl.dim_multi[d], cap);
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) fn dict_drv_active(u: &CUnRun, k: usize) -> bool {
    unsafe {
        if u.dict_map.is_null() {
            return false;
        }
        let nd = (*u.spec).nderive.max(0) as usize;
        if k >= nd {
            return false;
        }
        (*u.dict_map.cast::<UnDictMapState>()).drv[k].active
    }
}
pub(crate) fn dict_dim_1key(u: &CUnRun, d: usize) -> bool {
    if u.dict_map.is_null() || d >= UN_STAR_MAX_DIMS {
        return false;
    }
    let dm = unsafe { &*u.dict_map.cast::<UnDictMapState>() };
    ((dm.dim_mask >> d) & 1) != 0 && dm.dims[d].dim_1key
}
pub(crate) fn dict_dim_2key(u: &CUnRun, d: usize) -> Option<(c_int, c_int, c_int)> {
    if u.dict_map.is_null() || d >= UN_STAR_MAX_DIMS {
        return None;
    }
    let dm = unsafe { &*u.dict_map.cast::<UnDictMapState>() };
    if ((dm.dim_mask >> d) & 1) == 0 || dm.dims[d].dim_1key {
        return None;
    }
    let dd = &dm.dims[d];
    Some((dd.attr_slot, dd.attr_key_idx, dd.elem_key_idx))
}
