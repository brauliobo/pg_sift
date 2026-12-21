/*
 * col/f2/agg/proj/sort_plan_internal.h - internal types and helpers shared
 * between sort_plan.c and sort_plan_exec.c.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_SORT_PLAN_INTERNAL_H
#define SIFT_COL_F2_AGG_PROJ_SORT_PLAN_INTERNAL_H

#include "col/f2/agg/proj/sort_ios.h"
#include "col/f2/agg/proj/sort_plan.h"
#include "col/f2/agg/proj/ctx.h"
#include "core/limits.h"
#include "nodes/extensible.h"


#define SORT_LIMIT_GUESS		100		/* the rows a LIMIT whose value the plan does not know is costed for */
#define SORT_RESIDUAL_SEL_MIN	1e-6
#define SORT_LOOKUP_MAX_ROWS	10000	/* the most rows a statement with no ORDER BY and no LIMIT may expect for a projection to seek them: it hands out all of them */
#define SORT_RESIDUAL_MAX_ROWS	100000	/* the most rows a statement with quals no cell can judge may have vetted against the relation to fill its limit */

/* What the plan carries, in custom_private (sort_pack / sort_unpack) */
typedef struct SortSpec
{
	bool		table;			/* a sift_table; else a sift_col index */
	Oid			derivedoid;
	Oid			indexoid;
	bool		residual;		/* the statement has quals no cell can judge: every row is vetted against the relation */
	bool		ios;			/* every attribute the statement reads is in the cells of the projection: a row of a page the relation's visibility map says is all visible needs no fetch */
	bool		null_arg;		/* a parameter of a qual is NULL: its strict operator passes no row, and the scan reads none */
	int			limit;			/* the rows LIMIT and OFFSET ask for together: at execution -1 when there is no bound; in the plan the rows it is costed for */
	Node	   *limit_expr;
	Node	   *offset_expr;
	int			norder;
	int			order_att[SAGG_P_MAX];	/* of the order columns: the attribute of the relation the store reads, and of the table the sort reads */
	AttrNumber	heap_att[SAGG_P_MAX];
	Oid			sortop[SAGG_P_MAX];
	Oid			collid[SAGG_P_MAX];
	bool		desc[SAGG_P_MAX];
	bool		nulls_first[SAGG_P_MAX];
	bool		notnull[SAGG_P_MAX];
	int			nkeys;
	ScanKeyData *key;			/* of key_list, made when each scan begins */
	List	   *key_list;
	SortIosCols iosc;
	char		proj[SIFT_PROJ_NAME_LEN];
} SortSpec;


extern const CustomScanMethods sift_agg_proj_sort_plan_methods;
extern void sift_agg_proj_sort_keys(SortSpec *s, const List *keys, ExprContext *econtext);
extern bool sift_agg_proj_sort_on_table(const List *l);
extern bool sift_agg_proj_sort_is_ios(const List *l);
extern SortSpec * sift_agg_proj_sort_unpack(const List *l);
extern SiftAggProjQuery sift_agg_proj_sort_query(const SortSpec *s, const SiftF2Store *store, const SiftProjPred *preds);
extern Plan * sift_agg_proj_sort_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

#endif
