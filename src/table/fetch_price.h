/*
 * table/fetch_price.h - the price of the rows an index of a sift_table fetches, added to the cost its access method estimates (table/fetch_price.c). Each format
 * says what a row costs it (table/f1/cost.c, table/f2/cost_hook.c); the index scan, the bitmap index scan and the parameterized scan of a nested loop carry it, so
 * no path is thrown away as dearer than one priced too cheaply against it.
 */
#ifndef SIFT_TBL_FETCH_PRICE_H
#define SIFT_TBL_FETCH_PRICE_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#define SIFT_TBL_COST_UNIT_US		10.0	/* microseconds one unit of the planner's cost stands for: a page read in sequence */

/* the price of the rows of path (an index scan, an index-only scan, or the index of a bitmap), in cost units: rows fetched in the order the index gives them, whose
 * correlation with the table's order the index estimated */
typedef Cost (*SiftTblFetchPrice) (PlannerInfo *root, const IndexPath *path, double rows, double correlation);

/* The amcostestimate of the index's own access method, plus price of the rows the path fetches */
extern void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity,
									   double *correlation, double *pages, SiftTblFetchPrice price);

#endif							/* SIFT_TBL_FETCH_PRICE_H */
