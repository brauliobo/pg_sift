use super::*;
use crate::ile::{host_spec, safety_pred, util};
use crate::plan::consts;
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer, list_node};
use crate::plan::host::inlines::pack;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, operations, pg};
use core::ffi::c_void;
use sift_abi::PgList;
use sift_pg_base::pg::pg_try_call;
pub fn add_relation_paths(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut sift_abi::PgNode,
    rti: u64,
) -> Result<(), SiftError> {
    crate::ile::sip_plan::sip_rel_paths_impl(root.cast(), rel.cast(), rte.cast())?;
    crate::plan::host::invoke::void_ptr_ptr_u32_ptr(
        sift_agg_col_scan_rel_paths as *mut sift_abi::PgNode,
        root,
        rel.cast(),
        rti,
        rte,
    )?;
    Ok(())
}
#[derive(Debug, Default)]
pub struct CostSettingsResult {
    pub slot64_bytes: u64,
    pub acc_bytes: u64,
    pub relid: u64,
    pub is_table: u64,
    pub keys: i64,
    pub aggregates: i64,
    pub hash_limit: f64,
}
pub fn cost_settings(spec: *mut sift_abi::PgNode) -> Result<CostSettingsResult, SiftError> {
    let g7 = snapshot::store_settings();
    let hm = pg::hash_limit()?;
    let rid = fd_get(spec, FD_SIFTAGGSPEC_RELID);
    let it = fd_get(spec, FD_SIFTAGGSPEC_IS_TABLE);
    let nk = fd_get(spec, FD_SIFTAGGSPEC_NKEYS);
    let na = fd_get(spec, FD_SIFTAGGSPEC_NAGGS);
    Ok(CostSettingsResult {
        slot64_bytes: g7.slot_sizes & 0xFFFF,
        acc_bytes: (g7.slot_sizes >> 16) & 0xFFFF,
        relid: rid,
        is_table: it,
        keys: nk as i64,
        aggregates: na as i64,
        hash_limit: hm as f64,
    })
}
pub fn can_use_index(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let [rt, rl, ix, sp] = [root, rel.cast(), index.cast(), spec];
    let ops = if !ix.is_null() && fd_get(ix, FD_INDEXOPTINFO_HYPOTHETICAL) == 0 {
        unsafe {
            pg_try_call(|| {
                (sift_store_ops_for_oid((fd_get(ix, FD_INDEXOPTINFO_INDEXOID)) as u32, false))
                    .cast_mut()
                    .cast::<sift_abi::PgNode>()
            })
        }?
    } else {
        ptr::null_mut()
    };
    let flags = bridge::tail::preagg_flags(ops)?;
    let ext = fd_ptr(sp, FD_SIFTAGGSPEC_EXT);
    Ok(u64::from(
        (flags & 1) != 0
            && if !ext.is_null() {
                fd_get(ext, FD_SIFTAGGEXT_UNNEST) != 0 && (flags & 2) != 0
            } else {
                let rok = fd_get(rl, FD_RELOPTINFO_RELOPTKIND);
                let tpr = fd_ptr(rl, FD_RELOPTINFO_ROOT_PARENT_RELIDS);
                let rids = fd_ptr(rl, FD_RELOPTINFO_RELIDS);
                crate::plan::host::client::bitmap(
                    field_pointer(rt, FD_PLANNERINFO_ALL_BASERELS).cast(),
                )
                .equals(crate::plan::host::client::bitmap(
                    if rok == 2 { tpr } else { rids }.cast(),
                ))
            },
    ))
}
pub fn index_selectivity(
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut sift_abi::PgNode,
    clauses: *mut PgList,
) -> Result<f64, SiftError> {
    let ioid = fd_get(index.cast(), FD_INDEXOPTINFO_INDEXOID);
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((ioid) as u32, false))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
    bridge::tail::answer_fraction(ops, spec, clauses, ioid)
}
pub fn range_prune(quals: *mut sift_abi::PgNode, index_id: u64) -> Result<f64, SiftError> {
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((index_id) as u32, false))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
    bridge::tail::prune_fraction(ops, quals, index_id)
}
#[derive(Debug, Default)]
pub struct OpenFlagsResult {
    pub quals: *mut sift_abi::PgNode,
    pub flags: u64,
}
pub fn open_flags(
    root: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
) -> Result<OpenFlagsResult, SiftError> {
    let [rt, sp] = [root, spec];
    let np = fd_get(sp, FD_SIFTAGGSPEC_NPARTS);
    let mk = fd_ptr(sp, FD_SIFTAGGSPEC_MARKER);
    let ti = fd_get(sp, FD_SIFTAGGSPEC_TEXT_INDEXOID);
    let iq = fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL);
    let vq = fd_ptr(sp, FD_SIFTAGGSPEC_VQUAL);
    let r_ = fd_ptr(sp, FD_SIFTAGGSPEC_ROUTE);
    let ext = fd_ptr(sp, FD_SIFTAGGSPEC_EXT);
    let ok = np == 0
        && mk.is_null()
        && ti == 0
        && !safety_pred::node_has_exec_param_impl(iq)?
        && !safety_pred::node_has_exec_param_impl(vq)?;
    let sb = fd_get(
        field_pointer(rt, FD_PLANNERINFO_GLOB),
        FD_PLANNERGLOBAL_BOUNDPARAMS,
    ) == 0
        && fd_ptr(rt, FD_PLANNERINFO_INIT_PLANS).is_null();
    let (un, each) = if !ext.is_null() {
        let u = fd_get(ext, FD_SIFTAGGEXT_UNNEST);
        let ef = fd_get(ext, FD_SIFTAGGEXT_ELEM_FN);
        let gl = fd_get(ext, FD_SIFTAGGEXT_ELEM_GROUP_LEAF);
        (u != 0, u != 0 && ef == 7 && (gl as i64) >= 0)
    } else {
        (false, false)
    };
    let hr = !r_.is_null() && fd_get(r_, FD_SIFTAGGSCOPEROUTE_SUMMARY_OID) != 0;
    Ok(OpenFlagsResult {
        quals: vq,
        flags: u64::from(hr)
            | (u64::from(un) << 1)
            | (u64::from(ok) << 2)
            | (u64::from(each) << 3)
            | (u64::from(!ext.is_null()) << 4)
            | (u64::from(sb) << 5),
    })
}
pub fn cached_open(relid: u64, is_table: u64) -> Result<u64, SiftError> {
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((relid) as u32, is_table != 0))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
    let features = inspect::features(ops);
    Ok(if (features.scope & 4) != 0 {
        let ins = [relid];
        let mut ca = crate::plan::host::operations::ApScopeExec {
            action: 7,
            mode: 11,
            scope: ops.cast(),
            context: ins.as_ptr().cast_mut().cast(),
            ..Default::default()
        };
        operations::scope_exec(&mut ca)?;
        ca.action
    } else {
        0
    })
}
#[derive(Debug, Default)]
pub struct DimensionPathsResult {
    pub spec: *mut sift_abi::PgNode,
    pub paths: *mut PgList,
    pub count: i64,
}
pub fn dimension_paths(path: *mut sift_abi::PgNode) -> Result<DimensionPathsResult, SiftError> {
    let result;
    let cp = path;
    let is_g = inspect::group_path(cp) != 0;
    let cps = fd_ptr(cp, FD_CUSTOMPATH_CUSTOM_PATHS);
    let cpr = fd_ptr(cp, FD_CUSTOMPATH_CUSTOM_PRIVATE);
    let sp = if is_g && !cps.is_null() && !cpr.is_null() {
        host_spec::spec_unpack_impl(list_ptr(cpr.cast(), 0), core::ptr::null_mut())?
            .cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    if sp.is_null()
        || fd_ptr(sp.cast_const().cast(), FD_SIFTAGGSPEC_EXT).is_null()
        || fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG) != 0
    {
        if !sp.is_null() {
            crate::plan::host::inlines::sift_agg_spec_free(sp.cast())?;
        }
        result = DimensionPathsResult::default();
    } else {
        let nd = fd_get(
            field_pointer(sp, FD_SIFTAGGSPEC_EXT).cast_const().cast(),
            FD_SIFTAGGEXT_NDIMS,
        ) as i64;
        let n = nd.min(list_length(cps.cast()) as i64);
        result = DimensionPathsResult {
            spec: sp.cast(),
            paths: cps.cast(),
            count: n,
        };
    };
    Ok(result)
}
#[derive(Debug, Default)]
pub struct DimensionAtResult {
    pub path: *mut sift_abi::PgNode,
    pub dimension: *mut sift_abi::PgNode,
    pub found: u64,
}
pub fn dimension_at(
    spec: *mut sift_abi::PgNode,
    paths: *mut PgList,
    position: i64,
) -> Result<DimensionAtResult, SiftError> {
    let result;
    let ext = field_pointer(spec, FD_SIFTAGGSPEC_EXT);
    let g3 = snapshot::planner_constants();
    let xdim_sz = (g3.store_sizes >> 16) & 0xFFFF;
    let xd = unsafe {
        fd_addr(ext, FD_SIFTAGGEXT_DIM)
            .cast::<u8>()
            .add((position as usize) * (xdim_sz as usize))
    }
    .cast::<sift_abi::PgNode>();
    let pr = fd_get(xd, FD_SIFTAGGXDIM_PROBED);
    let nk = fd_get(xd, FD_SIFTAGGXDIM_NKEYS);
    if pr == 0 && (nk as i64) > 0 {
        result = DimensionAtResult {
            path: list_node(paths, position).cast(),
            dimension: xd,
            found: 1,
        };
    } else {
        result = DimensionAtResult::default();
    };
    Ok(result)
}
#[derive(Debug, Default)]
pub struct PlanIndexResult {
    pub index: *mut sift_abi::HostIndexOptInfo,
    pub lock_key: i64,
    pub lift_rows: f64,
}
pub fn plan_index(plan: *mut sift_abi::PgNode) -> Result<PlanIndexResult, SiftError> {
    let ix = fd_ptr(plan, FD_AGGPLAN_INDEX);
    let lr = fd_get(plan, FD_AGGPLAN_LIFT_ROWS);
    let lk = fd_get(fd_addr(plan, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_LOCK_K);
    Ok(PlanIndexResult {
        index: ix.cast(),
        lock_key: lk as i64,
        lift_rows: f64::from_bits(lr),
    })
}
pub fn visible_blocks(relid: u64) -> Result<f64, SiftError> {
    let rel = pg::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let result = unsafe { pg_try_call(|| u64::from(sift_vis_nblocks(rel.cast()))) }? as f64;
    pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(result)
}
pub fn leading_attribute(index: *mut sift_abi::HostIndexOptInfo) -> Result<i64, SiftError> {
    let ioid = fd_get(index.cast(), FD_INDEXOPTINFO_INDEXOID);
    let nc = fd_get(index.cast(), FD_INDEXOPTINFO_NCOLUMNS);
    let ik = fd_ptr(index.cast(), FD_INDEXOPTINFO_INDEXKEYS);
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((ioid) as u32, false))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
    let features = inspect::features(ops);
    let mut res = 0i64;
    if (features.order & (1 << 10)) != 0 {
        let ins = [ioid, 0];
        let mut la = crate::plan::host::operations::ApScopeExec {
            action: 7,
            mode: 12,
            scope: ops.cast(),
            context: ins.as_ptr().cast_mut().cast(),
            ..Default::default()
        };
        operations::scope_exec(&mut la)?;
        let l = la.action as i64;
        if l > 0 && l <= nc as i64 {
            res = arr_rw(ik, 4, (l - 1) as u64, false, 1) as i64;
        }
    }
    Ok(res)
}
#[derive(Debug, Default)]
pub struct ColumnEstimateResult {
    pub kind: u64,
    pub default_estimate: u64,
    pub distinct: f64,
    pub width: f64,
}
pub fn column_estimate(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
    column: i64,
    relid: u64,
    indexed: u64,
) -> Result<ColumnEstimateResult, SiftError> {
    let result;
    let ix = index;
    let col = column;
    let at = if indexed != 0 {
        let nc = fd_get(ix.cast(), FD_INDEXOPTINFO_NCOLUMNS);
        let ik = fd_ptr(ix.cast(), FD_INDEXOPTINFO_INDEXKEYS);
        if col > 0 && col <= nc as i64 {
            arr_rw(ik, 4, (col - 1) as u64, false, 1) as i64
        } else {
            0
        }
    } else if col > 0 && (ix.is_null() || safety_pred::index_col_impl(ix.cast(), col as i16) >= 0) {
        col
    } else {
        0
    };
    let ty = if at > 0 {
        pg::attribute_type(relid, at)?
    } else {
        0
    };
    if ty == 0 {
        return Ok(ColumnEstimateResult::default());
    }
    let ti = pg::type_is_array(ty as u32)?;
    let rg = pg::type_cache(ty, 0x800)?;
    if rg.element_type != 0 {
        result = ColumnEstimateResult {
            kind: 1,
            ..Default::default()
        };
    } else if ti != 0 {
        let v = pg::make_var(fd_get(rel.cast(), FD_RELOPTINFO_RELID), at, ty, -1, 0, 0)?;
        let sa = pg::variable_stats(root, v, 0, 0.0)?;
        let aw = pg::average_width(relid, at as u64)?;
        result = ColumnEstimateResult {
            kind: 2,
            default_estimate: sa.default_estimate,
            distinct: sa.distinct_count,
            width: aw as f64,
        };
    } else {
        result = ColumnEstimateResult::default();
    };
    Ok(result)
}
#[derive(Debug, Default)]
pub struct JsonLeafResult {
    pub is_json: u64,
    pub leaf: i64,
    pub weight: f64,
}
pub fn json_leaf(spec: *mut sift_abi::PgNode, attribute: i64) -> Result<JsonLeafResult, SiftError> {
    let (mut ap, at) = (
        crate::plan::host::operations::ApStarPlan::default(),
        attribute as i16,
    );
    let js = crate::plan::host::inlines::sift_agg_vatt_is_json(at as i64);
    let mut jl = 0i64;
    if js && !spec.is_null() {
        let mut col = [0u64; 16];
        ap.plan = spec.cast();
        ap.input = col.as_mut_ptr().cast();
        ap.value = 701;
        ap.kind = 14;
        ap.attribute = i64::from(at);
        let _ = operations::star_plan(&mut {
            ap.action = 10;
            ap
        });
        jl = fd_get(col.as_ptr().cast(), FD_SIFTAGGCOL_JLEAF) as i64;
    }
    let two = at < 0x6400 || (at >= 0x6800 && at < 0x7000) || (at >= 0x7800 && at < 0x7c00);
    Ok(JsonLeafResult {
        is_json: u64::from(js),
        leaf: jl,
        weight: if js { if two { 2.0 } else { 1.0 } } else { 0.0 },
    })
}
#[derive(Debug, Default)]
pub struct ExpressionCostResult {
    pub columns: *mut sift_abi::PgBitmapset,
    pub cost: f64,
}
pub fn expression_cost(
    root: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
    read: *mut sift_abi::PgBitmapset,
    position: i64,
) -> Result<ExpressionCostResult, SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    pack!(ap, p = [root, spec, read.cast()], i = [position]);
    let r = op_d(4, 3, ap)?;
    Ok(ExpressionCostResult {
        columns: r.query.cast(),
        cost: r.cost,
    })
}
#[derive(Debug, Default)]
pub struct ReadColumnsResult {
    pub filter: *mut sift_abi::PgBitmapset,
    pub measure: *mut sift_abi::PgBitmapset,
    pub combined: *mut sift_abi::PgBitmapset,
    pub clauses: *mut PgList,
}
pub fn read_columns(
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
    quals: *mut sift_abi::PgNode,
    attno: i64,
) -> Result<ReadColumnsResult, SiftError> {
    let rl = rel;
    let low = i64::from(consts::FIRST_LOW_INVALID_HEAP_ATT);
    let rid = fd_get(rl.cast(), FD_RELOPTINFO_RELID);
    let bri = fd_ptr(rl.cast(), FD_RELOPTINFO_BASERESTRICTINFO);
    let rtg = fd_ptr(rl.cast(), FD_RELOPTINFO_RELTARGET);
    let mut f = if attno > 0 {
        pg::bms_singleton(attno - low)?
    } else {
        ptr::null_mut()
    };
    for i in 0..list_length(bri.cast()) as i64 {
        let ri = list_node(bri.cast(), i).cast();
        let vs = pg::ast_varattnos(field_pointer(ri, FD_RESTRICTINFO_CLAUSE), rid)?;
        f = pg::bms_add_members(f, vs)?;
    }
    let m = pg::ast_varattnos(field_pointer(rtg, FD_PATHTARGET_EXPRS), rid)?;
    let m2 = if attno > 0 {
        let mc = pg::bms_copy(m)?;
        pg::bms_add_member(mc, attno - low)?
    } else {
        m
    };
    let bq = crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_bq_pg_clauses as *mut sift_abi::PgNode,
        index.cast(),
        quals,
    )?;
    Ok(ReadColumnsResult {
        filter: f.cast(),
        measure: m.cast(),
        combined: m2.cast(),
        clauses: bq.cast(),
    })
}
pub fn compatible_types(
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let t0 = pg::expression_info(left)?;
    let t1 = pg::expression_info(right)?;
    Ok(u64::from(
        t0.ty == t1.ty || crate::plan::host::inlines::sift_int_pair(t0.ty, t1.ty),
    ))
}
pub use crate::ile::util::node_hash_impl as node_hash;
pub fn cardinality_leaf(column: i64, index_id: u64) -> Result<i64, SiftError> {
    Ok(i64::from(util::rel_card_leaf_impl(
        index_id as u32,
        column as i32,
    )?))
}
pub fn table_lead(relid: u64) -> Result<i64, SiftError> {
    Ok(unsafe { pg_try_call(|| (sift_agg_table_lead((relid) as u32)) as i64 as u64) }? as i64)
}
pub fn may_own(access_method: u64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_store_ops_may_own(
        access_method as u32,
        false,
    )))
}
pub fn address_fraction(index_id: u64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(
        unsafe { sift_agg_index_addr_frac((index_id) as u32) }.map(f64::to_bits)?,
    ))
}
pub fn note_qual_estimate(count: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_stat_add(25, count as i64)?;
    Ok(())
}
pub fn relation_flag(rel: *mut sift_abi::HostRelOptInfo) -> Result<u64, SiftError> {
    Ok(inspect::rel_flags(rel.cast()) & 1)
}
pub fn free_spec(spec: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_agg_spec_free(spec)?;
    Ok(())
}
pub fn has_param(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::has_any_param_impl(node)?))
}
pub fn granule_cells(
    view: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut sift_abi::PgNode,
    rows: f64,
) -> Result<f64, SiftError> {
    Ok(f64::from_bits(
        crate::plan::host::invoke::f64_ptr_ptr_ptr_f64(
            sift_agg_preagg_granule_cells as *mut sift_abi::PgNode,
            view,
            index.cast(),
            spec,
            rows.to_bits(),
        )?,
    ))
}
pub fn base_clauses(
    index: *mut sift_abi::HostIndexOptInfo,
    quals: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_bq_pg_clauses as *mut sift_abi::PgNode,
        index.cast(),
        quals,
    )?)
}
