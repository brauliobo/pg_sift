use super::super::dict::part_dictionary;
use super::super::distinct::SiftDictEnc;
use super::super::fold::ReadRows;
use super::super::images::Images;
use super::super::plan::SiftColIn;
use super::super::stream::CubeStream;
use super::abi::{CPreaggIndexSpec, CPreaggPartInput};
use super::engine_v2::{sift_preagg_v2_add_selected, sift_preagg_v2_skip_granule};
use super::exec_read::read_granule_exec;
use crate::f2::consts::{SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_DEAD_PCT};
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{FIRST_LOW_INVALID_HEAP_ATTNUM, MemoryContextReset, bms_add_member, bms_is_member};
use crate::host::{sift_derived_list_add, sift_derived_list_skip_granule, sift_dv_granule, sift_f2_store_attr_leaves};
use crate::shared::{CPreaggBuild, SiftDerivedListBuild};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;

use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::delta_exec::{dv_granule_newly_dead, physical_columns};
use sift_f2_preagg::merge_plan::retain_selected_rows;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::bms_copy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
pub(crate) fn sift_preagg_want_predicate(input: &CPreaggPartInput, want: &mut [bool]) {
    unsafe {
        let store = (*input.base).store;
        for bit in sift_pg_base::pg::ast::bms_iter((*input.predicate).attrs.cast()) {
            let first = c_int::from(*(*input.base).leaf.offset((bit + FIRST_LOW_INVALID_HEAP_ATTNUM) as isize));
            let attno = c_int::from(*(*store).leaf_attno.add(first as usize));
            let end = first + sift_f2_store_attr_leaves(store.cast(), attno);
            for leaf in first..end {
                want[leaf as usize] = true;
            }
        }
    }
}
pub(crate) unsafe fn sift_preagg_physical_columns(input: *const c_void, want: *const bool) -> *mut bool {
    unsafe {
        let inp = &*input.cast::<CPreaggPartInput>();
        let inp = &*inp;
        let store_ncols = (*(*inp.base).store).spec.ncols;
        let part_ncols = if !inp.part.is_null() { c_int::from((*inp.part).hdr().ncols) } else { 0 };
        let remap = (!inp.remap.is_null() && !(*inp.remap).phys.is_null())
            .then(|| opt_slice((*inp.remap).phys, store_ncols.max(0) as usize));
        let phys_want = callback_result(alloc_typed::<bool>(part_ncols.max(1) as usize, true));
        let phys = opt_slice_mut(phys_want, part_ncols.max(0) as usize);
        for c in physical_columns(opt_slice(want, store_ncols.max(0) as usize), remap) {
            if let Some(slot) = phys.get_mut(c) {
                *slot = true;
            }
        }
        phys_want
    }
}
/// Which columns the summaries of a part are made from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadColumns {
    wanted: *const bool,
    stored: *const bool,
    /// The columns of the predicate, if it reads fewer than the summaries do.
    predicate: Option<(*const bool, *const bool)>,
}

impl ReadColumns {
    /// # Safety
    /// The input and its predicate are open, and a guard catches the errors that PostgreSQL raises.
    pub(super) fn new(input: &CPreaggPartInput, spec: &CPreaggIndexSpec) -> Self {
        let ncols = spec.plan.ncols as usize;
        // SAFETY: the caller upholds the same contract, and each array has an entry for each column.
        unsafe {
            let mask = |of_predicate: bool| {
                let wanted = host_alloc_array::<bool>(ncols, true);
                if of_predicate {
                    sift_preagg_want_predicate(input, opt_slice_mut(wanted, ncols));
                } else {
                    bms_iter(spec.input_leaves.cast()).for_each(|leaf| *wanted.add(leaf as usize) = true);
                }
                wanted
            };
            let stored = |wanted| sift_preagg_physical_columns(ptr::from_ref(input).cast(), wanted).cast_const();
            let wanted = mask(false);
            let mut columns = Self { wanted, stored: stored(wanted), predicate: None };
            if input.predicate.as_ref().is_some_and(|predicate| !predicate.qual.is_null()) {
                let fewer = mask(true);
                let differs =
                    opt_slice(wanted, ncols).iter().zip(opt_slice(fewer, ncols)).any(|(all, pred)| *all && !pred);
                columns.predicate = differs.then(|| (fewer.cast_const(), stored(fewer)));
            }
            columns
        }
    }

    /// The columns that the predicate needs, and where the part stores them.
    pub(super) fn of_predicate(&self) -> (*const bool, *const bool) {
        self.predicate.unwrap_or((self.wanted, self.stored))
    }
}
/// Rows of granule `g` that `cur_dv` deletes and `prior_dv` does not, at the front of the array, and their number.
/// Returns `None` if the difference cannot be applied to a summary of the prior rows.
pub(crate) fn sift_preagg_dv_granule_newly_dead(
    prior_dv: Option<&super::abi::CDv>,
    prior_slot: u32,
    cur_dv: Option<&super::abi::CDv>,
    g: u32,
    nrows: u16,
) -> Option<([u16; SIFT_PREAGG_DEAD_MAX], usize)> {
    let dead_rows = |dv: Option<&super::abi::CDv>, slot: u32| unsafe {
        let granule = dv.and_then(|dv| sift_dv_granule(dv, slot));
        granule.map_or(&[][..], |dg| opt_slice(dg.rows as *const u16, dg.ndead.max(0) as usize))
    };
    let (prior, cur) = (dead_rows(prior_dv, prior_slot), dead_rows(cur_dv, g));
    dv_granule_newly_dead(prior, cur, nrows, SIFT_PREAGG_DEAD_PCT as u32)
}
pub(crate) unsafe fn sift_preagg_dv_diff_excluded(
    input: &CPreaggPartInput,
    gd: &CSiftGranuleDesc,
    g: u32,
    prior_dv: *const c_void,
    prior_slot: u32,
    cur_dv: *const c_void,
    pred_want: *const bool,
    pred_phys: *const bool,
    gran_cx: &sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let inp = &*input;
        if inp.predicate.is_null() || (*inp.predicate).qual.is_null() {
            return Ok(false);
        }
        let Some((mut dead, ndead)) = sift_preagg_dv_granule_newly_dead(
            prior_dv.cast::<super::abi::CDv>().as_ref(),
            prior_slot,
            cur_dv.cast::<super::abi::CDv>().as_ref(),
            g,
            (*gd).nrows,
        ) else {
            return Ok(false);
        };
        if ndead == 0 {
            return Ok(true);
        }
        let rows = &mut dead[..ndead];
        Ok(retain_passing_rows(inp, (pred_want, pred_phys), g, &*gd, rows, gran_cx)? == Some(0))
    }
}
/// Loads the dictionaries that a base part has. Returns the columns whose strings must be collected instead.
///
/// # Safety
/// The part is one of `rel`, and stays open as long as the current context. `remap` is null or that of the part.
pub(crate) fn sift_preagg_part_dicts(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    remap: Option<&super::abi::CSiftColRemap>,
    spec: &CPreaggIndexSpec,
    dicts: &[Cell<*const SiftDictEnc>],
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    // SAFETY: the caller upholds the same contract. A map has an entry for each column.
    unsafe {
        let mut local = guard(|| bms_copy(spec.image_leaves.cast()))?;
        for leaf in bms_iter(spec.dict_leaves.cast()) {
            let phys = remap.map_or(leaf, |remap| c_int::from(*remap.phys.add(leaf as usize)));
            if phys < 0 || bms_is_member(leaf, local) {
                continue;
            }
            let dict = part_dictionary(rel, part, phys)?;
            dicts[leaf as usize].set(dict);
            if dict.is_null() {
                local = guard(|| bms_add_member(local, leaf))?;
            }
        }
        Ok(local.cast())
    }
}
pub(crate) unsafe fn sift_preagg_add_granule(
    pa: *mut CPreaggBuild,
    stream: Option<&mut CubeStream<'_>>,
    lookup: *mut SiftDerivedListBuild,
    g: u32,
    slot: u32,
    gd: &CSiftGranuleDesc,
    input: &CPreaggPartInput,
    spec: &CPreaggIndexSpec,
    columns: &ReadColumns,
    dicts: *const *const SiftDictEnc,
    images: Option<&mut Images<'_>>,
) -> Result<bool, SiftError> {
    unsafe {
        let store_ncols = (*(*input.base).store).spec.ncols;
        let cols = alloc_typed::<SiftColIn>(store_ncols.max(1) as usize, false)?;
        let mut selected = ptr::null();
        let mut nrows = c_int::from(gd.nrows);
        let (pred_want, pred_stored) = columns.predicate.unwrap_or((ptr::null(), ptr::null()));
        if read_granule_exec(
            input,
            spec,
            g,
            gd,
            columns.wanted,
            columns.stored,
            pred_want,
            pred_stored,
            dicts,
            images,
            cols.cast(),
            &mut selected,
            &mut nrows,
        )? {
            if !lookup.is_null() {
                return Ok(sift_derived_list_add(lookup, slot, cols, nrows, dicts, u64::from(gd.data_len), selected));
            }
            if let Some(stream) = stream {
                let rows = ReadRows::new(cols, spec.plan.ncols, nrows, dicts, selected);
                return stream.add(&rows, u64::from(gd.data_len));
            }
            return Ok(sift_preagg_v2_add_selected(pa, slot, cols, nrows, dicts, selected, u64::from(gd.data_len)));
        }
        if !lookup.is_null() {
            sift_derived_list_skip_granule(&*lookup, slot);
        } else if !pa.is_null() {
            sift_preagg_v2_skip_granule(&mut *pa, slot);
        }
        Ok(false)
    }
}
/// Moves the rows of a granule that pass the predicate of the input to the front, and returns their number.
/// Returns `None` if the predicate cannot be asked.
///
/// # Safety
/// The input is open, `columns` are those that its predicate reads and where they are stored, and `desc` is the
/// granule. Nobody else uses `scratch`, which ends empty. It raises errors.
pub(super) unsafe fn retain_passing_rows(
    input: &CPreaggPartInput,
    (wanted, stored): (*const bool, *const bool),
    granule: u32,
    desc: &CSiftGranuleDesc,
    rows: &mut [u16],
    scratch: &sift_abi::HostMemCtx,
) -> Result<Option<usize>, SiftError> {
    let input = CPreaggPartInput { dv: ptr::null(), ..*input };
    let (none, mut selected) = (ptr::null(), ptr::null());
    // SAFETY: the caller upholds the same contract. A selection has an entry for each row of the granule.
    unsafe {
        let kept = McxtRef::from_raw(scratch.as_ptr()).switch(|| {
            let cols = host_alloc_array::<SiftColIn>((*(*input.base).store).spec.ncols.max(1) as usize, false);
            let is_read = read_granule_exec(
                &input,
                ptr::null(),
                granule,
                desc,
                wanted,
                stored,
                none,
                none,
                ptr::null(),
                None,
                cols.cast(),
                &mut selected,
                ptr::null_mut(),
            )?;
            Ok(is_read.then(|| {
                let selection = sift_pg_base::guard::some_slice(selected, usize::from(desc.nrows));
                retain_selected_rows(rows, selection)
            }))
        });
        MemoryContextReset(scratch.as_ptr());
        kept
    }
}
