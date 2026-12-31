use crate::guard::opt_slice_mut;
use crate::xact;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::xid::xid_precedes;
use sift_host::SiftError;
use sift_pg_base::pg::entry::{CallScope, FromPg};
use sift_pg_base::pg::{PgError, pg_entry};
use sift_table_f1::core_gscan_engine::{
    F1LoadRegistry, F1XidFinalMemo, build_gscan_src_map, gscan_win_bounds, load_row_tid, reader_pick_min_sb_part,
};
sift_pg_base::pg_backend_local! {
    static F1_LOADS: RefCell<F1LoadRegistry> = RefCell::new(F1LoadRegistry::default());
}
pub(crate) fn sift_rs_f1_gscan_win_bounds(pos: u32, win_rows: u32, unit_nrows: u32, lo_out: &mut u32, n_out: &mut u32) {
    let (lo, n) = gscan_win_bounds(pos, win_rows, unit_nrows);
    *lo_out = lo;
    *n_out = n;
}
pub(crate) fn sift_rs_f1_gscan_src_map(
    natts: c_int,
    attnos: &[c_int],
    has_path: &[bool],
    ncols: c_int,
    leaf_out: &mut [c_int],
) -> c_int {
    let na = natts.max(0) as usize;
    let _nc = ncols.max(0) as usize;
    let (atts, hp, out) = (attnos, has_path, leaf_out);
    let (leaf, exc) = build_gscan_src_map(na, atts, hp);
    out.copy_from_slice(&leaf);
    exc
}
pub(crate) fn sift_rs_f1_reader_pick_part(have: &[bool], sbs: &[u32], nparts: c_int) -> c_int {
    let _n = nparts.max(0) as usize;
    let (hs, ss) = (have, sbs);
    reader_pick_min_sb_part(hs, ss).map_or(-1, |k| k as i32)
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1XidFinal {
    pub oldest: u32,
    pub xid: u32,
    pub is_final: bool,
    pub _pad: [u8; 3],
}
impl CF1XidFinal {
    /// Whether everybody sees the rows of a transaction.
    pub(crate) fn check(&mut self, xmin: u32) -> Result<bool, SiftError> {
        let mut memo = F1XidFinalMemo { oldest: self.oldest, xid: self.xid, is_final: self.is_final };
        let is_final = memo.eval(xmin, xid_precedes, xact::did_commit)?;
        (self.xid, self.is_final) = (memo.xid, is_final);
        Ok(is_final)
    }
}
impl<'a> FromPg<'a> for &'a mut CF1XidFinal {
    type Raw = *mut CF1XidFinal;
    unsafe fn from_pg(raw: *mut CF1XidFinal, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: the merge passes back the value it was started with.
        Ok(unsafe { &mut *raw })
    }
}
#[pg_entry]
pub(crate) fn sift_rs_f1_xid_final(arg: &mut CF1XidFinal, xmin: u32, _cmin: u32) -> Result<bool, SiftError> {
    arg.check(xmin)
}
pub(crate) fn sift_rs_f1_load_reg_find(relid: u32) -> *mut c_void {
    (F1_LOADS.with(|r| r.borrow().find(relid).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub(crate) fn sift_rs_f1_load_reg_put(relid: u32, load_ptr: *mut c_void, subid: u32) {
    F1_LOADS.with(|r| r.borrow_mut().insert(relid, load_ptr as usize, subid));
}
pub(crate) fn sift_rs_f1_load_reg_del(relid: u32) {
    F1_LOADS.with(|r| r.borrow_mut().remove(relid));
}
pub(crate) unsafe fn sift_rs_f1_load_reg_snap(by_sub: bool, subid: u32, dst: *mut *mut c_void, cap: c_int) -> c_int {
    let list = F1_LOADS.with(|r| {
        let reg = r.borrow();
        if by_sub { reg.snapshot_subxact(subid) } else { reg.snapshot_all() }
    });
    let n = list.len().min(cap.max(0) as usize);
    let out = unsafe { opt_slice_mut(dst, n) };
    for (d, p) in out.iter_mut().zip(&list[..n]) {
        *d = (*p as *mut u8).cast();
    }
    n as i32
}
pub(crate) fn sift_rs_f1_load_row_tid(first_vb: u64, unit_idx: u32, row_idx: u32, vb_out: &mut u32, off_out: &mut u16) {
    let (vb, off) = load_row_tid(first_vb, unit_idx, row_idx);
    *vb_out = vb;
    *off_out = off;
}
