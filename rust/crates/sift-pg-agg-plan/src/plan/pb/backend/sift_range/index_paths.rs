#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn add_relation_paths(
    root: *mut c_void,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut c_void,
    rti: u64,
) -> Result<(), SiftError> {
    invoke::call!(
        sift_agg_sip_rel_paths,
        void_ptr_ptr_u32_ptr,
        p2u(root),
        p2u(rel.cast()),
        rti,
        p2u(rte)
    )?;
    invoke::call!(
        sift_agg_col_scan_rel_paths,
        void_ptr_ptr_u32_ptr,
        p2u(root),
        p2u(rel.cast()),
        rti,
        p2u(rte)
    )?;
    Ok(())
}

pub fn cardinality_leaf(column: i64, index_id: u64) -> Result<i64, SiftError> {
    Ok(invoke::call!(sift_agg_rel_card_leaf, int_u32_u32, index_id, column as u64)? as i64)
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

pub fn cost_settings(spec: *mut c_void) -> Result<CostSettingsResult, SiftError> {
    let g7 = crate::plan::host::snapshot::store_settings();
    let hm = pg_leaf::hash_limit()?;
    read_fields!(
        spec,
        rid = FD_SIFTAGGSPEC_RELID,
        it = FD_SIFTAGGSPEC_IS_TABLE,
        nk = FD_SIFTAGGSPEC_NKEYS,
        na = FD_SIFTAGGSPEC_NAGGS
    );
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
    root: *mut c_void,
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut c_void,
) -> Result<u64, SiftError> {
    let [rt, rl, ix, sp] = [root, rel.cast(), index.cast(), spec];
    let ops = if !ix.is_null() && fd_get(ix, FD_INDEXOPTINFO_HYPOTHETICAL) == 0 {
        u2p(invoke::call!(
            sift_store_ops_for_oid,
            ptr_u32_bool,
            fd_get(ix, FD_INDEXOPTINFO_INDEXOID),
            0
        )?)
    } else {
        ptr::null_mut()
    };
    let flags = bridge::tail::preagg_flags(ops)?;
    let ext = fd_get(sp, FD_SIFTAGGSPEC_EXT);
    Ok(u64::from(
        (flags & 1) != 0
            && if ext != 0 {
                fd_get(u2p(ext), FD_SIFTAGGEXT_UNNEST) != 0 && (flags & 2) != 0
            } else {
                read_fields!(
                    rl,
                    rok = FD_RELOPTINFO_RELOPTKIND,
                    tpr = FD_RELOPTINFO_TOP_PARENT_RELIDS,
                    rids = FD_RELOPTINFO_RELIDS
                );
                // RELOPT_OTHER_MEMBER_REL == 2
                crate::plan::host::client::bitmap(
                    u2p(fd_get(rt, FD_PLANNERINFO_ALL_BASERELS)).cast(),
                )
                .equals(crate::plan::host::client::bitmap(
                    u2p(if rok == 2 { tpr } else { rids }).cast(),
                ))
            },
    ))
}

pub fn index_selectivity(
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut c_void,
    clauses: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    let ioid = fd_get(index.cast(), FD_INDEXOPTINFO_INDEXOID);
    let ops = u2p(invoke::call!(
        sift_store_ops_for_oid,
        ptr_u32_bool,
        ioid,
        0
    )?);
    bridge::tail::answer_fraction(ops, spec, clauses, ioid)
}

pub fn table_lead(relid: u64) -> Result<i64, SiftError> {
    Ok(invoke::call!(sift_agg_table_lead, i16_u32, relid)? as i64)
}

pub fn range_prune(quals: *mut c_void, index_id: u64) -> Result<f64, SiftError> {
    let ops = u2p(invoke::call!(
        sift_store_ops_for_oid,
        ptr_u32_bool,
        index_id,
        0
    )?);
    bridge::tail::prune_fraction(ops, quals, index_id)
}

pub fn note_qual_estimate(count: u64) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_stat_add(25, count as i64)?;
    Ok(())
}

pub fn may_own(access_method: u64) -> Result<u64, SiftError> {
    invoke::call!(sift_store_ops_may_own, bool_u32_bool, access_method, 0)
}

#[derive(Debug, Default)]
pub struct OpenFlagsResult {
    pub quals: *mut c_void,
    pub flags: u64,
}

pub fn open_flags(root: *mut c_void, spec: *mut c_void) -> Result<OpenFlagsResult, SiftError> {
    let [rt, sp] = [root, spec];
    read_fields!(
        sp,
        np = FD_SIFTAGGSPEC_NPARTS,
        mk = FD_SIFTAGGSPEC_MARKER,
        ti = FD_SIFTAGGSPEC_TEXT_INDEXOID,
        iq = FD_SIFTAGGSPEC_INDEXQUAL,
        vq = FD_SIFTAGGSPEC_VQUAL,
        r_ = FD_SIFTAGGSPEC_ROUTE,
        ext = FD_SIFTAGGSPEC_EXT
    );
    let ok = np == 0
        && mk == 0
        && ti == 0
        && !crate::ile::safety_pred::node_has_exec_param_impl(iq as *mut _)?
        && !crate::ile::safety_pred::node_has_exec_param_impl(vq as *mut _)?;
    let sb = fd_get(
        u2p(fd_get(rt, FD_PLANNERINFO_GLOB)),
        FD_PLANNERGLOBAL_BOUNDPARAMS,
    ) == 0
        && fd_get(rt, FD_PLANNERINFO_INIT_PLANS) == 0;
    let (un, each) = if ext != 0 {
        read_fields!(
            u2p(ext),
            u = FD_SIFTAGGEXT_UNNEST,
            ef = FD_SIFTAGGEXT_ELEM_FN,
            gl = FD_SIFTAGGEXT_ELEM_GROUP_LEAF
        );
        // SAGG_E_EACH == 7
        (u != 0, u != 0 && ef == 7 && (gl as i64) >= 0)
    } else {
        (false, false)
    };
    let hr = r_ != 0 && fd_get(u2p(r_), FD_SIFTAGGSCOPEROUTE_SUMMARY_OID) != 0;
    Ok(OpenFlagsResult {
        quals: u2p(vq),
        flags: u64::from(hr)
            | (u64::from(un) << 1)
            | (u64::from(ok) << 2)
            | (u64::from(each) << 3)
            | (u64::from(ext != 0) << 4)
            | (u64::from(sb) << 5),
    })
}

pub fn cached_open(relid: u64, is_table: u64) -> Result<u64, SiftError> {
    let ops = u2p(invoke::call!(
        sift_store_ops_for_oid,
        ptr_u32_bool,
        relid,
        u64::from(is_table != 0)
    )?);
    let features = inspect::features(ops);
    Ok(if (features.scope & 4) != 0 {
        let ins = [relid];
        let mut ca = SiftApArgs::default();
        ca.u[0] = 7;
        ca.u[1] = 11;
        ca.p[0] = ops;
        ca.p[2] = ins.as_ptr().cast_mut().cast();
        operations::scope_exec(&mut ca)?;
        ca.u[0]
    } else {
        0
    })
}

#[derive(Debug, Default)]
pub struct DimensionPathsResult {
    pub spec: *mut c_void,
    pub paths: *mut sift_abi::PgList,
    pub count: i64,
}

pub fn dimension_paths(path: *mut c_void) -> Result<DimensionPathsResult, SiftError> {
    let result;
    let cp = path;
    let is_g = inspect::group_path(cp) != 0;
    let [cps, cpr] = fd_batch(
        cp,
        [FD_CUSTOMPATH_CUSTOM_PATHS, FD_CUSTOMPATH_CUSTOM_PRIVATE],
    );
    let sp = if is_g && cps != 0 && cpr != 0 {
        crate::ile::host_spec::spec_unpack_impl(
            list_ptr(u2p(cpr).cast(), 0) as *mut _,
            core::ptr::null_mut(),
        )?
        .cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    if sp.is_null()
        || fd_get(sp, FD_SIFTAGGSPEC_EXT) == 0
        || fd_get(sp, FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG) != 0
    {
        if !sp.is_null() {
            crate::plan::host::inlines::sift_agg_spec_free(sp)?;
        }
        result = DimensionPathsResult::default();
    } else {
        let nd = fd_get(u2p(fd_get(sp, FD_SIFTAGGSPEC_EXT)), FD_SIFTAGGEXT_NDIMS) as i64;
        let n = nd.min(list_length(u2p(cps).cast()) as i64);
        result = DimensionPathsResult {
            spec: sp,
            paths: u2p(cps).cast(),
            count: n,
        };
    };
    Ok(result)
}

#[derive(Debug, Default)]
pub struct DimensionAtResult {
    pub path: *mut c_void,
    pub dimension: *mut c_void,
    pub found: u64,
}

pub fn dimension_at(
    spec: *mut c_void,
    paths: *mut sift_abi::PgList,
    position: i64,
) -> Result<DimensionAtResult, SiftError> {
    let result;
    let ext = u2p(fd_get(spec, FD_SIFTAGGSPEC_EXT));
    let g3 = crate::plan::host::snapshot::planner_constants();
    let xdim_sz = (g3.store_sizes >> 16) & 0xFFFF;
    let xd = (p2u(fd_addr(ext, FD_SIFTAGGEXT_DIM)) + (position as u64) * xdim_sz) as usize
        as *mut c_void;

    let [pr, nk] = fd_batch(xd, [FD_SIFTAGGXDIM_PROBED, FD_SIFTAGGXDIM_NKEYS]);
    if pr == 0 && (nk as i64) > 0 {
        result = DimensionAtResult {
            path: u2p(list_ptr(paths, position)),
            dimension: xd,
            found: 1,
        };
    } else {
        result = DimensionAtResult::default();
    };
    Ok(result)
}

pub fn relation_flag(rel: *mut sift_abi::HostRelOptInfo) -> Result<u64, SiftError> {
    Ok(inspect::rel_flags(rel.cast()) & 1)
}

pub fn free_spec(spec: *mut c_void) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_agg_spec_free(spec)?;
    Ok(())
}

#[derive(Debug, Default)]
pub struct PlanIndexResult {
    pub index: *mut sift_abi::HostIndexOptInfo,
    pub lock_key: i64,
    pub lift_rows: f64,
}

pub fn plan_index(plan: *mut c_void) -> Result<PlanIndexResult, SiftError> {
    let [ix, lr] = fd_batch(plan, [FD_AGGPLAN_INDEX, FD_AGGPLAN_LIFT_ROWS]);
    let lk = fd_get(fd_addr(plan, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_LOCK_K);
    Ok(PlanIndexResult {
        index: u2p(ix).cast(),
        lock_key: lk as i64,
        lift_rows: f64::from_bits(lr),
    })
}

pub fn visible_blocks(relid: u64) -> Result<f64, SiftError> {
    let rel = pg_leaf::table_open(relid, 0)?;
    let result = invoke::call!(sift_vis_nblocks, u32_ptr, p2u(rel))? as f64;
    pg_leaf::table_close(rel, 0)?;
    Ok(result)
}

pub fn leading_attribute(index: *mut sift_abi::HostIndexOptInfo) -> Result<i64, SiftError> {
    read_fields!(
        index.cast(),
        ioid = FD_INDEXOPTINFO_INDEXOID,
        nc = FD_INDEXOPTINFO_NCOLUMNS,
        ik = FD_INDEXOPTINFO_INDEXKEYS
    );
    let ops = u2p(invoke::call!(
        sift_store_ops_for_oid,
        ptr_u32_bool,
        ioid,
        0
    )?);
    let features = inspect::features(ops);
    let mut res = 0i64;
    if (features.order & (1 << 10)) != 0 {
        let ins = [ioid, 0];
        let mut la = SiftApArgs::default();
        la.u[0] = 7;
        la.u[1] = 12;
        la.p[0] = ops;
        la.p[2] = ins.as_ptr().cast_mut().cast();
        operations::scope_exec(&mut la)?;
        let l = la.u[0] as i64;
        if l > 0 && l <= nc as i64 {
            res = arr_rw(u2p(ik), 4, (l - 1) as u64, false, 1) as i64;
        }
    }
    Ok(res)
}

pub fn has_param(node: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::has_any_param_impl(
        node,
    )?))
}

#[derive(Debug, Default)]
pub struct ColumnEstimateResult {
    pub kind: u64,
    pub default_estimate: u64,
    pub distinct: f64,
    pub width: f64,
}

pub fn column_estimate(
    root: *mut c_void,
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
        let [nc, ik] = fd_batch(
            ix.cast(),
            [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS],
        );
        if col > 0 && col <= nc as i64 {
            arr_rw(u2p(ik), 4, (col - 1) as u64, false, 1) as i64
        } else {
            0
        }
    } else if col > 0
        && (ix.is_null()
            || invoke::call!(agg_index_col, int_ptr_i16, p2u(ix.cast()), col as u64)? as i64 >= 0)
    {
        col
    } else {
        0
    };
    let ty = if at > 0 {
        pg_leaf::attribute_type(relid, at)?
    } else {
        0
    };
    if ty == 0 {
        return Ok(ColumnEstimateResult::default());
    }
    let ti = pg_leaf::type_is_array(ty as u32)?;
    // Check type_is_range via TYPECACHE_RANGE_INFO (0x800)
    let rg = pg_leaf::type_cache(ty, 0x800)?;
    if rg.element_type != 0 {
        result = ColumnEstimateResult {
            kind: 1,
            ..Default::default()
        };
    } else if ti != 0 {
        let v = pg_leaf::make_var(fd_get(rel.cast(), FD_RELOPTINFO_RELID), at, ty, -1, 0, 0)?;
        let sa = pg_leaf::variable_stats(root, v, 0, 0.0)?;
        let aw = pg_leaf::average_width(relid, at as u64)?;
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

pub fn json_leaf(spec: *mut c_void, attribute: i64) -> Result<JsonLeafResult, SiftError> {
    let mut ap = SiftApArgs::default();
    let at = attribute as i16;
    let js = crate::plan::host::inlines::sift_agg_vatt_is_json(at as i64);

    let mut jl = 0i64;
    if js && !spec.is_null() {
        let mut col = [0u64; 16];
        ap.p[0] = spec;
        ap.p[1] = col.as_mut_ptr().cast();
        ap.u[1] = 701;
        ap.i[0] = 14;
        ap.i[1] = i64::from(at);
        let _ = operations::star_plan(&mut {
            ap.u[0] = 10;
            ap
        });
        jl = fd_get(col.as_ptr().cast(), FD_SIFTAGGCOL_JLEAF) as i64;
    }
    // SIFT_AGG_JTEXT_VATT=0x6400, JF8=0x6800, JPRES=0x7000, JINT=0x7800, JMEMBER=0x7c00
    let two = at < 0x6400 || (at >= 0x6800 && at < 0x7000) || (at >= 0x7800 && at < 0x7c00);
    Ok(JsonLeafResult {
        is_json: u64::from(js),
        leaf: jl,
        weight: if js { if two { 2.0 } else { 1.0 } } else { 0.0 },
    })
}

pub fn address_fraction(index_id: u64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(invoke::call!(
        sift_agg_index_addr_frac,
        f64_u32,
        index_id
    )?))
}

#[derive(Debug, Default)]
pub struct ExpressionCostResult {
    pub columns: *mut sift_abi::PgBitmapset,
    pub cost: f64,
}

pub fn expression_cost(
    root: *mut c_void,
    spec: *mut c_void,
    read: *mut sift_abi::PgBitmapset,
    position: i64,
) -> Result<ExpressionCostResult, SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(ap, p = [root, spec, read.cast()], i = [position]);
    let r = op_d(4, 3, ap)?;
    Ok(ExpressionCostResult {
        columns: r.p[0].cast(),
        cost: r.d[0],
    })
}

pub fn granule_cells(
    view: *mut c_void,
    index: *mut sift_abi::HostIndexOptInfo,
    spec: *mut c_void,
    rows: f64,
) -> Result<f64, SiftError> {
    Ok(f64::from_bits(invoke::call!(
        sift_agg_preagg_granule_cells,
        f64_ptr_ptr_ptr_f64,
        p2u(view),
        p2u(index.cast()),
        p2u(spec),
        rows.to_bits()
    )?))
}

#[derive(Debug, Default)]
pub struct ReadColumnsResult {
    pub filter: *mut sift_abi::PgBitmapset,
    pub measure: *mut sift_abi::PgBitmapset,
    pub combined: *mut sift_abi::PgBitmapset,
    pub clauses: *mut sift_abi::PgList,
}

pub fn read_columns(
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
    quals: *mut c_void,
    attno: i64,
) -> Result<ReadColumnsResult, SiftError> {
    let rl = rel;
    let low = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
    read_fields!(
        rl.cast(),
        rid = FD_RELOPTINFO_RELID,
        bri = FD_RELOPTINFO_BASERESTRICTINFO,
        rtg = FD_RELOPTINFO_RELTARGET
    );
    let mut f = if attno > 0 {
        pg_leaf::bms_singleton(attno - low)?
    } else {
        ptr::null_mut()
    };
    for i in 0..list_length(u2p(bri).cast()) as i64 {
        let ri = u2p(list_ptr(u2p(bri).cast(), i));
        let vs = pg_leaf::ast_varattnos(u2p(fd_get(ri, FD_RESTRICTINFO_CLAUSE)), rid)?;
        f = pg_leaf::bms_add_members(f, vs)?;
    }
    let m = pg_leaf::ast_varattnos(u2p(fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)), rid)?;
    let m2 = if attno > 0 {
        let mc = pg_leaf::bms_copy(m)?;
        pg_leaf::bms_add_member(mc, attno - low)?
    } else {
        m
    };
    let bq = u2p(invoke::call!(
        sift_agg_bq_pg_clauses,
        ptr_ptr_ptr,
        p2u(index.cast()),
        p2u(quals)
    )?);
    Ok(ReadColumnsResult {
        filter: f.cast(),
        measure: m.cast(),
        combined: m2.cast(),
        clauses: bq.cast(),
    })
}

pub fn compatible_types(left: *mut c_void, right: *mut c_void) -> Result<u64, SiftError> {
    let t0 = pg_leaf::expression_info(left)?;
    let t1 = pg_leaf::expression_info(right)?;
    Ok(u64::from(
        t0.ty == t1.ty || crate::plan::host::inlines::sift_int_pair(t0.ty, t1.ty),
    ))
}

pub fn node_hash(node: *mut c_void) -> Result<u64, SiftError> {
    crate::ile::util::node_hash_impl(node)
}

pub fn base_clauses(
    index: *mut sift_abi::HostIndexOptInfo,
    quals: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_agg_bq_pg_clauses,
        ptr_ptr_ptr,
        p2u(index.cast()),
        p2u(quals)
    )?))
}
