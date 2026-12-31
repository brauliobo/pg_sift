use crate::f2::cube::abi::{SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthTableC, SiftScopeRowsC};
use crate::f2::scope::common::Datum;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::pg::{cstring_to_text, pg_pfree};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostScopeEntity;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;

/// A cube that frees its measures, groups and sets.
#[derive(Debug, Default)]
pub(crate) struct OwnedCube(pub(super) SiftScopeCubeAccC);

impl OwnedCube {
    /// A cube of `row_count` rows with these measures and without groups.
    pub(crate) fn with_leaves(
        shape: SiftScopeShapeC,
        row_count: u64,
        leaves: &[SiftScopeLeafAggC],
    ) -> Result<Self, SiftError> {
        let mut cube = Self::default();
        // SAFETY: initializes an empty cube in place; its measures are then as many as the shape says, or null.
        let own = unsafe {
            scube_init(&mut cube.0, shape)?;
            opt_slice_mut(cube.0.leaf, usize::from(shape.nmeas))
        };
        if own.len() != leaves.len() {
            return Err(SiftError::oom("out of memory for the measures of a scope cube", ""));
        }
        own.copy_from_slice(leaves);
        cube.0.row_count = row_count;
        Ok(cube)
    }

    /// The cube for a reader that fills it.
    ///
    /// # Safety
    /// What the reader leaves is an initialized cube that shares no table with another one.
    pub(crate) unsafe fn raw_mut(&mut self) -> &mut SiftScopeCubeAccC {
        &mut self.0
    }

    /// Adds the distinct values of set `d`, or `None` when there are too many to keep.
    pub(crate) fn add_dset(&mut self, d: usize, ids: Option<&[i64]>) {
        // SAFETY: the cube owns its sets and `d` is checked against them.
        unsafe { scube_dset_append(&mut self.0, d as u32, ids) };
    }

    pub(crate) fn merge(&mut self, other: &Self) -> Result<(), SiftError> {
        // SAFETY: both cubes are initialized, and they are distinct.
        unsafe { scube_merge(&mut self.0, &other.0) }
    }
}

impl core::ops::Deref for OwnedCube {
    type Target = SiftScopeCubeAccC;
    fn deref(&self) -> &SiftScopeCubeAccC {
        &self.0
    }
}

impl Drop for OwnedCube {
    fn drop(&mut self) {
        // SAFETY: the cube is empty or owns its tables.
        unsafe { scube_free(&mut self.0) };
    }
}

#[inline]
pub unsafe fn scube_init(dst: &mut SiftScopeCubeAccC, shape: SiftScopeShapeC) -> Result<(), SiftError> {
    unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_init(dst, *&raw const shape) }
}

#[inline]
pub unsafe fn scube_free(c: &mut SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::cube::sift_scube_free(c) };
}

#[inline]
pub unsafe fn scube_copy(dst: &mut SiftScopeCubeAccC, src: &SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::cube::sift_scube_copy(dst, src) };
}

#[inline]
pub unsafe fn scube_merge(dst: &mut SiftScopeCubeAccC, src: &SiftScopeCubeAccC) -> Result<(), SiftError> {
    unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_merge(dst, src) }
}

#[inline]
pub unsafe fn scube_flatten_leaves(c: &mut SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::dayblock::sift_scube_flatten_leaves(c) };
}

pub(crate) use crate::f2::cube::cube::sift_scube_distinct as scube_distinct;
pub(crate) use crate::f2::cube::cube::sift_scube_dset_ids as scube_dset_ids;
pub(crate) use crate::f2::cube::cube::sift_scube_none as scube_none;

#[inline]
pub unsafe fn scube_dset_append(cube: &mut SiftScopeCubeAccC, d: u32, ids: Option<&[i64]>) {
    let (from, n) = ids.map_or((ptr::null(), 1), |s| (s.as_ptr(), s.len() as u32));
    unsafe { crate::f2::cube::cube::sift_scube_dset_append(cube, d, from, n) };
}

pub unsafe fn scube_take_out(
    acc: &mut SiftScopeCubeAccC,
    sub: &SiftScopeCubeAccC,
    q: &CSiftScopeQueryNeeds,
) -> Result<bool, SiftError> {
    let mut tok = false;
    unsafe { crate::f2::cube::delta::sift_rs_f2a_scope_cube_take_out(acc, sub, ptr::from_ref(q).cast(), &mut tok) }?;
    Ok(tok)
}

pub unsafe fn smonth_add_row(
    mt: &mut SiftScopeMonthTableC,
    mo: i32,
    sh: SiftScopeShapeC,
    rows: &SiftScopeRowsC,
    idx: u32,
    cut: Option<&[f64; 2]>,
) -> Result<(), SiftError> {
    let cut_p = cut.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let mut mc_ptr = ptr::null_mut();
        crate::f2::cube::cube::sift_rs_f2a_smonth_get(mt, mo, *&raw const sh, &mut mc_ptr)?;
        crate::f2::cube::cube::sift_rs_f2a_scube_add_row(mc_ptr, rows, idx, cut_p)
    }
}

pub unsafe fn scube_add_row_checked(
    dst: &mut SiftScopeCubeAccC,
    rows: &SiftScopeRowsC,
    idx: u32,
    cut: Option<&[f64; 2]>,
) -> Result<(), SiftError> {
    let cut_p = cut.map_or(ptr::null(), ptr::from_ref);
    unsafe { crate::f2::cube::cube::sift_rs_f2a_scube_add_row(dst, rows, idx, cut_p) }
}

pub unsafe fn scope_months_live_vec(
    meta: &SiftScopeMetaC,
    root: &SiftScopeL2RootC,
    entity: Option<&HostScopeEntity>,
) -> Result<Vec<i32>, SiftError> {
    let ent_p = entity.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let (mut m_ptr, mut nm) = (ptr::null_mut::<i32>(), 0u32);
        crate::f2::cube::delta::sift_rs_f2a_scope_months_live(meta, root, ent_p, &mut m_ptr, &mut nm)?;
        let out = crate::guard::opt_slice(m_ptr, nm as usize).to_vec();
        pg_pfree(m_ptr);
        Ok(out)
    }
}

pub unsafe fn scope_overlay_classify_checked(
    meta: &SiftScopeMetaC,
    root: Option<&SiftScopeL2RootC>,
    key: i64,
    entity: Option<&HostScopeEntity>,
    changed: &[i64],
) -> Result<SiftScopeEditC, SiftError> {
    let root_p = root.map_or(ptr::null(), ptr::from_ref);
    let ent_p = entity.map_or(ptr::null(), ptr::from_ref);
    let changed_p = if changed.is_empty() { ptr::null() } else { changed.as_ptr() };
    let mut ed = SiftScopeEditC::default();
    unsafe {
        crate::f2::cube::overlay::sift_rs_f2a_scope_overlay_classify(
            meta,
            root_p,
            key,
            ent_p,
            changed_p,
            ptr::null(),
            changed.len() as u32,
            &mut ed,
        )?;
    }
    Ok(ed)
}

pub fn scope_root_ordinal_checked(meta: &SiftScopeMetaC, root: Option<&SiftScopeL2RootC>) -> Result<u32, SiftError> {
    let Some(root) = root else {
        return Ok(u32::MAX);
    };
    crate::f2::cube::object::sift_rs_f2a_scope_root_ordinal(meta, root)
}

pub unsafe fn scope_excl_cube_checked(
    meta: &SiftScopeMetaC,
    key_ord: u32,
    mo_or_yr: i32,
    is_year: bool,
    out: &mut SiftScopeCubeAccC,
) -> Result<bool, SiftError> {
    let mut got = false;
    if is_year {
        unsafe {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube(
                meta, key_ord, mo_or_yr, false, out, &mut got,
            )
        }?;
    } else {
        unsafe {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube(meta, key_ord, mo_or_yr, false, out, &mut got)
        }?;
    }
    Ok(got)
}

pub unsafe fn scope_dict_text(meta: &SiftScopeMetaC, code: u32) -> Result<Option<Datum>, SiftError> {
    unsafe {
        let text = crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get(meta, code)?;
        text.map(|s| cstring_to_text(s.as_ptr().cast(), s.len() as i32)).transpose()
    }
}

pub fn scope_dict_find(meta: &SiftScopeMetaC, s: &[u8]) -> Result<i64, SiftError> {
    let code = crate::f2::cube::sdict::sift_rs_f2a_scope_dict_find(meta, s)?;
    Ok(code.map_or(-1, i64::from))
}

pub fn scope_dict_count(meta: &SiftScopeMetaC) -> Result<u32, SiftError> {
    crate::f2::cube::sdict::sift_rs_f2a_scope_dict_count(meta)
}

pub unsafe fn scope_entity_month_cube(
    meta: &SiftScopeMetaC,
    eid: i64,
    mo_lo: i32,
    mo_hi: i32,
    include_live: bool,
    include_excl: bool,
    shape: SiftScopeShapeC,
    out: &mut SiftScopeCubeAccC,
) -> Result<bool, SiftError> {
    let mut got = false;
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_month_cube(
            &*meta,
            eid,
            mo_lo,
            mo_hi,
            include_live,
            include_excl,
            *&raw const shape,
            out,
            &mut got,
        )
    }?;
    Ok(got)
}

pub fn scope_entity_months_vec(meta: &SiftScopeMetaC, eid: i64, incl_excl: bool) -> Result<Vec<i32>, SiftError> {
    let mut mbuf = [0i32; 512];
    let mut ngot = 0u32;
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_months(
            meta,
            eid,
            true,
            incl_excl,
            mbuf.as_mut_ptr(),
            mbuf.len() as u32,
            &mut ngot,
        )?;
    }
    if (ngot as usize) <= mbuf.len() {
        return Ok(mbuf[..ngot as usize].to_vec());
    }
    let mut big = vec![0i32; ngot as usize];
    let mut g2 = 0u32;
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_months(
            meta,
            eid,
            true,
            incl_excl,
            big.as_mut_ptr(),
            ngot,
            &mut g2,
        )?;
    }
    big.truncate(g2 as usize);
    Ok(big)
}

pub fn scope_l2_find(meta: &SiftScopeMetaC, key: i64) -> Result<Option<SiftScopeL2RootC>, SiftError> {
    Ok(crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord(meta, key)?.map(|(_, root)| root))
}

pub fn scope_root_at(meta: &SiftScopeMetaC, ord: u32) -> Result<SiftScopeL2RootC, SiftError> {
    crate::f2::cube::object::root_at(meta, ord)
}

/// Reads the root of a key, or the one at an ordinal, into `root`, and returns its key.
pub(crate) fn scope_root_at_or_find(
    sc: &ScopeHandle,
    by_idx: bool,
    arg: i64,
    root: &mut SiftScopeL2RootC,
) -> Result<Option<i64>, SiftError> {
    let meta = sc.meta();
    let got = if by_idx { Some(scope_root_at(meta, arg as u32)?) } else { scope_l2_find(meta, arg)? };
    Ok(got.map(|r| {
        *root = r;
        r.scope_key
    }))
}
