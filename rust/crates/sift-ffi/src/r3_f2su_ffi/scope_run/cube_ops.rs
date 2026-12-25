//! Direct Rust wrappers over `f2a_cube_ffi` and `f2b_scope_ffi` (thin PG-leaf
//! wrappers live in `pg_ops.rs`).

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;

use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2a_cube_ffi::abi::{
    SiftScopeDictMapC, SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeRowsC,
};
use crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds;
use crate::r3_f2su_ffi::Datum;

use super::pg_leaf::{cstring_to_text, pg_pfree, scope_view};

#[inline]
pub unsafe fn scube_init(
    dst: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe {
        crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_init(
            dst.cast(),
            *(&raw const shape).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}

#[inline]
pub unsafe fn scube_free(c: *mut SiftScopeCubeAccC) {
    if !c.is_null() {
        unsafe { crate::f2a_cube_ffi::cube::sift_scube_free(c.cast()) };
    }
}

#[inline]
pub unsafe fn scube_copy(dst: *mut SiftScopeCubeAccC, src: *const SiftScopeCubeAccC) {
    unsafe { crate::f2a_cube_ffi::cube::sift_scube_copy(dst.cast(), src.cast()) };
}

#[inline]
pub unsafe fn scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe {
        crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_merge(dst.cast(), src.cast(), ptr::null(), err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}

#[inline]
pub unsafe fn scube_flatten_leaves(c: *mut SiftScopeCubeAccC) {
    unsafe { crate::f2a_cube_ffi::dayblock::sift_scube_flatten_leaves(c.cast()) };
}

#[inline]
pub fn scube_none() -> *const SiftScopeCubeAccC {
    crate::f2a_cube_ffi::cube::sift_scube_none().cast()
}

#[inline]
pub unsafe fn scube_distinct(c: *const SiftScopeCubeAccC, d: u32) -> u32 {
    unsafe { crate::f2a_cube_ffi::cube::sift_scube_distinct(c.cast(), d) }
}

#[inline]
pub unsafe fn scube_dset_ids(c: *const SiftScopeCubeAccC, d: u32, n_out: *mut u32) -> *const i64 {
    unsafe { crate::f2a_cube_ffi::cube::sift_scube_dset_ids(c.cast(), d, n_out) }
}

#[inline]
pub unsafe fn scube_dset_append(cube: *mut SiftScopeCubeAccC, d: u32, ids: *const i64, n: u32) {
    unsafe { crate::f2a_cube_ffi::cube::sift_scube_dset_append(cube.cast(), d, ids, n) };
}

pub unsafe fn scube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const CSiftScopeQueryNeeds,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut tok = false;
    let st = unsafe {
        crate::f2a_cube_ffi::delta::sift_rs_f2a_scope_cube_take_out(
            acc.cast(),
            sub.cast(),
            q.cast(),
            &mut tok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(tok)
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn smonth_add_row(
    mt: *mut SiftScopeMonthTableC,
    mo: i32,
    sh: SiftScopeShapeC,
    rows: *const SiftScopeRowsC,
    idx: u32,
    dmap: *const SiftScopeDictMapC,
    cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut mc_ptr = ptr::null_mut();
    let st = unsafe {
        crate::f2a_cube_ffi::cube::sift_rs_f2a_smonth_get(
            mt,
            mo,
            *(&raw const sh).cast(),
            &mut mc_ptr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let st = unsafe {
        crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_add_row(mc_ptr, rows, idx, dmap, cut, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}

pub unsafe fn scube_add_row_checked(
    dst: *mut SiftScopeCubeAccC,
    rows: *const SiftScopeRowsC,
    idx: u32,
    dmap: *const SiftScopeDictMapC,
    cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe {
        crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_add_row(dst.cast(), rows, idx, dmap, cut, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}

pub unsafe fn scope_months_live_vec(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    entity: *const c_void,
    err: *mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    let (mut m_ptr, mut nm) = (ptr::null_mut::<i32>(), 0u32);
    let st = unsafe {
        crate::f2a_cube_ffi::delta::sift_rs_f2a_scope_months_live(
            meta,
            root,
            entity.cast(),
            &mut m_ptr,
            &mut nm,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let out = unsafe { crate::guard::opt_slice(m_ptr, nm as usize) }.to_vec();
    unsafe { pg_pfree(m_ptr.cast()) };
    Ok(out)
}

pub unsafe fn scope_overlay_classify_checked(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    key: i64,
    entity: *const c_void,
    changed: *const i64,
    nchanged: u32,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeEditC, SiftStatus> {
    let mut ed: SiftScopeEditC = unsafe { core::mem::zeroed() };
    let st = unsafe {
        crate::f2a_cube_ffi::overlay::sift_rs_f2a_scope_overlay_classify(
            meta.cast(),
            root,
            key,
            entity.cast(),
            changed,
            ptr::null(),
            nchanged,
            &mut ed,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ed)
    }
}

pub unsafe fn scope_root_ordinal_checked(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if root.is_null() {
        return Ok(u32::MAX);
    }
    let mut ord = u32::MAX;
    let st = unsafe {
        crate::f2a_cube_ffi::object::sift_rs_f2a_scope_root_ordinal(meta, root, &mut ord, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ord)
    }
}

pub unsafe fn scope_excl_cube_checked(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    mo_or_yr: i32,
    is_year: bool,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = if is_year {
        unsafe {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_year_cube(
                meta.cast(),
                key_ord,
                mo_or_yr,
                false,
                out.cast(),
                &mut got,
                err,
            )
        }
    } else {
        unsafe {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_cube(
                meta.cast(),
                key_ord,
                mo_or_yr,
                false,
                out.cast(),
                &mut got,
                err,
            )
        }
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}

pub unsafe fn scope_dict_get_raw(
    meta: *const SiftScopeMetaC,
    code: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<(*const c_char, u32, *mut c_char)>, SiftStatus> {
    let (mut len, mut owned, mut s_ptr) = (0u32, ptr::null_mut::<c_char>(), ptr::null::<c_char>());
    let st = unsafe {
        crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_get(
            meta.cast(),
            code,
            &mut len,
            &mut owned,
            &mut s_ptr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { pg_pfree(owned.cast()) };
        return Err(st);
    }
    if s_ptr.is_null() {
        unsafe { pg_pfree(owned.cast()) };
        return Ok(None);
    }
    Ok(Some((s_ptr, len, owned)))
}

pub unsafe fn scope_dict_text(
    meta: *const SiftScopeMetaC,
    code: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<Datum>, SiftStatus> {
    let Some((s_ptr, len, owned)) = (unsafe { scope_dict_get_raw(meta, code, err)? }) else {
        return Ok(None);
    };
    let res = unsafe { cstring_to_text(s_ptr, len as i32, err) };
    unsafe { pg_pfree(owned.cast()) };
    res.map(Some)
}

pub unsafe fn scope_dict_find(
    meta: *const SiftScopeMetaC,
    s: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    let mut code = -1i64;
    let st = unsafe {
        crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_find(meta.cast(), s, len, &mut code, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(code)
    }
}

pub unsafe fn scope_dict_count(
    meta: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut n = 0u32;
    let st = unsafe {
        crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_count(meta.cast(), &mut n, err)
    };
    if st != SiftStatus::Ok { Err(st) } else { Ok(n) }
}

pub unsafe fn scope_key_cube(
    sc: *mut c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    out: *mut SiftScopeCubeAccC,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::f2b_scope_ffi::delta_serve::sift_rs_f2b_scope_key_cube(
            sc,
            key,
            q,
            out.cast(),
            exact_out,
            &mut got,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}

pub unsafe fn scope_window_cube(
    sc: *mut c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::f2b_scope_ffi::delta_serve::sift_rs_f2b_scope_window_cube(
            sc,
            key,
            q,
            lo,
            hi,
            out.cast(),
            &mut got,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn scope_entity_month_cube(
    meta: *const SiftScopeMetaC,
    eid: i64,
    mo_lo: i32,
    mo_hi: i32,
    include_live: bool,
    include_excl: bool,
    shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_scope_entity_month_cube(
            meta,
            eid,
            mo_lo,
            mo_hi,
            include_live,
            include_excl,
            *(&raw const shape).cast(),
            out.cast(),
            &mut got,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}

pub unsafe fn scope_entity_months_vec(
    meta: *const SiftScopeMetaC,
    eid: i64,
    incl_excl: bool,
    err: *mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    let mut mbuf = [0i32; 512];
    let mut ngot = 0u32;
    let st = unsafe {
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_scope_entity_months(
            meta,
            eid,
            true,
            incl_excl,
            mbuf.as_mut_ptr(),
            mbuf.len() as u32,
            &mut ngot,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if (ngot as usize) <= mbuf.len() {
        return Ok(mbuf[..ngot as usize].to_vec());
    }
    let mut big = vec![0i32; ngot as usize];
    let mut g2 = 0u32;
    let st = unsafe {
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_scope_entity_months(
            meta,
            eid,
            true,
            incl_excl,
            big.as_mut_ptr(),
            ngot,
            &mut g2,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    big.truncate(g2 as usize);
    Ok(big)
}

pub unsafe fn scope_l2_find(
    meta: *const SiftScopeMetaC,
    key: i64,
    scratch: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL2RootC, SiftStatus> {
    let mut out = ptr::null();
    let st = unsafe {
        crate::f2a_cube_ffi::object::sift_rs_f2a_scope_l2_find_ord(
            meta,
            key,
            scratch,
            ptr::null_mut(),
            &mut out,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}

pub unsafe fn scope_root_at(
    meta: *const SiftScopeMetaC,
    ord: u32,
    scratch: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL2RootC, SiftStatus> {
    let st =
        unsafe { crate::f2a_cube_ffi::abi::sift_f2a_scope_root_at(meta.cast(), ord, scratch, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(scratch.cast_const())
    }
}

pub unsafe fn scope_root_at_or_find(
    sc: *const c_void,
    by_idx: bool,
    arg: i64,
    scratch: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<Option<i64>, SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let got = if by_idx {
        unsafe { scope_root_at(sv.meta, arg as u32, scratch, err)? }
    } else {
        unsafe { scope_l2_find(sv.meta, arg, scratch, err)? }
    };
    if got.is_null() {
        return Ok(None);
    }
    if got != scratch.cast_const() {
        unsafe { *scratch = *got };
    }
    Ok(Some(unsafe { (*got).scope_key }))
}

pub fn _unused_marker() -> (i32, SiftScopeNeedMaskC) {
    (SIFT_SCOPE_NO_MONTH, SiftScopeNeedMaskC::default())
}
