use crate::f2::cube::abi::{
    SiftScopeDictMapC, SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopeRowsC,
};
use crate::f2::scope::common::Datum;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::pg::{cstring_to_text, pg_pfree, scope_view};
use crate::shared::{SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::{HostScope, HostScopeEntity, SiftErrBuf, SiftStatus};
#[inline]
pub unsafe fn scube_init(
    dst: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_init(dst, *&raw const shape, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
#[inline]
pub unsafe fn scube_free(c: *mut SiftScopeCubeAccC) {
    if !c.is_null() {
        unsafe { crate::f2::cube::cube::sift_scube_free(c) };
    }
}
#[inline]
pub unsafe fn scube_copy(dst: *mut SiftScopeCubeAccC, src: *const SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::cube::sift_scube_copy(dst, src) };
}
#[inline]
pub unsafe fn scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_merge(dst, src, ptr::null(), err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
#[inline]
pub unsafe fn scube_flatten_leaves(c: *mut SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::dayblock::sift_scube_flatten_leaves(c) };
}
pub(crate) use crate::f2::cube::cube::sift_scube_distinct as scube_distinct;
pub(crate) use crate::f2::cube::cube::sift_scube_dset_ids as scube_dset_ids;
pub(crate) use crate::f2::cube::cube::sift_scube_none as scube_none;
#[inline]
pub unsafe fn scube_dset_append(cube: *mut SiftScopeCubeAccC, d: u32, ids: *const i64, n: u32) {
    unsafe { crate::f2::cube::cube::sift_scube_dset_append(cube, d, ids, n) };
}
pub unsafe fn scube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const CSiftScopeQueryNeeds,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut tok = false;
    let st = unsafe {
        crate::f2::cube::delta::sift_rs_f2a_scope_cube_take_out(acc, sub, q.cast(), &mut tok, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(tok)
    }
}
#[derive(Debug)]
pub struct SmonthAddRowArgs {
    pub cut: *const [f64; 2],
    pub err: *mut SiftErrBuf,
}
impl SmonthAddRowArgs {
    #[inline(always)]
    pub fn new(cut: *const [f64; 2], err: *mut SiftErrBuf) -> Self {
        Self { cut, err }
    }
}

pub unsafe fn smonth_add_row(
    mt: *mut SiftScopeMonthTableC,
    mo: i32,
    sh: SiftScopeShapeC,
    rows: *const SiftScopeRowsC,
    idx: u32,
    dmap: *const SiftScopeDictMapC,
    SmonthAddRowArgs { cut, err }: SmonthAddRowArgs,
) -> Result<(), SiftStatus> {
    unsafe {
        let mut mc_ptr = ptr::null_mut();
        crate::check_status(crate::f2::cube::cube::sift_rs_f2a_smonth_get(
            mt,
            mo,
            *&raw const sh,
            &mut mc_ptr,
            err,
        ))?;
        let st =
            crate::f2::cube::cube::sift_rs_f2a_scube_add_row(mc_ptr, rows, idx, dmap, cut, err);
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(())
        }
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
    let st =
        unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_add_row(dst, rows, idx, dmap, cut, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
pub unsafe fn scope_months_live_vec(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    entity: *const HostScopeEntity,
    err: &mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    unsafe {
        let (mut m_ptr, mut nm) = (ptr::null_mut::<i32>(), 0u32);
        crate::check_status(crate::f2::cube::delta::sift_rs_f2a_scope_months_live(
            meta, root, entity, &mut m_ptr, &mut nm, err,
        ))?;
        let out = (crate::guard::opt_slice(m_ptr, nm as usize)).to_vec();
        pg_pfree(m_ptr);
        Ok(out)
    }
}
pub unsafe fn scope_overlay_classify_checked(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    key: i64,
    entity: *const HostScopeEntity,
    changed: *const i64,
    nchanged: u32,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeEditC, SiftStatus> {
    unsafe {
        let mut ed = SiftScopeEditC::default();
        let st = crate::f2::cube::overlay::sift_rs_f2a_scope_overlay_classify(
            crate::f2::cube::overlay::SiftRsF2aScopeOverlayClassifyArgs {
                m: meta,
                r: root,
                key,
                e: entity,
                changed,
                kept: ptr::null(),
                n: nchanged,
                out: &mut ed,
                err,
            },
        );
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(ed)
        }
    }
}
pub unsafe fn scope_root_ordinal_checked(
    meta: *const SiftScopeMetaC,
    root: *const SiftScopeL2RootC,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if root.is_null() {
        return Ok(u32::MAX);
    }
    let mut ord = u32::MAX;
    let st = unsafe {
        crate::f2::cube::object::sift_rs_f2a_scope_root_ordinal(&*meta, root, &mut ord, err)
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
    out: &mut SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut got = false;
        let st = if is_year {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube(
                meta, key_ord, mo_or_yr, false, out, &mut got, err,
            )
        } else {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube(
                meta, key_ord, mo_or_yr, false, out, &mut got, err,
            )
        };
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(got)
        }
    }
}
pub unsafe fn scope_dict_get_raw(
    meta: *const SiftScopeMetaC,
    code: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<(*const c_char, u32, *mut c_char)>, SiftStatus> {
    unsafe {
        let (mut len, mut owned, mut s_ptr) =
            (0u32, ptr::null_mut::<c_char>(), ptr::null::<c_char>());
        let st = crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get(
            meta.cast(),
            code,
            &mut len,
            &mut owned,
            &mut s_ptr,
            err,
        );
        if st != SiftStatus::Ok {
            pg_pfree(owned);
            return Err(st);
        }
        if s_ptr.is_null() {
            pg_pfree(owned);
            return Ok(None);
        }
        Ok(Some((s_ptr, len, owned)))
    }
}
pub unsafe fn scope_dict_text(
    meta: *const SiftScopeMetaC,
    code: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<Datum>, SiftStatus> {
    unsafe {
        let Some((s_ptr, len, owned)) = scope_dict_get_raw(meta, code, err)? else {
            return Ok(None);
        };
        let res = cstring_to_text(s_ptr, len as i32, err);
        pg_pfree(owned);
        res.map(Some)
    }
}
pub unsafe fn scope_dict_find(
    meta: *const SiftScopeMetaC,
    s: *const c_char,
    len: u32,
    err: &mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    let mut code = -1i64;
    let st = unsafe {
        crate::f2::cube::sdict::sift_rs_f2a_scope_dict_find(meta.cast(), s, len, &mut code, err)
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(code)
    }
}
pub unsafe fn scope_dict_count(
    meta: *const SiftScopeMetaC,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut n = 0u32;
    let st =
        unsafe { crate::f2::cube::sdict::sift_rs_f2a_scope_dict_count(meta.cast(), &mut n, err) };
    if st != SiftStatus::Ok { Err(st) } else { Ok(n) }
}
pub unsafe fn scope_key_cube(
    sc: *mut HostScope,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    out: *mut SiftScopeCubeAccC,
    exact_out: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::scope::store::delta::serve::sift_rs_f2b_scope_key_cube(
                sc,
                key,
                q,
                out.cast(),
                exact_out,
                &mut got,
            )
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}
pub unsafe fn scope_window_cube(
    sc: *mut HostScope,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::scope::store::delta::serve::sift_rs_f2b_scope_window_cube(
                sc,
                key,
                q,
                lo,
                hi,
                out.cast(),
                &mut got,
            )
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}
#[derive(Debug)]
pub struct ScopeEntityMonthCubeArgs {
    pub meta: *const SiftScopeMetaC,
    pub eid: i64,
    pub mo_lo: i32,
    pub mo_hi: i32,
    pub include_live: bool,
    pub include_excl: bool,
    pub shape: SiftScopeShapeC,
    pub out: *mut SiftScopeCubeAccC,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn scope_entity_month_cube(
    ScopeEntityMonthCubeArgs {
        meta,
        eid,
        mo_lo,
        mo_hi,
        include_live,
        include_excl,
        shape,
        out,
        err,
    }: ScopeEntityMonthCubeArgs,
) -> Result<bool, SiftStatus> {
    let mut got = false;
    let st = unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_month_cube(
            crate::f2::cube::ent_month_read::SiftRsF2aScopeEntityMonthCubeArgs {
                m: meta,
                entity_id: eid,
                month_lo: mo_lo,
                month_hi: mo_hi,
                include_live,
                include_excl,
                _shape: *&raw const shape,
                out,
                ok_out: &mut got,
                err,
            },
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(got)
    }
}
pub unsafe fn scope_entity_months_vec(
    meta: &SiftScopeMetaC,
    eid: i64,
    incl_excl: bool,
    err: *mut SiftErrBuf,
) -> Result<Vec<i32>, SiftStatus> {
    unsafe {
        let mut mbuf = [0i32; 512];
        let mut ngot = 0u32;
        crate::check_status(
            crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_months(
                meta,
                eid,
                true,
                incl_excl,
                mbuf.as_mut_ptr(),
                mbuf.len() as u32,
                crate::f2::cube::ent_month_read::SiftRsF2aScopeEntityMonthsArgs {
                    n_out: &mut ngot,
                    err,
                },
            ),
        )?;
        if (ngot as usize) <= mbuf.len() {
            return Ok(mbuf[..ngot as usize].to_vec());
        }
        let mut big = vec![0i32; ngot as usize];
        let mut g2 = 0u32;
        crate::check_status(
            crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_months(
                meta,
                eid,
                true,
                incl_excl,
                big.as_mut_ptr(),
                ngot,
                crate::f2::cube::ent_month_read::SiftRsF2aScopeEntityMonthsArgs {
                    n_out: &mut g2,
                    err,
                },
            ),
        )?;
        big.truncate(g2 as usize);
        Ok(big)
    }
}
pub unsafe fn scope_l2_find(
    meta: &SiftScopeMetaC,
    key: i64,
    scratch: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL2RootC, SiftStatus> {
    let mut out = ptr::null();
    let st = unsafe {
        crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord(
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
    let st = unsafe { crate::f2::cube::abi::sift_f2a_scope_root_at(meta, ord, scratch, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(scratch.cast_const())
    }
}
pub unsafe fn scope_root_at_or_find(
    sc: *const HostScope,
    by_idx: bool,
    arg: i64,
    scratch: *mut SiftScopeL2RootC,
    err: &mut SiftErrBuf,
) -> Result<Option<i64>, SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        let got = if by_idx {
            scope_root_at(sv.meta, arg as u32, scratch, err)?
        } else {
            scope_l2_find(&*sv.meta, arg, scratch, err)?
        };
        if got.is_null() {
            return Ok(None);
        }
        if got != scratch.cast_const() {
            *scratch = *got;
        }
        Ok(Some((*got).scope_key))
    }
}
