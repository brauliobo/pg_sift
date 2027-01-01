use crate::ile::unique_key::UniqueIndexKey;
use crate::plan::host::pg::RelationPaths;
use sift_pg_base::pg::borrow::PgRefOpt as _;
mod side;
use super::exists_raise::keyed_dim_may_raise;
use super::key_rels::{Expr, KeyShape, Rel, Root, key_rels, key_rows, key_ties, keys_query, raw};
use super::keys_src::unique_index_on;
use super::lat_keys::{gated_probe_impl, keys_order, outer_cols_impl, outer_cols_match};
use super::lat_memo::{
    CSiftAggLatLevels, DimPlan, lat_levels_of_impl, lat_levels_query, lat_lift_columns_impl,
    lateral_memo_find_dim_impl, lateral_memo_plan_keyed_impl, lateral_memo_put_dim_impl,
};
use super::native;
use super::safety::{agg_planned_dim_may_raise, node_may_raise_impl, planned_query_may_raise_impl, rte_has_rls_impl};
use super::unique_key::unique_key_under;
use crate::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION, RTE_SUBQUERY, SAGG_J_LEFT_EQUI};
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::ile::pg::{
    TAG_BITMAP_HEAP_PATH, TAG_INDEX_PATH, TAG_RANGETBLREF, TAG_VAR, copy_object, expr_type, index_opt_keys,
    list_append, list_concat, list_first, list_len, node_tag, pg_globals, set_join_quals, u64_ptr,
};
use crate::plan::abi::join::{CSiftAggJoinShape, CSiftAggLateralDim};
use crate::plan::consts::FORWARD_SCAN;
use crate::plan::expr::compile::pgexpr_plan_ok;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use crate::plan::join::plan::{add_key_expr_mode, expr_role_impl};
use crate::plan::join::search::exports::join_dim_rel_ok;
use crate::plan::pb::read_plan::enabled_dim_price;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_ht::lateral_driver::{
    LatConjunctInfo, LatDimProbeMeta, LatLoadInputs, LatPlanHost, LatPtr, LatTie, LatUnreadMeta, lat_run_join_dim,
};
use sift_ht::lateral_plan::{LatQualIr, LatShapeIn, LatSideIr};
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::{exprs, planner};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::{Node, pg as sys};
const BACKWARD_SCAN: u64 = (-1i32) as i64 as u64;
use super::lat_plan::*;
struct IleLatHost<'a> {
    root: Root<'a>,
    home: Root<'a>,
    map: Option<&'a [u32]>,
    lateral: Rel<'a>,
    relid: u32,
    sh: &'a mut CSiftAggJoinShape,
    at: usize,
    outer_resid_len: i32,
    ndims: i32,
    sp: Expr<'a>,
    lrte: PgRef<'a, sys::RangeTblEntry>,
    index: Option<PgRef<'a, sys::IndexOptInfo>>,
    source_oid: u32,
    t: Ties<'a>,
    krels: Vec<Rel<'a>>,
    attrs: PgSet<'a>,
    dims: [CSiftAggLateralDim; 2],
    fl_low: i32,
}
fn build_dim_rel(
    h: &IleLatHost<'_>,
    sub: Root<'_>,
    out: &mut CSiftAggLateralDim,
) -> Result<*mut sift_abi::HostRelOptInfo, SiftError> {
    Ok(dimension_rel(h.root, h.lateral, h.relid, sub, &h.t, h.attrs, h.map, out, h.fl_low)?.cast())
}
impl LatPlanHost for IleLatHost<'_> {
    fn precheck_and_shape(&mut self) -> Result<Option<LatShapeIn>, SiftError> {
        let lw = fields::relation(self.lateral.as_ptr().cast());
        let l2 = native::rel_facts_raw(self.lateral.as_ptr())?;
        if lw[3] != u64::from(RTE_SUBQUERY) || l2[5] == 0 {
            return Ok(None);
        }
        let q = pg_fields::subquery(self.lrte.as_ptr().cast());
        let qfl = native_ast::query_flags(q.cast());
        let rt = pg_fields::rtable(q.cast()).cast::<c_void>();
        let flist = u64_ptr::<PgNode>(native_ast::fromlist(q.cast()));
        let jquals = native_ast::quals(q.cast());
        let rte = if list_len(crate::pg::planner_node(&rt.cast())) == 1 {
            list_first(crate::pg::planner_list(&rt.cast())).as_ptr().cast::<sift_abi::PgNode>()
        } else {
            core::ptr::null_mut()
        };

        const DISALLOWED: u64 = (1 << 2)
            | (1 << 3)
            | (1 << 4)
            | (1 << 5)
            | (1 << 7)
            | (1 << 8)
            | (1 << 9)
            | (1 << 10)
            | (1 << 11)
            | (1 << 12)
            | (1 << 14)
            | (1 << 15);
        let basic = (qfl & (DISALLOWED | 1)) == 1
            && pg_fields::groups(q.cast()).is_null()
            && pg_fields::distinct(q.cast()).is_null()
            && !rte.is_null()
            && list_len(crate::pg::planner_node(&flist.cast())) == 1
            && jquals != 0
            && node_tag(list_first(crate::pg::planner_list(&flist.cast()))) == TAG_RANGETBLREF;
        let subquery = self.lrte.subquery();
        let lim_c = count_of(subquery.and_then(|q| q.limit_count()))?;
        let loff = subquery.and_then(|q| q.limit_offset());
        let off_c = if loff.is_none() { 0 } else { count_of(loff)? };
        let has_sort = !pg_fields::sort(q.cast()).is_null();
        let safe_src = if basic {
            let rfl = native_ast::rte_flags(rte.cast())?;
            let stored = (rfl & 0xff) as u32 == RTE_RELATION
                && matches!(((rfl >> 8) & 0xff) as u32, RELKIND_RELATION | RELKIND_MATVIEW);
            let relid = pg_fields::relid(rte.cast());
            self.source_oid = relid as u32;
            let tl = pg_fields::targets(q.cast()).cast::<PgNode>();
            let jt = crate::pg::node_ptr(fields::query((q).cast())[3]);
            stored
                && ((rfl >> 18) & 1) == 0
                && !rte_has_rls_impl(crate::pg::required_node(&q)?, crate::pg::planner_node(&rte), false)?
                && native::children_ptr(relid)?.is_null()
                && native_ast::volatile(tl.cast_const())? == 0
                && native_ast::volatile(jt.cast_const())? == 0
                && !node_may_raise_impl(crate::pg::planner_node(&tl.cast()))?
                && !node_may_raise_impl(crate::pg::planner_node(&jt.cast()))?
        } else {
            false
        };
        let flags = u32::from(basic)
            | (u32::from(loff.is_some()) << 1)
            | (u32::from(has_sort) << 2)
            | (u32::from(safe_src) << 3);
        Ok(Some(LatShapeIn { flags, limit_count: lim_c, offset_count: off_c }))
    }
    fn where_conjuncts(&mut self) -> Result<Vec<LatConjunctInfo>, SiftError> {
        let sub = self.lrte.subquery().ok_or_else(|| SiftError::invariant("missing lateral subquery"))?;
        let conjs: Vec<_> = match sub.jointree().and_then(PgRef::<sys::FromExpr>::quals) {
            None => Vec::new(),
            Some(quals) => match exprs::and_args(quals) {
                Some(args) => args.iter().flatten().collect(),
                None if is_true(quals) => Vec::new(),
                None => vec![quals],
            },
        };
        let mut out = Vec::with_capacity(conjs.len());
        for qual in conjs {
            let negated = qual.cast::<sys::BoolExpr>().filter(|node| node.boolop() == sys::BoolExprType::NOT_EXPR);
            let distinct =
                negated.and_then(|not| not.args().get(0)).filter(|arg| arg.tag() == sys::NodeTag::T_DistinctExpr);
            let ns = distinct.is_some();
            let operator = distinct.or_else(|| (qual.tag() == sys::NodeTag::T_OpExpr).then_some(qual));
            let call = operator.and_then(PgRef::operator).map(|(_, call)| call);
            let is_op = call.is_some();
            let r = lat_levels_of_impl(Some(qual))?;
            let (nargs, opno, icoll) =
                call.map_or((0, 0, 0), |call| (call.args().len() as i32, call.opno(), call.inputcollid()));
            let mut hj = false;
            let (mut s0, mut s1) = (
                LatSideIr {
                    inner_var: false,
                    outer_local: false,
                    outer_up1: false,
                    outer_up2: false,
                    outer_deeper: false,
                    outer_vol: false,
                    lift_ok: false,
                    types_agree: false,
                    inner_varno: 0,
                    inner_attno: 0,
                },
                LatSideIr {
                    inner_var: false,
                    outer_local: false,
                    outer_up1: false,
                    outer_up2: false,
                    outer_deeper: false,
                    outer_vol: false,
                    lift_ok: false,
                    types_agree: false,
                    inner_varno: 0,
                    inner_attno: 0,
                },
            );
            let (mut k0, mut p0, mut k1, mut p1) = (ptr::null(), ptr::null_mut(), ptr::null(), ptr::null_mut());
            if is_op && nargs == 2 && opno < FIRST_NORMAL_OID && (r.up1 || r.up2) && !r.deeper {
                let (a0, a1) = call.map_or((None, None), |call| (call.args().get(0), call.args().get(1)));
                hj = native::operand_bool(
                    22,
                    u64::from(opno),
                    u64::from(expr_type(crate::pg::planner_node(&raw(a0)))?),
                    0,
                    ptr::null_mut(),
                )?;
                if hj {
                    (s0, k0, p0) = self.pack_side(a0, a1, icoll)?;
                    (s1, k1, p1) = self.pack_side(a1, a0, icoll)?;
                }
            }
            let mut qv = false;
            let mut glok = false;
            let mut gl: *mut PgNode = ptr::null_mut();
            if !r.local && !r.deeper && (r.up1 || r.up2) && !(r.up2 && self.map.is_none()) {
                qv = native_ast::volatile(raw(Some(qual)))? != 0;
                if !qv {
                    (gl, glok) = lat_lift_columns_impl(Some(qual), self.map)?;
                }
            }
            out.push(LatConjunctInfo {
                qual: LatPtr(u64_p(qual.as_ptr())),
                ir: LatQualIr {
                    local: r.local,
                    up1: r.up1,
                    up2: r.up2,
                    deeper: r.deeper,
                    has_map: self.map.is_some(),
                    is_op_or_ns: is_op,
                    hashjoinable: hj,
                    qual_vol: qv,
                    gate_lift_ok: glok,
                    nargs,
                    opno,
                    s0,
                    s1,
                },
                opno,
                collid: icoll,
                null_safe: ns,
                key0: LatPtr(u64_p(k0)),
                probe0: LatPtr(u64_p(p0)),
                key1: LatPtr(u64_p(k1)),
                probe1: LatPtr(u64_p(p1)),
                gate_lifted: LatPtr(u64_p(gl)),
            });
        }
        Ok(out)
    }
    fn commit_ties(
        &mut self,
        ties: &[LatTie],
        rest: &[LatPtr],
        gates: &[(LatPtr, LatPtr)],
        need_gate_key: bool,
    ) -> Result<(), SiftError> {
        // SAFETY: the driver only returns expression handles registered during this planner invocation.
        let expr = |p: LatPtr| unsafe { planner::live::<Node, _>(u64_ptr::<PgNode>(p.0)) };
        if need_gate_key {
            let one = native::constant_ptr(u64::from(INT4OID), -1i32 as i64 as u64, 0, 4, 1, 0, 1)?;
            // SAFETY: the new constant is a planner expression.
            let key = unsafe { planner::live(one)? };
            self.t.keys = vec![Tie { key, probe: exprs::copy(key)?, collation: 0, operator: 0, null_safe: false }];
        } else {
            for tie in ties {
                self.t.keys.push(Tie {
                    key: exprs::copy(expr(tie.key)?)?,
                    probe: expr(tie.probe)?,
                    collation: tie.collid,
                    operator: tie.opno,
                    null_safe: tie.null_safe,
                });
            }
        }
        let rest = rest.iter().copied().map(expr).collect::<Result<Vec<_>, _>>()?;
        self.t.rest = exprs::list_of(&rest)?;
        let mut lifted = Vec::with_capacity(gates.len());
        for &(gate, qual) in gates {
            lifted.push(expr(gate)?);
            self.t.gate_quals.push(expr(qual)?);
        }
        self.t.gates = exprs::list_of(&lifted)?;
        Ok(())
    }
    fn unread_meta(&mut self) -> Result<LatUnreadMeta, SiftError> {
        let mode = self.sh.dim[self.at].mode as i32;
        let lw = native::rel_info_raw(self.lateral.as_ptr().cast())?;
        let lexprs = crate::pg::node_ptr(native::rel_paths_raw(self.lateral.as_ptr().cast())?[1]);
        let mut attrs = native::attributes_ptr(lexprs, lw[0], self.attrs.as_ptr().cast())?;
        for restriction in self.lateral.baserestrictinfo().of::<sys::RestrictInfo>() {
            let cl = crate::pg::node_ptr(native::restriction_raw(restriction.as_ptr().cast())?[0]);
            attrs = native::attributes_ptr(cl, lw[0], attrs.cast())?;
        }
        self.attrs = unsafe { PgSet::from_raw(attrs.cast()) };
        let subq = pg_fields::subquery(self.lrte.as_ptr().cast());
        let stl = pg_fields::targets(subq.cast());
        let mut any_v = false;
        for item in crate::plan::host::client::list_ptrs(stl.cast()) {
            let meta = pg_fields::target_info((item) as *const _);
            if (meta & 1) == 0 && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low) {
                any_v = true;
            }
        }
        let mut jb = false;
        for ri in self.lateral.joininfo().of::<sys::RestrictInfo>() {
            let item = ri.as_ptr().cast::<PgNode>();
            let cl = crate::pg::node_ptr(native::restriction_raw(item)?[0]);
            jb |= node_may_raise_impl(crate::pg::planner_node(&cl.cast()))?
                || native_ast::volatile(cl.cast_const())? != 0;
        }
        let subroot = u64_ptr::<PgNode>(fields::relation(self.lateral.as_ptr().cast())[2]);
        let sb = if !any_v && !jb && mode == (SAGG_J_LEFT_EQUI as i32) {
            native_ast::volatile(subq.cast())? != 0
                || agg_planned_dim_may_raise(self.home, crate::pg::planner_node(&subq))
                || (!subroot.is_null() && planned_query_may_raise_impl(crate::pg::required_node(&subroot.cast())?)?)
        } else {
            false
        };
        let lr_kind = fields::rte((self.lrte.as_ptr()).cast())[0];
        let loff = fields::query((subq).cast())[6];
        Ok(LatUnreadMeta {
            mode,
            is_subquery: lr_kind == u64::from(RTE_SUBQUERY),
            has_offset: loff != 0,
            has_baserestrict: !self.lateral.baserestrictinfo().is_empty(),
            needs_whole_row: needed_column(self.attrs, 0, self.fl_low),
            any_visible_needed: any_v,
            joininfo_bad: jb,
            sub_bad: sb,
        })
    }
    fn dim_probe_meta(&mut self) -> Result<LatDimProbeMeta, SiftError> {
        let sc = native_scan(self.lateral)?.map_or(ptr::null(), |p| p.as_ptr().cast::<PgNode>());
        let sc_tag = node_tag(crate::pg::planner_node(&sc.cast_mut().cast()));
        let scw = native::path_info_raw(sc as *mut _)?;
        let ip = if sc_tag == TAG_INDEX_PATH {
            sc
        } else if sc_tag == TAG_BITMAP_HEAP_PATH
            && node_tag(crate::pg::planner_node(&u64_ptr(scw[1]))) == TAG_INDEX_PATH
        {
            u64_ptr(scw[1])
        } else {
            ptr::null()
        };
        let ix =
            if !ip.is_null() { u64_ptr::<c_void>(native::path_info_raw(ip as *mut _)?[2]) } else { ptr::null_mut() };
        let mut ks = Vec::with_capacity(32);
        ks.extend(self.t.keys.iter().take(8).map(|tie| UniqueIndexKey {
            expr: Some(tie.key),
            opno: tie.operator,
            collid: tie.collation,
            null_safe: tie.null_safe,
        }));
        let nk_keys = ks.len();
        let src_oid = self.source_oid;
        let uniq = unique_key_under(src_oid, 1, &ks, self.t.rest)?;
        let subq = pg_fields::subquery(self.lrte.as_ptr().cast());
        let scl = pg_fields::sort(subq.cast()).cast::<c_void>();
        let stl = pg_fields::targets(subq.cast());
        let mut tord = false;
        if !uniq && !scl.is_null() && self.t.keys.len() <= 32 {
            let mut ok_o = true;
            let mut no = 0usize;
            for sgc in crate::plan::host::client::list_ptrs(scl.cast()) {
                let v = u64_ptr::<PgNode>(native_ast::sort_expr(sgc.cast(), stl.cast())?);
                if node_tag(crate::pg::planner_node(&v.cast())) != TAG_VAR || ks.len() == 32 {
                    ok_o = false;
                    break;
                }
                let vv = pg_fields::var_info(v.cast());
                if (vv & 0xffff) != 1 || ((vv >> 32) & 0xffff) != 0 || ((vv >> 16) & 0xffff) as i16 <= 0 {
                    ok_o = false;
                    break;
                }
                let eqop = fields::sort_group((sgc).cast())[1] as u32;
                let vc = pg_fields::var_collation(v.cast()) as u32;
                ks.push(UniqueIndexKey {
                    expr: unsafe { PgRef::from_raw(v.cast()) },
                    opno: eqop,
                    collid: vc,
                    null_safe: false,
                });
                no += 1;
            }
            if ok_o {
                tord = unique_index_on(src_oid, 1, nk_keys, no, &ks, PgListRef::NIL, 32)?;
            }
        }
        let mut rr = false;
        for te in crate::plan::host::client::list_ptrs(stl.cast()) {
            let meta = pg_fields::target_info(te.cast());
            if (meta & 1) == 0 && needed_column(self.attrs, ((meta >> 33) & 0xffff) as i16, self.fl_low) {
                rr |= native::operand_bool(2, pg_fields::target_expr(te.cast()), 0, 0, ptr::null_mut())?;
            }
        }
        let tie_attnos =
            self.t.keys.iter().filter_map(|tie| tie.key.cast::<sys::Var>()).take(8).map(|var| var.varattno()).collect();
        self.index = None;
        let (idx_nk, idx_keys, rev_sort, nulls_first, has_sortop) = if !ix.is_null() {
            let ix5 = native::index_facts_raw(ix)?;
            let sfw = native::make_raw(12, ix, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let n = ix5[1] as usize;
            // SAFETY: the scan path owns its index metadata and key arrays for this planning run.
            unsafe {
                self.index = PgRef::from_raw(ix.cast());
                (
                    n as i32,
                    index_opt_keys(ix5[7], n).to_vec(),
                    opt_slice(u64_ptr::<bool>(sfw[1]), n).to_vec(),
                    opt_slice(u64_ptr::<bool>(sfw[2]), n).to_vec(),
                    sfw[0] != 0,
                )
            }
        } else {
            (0, Vec::new(), Vec::new(), Vec::new(), false)
        };
        let path_rows = if !ip.is_null() { f64::from_bits(native::path_facts_raw(ip.cast_mut())?[5]) } else { 0.0 };
        let tbm_max = planner::bitmap_entries_in_work_mem()?;
        let scan_kind = if (scw[0] & 2) != 0 {
            1
        } else if sc_tag == TAG_INDEX_PATH {
            2
        } else if !ip.is_null() {
            3
        } else {
            0
        };
        Ok(LatDimProbeMeta {
            unique: uniq,
            has_sort: !scl.is_null(),
            native_backward: sc_tag == TAG_INDEX_PATH && scw[7] == BACKWARD_SCAN,
            total_order: tord,
            reads_row: rr,
            forward: sc_tag == TAG_INDEX_PATH && scw[7] == FORWARD_SCAN,
            idx_has_sortop: has_sortop,
            scan_kind,
            idx_nkeycols: idx_nk,
            path_rows,
            tbm_max_entries: tbm_max,
            idx_keys,
            rev_sort,
            nulls_first,
            tie_attnos,
        })
    }
    fn build_unkeyed_dim(&mut self, strat: u8, unread: bool, from: i64, to: i64) -> Result<bool, SiftError> {
        let sub = self.lrte.subquery().ok_or_else(|| SiftError::invariant("missing lateral subquery"))?;

        let ix = self.index.filter(|_| strat == sift_ht::lateral_plan::LAT_STRAT_DISTINCT_IDX);
        let mut r = CSiftAggLatLevels::default();
        let dq = if strat == 1 {
            ranked_query(self.attrs, sub, &self.t, from, to, &mut r, self.fl_low)?
        } else {
            dimension_query(self.attrs, sub, &self.t, strat == 2, ix, self.fl_low)?
        };
        let Some(dq) = dq else { return Ok(false) };
        if strat != 1 {
            if unread {
                let f = native::operand_ptr(17, 0, 0, 0, ptr::null_mut())?;
                set_join_quals(dq.as_ptr().cast(), f);
            }
            lat_levels_query(dq, &mut r)?;
        }
        if r.up1 || r.up2 || r.deeper {
            return Ok(false);
        }
        let ix_oid =
            if let Some(index) = ix { native::index_info_raw(index.as_ptr().cast::<PgNode>())?[1] as u32 } else { 0 };
        let mut sup = DimSup { sub, t: &self.t, ix, unique: strat == 2, fl_low: self.fl_low };
        let plan = if let Some(hit) =
            lateral_memo_find_dim_impl(self.root, dq, ix_oid, self.attrs, unread, strat == 1, &mut sup)?
        {
            hit
        } else {
            // SAFETY: copyObject preserves the query type and allocates in this context.
            let dqk = unsafe { planner::live(copy_object(dq.as_ptr().cast())?)? };
            #[cfg(feature = "testing")]
            crate::plan::dim::lateral_memo::sift_agg_lateral_memo_note_dim_plan();
            let planned = planner::plan_subquery(self.root, dq, planner::entry_name(self.lrte)?)?;
            let cheap = planner::final_path(planned, true)?;
            let mut plan = DimPlan { sub: planned, subpath: cheap };
            if ix.is_some() {
                plan.subpath = None;
                let nk = self.t.keys.len();
                let cheap_rows =
                    f64::from_bits(native::path_facts_raw(cheap.map_or(ptr::null_mut(), |p| p.as_ptr()))?[5]);
                let f_ut = native::make_raw(11, planned.as_ptr(), 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[4];
                if let Some(rel) = planned.rel(1) {
                    RelationPaths::inspect(rel, |lists| -> Result<(), SiftError> {
                        for path in lists.paths().of::<sys::Path>() {
                            let p = path.as_ptr().cast::<PgNode>();
                            let Some(scan) = scan_of(path) else {
                                continue;
                            };
                            let sp = scan.as_ptr().cast::<PgNode>();
                            if node_tag(crate::pg::planner_node(&sp)) != TAG_INDEX_PATH {
                                continue;
                            }
                            let spw = native::path_info_raw(sp as *mut _)?;
                            let sp_oid = native::index_info_raw((spw[2]) as *mut _)?[1] as u32;
                            let p_has_param = (native::path_facts_raw(p)?[0] & 1) != 0;
                            let pks = u64_ptr::<c_void>(native::path_info_raw(p as *mut _)?[3]);
                            if sp_oid == ix_oid
                                && !p_has_param
                                && spw[7] == FORWARD_SCAN
                                && list_len(crate::pg::planner_node(&pks.cast())) as usize >= nk
                            {
                                // SAFETY: the planner state of the subquery keeps its paths and its target.
                                plan.subpath = unsafe {
                                    let target = planner::live(crate::pg::node_ptr(f_ut))?;
                                    PgRef::from_raw(planner::distinct_projection(
                                        planned, path, nk, cheap_rows, target,
                                    )?)
                                };
                                break;
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            lateral_memo_put_dim_impl(self.root, dqk, ix_oid, self.attrs, unread, strat == 1, &plan)?;
            plan
        };
        let Some(path) = plan.subpath else { return Ok(false) };
        let mut ld = self.dims[0];
        ld.ranked = strat == 1;
        ld.gates = self.t.gates.as_ptr().cast();
        ld.rel = build_dim_rel(self, plan.sub, &mut ld)?;
        self.dims[0] = ld;
        if ld.rel.is_null() {
            return Ok(false);
        }
        attach_dim_path(unsafe { planner::live(ld.rel)? }, path)?;
        Ok(true)
    }
    fn dim_rel_ok(&mut self, keyed: bool) -> Result<bool, SiftError> {
        let rel = self.used_dim(keyed).rel;
        join_dim_rel_ok(self.root, unsafe { sift_pg_base::pg::planner::live(rel)? }, self.ndims as i32)
    }
    fn dim_load_inputs(&mut self, keyed: bool) -> Result<LatLoadInputs, SiftError> {
        let rel = self.used_dim(keyed).rel;
        let p = u64_ptr::<c_void>(native::rel_facts_raw(rel)?[4]);
        let sub = u64_ptr::<c_void>(native::path_info_raw(p as *mut _)?[1]);
        let pw = native::path_facts_raw(p)?;
        let sw = native::path_facts_raw(sub)?;
        let fact = self.sh.fact;
        let rc = if keyed {
            0.0
        } else {
            // SAFETY: the shape holds the fact relation and the facts of the path name its subpath.
            let (path, fact) = unsafe { (PgRef::from_raw(sub.cast()), PgRef::from_raw(fact.cast())) };
            enabled_dim_price(Some(self.root), path, true, 0, fact)?
        };
        let g = pg_globals()?;
        Ok(LatLoadInputs {
            total_cost: f64::from_bits(pw[4]),
            read_cost: rc,
            sub_total_cost: f64::from_bits(sw[4]),
            rows: f64::from_bits(native::rel_info_raw(rel as *mut _)?[5]),
            cpu_op_cost: g.cpu_operator_cost,
        })
    }
    fn build_keyed_dim(&mut self, is_ranked: bool) -> Result<Option<(f64, f64, f64, f64, f64)>, SiftError> {
        if is_ranked || !planner::nestloop_allowed(self.lateral) {
            return Ok(None);
        }
        let f_id = native::rel_info_raw(self.sh.fact as *mut _)?[0];
        let frte = native::rte_ptr(self.root.as_ptr().cast(), f_id)?;
        let ffl = native_ast::rte_flags(frte.cast())?;
        if (ffl & 0xff) as u32 != RTE_RELATION || ((ffl >> 20) & 1) != 0 {
            return Ok(None);
        }
        let subq = self.lrte.subquery().ok_or_else(|| SiftError::invariant("missing lateral subquery"))?;
        let sub = ungated_sub(subq, &self.t, self.attrs, self.map, self.fl_low)?;
        if sub.is_null() {
            return Ok(None);
        }
        // SAFETY: the planner keeps the ungated query, root and shape live.
        let (root, shape, query) = unsafe { (self.root, KeyShape::read(self.sh)?, planner::live(sub)?) };
        let columns = outer_cols_impl(query)?;
        if !outer_cols_match(columns, &self.t.keys) {
            return Ok(None);
        }
        let Some(among) = key_rels(root, &shape, self.at, columns)? else {
            return Ok(None);
        };
        let mut kquals = ptr::null_mut();
        for tie in key_ties(root, &among)? {
            kquals = list_append(kquals, tie.as_ptr().cast())?;
        }
        kquals = list_concat(kquals, self.t.gates.as_ptr().cast())?;
        for item in crate::plan::host::client::list_ptrs(self.sh.resid.cast()) {
            let riw = native::restriction_raw(item)?;
            if (riw[6] & 1) == 0
                && !node_may_raise_impl(crate::pg::planner_node(&u64_ptr(riw[0])))?
                && native_ast::volatile((riw[0]) as *const _)? == 0
            {
                kquals = native::change_ptr(kquals, 7, riw[0], 0)?.cast();
            }
        }
        let Some(keys) = keys_query(root, &among, unsafe { PgListRef::from_raw(kquals.cast()) }, columns)? else {
            return Ok(None);
        };
        if !self.sh.elem.is_null() {
            keys_order(keys, columns, &self.t.keys, native_scan(self.lateral)?)?;
        }
        let kq = keyed_query(self.attrs, query, keys, &self.t, columns, self.fl_low)?;
        let mut sup = KeyedSup { sub: subq, map: self.map, keys, t: &self.t, cols: columns, fl_low: self.fl_low };
        // SAFETY: keyed_query builds a fresh Query in the current context.
        let kq = unsafe { planner::live(kq)? };
        let Some(kp) = lateral_memo_plan_keyed_impl(self.root, kq, self.attrs, self.lrte, &mut sup)? else {
            return Ok(None);
        };
        let mut kld = self.dims[1];
        kld.rel = build_dim_rel(self, kp.planned, &mut kld)?;
        self.dims[1] = kld;
        if kld.rel.is_null() {
            return Ok(None);
        }
        attach_dim_path(unsafe { planner::live(kld.rel)? }, kp.final_path)?;
        let krows = key_rows(root, &among, columns)?;
        self.krels = among;
        let orows = f64::from_bits(native::path_facts_raw(kp.outerjoinpath.as_ptr())?[5]);
        // SAFETY: the shape holds the fact relation.
        let fact = unsafe { PgRef::from_raw(self.sh.fact.cast()) };
        let dcost = enabled_dim_price(Some(self.root), Some(kp.outerjoinpath), false, 0, fact)?;
        let g = pg_globals()?;
        Ok(Some((krows, orows, dcost, kp.run_cost, g.cpu_tuple_cost)))
    }
    fn finish_keyed_cost(&mut self, rows: f64, total_cost: f64) -> Result<(), SiftError> {
        let rel = self.used_dim(true).rel;
        let p = u64_ptr::<c_void>(native::rel_facts_raw(rel)?[4]);
        let pw = native::path_facts_raw(p)?;
        planner::set_rows(unsafe { planner::live(rel)? }, rows);
        native::cost(p as *mut _, rows.to_bits(), pw[1], total_cost.to_bits())?;
        Ok(())
    }
    fn keyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(true).rel;
        let subroot = u64_ptr::<PgNode>(fields::relation(rel.cast())[2]);
        // SAFETY: the planner keeps its states and the test.
        let (root, subroot, test) = unsafe { (self.root, planner::live(subroot)?, self.sp) };
        let outer_filters = self.outer_resid_len.max(0) as usize;
        keyed_dim_may_raise(root, self.sh, self.at, &self.krels, subroot, test, outer_filters)
    }
    fn unkeyed_raises(&mut self) -> Result<bool, SiftError> {
        let rel = self.used_dim(false).rel;
        let subroot = u64_ptr::<PgNode>(fields::relation((rel).cast())[2]);
        Ok(!subroot.is_null() && planned_query_may_raise_impl(crate::pg::required_node(&subroot.cast())?)?)
    }
    fn gate_roles(&mut self, probed: bool) -> Result<(bool, bool, Vec<bool>, Vec<i32>), SiftError> {
        let has_gates = !self.dims[0].gates.is_null();
        if !has_gates {
            return Ok((false, self.map.is_some(), Vec::new(), Vec::new()));
        }
        let u = *self.used_dim(probed);
        let n = u.nkeys.clamp(0, 8) as usize;
        let mut roles = vec![-2i32; n];
        if self.map.is_some() {
            for (k, r) in roles.iter_mut().enumerate() {
                *r = expr_role_impl(self.sh, crate::pg::planner_node(&u.probe[k].cast_mut().cast()), false)?;
            }
        }
        Ok((true, self.map.is_some(), u.null_safe[..n].to_vec(), roles))
    }
    fn apply_gate(&mut self, probed: bool, gk: i32) -> Result<(), SiftError> {
        let gates = self.t.gates;
        let u = &mut self.dims[usize::from(probed)];
        u.probe[gk as usize] = gated_probe_impl(unsafe { planner::live(u.probe[gk as usize])? }, gates)?.cast();
        Ok(())
    }
    fn dim_key_checks(&mut self, probed: bool) -> Result<(Vec<i32>, Vec<bool>, Vec<bool>), SiftError> {
        let u = *self.used_dim(probed);
        let n = u.nkeys.clamp(0, 8) as usize;
        let (mut roles, mut iv, mut po) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for k in 0..n {
            roles.push(expr_role_impl(self.sh, crate::pg::planner_node(&u.probe[k].cast_mut().cast()), false)?);
            let is_v = node_tag(crate::pg::planner_node(&u.probe[k].cast_mut().cast())) == TAG_VAR;
            iv.push(is_v);
            po.push(is_v || pgexpr_plan_ok(ptr::null_mut(), u.probe[k].cast())?);
        }
        Ok((roles, iv, po))
    }
    fn attach_dim_keys(&mut self, probed: bool) -> Result<bool, SiftError> {
        let u = *self.used_dim(probed);
        let d = &mut self.sh.dim[self.at];
        d.probed = probed;
        d.ranked = u.ranked;
        d.rel = u.rel;
        d.lateral = true;
        for k in 0..(u.nkeys.clamp(0, 8) as usize) {
            if !add_key_expr_mode(
                d,
                crate::pg::planner_node(&u.probe[k].cast_mut().cast()),
                crate::pg::planner_node(&u.key[k].cast_mut().cast()),
                None,
                u.op[k],
                u.coll[k],
                u.null_safe[k],
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn lateral_join_dim_impl(
    root: Root<'_>,
    home: Root<'_>,
    map: Option<&[u32]>,
    lateral: Rel<'_>,
    relid: u32,
    sh: &mut CSiftAggJoinShape,
    at: c_int,
    check_raise: bool,
    sp: Expr<'_>,
    outer_resid_len: c_int,
    ndims: c_int,
) -> Result<bool, SiftError> {
    let l_id = native::rel_info_raw(lateral.as_ptr().cast())?[0];
    let lrte = home.rte(l_id as u32).ok_or_else(|| SiftError::invariant("missing lateral range table entry"))?;
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let mut host = IleLatHost {
        root,
        home,
        map,
        lateral,
        relid,
        sh,
        at: at.clamp(0, 15) as usize,
        outer_resid_len,
        ndims,
        sp,
        lrte,
        index: None,
        source_oid: 0,
        t: Ties::default(),
        krels: Vec::new(),
        attrs: PgSet::EMPTY,
        dims: FromZeros::new_zeroed(),
        fl_low,
    };
    let ok = lat_run_join_dim(&mut host, at, check_raise)?;
    if !host.attrs.as_ptr().is_null() {
        bms_free(host.attrs.as_ptr().cast())?;
    }
    Ok(ok)
}
/// A constant `true`, which an implicit AND leaves out.
fn is_true(node: PgRef<'_, sift_pg_sys::Node>) -> bool {
    node.cast::<sys::Const>().is_some_and(|value| value.value().is_some_and(|value| value != Default::default()))
}
