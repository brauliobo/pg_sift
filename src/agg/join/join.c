/*
 * agg/join/join.c - Standalone parallel vectorized Sift Hash Join over SiftPipeBatch
 * (INNER, LEFT, RIGHT, FULL, SEMI, ANTI; multi-column and expression keys; optional residual
 * ON clauses; automatic radix-partitioned Grace spill; composable SiftBatch producer & consumer;
 * DSM-coordinated Parallel Custom Scan).
 */
/* check-memory: allow-allocs allocations scale with columns and SIFT_VEC_LEN, not table rows */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/agg.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/join/batch_agg.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/grace.h"
#include "agg/join/join.h"
#include "agg/join/par.h"
#include "agg/plan/int.h"
#include "agg/plan/shape.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/spill.h"
#include "agg/vexpr.h"
#include "core/catalog.h"
#include "core/memtrack.h"

#define JOIN_MAX_KEYS	8

/* ---- planner ---- */

static SiftShapeJoinType
shape_type(JoinType t)
{
	switch (t)
	{
		case JOIN_INNER:
			return SSJ_INNER;
		case JOIN_LEFT:
			return SSJ_LEFT;
		case JOIN_RIGHT:
			return SSJ_RIGHT;
		case JOIN_SEMI:
			return SSJ_SEMI;
		case JOIN_ANTI:
			return SSJ_ANTI;
		case JOIN_FULL:
			return SSJ_FULL;
		default:
			return SSJ_OTHER;
	}
}

static Oid
key_family(Oid t)
{
	switch (t)
	{
		case INT2OID:
		case INT4OID:
			return INT8OID;
		case FLOAT4OID:
			return FLOAT8OID;
		case VARCHAROID:
			return TEXTOID;
		default:
			return t;
	}
}

static bool
key_pair_ok(Oid l, Oid r, Oid collation)
{
	return sift_distinct_type_ok(l) && sift_distinct_type_ok(r) && key_family(l) == key_family(r) && sift_distinct_collation_ok(collation);
}

static bool
key_expr_ok(Node *n)
{
	return !contain_volatile_functions(n) && !checkExprHasSubLink(n);
}

/* Classify join restrictlist into hashable equi-keys, residual ON quals, and outer-join post-filter WHERE quals */
static void
classify(const RelOptInfo *joinrel, const RelOptInfo *outerrel, const RelOptInfo *innerrel, JoinType jointype,
		 const List *restrictlist, SiftJoinShape *shape, List **okeys, List **ikeys, List **resid, List **post)
{
	foreach_node(RestrictInfo, ri, (List *) restrictlist)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		Node	   *l,
				   *r;

		/* Pushed-down clauses on outer/anti joins filter after matching & null-extension, never inside ON */
		if (IS_OUTER_JOIN(jointype) && RINFO_IS_PUSHED_DOWN(ri, joinrel->relids))
		{
			shape->nother++;
			*post = lappend(*post, ri->clause);
			continue;
		}
		if (!IsA(ri->clause, OpExpr) || list_length(op->args) != 2 || !OidIsValid(ri->hashjoinoperator) ||
			bms_is_empty(ri->left_relids) || bms_is_empty(ri->right_relids))
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		l = linitial(op->args);
		r = lsecond(op->args);
		if (bms_is_subset(ri->left_relids, innerrel->relids) && bms_is_subset(ri->right_relids, outerrel->relids))
		{
			Node	   *t = l;

			l = r;
			r = t;
		}
		else if (!bms_is_subset(ri->left_relids, outerrel->relids) || !bms_is_subset(ri->right_relids, innerrel->relids))
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		if (!key_expr_ok(l) || !key_expr_ok(r) || !key_pair_ok(exprType(l), exprType(r), op->inputcollid) ||
			list_length(*okeys) == JOIN_MAX_KEYS)
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		*okeys = lappend(*okeys, l);
		*ikeys = lappend(*ikeys, r);
		shape->nequi++;
	}
}

static bool
resolvable(const RelOptInfo *joinrel, const Path *op, const Path *ip, SiftJoinType type,
		   const List *okeys, const List *ikeys, const List *resid, const List *post)
{
	const bool	allow_inner = type != SGJ_SEMI && type != SGJ_ANTI;

	if (list_length(op->pathtarget->exprs) > SIFT_PIPE_MAX_COLS ||
		list_length(ip->pathtarget->exprs) > SIFT_PIPE_MAX_COLS ||
		list_length(joinrel->reltarget->exprs) > SIFT_PIPE_MAX_COLS)
		return false;
	foreach_ptr(Expr, e, joinrel->reltarget->exprs)
	{
		const Var  *v = (const Var *) e;

		if (!IsA(e, Var) || v->varlevelsup != 0)
			return false;
		if (!sift_agg_target_has(op->pathtarget, v) && (!allow_inner || !sift_agg_target_has(ip->pathtarget, v)))
			return false;
	}
	foreach_ptr(Node, k, okeys)
		if (!sift_agg_join_expr_in_targets(k, op->pathtarget, NULL, false))
			return false;
	foreach_ptr(Node, k, ikeys)
		if (!sift_agg_join_expr_in_targets(k, ip->pathtarget, NULL, false))
			return false;
	foreach_ptr(Node, q, resid)
		if (!sift_agg_join_expr_in_targets(q, op->pathtarget, ip->pathtarget, true))
			return false;
	foreach_ptr(Node, q, post)
		if (!sift_agg_join_expr_in_targets(q, op->pathtarget, ip->pathtarget, allow_inner))
			return false;
	return true;
}

typedef struct JoinRemap
{
	const List *otlist;
	const List *itlist;
	bool		only_inner;
} JoinRemap;

static Node *
remap_join_vars(Node *n, JoinRemap *rm)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		int			r;

		if (!rm->only_inner && rm->otlist != NULL && (r = sift_agg_child_resno(rm->otlist, v)) > 0)
			return (Node *) makeVar(OUTER_VAR, r, v->vartype, v->vartypmod, v->varcollid, 0);
		if (rm->itlist != NULL && (r = sift_agg_child_resno(rm->itlist, v)) > 0)
			return (Node *) makeVar(INNER_VAR, r, v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, remap_join_vars, rm);
}

static Plan *join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", join_plan_path, NULL};

static bool
direct_vec_child(const Path *p)
{
	while (p != NULL && IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	if (p != NULL && IsA(p, GatherPath))
		p = ((const GatherPath *) p)->subpath;
	return p != NULL && IsA(p, CustomPath) && sift_is_agg_path((const CustomPath *) p);
}

static CustomPath *
make_join_path(PlannerInfo *root, RelOptInfo *joinrel, const Path *op, const Path *ip, SiftJoinType type,
			   JoinType jointype, List *restrictlist, const SiftJoinShape *shape, List *okeys, List *ikeys, List *resid, List *post,
			   double build_bytes, double rows, bool parallel_aware, int parallel_workers)
{
	const double spilled = build_bytes > shape->work_mem_bytes / 2
		? 1.0 - 1.0 / sift_spill_nparts(build_bytes, shape->work_mem_bytes / 2) : 0.0;
	const double spill_build = seq_page_cost * spilled * (build_bytes / BLCKSZ);
	const double spill_probe = seq_page_cost * spilled * ((double) sift_shape_build_bytes(op->rows, op->pathtarget->width) / BLCKSZ);
	const bool	vec_child = direct_vec_child(op) || direct_vec_child(ip);
	const double cpu_f = (vec_child || spilled > 0.0) ? 0.65 : 2.5;
	const bool	dis_hj = !enable_hashjoin && (enable_mergejoin || enable_nestloop);
	const double dis = dis_hj ? disable_cost : 0.0;
	const double startup = dis + op->startup_cost + ip->total_cost +
		(cpu_tuple_cost * cpu_f + cpu_operator_cost * shape->nequi) * ip->rows + spill_build;
	CustomPath *cp = makeNode(CustomPath);

	cp->path.pathtype = T_CustomScan;
	cp->path.parent = joinrel;
	cp->path.pathtarget = joinrel->reltarget;
#if PG_VERSION_NUM >= 180000
	cp->path.disabled_nodes = op->disabled_nodes + ip->disabled_nodes + (dis_hj ? 1 : 0);
#endif
	cp->path.rows = clamp_row_est(rows);
	cp->path.startup_cost = startup;
	cp->path.total_cost = startup + (op->total_cost - op->startup_cost) +
		(cpu_tuple_cost * cpu_f + cpu_operator_cost * shape->nequi) * op->rows +
		cpu_tuple_cost * cpu_f * rows + spill_build + 2.0 * spill_probe;
	cp->path.parallel_aware = parallel_aware;
	cp->path.parallel_safe = joinrel->consider_parallel && op->parallel_safe && ip->parallel_safe;
	cp->path.parallel_workers = parallel_workers;
	cp->custom_paths = list_make2((Path *) op, (Path *) ip);
	cp->custom_private = lappend(lappend(list_make5(list_make3_int((int) type, (int) (uint32) (uint64) build_bytes,
																   (int) (uint32) ((uint64) build_bytes >> 32)),
													okeys, ikeys, resid, post),
										 makeInteger((int) jointype)),
								 restrictlist);
	cp->methods = &sift_agg_join_path_methods;
	return cp;
}

bool
sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, Relids *outer_relids, List **restrictlist)
{
	if (cp->methods != &sift_agg_join_path_methods || list_length(cp->custom_private) < 7 || cp->custom_paths == NIL)
		return false;
	*jointype = (JoinType) intVal(list_nth(cp->custom_private, 5));
	*outer_relids = ((const Path *) linitial(cp->custom_paths))->parent->relids;
	*restrictlist = (List *) list_nth(cp->custom_private, 6);
	return true;
}

void
sift_agg_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	SiftJoinShape shape = {.type = shape_type(jointype), .work_mem_bytes = (uint64) work_mem * 1024};
	List	   *okeys = NIL,
			   *ikeys = NIL,
			   *resid = NIL,
			   *post = NIL;
	const Path *op = outerrel->cheapest_total_path;
	const Path *ip = innerrel->cheapest_total_path;
	SiftJoinType type;
	double		build_bytes;

	if (!sift_enable_agg || root->parse->commandType != CMD_SELECT || root->rowMarks != NIL ||
		agg_query_has_rls(root) || root->qual_security_level > 0 ||
		outerrel->lateral_relids != NULL || innerrel->lateral_relids != NULL ||
		op == NULL || ip == NULL || op->param_info != NULL || ip->param_info != NULL)
		return;
	if (!sift_agg_rels_have_index(root, joinrel->relids) &&
		!sift_agg_path_has_sift(root, op) && !sift_agg_path_has_sift(root, ip))
		return;
	if (sift_agg_relids_have_volatile_rte(root, joinrel->relids) ||
		contain_volatile_functions((Node *) outerrel->baserestrictinfo) ||
		contain_volatile_functions((Node *) innerrel->baserestrictinfo))
		return;

	shape.build_rows = ip->rows;
	shape.build_width = ip->pathtarget->width;
	classify(joinrel, outerrel, innerrel, jointype, extra->restrictlist, &shape, &okeys, &ikeys, &resid, &post);
	if (sift_shape_join(&shape, &type) != SSV_OK)
		return;

	build_bytes = (double) sift_shape_build_bytes(ip->rows, ip->pathtarget->width);
	if (resolvable(joinrel, op, ip, type, okeys, ikeys, resid, post))
	{
		CustomPath *cp = make_join_path(root, joinrel, op, ip, type, jointype, extra->restrictlist, &shape, okeys, ikeys, resid, post,
										build_bytes, joinrel->rows, false, 0);

		sift_agg_force_price(&cp->path);
		add_path(joinrel, &cp->path);
	}

	/* Parallel-aware partial path when outer side has partial paths and join needs no cross-worker build unmatched sync */
	if (joinrel->consider_parallel && outerrel->partial_pathlist != NIL &&
		(type == SGJ_INNER || type == SGJ_LEFT || type == SGJ_SEMI || type == SGJ_ANTI))
	{
		const Path *pop = linitial(outerrel->partial_pathlist);
		const Path *pip = ip->parallel_safe ? ip : get_cheapest_parallel_safe_total_inner(innerrel->pathlist);

		if (pop != NULL && pip != NULL && !pip->parallel_aware && pop->param_info == NULL && pip->param_info == NULL &&
			pop->parallel_workers > 0 && resolvable(joinrel, pop, pip, type, okeys, ikeys, resid, post))
		{
			const double prows = joinrel->rows / Max(op->rows / Max(pop->rows, 1.0), 1.0);
			CustomPath *pcp = make_join_path(root, joinrel, pop, pip, type, jointype, extra->restrictlist, &shape, copyObject(okeys), copyObject(ikeys),
											 copyObject(resid), copyObject(post), build_bytes, prows, true, pop->parallel_workers);

			sift_agg_force_price(&pcp->path);
			add_partial_path(joinrel, &pcp->path);
		}
	}
}

static Plan *
join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	const List *priv = best->custom_private;
	const Plan *op = linitial(custom_plans);
	const Plan *ip = lsecond(custom_plans);
	const List *head = linitial(priv);
	const List *okeys = lsecond(priv);
	const List *ikeys = lthird(priv);
	const List *resid_in = lfourth(priv);
	const List *post_in = list_nth(priv, 4);
	List	   *ints = list_make4_int(linitial_int(head), lsecond_int(head), lthird_int(head), list_length(okeys));
	List	   *oexprs = NIL;
	List	   *iexprs = NIL;
	List	   *resid_out = NIL;
	List	   *post_out = NIL;
	ListCell   *ol,
			   *il;

	forboth(ol, okeys, il, ikeys)
	{
		Node	   *ok = lfirst(ol);
		Node	   *ik = lfirst(il);
		const int	ores = IsA(ok, Var) ? sift_agg_child_resno(op->targetlist, (const Var *) ok) : 0;
		const int	ires = IsA(ik, Var) ? sift_agg_child_resno(ip->targetlist, (const Var *) ik) : 0;
		JoinRemap	orm = {.otlist = op->targetlist, .itlist = NULL, .only_inner = false};
		JoinRemap	irm = {.otlist = NULL, .itlist = ip->targetlist, .only_inner = true};

		ints = list_concat(ints, list_make4_int(ores, ires, (int) exprType(ok), (int) exprType(ik)));
		oexprs = lappend(oexprs, ores == 0 ? remap_join_vars(copyObject(ok), &orm) : NULL);
		iexprs = lappend(iexprs, ires == 0 ? remap_join_vars(copyObject(ik), &irm) : NULL);
	}
	ints = lappend_int(ints, list_length(tlist));
	foreach_node(TargetEntry, te, tlist)
	{
		const Var  *v = (const Var *) te->expr;
		const int	o = sift_agg_child_resno(op->targetlist, v);

		ints = list_concat(ints, o > 0 ? list_make2_int(0, o) : list_make2_int(1, sift_agg_child_resno(ip->targetlist, v)));
	}
	if (resid_in != NIL || post_in != NIL)
	{
		JoinRemap	rm = {.otlist = op->targetlist, .itlist = ip->targetlist, .only_inner = false};

		foreach_ptr(Node, q, resid_in)
			resid_out = lappend(resid_out, remap_join_vars(copyObject(q), &rm));
		foreach_ptr(Node, q, post_in)
			post_out = lappend(post_out, remap_join_vars(copyObject(q), &rm));
	}

	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = tlist;
	cs->custom_private = list_make5(ints, oexprs, iexprs, resid_out, post_out);
	cs->methods = &sift_agg_join_plan_methods;
	return &cs->scan.plan;
}

/* ---- executor ---- */

typedef struct AggJoin
{
	CustomScanState css;
	SiftJoinType type;
	uint64		est_build_bytes;
	int			nkeys;
	AttrNumber	key[2][JOIN_MAX_KEYS];	/* >0: direct column resno; 0: expression in kexpr */
	Oid			ktyp[2][JOIN_MAX_KEYS];
	ExprState  *kexpr[2][JOIN_MAX_KEYS];
	ExprState  *resid_qual;
	ExprState  *post_qual;
	int			nout;
	bool	   *inner;
	AttrNumber *resno;
	PlanState  *ops;
	PlanState  *ips;
	SiftBatchPuller opuller;
	SiftBatchPuller ipuller;
	SiftPipeBatch obatch;
	SiftPipeBatch ibatch;
	uint16		obatch_pos;
	bool		have_obatch;
	SiftBatchEmitter emitter;
	TupleTableSlot *oslot;
	TupleTableSlot *islot;
	TupleTableSlot *vslot[2];	/* virtual slots for batch row -> MinimalTuple / ExprState eval */
	MemoryContext cx;
	MemoryContext probe_cx;		/* holds live probe vslot[0] datums & MinimalTuple across 1:N matches */
	bool		started;
	bool		probe_read;
	bool		probed;
	bool		is_builder;
	bool		probe_live;		/* current cursor pair comes from vslot[0] */
	MinimalTuple pbuf;
	MinimalTuple bbuf;
	Size		pcap;
	Size		bcap;
	SiftDistinctKey kb;
	SiftGraceJoin *gj;
	SiftGraceStats stats;
	SiftJoinParDsm *par_dsm;
	bool		par_stats_saved;
} AggJoin;

static void
load_side(MemoryContext cx, TupleTableSlot *slot, MinimalTuple *buf, Size *cap, const uint8 *bytes, uint32 len)
{
	if (len > *cap)
	{
		*cap = Max((Size) len, Min(*cap * 2, MaxAllocSize));
		*buf = *buf == NULL ? MemoryContextAlloc(cx, *cap) : repalloc(*buf, *cap);
	}
	memcpy(*buf, bytes, len);
	ExecStoreMinimalTuple(*buf, slot, false);
}

static bool
join_eval_pair_qual(AggJoin *st, const SiftJoinPair *pair, ExprState *qual)
{
	ExprContext *ecxt = st->css.ss.ps.ps_ExprContext;
	MemoryContext old;
	TupleTableSlot *outer,
			   *inner;
	bool		ok;

	ResetExprContext(ecxt);
	if (pair->probe == NULL)
		outer = ExecStoreAllNullTuple(st->vslot[0]);
	else if (st->probe_live)
		outer = st->vslot[0];
	else
	{
		load_side(st->cx, st->oslot, &st->pbuf, &st->pcap, pair->probe, pair->plen);
		outer = st->oslot;
	}
	if (pair->build == NULL)
		inner = ExecStoreAllNullTuple(st->vslot[1]);
	else
	{
		load_side(st->cx, st->islot, &st->bbuf, &st->bcap, pair->build, pair->blen);
		inner = st->islot;
	}
	old = MemoryContextSwitchTo(ecxt->ecxt_per_tuple_memory);
	ecxt->ecxt_outertuple = outer;
	ecxt->ecxt_innertuple = inner;
	ok = ExecQual(qual, ecxt);
	MemoryContextSwitchTo(old);
	return ok;
}

static bool
join_resid_match(void *ctx, const SiftJoinPair *pair)
{
	return join_eval_pair_qual((AggJoin *) ctx, pair, ((AggJoin *) ctx)->resid_qual);
}

static void
project_pair_to_slot(AggJoin *st, const SiftJoinPair *pair, TupleTableSlot *out)
{
	TupleTableSlot *outer = NULL;

	if (pair->probe != NULL)
	{
		if (st->probe_live)
			outer = st->vslot[0];
		else
		{
			load_side(st->cx, st->oslot, &st->pbuf, &st->pcap, pair->probe, pair->plen);
			outer = st->oslot;
		}
	}
	if (pair->build != NULL)
		load_side(st->cx, st->islot, &st->bbuf, &st->bcap, pair->build, pair->blen);
	ExecClearTuple(out);
	for (int i = 0; i < st->nout; i++)
	{
		if (st->inner[i])
		{
			if (pair->build == NULL)
			{
				out->tts_isnull[i] = true;
				out->tts_values[i] = (Datum) 0;
			}
			else
				out->tts_values[i] = slot_getattr(st->islot, st->resno[i], &out->tts_isnull[i]);
		}
		else
		{
			if (outer == NULL)
			{
				out->tts_isnull[i] = true;
				out->tts_values[i] = (Datum) 0;
			}
			else
				out->tts_values[i] = slot_getattr(outer, st->resno[i], &out->tts_isnull[i]);
		}
	}
	ExecStoreVirtualTuple(out);
}

/* Compute join key bytes for row r of batch b (side 0=outer, 1=inner) */
static bool
key_of_batch_row(AggJoin *st, const SiftPipeBatch *b, uint16 r, int side, TupleTableSlot *slot)
{
	ExprContext *ecxt = st->css.ss.ps.ps_ExprContext;
	Datum		d[JOIN_MAX_KEYS];
	bool		n[JOIN_MAX_KEYS];
	bool		any_null = false;

	for (int k = 0; k < st->nkeys; k++)
	{
		if (st->key[side][k] > 0)
			d[k] = sift_agg_vec_datum(&b->col[st->key[side][k] - 1], r, st->ktyp[side][k], 0, &n[k]);
		else
		{
			if (side == 0)
				ecxt->ecxt_outertuple = slot;
			else
				ecxt->ecxt_innertuple = slot;
			d[k] = ExecEvalExpr(st->kexpr[side][k], ecxt, &n[k]);
		}
		any_null |= n[k];
	}
	if (any_null)
	{
		sift_dkey_reset(&st->kb);
		sift_dkey_null(&st->kb);
	}
	else
		sift_distinct_row_key(&st->kb, st->nkeys, st->ktyp[side], d, n);
	return any_null;
}

static void
build_from_puller(AggJoin *st, bool to_dsm, bool *dsm_ok)
{
	while (sift_batch_pull(&st->ipuller, &st->ibatch))
	{
		const uint16 nrows = st->ibatch.nrows;

		for (uint16 r = 0; r < nrows; r++)
		{
			MemoryContext old;
			bool		key_null;
			bool		free_mt;
			MinimalTuple mt;

			if (!st->ibatch.sel->all_active && !((st->ibatch.sel->mask[r >> 6] >> (r & 63)) & 1))
				continue;
			CHECK_FOR_INTERRUPTS();
			ResetExprContext(st->css.ss.ps.ps_ExprContext);
			old = MemoryContextSwitchTo(st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
			sift_pipe_batch_slot_at(&st->ibatch, r, st->vslot[1]);
			key_null = key_of_batch_row(st, &st->ibatch, r, 1, st->vslot[1]);
			mt = ExecFetchSlotMinimalTuple(st->vslot[1], &free_mt);
			MemoryContextSwitchTo(st->cx);
			sift_gjoin_build(st->gj, st->kb.buf, st->kb.len, key_null, mt, mt->t_len);
			if (to_dsm && *dsm_ok)
				*dsm_ok = sift_jpar_buf_append(st->par_dsm, st->kb.buf, st->kb.len, key_null, mt, mt->t_len);
			MemoryContextSwitchTo(old);
		}
	}
}

static void build_from_puller_cb(void *arg, bool to_dsm, bool *dsm_ok) { build_from_puller((AggJoin *) arg, to_dsm, dsm_ok); }

static void
join_start(AggJoin *st, EState *estate)
{
	const uint64 mem_budget = st->par_dsm != NULL
		? sift_jpar_worker_work_mem(st->par_dsm)
		: (uint64) work_mem * 1024;

	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg join");
	st->probe_cx = sift_mem_allocset_create(st->cx, "sift agg join probe");
	sift_dkey_init(&st->kb, st->cx);
	st->gj = sift_gjoin_create(st->cx, st->type, mem_budget, st->est_build_bytes);
	if (st->resid_qual != NULL)
		sift_gjoin_set_filter(st->gj, join_resid_match, st);
	if (st->par_dsm != NULL)
	{
		Assert(!st->ips->plan->parallel_aware);
		sift_jpar_run_build(st->par_dsm, st->gj, st->cx, build_from_puller_cb, st, &st->is_builder);
	}
	else
	{
		bool		unused = false;

		st->is_builder = true;
		build_from_puller(st, false, &unused);
	}
	sift_gjoin_build_done(st->gj);
	st->started = true;
}

static void
join_probe_done(AggJoin *st)
{
	st->stats = *sift_gjoin_stats(st->gj);
	if (st->par_dsm != NULL)
		sift_jpar_record_stats(st->par_dsm, &st->stats, st->is_builder);
	sift_gjoin_free(st->gj);
	st->gj = NULL;
	sift_dkey_free(&st->kb);
	st->probed = true;
}

/* Produce next raw joined pair before outer-join post-filter WHERE quals */
static bool
join_raw_next_pair(AggJoin *st, SiftJoinPair *pair)
{
	if (!st->started)
		join_start(st, st->css.ss.ps.state);
	while (!st->probe_read)
	{
		if (sift_gjoin_probe_next(st->gj, pair))
		{
			st->probe_live = true;
			return true;
		}
		for (;;)
		{
			if (!st->have_obatch)
			{
				if (!sift_batch_pull(&st->opuller, &st->obatch))
				{
					st->probe_read = true;
					st->probe_live = false;
					break;
				}
				st->have_obatch = true;
				st->obatch_pos = 0;
			}
			while (st->obatch_pos < st->obatch.nrows)
			{
				const uint16 r = st->obatch_pos++;
				MemoryContext old;
				bool		key_null;
				bool		free_mt;
				MinimalTuple mt;

				if (!st->obatch.sel->all_active && !((st->obatch.sel->mask[r >> 6] >> (r & 63)) & 1))
					continue;
				CHECK_FOR_INTERRUPTS();
				MemoryContextReset(st->probe_cx);
				ResetExprContext(st->css.ss.ps.ps_ExprContext);
				old = MemoryContextSwitchTo(st->probe_cx);
				sift_pipe_batch_slot_at(&st->obatch, r, st->vslot[0]);
				mt = ExecFetchSlotMinimalTuple(st->vslot[0], &free_mt);
				MemoryContextSwitchTo(st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
				key_null = key_of_batch_row(st, &st->obatch, r, 0, st->vslot[0]);
				MemoryContextSwitchTo(st->cx);
				sift_gjoin_probe(st->gj, st->kb.buf, st->kb.len, key_null, mt, mt->t_len);
				MemoryContextSwitchTo(old);
				st->probe_live = true;
				goto probe_ready;
			}
			st->have_obatch = false;
		}
probe_ready:;
	}
	if (!st->probed)
	{
		st->probe_live = false;
		if (sift_gjoin_next(st->gj, pair))
			return true;
		join_probe_done(st);
	}
	return false;
}

/* Produce next joined pair passing post-join WHERE quals (returns false at EOF) */
static bool
join_next_pair(AggJoin *st, SiftJoinPair *pair)
{
	while (join_raw_next_pair(st, pair))
		if (st->post_qual == NULL || join_eval_pair_qual(st, pair, st->post_qual))
			return true;
	return false;
}

/* SiftBatchProducer callback: fills up to SIFT_VEC_LEN joined rows into out */
static bool
join_batch_next(void *ctx, SiftPipeBatch *out)
{
	AggJoin    *st = (AggJoin *) ctx;
	TupleTableSlot *scan_slot = st->css.ss.ss_ScanTupleSlot;
	ExprContext *ecxt = st->css.ss.ps.ps_ExprContext;
	ProjectionInfo *proj = st->css.ss.ps.ps_ProjInfo;
	ExprState  *qual = st->css.ss.ps.qual;
	SiftJoinPair pair;

	sift_pipe_batch_reset(out);
	while (out->nrows < SIFT_VEC_LEN && join_next_pair(st, &pair))
	{
		TupleTableSlot *res;

		ResetExprContext(ecxt);
		project_pair_to_slot(st, &pair, scan_slot);
		ecxt->ecxt_scantuple = scan_slot;
		if (qual != NULL && !ExecQual(qual, ecxt))
			continue;
		res = proj != NULL ? ExecProject(proj) : scan_slot;
		sift_pipe_batch_append_slot(out, res);
	}
	if (out->nrows == 0)
		return false;
	sift_pipe_batch_finalize(out);
	return true;
}

static void join_reset(AggJoin *st);

static void
join_batch_reset(void *ctx)
{
	join_reset((AggJoin *) ctx);
}

static void
join_begin(CustomScanState *node, EState *estate, int eflags)
{
	AggJoin    *st = (AggJoin *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;
	const List *priv = cs->custom_private;
	const List *ints = linitial(priv);
	const List *oexprs = lsecond(priv);
	const List *iexprs = lthird(priv);
	List	   *resid = lfourth(priv);
	List	   *post = list_nth(priv, 4);
	int			at = 4;

	st->ops = ExecInitNode(linitial(cs->custom_plans), estate, eflags);
	st->ips = ExecInitNode(lsecond(cs->custom_plans), estate, eflags);
	node->custom_ps = list_make2(st->ops, st->ips);
	st->type = (SiftJoinType) list_nth_int(ints, 0);
	st->est_build_bytes = ((uint64) (uint32) list_nth_int(ints, 2) << 32) | (uint32) list_nth_int(ints, 1);
	st->nkeys = list_nth_int(ints, 3);
	for (int k = 0; k < st->nkeys; k++, at += 4)
	{
		Expr	   *oe = list_nth(oexprs, k);
		Expr	   *ie = list_nth(iexprs, k);

		for (int side = 0; side < 2; side++)
		{
			st->key[side][k] = (AttrNumber) list_nth_int(ints, at + side);
			st->ktyp[side][k] = (Oid) list_nth_int(ints, at + 2 + side);
		}
		if (oe != NULL)
			st->kexpr[0][k] = ExecInitExpr(oe, &node->ss.ps);
		if (ie != NULL)
			st->kexpr[1][k] = ExecInitExpr(ie, &node->ss.ps);
	}
	if (resid != NIL)
		st->resid_qual = ExecInitQual(resid, &node->ss.ps);
	if (post != NIL)
		st->post_qual = ExecInitQual(post, &node->ss.ps);
	st->nout = list_nth_int(ints, at++);
	st->inner = palloc(Max(st->nout, 1) * sizeof(bool));
	st->resno = palloc(Max(st->nout, 1) * sizeof(AttrNumber));
	for (int i = 0; i < st->nout; i++, at += 2)
	{
		st->inner[i] = list_nth_int(ints, at) != 0;
		st->resno[i] = (AttrNumber) list_nth_int(ints, at + 1);
	}
	st->oslot = MakeSingleTupleTableSlot(ExecGetResultType(st->ops), &TTSOpsMinimalTuple);
	st->islot = MakeSingleTupleTableSlot(ExecGetResultType(st->ips), &TTSOpsMinimalTuple);
	st->vslot[0] = MakeSingleTupleTableSlot(ExecGetResultType(st->ops), &TTSOpsVirtual);
	st->vslot[1] = MakeSingleTupleTableSlot(ExecGetResultType(st->ips), &TTSOpsVirtual);
	sift_pipe_batch_init(&st->obatch, estate->es_query_cxt, ExecGetResultType(st->ops));
	sift_pipe_batch_init(&st->ibatch, estate->es_query_cxt, ExecGetResultType(st->ips));
	sift_batch_puller_init(&st->opuller, estate, st->ops, estate->es_query_cxt);
	sift_batch_puller_init(&st->ipuller, estate, st->ips, estate->es_query_cxt);
	sift_batch_register(estate, &node->ss.ps, "SiftHashJoin", join_batch_next, join_batch_reset, st);
}

static TupleTableSlot *
join_next(ScanState *ss)
{
	AggJoin    *st = (AggJoin *) ss;
	SiftJoinPair pair;

	if (!join_next_pair(st, &pair))
		return NULL;
	project_pair_to_slot(st, &pair, ss->ss_ScanTupleSlot);
	return ss->ss_ScanTupleSlot;
}

static bool
join_recheck(ScanState *ss, TupleTableSlot *slot) { return true; }

static TupleTableSlot *
join_exec(CustomScanState *node) { return ExecScan(&node->ss, join_next, join_recheck); }

static void
join_reset(AggJoin *st)
{
	if (st->gj != NULL)
		sift_gjoin_free(st->gj);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	ExecClearTuple(st->oslot);
	ExecClearTuple(st->islot);
	ExecClearTuple(st->vslot[0]);
	ExecClearTuple(st->vslot[1]);
	ResetExprContext(st->css.ss.ps.ps_ExprContext);
	st->gj = NULL;
	st->cx = NULL;
	st->probe_cx = NULL;
	st->pbuf = st->bbuf = NULL;
	st->pcap = st->bcap = 0;
	st->started = st->probe_read = st->probed = st->probe_live = false;
	st->have_obatch = false;
	st->obatch_pos = 0;
	sift_batch_puller_reset(&st->opuller);
	sift_batch_puller_reset(&st->ipuller);
}

static void
join_end(CustomScanState *node)
{
	AggJoin    *st = (AggJoin *) node;

	sift_batch_unregister(node->ss.ps.state, &node->ss.ps);
	if (st->gj != NULL)
		sift_gjoin_free(st->gj);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->gj = NULL;
	st->cx = NULL;
	st->probe_cx = NULL;
	sift_batch_puller_free(&st->opuller);
	sift_batch_puller_free(&st->ipuller);
	sift_pipe_batch_free(&st->obatch);
	sift_pipe_batch_free(&st->ibatch);
	sift_batch_emitter_free(&st->emitter);
	ExecDropSingleTupleTableSlot(st->oslot);
	ExecDropSingleTupleTableSlot(st->islot);
	ExecDropSingleTupleTableSlot(st->vslot[0]);
	ExecDropSingleTupleTableSlot(st->vslot[1]);
	ExecEndNode(st->ops);
	ExecEndNode(st->ips);
}

static void
join_rescan(CustomScanState *node)
{
	AggJoin    *st = (AggJoin *) node;

	foreach_ptr(PlanState, child, node->custom_ps)
	{
		if (node->ss.ps.chgParam != NULL)
			UpdateChangedParamSet(child, node->ss.ps.chgParam);
		if (child->chgParam == NULL)
			ExecReScan(child);
	}
	join_reset(st);
}

static Size
join_par_estimate(CustomScanState *node, ParallelContext *pcxt)
{
	AggJoin    *st = (AggJoin *) node;

	return sift_jpar_dsm_estimate(st->est_build_bytes, pcxt->nworkers);
}

static void
join_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	AggJoin    *st = (AggJoin *) node;

	sift_jpar_dsm_init(coordinate, st->est_build_bytes, pcxt->nworkers);
	st->par_dsm = (SiftJoinParDsm *) coordinate;
	st->par_stats_saved = false;
}

static void
join_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	AggJoin    *st = (AggJoin *) node;

	sift_jpar_dsm_reinit(coordinate);
	st->par_dsm = (SiftJoinParDsm *) coordinate;
	st->par_stats_saved = false;
}

static void
join_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	AggJoin    *st = (AggJoin *) node;

	st->par_dsm = sift_jpar_worker_attach(coordinate);
}

static void
join_par_shutdown(CustomScanState *node)
{
	AggJoin    *st = (AggJoin *) node;

	if (st->par_dsm == NULL)
		return;
	if (st->gj != NULL && !st->probed)
	{
		st->stats = *sift_gjoin_stats(st->gj);
		sift_jpar_record_stats(st->par_dsm, &st->stats, st->is_builder);
	}
	if (!IsParallelWorker())
	{
		sift_jpar_finish_stats(st->par_dsm, &st->stats);
		st->par_stats_saved = true;
	}
	st->par_dsm = NULL;
}

static void
join_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	AggJoin    *st = (AggJoin *) node;
	static const char *const names[] = {"Inner", "Left", "Semi", "Anti", "Right", "Full"};

	ExplainPropertyText("Join Type", names[st->type], es);
	if (st->started || st->par_stats_saved || st->par_dsm != NULL)
	{
		SiftGraceStats gs;

		if (st->par_dsm != NULL && !IsParallelWorker())
			sift_jpar_read_stats(st->par_dsm, &gs);
		else
			gs = st->par_stats_saved ? st->stats : (st->gj != NULL ? *sift_gjoin_stats(st->gj) : st->stats);
		sift_agg_explain_count(es, "Build Rows", (int64) gs.build_rows);
		sift_agg_explain_count(es, "Probe Rows", (int64) gs.probe_rows);
		sift_agg_explain_count(es, "Hash Partitions", (int64) gs.partitions);
		ExplainPropertyUInteger("Spill Bytes", "bytes", gs.spilled_bytes, es);
		ExplainPropertyUInteger("Peak Memory", "bytes", gs.peak_bytes, es);
	}
}

static const CustomExecMethods join_exec_methods = {
	.CustomName = "Sift Hash Join", .BeginCustomScan = join_begin, .ExecCustomScan = join_exec,
	.EndCustomScan = join_end, .ReScanCustomScan = join_rescan, .ExplainCustomScan = join_explain,
	.EstimateDSMCustomScan = join_par_estimate, .InitializeDSMCustomScan = join_par_initialize,
	.ReInitializeDSMCustomScan = join_par_reinitialize, .InitializeWorkerCustomScan = join_par_worker,
	.ShutdownCustomScan = join_par_shutdown,
};

static Node *
join_create_state(CustomScan *cscan)
{
	AggJoin    *st = (AggJoin *) newNode(sizeof(AggJoin), T_CustomScanState);

	st->css.methods = &join_exec_methods; st->css.slotOps = &TTSOpsVirtual; return (Node *) st;
}

const CustomScanMethods sift_agg_join_plan_methods = {"Sift Hash Join", join_create_state};
