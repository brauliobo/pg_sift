#ifndef SIFT_BM25_FFI_H
#define SIFT_BM25_FFI_H
#include "postgres/callbacks/vtbl.h"
#include "postgres.h"
#include "access/genam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "bm25/query/query.h"
#include "access/amapi.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/extensible.h"
#include "access/tableam.h"
#include "executor/executor.h"
#include "utils/tuplesort.h"
#include "access/attnum.h"
#include "utils/snapshot.h"
#include "storage/sharedfileset.h"
#include "bm25/runs.h"
#include "core/span.h"
#include "access/toast_compression.h"
#include "fmgr.h"
#include "utils/relcache.h"
#define SIFT_UNIQUE_TERM_BYTES 9
extern IndexAmRoutine *sift_am_routine(int strategies, int support, bool multicol);
extern IndexBulkDeleteResult *sift_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern void sift_planner_init(void);	/* hooks + custom scan methods, from _PG_init */
typedef enum SiftPushdown
{
	SIFT_PUSHDOWN_OFF,
	SIFT_PUSHDOWN_ON,			/* when the planner's estimate says it is cheaper */
	SIFT_PUSHDOWN_FORCE			/* whenever a bitmap path exists */
} SiftPushdown;
extern PGDLLIMPORT int sift_filter_pushdown;
extern PGDLLIMPORT const CustomPathMethods sift_fallback_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_fallback_plan_methods;
#ifdef SIFT_TESTING
extern uint64 sift_semi_cache_hits;
#endif
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_build_peak;
extern PGDLLIMPORT int sift_test_page_text;
extern PGDLLIMPORT int sift_test_fail_merge;
extern PGDLLIMPORT int sift_test_fail_who;
extern PGDLLIMPORT int sift_test_range_pieces;
extern PGDLLIMPORT int sift_test_build_worker_postings;
#endif
typedef /* Rows of a table whose keys a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI) */
#define SIFT_SEMI_MAX_SET	65536
enum SiftScanMode
{
	SIFT_MODE_UNORDERED,		/* heap order, optional scores */
	SIFT_MODE_RANKED,			/* descending score, k hint; with leading sort keys, by them and then descending score */
	SIFT_MODE_COUNT				/* scanrelid 0, one row of counts */
} SiftScanMode;
typedef enum SiftPrivateField
{
	SIFT_PRIV_INDEX_OID,		/* Oid */
	SIFT_PRIV_MODE,				/* SiftScanMode */
	SIFT_PRIV_K,				/* int64 k hint, 0 = unbounded */
	SIFT_PRIV_HEAP_OID,			/* Oid of the scanned heap */
	SIFT_PRIV_GATE,				/* float8: matches from which the scan builds its filter bitmap child, 0 = from the start */
	SIFT_PRIV_GATE_TO,			/* float8: ... and up to which, infinity = to the end */
	SIFT_PRIV_LATE,				/* int32: rows the scan takes through its quals when it checks them on the rows it hands out (planner.c late_quals), the k hint then holds the hits they take; 0 = every candidate is checked */
	SIFT_PRIV_KEYOPS,			/* List of Const, three per leading sort key: its ordering operator, collation and NULLS FIRST (nil: ranked by score alone) */
	SIFT_PRIV_ATTR,				/* List of int8 Const, per test of an INCLUDE column the ranker applies: column, SiftAttrOp, value, n and the n values of a list (nil: none; planner_attr.c) */
	SIFT_PRIV_SEMI,				/* List, per small table that an inner join keys to an INCLUDE column: its Oid, the column's position, the attribute of the table's key and its own quals (planner_attr.c); nil: none */
	SIFT_PRIV_TIES,				/* int32: 1 = the scan's rows go to an incremental sort under a LIMIT of exactly the k hint rows (planner_ties.c), 0 otherwise */
	SIFT_PRIV_GROUP,			/* int32: 1 + the exec param of the floor the ranked scans under one MergeAppend share, 0 = none (planner_ties.c) */
	SIFT_NPRIV
} SiftPrivateField;
extern PGDLLIMPORT const CustomPathMethods sift_scan_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_count_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_scan_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_count_plan_methods;
extern Node *sift_create_scan_state(CustomScan *cscan);
extern int64 sift_attr_datum(Oid type, Datum d);
#define sift_bm25_call_quiet ((bool (*)(Oid fid, List *args, const Query *in)) sift_vtbl_bm25_host_pg[1])
typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;
#include "access/heapam.h"
#include "access/parallel.h"
#include "catalog/index.h"
#include "commands/progress.h"
#include "common/int.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "tcop/tcopprot.h"
#include "utils/backend_progress.h"
#include "utils/backend_status.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "core/scan_types.h"
#include "core/sift.h"
#include "storage/condition_variable.h"
#include "col/ffi.h"
typedef struct BuildState BuildState;
#define RANGE_QUEUE_BYTES (8 * 1024)
#define PHASE_SCAN		2
#define PHASE_SPILL		3
#define PHASE_MERGE		4
#define PHASE_WRITE		5
#ifdef SIFT_TESTING
#define mem_watch ((void (*)(MemoryContext cxt)) sift_vtbl_bm25_host_pg_testing[0])
struct SiftMemTracker;
#define mem_watch_tracker ((void (*)(struct SiftMemTracker *tracker)) sift_vtbl_bm25_host_pg_testing[1])
#define TEST_PHASE_GATE(phase)	sift_test_phase_wait(phase)
static inline bool
sift_test_merge_participant(void)
{
	return sift_test_fail_who == 0 || sift_test_fail_who == (IsParallelWorker() ? 2 : 1);
}
#else
#define TEST_PHASE_GATE(phase)	((void) 0)
#endif
extern void spill(BuildState *bs);
#endif /* SIFT_BM25_FFI_H */
