use super::cond::SiftPreaggCondTerm;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::preagg::derived::ops::decode_c_record;
use crate::shared::SiftPreaggCubeDesc;
use core::ffi::{CStr, c_char, c_int};
use sift_f2_preagg::cond_parse::{Literal, comparison, term_value};
use sift_f2_preagg::cond_stream::{CondOp, CondValKind};
use sift_f2_preagg::delta_rows::{PREAGG_DEAD_MAX, excluded_cap, mask_rows, merge_excluded};
use sift_f2_preagg::global_finish::{
    RootState, SiftGlobalTally, carried_by_partial_step, keep_root,
};
use sift_f2_preagg::quantile_walk::{global_covers, is_global_member, record_exact, sketch_column};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCondLiteral {
    pub kind: c_int,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub len: usize,
}
const fn op_code(op: CondOp) -> u8 {
    match op {
        CondOp::Eq => 1,
        CondOp::Ne => 2,
        CondOp::Lt => 3,
        CondOp::Le => 4,
        CondOp::Gt => 5,
        CondOp::Ge => 6,
        CondOp::IsNull => 7,
        CondOp::NotNull => 8,
    }
}
const fn value_code(kind: CondValKind) -> u8 {
    match kind {
        CondValKind::None => 0,
        CondValKind::I64 => 1,
        CondValKind::F64 => 2,
        CondValKind::Str => 3,
    }
}
pub(crate) unsafe fn sift_preagg_cond_op(name: *const c_char, swapped: bool) -> u8 {
    let name = (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) });
    name.and_then(|n| comparison(n.to_bytes(), swapped))
        .map_or(0, op_code)
}
pub(crate) fn sift_preagg_cond_value(
    term: &mut SiftPreaggCondTerm,
    store: u8,
    ty: u8,
    lit: &SiftCondLiteral,
) -> bool {
    let (term, lit) = (&mut *term, &*lit);
    let bytes = unsafe { opt_slice(lit.s.cast::<u8>(), lit.len) };
    let literal = match lit.kind {
        1 => Literal::Int(lit.i),
        2 => Literal::Bool(lit.i != 0),
        3 => Literal::Temporal(lit.i),
        4 => Literal::Numeral {
            text: core::str::from_utf8(bytes).unwrap_or_default(),
            value: lit.f,
        },
        5 => Literal::Float(lit.f),
        6 => Literal::Text(bytes),
        _ => return false,
    };
    let Some(value) = term_value(store, ty, literal) else {
        return false;
    };
    term.val_kind = value_code(value.kind);
    term.val_i64 = value.num;
    term.str_len = value.text.len() as u32;
    term.str_val[..value.text.len()].copy_from_slice(value.text);
    true
}
pub(crate) extern "C" fn sift_preagg_excluded_cap(nrows: u32) -> u16 {
    excluded_cap(nrows) as u16
}
pub(crate) unsafe fn sift_preagg_merge_excluded(
    a: *const u16,
    na: c_int,
    b: *const u16,
    nb: c_int,
    nrows: u32,
    out: *mut u16,
) -> c_int {
    let (a, b, out) = unsafe {
        (
            opt_slice(a, na.max(0) as usize),
            opt_slice(b, nb.max(0) as usize),
            opt_slice_mut(out, PREAGG_DEAD_MAX),
        )
    };
    merge_excluded(a, b, nrows, out).map_or(-1, |n| n as c_int)
}
pub(crate) unsafe fn sift_preagg_mask_rows(rows: *const u16, n: c_int, dead: *mut u64) {
    unsafe {
        let rows = opt_slice(rows, n.max(0) as usize);
        let words = rows.iter().max().map_or(0, |&r| usize::from(r) / 64 + 1);
        mask_rows(rows, opt_slice_mut(dead, words));
    }
}
pub use crate::f2::preagg::common::SiftPreaggSketchSpec;
pub(crate) unsafe fn sift_preagg_quantile_sketch_column(
    cube: &SiftPreaggCubeDesc,
    specs: *const SiftPreaggSketchSpec,
    leaf: c_int,
) -> c_int {
    let (cube, specs) = unsafe {
        let cube = &*cube;
        (cube, opt_slice(specs, usize::from(cube.nsketches)))
    };
    let sketches = specs.iter().map(|s| (s.leaf, s.kind));
    sketch_column(cube.flags, sketches, leaf).map_or(-1, |at| at as c_int)
}
pub(crate) unsafe fn sift_preagg_quantile_granules(
    record: *const SiftDerivedRecord,
    ngranules: u32,
    first: &mut u32,
    end: &mut u32,
) -> bool {
    let Ok(record) = decode_c_record(unsafe { &*record }) else {
        return false;
    };
    let (g0, g1) = if record.is_slice() {
        let g0 = record.slice_offset();
        (g0, g0.saturating_add(record.granule_span()))
    } else {
        (0, ngranules)
    };
    *first = g0;
    *end = g1;
    g1 <= ngranules
}
pub(crate) unsafe fn sift_preagg_quantile_record(
    record: *const SiftDerivedRecord,
    granule_links: bool,
    granule: &mut u32,
    members: &mut c_int,
) -> bool {
    let Some(r) = (unsafe { record.as_ref() }) else {
        return false;
    };
    let l = &r.link;
    if !record_exact(l.derived_gen, l.src_dv_gen, l.src_ndead, l.flags) {
        return false;
    }
    let step = if granule_links {
        decode_c_record(r).map_or(0, |r| r.granule_span())
    } else {
        1
    };
    *granule += step;
    *members += c_int::from(is_global_member(l.flags));
    step > 0
}
pub(crate) unsafe fn sift_preagg_quantile_global_covers(
    global: *const SiftDerivedRecord,
    members: c_int,
    parts: c_int,
    linked_rows: u64,
) -> bool {
    unsafe { global.as_ref() }
        .is_some_and(|g| global_covers(members, parts, g.part.nrows, linked_rows))
}
pub(crate) fn sift_preagg_global_keep_root(
    missing: bool,
    invalidated: bool,
    repacked: c_int,
    deltas: c_int,
) -> bool {
    keep_root(missing, invalidated, repacked, deltas)
}
pub(crate) unsafe fn sift_preagg_global_partial_carries(
    record: *const SiftDerivedRecord,
    keep: bool,
) -> bool {
    let link = unsafe { &(*record).link };
    carried_by_partial_step(link.src_gen, link.flags, keep)
}
pub(crate) unsafe fn sift_preagg_global_tally_add(
    tally: *mut SiftGlobalTally,
    record: *const SiftDerivedRecord,
) {
    let (tally, r) = unsafe { (&mut *tally, &*record) };
    tally.add(r.part.nrows, r.part.nbytes, is_global_member(r.link.flags));
}
pub(crate) fn sift_preagg_global_incremental(
    tally: &SiftGlobalTally,
    old_members: c_int,
    repacked: c_int,
    has_prior: bool,
) -> bool {
    tally.incremental(old_members, repacked, has_prior)
}
pub(crate) fn sift_preagg_global_step(
    tally: &SiftGlobalTally,
    incremental: bool,
    has_prior: bool,
    merge_only: bool,
    old_members: c_int,
    deltas: c_int,
) -> c_int {
    let state = RootState {
        incremental,
        has_prior,
        merge_only,
        old_members,
        deltas,
    };
    tally.step(state) as c_int
}
pub(crate) fn sift_preagg_global_merge_inputs(tally: &SiftGlobalTally, incremental: bool) -> c_int {
    tally.merge_inputs(incremental)
}
