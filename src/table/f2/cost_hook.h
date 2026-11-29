/*
 * table/f2/cost_hook.h - what the planner pays for the rows an index of a sift_table of Format 2.0 gives it. The rows are read from granules of columns, not from heap pages: an index scan or a
 * bitmap heap scan pays for fetching a row unless a bounded leading-key interval follows the table's key order. That interval pays for a lookup at the start and at
 * virtual block boundaries, and for decoding the projected cells of the intervening rows.
 * An index-only scan fetches no row and is not repriced.
 */
#ifndef SIFT_TBL_F2_COST_HOOK_H
#define SIFT_TBL_F2_COST_HOOK_H

#include "postgres.h"

#define SIFT_TBL_F2_FETCH_ROW_US		40.0	/* estimated microseconds for an independent fetch */
#define SIFT_TBL_F2_FETCH_ATTR_US	6.0	/* estimated microseconds per projected cell */
#define SIFT_TBL_COST_UNIT_US		10.0	/* microseconds one unit of the planner's cost stands for: a page read in sequence */

/* Called from sift_tbl_v2_init: the cost of the paths of a sift_table of Format 2.0 */
extern void sift_tbl_f2_cost_hook_init(void);

#endif							/* SIFT_TBL_F2_COST_HOOK_H */
