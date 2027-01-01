use crate::abi::F1SchemaView;
use crate::abi::bm::{SIFT_COL_FORMAT_ROWS, SIFT_COL_FORMAT_SETS};
use crate::abi::consts::{SIFT_COL_MAX_COLS, SIFT_SEG_SCOPE};
use crate::abi::consts_shared::SIFT_COL_FORMAT_MAX_READ;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::consts::{SIFT_COL_FORMAT_PRESENCE, SIFT_PAGG_MAX_DIMS, SIFT_PAGG_MAX_ROLLUPS};
use crate::leaf::helpers::create_context;
use crate::pagg::opt::{calendar_columns, dim_ok_inner};
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use crate::root::pg_callbacks::cstr_of;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::prune::{pre_census, pre_stale};
use crate::seg::segment::Segment;
use crate::seg::sets::SETS;
use crate::seg::zone_prune::kinds_exact;
use crate::table::col::api::SiftColDef;
use crate::table::col::setsum::SiftCSetC;
use crate::table::col::setsum::{SIFT_CSET_BLOOM, SIFT_CSET_PLIST, SIFT_CSET_PRES, SIFT_CSET_RUNS};
use crate::table::col::setsum_query::sift_cset_open;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_f1_col::choices_logic::format_col_caps;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
pub type ChoiceFn = unsafe extern "C" fn(ctx: *mut c_void, id: *const c_char, val: *const c_char);
pub type LeafLabelFn = unsafe fn(index: &sift_abi::HostRel, d: *const SiftColDef) -> *const c_char;
pub type IsDoneFn = unsafe fn(index: &sift_abi::HostRel, seg_gen: u64, hash: u32) -> bool;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_rollup_stale_segs(
    index: &sift_abi::HostRel,
    spec: &SiftCPaggSpecC,
    segs: &[SiftSegEntry],
    format_minor: c_int,
    opt_hash: u32,
    is_done_fn: IsDoneFn,
) -> Result<Vec<u64>, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cx = create_context(cur, c"sift_col refresh census", false)?;
        let max_fmt =
            if format_minor >= SIFT_COL_FORMAT_PRESENCE { SIFT_COL_FORMAT_MAX_READ as u8 } else { format_minor as u8 };
        let mut gens = Vec::new();
        let res = (|| -> Result<(), SiftError> {
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 || e.format > max_fmt {
                    continue;
                }
                if is_done_fn(index, e.seg_gen, opt_hash) {
                    continue;
                }
                let seg = cseg_open_impl(index.as_ptr(), e, sift_pg_base::pg::context(cx))?;
                let handle = Segment::from_raw(seg);
                let step =
                    pre_census(handle, spec, format_minor, 0).and_then(|c| pre_stale(handle, spec, format_minor, &c));
                let r3 = cseg_close_impl(seg);
                let r4 = host_mcxt_reset(cx);
                let stale = step?;
                r3?;
                r4?;
                if stale {
                    gens.push(e.seg_gen);
                }
            }
            Ok(())
        })();
        let del = host_mcxt_delete(cx);
        res?;
        del?;
        Ok(gens)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_caps_run(
    index: &sift_abi::HostRel,
    schema: F1SchemaView<'_>,
    sp: &SiftCPaggSpecC,
    segs: &[SiftSegEntry],
    format_minor: c_int,
    label_fn: LeafLabelFn,
    add_fn: &mut dyn FnMut(&CStr, &CStr),
) -> Result<(), SiftError> {
    unsafe {
        let sc_cols = schema.cols();
        let ncols = sc_cols.len();
        let (mut left, mut nleft) = (String::new(), 0usize);
        if !sp.fixed && !sp.off {
            for (c, def) in sc_cols.iter().enumerate() {
                let mut have = false;
                for d in 0..(sp.ndims as usize) {
                    if c_int::from(sp.dim[d].leaf) == c as i32 && !sp.dim[d].cal {
                        have = true;
                        break;
                    }
                }
                if !have && def.parent < 0 && dim_ok_inner(schema, def) {
                    let lbl = cstr_or_empty(label_fn(index, def));
                    if nleft > 0 {
                        left.push_str(", ");
                    }
                    left.push('"');
                    left.push_str(lbl);
                    left.push('"');
                    nleft += 1;
                }
            }
        }
        let mut any = (sp.fixed && sp.ndims > 0) || nleft > 0;
        for c in 0..SIFT_COL_MAX_COLS {
            any |= sp.set[c] || sp.pres[c];
        }
        for r in 0..(sp.nrollups as usize) {
            any |= sp.rollup[r].list < 0;
        }
        if !any && !sp.cal_all {
            return Ok(());
        }
        let cur = sift_cpg_mcxt_current();
        let cx = create_context(cur, c"sift_col cap report", false)?;
        let (mut units, mut sets_units, mut pres_units) = (0u32, 0u32, 0u32);
        let mut rows_units = 0u32;
        let mut with_dim = [0u32; SIFT_PAGG_MAX_DIMS];
        let mut with_roll = [0u32; SIFT_PAGG_MAX_ROLLUPS];
        let mut bloom = [0u32; SIFT_COL_MAX_COLS];
        let mut no_set = [0u32; SIFT_COL_MAX_COLS];
        let mut no_pres = [0u32; SIFT_COL_MAX_COLS];
        let res = (|| -> Result<(), SiftError> {
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let step = crate::seg::with_open_seg(
                    {
                        let _h: *const sift_abi::HostRel = index.as_ptr();
                        _h.as_ref()
                    },
                    e,
                    sift_pg_base::pg::context(cx),
                    |seg| {
                        let exact_kinds = kinds_exact(seg)?;
                        let sets_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_SETS as i32;
                        let pres_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_PRESENCE;
                        let rows_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_ROWS as i32;
                        let c = pre_census(seg, sp, format_minor, 0)?;
                        let (cv, nsb, s_ncols) = (c, seg.nsb, seg.schema().ncols());
                        units += nsb;
                        if sets_ok {
                            sets_units += nsb;
                        }
                        if pres_ok {
                            pres_units += nsb;
                        }
                        if rows_ok {
                            rows_units += nsb;
                        }
                        for d in 0..(sp.ndims as usize) {
                            with_dim[d] += cv.dim[d];
                        }
                        for r in 0..(sp.nrollups as usize) {
                            if rows_ok {
                                with_roll[r] += cv.roll[r];
                            }
                        }
                        for l in 0..s_ncols {
                            if !sp.set[l] && !sp.pres[l] {
                                continue;
                            }
                            for u in 0..nsb {
                                let blob = SETS.blob(seg, l as i32, u)?;
                                let mut s = SiftCSetC::default();
                                let open =
                                    !blob.is_empty() && sift_cset_open(blob.as_ptr(), blob.len() as u32, &raw mut s);
                                if open {
                                    let sv = s;
                                    if sv.kind == SIFT_CSET_BLOOM {
                                        bloom[l] += 1;
                                    }
                                    if sp.pres[l]
                                        && pres_ok
                                        && !matches!(sv.kind, SIFT_CSET_PRES | SIFT_CSET_PLIST | SIFT_CSET_RUNS)
                                    {
                                        no_pres[l] += 1;
                                    }
                                } else {
                                    if sp.set[l] && sets_ok {
                                        no_set[l] += 1;
                                    }
                                    if sp.pres[l] && pres_ok {
                                        no_pres[l] += 1;
                                    }
                                }
                            }
                        }
                        Ok(())
                    },
                );
                let rs = host_mcxt_reset(cx);
                step?;
                rs?;
            }
            let ndims = sp.ndims.max(0) as usize;
            let nrollups = sp.nrollups.max(0) as usize;
            let dim_lbls: Vec<&str> =
                (0..ndims).map(|d| cstr_or_empty(label_fn(index, &sc_cols[sp.dim[d].leaf as usize]))).collect();
            let col_lbls: Vec<&str> = sc_cols.iter().map(|def| cstr_or_empty(label_fn(index, def))).collect();
            let mut roll_strs = Vec::with_capacity(nrollups);
            let mut roll_is_rows = [false; SIFT_PAGG_MAX_ROLLUPS];
            for r in 0..nrollups {
                roll_is_rows[r] = sp.rollup[r].list < 0;
                if roll_is_rows[r] {
                    let mut s = String::new();
                    for j in 0..(sp.rollup[r].ndims as usize) {
                        if j > 0 {
                            s.push_str(", ");
                        }
                        s.push_str(cstr_or_empty(label_fn(index, &sc_cols[sp.rollup[r].dim[j] as usize])));
                    }
                    roll_strs.push(s);
                } else {
                    roll_strs.push(String::new());
                }
            }
            let roll_lbls: Vec<&str> = roll_strs.iter().map(String::as_str).collect();
            for (id, val) in format_col_caps(
                units,
                sets_units,
                pres_units,
                rows_units,
                sp.fixed,
                sp.keyauto,
                &dim_lbls,
                &with_dim[..ndims],
                &col_lbls,
                &sp.pres[..ncols],
                &bloom[..ncols],
                &no_set[..ncols],
                &no_pres[..ncols],
                &roll_lbls,
                &roll_is_rows[..nrollups],
                &with_roll[..nrollups],
            ) {
                add_fn(&cstr_of(&id), &cstr_of(&val));
            }
            let mut what = left;
            if sp.cal_all {
                for c in calendar_columns(schema) {
                    if sp.dim[..ndims].iter().any(|dm| dm.cal && dm.leaf as usize == c) {
                        continue;
                    }
                    if !what.is_empty() {
                        what.push_str(", ");
                    }
                    what.push_str(cstr_or_empty(label_fn(index, &sc_cols[c])));
                }
            }
            if !what.is_empty() {
                add_fn(c"cube-columns-left-out", &cstr_of(&what));
            }
            Ok(())
        })();
        let del = host_mcxt_delete(cx);
        res?;
        del
    }
}
