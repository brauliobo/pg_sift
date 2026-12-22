#include "postgres.h"

#include "utils/memutils.h"

#include "agg/engine.h"
#include "agg/first/node.h"
#include "agg/hybrid/int.h"
#include "agg/join/batch_agg.h"
#include "agg/join/join.h"
#include "agg/join/push.h"
#include "agg/order/order.h"
#include "agg/plan_id.h"
#include "agg/scope/scope.h"
#include "agg/scope/route.h"
#include "agg/col_scan.h"
#include "agg/sip_scan.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/win/window.h"
#include "core/catalog.h"
#include "core/memtrack.h"
#include "core/steps.h"
#include "core/store/ops.h"

bool
sift_is_agg_path(const CustomPath *cp)
{
	const CustomPathMethods *m = cp->methods;

	return m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods || m == &sift_agg_first_path_methods ||
		m == &sift_agg_batch_agg_path_methods ||
		m == &sift_agg_join_path_methods || m == &sift_agg_push_path_methods || m == &sift_agg_scope_path_methods ||
		m == &sift_agg_sip_path_methods || m == &sift_agg_col_scan_path_methods ||
		m == &sift_agg_stream_path_methods || m == &sift_agg_topn_path_methods || m == &sift_agg_two_path_methods || m == &sift_agg_window_path_methods;
}

bool
sift_is_scope_scan(const CustomScan *cs)
{
	if (cs->methods == &sift_agg_scope_scan_methods)
		return true;
	for (int i = 0; i < sift_store_ops_count(); i++)
	{
		const SiftScopeOps *scope = sift_store_ops_at(i)->scope;

		if (scope != NULL && cs->methods == scope->exec)
			return true;
	}
	return false;
}

bool
sift_has_agg_spec(const CustomScan *cs)
{
	return cs->methods == &sift_agg_plan_methods || cs->methods == &sift_agg_ordered_plan_methods;
}

bool
sift_is_agg_scan_excl_join_filter(const CustomScan *cs)
{
	const CustomScanMethods *m = cs->methods;

	return sift_has_agg_spec(cs) || m == &sift_agg_asof_plan_methods || m == &sift_agg_first_plan_methods ||
		m == &sift_agg_batch_agg_plan_methods ||
		m == &sift_agg_join_plan_methods || m == &sift_agg_push_plan_methods || m == &sift_agg_stream_plan_methods ||
		m == &sift_agg_topn_plan_methods || m == &sift_agg_two_plan_methods || m == &sift_agg_window_plan_methods || sift_is_scope_scan(cs);
}

bool
sift_is_agg_family_scan(const CustomScan *cs)
{
	return cs->methods == &sift_agg_sip_plan_methods || cs->methods == &sift_agg_col_scan_plan_methods ||
		sift_is_agg_scan_excl_join_filter(cs);
}

bool
sift_is_agg_scan(const CustomScan *cs)
{
	return cs->methods == &sift_hybrid_agg_plan_methods || sift_is_agg_family_scan(cs);
}

SiftAggPlanArm
sift_agg_plan_arm(const CustomScan *cs)
{
	const CustomScanMethods *m = cs->methods;

	if (m == &sift_agg_plan_methods || m == &sift_agg_stream_plan_methods)
		return SIFT_AGG_PLAN_ARM_SINGLE;
	if (m == &sift_agg_ordered_plan_methods || m == &sift_agg_topn_plan_methods)
		return SIFT_AGG_PLAN_ARM_TOPN;
	if (m == &sift_agg_two_plan_methods)
		return SIFT_AGG_PLAN_ARM_TWO_LEVEL;
	return SIFT_AGG_PLAN_ARM_NONE;
}

SiftAggPlanArm
sift_agg_plan_arm_from_name(const char *name)
{
	if (strcmp(name, SIFT_AGG_ARM_SINGLE) == 0)
		return SIFT_AGG_PLAN_ARM_SINGLE;
	if (strcmp(name, SIFT_AGG_ARM_TOPN) == 0)
		return SIFT_AGG_PLAN_ARM_TOPN;
	if (strcmp(name, SIFT_AGG_ARM_TWO_LEVEL) == 0)
		return SIFT_AGG_PLAN_ARM_TWO_LEVEL;
	return SIFT_AGG_PLAN_ARM_NONE;
}

bool
sift_agg_plan_top_arm_used(const Plan *p, SiftAggPlanArm arm)
{
	List	   *kids = NIL;

	if (p == NULL)
		return false;
	if (IsA(p, CustomScan))
	{
		if (sift_agg_plan_arm((const CustomScan *) p) == arm)
			return true;
		if (((const CustomScan *) p)->methods == &sift_agg_rank_plan_methods)
			return sift_agg_plan_top_arm_used(p->lefttree, arm);
		if (!sift_is_scope_scan((const CustomScan *) p))
			return false;
		kids = ((const CustomScan *) p)->custom_plans;
	}
	else
		switch (nodeTag(p))
		{
			case T_Agg:
			case T_Group:
			case T_Sort:
			case T_IncrementalSort:
			case T_Limit:
			case T_Result:
			case T_WindowAgg:
			case T_ProjectSet:
			case T_Unique:
			case T_Material:
			case T_Gather:
			case T_GatherMerge:
				return sift_agg_plan_top_arm_used(p->lefttree, arm);
			case T_Append:
				kids = ((const Append *) p)->appendplans;
				break;
			case T_MergeAppend:
				kids = ((const MergeAppend *) p)->mergeplans;
				break;
			default:
				return false;
		}
	foreach_ptr(Plan, k, kids)
		if (sift_agg_plan_top_arm_used(k, arm))
			return true;
	return false;
}

static void
collect_derived_scan(const CustomScan *scan, MemoryContext out_cx, List **oids, List **ams)
{
	const SiftCatalog *cat = sift_catalog();
	MemoryContext scratch = CurrentMemoryContext;
	const Oid	proj_oid = sift_agg_proj_sort_derived_oid(scan);

	if (OidIsValid(proj_oid))
	{
		MemoryContextSwitchTo(out_cx);
		*oids = list_append_unique_oid(*oids, proj_oid);
		if (OidIsValid(cat->proj_am))
			*ams = list_append_unique_oid(*ams, cat->proj_am);
		MemoryContextSwitchTo(scratch);
	}
	if (sift_is_scope_scan(scan) && scan->custom_private != NIL)
	{
		const List *scopes = (const List *) linitial(scan->custom_private);

		SIFT_LINEAR_WALK(scope_w, list_length(scopes));
		foreach_ptr(List, scope, scopes)
		{
			const Oid	oid = sift_agg_scope_spec_unpack(scope)->summary_oid;

			SIFT_WALK_STEP(scope_w);
			if (OidIsValid(oid))
			{
				MemoryContextSwitchTo(out_cx);
				*oids = list_append_unique_oid(*oids, oid);
				if (OidIsValid(cat->scope_am))
					*ams = list_append_unique_oid(*ams, cat->scope_am);
				MemoryContextSwitchTo(scratch);
			}
		}
	}
	if (sift_has_agg_spec(scan))
	{
		const SiftAggSpec *spec = sift_agg_spec_unpack(scan->custom_private, NULL);
		const Oid	scope_oid = spec->route != NULL ? spec->route->summary_oid : InvalidOid;

		if (OidIsValid(spec->derived_preagg) || OidIsValid(spec->derived_list_preagg) || OidIsValid(scope_oid))
		{
			MemoryContextSwitchTo(out_cx);
			if (OidIsValid(spec->derived_preagg))
				*oids = list_append_unique_oid(*oids, spec->derived_preagg);
			if (OidIsValid(spec->derived_list_preagg))
				*oids = list_append_unique_oid(*oids, spec->derived_list_preagg);
			if ((OidIsValid(spec->derived_preagg) || OidIsValid(spec->derived_list_preagg)) &&
				OidIsValid(cat->preagg_am))
				*ams = list_append_unique_oid(*ams, cat->preagg_am);
			if (OidIsValid(scope_oid))
			{
				*oids = list_append_unique_oid(*oids, scope_oid);
				if (OidIsValid(cat->scope_am))
					*ams = list_append_unique_oid(*ams, cat->scope_am);
			}
			MemoryContextSwitchTo(scratch);
		}
	}
}

static void
collect_derived_node(const Plan *plan, const List *subplans, MemoryContext out_cx, MemoryContext scratch,
					 List **oids, List **ams)
{
	const List *kids = NIL;

	if (plan == NULL)
		return;
	if (IsA(plan, CustomScan))
	{
		MemoryContext old = MemoryContextSwitchTo(scratch);

		collect_derived_scan((const CustomScan *) plan, out_cx, oids, ams);
		MemoryContextSwitchTo(old);
		MemoryContextReset(scratch);
		kids = ((const CustomScan *) plan)->custom_plans;
	}
	else if (IsA(plan, SubqueryScan))
		collect_derived_node(((const SubqueryScan *) plan)->subplan, subplans, out_cx, scratch, oids, ams);
	else if (IsA(plan, Append))
		kids = ((const Append *) plan)->appendplans;
	else if (IsA(plan, MergeAppend))
		kids = ((const MergeAppend *) plan)->mergeplans;
	else if (IsA(plan, BitmapAnd))
		kids = ((const BitmapAnd *) plan)->bitmapplans;
	else if (IsA(plan, BitmapOr))
		kids = ((const BitmapOr *) plan)->bitmapplans;
	SIFT_LINEAR_WALK(kid_w, list_length(kids));
	foreach_ptr(Plan, k, kids)
	{
		SIFT_WALK_STEP(kid_w);
		collect_derived_node(k, subplans, out_cx, scratch, oids, ams);
	}
	SIFT_LINEAR_WALK(init_w, list_length(plan->initPlan));
	foreach_node(SubPlan, sp, plan->initPlan)
	{
		SIFT_WALK_STEP(init_w);
		collect_derived_node(list_nth(subplans, sp->plan_id - 1), subplans, out_cx, scratch, oids, ams);
	}
	collect_derived_node(plan->lefttree, subplans, out_cx, scratch, oids, ams);
	collect_derived_node(plan->righttree, subplans, out_cx, scratch, oids, ams);
}

void
sift_agg_stmt_collect_derived(const PlannedStmt *ps, List **oids, List **ams)
{
	MemoryContext out_cx = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(out_cx, "sift explain derived");

	PG_TRY();
	{
		collect_derived_node(ps->planTree, ps->subplans, out_cx, scratch, oids, ams);
		SIFT_LINEAR_WALK(sub_w, list_length(ps->subplans));
		foreach_ptr(Plan, sub, ps->subplans)
		{
			SIFT_WALK_STEP(sub_w);
			collect_derived_node(sub, ps->subplans, out_cx, scratch, oids, ams);
		}
	}
	PG_FINALLY();
	{
		MemoryContextDelete(scratch);
	}
	PG_END_TRY();
}
