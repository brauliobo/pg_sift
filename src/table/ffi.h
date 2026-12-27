#ifndef SIFT_TABLE_FFI_H
#define SIFT_TABLE_FFI_H

#include "postgres.h"
#include "nodes/pathnodes.h"
#include "access/genam.h"

/* the price of the rows of path (an index scan, an index-only scan, or the index of a bitmap), in cost units: rows fetched in the order the index gives them, whose
 * correlation with the table's order the index estimated */
typedef Cost (*SiftTblFetchPrice) (PlannerInfo *root, const IndexPath *path, double rows, double correlation);

/* The amcostestimate of the index's own access method, plus price of the rows the path fetches */
extern void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity,
									   double *correlation, double *pages, SiftTblFetchPrice price);

typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);

extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);

#endif
