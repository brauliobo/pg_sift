use crate::c::CAbiHost;
use crate::f2::storage::codec::core::export_vec_buf;
use core::ffi::c_void;
use core::ptr;
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SiftScopeListCubeCell, SiftScopeListCubeGroup, SlcRangeSource,
};
use sift_f2_cube::list_cube_dim::{SiftScopeListCubeDimElemCell, SiftScopeListCubeDimPfKey};
use sift_f2_cube::list_cube_pf::SiftScopeListCubePfKey;
/// C-ABI mirror of `SiftScopeListCubeGroup` in `col/f2/cube/list_cube.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListCubeGroup {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad: [u8; 3],
    pub str_leaf: [u16; 3],
    pub val_leaf: [u16; 2],
    pub val_is_float: [u8; 2],
    pub pad2: [u8; 2],
}
impl From<CListCubeGroup> for SiftScopeListCubeGroup {
    fn from(g: CListCubeGroup) -> Self {
        Self {
            parent_leaf: g.parent_leaf,
            nstr: g.nstr,
            nval: g.nval,
            complete: g.complete,
            str_leaf: g.str_leaf,
            val_leaf: g.val_leaf,
            val_is_float: g.val_is_float,
        }
    }
}
#[derive(Debug)]
pub struct RsListCubeBuilder {
    inner: Option<ListCubeBuilder>,
}
impl RsListCubeBuilder {
    pub fn inner_mut(&mut self) -> Option<&mut ListCubeBuilder> {
        self.inner.as_mut()
    }
}
pub fn sift_rs_slc_builder_new(groups: &[CListCubeGroup], ngroups: u16) -> *mut c_void {
    if groups.is_empty() || ngroups == 0 {
        return ptr::null_mut();
    }
    let gs: Vec<SiftScopeListCubeGroup> = groups.iter().copied().map(SiftScopeListCubeGroup::from).collect();
    Box::into_raw(Box::new(RsListCubeBuilder { inner: Some(ListCubeBuilder::new(&gs)) })).cast()
}
pub unsafe fn sift_rs_slc_builder_drop(b: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(b.cast::<RsListCubeBuilder>()) };
}
pub unsafe fn sift_rs_slc_builder_invalidate(b: *mut c_void, group_idx: u8) {
    if b.is_null() {
        return;
    }
    if let Some(bld) = unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() } {
        bld.invalidate(group_idx);
    }
}
pub unsafe fn sift_rs_slc_builder_set_day_bucketed(b: *mut c_void, yes: bool) {
    if b.is_null() {
        return;
    }
    if let Some(bld) = unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() } {
        bld.set_day_bucketed(yes);
    }
}
pub unsafe fn sift_rs_slc_builder_set_group_bins(b: *mut c_void, group_idx: u8, val_idx: usize, cuts: [f64; 2]) {
    if b.is_null() {
        return;
    }
    if let Some(bld) = unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() } {
        bld.set_group_bins(group_idx, val_idx, cuts);
    }
}
pub unsafe fn sift_rs_slc_builder_add_fact(
    b: *mut c_void,
    group_idx: u8,
    scope_key: i64,
    member_id: i64,
    day: i32,
    elem_strs: &[[Option<&[u8]>; 3]],
    elem_vals: &[[Option<f64>; 2]],
) {
    if b.is_null() {
        return;
    }
    if let Some(bld) = unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() } {
        bld.add_fact(group_idx, scope_key, member_id, day, elem_strs, elem_vals);
    }
}
pub fn slc_read_key_cells<S: SlcRangeSource>(
    r: &ListCubeReader<S>,
    scope_key: i64,
) -> Result<Vec<SiftScopeListCubeCell>, sift_host::SiftError> {
    r.read_key(scope_key, Some(&CAbiHost))
}
pub fn slc_read_pf_key<S: SlcRangeSource>(
    r: &ListCubeReader<S>,
    scope_key: i64,
) -> Result<Option<SiftScopeListCubePfKey>, sift_host::SiftError> {
    r.read_pf_key(scope_key, Some(&CAbiHost))
}
pub fn slc_read_dim_elem_key<S: SlcRangeSource>(
    r: &ListCubeReader<S>,
    scope_key: i64,
) -> Result<Vec<SiftScopeListCubeDimElemCell>, sift_host::SiftError> {
    r.read_dim_elem_key(scope_key, Some(&CAbiHost))
}
pub fn slc_read_dim_pf_key<S: SlcRangeSource>(
    r: &ListCubeReader<S>,
    scope_key: i64,
) -> Result<Option<SiftScopeListCubeDimPfKey>, sift_host::SiftError> {
    r.read_dim_pf_key(scope_key, Some(&CAbiHost))
}
pub unsafe fn sift_rs_slc_builder_finish(
    b: *mut c_void,
    wrote_out: &mut bool,
    out_ptr: &mut *mut u8,
    out_len: &mut usize,
    out_cap: &mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *wrote_out = false;
        if b.is_null() {
            export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
            return Ok(());
        }
        let Some(bld) = (*b.cast::<RsListCubeBuilder>()).inner.take() else {
            export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
            return Ok(());
        };
        let buf = bld.finish(Some(&CAbiHost))?;
        export_opt_cube(buf, wrote_out, out_ptr, out_len, out_cap);
        Ok(())
    }
}
unsafe fn export_opt_cube(
    res: Option<Vec<u8>>,
    wrote_out: &mut bool,
    out_ptr: &mut *mut u8,
    out_len: &mut usize,
    out_cap: &mut usize,
) {
    unsafe {
        let (wrote, buf) = match res {
            Some(b) => (true, b),
            None => (false, Vec::new()),
        };
        if wrote {
            *wrote_out = true;
        }
        export_vec_buf(buf, out_ptr, out_len, out_cap);
    }
}
