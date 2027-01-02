use crate::f2::consts::SIFT_POINT_SAMPLE;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::plan::cost::{CAmCostPgInput, CScatteredInArg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
const fn ord_is_time(t: u32) -> bool {
    t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}
#[inline]
const fn ord_key_type(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID || ord_is_time(t)
}
#[inline]
fn card_ndv(ndv: f64, rows: f64, sample: f64) -> f64 {
    if ndv <= 0.0 || rows <= 0.0 {
        return 0.0;
    }
    let ratio = (sample / rows).min(1.0);
    ndv * (1.0 - (-ratio * (rows / ndv.max(1.0))).exp())
}
use sift_pg_base::pg::{PgSlice, borrow::PgRef};
use sift_pg_sys::pg::{IndexPath, RestrictInfo};

fn read_filter_clause(
    root: PgRef<'_, sift_abi::HostPlannerInfo>,
    ri: PgRef<'_, RestrictInfo>,
    fam: u32,
) -> Result<leaf::RootFilterClause, SiftError> {
    sift_pg_base::guard::host_out(leaf::RootFilterClause::default(), |out, err| {
        leaf::f2r_filter_clause(root.as_ptr(), ri.as_ptr(), fam, out, err)
    })
}
fn enough_groups(
    root: PgRef<'_, sift_abi::HostPlannerInfo>,
    path: PgRef<'_, IndexPath>,
    exprs: &[PgRef<'_, sift_abi::PgNode>],
    rows: f64,
) -> Result<bool, SiftError> {
    let estimate = sift_pg_base::guard::host_out(0.0, |out, err| {
        leaf::f2r_num_groups(root.as_ptr(), path.as_ptr().cast(), exprs.as_ptr().cast(), exprs.len() as i32, out, err)
    })?;
    let sample = SIFT_POINT_SAMPLE as f64;
    Ok(card_ndv(estimate, rows, sample) >= sample / 4.0)
}
pub(in crate::storage::root) fn sift_f2s3_ord_withhold_rs(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<PgRef<'_, HostRel>>,
) {
    use sift_pg_base::pg::borrow::PgRefOpt as _;
    let (root, rel) = (root.as_ptr(), rel.as_ptr());
    unsafe {
        pg_global::result(|| {
            let mut bc = leaf::RootPlannerIndexes::default();
            host_result!(leaf::f2r_planner_indexes(root, rel.cast(), &mut bc))?;
            crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(bc.glob);
            let n = bc.count as usize;
            let list_ptr: *mut *mut c_void = bc.indexes.cast();
            let mut res = Ok(());
            if !list_ptr.is_null() && n > 0 {
                for &ii in &*ptr::slice_from_raw_parts(list_ptr, n) {
                    if let Err(e) = host_result!(leaf::f2r_withhold_order(ii.cast())) {
                        res = Err(e);
                        break;
                    }
                }
            }
            if !list_ptr.is_null() {
                pg_free(list_ptr);
            }
            crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
            res
        });
    }
}
pub(in crate::storage::root) fn sift_f2s3_ord_pathlist_rs(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<PgRef<'_, HostRel>>,
) {
    use sift_pg_base::pg::borrow::PgRefOpt as _;
    let (root, rel) = (root.as_ptr(), rel.as_ptr());
    unsafe {
        pg_global::result(|| {
            let mut c = leaf::RootOrderedPaths::default();
            host_result!(leaf::f2r_ordered_paths(rel.cast(), &mut c))?;
            let paths: *mut *mut c_void = c.paths.cast();
            let npaths = c.npaths as usize;
            let rinfos = c.restrictions;
            let nrinfos = c.nrestrictions as usize;
            let mut added: Vec<*mut c_void> = Vec::new();
            let res: Result<(), SiftError> = (|| {
                let ps = if !paths.is_null() && npaths > 0 { &*ptr::slice_from_raw_parts(paths, npaths) } else { &[] };
                for &p in ps {
                    let mut picked: *mut c_void = ptr::null_mut();
                    let mut picked_n: i32 = 0;
                    for &ri in sift_pg_base::guard::opt_slice(rinfos, nrinfos) {
                        let mut vc = leaf::RootCompareShape::default();
                        leaf::f2r_compare_shape(p.cast(), ri.cast(), &mut vc);
                        let ncomp = vc.nargs;
                        let max_comp = vc.nkeys.min(SIFT_BOUND_COMPS as i32);
                        if ncomp <= 0 || ncomp > max_comp || vc.present {
                            continue;
                        }
                        let mut ok = true;
                        for comp in 0..ncomp {
                            let mut cc = leaf::RootCompareTypes::default();
                            host_result!(leaf::f2r_compare_types(
                                root.cast(),
                                rel.cast(),
                                p.cast(),
                                ri.cast(),
                                comp,
                                &mut cc,
                            ))?;
                            let lt = cc.left_type;
                            let rt = cc.right_type;
                            if !cc.matches || !ord_key_type(lt) || !ord_key_type(rt) || (lt != rt && ord_is_time(lt)) {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            picked = ri.cast();
                            picked_n = ncomp;
                            break;
                        }
                    }
                    if !picked.is_null() {
                        let mut ac = core::ptr::null_mut();
                        host_result!(leaf::f2r_compare_path(root, p.cast(), picked.cast(), picked_n, &mut ac))?;
                        if !ac.is_null() {
                            added.push(ac.cast());
                        }
                    }
                }
                Ok(())
            })();
            if !paths.is_null() {
                pg_free(paths);
            }
            if !rinfos.is_null() {
                pg_free(rinfos);
            }
            res?;
            for np in added {
                host_result!(leaf::f2r_add_path(rel.cast(), np.cast()))?;
            }
            Ok(())
        });
    }
}
pub(super) struct CostIndex(leaf::RootCostInputs);
impl CostIndex {
    pub(super) fn relation(&self) -> &HostRel {
        unsafe { &*self.0.irel }
    }
}
impl Drop for CostIndex {
    fn drop(&mut self) {
        crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
        unsafe { leaf::f2r_index_close(self.0.irel, false) };
    }
}
pub(super) fn cost_gather_rust(
    root: PgRef<'_, sift_abi::HostPlannerInfo>,
    path: PgRef<'_, IndexPath>,
    inp: &mut CAmCostPgInput,
    sin: &mut CScatteredInArg,
) -> Result<CostIndex, SiftError> {
    unsafe {
        let mut c0 = leaf::RootCostInputs::default();
        host_result!(leaf::f2r_cost_inputs(root.as_ptr(), path.as_ptr().cast(), &mut c0))?;
        let guard = CostIndex(c0);
        let c0 = &guard.0;
        let irel = guard.relation();
        crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(c0.glob);
        let meta = crate::f2::storage::root::cache::sift_f2_manifest_meta_plan(irel);
        let (index_ncols, nkey, lead_col) = (c0.ncols, c0.nkeys, c0.lead_col);
        let (n_clauses, n_rest, index_only) = (c0.nclauses, c0.nrest, c0.index_only);
        let (has_pathkeys, has_sortopfamily) = (c0.has_pathkeys, c0.has_sortopfamily);
        let (has_epoch, manifest_version) = (c0.has_epoch, meta.manifest_version);
        let (total_rows, total_dead) = (meta.total_rows, meta.total_dead);
        let (total_bytes, shared_buffers) = (meta.total_bytes, c0.buffers as f64);
        let (point_max_vals, point_max_comp) = (c0.max_vals, c0.max_comp as usize);
        let (random_page_cost, cpu_operator_cost) = (c0.random_page_cost, c0.cpu_operator_cost);
        let (cpu_index_tuple_cost, seq_page_cost) = (c0.cpu_index_tuple_cost, c0.seq_page_cost);
        let (index_pages, f_time, sel, f_mark) = (c0.index_pages, c0.f_time, c0.sel, c0.f_mark);
        let rel_tuples = c0.rel_tuples.max(1.0);
        let loc = sift_pg_base::pg::RelFields::locator(irel);
        let lead_corr = if has_pathkeys && has_sortopfamily {
            let mut cc = 0.0;
            host_result!(leaf::f2r_correlation(root.as_ptr(), path.as_ptr().cast(), &mut cc))?;
            cc
        } else {
            0.0
        };
        let mut n_filt: c_int = 0;
        let mut lead_sel: f64 = 1.0;
        let mut filt_ops: f64 = 0.0;
        let mut all_in_lists: Vec<*mut c_void> = Vec::new();
        for k in 0..index_ncols {
            let mut kc = leaf::RootColumnClauses::default();
            host_result!(leaf::f2r_column_clauses(root.as_ptr(), path.as_ptr().cast(), k, &mut kc))?;
            let nr = kc.count as usize;
            if nr == 0 {
                continue;
            }
            n_filt += 1;
            let rinfos = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(kc.clauses, nr));
            let integer = ord_key_type(kc.expr_type);
            let (fam, col_sel) = (kc.family, kc.selectivity);
            let mut ops: f64 = 0.0;
            let mut single = false;
            let mut in_l: Vec<*mut c_void> = Vec::new();
            for &raw in rinfos.as_deref().unwrap_or_default() {
                let ri = PgRef::from_raw(raw).ok_or_else(|| SiftError::invariant("missing column restriction"))?;
                let rc = read_filter_clause(root, ri, fam)?;
                let (kind, eq_strat, is_const) = (rc.kind, rc.equality, rc.is_const);
                let use_or = rc.use_or;
                if kind == 1 {
                    ops = ops.max(1.0 / 64.0);
                } else if integer && kind == 2 && eq_strat {
                    single = true;
                } else if integer && kind == 3 && is_const && use_or && eq_strat {
                    if rc.estimate <= 1 {
                        single = true;
                    } else {
                        in_l.push(ri.as_ptr().cast());
                    }
                } else {
                    ops = 2.0;
                }
            }
            if single {
                ops = ops.max(1.0);
            } else {
                all_in_lists.extend_from_slice(&in_l);
            }
            filt_ops += if index_only { 2.0 } else { ops };
            lead_sel = lead_sel.min(col_sel);
        }
        let in_lists_cost = if !all_in_lists.is_empty() {
            let mut estimate = 0.0;
            host_result!(leaf::f2r_in_lists_cost(
                path.as_ptr().cast(),
                all_in_lists.as_ptr(),
                all_in_lists.len() as i32,
                &mut estimate,
            ))?;
            estimate
        } else {
            0.0
        };
        let rows = ((total_rows as f64) - (total_dead as f64)).max(1.0);
        let mut lookups: c_int = 0;
        if rows >= 1000.0 && n_clauses > 0 {
            let mut exprs = Vec::new();
            let mut prod: f64 = 1.0;
            let mut fewest: c_int = 0;
            for ci in 0..n_clauses {
                let mut cc = leaf::RootPointClause::default();
                host_result!(leaf::f2r_point_clause(path.as_ptr().cast(), ci, &mut cc))?;
                let (icol, et, det, nv) = (cc.col, cc.expr_type, cc.deterministic, cc.values);
                let ok_ty = ord_key_type(et) || et == UUIDOID || ((et == TEXTOID || et == VARCHAROID) && det);
                if icol == lead_col || !ok_ty || nv == 0 || nv > point_max_vals {
                    continue;
                }
                let expr = PgRef::from_raw(cc.expr).ok_or_else(|| SiftError::invariant("missing point expression"))?;
                if fewest == 0 || (nv as c_int) < fewest {
                    let one = [expr];
                    if enough_groups(root, path, &one, rel_tuples)? {
                        fewest = nv as c_int;
                    }
                }
                exprs.push(expr);
                prod *= f64::from(nv);
            }
            if fewest == 0
                && exprs.len() > 1
                && exprs.len() <= point_max_comp
                && prod <= f64::from(point_max_vals)
                && enough_groups(root, path, &exprs, rel_tuples)?
            {
                fewest = prod as c_int;
            }
            lookups = fewest;
        }
        *inp = CAmCostPgInput {
            locator: loc,
            manifest_version,
            total_rows,
            total_dead,
            total_bytes,
            has_epoch,
            nkey,
            index_only,
            has_pathkeys,
            has_sortopfamily,
            index_ncols,
            index_pages,
            n_clauses,
            n_filt,
            n_rest,
            lookups,
            sel,
            f_time,
            f_mark,
            lead_sel,
            filt_ops,
            in_lists_cost,
            seq_page_cost,
            random_page_cost,
            shared_buffers,
            cpu_operator_cost,
            cpu_index_tuple_cost,
            lead_corr,
        };
        if nkey > 0 && lead_col >= 0 {
            let mut kc = leaf::RootColumnClauses::default();
            host_result!(leaf::f2r_column_clauses(root.as_ptr(), path.as_ptr().cast(), lead_col, &mut kc))?;
            let fam = kc.family;
            let rinfos = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(kc.clauses, kc.count as usize));
            let (mut cs_loaded, mut cs_has_range, mut cs_min) = (false, false, 0i64);
            let mut cs_max = 0i64;
            let mut mnc: f64 = 0.0;
            let mut arrs: Vec<*mut c_void> = Vec::new();
            for &raw in rinfos.as_deref().unwrap_or_default() {
                let ri = PgRef::from_raw(raw).ok_or_else(|| SiftError::invariant("missing column restriction"))?;
                let rc = read_filter_clause(root, ri, fam)?;
                let (kind, eq_strat, is_const) = (rc.kind, rc.equality, rc.is_const);
                let (use_or, const_nonnull) = (rc.use_or, rc.nonnull);
                if kind == 2 && eq_strat {
                    sin.has_eq = true;
                } else if kind == 3 && use_or && eq_strat {
                    let nv = if is_const { rc.length as f64 } else { rc.estimate as f64 };
                    if nv >= 2.0 {
                        sin.has_in = true;
                        if is_const && const_nonnull && nv <= 256.0 && arrs.len() < 8 {
                            if !cs_loaded {
                                let mut vc = leaf::RootCardRange::default();
                                host_result!(leaf::f2r_card_range(
                                    path.as_ptr().cast(),
                                    irel.as_ptr().cast(),
                                    &mut vc
                                ))?;
                                cs_loaded = true;
                                cs_has_range = vc.has_range;
                                cs_min = vc.min_value;
                                cs_max = vc.max_value;
                                if cs_has_range {
                                    sin.has_range = true;
                                    sin.min_i64 = cs_min;
                                    sin.max_i64 = cs_max;
                                }
                            }
                            if cs_has_range && cs_max > cs_min {
                                arrs.push(rc.array.cast());
                            } else {
                                mnc = mnc.max(nv);
                            }
                        } else if !is_const || const_nonnull {
                            mnc = mnc.max(nv);
                        }
                    }
                }
            }
            sin.max_nonconst_runs = mnc;
            let mut val_off: c_int = 0;
            for arr in arrs {
                let mut ac = leaf::RootArrayValues::default();
                host_result!(leaf::f2r_array_values(
                    arr.cast(),
                    &raw mut sin.list_vals[val_off as usize],
                    256 - val_off,
                    &mut ac,
                ))?;
                if ac.fits {
                    let nl = sin.nlists as usize;
                    sin.list_offs[nl] = val_off;
                    sin.list_lens[nl] = ac.count;
                    sin.nlists += 1;
                    val_off += ac.count;
                } else {
                    let nv = ac.length;
                    if nv > sin.max_nonconst_runs {
                        sin.max_nonconst_runs = nv;
                    }
                }
            }
        }
        Ok(guard)
    }
}
