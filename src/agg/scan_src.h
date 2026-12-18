/*
 * agg/scan_src.h - a relation the node of Sift Aggregate reads, as it opened it: a sift_col index with the keys of its scan, or a sift_table (no index) with the quals its format made of the
 * statement's. A partitioned table has one for each live partition.
 */
#ifndef SIFT_AGG_SCAN_SRC_H
#define SIFT_AGG_SCAN_SRC_H

#include "postgres.h"

#include "access/relscan.h"
#include "access/skey.h"
#include "utils/snapshot.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"

#include "agg/rescan.h"
#include "core/store/ops.h"

struct SiftAggSpec;

typedef struct SiftAggScanSrc
{
	const struct SiftAggSpec *spec;	/* the plan as this relation reads it: a partition's batch quals name its own attributes */
	Relation	heap;
	Relation	index;			/* a sift_col index; NULL for a sift_table, which heap is */
	const struct SiftScopeRouter *router;
	ScanKey		keys;
	int			nkeys;
	IndexRuntimeKeyInfo *rtkeys;
	int			nrt;
	const SiftStoreOps *ops;	/* the format of the index, or of the sift_table */
	struct SiftStoreQuals *quals;	/* a sift_table: the keys and the predicates of its scan, made by its format */
	IndexFetchTableData *fetch;	/* a row Top-N: the winners of the source are fetched from its heap */
	TupleTableSlot *fetch_slot;
	SiftRowsKeep keep;			/* what the format keeps of a row Top-N from one run of the node to the next */
} SiftAggScanSrc;

/* Build a complete scan source for an already-opened index (index != NULL) or sift_table (index == NULL). */
static inline SiftAggScanSrc
sift_agg_scan_src_make(const struct SiftAggSpec *spec, Relation heap, Relation index, const SiftStoreOps *ops)
{
	Assert(spec != NULL && heap != NULL && ops != NULL);
	return (SiftAggScanSrc) {.spec = spec, .heap = heap, .index = index, .ops = ops};
}

/*
 * Where an executor starts to read a source, opened by sift_agg_source_open: a plan made before the index went out of service is refused with SQLSTATE 40001 and planned again without it
 * (core/quarantine/quarantine.h), the scan counts in pg_stat_user_indexes (an index) or pg_stat_user_tables (a sift_table), and a SERIALIZABLE transaction takes the read lock of the whole table the scan reads, which a writer of another transaction is told about
 */
extern void sift_agg_source_enter(Relation source, bool is_table, Snapshot snap);

/*
 * The conditions that choose the rows of a scan node: conds the plan's (its quals, the index conditions of an index scan, on the index columns with their rechecks and order of an
 * index-only scan), pred the predicate of a partial index (on the relation's attributes, varno 1). False for a node other than a sequential, index or index-only scan
 */
extern bool sift_agg_plan_scan_quals(const PlanState *ps, List **conds, List **pred);

#endif							/* SIFT_AGG_SCAN_SRC_H */
