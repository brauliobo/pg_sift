/*
 * table/fetch_price.c - the cost of an index of a sift_table with the rows it fetches (table/fetch_price.h)
 */
#include "postgres.h"

#include "access/amapi.h"
#include "optimizer/optimizer.h"

#include "table/fetch_price.h"

/* Before 19 the routine of an access method is a copy the caller owns; from 19 it is the one the server keeps */
static void
release_am_routine(const IndexAmRoutine *am)
{
#if PG_VERSION_NUM < 190000
	pfree((void *) am);
#endif
}

void
sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity,
						   double *correlation, double *pages, SiftTblFetchPrice price)
{
	IndexOptInfo *index = path->indexinfo;
	const IndexAmRoutine *am = GetIndexAmRoutineByAmId(index->relam, false);

	am->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, pages);
	*total += price(root, path, clamp_row_est(*selectivity * index->rel->tuples), *correlation);
	release_am_routine(am);
}
