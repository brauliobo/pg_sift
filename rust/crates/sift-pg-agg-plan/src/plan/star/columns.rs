use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::hooks::pg_fields;
use crate::ile::safety::{self, initplan_ok_impl, subplan_ok_impl};
use crate::pg::borrow_node;
use crate::pg::{NodeOpt, planner_list, planner_node, required_node};
use crate::plan::abi::rewrite::{CAggPlan, CSiftAggCompileSnap, zero_col};
use crate::plan::consts::{
    SAGG_SRC_ATTR, SAGG_SRC_DIM, SIFT_AGG_JOINED_DIM, TAG_AGGREF, TAG_PARAM, TAG_PHV, TAG_SUBLINK, TAG_VAR,
    TAG_WINDOWFUNC,
};
use crate::plan::cte::{cols_api, tree};
use crate::plan::expr::compile::pgexpr_plan_ok;
use crate::plan::host::client::{list_ptrs, list_replace, read};

use crate::plan::host::{inlines, pg};
use crate::plan::ir::shape_refuse::{sift_rs_freg_count, sift_rs_freg_truncate};
use crate::plan::join::search::exports::{join_in_target, join_pair_expr};
use crate::plan::node::datum::{type_generic, type_native};
use crate::plan::pb::backend::jstar_fuse::series_column;
use crate::plan::s1::ast;
use crate::plan::spill::ht::genkey_supported;
use crate::plan::tail::rows_out::placeholder_above_join;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_cost::star::plan::{
    star_hoist_dim_ok, star_hoist_param_ok, star_hoist_pick_dim, star_joined_col_plan, star_resolve_column,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;

type Node = *mut PgNode;
const TAG_QUERY: u64 = 17;
const TAG_SUBPLAN: u64 = 21;
const TAG_ALT_SUBPLAN: u64 = 22;
const TAG_GROUPINGFUNC: u64 = 23;
const TAG_CURRENTOF: u64 = 33;
const TAG_NEXTVALUE: u64 = 34;
const MAX_HOIST_VARS: usize = 64;

fn ext_mut(p: &mut CAggPlan) -> Option<&mut CSiftAggExt> {
    // SAFETY: a plan's `spec.ext` is null or the extension record it owns.
    unsafe { p.spec.ext.as_mut() }
}

fn seeded_ext(p: &mut CAggPlan) -> Option<&mut CSiftAggExt> {
    let ext = if p.spec.ext.is_null() { p.xseed } else { p.spec.ext };
    // SAFETY: both records are null or owned by this plan.
    unsafe { ext.as_mut() }
}

struct Hoist {
    root: Node,
    subparams: Vec<i32>,
    has_subplan: bool,
    ok: bool,
}

impl Hoist {
    fn refuse(&mut self) -> Option<Node> {
        self.ok = false;
        Some(ptr::null_mut())
    }

    fn subplan(&mut self, sp: Node) -> Result<Option<Node>, SiftError> {
        if !subplan_ok_impl(required_node(&self.root.cast())?, planner_node(&sp))? {
            return Ok(self.refuse());
        }
        let outer = self.subparams.len();
        self.has_subplan = true;
        let sp_r = unsafe { borrow_node(sp) };
        self.subparams.extend(ast::subplan_paramids(sp_r));
        let out = tree::mutate(sp_r, None, |x| {
            if x.as_ptr() == sp { Ok(None) } else { Ok(self.node(x.as_ptr())?.map(|v| unsafe { borrow_node(v) })) }
        })?;
        self.subparams.truncate(outer);
        Ok(Some(out.as_ptr()))
    }

    fn param_ok(&self, n: Node) -> Result<bool, SiftError> {
        let info = native_ast::param(n);
        let kind = info & 0xff;
        let id = i32::from(((info >> 8) & 0xffff) as i16);
        let initplan = kind == 1 && initplan_ok_impl(required_node(&self.root.cast())?, planner_node(&n))?;
        Ok(star_hoist_param_ok(kind == 0, kind == 1, self.subparams.contains(&id), initplan))
    }

    fn node(&mut self, n: Node) -> Result<Option<Node>, SiftError> {
        if !self.ok {
            return Ok(Some(ptr::null_mut()));
        }
        match pg_fields::tag(planner_node(&n.cast())) {
            TAG_ALT_SUBPLAN => {
                for sp in list_ptrs(child!(&n, AlternativeSubPlan, subplans).as_ptr()) {
                    if subplan_ok_impl(required_node(&self.root.cast())?, planner_node(&sp))? {
                        return self.subplan(pg::ast_copy(sp)?);
                    }
                }
                Ok(self.refuse())
            }
            TAG_SUBPLAN => self.subplan(n),
            TAG_PARAM if self.param_ok(n)? => Ok(Some(pg::ast_copy(n)?)),
            TAG_VAR if read::var_levelsup(n) == 0 && read::var_attno(n) as i16 > 0 => Ok(Some(pg::ast_copy(n)?)),
            TAG_PARAM | TAG_VAR | TAG_SUBLINK | TAG_AGGREF | TAG_WINDOWFUNC | TAG_GROUPINGFUNC | TAG_PHV
            | TAG_CURRENTOF | TAG_NEXTVALUE | TAG_QUERY => Ok(self.refuse()),
            _ => Ok(None),
        }
    }
}

fn hoist(root: Node, e: Node) -> Result<Option<Node>, SiftError> {
    if e.is_null() {
        return Ok(None);
    }
    let mut state = Hoist { root, subparams: Vec::new(), has_subplan: false, ok: true };
    let out = tree::mutate(unsafe { borrow_node(e) }, None, |x| {
        Ok(state.node(x.as_ptr())?.map(|v| unsafe { borrow_node(v) }))
    })?;
    Ok((state.ok && state.has_subplan && out.is_some()).then_some(out.as_ptr()))
}

fn keep_nulling_of(e: Node, rel: Node) -> Result<Node, SiftError> {
    tree::mutate(unsafe { borrow_node(e) }, None, |x| {
        if pg_fields::tag(crate::pg::tagged(x)) != TAG_VAR {
            return Ok(None);
        }
        let v = pg::ast_copy(x.as_ptr())?;
        let nulling = pg::bms_intersect(read::var_nulling(v).cast(), read::relopt_relids(planner_node(&rel)).cast())?;
        set_fields!(v, Var, varnullingrels = nulling.cast());
        Ok(Some(unsafe { borrow_node(v) }))
    })
    .map(|v| v.as_ptr())
}

fn strict_on_nulls(n: Node) -> Result<bool, SiftError> {
    let n = pg_fields::strip(planner_node(&n.cast())).as_ptr();
    let args = match pg_fields::tag(planner_node(&n.cast())) {
        _ if n.is_null() => return Ok(false),
        1 => return Ok(true),
        5 if pg::function_info(read::func_id(planner_node(&n)))?.strict != 0 => {
            pg_fields::func_args(planner_node(&n.cast())).as_ptr()
        }
        4 if native_ast::strict(read::op_no(n) as u32)? != 0 => {
            pg_fields::op_args(crate::pg::planner_operator(&n.cast())).as_ptr().cast()
        }
        _ => return Ok(false),
    };
    for arg in list_ptrs(args) {
        if strict_on_nulls(arg)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn dim_rels(p: &CAggPlan) -> impl Iterator<Item = (usize, PgRef<'_, sys::RelOptInfo>)> {
    let ndims = unsafe { p.spec.ext.as_ref() }.map_or(0, |x| x.ndims.max(0) as usize);
    p.dimensions().iter().flatten().take(ndims).enumerate()
}

fn hoisted_column(p: &mut CAggPlan, e: NodeOpt<'_>, key: bool) -> Result<Option<CSiftAggCol>, SiftError> {
    let root = p.root;
    let Some(x) = ext_mut(p) else { return Ok(None) };
    let (ndims, nmain) = (x.ndims, x.nmain);
    if root.is_null() || ndims == 0 {
        return Ok(None);
    }
    let typid = native_ast::base_type(native_ast::expr_type(e.as_ptr())? as u32)? as u32;
    if native_ast::typlen(typid)? as i64 == -2 || native_ast::subplans(e.as_ptr())? == 0 {
        return Ok(None);
    }
    let native = type_native(typid)?;
    if !(native || key && type_generic(typid)? && genkey_supported(typid)?) || ast::volatile(e)? != 0 {
        return Ok(None);
    }
    let Some(resolved) = hoist(root.cast(), placeholder_above_join(e)?.as_ptr())? else {
        return Ok(None);
    };
    if safety::planned_expression_raises(required_node(&root.cast())?, planner_node(&resolved))? {
        return Ok(None);
    }
    // SAFETY: hoist returns an expression in the planner context.
    let resolved_expr = unsafe { sift_pg_base::pg::planner::live(resolved)? };
    let vars = sift_pg_base::pg::planner::vars(resolved_expr)?;
    let mut var_dims = Vec::new();
    for v in vars.of::<sys::Var>() {
        let dim = dim_rels(p).find(|&(_, rel)| rel.relids().contains(v.varno() as u32));
        var_dims.push(match dim {
            Some((d, rel)) if join_in_target(rel, v) => d as i32,
            _ => -1,
        });
    }
    pg::free_list(vars.as_ptr().cast())?;
    if var_dims.len() > MAX_HOIST_VARS {
        return Ok(None);
    }
    let d = star_hoist_pick_dim(&var_dims, ndims, nmain);
    if d < 0 {
        return Ok(None);
    }
    let di = d as usize;
    let strict = strict_on_nulls(resolved)?;
    let rel = crate::pg::opt_abi(planner_list(&p.dim_rels.cast()).get((i64::from(d)) as usize)).as_ptr();
    let resolved = keep_nulling_of(resolved, rel)?;
    let npay = ext_mut(p).map_or(0, |x| x.dim[di].npay);
    let mut slot = -1;
    for c in 0..npay {
        let payload = p.dim_pexpr[di][c as usize].cast::<PgNode>();
        if !payload.is_null() && native_ast::equal(payload, resolved)? != 0 {
            slot = c;
            break;
        }
    }
    let Some(x) = ext_mut(p) else { return Ok(None) };
    let xd = &mut x.dim[di];
    if !star_hoist_dim_ok(xd.first_row, xd.probed, xd.mode as u8, strict, xd.npay, slot) {
        return Ok(None);
    }
    if slot < 0 {
        slot = add_payload(p, di, 0, typid, 0, unsafe { PgRef::from_raw(resolved) });
    }
    let mut col = zero_col();
    col.typid = typid;
    col.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
    col.src = SAGG_SRC_DIM;
    col.dim = d;
    col.slot = slot;
    col.collid = native_ast::collation(resolved)? as u32;
    Ok(Some(col))
}

fn add_payload(p: &mut CAggPlan, d: usize, attno: i16, typid: u32, varno: u32, expr: NodeOpt<'_>) -> i32 {
    let Some(x) = ext_mut(p) else { return -1 };
    let xd = &mut x.dim[d];
    let slot = xd.npay;
    let c = slot as usize;
    xd.pcol[c] = attno;
    xd.ptype[c] = typid;
    xd.pvarno[c] = varno;
    xd.pres[c] = 0;
    xd.npay += 1;
    p.dim_pexpr[d][c] = expr.as_ptr().cast();
    slot
}

fn joined_expr_may_raise(p: &CAggPlan, e: Node) -> Result<bool, SiftError> {
    if p.root.is_null() {
        safety::node_may_raise_impl(planner_node(&e))
    } else {
        safety::planned_virtual_opt_impl(planner_node(&p.root.cast()), planner_node(&e), false)
    }
}

pub(crate) fn joined_column(p: &mut CAggPlan, e: NodeOpt<'_>, key: bool) -> Result<Option<CSiftAggCol>, SiftError> {
    if let Some(col) = hoisted_column(p, e, key)? {
        return Ok(Some(col));
    }
    let restype = pg::type_base(pg::expression_info(e.as_ptr())?.ty as u32)? as u32;
    let raises = joined_expr_may_raise(p, e.as_ptr())?;
    let (joined, joined_row) = ext_mut(p).map_or((ptr::null_mut(), false), |x| (x.jexpr.cast::<PgNode>(), x.jexpr_row));
    let ph = placeholder_above_join(e)?;
    let (ext_r, gen_r, root_r) =
        unsafe { (PgRef::from_raw(p.spec.ext.cast()), borrow_node(p.spec.gen_written), PgRef::from_raw(p.root)) };
    let (ok, unordered, last_order, joined_row, scale) = star_joined_col_plan(
        inlines::sift_agg_ext_piped(ext_r),
        p.derive_raises,
        cols_api::gen_raises_rs(gen_r)?,
        raises,
        pgexpr_plan_ok(root_r, crate::pg::opt_abi(ph))?,
        pg::ast_has_vars(e.as_ptr())? != 0,
        type_native(restype)?,
        key && type_generic(restype)? && genkey_supported(restype)?,
        p.jexpr_order,
        p.jexpr_last_order,
        p.jexpr_unordered,
        joined_row,
        !joined.is_null(),
        raises && !joined.is_null() && joined_expr_may_raise(p, joined)?,
    );
    if !ok {
        return Ok(None);
    }
    let Some(expr) = crate::plan::pb::expr_ref(e) else { return Ok(None) };
    let Some(pair) = join_pair_expr(p, expr)? else { return Ok(None) };
    p.jexpr_unordered = unordered;
    p.jexpr_last_order = last_order;
    let Some(x) = ext_mut(p) else { return Ok(None) };
    x.jexpr_row = joined_row;
    x.jexpr = pg::append(x.jexpr.cast(), pair.as_ptr().cast())?.cast();
    let mut col = zero_col();
    col.typid = restype;
    col.scale = scale;
    col.src = SAGG_SRC_DIM;
    col.dim = SIFT_AGG_JOINED_DIM;
    col.slot = planner_list(&x.jexpr.cast()).len() as i32 - 1;
    col.collid = native_ast::collation(e.as_ptr())? as u32;
    Ok(Some(col))
}

pub(crate) fn column(p: &mut CAggPlan, e: Node) -> Result<Option<CSiftAggCol>, SiftError> {
    let v = ast::plain_var(unsafe { PgRef::from_raw(e) }).as_ptr();
    if v.is_null() {
        return Ok(None);
    }
    if let Some(col) = series_column(p, required_node(&v)?) {
        return Ok(Some(col));
    }
    let typid = read::var_type(v) as u32;
    if p.spec.ext.is_null() || native_ast::typlen(typid)? as i64 == -2 {
        return Ok(None);
    }
    let rti = read::var_no(v) as u32;
    let Some((d, rel)) = dim_rels(p).filter(|&(_, rel)| rel.relids().contains(rti)).last() else {
        return Ok(None);
    };
    // SAFETY: plain_var returned a live variable above.
    if !join_in_target(rel, unsafe { sift_pg_base::pg::planner::live(v)? }) {
        return Ok(None);
    }
    let attno = read::var_attno(v) as i16;
    let varno = if rel.relid() == 0 { rti } else { 0 };
    let native = type_native(typid)?;
    let class = native_ast::type_class(typid)? as u32;
    let Some(x) = ext_mut(p) else { return Ok(None) };
    let xd = &x.dim[d];
    let (nk, np) = (xd.nkeys.max(0) as usize, xd.npay.max(0) as usize);
    let (action, value, scale) = star_resolve_column(
        xd.mode as u8,
        nk,
        &xd.kcol[..nk],
        &xd.kvarno[..nk],
        &xd.fsrc[..nk],
        &xd.kx[..nk],
        &xd.kres[..nk],
        xd.null_safe,
        &xd.ftype[..nk],
        &xd.ktype[..nk],
        &xd.fatt[..nk],
        np,
        &xd.pcol[..np],
        &xd.pvarno[..np],
        attno,
        typid,
        varno,
        class,
        native,
    );
    let mut col = zero_col();
    col.typid = typid;
    match action {
        0 => return Ok(None),
        1 => {
            col.attno = value;
            col.src = SAGG_SRC_ATTR;
            return Ok(Some(col));
        }
        3 => {
            add_payload(p, d, attno, typid, varno, None);
        }
        _ => {}
    }
    col.scale = scale;
    col.src = SAGG_SRC_DIM;
    col.dim = d as i32;
    col.slot = value;
    Ok(Some(col))
}

impl CSiftAggCompileSnap {
    pub(crate) fn take(p: &mut CAggPlan) -> Self {
        let mut s: Self = FromZeros::new_zeroed();
        s.nderive = p.spec.nderive;
        s.derive_raises = p.derive_raises;
        s.nfcols = p.spec.nfcols;
        s.nfilters = p.spec.nfilters;
        // SAFETY: `freg` is null or the plan's live filter registry.
        s.nfreg = sift_rs_freg_count(unsafe { p.freg.as_ref() });
        s.npgexpr = planner_list(&p.spec.pgexpr.cast()).len() as i32;
        s.njmembers = planner_list(&p.spec.jmembers.cast()).len() as i32;
        s.jexpr_last_order = p.jexpr_last_order;
        s.jexpr_unordered = p.jexpr_unordered;
        s.heap_rows = p.heap_rows;
        let Some(x) = seeded_ext(p) else { return s };
        s.njexpr = planner_list(&x.jexpr.cast()).len() as i32;
        s.jexpr_row = x.jexpr_row;
        s.nrcol = x.nrcol;
        s.elem = x.elem;
        s.elem_nnames = planner_list(&x.elem_names.cast()).len() as i32;
        s.nstreams = x.nstreams;
        let n = x.nstreams.max(0) as usize;
        s.streams[..n].copy_from_slice(&x.streams[..n]);
        for (count, names) in s.stream_nnames[..n].iter_mut().zip(list_ptrs(x.stream_names.cast())) {
            *count = planner_list(&names.cast()).len() as i32;
        }
        let n = x.ndims.max(0) as usize;
        for (npay, dim) in s.npay.iter_mut().zip(&x.dim[..n]) {
            *npay = dim.npay;
        }
        s
    }

    pub(crate) fn restore(&self, p: &mut CAggPlan) -> Result<(), SiftError> {
        p.spec.filter = pg::truncate(p.spec.filter.cast(), i64::from(self.nfilters))?.cast();
        // SAFETY: `freg` is null or the plan's live filter registry.
        sift_rs_freg_truncate(unsafe { p.freg.as_mut() }, self.nfreg);
        p.spec.pgexpr = pg::truncate(p.spec.pgexpr.cast(), i64::from(self.npgexpr))?.cast();
        p.spec.jmembers = pg::truncate(p.spec.jmembers.cast(), i64::from(self.njmembers))?.cast();
        p.spec.nderive = self.nderive;
        p.spec.nfcols = self.nfcols;
        p.spec.nfilters = self.nfilters;
        p.derive_raises = self.derive_raises;
        p.jexpr_last_order = self.jexpr_last_order;
        p.jexpr_unordered = self.jexpr_unordered;
        p.heap_rows = self.heap_rows;
        let Some(x) = seeded_ext(p) else {
            return Ok(());
        };
        x.jexpr = pg::truncate(x.jexpr.cast(), i64::from(self.njexpr))?.cast();
        x.jexpr_row = self.jexpr_row;
        x.nrcol = self.nrcol;
        x.elem = self.elem;
        x.elem_names = pg::truncate(x.elem_names.cast(), i64::from(self.elem_nnames))?.cast();
        x.nstreams = self.nstreams;
        x.stream_names = pg::truncate(x.stream_names.cast(), i64::from(self.nstreams))?.cast();
        let n = self.nstreams.max(0) as usize;
        x.streams[..n].copy_from_slice(&self.streams[..n]);
        let names = x.stream_names.cast::<PgList>();
        for i in 0..n.min((planner_list(&names.cast()).len() as i32).max(0) as usize) {
            let list = crate::pg::opt_abi(planner_list(&names.cast()).get((i as i64) as usize)).as_ptr();
            list_replace(
                planner_list(&names.cast()),
                i as i64,
                planner_node(&pg::truncate(list.cast(), i64::from(self.stream_nnames[i]))?.cast()),
            )?;
        }
        let ndims = x.ndims.max(0) as usize;
        let mut dropped = [(0, 0); sift_pg_agg_abi::agg::SIFT_STAR_MAX_DIMS];
        for (d, dim) in x.dim[..ndims].iter_mut().enumerate() {
            dropped[d] = (self.npay[d].max(0) as usize, dim.npay.max(0) as usize);
            dim.npay = self.npay[d];
        }
        for (d, &(from, to)) in dropped[..ndims].iter().enumerate() {
            if from < to {
                p.dim_pexpr[d][from..to].fill(ptr::null_mut());
            }
        }
        Ok(())
    }
}

use crate::plan::fields::child;
use crate::plan::fields::set_fields;
