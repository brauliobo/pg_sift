/*
 * agg/col_scan.h - base-relation columnar scan (Sift Scan) over a format 2 sift_col index for queries with non-opfamily predicates (IS NOT DISTINCT FROM, COALESCE, ANY(array_col), ILIKE, etc.) that standard PostgreSQL IndexPaths cannot push down.
 */
#ifndef SIFT_AGG_COL_SCAN_H
#define SIFT_AGG_COL_SCAN_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

extern PGDLLIMPORT const CustomScanMethods sift_agg_col_scan_plan_methods;
extern const CustomPathMethods sift_agg_col_scan_path_methods;

extern void sift_agg_col_scan_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte);

#endif							/* SIFT_AGG_COL_SCAN_H */
