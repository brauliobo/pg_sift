/* check-memory: allow-allocs statement/planner/scan leaf primitives only */
#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/planmain.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"

#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/join/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/ffi.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"

typedef struct PruneLevel
{
	const PartitionedRelPruneInfo *pi;
	PartitionKey key;
	PartitionDesc desc;
	List *steps;
	PartitionPruneContext cx;
	bool reinit_exprs;
} PruneLevel;
typedef struct PruneKeepCx
{
	MemoryContext prune_cxt, scratch;
	Const *slot;
	Datum *values;
	bool *nulls;
	int n;
	Bitmapset *keep;
} PruneKeepCx;
static bool
is_elem_param(const Node *n)
{
	return IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXTERN && ((const Param *)n)->paramid == 0;
}
static bool
uses_elem_param(Node *n, void *ctx)
{
	return n && (is_elem_param(n) || expression_tree_walker(n, uses_elem_param, ctx));
}
static bool
exec_value_w(Node *n, void *ctx)
{
	return n && ((IsA(n, Param) && ((const Param *)n)->paramkind == PARAM_EXEC) || IsA(n, SubPlan) ||
				 expression_tree_walker(n, exec_value_w, ctx));
}
static Node *
elem_as_const(Node *n, Const *elem)
{
	return !n ? NULL : is_elem_param(n) ? (Node *)elem : expression_tree_mutator(n, elem_as_const, elem);
}
static bool
part_key_eq(PlannerInfo *root, RelOptInfo *parent, Node *e, Oid opno, Oid collid)
{
	for (int r = 1; r < root->simple_rel_array_size; r++)
	{
		RelOptInfo *rel = root->simple_rel_array[r];
		Node *x;
		if (!rel || !rel->part_scheme ||
			(rel != parent && !bms_equal(rel->top_parent_relids, parent->relids)))
			continue;
		x = rel == parent ? e : adjust_appendrel_attrs_multilevel(root, e, rel, parent);
		x = IsA(x, RelabelType) ? (Node *)((RelabelType *)x)->arg : x;
		for (int i = 0; i < rel->part_scheme->partnatts; i++)
			if (list_member(rel->partexprs[i], x) &&
				(!OidIsValid(rel->part_scheme->partcollation[i]) ||
				 rel->part_scheme->partcollation[i] == collid) &&
				get_op_opfamily_strategy(opno, rel->part_scheme->partopfamily[i]) ==
					(rel->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber
																		   : BTEqualStrategyNumber))
				return true;
	}
	return false;
}
static bool
init_step_exprs(PartitionPruneContext *cx, const PartitionPruneStepOp *op, PlanState *ps)
{
	ListCell *e = list_head(op->exprs);
	bool has_nc = false;
	for (int k = 0; k < cx->partnatts && e; k++)
	{
		if (bms_is_member(k, op->nullkeys))
			continue;
		if (!IsA(lfirst(e), Const))
		{
			cx->exprstates[PruneCxtStateIdx(cx->partnatts, op->step.step_id, k)] =
				ExecInitExpr(lfirst(e), ps);
			has_nc = true;
		}
		e = lnext(op->exprs, e);
	}
	return has_nc;
}
static void
match_level(PruneLevel *lv, int j, Bitmapset **keep, MemoryContext scratch)
{
	const PartitionedRelPruneInfo *pi = lv[j].pi;
	Bitmapset *parts = pi->present_parts;
	if (lv[j].desc)
	{
		MemoryContext old = MemoryContextSwitchTo(scratch);
		parts = get_matching_partitions(&lv[j].cx, lv[j].steps);
		MemoryContextSwitchTo(old);
	}
	for (int i = -1; (i = bms_next_member(parts, i)) >= 0;)
		if (pi->subplan_map[i] >= 0)
			*keep = bms_add_member(*keep, pi->subplan_map[i]);
		else if (pi->subpart_map[i] >= 0)
			match_level(lv, pi->subpart_map[i], keep, scratch);
}

extern List *sift_prune_paths(PlannerInfo *root, RelOptInfo *parent, List *leaves, List **subpaths,
							  List **ordered);
List *
sift_prune_paths(PlannerInfo *root, RelOptInfo *parent, List *leaves, List **subpaths, List **ordered)
{

	List *quals = extract_actual_clauses(parent->baserestrictinfo, false);
	if (!enable_partition_pruning || !quals)
		return NIL;
	SIFT_LINEAR_WALK(leaf_w, list_length(leaves));
	foreach_ptr(RelOptInfo, leaf, leaves)
	{
		Path *path = makeNode(Path);
		SIFT_WALK_STEP(leaf_w);
		path->parent = leaf;
		*subpaths = lappend(*subpaths, path);
	}
	*ordered = sift_agg_quals_in_order(root, parent->baserestrictinfo);
	return quals;
}

extern List *sift_prune_rewrite(PlannerInfo *root, RelOptInfo *parent, List *quals, int idx, List *clauses,
								Expr **array);
List *
sift_prune_rewrite(PlannerInfo *root, RelOptInfo *parent, List *quals, int idx, List *clauses, Expr **array)
{

	Expr *cl = list_nth(quals, (int)idx);
	const ScalarArrayOpExpr *sa = IsA(cl, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *)cl : NULL;
	Expr *arr = sa ? lsecond(sa->args) : NULL;
	if (*array == NULL && arr && sa->useOr && !IsA(arr, Const) && !IsA(arr, ArrayExpr) &&
		!contain_var_clause((Node *)arr) && !contain_volatile_functions((Node *)arr) &&
		!exec_value_w((Node *)arr, NULL) &&
		part_key_eq(root, parent, linitial(sa->args), sa->opno, sa->inputcollid))
	{
		Param *p = makeNode(Param);
		*p = (Param){.xpr.type = T_Param,
					 .paramkind = PARAM_EXTERN,
					 .paramid = 0,
					 .paramtype = get_element_type(getBaseType(exprType((Node *)arr))),
					 .paramtypmod = -1,
					 .paramcollid = exprCollation((Node *)arr),
					 .location = -1};
		*array = arr;
		cl = make_opclause(sa->opno, BOOLOID, false, linitial(sa->args), (Expr *)p, InvalidOid,
						   sa->inputcollid);
	}
	return lappend(clauses, cl);
}

extern PartitionPruneInfo *sift_prune_make(PlannerInfo *root, RelOptInfo *parent, List *paths, List *quals,
										   int *count);
PartitionPruneInfo *
sift_prune_make(PlannerInfo *root, RelOptInfo *parent, List *paths, List *quals, int *count)
{
	PartitionPruneInfo *pr = sift_make_partition_pruneinfo(root, parent, paths, quals);
	*count = pr ? list_length(pr->prune_infos) : 0;
	return pr;
}

extern List *sift_prune_relations(PlannerInfo *root, PartitionPruneInfo *pr, int idx, List *rels,
								  bool *uses_array, bool *initial);
List *
sift_prune_relations(PlannerInfo *root, PartitionPruneInfo *pr, int idx, List *rels, bool *uses_array,
					 bool *initial)
{

	List *pi_list = (List *)list_nth(pr->prune_infos, (int)idx);
	SIFT_LINEAR_WALK(pi_w, list_length(pi_list));

	foreach_node(PartitionedRelPruneInfo, pi, pi_list)
	{
		SIFT_WALK_STEP(pi_w);
		fix_opfuncids((Node *)pi->initial_pruning_steps);
		rels = lappend_oid(rels, planner_rt_fetch(pi->rtindex, (PlannerInfo *)root)->relid);
		*uses_array |= uses_elem_param((Node *)pi->initial_pruning_steps, NULL);
		*initial |= (pi->initial_pruning_steps != NIL);
	}
	return rels;
}

extern bool sift_prune_literal(Node *node);
bool
sift_prune_literal(Node *node)
{
	return IsA(node, Const) || IsA(node, Param);
}

extern PruneKeepCx *sift_prune_begin(PartitionPruneInfo *pr, Expr *array, PlanState *ps, int *groups,
									 int *length);
PruneKeepCx *
sift_prune_begin(PartitionPruneInfo *pr, Expr *array, PlanState *ps, int *groups, int *length)
{

	MemoryContext pcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift part prune"),
				  sc = AllocSetContextCreate(pcxt, "sift part prune step", ALLOCSET_SMALL_SIZES),
				  old = MemoryContextSwitchTo(pcxt);
	PruneKeepCx *kc = palloc0(sizeof(PruneKeepCx));
	kc->prune_cxt = pcxt;
	kc->scratch = sc;
	if (array != NULL)
	{
		bool isnull;
		Datum d = ExecEvalExprSwitchContext(ExecInitExpr(array, ps), ps->ps_ExprContext, &isnull);
		if (!isnull)
		{
			ArrayType *arr = DatumGetArrayTypePCopy(d);
			Oid et = ARR_ELEMTYPE(arr);
			int16 len;
			bool byval;
			char align;
			get_typlenbyvalalign(et, &len, &byval, &align);
			deconstruct_array(arr, et, len, byval, align, &kc->values, &kc->nulls, &kc->n);
			kc->slot = makeConst(et, -1, exprCollation((Node *)array), len, 0, true, byval);
		}
	}
	kc->keep = bms_copy(pr->other_subplans);
	*groups = list_length(pr->prune_infos);
	*length = kc->n;
	MemoryContextSwitchTo(old);
	return kc;
}

extern PruneLevel *sift_prune_levels(PruneKeepCx *kc, PartitionPruneInfo *pr, List *rels, PlanState *ps,
									 int group, int *offset, int *count, int *kept);
PruneLevel *
sift_prune_levels(PruneKeepCx *kc, PartitionPruneInfo *pr, List *rels, PlanState *ps, int group, int *offset,
				  int *count, int *kept)
{

	MemoryContext old = MemoryContextSwitchTo(kc->prune_cxt);
	List *levels = list_nth(pr->prune_infos, (int)group);

	const int nlv = list_length(levels);
	PruneLevel *lv = palloc(nlv * sizeof(PruneLevel));
	int ri = (int)*offset;
	for (int j = 0; j < nlv; j++, ri++)
	{
		Relation r = table_open(list_nth_oid(rels, ri), AccessShareLock);
		const PartitionedRelPruneInfo *pi = list_nth(levels, j);
		PartitionDesc desc;
		if (!ps->state->es_partition_directory)
			ps->state->es_partition_directory = CreatePartitionDirectory(ps->state->es_query_cxt, false);
		desc = PartitionDirectoryLookup(ps->state->es_partition_directory, r);
		lv[j] = (PruneLevel){.pi = pi, .key = RelationGetPartitionKey(r)};
		if (pi->initial_pruning_steps != NIL && desc->nparts == pi->nparts &&
			memcmp(desc->oids, pi->relid_map, sizeof(Oid) * pi->nparts) == 0)
			lv[j].desc = desc;
		table_close(r, NoLock);
	}
	*offset = ri;
	*count = nlv;
	*kept = bms_num_members(kc->keep);
	MemoryContextSwitchTo(old);
	return lv;
}

extern void sift_prune_init(PruneKeepCx *kc, PruneLevel *levels, PlanState *ps, int idx, bool array);
void
sift_prune_init(PruneKeepCx *kc, PruneLevel *levels, PlanState *ps, int idx, bool array)
{

	PruneLevel *lv = &levels[idx];
	if (lv->desc)
	{
		MemoryContext old = MemoryContextSwitchTo(kc->prune_cxt);
		const int nn = list_length(lv->pi->initial_pruning_steps) * lv->key->partnatts;
		lv->steps = kc->slot == NULL ? lv->pi->initial_pruning_steps
									 : (List *)elem_as_const((Node *)lv->pi->initial_pruning_steps, kc->slot);
		lv->cx = (PartitionPruneContext){lv->key->strategy,
										 lv->key->partnatts,
										 lv->desc->nparts,
										 lv->desc->boundinfo,
										 lv->key->partcollation,
										 lv->key->partsupfunc,
										 palloc0(sizeof(FmgrInfo) * nn),
										 kc->prune_cxt,
										 ps,
										 ps->ps_ExprContext,
										 palloc0(sizeof(ExprState *) * nn)};
		lv->reinit_exprs = false;
		SIFT_LINEAR_WALK(step_w, list_length(lv->steps));
		foreach_ptr(PartitionPruneStep, step, lv->steps)
		{
			SIFT_WALK_STEP(step_w);
			if (IsA(step, PartitionPruneStepOp))
				lv->reinit_exprs |= init_step_exprs(&lv->cx, (PartitionPruneStepOp *)step, ps);
		}
		if (!array)
			lv->reinit_exprs = false;
		MemoryContextSwitchTo(old);
	}
}

extern bool sift_prune_prepare(PruneKeepCx *kc, PruneLevel *lv, PlanState *ps, int idx, int count);
bool
sift_prune_prepare(PruneKeepCx *kc, PruneLevel *lv, PlanState *ps, int idx, int count)
{
	if (kc->nulls[idx])
		return false;
	kc->slot->constisnull = false;
	kc->slot->constvalue = kc->values[(int)idx];
	for (int j = 0; j < (int)count; j++)
		if (lv[j].desc && lv[j].reinit_exprs)
		{
			SIFT_LINEAR_WALK(re_w, list_length(lv[j].steps));
			MemoryContext old = MemoryContextSwitchTo(kc->scratch);
			foreach_ptr(PartitionPruneStep, step, lv[j].steps)
			{
				SIFT_WALK_STEP(re_w);
				if (IsA(step, PartitionPruneStepOp))
					(void)init_step_exprs(&lv[j].cx, (PartitionPruneStepOp *)step, ps);
			}
			MemoryContextSwitchTo(old);
		}
	return true;
}

extern int sift_prune_match(PruneKeepCx *kc, PruneLevel *levels, PlanState *ps);
int
sift_prune_match(PruneKeepCx *kc, PruneLevel *levels, PlanState *ps)
{
	MemoryContext old = MemoryContextSwitchTo(kc->prune_cxt);
	match_level(levels, 0, &kc->keep, kc->scratch);
	MemoryContextSwitchTo(old);
	MemoryContextReset(kc->scratch);
	if (ps)
		ResetExprContext(ps->ps_ExprContext);
	return bms_num_members(kc->keep);
}

extern Bitmapset *sift_prune_end(PruneKeepCx *kc, bool success);
Bitmapset *
sift_prune_end(PruneKeepCx *kc, bool success)
{
	Bitmapset *result;
	result = success ? bms_copy(kc->keep) : NULL;
	MemoryContextDelete(kc->prune_cxt);
	return result;
}

extern bool sift_prune_startup(PartitionPruneInfo *pr);
bool
sift_prune_startup(PartitionPruneInfo *pr)
{
	foreach_ptr(List, levels, pr->prune_infos)
	{
		foreach_node(PartitionedRelPruneInfo, pi, levels)
		{
			if (pi->initial_pruning_steps != NIL)
				return true;
		}
	}
	return false;
}

extern bool sift_prune_share(PlannerInfo *root, PartitionPruneInfo *pr, Node *array, bool *equal,
							 double *length);
bool
sift_prune_share(PlannerInfo *root, PartitionPruneInfo *pr, Node *array, bool *equal, double *length)
{
	const List *pinfos = pr->prune_infos;
	bool has_s = false, eq = true;
	SIFT_LINEAR_WALK(lv_w, list_length(pinfos));
	foreach_ptr(List, levels, pinfos)
	{
		SIFT_LINEAR_WALK(pi_w, list_length(levels));
		SIFT_WALK_STEP(lv_w);
		foreach_node(PartitionedRelPruneInfo, pi, levels)
		{
			SIFT_WALK_STEP(pi_w);
			has_s |= (pi->initial_pruning_steps != NIL);
			{
				RelOptInfo *part = root->simple_rel_array[pi->rtindex];
				if (part == NULL)
					return false;
				const StrategyNumber eqs =
					part->part_scheme->strategy == PARTITION_STRATEGY_HASH
						? HTEqualStrategyNumber
						: BTEqualStrategyNumber;
				SIFT_LINEAR_WALK(st_w, list_length(pi->initial_pruning_steps));
				foreach_ptr(PartitionPruneStep, step, pi->initial_pruning_steps)
				{
					SIFT_WALK_STEP(st_w);
					if (IsA(step, PartitionPruneStepOp) &&
						((const PartitionPruneStepOp *)step)->opstrategy != eqs)
						eq = false;
				}
			}
		}
	}
	*equal = eq;
	*length = array ? estimate_array_length(root, array) : 1.0;
	return has_s;
}
