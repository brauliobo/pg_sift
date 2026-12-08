/*
 * agg/join/join.c - the partitioned (Grace) hash join of Sift Aggregate: the path of an inner, left, semi or anti join of columns compared for equality whose build side does not fit in half of work_mem, and
 * the node that runs it through agg/join/grace.h instead of the batches of PostgreSQL's hash join.
 *
 * The path takes the cheapest unparameterized paths of the two sides as its children (PostgreSQL plans them, with every scan and filter of its own), the outer side is probed and the inner one built
 * before the first outer row is read, which PostgreSQL's hash join may never do: an inner side that may raise (sift_agg_join_dim_quals_raise) keeps PostgreSQL's join. The
 * keys are plain columns of the children, which the node encodes as the exact bytes of agg/distinct/pg.h (the integer types are one key type, the float types another: two columns of other types are no
 * key); a join clause that is anything else is no join for this node and the path is not offered. Each child tuple is the payload of its row, a minimal tuple the node stores in the join's files and
 * reads back, so the join holds no more than its share of work_mem whatever the rows. The rows it makes are the tuple of the scan the planner asked for: the columns of the outer child and then those of
 * the inner one, the inner ones NULL for a probe row of a left join that matched nothing. They are given as they are made: the node reads the probe side a row at a time and hands out the rows of each
 * row before it reads the next (what the partitions that went to files join is given after the last probe row), holding one output row at a time.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the tables */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "core/catalog.h"
#include "agg/distinct/pg.h"
#include "agg/join/grace.h"
#include "agg/join/pairs.h"
#include "agg/spill.h"
#include "agg/join/join.h"
#include "agg/plan/int.h"
#include "agg/plan/shape.h"
#include "agg/scan_src.h"
#include "agg/vexpr.h"
#include "agg/settings.h"


/*
 * What the relations of one planning are to the library, decided once for each: a join search asks for every pair of relations it builds, and every hook of a statement asks whether
 * the statement has anything to do with it. owned: a format owns the base relation or one of its indexes; touched: owned, or an index of the sift access method (or the relation
 * is a partition of that kind).
 */
typedef struct PlanRels
{
	MemoryContextCallback gone;
	PlannerInfo *root;
	Relids		decided;
	Relids		owned;
	Relids		touched;
} PlanRels;

static PlanRels *plan_rels;

static void
plan_rels_gone(void *arg)
{
	if (plan_rels == arg)
		plan_rels = NULL;
}

static PlanRels *
plan_rels_of(PlannerInfo *root)
{
	PlanRels   *pr = plan_rels;

	if (pr == NULL || pr->root != root)
	{
		pr = MemoryContextAllocZero(root->planner_cxt, sizeof(PlanRels));
		pr->root = root;
		pr->gone = (MemoryContextCallback) {.func = plan_rels_gone,.arg = pr};
		MemoryContextRegisterResetCallback(root->planner_cxt, &pr->gone);
		plan_rels = pr;
	}
	return pr;
}

static void
decide_rel(PlanRels *pr, int i, const RelOptInfo *r)
{
	const RangeTblEntry *rte = planner_rt_fetch(i, pr->root);
	const Oid	am = sift_catalog()->am;
	bool		owner = rte->rtekind == RTE_RELATION && sift_agg_rel_owned(rte->relid, true),
				sifted = false;
	MemoryContext old = MemoryContextSwitchTo(pr->root->planner_cxt);

	foreach_ptr(IndexOptInfo, ix, r->indexlist)
	{
		owner |= sift_agg_index_owned(ix);
		sifted |= ix->relam == am;
	}
	pr->decided = bms_add_member(pr->decided, i);
	if (owner && r->reloptkind == RELOPT_BASEREL)
		pr->owned = bms_add_member(pr->owned, i);
	if (owner || sifted)
		pr->touched = bms_add_member(pr->touched, i);
	MemoryContextSwitchTo(old);
}

static bool
decidable(const RelOptInfo *r)
{
	return r != NULL && (r->reloptkind == RELOPT_BASEREL || r->reloptkind == RELOPT_OTHER_MEMBER_REL);
}

bool
sift_agg_rels_have_index(PlannerInfo *root, Relids relids)
{
	PlanRels   *pr;
	int			i = -1;

	if (!sift_db_has_extension() || !sift_store_ops_any())
		return false;
	pr = plan_rels_of(root);
	if (!bms_is_subset(relids, pr->decided))
		while ((i = bms_next_member(relids, i)) >= 0)
		{
			RelOptInfo *r = root->simple_rel_array[i];

			if (r != NULL && decidable(r) && !bms_is_member(i, pr->decided))
				decide_rel(pr, i, r);
		}
	return bms_overlap(relids, pr->owned);
}

bool
sift_query_touches_sift(PlannerInfo *root)
{
	PlanRels   *pr;

	if (!sift_db_has_extension())
		return false;
	pr = plan_rels_of(root);
	for (int i = 1; i < root->simple_rel_array_size; i++)
	{
		RelOptInfo *r = root->simple_rel_array[i];

		if (r != NULL && decidable(r) && !bms_is_member(i, pr->decided))
			decide_rel(pr, i, r);
	}
	return !bms_is_empty(pr->touched);
}

int
sift_agg_child_resno(const List *tlist, const Var *v)
{
	foreach_node(TargetEntry, te, (List *) tlist)
		if (IsA(te->expr, Var) && ((Var *) te->expr)->varno == v->varno && ((Var *) te->expr)->varattno == v->varattno)
			return te->resno;
	return 0;
}

bool
sift_agg_target_has(const PathTarget *target, const Var *v)
{
	foreach_ptr(Expr, e, target->exprs)
		if (IsA(e, Var) && ((Var *) e)->varno == v->varno && ((Var *) e)->varattno == v->varattno)
			return true;
	return false;
}

/* ---- the planner ---- */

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
		default:
			return SSJ_FULL;
	}
}

/* the key type two columns are compared as: the integer types are one, the float types another, and text and varchar one */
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

/* the clauses of the join as the shape counts them; the key columns of each side in okeys and ikeys */
static void
classify(const RelOptInfo *outerrel, const RelOptInfo *innerrel, const List *restrictlist, SiftJoinShape *shape, List **okeys, List **ikeys)
{
	foreach_node(RestrictInfo, ri, (List *) restrictlist)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		Node	   *l,
				   *r;

		if (!IsA(ri->clause, OpExpr) || list_length(op->args) != 2 || !OidIsValid(ri->hashjoinoperator) ||
			op->opno >= FirstNormalObjectId || ri->hashjoinoperator >= FirstNormalObjectId)
		{
			shape->nother++;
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
			continue;
		}
		if (!IsA(l, Var) || !IsA(r, Var) || !key_pair_ok(exprType(l), exprType(r), op->inputcollid))
		{
			shape->nunhashable++;
			continue;
		}
		*okeys = lappend(*okeys, l);
		*ikeys = lappend(*ikeys, r);
		shape->nequi++;
	}
}

/* every column the join gives is a column of a child: the node copies columns, it does not compute any */
static bool
resolvable(const RelOptInfo *joinrel, const Path *op, const Path *ip, SiftJoinType type)
{
	foreach_ptr(Expr, e, joinrel->reltarget->exprs)
	{
		const Var  *v = (const Var *) e;

		if (!IsA(e, Var) || v->varlevelsup != 0)
			return false;
		if (!sift_agg_target_has(op->pathtarget, v) && (type == SGJ_SEMI || type == SGJ_ANTI || !sift_agg_target_has(ip->pathtarget, v)))
			return false;
	}
	return true;
}

static Plan *join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", join_plan_path, NULL};

static bool
gathers_sift_groups(const Path *path)
{
	const Path *worker = NULL;

	if (IsA(path, SubqueryScanPath))
		path = ((const SubqueryScanPath *) path)->subpath;
	while (IsA(path, ProjectionPath))
		path = ((const ProjectionPath *) path)->subpath;
	if (IsA(path, GatherPath))
		worker = ((const GatherPath *) path)->subpath;
	else if (IsA(path, GatherMergePath))
		worker = ((const GatherMergePath *) path)->subpath;
	return worker != NULL && IsA(worker, CustomPath) && ((const CustomPath *) worker)->methods == &sift_agg_group_path_methods;
}

/* An independent aggregate has the same groups on every probe. Buffer them even when a one-row estimate makes a worker restart look free. */
void
sift_agg_materialize_inner(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	List	   *materialized = NIL;
	ListCell   *lc;

	if (!sift_nestloop_materialize_allowed(extra))
		return;
	foreach(lc, joinrel->pathlist)
	{
		Path	   *path = lfirst(lc);
		NestPath   *nest;
		Path	   *outer, *inner;
		JoinCostWorkspace cost;

		if (!IsA(path, NestPath))
			continue;
		nest = castNode(NestPath, path);
		outer = nest->jpath.outerjoinpath;
		inner = nest->jpath.innerjoinpath;
		if (nest->jpath.jointype != jointype || nest->jpath.inner_unique != extra->inner_unique ||
			outer->parent != outerrel || inner->parent != innerrel || inner->param_info != NULL || !gathers_sift_groups(inner))
			continue;
		nest = memcpy(palloc(sizeof(*nest)), nest, sizeof(*nest));
		inner = &sift_create_material_path(innerrel, inner)->path;
		nest->jpath.innerjoinpath = inner;
		sift_initial_cost_materialized_nestloop(root, &cost, jointype, outer, inner, extra);
		final_cost_nestloop(root, nest, &cost, extra);
		materialized = lappend(materialized, nest);
		joinrel->pathlist = foreach_delete_current(joinrel->pathlist, lc);
	}
	foreach_ptr(Path, path, materialized)
		add_path(joinrel, path);
	list_free(materialized);
}

void
sift_agg_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	SiftJoinShape shape = {.type = shape_type(jointype),.hash_mem_bytes = sift_hash_budget()};
	List	   *okeys = NIL,
			   *ikeys = NIL;
	const Path *op = outerrel->cheapest_total_path;
	const Path *ip = innerrel->cheapest_total_path;
	SiftJoinType type;
	CustomPath *cp;
	double		build_bytes,
				spilled,
				startup,
				spill_build,
				spill_probe;

	if (!sift_enable_agg || root->parse->commandType != CMD_SELECT || root->rowMarks != NIL || outerrel->lateral_relids != NULL || innerrel->lateral_relids != NULL ||
		op == NULL || ip == NULL || op->param_info != NULL || ip->param_info != NULL || !sift_agg_rels_have_index(root, joinrel->relids))
		return;
	shape.build_rows = ip->rows;
	shape.build_width = ip->pathtarget->width;
	classify(outerrel, innerrel, extra->restrictlist, &shape, &okeys, &ikeys);
	if (sift_shape_join(&shape, &type) != SSV_OK || !resolvable(joinrel, op, ip, type) || sift_agg_join_dim_quals_raise(root, innerrel->relids))
		return;

	build_bytes = (double) sift_shape_build_bytes(ip->rows, ip->pathtarget->width);
	spilled = build_bytes > shape.hash_mem_bytes / 2
		? 1.0 - 1.0 / sift_spill_nparts(build_bytes, shape.hash_mem_bytes / 2) : 0.0;
	spill_build = seq_page_cost * spilled * (build_bytes / BLCKSZ);
	spill_probe = seq_page_cost * spilled * ((double) sift_shape_build_bytes(op->rows, op->pathtarget->width) / BLCKSZ);
	startup = ip->total_cost + (cpu_tuple_cost + cpu_operator_cost * shape.nequi) * ip->rows + spill_build;
	cp = (CustomPath *) sift_agg_make_path(joinrel, &sift_agg_join_path_methods, startup,
		startup + op->total_cost + (cpu_tuple_cost + cpu_operator_cost * shape.nequi) * op->rows + cpu_tuple_cost * joinrel->rows + spill_build + 2.0 * spill_probe,
		joinrel->rows, NIL,
		list_make3(list_make3_int((int) type, (int) (uint32) (uint64) build_bytes, (int) (uint32) ((uint64) build_bytes >> 32)), okeys, ikeys),
		list_make2((Path *) op, (Path *) ip));
	sift_agg_force_price(&cp->path);
	add_path(joinrel, &cp->path);
}

/*
 * The private list of the plan, all ints: the join type and the bytes the planner expects the build side to take (two halves), the number of keys, for each its column in the outer child, its column in
 * the inner child, its type in the outer child and its type in the inner child; the number of columns of the scan tuple and, for each, 0 or 1 (the outer or inner child) and its column in that child.
 */
static Plan *
join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	const List *priv = best->custom_private;
	const Plan *op = linitial(custom_plans);
	const Plan *ip = lsecond(custom_plans);
	const List *head = linitial(priv);
	List	   *ints = list_make4_int(linitial_int(head), lsecond_int(head), lthird_int(head), list_length(lsecond(priv)));
	ListCell   *ol,
			   *il;

	forboth(ol, lsecond(priv), il, lthird(priv))
	{
		const Var  *ok = lfirst(ol);
		const Var  *ik = lfirst(il);

		ints = list_concat(ints, list_make4_int(sift_agg_child_resno(op->targetlist, ok), sift_agg_child_resno(ip->targetlist, ik), (int) exprType((Node *) ok),
												(int) exprType((Node *) ik)));
	}
	ints = lappend_int(ints, list_length(tlist));
	foreach_node(TargetEntry, te, tlist)
	{
		const Var  *v = (const Var *) te->expr;
		const int	o = sift_agg_child_resno(op->targetlist, v);

		ints = list_concat(ints, o > 0 ? list_make2_int(0, o) : list_make2_int(1, sift_agg_child_resno(ip->targetlist, v)));
	}
	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = tlist;
	cs->custom_private = list_make1(ints);
	cs->methods = &sift_agg_join_plan_methods;
	return &cs->scan.plan;
}

/* ---- the node ---- */

typedef struct AggJoin
{
	CustomScanState css;
	SiftJoinType type;
	uint64		est_build_bytes;
	int			nkeys;
	AttrNumber	*key[2];	/* of the outer child, then of the inner one: a key's two columns may be of two types of one family */
	Oid			*ktyp[2];
	Datum	   *key_values;
	bool	   *key_nulls;
	int			nout;
	bool	   *inner;			/* of each column of the scan tuple: its child is the inner one */
	AttrNumber *resno;
	PlanState  *ops;
	PlanState  *ips;
	TupleTableSlot *oslot;
	TupleTableSlot *islot;
	MemoryContext cx;			/* one run of the join: its table, its keys and its queue */
	bool		started;		/* the build side is in */
	bool		probe_read;		/* the probe side is read */
	TupleTableSlot *probe_slot;
	bool		probed;
	MinimalTuple pbuf;			/* the probe and build tuples of an output row, rebuilt in place for each row */
	MinimalTuple bbuf;
	Size		pcap;
	Size		bcap;
	SiftDistinctKey kb;
	SiftGraceJoin *gj;
	SiftGraceStats stats;
} AggJoin;

static void
join_begin(CustomScanState *node, EState *estate, int eflags)
{
	AggJoin	   *st = (AggJoin *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;
	const List *ints = linitial(cs->custom_private);
	int			at = 4;

	st->ops = ExecInitNode(linitial(cs->custom_plans), estate, eflags);
	st->ips = ExecInitNode(lsecond(cs->custom_plans), estate, eflags);
	node->custom_ps = list_make2(st->ops, st->ips);
	st->type = (SiftJoinType) list_nth_int(ints, 0);
	st->est_build_bytes = ((uint64) (uint32) list_nth_int(ints, 2) << 32) | (uint32) list_nth_int(ints, 1);
	st->nkeys = list_nth_int(ints, 3);
	for (int side = 0; side < 2; side++)
	{
		st->key[side] = palloc_array(AttrNumber, st->nkeys);
		st->ktyp[side] = palloc_array(Oid, st->nkeys);
	}
	st->key_values = palloc_array(Datum, st->nkeys);
	st->key_nulls = palloc_array(bool, st->nkeys);
	for (int k = 0; k < st->nkeys; k++, at += 4)
		for (int side = 0; side < 2; side++)
		{
			st->key[side][k] = (AttrNumber) list_nth_int(ints, at + side);
			st->ktyp[side][k] = (Oid) list_nth_int(ints, at + 2 + side);
		}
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
}

/* the tuple of a side of an output row, copied to the buffer (aligned, grown when a tuple is longer) the slot reads it from */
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

static TupleTableSlot *
join_project(AggJoin *st, const SiftJoinPair *pair)
{
	TupleTableSlot *out = st->css.ss.ss_ScanTupleSlot;
	TupleTableSlot *outer = st->probe_slot;

	if (outer == NULL)
	{
		load_side(st->cx, st->oslot, &st->pbuf, &st->pcap, pair->probe, pair->plen);
		outer = st->oslot;
	}
	if (pair->build != NULL)
		load_side(st->cx, st->islot, &st->bbuf, &st->bcap, pair->build, pair->blen);
	ExecClearTuple(out);
	for (int i = 0; i < st->nout; i++)
	{
		TupleTableSlot *side = st->inner[i] ? st->islot : outer;

		if (st->inner[i] && pair->build == NULL)
		{
			out->tts_isnull[i] = true;
			out->tts_values[i] = (Datum) 0;
		}
		else
			out->tts_values[i] = slot_getattr(side, st->resno[i], &out->tts_isnull[i]);
	}
	return ExecStoreVirtualTuple(out);
}

/* the key of the tuple in the slot as bytes: true when a column of it is NULL, which no key equals */
static bool
key_of(AggJoin *st, TupleTableSlot *slot, int side)
{
	Datum		*d = st->key_values;
	bool		*n = st->key_nulls;
	bool		any_null = false;

	for (int k = 0; k < st->nkeys; k++)
	{
		d[k] = slot_getattr(slot, st->key[side][k], &n[k]);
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

/* the tuple of the child as a row of the join: the build side into the table, the probe side positioned for one cursor; the key and the copy of the tuple die with the row, what the join allocates (the files of its partitions) lives with the join */
static void
take_row(AggJoin *st, TupleTableSlot *slot, bool build)
{
	MemoryContext old = MemoryContextSwitchTo(st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
	bool		free_mt;
	const bool	key_null = key_of(st, slot, build ? 1 : 0);
	MinimalTuple mt = ExecFetchSlotMinimalTuple(slot, &free_mt);

	MemoryContextSwitchTo(st->cx);
	if (build)
		sift_gjoin_build(st->gj, st->kb.buf, st->kb.len, key_null, mt, mt->t_len);
	else
		sift_gjoin_probe(st->gj, st->kb.buf, st->kb.len, key_null, mt, mt->t_len);
	MemoryContextSwitchTo(old);
	if (build)
		ResetExprContext(st->css.ss.ps.ps_ExprContext);
}

static void
join_start(AggJoin *st, EState *estate)
{
	TupleTableSlot *slot = NULL;

	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg join");
	sift_dkey_init(&st->kb, st->cx);
	st->gj = sift_gjoin_create(st->cx, st->type, sift_hash_budget(), st->est_build_bytes);
	for (slot = ExecProcNode(st->ips); !TupIsNull(slot); slot = ExecProcNode(st->ips))
	{
		CHECK_FOR_INTERRUPTS();
		take_row(st, slot, true);
	}
	sift_gjoin_build_done(st->gj);
	st->started = true;
}

static void
join_probe_done(AggJoin *st)
{
	st->stats = *sift_gjoin_stats(st->gj);
	sift_gjoin_free(st->gj);
	st->gj = NULL;
	sift_dkey_free(&st->kb);
	st->probed = true;
}

static TupleTableSlot *
join_next(ScanState *ss)
{
	AggJoin	   *st = (AggJoin *) ss;
	SiftJoinPair pair;

	if (!st->started)
		join_start(st, ss->ps.state);
	while (!st->probe_read)
	{
		if (sift_gjoin_probe_next(st->gj, &pair))
			return join_project(st, &pair);
		ResetExprContext(ss->ps.ps_ExprContext);
		st->probe_slot = ExecProcNode(st->ops);
		if (TupIsNull(st->probe_slot))
		{
			st->probe_slot = NULL;
			st->probe_read = true;
			break;
		}
		CHECK_FOR_INTERRUPTS();
		take_row(st, st->probe_slot, false);
	}
	if (!st->probed)
	{
		if (sift_gjoin_next(st->gj, &pair))
			return join_project(st, &pair);
		join_probe_done(st);
	}
	return NULL;
}

static bool
join_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
join_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, join_next, join_recheck);
}

static void
join_reset(AggJoin *st)
{
	if (st->gj != NULL)
		sift_gjoin_free(st->gj);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->probe_slot = NULL;
	ExecClearTuple(st->oslot);
	ExecClearTuple(st->islot);
	ResetExprContext(st->css.ss.ps.ps_ExprContext);
	st->gj = NULL;
	st->cx = NULL;
	st->pbuf = st->bbuf = NULL;
	st->pcap = st->bcap = 0;
	st->started = st->probe_read = st->probed = false;
}

static void
join_end(CustomScanState *node)
{
	AggJoin	   *st = (AggJoin *) node;

	join_reset(st);
	ExecDropSingleTupleTableSlot(st->oslot);
	ExecDropSingleTupleTableSlot(st->islot);
	ExecEndNode(st->ops);
	ExecEndNode(st->ips);
}

/* a scan again runs the join again over children that are scanned again: the rows are given as they are made and are not kept */
static void
join_rescan(CustomScanState *node)
{
	join_reset((AggJoin *) node);
	sift_cscan_rescan(node);
}

static void
join_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	AggJoin	   *st = (AggJoin *) node;
	static const char *const names[] = {"Inner", "Left", "Semi", "Anti"};

	ExplainPropertyText("Join Type", names[st->type], es);
	if (st->started)
	{
		const SiftGraceStats *gs = st->gj != NULL ? sift_gjoin_stats(st->gj) : &st->stats;

		sift_agg_explain_count(es, "Build Rows", (int64) gs->build_rows);
		sift_agg_explain_count(es, "Probe Rows", (int64) gs->probe_rows);
		sift_agg_explain_count(es, "Hash Partitions", (int64) gs->partitions);
		ExplainPropertyUInteger("Spill Bytes", "bytes", gs->spilled_bytes, es);
		ExplainPropertyUInteger("Peak Memory", "bytes", gs->peak_bytes, es);
	}
}

static const CustomExecMethods join_exec_methods = {
	.CustomName = "Sift Hash Join",
	.BeginCustomScan = join_begin,
	.ExecCustomScan = join_exec,
	.EndCustomScan = join_end,
	.ReScanCustomScan = join_rescan,
	.ExplainCustomScan = join_explain,
};

SIFT_CSCAN_CREATE_STATE(join_create_state, AggJoin, join_exec_methods, &TTSOpsVirtual)

const CustomScanMethods sift_agg_join_plan_methods = {"Sift Hash Join", join_create_state};
