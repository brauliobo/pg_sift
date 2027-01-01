use crate::dml::load_exec::LoadState;
use crate::xact;
use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use sift_abi::xid::xid_precedes;
use sift_host::SiftError;
use sift_pg_base::pg::pg_entry;
use sift_table_f1::core_gscan_engine::{
    F1LoadRegistry, F1XidFinalMemo, build_gscan_src_map, gscan_win_bounds, load_row_tid, reader_pick_min_sb_part,
};
use std::rc::Rc;
sift_pg_base::pg_backend_local! {
    static F1_LOADS: Cell<Loads> = Cell::new(Loads::default());
}
type Loads = F1LoadRegistry<Rc<RefCell<LoadState>>>;
fn with_loads<R>(f: impl FnOnce(&mut Loads) -> R) -> R {
    F1_LOADS.with(|cell| {
        let mut loads = cell.take();
        let out = f(&mut loads);
        cell.set(loads);
        out
    })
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
#[pg_entry]
pub(crate) fn sift_rs_f1_xid_final(arg: &mut CF1XidFinal, xmin: u32, _cmin: u32) -> Result<bool, SiftError> {
    arg.check(xmin)
}
pub(crate) fn with_load_state<R>(relid: u32, f: impl FnOnce(&mut LoadState) -> R) -> Option<R> {
    let entry = with_loads(|r| r.find(relid).cloned())?;
    let mut state = entry.borrow_mut();
    sift_pg_base::fault_point!();
    Some(f(&mut state))
}
/// Forgets the load of a (sub)transaction that aborts, and returns it unless a row write still has it: one that never
/// returns, because the process exits. An abort does not judge that.
pub(crate) fn load_reg_forget(relid: u32) -> Option<LoadState> {
    with_loads(|r| r.take(relid).and_then(Rc::into_inner).map(RefCell::into_inner))
}
pub(crate) fn load_reg_put(relid: u32, state: LoadState, subid: u32) {
    with_loads(|r| r.insert(relid, Rc::new(RefCell::new(state)), subid));
}
pub(crate) fn load_reg_take_relid(relid: u32) -> Result<Option<LoadState>, SiftError> {
    with_loads(|reg| {
        if reg.find(relid).is_some_and(|load| Rc::strong_count(load) != 1) {
            return Err(SiftError::invariant("cannot finish a load while writing a row"));
        }
        Ok(reg.take(relid).and_then(Rc::into_inner).map(RefCell::into_inner))
    })
}
pub(crate) fn load_reg_relids(subid: Option<u32>) -> Vec<u32> {
    with_loads(|r| r.relids(subid))
}
pub(crate) fn sift_rs_f1_load_row_tid(first_vb: u64, unit_idx: u32, row_idx: u32, vb_out: &mut u32, off_out: &mut u16) {
    let (vb, off) = load_row_tid(first_vb, unit_idx, row_idx);
    *vb_out = vb;
    *off_out = off;
}
