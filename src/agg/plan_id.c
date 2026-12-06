#include "postgres.h"

#include "agg/engine.h"
#include "agg/first/node.h"
#include "agg/hybrid/int.h"
#include "agg/join/join.h"
#include "agg/join/push.h"
#include "agg/plan_id.h"
#include "agg/scope/scope.h"
#include "agg/sip_scan.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/win/window.h"
#include "core/store/ops.h"

bool
sift_is_agg_path(const CustomPath *cp)
{
	const CustomPathMethods *m = cp->methods;

	return m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods || m == &sift_agg_first_path_methods ||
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
