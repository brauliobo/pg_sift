use crate::c::{sift_host_check_interrupts, sift_host_free, sift_host_interrupt_pending};
use crate::plan::abi::star::{
    CSiftStarRow, SSC_F64, SSC_STR, star_dense_bits, star_dense_has, star_period,
};
use crate::plan::bridge::shells::{
    spill_create as sift_agg2_spill_create, spill_free as sift_agg2_spill_free,
    spill_put as sift_agg2_spill_put, spill_rewind as sift_agg2_spill_rewind,
};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::spill::host::set_err;
use crate::plan::star::exec::{
    sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers, sift_star_dim_add,
    sift_star_dim_add_key, sift_star_dim_init, sift_star_table_est,
};
use crate::plan::star::probe::{sift_star_dim_splits, sift_star_row_part};
use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_agg_abi::vector::CSiftBytes;
/// C-ABI mirror of `SiftStarRadix` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarRadix {
    pub cx: *mut HostMemCtx,
    pub parts: *mut c_void,
    pub nulls: *mut c_void,
    pub nparts: u32,
    pub nnull: u32,
    pub nrows: u64,
    pub bytes: u64,
    pub scan_buf: *mut u8,
    pub scan_cap: u32,
    pub rec: CSiftBytes,
    pub has_pending: bool,
    pub pend_row: CSiftStarRow,
    pub pend_cx: *mut HostMemCtx,
}
#[inline]
fn encode_cells(
    buf: &mut Vec<u8>,
    n: usize,
    cls: &[u32],
    null: &[bool],
    len: &[u32],
    str_p: &[*const c_char],
    ival: &[i64],
) {
    for i in 0..n {
        let isnull = u8::from(null[i]);
        buf.push(isnull);
        if isnull != 0 {
            continue;
        }
        if cls[i] == SSC_STR {
            buf.extend_from_slice(&len[i].to_ne_bytes());
            if len[i] > 0 {
                buf.extend_from_slice(unsafe {
                    slice::from_raw_parts(str_p[i].cast::<u8>(), len[i] as usize)
                });
            }
        } else {
            buf.extend_from_slice(&ival[i].to_ne_bytes());
        }
    }
}
fn encode_row(buf: &mut Vec<u8>, sh: &CSiftStarShape, row: &CSiftStarRow) {
    buf.clear();
    encode_cells(
        buf,
        sh.nkeys as usize,
        &sh.kcls,
        &row.key_null,
        &row.key_len,
        &row.key_p,
        &row.key_i,
    );
    if star_period(sh.mode) {
        buf.push(u8::from(row.lo_null));
        buf.push(u8::from(row.hi_null));
        buf.extend_from_slice(&row.lo.to_ne_bytes());
        buf.extend_from_slice(&row.hi.to_ne_bytes());
    }
    encode_cells(
        buf,
        sh.npay as usize,
        &sh.pcls,
        &row.pay_null,
        &row.pay_len,
        &row.pay_p,
        &row.pay_i,
    );
}
#[inline]
unsafe fn decode_cells(
    mut p: *const u8,
    n: usize,
    cls: &[u32],
    null: &mut [bool],
    len: &mut [u32],
    str_p: &mut [*const c_char],
    ival: &mut [i64],
) -> *const u8 {
    unsafe {
        for i in 0..n {
            let isnull = *p != 0;
            p = p.add(1);
            null[i] = isnull;
            if isnull {
                continue;
            }
            if cls[i] == SSC_STR {
                let mut lb = [0u8; 4];
                ptr::copy_nonoverlapping(p, lb.as_mut_ptr(), 4);
                p = p.add(4);
                let l = u32::from_ne_bytes(lb);
                len[i] = l;
                str_p[i] = p.cast();
                p = p.add(l as usize);
            } else {
                let mut vb = [0u8; 8];
                ptr::copy_nonoverlapping(p, vb.as_mut_ptr(), 8);
                p = p.add(8);
                ival[i] = i64::from_ne_bytes(vb);
            }
        }
        p
    }
}
unsafe fn decode_row(mut p: *const u8, sh: &CSiftStarShape, row: &mut CSiftStarRow) {
    unsafe {
        ptr::write_bytes(row, 0, 1);
        p = decode_cells(
            p,
            sh.nkeys as usize,
            &sh.kcls,
            &mut row.key_null,
            &mut row.key_len,
            &mut row.key_p,
            &mut row.key_i,
        );
        if star_period(sh.mode) {
            row.lo_null = *p != 0;
            row.hi_null = *p.add(1) != 0;
            let mut lob = [0u8; 8];
            let mut hib = [0u8; 8];
            ptr::copy_nonoverlapping(p.add(2), lob.as_mut_ptr(), 8);
            ptr::copy_nonoverlapping(p.add(10), hib.as_mut_ptr(), 8);
            row.lo = i64::from_ne_bytes(lob);
            row.hi = i64::from_ne_bytes(hib);
            p = p.add(18);
        }
        decode_cells(
            p,
            sh.npay as usize,
            &sh.pcls,
            &mut row.pay_null,
            &mut row.pay_len,
            &mut row.pay_p,
            &mut row.pay_i,
        );
    }
}
pub unsafe fn sift_rs_star_radix_put(
    rx_ptr: *mut CSiftStarRadix,
    sh_ptr: &CSiftStarShape,
    row_ptr: *const CSiftStarRow,
    is_null: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (rx, sh, row) = (&mut *rx_ptr, sh_ptr, &*row_ptr);
        let mut buf = Vec::new();
        encode_row(&mut buf, sh, row);
        if is_null {
            if rx.nulls.is_null() {
                crate::try_status!(sift_agg2_spill_create(
                    rx.cx,
                    2,
                    (&raw mut rx.nulls).cast(),
                    err
                ));
            }
            let st =
                sift_agg2_spill_put(rx.nulls.cast(), 0, 0, buf.as_ptr(), buf.len() as u32, err);
            if st == SiftStatus::Ok {
                rx.nnull += 1;
            }
            return st;
        }
        let part = if rx.nparts > 1 {
            sift_star_row_part(sh, row, rx.nparts)
        } else {
            0
        };
        let st = sift_agg2_spill_put(
            rx.parts.cast(),
            part,
            u64::from(part),
            buf.as_ptr(),
            buf.len() as u32,
            err,
        );
        if st == SiftStatus::Ok {
            rx.nrows += 1;
            rx.bytes += buf.len() as u64;
        }
        st
    }
}
pub unsafe fn sift_rs_star_radix_spill_dim(
    rx: &mut CSiftStarRadix,
    dim: &CSiftStarDim,
    nparts: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = &dim.shape;
        rx.nparts = nparts.max(1);
        crate::try_status!(sift_agg2_spill_create(
            rx.cx,
            rx.nparts.max(2),
            (&raw mut rx.parts).cast(),
            err
        ));
        rx.nrows = 0;
        rx.bytes = 0;
        let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
        if dim.dense {
            for s in 0..dim.dcap {
                if !star_dense_has(dim, u64::from(s)) {
                    continue;
                }
                ptr::write_bytes(row.as_mut_ptr(), 0, 1);
                let r = &mut *row.as_mut_ptr();
                r.key_i[0] = dim.dbase.wrapping_add(i64::from(s));
                for c in 0..(sh.npay as usize) {
                    let isnull = (((*dim.dnull[c].add((s >> 6) as usize)) >> (s & 63)) & 1) != 0;
                    r.pay_null[c] = isnull;
                    if isnull {
                        continue;
                    }
                    if sh.pcls[c] == SSC_STR {
                        let off = *dim.dpay[c].cast::<u64>().add(s as usize) as usize;
                        r.pay_p[c] = dim.arena.add(off);
                        r.pay_len[c] = *dim.dlen[c].add(s as usize);
                    } else if sh.pcls[c] == SSC_F64 {
                        r.pay_i[c] = *dim.dpay[c].cast::<i64>().add(s as usize);
                    } else {
                        r.pay_i[c] = star_dense_bits(dim, c, s) as i64;
                    }
                }
                crate::try_status!(sift_rs_star_radix_put(rx, sh, r, false, err));
            }
            return SiftStatus::Ok;
        }
        let load_slots = |base_col: usize,
                          n: usize,
                          idx: usize,
                          cls: &[u32],
                          nulls: &mut [bool],
                          ptrs: &mut [*const core::ffi::c_char],
                          lens: &mut [u32],
                          ints: &mut [i64]| {
            for j in 0..n {
                load_dim_slot(LoadDimSlotArgs {
                    dim,
                    col: base_col + j,
                    idx,
                    cls: cls[j],
                    out_null: &mut nulls[j],
                    out_p: &mut ptrs[j],
                    out_len: &mut lens[j],
                    out_i: &mut ints[j],
                });
            }
        };
        for i in 0..dim.nrows {
            let idx = i as usize;
            ptr::write_bytes(row.as_mut_ptr(), 0, 1);
            let r = &mut *row.as_mut_ptr();
            load_slots(
                0,
                sh.nkeys as usize,
                idx,
                &sh.kcls,
                &mut r.key_null,
                &mut r.key_p,
                &mut r.key_len,
                &mut r.key_i,
            );
            if star_period(sh.mode) {
                r.lo = *dim.lo.add(idx);
                r.hi = *dim.hi.add(idx);
                let bad = *dim.period_ok.add(idx) == 0;
                r.lo_null = bad;
                r.hi_null = bad;
            }
            load_slots(
                sh.nkeys as usize,
                sh.npay as usize,
                idx,
                &sh.pcls,
                &mut r.pay_null,
                &mut r.pay_p,
                &mut r.pay_len,
                &mut r.pay_i,
            );
            crate::try_status!(sift_rs_star_radix_put(rx, sh, r, false, err));
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_star_radix_get(
    rx_ptr: *mut CSiftStarRadix,
    set: *mut sift_abi::PgNode,
    part: u32,
    sh_ptr: *const CSiftStarShape,
    row_out: *mut CSiftStarRow,
    got_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *got_out = false;
        if set.is_null() {
            return SiftStatus::Ok;
        }
        let (rx, sh) = (&mut *rx_ptr, &*sh_ptr);
        let got = match crate::plan::join::grace::spill_get_next(
            set,
            part,
            &mut rx.scan_buf,
            &mut rx.scan_cap,
            err,
        ) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(st) => return st,
        };
        if !got {
            return SiftStatus::Ok;
        }
        decode_row(rx.scan_buf, sh, &mut *row_out);
        *got_out = true;
        SiftStatus::Ok
    }
}
fn save_pending_row(rx: &mut CSiftStarRadix, sh: &CSiftStarShape, row: &CSiftStarRow) {
    unsafe {
        free_pending_strings(rx, sh);
        rx.pend_row = *row;
        for k in 0..(sh.nkeys as usize) {
            if sh.kcls[k] == SSC_STR && !row.key_null[k] && row.key_len[k] > 0 {
                let l = row.key_len[k] as usize;
                let dst = host_alloc_in(rx.cx, l, false).cast::<u8>();
                ptr::copy_nonoverlapping(row.key_p[k].cast::<u8>(), dst, l);
                rx.pend_row.key_p[k] = dst.cast();
            }
        }
        for c in 0..(sh.npay as usize) {
            if sh.pcls[c] == SSC_STR && !row.pay_null[c] && row.pay_len[c] > 0 {
                let l = row.pay_len[c] as usize;
                let dst = host_alloc_in(rx.cx, l, false).cast::<u8>();
                ptr::copy_nonoverlapping(row.pay_p[c].cast::<u8>(), dst, l);
                rx.pend_row.pay_p[c] = dst.cast();
            }
        }
        rx.has_pending = true;
    }
}
fn free_pending_strings(rx: &mut CSiftStarRadix, sh: &CSiftStarShape) {
    unsafe {
        if !rx.has_pending {
            return;
        }
        for k in 0..(sh.nkeys as usize) {
            if sh.kcls[k] == SSC_STR && !rx.pend_row.key_null[k] && rx.pend_row.key_len[k] > 0 {
                sift_host_free(rx.pend_row.key_p[k].cast_mut());
                rx.pend_row.key_p[k] = ptr::null();
            }
        }
        for c in 0..(sh.npay as usize) {
            if sh.pcls[c] == SSC_STR && !rx.pend_row.pay_null[c] && rx.pend_row.pay_len[c] > 0 {
                sift_host_free(rx.pend_row.pay_p[c].cast_mut());
                rx.pend_row.pay_p[c] = ptr::null();
            }
        }
        rx.has_pending = false;
    }
}
#[derive(Debug)]
pub struct SiftRsStarRadixLoadArgs<'a0> {
    pub rx_ptr: *mut CSiftStarRadix,
    pub part: u32,
    pub sh_ptr: *const CSiftStarShape,
    pub dim_ptr: *mut CSiftStarDim,
    pub chunked: bool,
    pub rewind: bool,
    pub in_keys: bool,
    pub chunk_more: *mut bool,
    pub fits_out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_star_radix_load(
    SiftRsStarRadixLoadArgs {
        rx_ptr,
        part,
        sh_ptr,
        dim_ptr,
        chunked,
        rewind,
        in_keys,
        chunk_more,
        fits_out,
        err,
    }: SiftRsStarRadixLoadArgs<'_>,
) -> SiftStatus {
    unsafe {
        let (rx, sh, dim) = (&mut *rx_ptr, &*sh_ptr, &mut *dim_ptr);
        if rewind {
            crate::try_status!(sift_agg2_spill_rewind(rx.parts.cast(), part, &mut *err));
            free_pending_strings(rx, sh);
        }
        sift_star_dim_init(dim, sh);
        let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
        if chunked {
            if rx.has_pending {
                let pend = rx.pend_row;
                let ok = sift_star_dim_add(dim, &pend);
                free_pending_strings(rx, sh);
                if !ok {
                    set_err(
                        err,
                        SiftStatus::ErrLimit,
                        "a row of a dimension of the star join does not fit one allocation",
                    );
                    return SiftStatus::ErrLimit;
                }
            }
            *chunk_more = false;
            while let Some(r) = match next_radix_row_checked(rx, part, sh, &mut row, err) {
                Ok(v) => v,
                Err(st) => return st,
            } {
                if !sift_star_dim_add(dim, r) {
                    if dim.nrows == 0 {
                        set_err(
                            err,
                            SiftStatus::ErrLimit,
                            "a row of a dimension of the star join does not fit one allocation",
                        );
                        return SiftStatus::ErrLimit;
                    }
                    save_pending_row(rx, sh, r);
                    *chunk_more = true;
                    break;
                }
            }
            crate::try_status!(sift_rs_star_dim_finish(dim, &mut *err));
            dim.nnull = rx.nnull;
            *fits_out = true;
            return SiftStatus::Ok;
        }
        let mut fits = true;
        while fits {
            let Some(r) = (match next_radix_row_checked(rx, part, sh, &mut row, err) {
                Ok(v) => v,
                Err(st) => return st,
            }) else {
                break;
            };
            fits = if in_keys {
                sift_star_dim_add_key(dim, r)
            } else {
                sift_star_dim_add(dim, r)
            };
        }
        if fits {
            crate::try_status!(sift_rs_star_dim_finish(dim, &mut *err));
        }
        dim.nnull = rx.nnull;
        *fits_out = fits;
        SiftStatus::Ok
    }
}
unsafe fn radix_repart(
    rx: &mut CSiftStarRadix,
    sh: &CSiftStarShape,
    new_nparts: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (old_parts, old_nparts, mut new_parts) = (rx.parts, rx.nparts, ptr::null_mut());
        let eff = new_nparts.max(1);
        crate::try_status!(sift_agg2_spill_create(
            rx.cx,
            eff.max(2),
            &mut new_parts,
            err
        ));
        rx.nparts = eff;
        rx.parts = new_parts.cast();
        rx.nrows = 0;
        rx.bytes = 0;
        free_pending_strings(rx, sh);
        let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
        for p in 0..old_nparts {
            let st = sift_agg2_spill_rewind(old_parts.cast(), p, err);
            if st != SiftStatus::Ok {
                sift_agg2_spill_free(old_parts.cast());
                return st;
            }
            loop {
                let mut got = false;
                let st = sift_rs_star_radix_get(
                    rx,
                    old_parts.cast(),
                    p,
                    sh,
                    row.as_mut_ptr(),
                    &mut got,
                    err,
                );
                if st != SiftStatus::Ok {
                    sift_agg2_spill_free(old_parts.cast());
                    return st;
                }
                if !got {
                    break;
                }
                if sift_host_interrupt_pending() {
                    let st = sift_host_check_interrupts(err);
                    if st != SiftStatus::Ok {
                        sift_agg2_spill_free(old_parts.cast());
                        return st;
                    }
                }
                let st = sift_rs_star_radix_put(rx, sh, row.as_ptr(), false, err);
                if st != SiftStatus::Ok {
                    sift_agg2_spill_free(old_parts.cast());
                    return st;
                }
            }
        }
        sift_agg2_spill_free(old_parts.cast());
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsStarRadixFitArgs<'a0, 'a1, 'a2, 'a3> {
    pub rx_ptr: *mut CSiftStarRadix,
    pub part: u32,
    pub sh_ptr: &'a0 CSiftStarShape,
    pub dim_ptr: &'a1 mut CSiftStarDim,
    pub max_parts: u32,
    pub can_repart: bool,
    pub nparts_io: *mut u32,
    pub chunk_more: *mut bool,
    pub fits_out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_rs_star_radix_fit(
    SiftRsStarRadixFitArgs {
        rx_ptr,
        part,
        sh_ptr,
        dim_ptr,
        max_parts,
        can_repart,
        nparts_io,
        chunk_more,
        fits_out,
        err,
    }: SiftRsStarRadixFitArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (rx, sh, dim) = (&mut *rx_ptr, sh_ptr, &mut *dim_ptr);
        let splits = !star_period(sh.mode) && sh.nkeys > 0;
        let mut nparts = *nparts_io;
        if can_repart && nparts < max_parts && splits {
            let avg_str = if rx.nrows > 0 {
                (rx.bytes as f64) / (rx.nrows as f64)
            } else {
                0.0
            };
            let mut want = nparts;
            while want < max_parts {
                let est = sift_star_table_est(sh, (rx.nrows as f64) / f64::from(want), avg_str);
                if est <= (sh.budget as f64) {
                    break;
                }
                want <<= 1;
            }
            if want > nparts {
                crate::try_status!(radix_repart(rx, sh, want, err));
                nparts = want;
                *nparts_io = nparts;
            }
        }
        loop {
            let mut fits = false;
            crate::try_status!(sift_rs_star_radix_load(SiftRsStarRadixLoadArgs {
                rx_ptr: rx,
                part,
                sh_ptr: sh,
                dim_ptr: dim,
                chunked: false,
                rewind: true,
                in_keys: false,
                chunk_more,
                fits_out: &mut fits,
                err
            }));
            let can_double = !fits
                && can_repart
                && nparts < max_parts
                && splits
                && sift_star_dim_splits(dim, nparts * 2);
            if !can_double {
                *fits_out = fits;
                return SiftStatus::Ok;
            }
            sift_rs_star_dim_free_buffers(dim);
            nparts *= 2;
            *nparts_io = nparts;
            crate::try_status!(radix_repart(rx, sh, nparts, err));
        }
    }
}
struct LoadDimSlotArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    dim: &'a0 CSiftStarDim,
    col: usize,
    idx: usize,
    cls: u32,
    out_null: &'a1 mut bool,
    out_p: &'a2 mut *const core::ffi::c_char,
    out_len: &'a3 mut u32,
    out_i: &'a4 mut i64,
}
unsafe fn load_dim_slot(
    LoadDimSlotArgs {
        dim,
        col,
        idx,
        cls,
        out_null,
        out_p,
        out_len,
        out_i,
    }: LoadDimSlotArgs<'_, '_, '_, '_, '_>,
) {
    unsafe {
        *out_null = *dim.null[col].add(idx) != 0;
        if *out_null {
            return;
        }
        if cls == SSC_STR {
            *out_p = dim.arena.add(*dim.col[col].add(idx) as usize);
            *out_len = *dim.len[col].add(idx);
        } else {
            *out_i = *dim.col[col].add(idx) as i64;
        }
    }
}
unsafe fn next_radix_row_checked(
    rx: *mut CSiftStarRadix,
    part: u32,
    sh: *const CSiftStarShape,
    row: &mut core::mem::MaybeUninit<CSiftStarRow>,
    err: *mut SiftErrBuf,
) -> Result<Option<&CSiftStarRow>, SiftStatus> {
    unsafe {
        let mut got = false;
        let st = sift_rs_star_radix_get(
            rx,
            (*rx).parts.cast(),
            part,
            sh,
            row.as_mut_ptr(),
            &mut got,
            err,
        );
        st.into_result()?;
        if !got {
            return Ok(None);
        }
        if sift_host_interrupt_pending() {
            let st = sift_host_check_interrupts(err);
            st.into_result()?;
        }
        Ok(Some(&*row.as_ptr()))
    }
}
