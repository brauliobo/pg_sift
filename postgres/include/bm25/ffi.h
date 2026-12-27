#ifndef SIFT_BM25_FFI_H
#define SIFT_BM25_FFI_H
extern void (*const sift_vtbl_bm25_host[])(void);
extern void (*const sift_vtbl_bm25_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host_pg_testing[])(void);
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
#include "core/span.h"
extern text *sift_bm25_slot_doc(Relation heap, Relation index, IndexInfo *info, TupleTableSlot *slot, EState *estate);
extern text *sift_bm25_assemble_doc(Relation index, const Datum *values, const bool *isnull, MemoryContext cx);
typedef struct SiftDocKeys
{
	Relation	index;
	FmgrInfo	out[INDEX_MAX_KEYS];	/* the output function of a column that is no text or varchar; fn_oid InvalidOid for those */
	FmgrInfo	hash[INDEX_MAX_KEYS];	/* UNIQUE: the extended hash of the column's type, fn_oid InvalidOid when it has none */
} SiftDocKeys;
extern void sift_bm25_doc_keys(Relation index, SiftDocKeys *keys, MemoryContext cx);
#define sift_bm25_keys_doc ((text *(*)(SiftDocKeys *keys, const Datum *values, const bool *isnull, MemoryContext cx)) sift_vtbl_bm25_host_pg[17])
#define SIFT_UNIQUE_TERM_BYTES 9
#define sift_bm25_unique_terms ((int (*)(SiftAnalyzer *an, const SiftTermFreq *terms, int nterms, uint64 key, uint32 *dl, SiftTermFreq **out)) sift_vtbl_bm25_host_pg[18])
#define SIFT_STRATEGY_KEY_EQUAL	3
extern IndexAmRoutine *sift_am_routine(int strategies, int support, bool multicol);
#define sift_ambuild ((IndexBuildResult *(*)(Relation heap, Relation index, struct IndexInfo *indexInfo)) sift_vtbl_bm25_host_pg[7])
#define sift_ambuildempty ((void (*)(Relation index)) sift_vtbl_bm25_host_pg[8])
#define sift_ambuildphasename ((char *(*)(int64 phase)) sift_vtbl_bm25_host_pg[9])
#define sift_aminsert ((bool (*)(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged, struct IndexInfo *indexInfo)) sift_vtbl_bm25_host_pg[14])
extern IndexBulkDeleteResult *sift_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
#define sift_amcostestimate ((void (*)(struct PlannerInfo *root, struct IndexPath *path, double loop_count, Cost *indexStartupCost, Cost *indexTotalCost, Selectivity *indexSelectivity, double *indexCorrelation, double *indexPages)) sift_vtbl_bm25_host_pg[10])
extern void sift_planner_init(void);	/* hooks + custom scan methods, from _PG_init */
#define sift_ambeginscan ((IndexScanDesc (*)(Relation index, int nkeys, int norderbys)) sift_vtbl_bm25_host_pg[6])
#define sift_amrescan ((void (*)(IndexScanDesc scan, ScanKey keys, int nkeys, ScanKey orderbys, int norderbys)) sift_vtbl_bm25_host_pg[15])
#define sift_amgetbitmap ((int64 (*)(IndexScanDesc scan, TIDBitmap *tbm)) sift_vtbl_bm25_host_pg[12])
#define sift_amgettuple ((bool (*)(IndexScanDesc scan, ScanDirection dir)) sift_vtbl_bm25_host_pg[13])
#define sift_amendscan ((void (*)(IndexScanDesc scan)) sift_vtbl_bm25_host_pg[11])
typedef enum SiftPushdown
{
	SIFT_PUSHDOWN_OFF,
	SIFT_PUSHDOWN_ON,			/* when the planner's estimate says it is cheaper */
	SIFT_PUSHDOWN_FORCE			/* whenever a bitmap path exists */
} SiftPushdown;
extern PGDLLIMPORT int sift_filter_pushdown;
extern void sift_pushdown_init(void);
extern PGDLLIMPORT const CustomPathMethods sift_fallback_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_fallback_plan_methods;
typedef struct DocCursor
{
	Tuplesortstate *sort;
	SiftKey		key;			/* of the doc last returned */
	uint16		dl;
	uint32		nterms;
	SiftTermFreq *terms;		/* point into the sorted doc, valid until the next call */
	uint32		maxterms;
	bool		any;
} DocCursor;
typedef struct DocText
{
	bool		snapshot;		/* a snapshot is pushed: the text of the docs of a batch may be out of line, and a worker has none */
	uint32		batch_left;		/* the docs the snapshot serves still */
	Relation	index;
	Relation	heap;
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	IndexFetchTableData *fetch;
	SiftAnalyzer *an;
	SiftDocKeys keys;
	BlockNumber nblocks;
	bool		settle;			/* a row missed waits for the writers of the table first, once (doctext_fetch) */
	MemoryContext wcx;
	SiftKey    *wkey;
	text	  **wtext;
	uint64	   *wukey;
	bool	   *whas_ukey;
	uint32		nwin;
	uint32		wpos;
	uint32		wmax;			/* the docs of the next window: it doubles while the texts of a window take less than half of what they may, and halves when they take more */
} DocText;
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
typedef bool (*SiftToastRead)(void *arg, uint8 *dst, int len);
typedef void (*SiftToastWrite)(void *arg, const uint8 *src, int len);
#define sift_toast_decode ((bool (*)(ToastCompressionId codec, int len, uint8 *history, uint8 *chunk, SiftToastRead read, void *input, SiftToastWrite write, void *output)) sift_vtbl_bm25_host[86])
#ifdef SIFT_TESTING
#define SIFT_FACET_STATS(X) \
	X(binds) X(chunks) X(dict_chunks) X(superblocks) X(opens) X(docs) X(terms) \
	X(ordered) X(consumed) X(order_mem_kb) X(order_disk_kb) X(peak_bytes) \
	X(f2_chunks) X(f2_sbs) X(partials) X(visits) X(comparisons) X(emitted) X(nulls) \
	X(sort_kb) X(handoff_bytes) X(partial_disk_kb) X(final_disk_kb)
typedef struct SiftFacetStats
{
#define FACET_FIELD(name) uint64 name;
	SIFT_FACET_STATS(FACET_FIELD)
#undef FACET_FIELD
} SiftFacetStats;
extern SiftFacetStats sift_facet_stats;
extern uint64 sift_facet_f2_hits;
extern uint64 sift_facet_f2_fallbacks;
#endif
typedef struct SiftFacetRecheck
{
	Relation	index;
	SiftVis		vis;
	IndexInfo  *iinfo;
	TupleTableSlot *slot;
	EState	   *estate;
} SiftFacetRecheck;
extern void sift_facet_recheck_begin(SiftFacetRecheck *r, Relation heap, Relation index, Snapshot snapshot, uint32 dir_version);
extern void sift_facet_recheck_end(SiftFacetRecheck *r);
typedef /* Rows of a table whose keys a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI) */
#define SIFT_SEMI_MAX_SET	65536
#define SIFT_KEYED_ROW_BYTES(nkeys)	(2 * (32 + (nkeys) * 9) + 2 * 8 + 64)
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
#define SIFT_EXPR_ATTR_PARAMS	5
#define SIFT_EXPR_SECURE		6
extern PGDLLIMPORT const CustomPathMethods sift_scan_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_count_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_scan_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_count_plan_methods;
extern Node *sift_create_scan_state(CustomScan *cscan);
extern int64 sift_attr_datum(Oid type, Datum d);
extern Datum sift_attr_to_datum(Oid type, int64 value);
extern bool sift_index_matches_key(IndexOptInfo *index, Node *expr);
extern bool sift_match_clause(Node *clause, IndexOptInfo *index, Expr **query);
#define sift_bm25_call_quiet ((bool (*)(Oid fid, List *args, const Query *in)) sift_vtbl_bm25_host_pg[16])
extern void sift_finish_plan(PlannedStmt *stmt, bool scans);
extern bool sift_bm25_scans_only(Path *path);
extern bool sift_is_score_expr(Node *expr, Index relid, bool *is_max);
extern bool rel_secured(PlannerInfo *root, RelOptInfo *rel);
extern uint64 sift_planner_epoch;
typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;
extern bool score_walker(Node *node, ScoreRefs *refs);
extern bool reads_score_of(Node *node, Index relid);
extern List *score_exprs(PlannerInfo *root, RelOptInfo *rel);
extern List *score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist);
extern double sift_dict_cost(IndexOptInfo *index, List *queries);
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
#define SCAN_OF(shared)	((ParallelTableScanDesc) ((char *) (shared) + BUFFERALIGN(sizeof(SiftBuildShared))))
typedef struct SiftBuildRanges
{
	ConditionVariable cv;
	int			gen;				/* the group of the plan, from 1 */
	bool		closed;				/* no more groups */
	int			nruns;
	struct
	{
		int			worker;
		int			id;
		SiftSpoolRef storage;
	}			run[MAX_MERGE_FANIN];
	SiftSpoolRef starts;
	int			nsegs;				/* a merge of segments (merge_ranges.c) has these, and no runs */
	SiftSegEntry seg[MAX_MERGE_FANIN];
	SiftScoreRef ref;				/* with the average length of the group's docs */
	int			nranges;
	SiftTermCut cut[MAX_RANGES - 1];	/* range i has the terms from cut i - 1 up to cut i */
	int			next;				/* the next range to take */
	int			writers;			/* the workers that write ranges: the first ones, as many as the memory of the others admits */
	bool		stream;			/* they send the ranges to the leader instead of spooling them */
	int			stream_done;
	Size		writer_mem;		/* what a range writer holds; the leader writes ranges too while its budget has it */
	bool		external_fst;
	bool		fst_claimed;
	bool		fst_finished;
	SiftSpoolRef fst;
	uint64		fst_estimate;
	struct
	{
		bool		fin;			/* written */
		bool		ent_read;
		SiftSpoolRef post;
		SiftSpoolRef ent;
		uint64		nterms;
#ifdef SIFT_TESTING
		uint64		worker_postings;
		Size		start_bytes;
#endif
	}			range[MAX_RANGES];
} SiftBuildRanges;
typedef struct SiftBuildShared
{
	SiftParCommon common;
	int			nparticipants;
	Size		budget;				/* per participant, inverted buffer and run processing */
	Size		scan_budget;		/* per participant, including scan scratch */
	Size		spool_offset;
	Size		queue_offset;
	Size		resident_budget;
	Size		unique_offset;
#ifdef SIFT_TESTING
	Size		part_live_offset;
	Size		parts_live;
#endif
	int		unique_partitions;
	int		unique_sources;
	int		unique_next;
	int		unique_done;
	SharedFileSet fileset;
	slock_t		mutex;				/* also guards the counters of ranges (the plan itself is read after gen) */
	double		reltuples;
	double		indexed;
	ConditionVariable scan_cv;
	int			nscanned;			/* workers that handed their runs over */
	int			peak_kb;			/* the most memory a participant allocated (SIFT_TESTING) */
	bool		f21;				/* Format 2.1 64-bit BM25 enabled for this build/merge */
	SiftBuildRanges ranges;
} SiftBuildShared;
typedef struct SiftBuildPart
{
	int			nruns;
	SiftSpoolRef runs;
} SiftBuildPart;
#define RANGE_QUEUE_BYTES (8 * 1024)
#define PHASE_SCAN		2
#define PHASE_SPILL		3
#define PHASE_MERGE		4
#define PHASE_WRITE		5
#ifdef SIFT_TESTING
#define mem_watch ((void (*)(MemoryContext cxt)) sift_vtbl_bm25_host_pg_testing[2])
struct SiftMemTracker;
#define mem_watch_tracker ((void (*)(struct SiftMemTracker *tracker)) sift_vtbl_bm25_host_pg_testing[3])
#define TEST_PHASE_GATE(phase)	sift_test_phase_wait(phase)
static inline bool
sift_test_merge_participant(void)
{
	return sift_test_fail_who == 0 || sift_test_fail_who == (IsParallelWorker() ? 2 : 1);
}
#else
#define TEST_PHASE_GATE(phase)	((void) 0)
#endif
extern SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *shared);
extern void spill(BuildState *bs);
#endif /* SIFT_BM25_FFI_H */
