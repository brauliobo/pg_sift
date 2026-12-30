use crate::abi::consts::{BMS_MULTIPLE, JOIN_FULL};
use crate::hooks::{pg_fields, sift_store_ops_for_oid};
use crate::ile::unique_key::rel_unique_on_impl;
use crate::ile::{dim_keys::sift_agg_dim_path, host_spec, jsonb::strip_safe_json_casts, safety_pred};
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::rewrite::{CAggPlan, zero_col};
use crate::plan::bridge::ast_helpers::plain_var_impl;
use crate::plan::consts::{JOIN_LEFT, JOIN_SEMI, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI};
use crate::plan::cte::cols_api::plan_read_column_rs;
use crate::plan::host::client::{bitmap, fd_get, fd_ptr, field_pointer, list_ptrs, read};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::join::lookup_found::sift_agg_found_planned;
use crate::plan::join::pg::{CSiftAggGuardDim, u64_p};
use crate::plan::join::search::exports::{
    join_dim_dense_bytes, join_dim_guards, join_ec_equates, join_first_quals_node, join_for_clauses, join_in_target,
    join_key_type_ok, join_key_types_agree, join_std_ec_ops,
};
use crate::plan::pb::cost_share::export_lookups_guess;
use crate::plan::pb::join_star::join_dim_quals_raise_rs;
use crate::plan::pb::read_plan::export_dim_cost;
use crate::plan::pb::rules::sift_agg_path_is_agg;
use crate::plan::pb::{core as pb_core, refuse};
use crate::plan::rewrites::partition::{FactPaths, fact_paths, join_fact_ok};
use crate::plan::rewrites::plan::compile_on_impl;
use crate::plan::scope::route_plan::plan::{route_attach_impl, route_price_impl};
use crate::plan::star::run::star_budget_for;
use crate::plan::tail::topn_rows::rows_compile_impl;
use crate::plan::unnest::exists::plan::{
    unnest_exists_compile_inner, unnest_exists_cost_inner, unnest_exists_seed_inner,
};
use crate::plan::unnest::plan::unnest_ready_inner;
use core::ptr;
use sift_abi::PgNode;
use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_cost::star::plan::{
    star_add_costs, star_allow_row_tests, star_classify_clause_key, star_dim_fits, star_dim_of,
    star_empty_none_mask_bits, star_join_step, star_path_dominates, star_sort_facts,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_STAR_MAX_DIMS;
use sift_pg_base::abi::sift_types::CSiftAggKey;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::zero::FromZeros;
use std::cell::RefCell;

type Node = *mut PgNode;
const EMPTY_READS_FIRST: u32 = 1;
const EMPTY_READS_UNKNOWN: u32 = 4;
const PLANNER_FORCE: u64 = 1 << 1;
const REFUSED_SHAPE: u32 = 12;

#[derive(Clone, Copy)]
struct Key {
    fact: Node,
    dim: Node,
    fatt: i16,
    datt: i16,
    op: u32,
    collid: u32,
}

struct Dim {
    rel: Node,
    path: Node,
    left: bool,
    limited: bool,
    span: f64,
    sparse: bool,
    guard_dims: u32,
    guard_any_row: u32,
    keys: Vec<Key>,
}

impl Dim {
    fn new(rel: Node, limited: bool) -> Self {
        let keys = Vec::with_capacity(STAR_MAX_KEYS);
        Self {
            rel,
            path: ptr::null_mut(),
            left: false,
            limited,
            span: 0.0,
            sparse: false,
            guard_dims: 0,
            guard_any_row: 0,
            keys,
        }
    }

    fn mode(&self) -> u32 {
        if self.left { SAGG_J_LEFT_EQUI } else { SAGG_J_INNER_EQUI }
    }

    fn single_inner_key(&self) -> Option<Key> {
        if self.left || self.keys.len() != 1 { None } else { self.keys.first().copied() }
    }

    fn add_key(&mut self, fact: Node, dim: Node, op: u32, collid: u32) -> Result<bool, SiftError> {
        let (fatt, datt) = (read::var_attno(fact) as i16, read::var_attno(dim) as i16);
        let agree = join_key_types_agree(read::var_type(fact) as u32, read::var_type(dim) as u32, collid)?;
        if self.keys.iter().any(|k| k.fatt == fatt && k.datt == datt) {
            return Ok(true);
        }
        let fits = agree && self.keys.len() < STAR_MAX_KEYS;
        if fits {
            self.keys.push(Key { fact, dim, fatt, datt, op, collid });
        }
        Ok(fits)
    }

    fn join_dim(&self) -> CSiftAggJoinDim {
        let mut d = CSiftAggJoinDim::new_zeroed();
        d.rel = self.rel.cast();
        d.rels = read::relopt_relids(self.rel).cast();
        d.mode = self.mode();
        d.nkeys = self.keys.len() as i32;
        for (i, k) in self.keys.iter().enumerate() {
            d.key[i] = k.dim.cast();
            d.probe[i] = k.fact.cast();
            d.kopno[i] = k.op;
            d.kcoll[i] = k.collid;
        }
        d
    }

    fn guard_dim(&self) -> CSiftAggGuardDim {
        let mut keys = [ptr::null(); _];
        for (slot, k) in keys.iter_mut().zip(&self.keys) {
            *slot = k.dim.cast_const().cast();
        }
        let (rels, nkeys) = (read::relopt_relids(self.rel).cast(), self.keys.len() as i32);
        CSiftAggGuardDim { rels, mode: self.mode(), has_on: false, nkeys, keys, null_safe: 0 }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum StarOutput {
    Groups { extra: Node, exprs: Node, charge: *mut f64 },
    Rows(u32),
}

impl StarOutput {
    fn topk(self) -> u32 {
        if let Self::Rows(k) = self { k } else { 0 }
    }

    fn charge(self) -> *mut f64 {
        if let Self::Groups { charge, .. } = self { charge } else { ptr::null_mut() }
    }

    fn groups(self) -> (Node, Node) {
        if let Self::Groups { extra, exprs, .. } = self { (extra, exprs) } else { (ptr::null_mut(), ptr::null_mut()) }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct StarQuery {
    pub root: Node,
    pub input_rel: Node,
    pub output_rel: Node,
    pub output: StarOutput,
    pub cut: Node,
}

struct StarStmt<'a> {
    query: &'a StarQuery,
    dims: &'a [Dim],
    input_rows: f64,
    lift_rows: f64,
    empty_reads: u32,
    dim_empty_none: u32,
    cut_equi_only: bool,
}

fn rows_of(rel: Node) -> f64 {
    f64::from_bits(read::relopt_rows(rel))
}

fn relids_of(rel: Node) -> Node {
    read::relopt_relids(rel).cast()
}

fn members(set: Node) -> impl Iterator<Item = i32> {
    let set = bitmap(set.cast());
    core::iter::successors(Some(set.next(-1)), move |&r| Some(set.next(r))).take_while(|&r| r >= 0)
}

fn refuse_single(why: &str) -> Result<(), SiftError> {
    refuse::arm_refused_rs("single", REFUSED_SHAPE, Some(why), false, 0.0)
}

fn seed_dims(p: &mut CAggPlan, dims: &[Dim]) -> Result<bool, SiftError> {
    if p.xseed.is_null() {
        p.xseed = host_spec::ext_new_impl()?;
    }
    p.ext_no_fanout = true;
    let xseed = p.xseed;
    for (d, dim) in dims.iter().enumerate() {
        let nkeys = dim.keys.len();
        let mut keys = [CSiftAggKey::default(); STAR_MAX_KEYS];
        let mut cols = [zero_col(); STAR_MAX_KEYS];
        for (i, k) in dim.keys.iter().enumerate() {
            let col = (&raw mut cols[i]).cast();
            if !plan_read_column_rs(ptr::from_mut(p).cast(), k.fact, false, col)?
                || !join_key_type_ok(cols[i].typid)?
                || !join_in_target(dim.rel, k.dim)?
            {
                return Ok(false);
            }
            keys[i] = CSiftAggKey { expr: k.dim.cast(), opno: k.op, collid: k.collid, null_safe: false };
        }
        p.ext_no_fanout = p.ext_no_fanout
            && read::relopt_relid(dim.rel) != 0
            && bitmap(relids_of(dim.rel).cast()).membership() == 1
            && rel_unique_on_impl(dim.rel, &keys[..nkeys])?;
        p.dim_rels = pg::append(p.dim_rels.cast(), dim.rel)?.cast();
        // SAFETY: `xseed` is the zeroed extension record this plan owns.
        let x = unsafe { &mut *xseed };
        x.ndims = dims.len() as i32;
        let xd = &mut x.dim[d];
        xd.mode = dim.mode();
        xd.nkeys = nkeys as i32;
        for (i, (k, col)) in dim.keys.iter().zip(&cols).enumerate() {
            xd.fatt[i] = col.attno;
            xd.ftype[i] = col.typid;
            xd.ktype[i] = read::var_type(k.dim) as u32;
            xd.kcol[i] = k.datt;
        }
        xd.span = dim.span;
        xd.plan_rows = rows_of(dim.rel);
        xd.sparse = dim.sparse;
        xd.guard_dims = dim.guard_dims;
        xd.guard_any_row = dim.guard_any_row;
    }
    Ok(true)
}

impl StarStmt<'_> {
    fn compile_output(&self, p: &mut CAggPlan, tests: bool) -> Result<bool, SiftError> {
        let plan = ptr::from_mut(p);
        let compiled = match self.query.output {
            // SAFETY: `plan` is the live plan and the other nodes belong to this planner run.
            StarOutput::Groups { extra, exprs, .. } if tests => {
                return unsafe { unnest_exists_compile_inner(plan.cast(), extra, exprs) };
            }
            StarOutput::Groups { extra, exprs, .. } => compile_on_impl(plan, extra, exprs)?,
            StarOutput::Rows(k) => rows_compile_impl(plan, k)?,
        };
        Ok(compiled && (!tests || unsafe { unnest_ready_inner(plan.cast()) }?))
    }

    fn cut_keeps_errors(&self, p: &mut CAggPlan) -> Result<bool, SiftError> {
        let quals = p.spec.indexqual.cast();
        if !self.cut_equi_only || p.spec.indexqual.is_null() {
            return Ok(true);
        }
        let quals = strip_safe_json_casts(ptr::from_mut(p).cast(), quals)?;
        Ok(!safety_pred::planned_expr_may_raise_after_impl(p.root, quals, ptr::null_mut())?)
    }

    fn costs(&self, p: &mut CAggPlan, children: &mut Node) -> Result<(f64, f64), SiftError> {
        let n = self.dims.len();
        let (mut found, mut dense) = ([false; SIFT_STAR_MAX_DIMS], [false; SIFT_STAR_MAX_DIMS]);
        let (mut cost, mut rows) = ([0.0; SIFT_STAR_MAX_DIMS], [0.0; SIFT_STAR_MAX_DIMS]);
        p.spec.key_share = 1.0;
        p.spec.key_runs = 0.0;
        for (d, dim) in self.dims.iter().enumerate() {
            let child = project_payload(p, d, dim.rel, dim.path)?;
            *children = pg::append(*children, child)?;
            found[d] =
                !p.is_table && sift_agg_found_planned(p.root, p.ops, p.relid, p.spec.ext, d as i32, child.cast())?;
            if let Some(k) = dim.single_inner_key() {
                crate::plan::join::search::exports::join_key_prune_one(
                    u64_p(ptr::from_mut(p)),
                    u64_p(k.fact),
                    u64_p(dim.rel),
                    u64_p(k.dim),
                )?;
            }
            cost[d] = if found[d] { 0.0 } else { export_dim_cost(p.root.cast(), child, p.rel)? };
            rows[d] = f64::from_bits(read::path_rows(child));
            dense[d] = dim.span > 0.0;
        }
        p.lift_rows = self.lift_rows;
        let plan = ptr::from_mut(p);
        if self.query.output.topk() == 0 {
            route_price_impl(plan.cast(), self.input_rows)?;
        } else {
            route_attach_impl(plan.cast())?;
        }
        // SAFETY: `xseed` was allocated by `seed_dims`.
        let row_tests = unsafe { (*p.xseed).row_tests };
        let tests_cost = if row_tests { unsafe { unnest_exists_cost_inner(plan.cast()) }? } else { 0.0 };
        let operator_cost = snapshot::planner_settings().operator_cost;
        Ok(star_add_costs(
            &found[..n],
            &cost[..n],
            &rows[..n],
            &dense[..n],
            self.input_rows,
            operator_cost,
            row_tests,
            tests_cost,
            p.spec.key_share,
        ))
    }
}

impl FactPaths for StarStmt<'_> {
    fn compile(&self, p: &mut CAggPlan) -> Result<bool, SiftError> {
        let features = inspect::features(p.ops.cast());
        let (morsels, unnest_raise) = ((features.order & 1) != 0, (features.json & 8) != 0);
        if self.cut_equi_only && !unnest_raise {
            return Ok(false);
        }
        let (extra, _) = self.query.output.groups();
        let tests = star_allow_row_tests(self.query.output.topk(), p.is_table, morsels, unnest_raise)
            && !p.is_table
            // SAFETY: `p` is live and `extra` belongs to this planner run.
            && unsafe { unnest_exists_seed_inner(ptr::from_mut(p).cast(), extra) }?;
        p.pg_input = self.query.input_rel.cast();
        p.check_path_avg = fd_get(p.ops.cast(), FD_SIFTSTOREOPS_ZONE) != 0 && (features.json & (1 << 13)) != 0;
        if !seed_dims(p, self.dims)? || !self.compile_output(p, tests)? || !self.cut_keeps_errors(p)? {
            return Ok(false);
        }
        let first_quals = if self.empty_reads == EMPTY_READS_FIRST {
            join_first_quals_node(p.root.cast(), p.rel.cast())?
        } else {
            ptr::null_mut()
        };
        // SAFETY: `xseed` was allocated by `seed_dims`.
        let x = unsafe { &mut *p.xseed };
        x.cut_equi_only = self.cut_equi_only;
        x.quals_first &= !self.cut_equi_only;
        x.empty_reads = self.empty_reads;
        x.dim_empty_none = self.dim_empty_none;
        x.first_quals = first_quals.cast();
        Ok(true)
    }

    fn add(&self, p: &mut CAggPlan) -> Result<(), SiftError> {
        let mut children = ptr::null_mut();
        let (startup, total) = self.costs(p, &mut children)?;
        let (extra, exprs) = self.query.output.groups();
        crate::plan::join::search::exports::join_add_result(crate::plan::join::search::exports::JoinAddResultArgs {
            p: u64_p(ptr::from_mut(p)),
            topk: self.query.output.topk(),
            extra: u64_p(extra),
            group_exprs: u64_p(exprs),
            children: u64_p(children),
            startup,
            total,
            input_rows: self.input_rows,
        })
    }
}

pub(crate) fn project_payload(p: &mut CAggPlan, d: usize, rel: Node, child: Node) -> Result<Node, SiftError> {
    // SAFETY: a plan's `spec.ext` is null or the extension record it owns.
    let Some(x) = (unsafe { p.spec.ext.as_mut() }) else {
        return Ok(child);
    };
    if d >= x.ndims.max(0) as usize {
        return Ok(child);
    }
    let dim = &mut x.dim[d];
    let exprs = &p.dim_pexpr[d][..dim.npay.max(0) as usize];
    if exprs.iter().all(|e| e.is_null()) {
        return Ok(child);
    }
    let target = pg::copy_target(field_pointer(child, FD_PATH_PATHTARGET))?;
    for (c, &expr) in exprs.iter().enumerate().filter(|(_, e)| !e.is_null()) {
        pg::add_column(target, pg::ast_copy(expr.cast())?, 0)?;
        dim.pres[c] = pg_fields::length(fd_ptr(target, FD_PATHTARGET_EXPRS).cast()) as i32;
    }
    pg::cost_target(p.root.cast(), target)?;
    let path = pg::project_path(p.root.cast(), rel, child, target)?;
    let parallel_safe = fd_get(child, FD_PATH_PARALLEL_SAFE) != 0
        && pg::parallel_safe(p.root.cast(), field_pointer(target, FD_PATHTARGET_EXPRS))? != 0;
    crate::plan::host::client::fd_set(path, FD_PATH_PARALLEL_SAFE, u64::from(parallel_safe));
    Ok(path)
}

struct Fact<'a> {
    query: &'a StarQuery,
    base: Node,
    rel: Node,
    rti: u32,
    dim_rtis: Vec<u32>,
    left_mask: u32,
}

impl Fact<'_> {
    fn readable_dims(&mut self) -> Result<Option<Vec<Dim>>, SiftError> {
        let mut dims = Vec::with_capacity(SIFT_STAR_MAX_DIMS);
        for r in members(self.base) {
            let rel = inspect::simple_rel(self.query.root, i64::from(r));
            if rel == self.rel {
                continue;
            }
            let (readable, limited) =
                crate::plan::join::search::exports::join_dim_rel_readable_lim(self.query.root, rel)?;
            if !readable {
                return Ok(None);
            }
            self.dim_rtis.push(read::relopt_relid(rel) as u32);
            dims.push(Dim::new(rel, limited));
        }
        for sj in list_ptrs(fd_ptr(self.query.root, FD_PLANNERINFO_JOIN_INFO_LIST)) {
            let right = bitmap(fd_ptr(sj, FD_SPECIALJOININFO_SYN_RIGHTHAND).cast());
            let one = right.membership() == 1;
            let rti = if one { right.next(-1) as u32 } else { 0 };
            if !star_join_step(&self.dim_rtis, read::special_join_type(sj) == JOIN_LEFT, one, rti, &mut self.left_mask)
            {
                return Ok(None);
            }
        }
        for (d, dim) in dims.iter_mut().enumerate() {
            dim.left = (self.left_mask >> d) & 1 != 0;
        }
        Ok(Some(dims))
    }

    fn equivalence_keys(&self, dims: &mut [Dim]) -> Result<bool, SiftError> {
        for ec in list_ptrs(fd_ptr(self.query.root, FD_PLANNERINFO_EQ_CLASSES)) {
            if fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_CONST) != 0
                || fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE) != 0
                || fd_get(ec, FD_EQUIVALENCECLASS_EC_BROKEN) != 0
                || !join_ec_equates(u64_p(ec))?
            {
                continue;
            }
            let standard = join_std_ec_ops(u64_p(ec))?;
            let collid = fd_get(ec, FD_EQUIVALENCECLASS_EC_COLLATION) as u32;
            let (mut rels, mut fact, mut computed): (Node, Node, bool) = (ptr::null_mut(), ptr::null_mut(), false);
            let own = || {
                list_ptrs(fd_ptr(ec, FD_EQUIVALENCECLASS_EC_MEMBERS))
                    .filter(|&em| fd_get(em, FD_EQUIVALENCEMEMBER_EM_IS_CHILD) == 0)
                    .map(|em| fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR))
            };
            for expr in own() {
                let var = plain_var_impl(expr);
                let used = pg::bms_intersect(pg::ast_varnos(expr, self.query.root)?, self.base)?;
                rels = pg::bms_add_members(rels, used)?;
                computed |= var.is_null() && !used.is_null();
                if fact.is_null() && !var.is_null() && read::var_no(var) as u32 == self.rti {
                    fact = var;
                }
            }
            if bitmap(rels.cast()).membership() != BMS_MULTIPLE {
                continue;
            }
            if computed || fact.is_null() || !standard {
                return Ok(false);
            }
            for var in own().map(plain_var_impl).filter(|v| !v.is_null()) {
                let d = star_dim_of(&self.dim_rtis, read::var_no(var) as u32);
                if d < 0 || dims[d as usize].left {
                    continue;
                }
                let eq = pg::type_cache(read::var_type(var), 1)?.eq as u32;
                if !dims[d as usize].add_key(fact, var, eq, collid)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn clause_key(&self, dims: &mut [Dim], ri: Node) -> Result<bool, SiftError> {
        let clone = fd_get(ri, FD_RESTRICTINFO_IS_CLONE) != 0;
        let op = if clone { ptr::null_mut() } else { crate::plan::join::search::exports::join_clause_op(ri)? };
        let args = if op.is_null() { ptr::null_mut() } else { fd_ptr(op, FD_OPEXPR_ARGS) };
        let side = |i| plain_var_impl(pg_fields::nth(args.cast(), i));
        let (a, b) = if op.is_null() { (ptr::null_mut(), ptr::null_mut()) } else { (side(0), side(1)) };
        let outer = bitmap(fd_ptr(ri, FD_RESTRICTINFO_OUTER_RELIDS).cast());
        let in_outer = |v: Node| !v.is_null() && outer.member(read::var_no(v) as i32);
        let (action, d, swapped) = star_classify_clause_key(
            self.rti,
            &self.dim_rtis,
            self.left_mask,
            clone,
            !op.is_null(),
            fd_get(ri, FD_RESTRICTINFO_IS_PUSHED_DOWN) != 0,
            !a.is_null(),
            read::var_no(a) as u32,
            !b.is_null(),
            read::var_no(b) as u32,
            in_outer(a),
            in_outer(b),
        );
        let (fact, dim) = if swapped { (b, a) } else { (a, b) };
        match action {
            0 => Ok(false),
            1 => Ok(true),
            _ => dims[d as usize].add_key(
                fact,
                dim,
                fd_get(op, FD_OPEXPR_OPNO) as u32,
                fd_get(op, FD_OPEXPR_INPUTCOLLID) as u32,
            ),
        }
    }

    fn keyed_dims(&mut self) -> Result<Option<Vec<Dim>>, SiftError> {
        let Some(mut dims) = self.readable_dims()? else {
            return Ok(None);
        };
        if !self.equivalence_keys(&mut dims)? {
            return Ok(None);
        }
        let dims = RefCell::new(dims);
        let ok = join_for_clauses(u64_p(self.query.root), u64_p(self.base), &|ri| {
            self.clause_key(&mut dims.borrow_mut(), crate::pg::node_ptr(ri))
        })?;
        Ok(ok.then(|| dims.into_inner()))
    }

    fn empty_reads(&self, dims: &[Dim]) -> Result<Option<(u32, u32, bool)>, SiftError> {
        let mut shape = CSiftAggJoinShape::new_zeroed();
        shape.fact = self.rel.cast();
        shape.nd = dims.len() as i32;
        for (slot, dim) in shape.dim.iter_mut().zip(dims) {
            *slot = dim.join_dim();
        }
        let q = self.query;
        let (reads, none, cut_equi_only) = crate::plan::join::search::exports::join_fact_empty_reads(
            u64_p(q.root),
            u64_p(q.output_rel),
            u64_p(q.cut),
            u64_p(self.rel),
            u64_p(&raw const shape),
        )?;
        let none = crate::pg::node_ptr(none);
        let mut bits = Some([0u64; 4]);
        for r in members(none) {
            match bits.as_mut().and_then(|b| b.get_mut(r as usize / 64)) {
                Some(word) => *word |= 1 << (r % 64),
                None => bits = None,
            }
        }
        pg::bms_free(none)?;
        if reads == EMPTY_READS_UNKNOWN {
            return Ok(None);
        }
        let mask = bits.and_then(|b| star_empty_none_mask_bits(&self.dim_rtis, self.left_mask, &b));
        Ok(mask.map(|mask| (reads, mask, cut_equi_only)))
    }

    fn guard(&self, dim: &mut Dim, guards: &[CSiftAggGuardDim]) -> Result<bool, SiftError> {
        let relids = relids_of(dim.rel);
        if !join_dim_quals_raise_rs(self.query.root.cast(), relids.cast())? {
            return Ok(true);
        }
        let (ok, need, any_row) =
            join_dim_guards(self.query.root, self.query.output_rel, relids, guards.as_ptr().cast(), guards.len())?;
        (dim.guard_dims, dim.guard_any_row) = if ok { (need, any_row) } else { (0, 0) };
        Ok(ok)
    }

    fn plan_dim(&self, dim: &mut Dim, guards: &[CSiftAggGuardDim], budget: u64) -> Result<bool, SiftError> {
        let Some(&first) = dim.keys.first() else {
            return Ok(false);
        };
        if !self.guard(dim, guards)? {
            return Ok(false);
        }
        let nkeys = dim.keys.len() as i32;
        let ftype = read::var_type(first.fact) as u32;
        let (bytes, span, sparse) =
            join_dim_dense_bytes(self.query.root, dim.rel, dim.mode(), nkeys, first.dim, ftype, budget)?;
        (dim.span, dim.sparse) = (span, sparse);
        if !star_dim_fits(bytes, dim.limited, budget) {
            if dim.limited {
                let rows = rows_of(dim.rel);
                refuse_single(&format!("a limited lookup table ({rows:.0} rows) passes its share of work_mem"))?;
            }
            return Ok(false);
        }
        let mut atts = [0i16; STAR_MAX_KEYS];
        let mut vars = [ptr::null(); STAR_MAX_KEYS];
        for (i, k) in dim.keys.iter().enumerate() {
            (atts[i], vars[i]) = (k.fatt, k.dim.cast_const().cast());
        }
        // SAFETY: the relations belong to this planner run and both arrays hold `nkeys` entries.
        dim.path = unsafe {
            sift_agg_dim_path(
                self.query.root.cast(),
                self.rel.cast(),
                dim.rel.cast(),
                dim.mode(),
                nkeys,
                atts.as_ptr(),
                vars.as_ptr(),
            )
        }?
        .cast();
        Ok(true)
    }

    fn lift_rows(&self, dims: &[Dim], input_rows: f64) -> Result<f64, SiftError> {
        let q = self.query;
        let atts: Vec<i16> = dims.iter().map(|d| d.single_inner_key().map_or(0, |k| k.fatt)).collect();
        let rels: Vec<Node> = dims.iter().map(|d| d.rel).collect();
        let guess = export_lookups_guess(
            q.root,
            self.rel.cast(),
            atts.as_ptr().cast_mut().cast(),
            rels.as_ptr().cast_mut().cast(),
            dims.len() as i32,
            input_rows,
        )?;
        crate::plan::join::search::exports::join_charge_and_lift(
            u64_p(self.rel),
            u64_p(q.output_rel),
            guess,
            0.0,
            input_rows,
            q.output.charge(),
        )
    }

    fn dominated(&self, dims: &[Dim]) -> Result<bool, SiftError> {
        let q = self.query;
        if snapshot::planner_settings().flags & PLANNER_FORCE != 0 || !read::relopt_scheme(self.rel).is_null() {
            return Ok(false);
        }
        for ix in list_ptrs(read::relopt_indexlist(self.rel).cast()) {
            let oid = fd_get(ix, FD_INDEXOPTINFO_INDEXOID) as u32;
            // SAFETY: a plain lookup by oid; the closure owns nothing.
            let ops = unsafe { pg_try_call(|| sift_store_ops_for_oid(oid, false)) }?;
            if !ops.is_null() && fd_get(ops.cast(), FD_SIFTSTOREOPS_CONN) != 0 {
                return Ok(false);
            }
        }
        let mut reads = 0.0;
        for dim in dims {
            reads += export_dim_cost(q.root, dim.path, self.rel.cast())?;
        }
        for path in list_ptrs(read::relopt_pathlist(q.output_rel).cast()) {
            let ours = refuse::arms_noted() && sift_agg_path_is_agg(path.cast_const().cast());
            let ordered = pg::pathkeys_contained(
                field_pointer(q.root, FD_PLANNERINFO_QUERY_PATHKEYS),
                field_pointer(path, FD_PATH_PATHKEYS),
            )?;
            let total = f64::from_bits(read::path_total(path));
            if star_path_dominates(reads, inspect::disabled(path) != 0, ours, total, ordered != 0) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn add_paths(&mut self) -> Result<(), SiftError> {
        let q = self.query;
        if !join_fact_ok(q.root.cast(), self.rel)? {
            return Ok(());
        }
        let ndims = bitmap(self.base.cast()).count() as usize - 1;
        let budget = star_budget_for(ndims as i32)?;
        let Some(mut dims) = self.keyed_dims()? else {
            return Ok(());
        };
        let Some((empty_reads, dim_empty_none, cut_equi_only)) = self.empty_reads(&dims)? else {
            return Ok(());
        };
        let guards: Vec<_> = dims.iter().map(Dim::guard_dim).collect();
        for dim in &mut dims {
            if !self.plan_dim(dim, &guards, budget)? {
                return Ok(());
            }
        }
        let input_rows = rows_of(q.input_rel);
        let lift_rows = self.lift_rows(&dims, input_rows)?;
        if self.dominated(&dims)? {
            return Ok(());
        }
        let stmt =
            StarStmt { query: q, dims: &dims, input_rows, lift_rows, empty_reads, dim_empty_none, cut_equi_only };
        fact_paths(q.root.cast(), self.rel, q.output_rel, &stmt)
    }
}

fn placeholders_block(root: Node) -> bool {
    let joins = || list_ptrs(fd_ptr(root, FD_PLANNERINFO_JOIN_INFO_LIST));
    list_ptrs(fd_ptr(root, FD_PLANNERINFO_PLACEHOLDER_LIST))
        .filter(|&phi| plain_var_impl(fd_ptr(phi, FD_PLACEHOLDERINFO_PH_VAR)).is_null())
        .any(|phi| {
            let eval_at = bitmap(fd_ptr(phi, FD_PLACEHOLDERINFO_PH_EVAL_AT).cast());
            let meets = |sj, side| eval_at.overlaps(bitmap(fd_ptr(sj, side).cast()));
            joins().any(|sj| {
                let kind = read::special_join_type(sj);
                kind != JOIN_SEMI && meets(sj, FD_SPECIALJOININFO_SYN_RIGHTHAND)
                    || kind == JOIN_FULL && meets(sj, FD_SPECIALJOININFO_SYN_LEFTHAND)
            })
        })
}

impl StarQuery {
    fn base_relids(&self) -> Result<Node, SiftError> {
        pb_core::plan_base_relids_rs(self.root.cast(), self.input_rel.cast())
    }

    pub(crate) fn add_paths(&self) -> Result<(), SiftError> {
        let base = self.base_relids()?;
        let nrels = bitmap(base.cast()).count() as usize;
        if !(2..=1 + SIFT_STAR_MAX_DIMS).contains(&nrels)
            || fd_get(self.root, FD_PLANNERINFO_HASLATERALRTES) != 0
            || fd_get(self.root, FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS) != 0
            || placeholders_block(self.root)
        {
            return Ok(());
        }
        let rel = |rti: u32| inspect::simple_rel(self.root, i64::from(rti));
        let mut rtis: Vec<u32> = members(base).map(|r| r as u32).collect();
        let mut tuples: Vec<f64> = rtis.iter().map(|&r| f64::from_bits(read::relopt_tuples(rel(r)))).collect();
        star_sort_facts(&mut rtis, &mut tuples);
        for rti in rtis {
            Fact { query: self, base, rel: rel(rti), rti, dim_rtis: Vec::new(), left_mask: 0 }.add_paths()?;
        }
        Ok(())
    }

    pub(crate) fn add_group_paths(&self) -> Result<(), SiftError> {
        let nrels = bitmap(self.base_relids()?.cast()).count() as usize;
        let lateral = usize::from(fd_get(self.root, FD_PLANNERINFO_HASLATERALRTES) != 0);
        if !pb_core::plan_query_ok_rs(self.root.cast(), self.output_rel.cast())? {
            return Ok(());
        }
        if nrels > 1 + SIFT_STAR_MAX_DIMS + lateral {
            refuse_single(&format!("{nrels} tables, the fact table and up to 8 it looks up"))?;
        }
        self.add_paths()
    }
}

pub(crate) fn group_key_resno(root: Node, index: usize) -> Result<i32, SiftError> {
    let Some(clause) = list_ptrs(fd_ptr(root, FD_PLANNERINFO_PROCESSED_GROUPCLAUSE)).nth(index) else {
        return Ok(0);
    };
    let parse = fd_ptr(root, FD_PLANNERINFO_PARSE);
    let entry = pg::sort_tle(clause, read::query_target_list(parse).cast())?;
    Ok(if entry.is_null() { 0 } else { read::tle_resno(entry) as i32 })
}
