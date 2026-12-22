/*
 * agg/live.c - the upper-path hook and the node registration of the operators of Sift Aggregate (agg/live.h).
 */
#include "postgres.h"

#include "nodes/extensible.h"
#include "optimizer/optimizer.h"

#include "agg/agg.h"
#include "agg/engine.h"
#include "agg/cost/card.h"
#include "agg/first/node.h"
#include "agg/join/batch_agg.h"
#include "agg/live.h"
#include "agg/order/order.h"
#include "agg/scope/scope.h"
#include "agg/col_scan.h"
#include "agg/sip_scan.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/win/window.h"
#include "core/catalog.h"

void
sift_agg_live_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if (!sift_store_ops_any())
		return;
	sift_agg_topn_upper_paths(root, stage, input_rel, output_rel, extra);
	sift_agg_window_upper_paths(root, stage, input_rel, output_rel, extra);
	sift_agg_first_upper_paths(root, stage, input_rel, output_rel, extra);
	sift_agg_stream_upper_paths(root, stage, input_rel, output_rel, extra);
}

void
sift_agg_live_outer_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if (sift_store_ops_any() && sift_db_has_extension())
	{
		sift_agg_two_upper_paths(root, stage, input_rel, output_rel, extra);
		if (stage == UPPERREL_GROUP_AGG)
			sift_agg_batch_agg_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra);
	}
}

void
sift_agg_live_register(void)
{
	RegisterCustomScanMethods(&sift_agg_two_plan_methods);
	RegisterCustomScanMethods(&sift_agg_topn_plan_methods);
	RegisterCustomScanMethods(&sift_agg_window_plan_methods);
	RegisterCustomScanMethods(&sift_agg_first_plan_methods);
	RegisterCustomScanMethods(&sift_agg_stream_plan_methods);
	RegisterCustomScanMethods(&sift_agg_sip_plan_methods);
	RegisterCustomScanMethods(&sift_agg_col_scan_plan_methods);
	RegisterCustomScanMethods(&sift_agg_rank_plan_methods);
	RegisterCustomScanMethods(&sift_agg_scope_scan_methods);
}
