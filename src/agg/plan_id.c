#include "postgres.h"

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
#include "agg/sip_scan.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/win/window.h"
#include "core/catalog.h"
#include "core/store/ops.h"

bool
sift_is_agg_path(const CustomPath *cp)
{
	const CustomPathMethods *m = cp->methods;

	return m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods || m == &sift_agg_first_path_methods ||
		m == &sift_agg_batch_agg_path_methods ||
		m == &sift_agg_join_path_methods || m == &sift_agg_push_path_methods || m == &sift_agg_scope_path_methods || m == &sift_agg_sip_path_methods ||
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
	return cs->methods == &sift_agg_sip_plan_methods || sift_is_agg_scan_excl_join_filter(cs);
}

bool
sift_is_agg_scan(const CustomScan *cs)
{
	return cs->methods == &sift_hybrid_agg_plan_methods || sift_is_agg_family_scan(cs);
}

const char *
sift_agg_plan_arm(const CustomScan *cs)
{
	const CustomScanMethods *m = cs->methods;

	if (m == &sift_agg_plan_methods || m == &sift_agg_stream_plan_methods)
		return "single";
	if (m == &sift_agg_ordered_plan_methods || m == &sift_agg_topn_plan_methods)
		return "topn";
	if (m == &sift_agg_two_plan_methods)
		return "two";
	return NULL;
}

bool
sift_agg_plan_top_arm_used(const Plan *p, const char *arm)
{
	List	   *kids = NIL;

	if (p == NULL)
		return false;
	if (IsA(p, CustomScan))
	{
		const char *got = sift_agg_plan_arm((const CustomScan *) p);

		if (got != NULL && strcmp(got, arm) == 0)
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

bool
sift_agg_plan_uses_derived(const Plan *plan, Oid am)
{
	const CustomScan *scan;

	if (!OidIsValid(am) || !IsA(plan, CustomScan))
		return false;
	scan = (const CustomScan *) plan;
	if (am == sift_catalog()->proj_am)
		return sift_agg_proj_sort_uses_derived(scan);
	if (am == sift_catalog()->scope_am && sift_is_scope_scan(scan))
		foreach_ptr(List, scope, (List *) linitial(scan->custom_private))
			if (OidIsValid(sift_agg_scope_spec_unpack(scope)->summary_oid))
				return true;
	if (sift_has_agg_spec(scan))
	{
		const SiftAggSpec *spec = sift_agg_spec_unpack(scan->custom_private, NULL);

		if (am == sift_catalog()->preagg_am)
			return OidIsValid(spec->derived_preagg) || OidIsValid(spec->derived_list_preagg);
		if (am == sift_catalog()->scope_am)
			return spec->route != NULL && OidIsValid(spec->route->summary_oid);
	}
	return false;
}

bool
sift_agg_plan_uses_derived_oid(const Plan *plan, Oid indexoid)
{
	const CustomScan *scan;

	if (!OidIsValid(indexoid) || !IsA(plan, CustomScan))
		return false;
	scan = (const CustomScan *) plan;
	if (sift_is_scope_scan(scan))
		foreach_ptr(List, scope, (List *) linitial(scan->custom_private))
			if (sift_agg_scope_spec_unpack(scope)->summary_oid == indexoid)
				return true;
	if (sift_has_agg_spec(scan))
	{
		const SiftAggSpec *spec = sift_agg_spec_unpack(scan->custom_private, NULL);

		if (spec->derived_preagg == indexoid || spec->derived_list_preagg == indexoid)
			return true;
		if (spec->route != NULL && spec->route->summary_oid == indexoid)
			return true;
	}
	return false;
}
