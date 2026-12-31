use crate::abi::bm::SIFT_COL_FORMAT_EXCEPT;
use crate::abi::ws::{SIFT_PAGG_CAL, SiftColUnitC, SiftSrcPresenceC};
use crate::col::pg_prim::sift_cpg_rel_name;
use crate::common::host_out;
use crate::core::SIFT_COLZ_OVERFLOW;
use crate::guard::{call_host, opt_slice};
use crate::pagg::read::{decode_dim, sift_cpagg_elem_cube};
use crate::pagg::rollup_read::{rollup_dim, sift_cpagg_rollup_decode, sift_cpagg_rollup_decode_need};
use crate::pagg::types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::root::c_logic_exports::{sift_rs_col_hist_subtract, sift_rs_col_rollup_subtract};
use crate::scan::unit::seg::{sift_col_unit_stored, sift_col_unit_super, sift_rs_col_unit_allvisible};
use crate::seg::dict_exports::sift_rs_cseg_dict;
use crate::seg::hooks::seg_direct_status;
use crate::seg::net_exports::{sift_rs_cseg_net_agg, sift_rs_cseg_net_blob, sift_rs_cseg_net_rollup};
use crate::seg::pagg::{
    sift_rs_cseg_agg, sift_rs_cseg_cube, sift_rs_cseg_dim_cube, sift_rs_cseg_rollup, sift_rs_cseg_xcube,
    sift_rs_cseg_xecube,
};
use crate::seg::pagg_super_exports::{sift_rs_cseg_super_agg, sift_rs_cseg_super_cube, sift_rs_cseg_super_extra};
use crate::seg::sets_exports::{sift_rs_cseg_hll, sift_rs_cseg_presence};
use crate::seg::{SiftCPresenceC, SiftColSegmentC};
use crate::store::eng::sift_col_unit_net_dead;
use crate::table::col::dict::{SiftColDictC, sift_cdict_view};
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::varint::get_varint_upto;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
fn seg_try(seg: *mut SiftColSegmentC, f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    call_host(|eb| {
        let st = f(eb);
        unsafe { seg_direct_status(seg, st) }
    })
}
fn corrupt_cube(seg: *mut SiftColSegmentC, u: u32) -> SiftError {
    // SAFETY: `seg` is an open `SiftColSegmentC` with a live index relation.
    let (name, seg_gen) = unsafe {
        let sr = &*seg;
        let nm = sift_cpg_rel_name(sr.index);
        let s =
            if nm.is_null() { "?" } else { core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(nm)).unwrap_or("?") };
        let _ = seg_direct_status(seg, SiftStatus::ErrCorruptIndex);
        (s, sr.entry.seg_gen)
    };
    SiftError::corrupt_index(format!("sift index \"{name}\" segment {seg_gen}: the cube of unit {u} does not decode"))
}
unsafe fn unit_preagg_ok(unit: *const SiftColUnitC) -> Result<bool, SiftError> {
    unsafe {
        let (mut seg, mut u) = (ptr::null_mut(), 0u32);
        if !sift_col_unit_stored(unit, &mut seg, &mut u) {
            return Ok(false);
        }
        let exact = host_out(false, |output, err| sift_rs_col_unit_allvisible(unit, output, err))?;
        Ok(exact || sift_col_unit_net_dead(unit) != 0)
    }
}
unsafe fn x_cube<'a>(seg: *mut SiftColSegmentC, u: u32) -> Result<Option<(c_int, &'a [u8])>, SiftError> {
    // SAFETY: `seg` is an open `SiftColSegmentC`; `sift_rs_cseg_xcube` returns a slice backed by `seg`'s context.
    unsafe {
        let sr = &*seg;
        if u16::from(sr.entry.format) < SIFT_COL_FORMAT_EXCEPT as u16 {
            return Ok(None);
        }
        let (mut n, mut b) = (0u32, ptr::null());
        seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_xcube(seg, u, &mut n, &mut b)))?;
        if b.is_null() {
            return Ok(None);
        }
        let slice = opt_slice(b, n as usize);
        let Some((v, used)) = get_varint_upto(slice, u32::BITS) else {
            return Err(corrupt_cube(seg, u));
        };
        if v >= (*sr.schema).ncols as u64 {
            return Err(corrupt_cube(seg, u));
        }
        Ok(Some((v as i32, &slice[used..])))
    }
}
unsafe fn x_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    mcxt: *mut HostMemCtx,
    x: *mut SiftCRollupC,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut elen, mut e) = (0u32, ptr::null());
        seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_xecube(seg, u, &mut elen, &mut e)))?;
        if e.is_null() {
            return Ok(false);
        }
        let schema = (*seg).schema;
        let mut len = 0u32;
        let blob = sift_cpagg_elem_cube(schema, opt_slice(e, elen as usize), elen, list, &mut len);
        if len == u32::MAX {
            return Err(corrupt_cube(seg, u));
        }
        if blob.is_null() {
            return Ok(false);
        }
        if !sift_cpagg_rollup_decode(schema, blob, len, mcxt, x) {
            return Err(corrupt_cube(seg, u));
        }
        Ok(true)
    }
}
unsafe fn hist_except(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: Option<&SiftCRollupNeedC>,
    h: *mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open, `mcxt` is live, and `h` is a writable `SiftCHistDimC`.
    unsafe {
        let mut x: SiftCHistDimC = FromZeros::new_zeroed();
        let schema = &*(*seg).schema;
        let cols = opt_slice(schema.cols, schema.ncols as usize);
        let is_root = dim >= SIFT_PAGG_CAL || cols[dim as usize].parent < 0;
        if is_root {
            let Some((_xl, blob)) = x_cube(seg, u)? else {
                return Ok(false);
            };
            if blob.is_empty() {
                return Ok(false);
            }
            let found = decode_dim_or_corrupt(seg, u, blob, mcxt, dim, need, &mut x)?;
            return Ok(found > 0 && sift_rs_col_hist_subtract(h, &raw const x));
        }
        let mut r: SiftCRollupC = FromZeros::new_zeroed();
        let parent = c_int::from(cols[dim as usize].parent);
        if !x_rollup(seg, u, parent, mcxt, &raw mut r)? {
            return Ok(false);
        }
        Ok(rollup_dim(&r, dim, mcxt, &mut x) && sift_rs_col_hist_subtract(h, &raw const x))
    }
}
unsafe fn seg_hist(
    seg: *mut SiftColSegmentC,
    u: u32,
    net: bool,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: Option<&SiftCRollupNeedC>,
    out: &mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open and `mcxt` is live.
    unsafe {
        let schema = &*(*seg).schema;
        let list = if dim >= SIFT_PAGG_CAL {
            -1
        } else {
            c_int::from(opt_slice(schema.cols, schema.ncols as usize)[dim as usize].parent)
        };
        let (mut len, mut blob) = (0u32, ptr::null());
        if !net {
            if dim >= SIFT_PAGG_CAL {
                seg_try(seg, |eb| sift_rs_cseg_cube(seg, u, &mut len, &mut blob, eb))?;
            } else {
                seg_try(seg, |eb| {
                    crate::guard::run_ffi(eb, || sift_rs_cseg_dim_cube(seg, u, dim, &mut len, &mut blob))
                })?;
            }
        } else if list < 0 {
            seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_net_blob(seg, u, 0, &mut len, &mut blob)))?;
        } else {
            seg_try(seg, |eb| sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb))?;
        }
        if blob.is_null() {
            return Ok(false);
        }
        let bytes = opt_slice(blob, len as usize);
        if list < 0 {
            return Ok(decode_dim_or_corrupt(seg, u, bytes, mcxt, dim, need, out)? > 0);
        }
        let mut r: SiftCRollupC = FromZeros::new_zeroed();
        if !sift_cpagg_rollup_decode(schema, blob, len, mcxt, &raw mut r) {
            return Err(corrupt_cube(seg, u));
        }
        Ok(rollup_dim(&r, dim, mcxt, out))
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn decode_dim_or_corrupt(
    seg: *mut SiftColSegmentC,
    u: u32,
    blob: &[u8],
    mcxt: *mut HostMemCtx,
    dim: c_int,
    need: Option<&SiftCRollupNeedC>,
    out: &mut SiftCHistDimC,
) -> Result<c_int, SiftError> {
    // SAFETY: `seg` is open with a live schema and `mcxt` is live.
    let found = unsafe { decode_dim(&*(*seg).schema, blob, mcxt, dim, need, out) };
    if found < 0 {
        return Err(corrupt_cube(seg, u));
    }
    Ok(found)
}
unsafe fn super_hist(
    seg: *mut SiftColSegmentC,
    k: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: Option<&SiftCRollupNeedC>,
    out: &mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open and `mcxt` is live.
    unsafe {
        let schema = &*(*seg).schema;
        if dim >= SIFT_PAGG_CAL || opt_slice(schema.cols, schema.ncols as usize)[dim as usize].parent >= 0 {
            return Ok(false);
        }
        for extra in [false, true] {
            let (mut len, mut blob) = (0u32, ptr::null());
            seg_try(seg, |eb| {
                if extra {
                    sift_rs_cseg_super_extra(seg, k, &mut len, &mut blob, eb)
                } else {
                    sift_rs_cseg_super_cube(seg, k, &mut len, &mut blob, eb)
                }
            })?;
            if blob.is_null() {
                return Ok(false);
            }
            if decode_dim_or_corrupt(seg, k, opt_slice(blob, len as usize), mcxt, dim, need, out)? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub unsafe fn sift_rs_col_unit_agg(
    unit: *const SiftColUnitC,
    col: c_int,
    a: *mut SiftCAggC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        if sift_col_unit_super(unit, &mut seg_raw, &mut u) {
            let seg = seg_raw;
            seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_super_agg(seg, col, u, a, out)))?;
            return Ok(());
        }
        if (*unit).except >= 0 || !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        if sift_col_unit_net_dead(unit) != 0 {
            seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_net_agg(seg, col, u, a, out)))?;
            return Ok(());
        }
        seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_agg(seg, col, u, a)))?;
        *out = ((*a).zflags & SIFT_COLZ_OVERFLOW) == 0;
        Ok(())
    }
}
pub unsafe fn col_unit_src_presence(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        if sift_col_unit_super(unit, &mut seg_raw, &mut u) || (*unit).except >= 0 || sift_col_unit_net_dead(unit) != 0 {
            *out = false;
            return Ok(());
        }
        let mut a = SiftCAggC::default();
        let mut agg_ok = false;
        sift_rs_col_unit_agg(unit, col, &raw mut a, &mut agg_ok)?;
        if !agg_ok || !sift_col_unit_stored(unit, &mut seg_raw, &mut u) {
            *out = false;
            return Ok(());
        }
        let seg = seg_raw;
        let mut cp = SiftCPresenceC::default();
        let mut has = false;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let res =
            seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_presence(seg, col, u, &raw mut cp, &mut has)));
        drop(_old_mcxt);
        res?;
        if has {
            let c = cp;
            *p = SiftSrcPresenceC { wbase: c.wbase, nwords: c.nwords, words: c.words, nkeys: c.nkeys, keys: c.keys };
        }
        *out = has;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_unit_hll(
    unit: *const SiftColUnitC,
    col: c_int,
    blob: *mut *const u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        if sift_col_unit_net_dead(unit) != 0
            || sift_col_unit_super(unit, &mut seg_raw, &mut u)
            || !unit_preagg_ok(unit)?
        {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        let (mut len, mut b) = (0u32, ptr::null());
        seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_hll(seg, col, u, &mut len, &mut b)))?;
        *blob = b;
        *out = !b.is_null();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_unit_keeps_except(
    unit: *const SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        let ok = if sift_col_unit_stored(unit, &mut seg_raw, &mut u) {
            let seg = seg_raw;
            x_cube(seg, u)?.is_some_and(|(xl, _)| xl == leaf)
        } else {
            false
        };
        *out = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_unit_except(unit: *mut SiftColUnitC, leaf: c_int, out: *mut bool) -> Result<(), SiftError> {
    unsafe {
        (*unit).except = -1;
        if leaf < 0 {
            *out = true;
            return Ok(());
        }
        let mut keeps = false;
        if !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        sift_rs_col_unit_keeps_except(unit, leaf, &mut keeps)?;
        if keeps {
            (*unit).except = leaf;
        }
        *out = keeps;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_unit_hist(
    unit: *const SiftColUnitC,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    d: *mut SiftCHistDimC,
    dict: *mut SiftColDictC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller passes live `unit`, `mcxt`, optional `need`, writable `d`, and optional `dict`.
    unsafe {
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        let need_ref = need.as_ref();
        let out_d = &mut *d;
        let (ok, seg) = if sift_col_unit_super(unit, &mut seg_raw, &mut u) {
            let seg = seg_raw;
            (super_hist(seg, u, dim, mcxt, need_ref, out_d)?, seg)
        } else if !unit_preagg_ok(unit)? {
            (false, ptr::null_mut())
        } else {
            let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
            let seg = seg_raw;
            let net = sift_col_unit_net_dead(unit) != 0;
            let got = seg_hist(seg, u, net, dim, mcxt, need_ref, out_d)?
                && ((*unit).except < 0 || hist_except(seg, u, dim, mcxt, need_ref, out_d)?);
            (got, seg)
        };
        if ok && dim < SIFT_PAGG_CAL {
            if let Some(dict_ref) = dict.as_mut() {
                attach_seg_dict_view(seg, dim, dict_ref, false)?;
            }
        }
        *out = ok;
        Ok(())
    }
}
unsafe fn attach_seg_dict_view(
    seg: *mut SiftColSegmentC,
    dim: c_int,
    dict: &mut SiftColDictC,
    zero_if_non_str: bool,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is open with a live schema.
    unsafe {
        let sr = &*seg;
        let schema = &*sr.schema;
        let is_str = opt_slice(schema.cols, schema.ncols as usize)[dim as usize].store == SIFT_COLS_STR;
        if is_str {
            let mut cdict = ptr::null_mut();
            seg_try(seg, |eb| sift_rs_cseg_dict(seg, dim, &mut cdict, eb))?;
            let id = (sr.entry.seg_gen << 8) | (dim as u64);
            sift_cdict_view(cdict, id, dict);
        } else if zero_if_non_str {
            *dict = FromZeros::new_zeroed();
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    r: &mut SiftCRollupC,
    dict: *mut SiftColDictC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let ur = &*unit;
        let (mut seg_raw, mut u) = (ptr::null_mut(), 0u32);
        if sift_col_unit_super(unit, &mut seg_raw, &mut u) || !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        let net_dead = sift_col_unit_net_dead(unit);
        let (mut len, mut blob) = (0u32, ptr::null());
        if net_dead != 0 {
            seg_try(seg, |eb| sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb))?;
        } else {
            seg_try(seg, |eb| crate::guard::run_ffi(eb, || sift_rs_cseg_rollup(seg, u, list, &mut len, &mut blob)))?;
        }
        if blob.is_null() {
            *out = false;
            return Ok(());
        }
        let eff_need = if ur.except >= 0 { ptr::null() } else { need };
        if !sift_cpagg_rollup_decode_need((*seg).schema, opt_slice(blob, len as usize), len, mcxt, eff_need, r)
            || r.list != list
        {
            return Err(corrupt_cube(seg, u));
        }
        let rows: u64 = opt_slice(r.count, r.ntuples as usize).iter().map(|&c| u64::from(c)).sum();
        if list < 0 && rows != u64::from(ur.nrows - net_dead) {
            return Err(corrupt_cube(seg, u));
        }
        if ur.except >= 0 {
            let mut x: SiftCRollupC = FromZeros::new_zeroed();
            if !(x_rollup(seg, u, list, mcxt, &raw mut x)? && sift_rs_col_rollup_subtract(r, &raw const x)) {
                *out = false;
                return Ok(());
            }
        }
        let dicts = crate::guard::opt_slice_mut(dict, r.ndims as usize);
        for (j, d) in dicts.iter_mut().enumerate() {
            attach_seg_dict_view(seg, c_int::from(r.dim[j]), d, true)?;
        }
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_pagg_seg_hist(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    out_hd: &mut SiftCHistDimC,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open `SiftColSegmentC` and live `mcxt`.
    let ok = unsafe { seg_hist(seg, u, false, dim, mcxt, None, out_hd)? };
    *out_ok = ok;
    Ok(())
}
pub unsafe fn sift_rs_pagg_unit_preagg_ok(unit: &SiftColUnitC, out: &mut bool) -> Result<(), SiftError> {
    let ok = unsafe { unit_preagg_ok(unit)? };
    *out = ok;
    Ok(())
}
