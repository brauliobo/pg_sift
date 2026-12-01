/*
 * col/cluster.h - format-neutral zone clustering metrics for sift.col_clustering (col/cluster.c).
 */
#ifndef SIFT_COL_CLUSTER_H
#define SIFT_COL_CLUSTER_H

#include "postgres.h"

#include "funcapi.h"
#include "utils/rel.h"

#include "col/am.h"

typedef struct SiftClusterZone
{
	uint64		order;
	double		lo;
	double		hi;
} SiftClusterZone;

typedef struct SiftLeafClust
{
	int64		n;				/* units with a value and a usable zone */
	double		useful_pct;		/* NaN when the leaf has no unit */
	double		point;			/* units an equality touches, on average */
	double		range;
	double		ideal;
	double		depth;
	double		corr;
	bool		has_range;		/* point, range, ideal and depth are set */
	bool		has_corr;
	const char *verdict;
} SiftLeafClust;

/* Compute clustering metrics over za[0..n) plus nbad overflow/unzoned units. Sorts za in place by order. */
extern void sift_col_leaf_clustering(SiftClusterZone *za, int64 n, int64 nbad, double width, SiftLeafClust *o);

/* Append one row of sift.col_clustering to rsi->setResult. */
extern void sift_col_emit_clustering_row(ReturnSetInfo *rsi, Relation index, int c, const SiftColDef *def,
										 int64 units, const SiftLeafClust *lc, bool scored);

#endif							/* SIFT_COL_CLUSTER_H */
