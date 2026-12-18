/*
 * agg/plan/cte_scan.h - private declarations for CTE scan discovery shared between cte.c and cte_scan.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_SCAN_H
#define SIFT_AGG_PLAN_CTE_SCAN_H

#include "nodes/parsenodes.h"
#include "utils/hsearch.h"

#include "agg/plan/cte_join_order.h"

#define CTE_MAX_NESTED_COPIES 8

typedef struct CteKey
{
	const Query *owner;
	const CommonTableExpr *cte;
} CteKey;

typedef struct CteName
{
	const Query *owner;
	char		name[NAMEDATALEN];
} CteName;

typedef struct CteRead
{
	CteKey		key;
	bool		scannable;
	bool		mat_agg_producer;
	bool		inlined;
	int			copies;
	int			expanded_copies;
	HTAB	   *body_copy_index;
	List	   *body_copies;
	bool		raises_below;
	bool		raises;
	List	   *deps;
} CteRead;

typedef struct CteCopies
{
	CteRead	   *read;
	int			copies;
} CteCopies;

typedef struct RelRead
{
	Oid			oid;
	bool		scannable;
} RelRead;

typedef struct ScanMemo
{
	HTAB	   *ctes;
	HTAB	   *rels;
	HTAB	   *names;
	List	   *with_queries;
} ScanMemo;

typedef struct CteWalk
{
	Query	   *top;
	ScanMemo   *memo;
	MemoryContext proof_cx;
	HTAB	   *folded_cache;
	List	   *safe_queries;
	List	   *hoist_reads;
	List	   *keep_materialized;
	List	   *fence_rtes;
	List	   *deferred_fence_rtes;
	bool		scope_dimensions;
	bool		plain_dimension;
	bool		scope_only;
	int			found;
	int			scope_keys;
	int			hoisted;
	bool		serial_append_needed, full_join_order_needed, union_collapsed, union_exact_bounded, materialized_agg;
	bool		share_lateral, materialized_lateral, lateral_share_eligible;
	List	   *shared_lateral_names;
	const SiftJoinOrigins *join_origins;
	List	   *union_raising_rels;
} CteWalk;

typedef struct ScanWalk
{
	ScanMemo   *memo;
	CteWalk    *rewrite;
	void		(*mark_cte)(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w);
	List	   *outer;
	bool		scannable;
	bool		mat_agg_producer;
	int			copies;
	CteRead    *body;
	bool		raises;
	List	   *deps;
	const List *hoist_quals;
	bool		skip_copies;
} ScanWalk;

typedef struct ScanDiscovery
{
	ScanMemo   *memo;
	bool		scannable;
	bool		has_cte;
} ScanDiscovery;

extern MemoryContext sift_cte_enter_proof_cx(CteWalk *w);
extern void sift_cte_move_readers(Query *q);
extern HTAB *sift_cte_scan_memo_table(const char *name, Size key, Size entry);
extern bool sift_cte_discover_scans(Node *n, ScanDiscovery *d);
extern bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w);
extern bool sift_cte_plan_has_repeated_lateral_work(const PlannedStmt *stmt, ScanMemo *memo);
extern bool sift_cte_lateral_share_eligible(const CommonTableExpr *cte, const Query *owner, const Query *top,
											const CteRead *read);
extern double sift_cte_tuplestore_cost(const PlannedStmt *stmt, const List *shared_names);

#endif							/* SIFT_AGG_PLAN_CTE_SCAN_H */
