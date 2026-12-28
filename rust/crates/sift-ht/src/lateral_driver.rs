//! Safe Rust lateral sub-select planning driver (`src/agg/lateral_plan.c`):
//! drives `query_shape`, `split_ties`, `unread_left`, `sift_agg_lateral_dim`,
//! `keyed_dim`, and `lateral_join_dim` end-to-end.

use sift_host::SiftError;

use crate::lateral_plan::{
    LAT_PICK_PROBED, LAT_PICK_REJECT, LAT_Q_GATE, LAT_Q_REJECT, LAT_Q_REST, LAT_Q_TIE_0,
    LAT_Q_TIE_1, LAT_ROLE_FACT, LAT_STRAT_DISTINCT_IDX, LAT_STRAT_RANKED, LAT_STRAT_REJECT,
    LAT_STRAT_UNIQUE, LatChooseDimArgs, LatNativeOrderArgs, LatQualIr, LatShapeIn,
    LatUnreadLeftArgs, lat_check_shape, lat_choose_dim, lat_classify_qual, lat_dim_load,
    lat_dim_strategy, lat_keyed_path_cost, lat_native_order, lat_pick_gate_key, lat_skip_keyed,
    lat_ties_finalize, lat_unread_left, lat_validate_dim_keys,
};

/// Opaque PG pointer handle (`0` = null).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LatPtr(pub u64);

/// Extracted tie/gate/rest item produced by inspecting one WHERE conjunct.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatConjunctInfo {
    pub qual: LatPtr,
    pub ir: LatQualIr,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
    pub key0: LatPtr,
    pub probe0: LatPtr,
    pub key1: LatPtr,
    pub probe1: LatPtr,
    pub gate_lifted: LatPtr,
}

/// Extracted `native_scan` & `lateral_dim` metadata.
#[derive(Clone, Debug, Default)]
pub struct LatDimProbeMeta {
    pub unique: bool,
    pub has_sort: bool,
    pub native_backward: bool,
    pub total_order: bool,
    pub reads_row: bool,
    pub scan_kind: u8,
    pub forward: bool,
    pub idx_has_sortop: bool,
    pub idx_nkeycols: i32,
    pub path_rows: f64,
    pub tbm_max_entries: f64,
    pub idx_keys: Vec<i32>,
    pub rev_sort: Vec<bool>,
    pub nulls_first: Vec<bool>,
    pub tie_attnos: Vec<i16>,
    pub cand_ix: LatPtr,
}

/// Unread-left check metadata.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatUnreadMeta {
    pub mode: i32,
    pub is_subquery: bool,
    pub has_offset: bool,
    pub has_baserestrict: bool,
    pub needs_whole_row: bool,
    pub any_visible_needed: bool,
    pub joininfo_bad: bool,
    pub sub_bad: bool,
}

/// Dimension load cost inputs.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatLoadInputs {
    pub total_cost: f64,
    pub read_cost: f64,
    pub sub_total_cost: f64,
    pub rows: f64,
    pub cpu_op_cost: f64,
}

/// Safe host trait bridging PG query/path builders to `sift-ht::lateral_driver`.
pub trait LatPlanHost {
    fn precheck_and_shape(&mut self) -> Result<Option<LatShapeIn>, SiftError>;
    fn where_conjuncts(&mut self) -> Result<Vec<LatConjunctInfo>, SiftError>;
    fn commit_ties(
        &mut self,
        keys: &[LatPtr],
        probes: &[LatPtr],
        colls: &[u32],
        ops: &[u32],
        null_safe: &[bool],
        rest: &[LatPtr],
        gates: &[LatPtr],
        gate_quals: &[LatPtr],
        need_gate_key: bool,
    ) -> Result<(), SiftError>;
    fn unread_meta(&mut self) -> Result<LatUnreadMeta, SiftError>;
    fn dim_probe_meta(&mut self) -> Result<LatDimProbeMeta, SiftError>;
    fn build_unkeyed_dim(
        &mut self,
        strat: u8,
        unread: bool,
        from: i64,
        to: i64,
        ix: LatPtr,
    ) -> Result<bool, SiftError>;
    fn dim_rel_ok(&mut self, keyed: bool) -> Result<bool, SiftError>;
    fn dim_load_inputs(&mut self, keyed: bool) -> Result<LatLoadInputs, SiftError>;
    fn build_keyed_dim(
        &mut self,
        is_ranked: bool,
    ) -> Result<Option<(f64, f64, f64, f64, f64)>, SiftError>;
    fn finish_keyed_cost(&mut self, rows: f64, total_cost: f64) -> Result<(), SiftError>;
    fn keyed_raises(&mut self) -> Result<bool, SiftError>;
    fn unkeyed_raises(&mut self) -> Result<bool, SiftError>;
    fn gate_roles(&mut self, probed: bool) -> Result<(bool, bool, Vec<bool>, Vec<i32>), SiftError>;
    fn apply_gate(&mut self, probed: bool, gk: i32) -> Result<(), SiftError>;
    fn dim_key_checks(
        &mut self,
        probed: bool,
    ) -> Result<(Vec<i32>, Vec<bool>, Vec<bool>), SiftError>;
    fn attach_dim_keys(&mut self, probed: bool) -> Result<bool, SiftError>;
}

/// Full safe Rust driver for `lateral_join_dim` (`src/agg/lateral_plan.c`).
pub fn lat_run_join_dim<H: LatPlanHost>(
    h: &mut H,
    at: i32,
    check_raise: bool,
) -> Result<bool, SiftError> {
    let Some(shape_in) = h.precheck_and_shape()? else {
        return Ok(false);
    };
    let sh_out = lat_check_shape(&shape_in);
    if !sh_out.ok {
        return Ok(false);
    }
    let conjs = h.where_conjuncts()?;
    let (mut keys, mut probes, mut rest, mut gates, mut gate_quals) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut colls, mut ops, mut null_safe) = (Vec::new(), Vec::new(), Vec::new());
    for c in conjs {
        match lat_classify_qual(&c.ir) {
            LAT_Q_REST => rest.push(c.qual),
            LAT_Q_GATE => {
                gates.push(c.gate_lifted);
                gate_quals.push(c.qual);
            }
            LAT_Q_TIE_0 => {
                keys.push(c.key0);
                probes.push(c.probe0);
                colls.push(c.collid);
                ops.push(c.opno);
                null_safe.push(c.null_safe);
            }
            LAT_Q_TIE_1 => {
                keys.push(c.key1);
                probes.push(c.probe1);
                colls.push(c.collid);
                ops.push(c.opno);
                null_safe.push(c.null_safe);
            }
            _ => return Ok(false),
        }
    }
    let (ties_ok, need_gate_key) = lat_ties_finalize(keys.len(), gates.len());
    if !ties_ok {
        return Ok(false);
    }
    h.commit_ties(
        &keys,
        &probes,
        &colls,
        &ops,
        &null_safe,
        &rest,
        &gates,
        &gate_quals,
        need_gate_key,
    )?;
    let um = h.unread_meta()?;
    let unread = lat_unread_left(LatUnreadLeftArgs {
        mode: um.mode,
        is_subquery: um.is_subquery,
        has_offset: um.has_offset,
        limit_is_one: sh_out.limit_is_one,
        has_baserestrict: um.has_baserestrict,
        needs_whole_row: um.needs_whole_row,
        any_visible_needed: um.any_visible_needed,
        joininfo_bad: um.joininfo_bad,
        sub_bad: um.sub_bad,
    });
    let dm = h.dim_probe_meta()?;
    let nkeys = if need_gate_key { 1 } else { keys.len() as i32 };
    let ord = lat_native_order(LatNativeOrderArgs {
        scan_kind: dm.scan_kind,
        forward: dm.forward,
        nkeys,
        idx_has_sortop: dm.idx_has_sortop,
        idx_nkeycols: dm.idx_nkeycols,
        path_rows: dm.path_rows,
        tbm_max_entries: dm.tbm_max_entries,
        idx_keys: &dm.idx_keys,
        rev_sort: &dm.rev_sort,
        nulls_first: &dm.nulls_first,
        tie_attnos: &dm.tie_attnos,
    });
    let strat = lat_dim_strategy(
        dm.unique,
        dm.has_sort,
        dm.native_backward,
        dm.total_order,
        sh_out.is_ranked,
        dm.reads_row,
        ord,
    );
    if strat == LAT_STRAT_REJECT {
        return Ok(false);
    }
    let ix = if strat == LAT_STRAT_DISTINCT_IDX {
        dm.cand_ix
    } else {
        LatPtr(0)
    };
    if !h.build_unkeyed_dim(strat, unread, sh_out.from, sh_out.to, ix)? {
        return Ok(false);
    }
    let ld_ok = h.dim_rel_ok(false)?;
    let li = h.dim_load_inputs(false)?;
    let ld_load = lat_dim_load(
        li.total_cost,
        li.read_cost,
        li.sub_total_cost,
        li.rows,
        li.cpu_op_cost,
        false,
    );
    let skip_k = lat_skip_keyed(check_raise, ld_ok, ld_load);
    let mut has_keyed = false;
    if !unread
        && !skip_k
        && let Some((kr, or, dc, rc, ct)) = h.build_keyed_dim(sh_out.is_ranked)?
    {
        let (rows, total) = lat_keyed_path_cost(kr, or, dc, rc, ct);
        h.finish_keyed_cost(rows, total)?;
        has_keyed = true;
    }
    let kld_load = if has_keyed {
        let ki = h.dim_load_inputs(true)?;
        lat_dim_load(
            ki.total_cost,
            ki.read_cost,
            ki.sub_total_cost,
            ki.rows,
            ki.cpu_op_cost,
            true,
        )
    } else {
        0.0
    };
    let want_k = has_keyed && (kld_load < ld_load || !ld_ok);
    let k_ok = if want_k && check_raise {
        h.dim_rel_ok(true)?
    } else {
        true
    };
    let k_raises = if want_k && check_raise && k_ok {
        h.keyed_raises()?
    } else {
        false
    };
    let u_raises = if want_k && check_raise && (!k_ok || k_raises) && ld_ok {
        h.unkeyed_raises()?
    } else {
        false
    };
    let pick = lat_choose_dim(LatChooseDimArgs {
        has_keyed,
        keyed_load: kld_load,
        unkeyed_load: ld_load,
        unkeyed_ok: ld_ok,
        check_raise,
        keyed_ok: k_ok,
        keyed_raises: k_raises,
        unkeyed_raises: u_raises,
    });
    if pick == LAT_PICK_REJECT {
        return Ok(false);
    }
    let probed = pick == LAT_PICK_PROBED;
    let (has_gates, has_map, ns_slice, groles) = h.gate_roles(probed)?;
    if has_gates {
        let gk = lat_pick_gate_key(has_map, &ns_slice, &groles);
        if gk < 0 {
            return Ok(false);
        }
        h.apply_gate(probed, gk)?;
    }
    let (roles, is_var, pg_ok) = h.dim_key_checks(probed)?;
    if !lat_validate_dim_keys(at, &roles, &is_var, &pg_ok) {
        return Ok(false);
    }
    let _ = (
        LAT_Q_REJECT,
        LAT_STRAT_RANKED,
        LAT_STRAT_UNIQUE,
        LAT_ROLE_FACT,
    );
    h.attach_dim_keys(probed)
}
