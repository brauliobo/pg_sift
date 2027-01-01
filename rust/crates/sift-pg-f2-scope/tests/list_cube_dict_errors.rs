#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::cell::Cell;
use core::ptr;
use sift_abi::SiftStatus;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::list_cube::{ListCubeBuilder, ListCubeReader, SiftScopeListCubeGroup, SlcRangeSource};
use sift_f2_cube::list_cube_dim::{SLCD_KIND_TEXT, SiftScopeListCubeDimDesc, SlcDimVal};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::scope::CScopeDimGroup;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::scope::exec::read::ReadProgress;
use sift_pg_f2_scope::scope::exec::run::list_cube_dim::{prepare_lc_dim_target, prepare_lc_run_and_dict};
use sift_pg_f2_scope::scope::exec::run::summary_read::ListScan;
use sift_pg_f2_scope::shared::CScopeSpec;
use std::rc::Rc;

struct ToggleFailSource {
    bytes: Vec<u8>,
    fail: Rc<Cell<bool>>,
}

impl SlcRangeSource for ToggleFailSource {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if self.fail.get() && !dst.is_empty() {
            return Err(SiftError::corrupt_data("damaged dictionary page"));
        }
        let start = off as usize;
        let end = start + dst.len();
        dst.copy_from_slice(&self.bytes[start..end]);
        Ok(())
    }
}

fn build_cube(with_dim_text: bool, with_base_text: bool) -> Vec<u8> {
    let g = SiftScopeListCubeGroup {
        parent_leaf: 1,
        nstr: if with_base_text { 1 } else { 0 },
        nval: 0,
        complete: 1,
        str_leaf: [2, 0, 0],
        val_leaf: [0, 0],
        val_is_float: [0, 0],
    };
    let dims = [SiftScopeListCubeDimDesc { dim_idx: 0, dim_kind: SLCD_KIND_TEXT, complete: 1, pad: 0, leaf: 10 }];
    let mut b = ListCubeBuilder::new(&[g]);
    b.set_day_bucketed(true);
    b.configure_dims(&dims);
    let strs: [[Option<&[u8]>; 3]; 1] = [[with_base_text.then_some(b"cat".as_slice()), None, None]];
    let dim_val = if with_dim_text { SlcDimVal::Text(Some(b"alpha")) } else { SlcDimVal::Text(None) };
    b.add_fact_with_dims(0, 10, 1, 100, &strs, &[[None, None]], &[(0, dim_val)]);
    b.finish(None).unwrap().unwrap()
}

fn blank_scan<'a>(sp: &'a CScopeSpec) -> ListScan<'a> {
    ListScan::new(sp, ReadProgress { merging: false, time_grain: 0, keys_read: 0, inexact: false, fallback: None })
}

#[test]
fn damaged_list_cube_dictionaries_propagate_errors() {
    let bytes = build_cube(true, true);
    let fail = Rc::new(Cell::new(false));
    let reader = ListCubeReader::open_source(ToggleFailSource { bytes, fail: Rc::clone(&fail) }).unwrap();

    let mut dg = CScopeDimGroup { expr: ptr::null_mut(), dim: 0, r#type: 0, coll: 0, join: -1, attr: 0 };

    let mut sp: CScopeSpec = FromZeros::new_zeroed();
    sp.ngroup_dims = 1;
    sp.dim_groups = ptr::from_mut(&mut dg);
    sp.lc_group_idx = 0;

    let w = ScopeMonthWindowC::default();
    fail.set(true);

    let mut scan_dim = blank_scan(&sp);
    let dim_err = prepare_lc_dim_target(&mut scan_dim, &sp, &reader).unwrap_err();
    assert_eq!(dim_err.status(), SiftStatus::ErrCorruptData);
    assert!(!scan_dim.read.inexact);

    let mut scan_base = blank_scan(&sp);
    let base_err = prepare_lc_run_and_dict(&mut scan_base, &sp, &reader, &w).unwrap_err();
    assert_eq!(base_err.status(), SiftStatus::ErrCorruptData);
    assert!(!scan_base.read.inexact);
}

#[test]
fn empty_list_cube_dictionaries_succeed_without_io() {
    let bytes = build_cube(false, false);
    let fail = Rc::new(Cell::new(false));
    let reader = ListCubeReader::open_source(ToggleFailSource { bytes, fail: Rc::clone(&fail) }).unwrap();

    let mut dg = CScopeDimGroup { expr: ptr::null_mut(), dim: 0, r#type: 0, coll: 0, join: -1, attr: 0 };

    let mut sp: CScopeSpec = FromZeros::new_zeroed();
    sp.ngroup_dims = 1;
    sp.dim_groups = ptr::from_mut(&mut dg);
    sp.lc_group_idx = 0;

    let w = ScopeMonthWindowC::default();

    let mut scan_dim = blank_scan(&sp);
    let target = prepare_lc_dim_target(&mut scan_dim, &sp, &reader).unwrap().unwrap();
    assert!(target.dim_dict_owned.is_empty());

    let mut scan_base = blank_scan(&sp);
    let (_setup, base_dict) = prepare_lc_run_and_dict(&mut scan_base, &sp, &reader, &w).unwrap().unwrap();
    assert!(base_dict.is_empty());
}
