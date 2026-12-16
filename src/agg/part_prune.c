/*
 * The partitions of a generic plan that the values of its parameters rule out. The planner gives the scan of a partitioned table PostgreSQL's pruning steps
 * (make_partition_pruneinfo, as for an Append); when the scan begins, get_matching_partitions runs the steps that need the values of the execution, and the scan
 * opens only the partitions they keep, so a generic plan locks the index of the partitions it reads, as a custom plan does.
 *
 * PostgreSQL's steps take `key = ANY (array)` of a constant array or of a list only. `key = ANY ($1)` is planned as `key = ` a template parameter, and the scan runs
 * the steps once for each element of the array the execution gives, with the element as the template's value: the partitions of the ANY are those of its elements.
 */
#include "postgres.h"

#include <math.h>

#include "access/stratnum.h"
#include "access/table.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/appendinfo.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"

#include "agg/ext.h"
#include "agg/part_prune.h"
#include "agg/plan/unnest.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "core/memtrack.h"
#include "core/steps.h"

/* the template parameter: no statement numbers a parameter 0 */
#define ELEM_PARAM	0

static bool
is_elem_param(const Node *n)
{
	return IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN && ((const Param *) n)->paramid == ELEM_PARAM;
}

static bool
uses_elem_param(Node *n, void *context)
{
	return n != NULL && (is_elem_param(n) || expression_tree_walker(n, uses_elem_param, context));
}

/* a value of the node's own execution: a parameter a sub-plan or an outer row sets, or a sub-plan, which a rescan may change after the scan has begun */
static bool
exec_value(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) || IsA(n, SubPlan) || expression_tree_walker(n, exec_value, context));
}

/* e is a column of the partition key of parent or of a partitioned table under it, opno the equality of that key and collid its collation (or the key has none) */
static bool
part_key_eq(PlannerInfo *root, RelOptInfo *parent, Node *e, Oid opno, Oid collid)
{
	for (int r = 1; r < root->simple_rel_array_size; r++)
	{
		RelOptInfo *rel = root->simple_rel_array[r];
		Node	   *x;

		if (rel == NULL || rel->part_scheme == NULL || (rel != parent && !bms_equal(rel->top_parent_relids, parent->relids)))
			continue;
		x = rel == parent ? e : adjust_appendrel_attrs_multilevel(root, e, rel, parent);
		x = IsA(x, RelabelType) ? (Node *) ((RelabelType *) x)->arg : x;
		for (int i = 0; i < rel->part_scheme->partnatts; i++)
			if (list_member(rel->partexprs[i], x) && (!OidIsValid(rel->part_scheme->partcollation[i]) || rel->part_scheme->partcollation[i] == collid) &&
				get_op_opfamily_strategy(opno, rel->part_scheme->partopfamily[i]) == (rel->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber))
				return true;
	}
	return false;
}

/* the quals with the first `key = ANY (array)` of a column of the partition key whose array the start of the execution gives (as PostgreSQL's initial pruning steps: no executor
 * parameter) as `key = ` the template parameter; *array is that array */
static List *
with_elem_param(PlannerInfo *root, RelOptInfo *parent, List *quals, Expr **array)
{
	List	   *out = NIL;

	foreach_ptr(Expr, q, quals)
	{
		const ScalarArrayOpExpr *sa = IsA(q, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) q : NULL;
		Expr	   *arr = sa != NULL ? lsecond(sa->args) : NULL;

		if (*array == NULL && arr != NULL && sa->useOr && !IsA(arr, Const) && !IsA(arr, ArrayExpr) && !contain_var_clause((Node *) arr) &&
			!contain_volatile_functions((Node *) arr) && !exec_value((Node *) arr, NULL) && part_key_eq(root, parent, linitial(sa->args), sa->opno, sa->inputcollid))
		{
			Param	   *p = makeNode(Param);

			p->paramkind = PARAM_EXTERN;
			p->paramid = ELEM_PARAM;
			p->paramtype = get_element_type(getBaseType(exprType((Node *) arr)));
			p->paramtypmod = -1;
			p->paramcollid = exprCollation((Node *) arr);
			p->location = -1;
			*array = arr;
			q = make_opclause(sa->opno, BOOLOID, false, linitial(sa->args), (Expr *) p, InvalidOid, sa->inputcollid);
		}
		out = lappend(out, q);
	}
	return out;
}

static bool
plan_prune_unit(PlannerInfo *root, RelOptInfo *parent, List *subpaths, List *quals,
				PartitionPruneInfo **prune_out, List **rels_out, Expr **array_out)
{
	Expr	   *array = NULL;
	List	   *q = with_elem_param(root, parent, quals, &array);
	PartitionPruneInfo *prune = sift_make_partition_pruneinfo(root, parent, subpaths, q);
	List	   *rels = NIL;
	Expr	   *used_array = NULL;
	bool		has_initial = false;

	if (prune == NULL)
		return false;
	{
		SIFT_LINEAR_WALK(inf_w, list_length(prune->prune_infos));

		foreach_ptr(List, levels, prune->prune_infos)
		{
			SIFT_LINEAR_WALK(lv_w, list_length(levels));

			SIFT_WALK_STEP(inf_w);
			foreach_node(PartitionedRelPruneInfo, pi, levels)
			{
				SIFT_WALK_STEP(lv_w);
				fix_opfuncids((Node *) pi->initial_pruning_steps);
				rels = lappend_oid(rels, planner_rt_fetch(pi->rtindex, root)->relid);
				if (uses_elem_param((Node *) pi->initial_pruning_steps, NULL))
					used_array = array;
				if (pi->initial_pruning_steps != NIL)
					has_initial = true;
			}
		}
	}
	*prune_out = prune;
	*rels_out = rels;
	*array_out = used_array;
	return has_initial;
}

void
sift_agg_part_prune_plan(PlannerInfo *root, RelOptInfo *parent, List *leaves, SiftAggSpec *spec)
{
	List	   *quals = extract_actual_clauses(parent->baserestrictinfo, false);
	List	   *subpaths = NIL;
	List	   *ordered;

	if (!enable_partition_pruning || quals == NIL)
		return;
	foreach_ptr(RelOptInfo, leaf, leaves)
	{
		Path	   *p = makeNode(Path);

		p->parent = leaf;
		subpaths = lappend(subpaths, p);
	}
	(void) plan_prune_unit(root, parent, subpaths, quals, &spec->prune, &spec->prune_rels, &spec->prune_array);
	ordered = sift_agg_quals_in_order(root, parent->baserestrictinfo);
	{
		SIFT_LINEAR_WALK(ord_w, list_length(ordered));

		foreach_node(RestrictInfo, ri, ordered)
		{
			NullTest   *guard = NULL;
			Expr	   *other;
			List	   *opt_quals;
			PartitionPruneInfo *opt_prune = NULL;
			List	   *opt_rels = NIL;
			Expr	   *opt_array = NULL;

			SIFT_WALK_STEP(ord_w);
			if (!ri->pseudoconstant && agg_planned_qual_may_raise(root, (Node *) ri->clause))
				break;
			other = sift_agg_qual_optional_param(ri->clause, &guard);
			if (other == NULL)
				continue;
			opt_quals = is_andclause(other) ? ((BoolExpr *) other)->args : list_make1(other);
			if (plan_prune_unit(root, parent, subpaths, opt_quals, &opt_prune, &opt_rels, &opt_array))
				spec->prune_opt = lappend(spec->prune_opt, list_make4(copyObject(guard), opt_prune, opt_rels, opt_array));
		}
	}
}

/* a partitioned table of the steps: its partitions, NULL when it has no step for the start of the execution or its partitions are no longer those of the plan */
typedef struct PruneLevel
{
	const PartitionedRelPruneInfo *pi;
	PartitionKey key;
	PartitionDesc desc;
	List	   *steps;
	PartitionPruneContext cx;
	bool		reinit_exprs;
} PruneLevel;

static PartitionDirectory
directory_of(EState *estate)
{
	if (estate->es_partition_directory == NULL)
		estate->es_partition_directory = CreatePartitionDirectory(estate->es_query_cxt, false);
	return estate->es_partition_directory;
}

static void
open_level(PruneLevel *l, const PartitionedRelPruneInfo *pi, Oid relid, EState *estate)
{
	Relation	rel = table_open(relid, AccessShareLock);
	PartitionDesc desc = PartitionDirectoryLookup(directory_of(estate), rel);

	*l = (PruneLevel) {.pi = pi,.key = RelationGetPartitionKey(rel)};
	if (pi->initial_pruning_steps != NIL && desc->nparts == pi->nparts && memcmp(desc->oids, pi->relid_map, sizeof(Oid) * pi->nparts) == 0)
		l->desc = desc;
	table_close(rel, NoLock);
}

static Node *
elem_as_const(Node *n, Const *elem)
{
	if (n == NULL)
		return NULL;
	if (is_elem_param(n))
		return (Node *) elem;
	return expression_tree_mutator(n, elem_as_const, elem);
}

static bool
init_step_exprs(PartitionPruneContext *cx, const PartitionPruneStepOp *op, PlanState *ps)
{
	ListCell   *e = list_head(op->exprs);
	bool		has_nonconst = false;

	for (int k = 0; k < cx->partnatts && e != NULL; k++)
	{
		if (bms_is_member(k, op->nullkeys))
			continue;
		if (!IsA(lfirst(e), Const))
		{
			cx->exprstates[PruneCxtStateIdx(cx->partnatts, op->step.step_id, k)] = ExecInitExpr(lfirst(e), ps);
			has_nonconst = true;
		}
		e = lnext(op->exprs, e);
	}
	return has_nonconst;
}

/* the steps of a level with the element as the template's value, and their context (InitPartitionPruneContext) */
static void
bind_level(PruneLevel *l, Const *elem, PlanState *ps, MemoryContext ppccontext)
{
	const int	n = list_length(l->pi->initial_pruning_steps) * l->key->partnatts;

	l->steps = elem == NULL ? l->pi->initial_pruning_steps : (List *) elem_as_const((Node *) l->pi->initial_pruning_steps, elem);
	l->cx = (PartitionPruneContext) {.strategy = l->key->strategy,.partnatts = l->key->partnatts,.nparts = l->desc->nparts,.boundinfo = l->desc->boundinfo,
		.partcollation = l->key->partcollation,.partsupfunc = l->key->partsupfunc,.stepcmpfuncs = palloc0(sizeof(FmgrInfo) * n),.ppccontext = ppccontext,
	.planstate = ps,.exprcontext = ps->ps_ExprContext,.exprstates = palloc0(sizeof(ExprState *) * n)};
	l->reinit_exprs = false;
	foreach_ptr(PartitionPruneStep, step, l->steps)
		if (IsA(step, PartitionPruneStepOp))
			l->reinit_exprs |= init_step_exprs(&l->cx, (PartitionPruneStepOp *) step, ps);
	if (elem == NULL)
		l->reinit_exprs = false;
}

/* the partitions of the scan one partitioned table keeps, and those of the partitioned tables under it (find_matching_subplans_recurse) */
static void
match_level(PruneLevel *lv, int j, Bitmapset **keep, MemoryContext scratch)
{
	const PartitionedRelPruneInfo *pi = lv[j].pi;
	Bitmapset  *parts;

	if (lv[j].desc != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(scratch);

		parts = get_matching_partitions(&lv[j].cx, lv[j].steps);
		MemoryContextSwitchTo(old);
	}
	else
		parts = pi->present_parts;
	for (int i = -1; (i = bms_next_member(parts, i)) >= 0;)
		if (pi->subplan_map[i] >= 0)
			*keep = bms_add_member(*keep, pi->subplan_map[i]);
		else if (pi->subpart_map[i] >= 0)
			match_level(lv, pi->subpart_map[i], keep, scratch);
}

/* the values of the template: the elements of the array the execution gives (none of a NULL array), and one mutable Const slot */
static void
elem_values(Expr *prune_array, PlanState *ps, Const **slot, Datum **values, bool **nulls, int *n)
{
	ExprState  *es;
	Datum		d;
	bool		isnull;
	ArrayType  *a;
	Oid			elemtype;
	int16		len;
	bool		byval;
	char		align;

	es = ExecInitExpr(prune_array, ps);
	d = ExecEvalExprSwitchContext(es, ps->ps_ExprContext, &isnull);
	if (isnull)
	{
		*slot = NULL;
		*values = NULL;
		*nulls = NULL;
		*n = 0;
		return;
	}
	a = DatumGetArrayTypePCopy(d);
	elemtype = ARR_ELEMTYPE(a);
	get_typlenbyvalalign(elemtype, &len, &byval, &align);
	deconstruct_array(a, elemtype, len, byval, align, values, nulls, n);
	*slot = makeConst(elemtype, -1, exprCollation((Node *) prune_array), len, (Datum) 0, true, byval);
}

/* a dimension of the join keeps the rows no fact row matches: they come out when the scan of a partition ends */
static bool
preserves_dims(const SiftAggExt *x)
{
	for (int d = 0; x != NULL && d < x->ndims; d++)
		if (sift_star_preserves_dim(x->dim[d].mode))
			return true;
	return false;
}

/*
 * the partitions the steps keep, in their order; when they keep none, the first one stays as the shape of the plan and the node opens no partition (its groups are those of no row), or
 * opens it when a join keeps dimension rows, whose quals then pass no fact row
 */
static void
keep_parts(SiftAggSpec *s, Bitmapset *keep)
{
	int			n = 0;

	s->parts_none = bms_is_empty(keep) && !preserves_dims(s->ext);
	if (bms_is_empty(keep))
		keep = bms_make_singleton(0);
	for (int k = -1; (k = bms_next_member(keep, k)) >= 0; n++)
	{
		s->part_index[n] = s->part_index[k];
		s->part_is_table[n] = s->part_is_table[k];
		memmove(&s->part_attno[n * s->part_ncols], &s->part_attno[k * s->part_ncols], s->part_ncols * sizeof(AttrNumber));
	}
	s->parts_removed = s->nparts - n;
	s->nparts = n;
}

/* the partitions of the scan one unit of steps keeps when it begins; false without steps to run */
static bool
part_prune_keep(const SiftAggSpec *spec, PlanState *ps, int eflags, Bitmapset **kept)
{
	MemoryContext prune_cxt,
				scratch,
				old;
	Const	   *slot = NULL;
	Datum	   *values = NULL;
	bool	   *nulls = NULL;
	int			n = 0;
	Bitmapset  *keep;
	ListCell   *rel;

	if (spec->prune == NULL || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) || ((eflags & EXEC_FLAG_EXPLAIN_ONLY) && spec->prune_array != NULL && !IsA(spec->prune_array, Const) && !IsA(spec->prune_array, Param)))
		return false;
	prune_cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift part prune");
	scratch = AllocSetContextCreate(prune_cxt, "sift part prune step", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(prune_cxt);
	if (spec->prune_array != NULL)
		elem_values(spec->prune_array, ps, &slot, &values, &nulls, &n);
	keep = bms_copy(spec->prune->other_subplans);
	rel = list_head(spec->prune_rels);
	foreach_ptr(List, levels, spec->prune->prune_infos)
	{
		const int	nlv = list_length(levels);
		PruneLevel *lv = palloc(nlv * sizeof(PruneLevel));

		for (int j = 0; j < nlv; j++, rel = lnext(spec->prune_rels, rel))
			open_level(&lv[j], list_nth(levels, j), lfirst_oid(rel), ps->state);
		if (bms_num_members(keep) >= spec->nparts)
			continue;
		for (int j = 0; j < nlv; j++)
			if (lv[j].desc != NULL)
				bind_level(&lv[j], spec->prune_array != NULL ? slot : NULL, ps, prune_cxt);
		if (spec->prune_array == NULL)
		{
			match_level(lv, 0, &keep, scratch);
			MemoryContextReset(scratch);
		}
		else if (slot != NULL)
		{
			for (int i = 0; i < n; i++)
			{
				CHECK_FOR_INTERRUPTS();
				if (nulls[i])
					continue;
				slot->constisnull = false;
				slot->constvalue = values[i];
				for (int j = 0; j < nlv; j++)
					if (lv[j].desc != NULL && lv[j].reinit_exprs)
					{
						MemoryContextSwitchTo(scratch);
						foreach_ptr(PartitionPruneStep, step, lv[j].steps)
							if (IsA(step, PartitionPruneStepOp))
								(void) init_step_exprs(&lv[j].cx, (PartitionPruneStepOp *) step, ps);
						MemoryContextSwitchTo(prune_cxt);
					}
				match_level(lv, 0, &keep, scratch);
				MemoryContextReset(scratch);
				ResetExprContext(ps->ps_ExprContext);
				if (bms_num_members(keep) >= spec->nparts)
					break;
			}
		}
	}
	MemoryContextSwitchTo(old);
	*kept = bms_copy(keep);
	MemoryContextDelete(prune_cxt);
	return true;
}

/* intersect the unconditional pruning steps with any optional-parameter steps whose guard evaluates to false */
static bool
part_prune_keep_all(const SiftAggSpec *spec, PlanState *ps, int eflags, Bitmapset **kept)
{
	Bitmapset  *keep = NULL;
	bool		ran = false;

	if ((spec->prune == NULL && spec->prune_opt == NIL) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC))
		return false;
	if (part_prune_keep(spec, ps, eflags, &keep))
		ran = true;
	{
		SIFT_LINEAR_WALK(opt_w, list_length(spec->prune_opt));

		foreach_ptr(List, opt, spec->prune_opt)
		{
			bool		guard = false;
			SiftAggSpec unit = {.nparts = spec->nparts,.prune = lsecond(opt),.prune_rels = lthird(opt),.prune_array = lfourth(opt)};
			Bitmapset  *opt_keep = NULL;

			SIFT_WALK_STEP(opt_w);
			if (ran && bms_is_empty(keep))
				break;
			if (!sift_agg_qual_eval_null_test(castNode(NullTest, linitial(opt)), ps->state->es_param_list_info, &guard) || guard)
				continue;
			if (part_prune_keep(&unit, ps, eflags, &opt_keep))
			{
				keep = ran ? bms_int_members(keep, opt_keep) : opt_keep;
				ran = true;
			}
		}
	}
	if (ran)
		*kept = keep;
	return ran;
}

void
sift_agg_part_prune_exec(SiftAggSpec *spec, PlanState *ps, int eflags)
{
	Bitmapset  *keep;

	if (part_prune_keep_all(spec, ps, eflags, &keep))
		keep_parts(spec, keep);
}

List *
sift_agg_part_prune_pack(const SiftAggSpec *spec)
{
	return spec->prune != NULL || spec->prune_opt != NIL ?
		list_make4(spec->prune, spec->prune_rels, spec->prune_array, spec->prune_opt) : NIL;
}

void
sift_agg_part_prune_unpack(List *packed, SiftAggSpec *spec)
{
	spec->prune = packed != NIL ? linitial(packed) : NULL;
	spec->prune_rels = packed != NIL ? lsecond(packed) : NIL;
	spec->prune_array = packed != NIL ? lthird(packed) : NULL;
	spec->prune_opt = list_length(packed) >= 4 ? lfourth(packed) : NIL;
}

bool
sift_agg_part_prune_packed(List *packed, int nparts, PlanState *ps, int eflags, Bitmapset **kept)
{
	SiftAggSpec spec = {.nparts = nparts};

	sift_agg_part_prune_unpack(packed, &spec);
	return part_prune_keep_all(&spec, ps, eflags, kept);
}

bool
sift_agg_part_prune_at_start(const SiftAggSpec *spec)
{
	if (spec->prune == NULL)
		return false;
	foreach_ptr(List, levels, spec->prune->prune_infos)
		foreach_node(PartitionedRelPruneInfo, pi, levels)
			if (pi->initial_pruning_steps != NIL)
				return true;
	return false;
}

/* does every step of the partitioned table rel compare its key for equality, so that one value keeps one partition? */
static bool
steps_equal(const RelOptInfo *rel, const List *steps)
{
	const StrategyNumber eq = rel->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber;

	foreach_ptr(PartitionPruneStep, step, steps)
		if (IsA(step, PartitionPruneStepOp) && ((const PartitionPruneStepOp *) step)->opstrategy != eq)
			return false;
	return true;
}

double
sift_agg_part_prune_start_share(PlannerInfo *root, const SiftAggSpec *spec, int nparts)
{
	const double one = 1.0 / Max(nparts, 1);
	bool		equal = true;

	if (!sift_agg_part_prune_at_start(spec))
		return 1.0;
	foreach_ptr(List, levels, spec->prune->prune_infos)
		foreach_node(PartitionedRelPruneInfo, pi, levels)
			equal &= steps_equal(root->simple_rel_array[pi->rtindex], pi->initial_pruning_steps);
	if (!equal)
		return Max(DEFAULT_INEQ_SEL, one);
	return spec->prune_array == NULL ? one : 1.0 - pow(1.0 - one, Max(estimate_array_length(root, (Node *) spec->prune_array), 1));
}
