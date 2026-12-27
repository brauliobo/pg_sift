#ifndef SIFT_BM25_FFI_H
#define SIFT_BM25_FFI_H

#include "postgres.h"
#include "access/genam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "bm25/analyze/analyze.h"
#include "access/amapi.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/extensible.h"
#include "access/tableam.h"
#include "executor/executor.h"
#include "utils/tuplesort.h"
#include "bm25/wbuf.h"
#include "access/attnum.h"
#include "utils/snapshot.h"
#include "storage/sharedfileset.h"
#include "bm25/runs.h"
#include "core/test_phase.h"
#include "access/toast_compression.h"
#include "fmgr.h"
#include "utils/relcache.h"
#include "core/visibility/visibility.h"
#include "bm25/eval/int.h"

/*
 * The text the key columns of the index hold in values/isnull, in cx when it is built and not the column's own: the columns apart by
 * SIFT_FIELD_SEP, a NULL column an empty section. NULL for a row that has no document: every key column is NULL, unless the index is
 * UNIQUE NULLS NOT DISTINCT, whose NULL key is a key.
 */
extern text *sift_bm25_slot_doc(Relation heap, Relation index, IndexInfo *info, TupleTableSlot *slot, EState *estate);
extern text *sift_bm25_assemble_doc(Relation index, const Datum *values, const bool *isnull, MemoryContext cx);

/* The functions the docs of the index read their key columns with, looked up once in cx for the docs of a pass (sift_bm25_assemble_doc looks them up for each doc) */
typedef struct SiftDocKeys
{
	Relation	index;
	FmgrInfo	out[INDEX_MAX_KEYS];	/* the output function of a column that is no text or varchar; fn_oid InvalidOid for those */
	FmgrInfo	hash[INDEX_MAX_KEYS];	/* UNIQUE: the extended hash of the column's type, fn_oid InvalidOid when it has none */
} SiftDocKeys;

extern void sift_bm25_doc_keys(Relation index, SiftDocKeys *keys, MemoryContext cx);
extern text *sift_bm25_keys_doc(SiftDocKeys *keys, const Datum *values, const bool *isnull, MemoryContext cx);

#define SIFT_UNIQUE_TERM_BYTES 9

/*
 * The terms of a document with the term of its unique key added. A NUL byte is in no text, so no word is the key's term, and it does not count in
 * the document's length; but a length of 0 is no document (a live posting has one), so a text without a token has length 1 to have its key.
 * The result is valid until the next call.
 */
extern int	sift_bm25_unique_terms(SiftAnalyzer *an, const SiftTermFreq *terms, int nterms, uint64 key, uint32 *dl, SiftTermFreq **out);

/* The keys of the rows a UNIQUE index build has seen, to refuse a duplicate before anything is written */
typedef struct SiftUniqueBuild SiftUniqueBuild;

#define SIFT_STRATEGY_KEY_EQUAL	3

/* core/handler.c: the IndexAmRoutine the handlers start from; they set the callbacks */
extern IndexAmRoutine *sift_am_routine(int strategies, int support, bool multicol);

/* bm25/build/build.c */
extern IndexBuildResult *sift_ambuild(Relation heap, Relation index, struct IndexInfo *indexInfo);
extern void sift_ambuildempty(Relation index);
extern char *sift_ambuildphasename(int64 phase);

/* bm25/wbuf.c */
extern bool sift_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid,
						  Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged,
						  struct IndexInfo *indexInfo);

/* bm25/maint.c */
extern IndexBulkDeleteResult *sift_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
												IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);

/* bm25/planner/path.c */
extern void sift_amcostestimate(struct PlannerInfo *root, struct IndexPath *path, double loop_count,
								Cost *indexStartupCost, Cost *indexTotalCost,
								Selectivity *indexSelectivity, double *indexCorrelation,
								double *indexPages);
extern void sift_planner_init(void);	/* hooks + custom scan methods, from _PG_init */

/* bm25/amscan.c */
extern IndexScanDesc sift_ambeginscan(Relation index, int nkeys, int norderbys);
extern void sift_amrescan(IndexScanDesc scan, ScanKey keys, int nkeys,
						  ScanKey orderbys, int norderbys);
extern int64 sift_amgetbitmap(IndexScanDesc scan, TIDBitmap *tbm);
extern bool sift_amgettuple(IndexScanDesc scan, ScanDirection dir);
extern void sift_amendscan(IndexScanDesc scan);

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
	/* a table whose rows lie in an order of their own: the texts of the next docs read in that order (sift_doctext_prime), and handed out in the order of the docs */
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
/* kB: the most memory a CREATE INDEX of this backend allocated since the variable was last set (to 0) */
extern PGDLLIMPORT int sift_test_build_peak;
/* bytes of the text of a heap page the build holds (0 = by memory) */
extern PGDLLIMPORT int sift_test_page_text;
/* the nth merge of a CREATE INDEX (0 = none) is cancelled after a few terms: in the leader or a serial build (1), the workers (2), any (0) */
extern PGDLLIMPORT int sift_test_fail_merge;
extern PGDLLIMPORT int sift_test_fail_who;
/* ranges of terms the participants of the last parallel CREATE INDEX of this backend wrote (0 = none) */
extern PGDLLIMPORT int sift_test_range_pieces;
extern PGDLLIMPORT int sift_test_build_worker_postings;
#endif

typedef bool (*SiftToastRead)(void *arg, uint8 *dst, int len);
typedef void (*SiftToastWrite)(void *arg, const uint8 *src, int len);

extern bool sift_toast_decode(ToastCompressionId codec, int len, uint8 *history, uint8 *chunk,
							  SiftToastRead read, void *input, SiftToastWrite write, void *output);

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

/*
 * What a keyed scan (ORDER BY leading keys, score) holds for a row it keeps (the heap node, the KeyRow with its keys and null flags, twice for the
 * chunk sizes, the entry in the sorted array and the row of its filter) and for one it keeps only for a tie with the last key: the planner offers
 * the scan when the rows of a round fit work_mem, and the scan fails naming it when the ties or a longer round do not
 */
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

/* bm25/cscan/cscan.c: CreateCustomScanState callback */
extern Node *sift_create_scan_state(CustomScan *cscan);

/* An INCLUDE value of an integer-like type as the int64 a segment holds, and back to a Datum (bm25/attr.c) */
extern int64 sift_attr_datum(Oid type, Datum d);
extern Datum sift_attr_to_datum(Oid type, int64 value);

/* true if expr (a Var or an expression, RelabelTypes ignored) is the key of the sift index */
extern bool sift_index_matches_key(IndexOptInfo *index, Node *expr);

/*
 * Clause recognition shared by hooks, amcostestimate and support functions:
 * true if clause is `key @@> q` (or sift.match_idx(key, q, index)) where key
 * matches the index key and q is pseudo-constant; *query receives q.
 */
extern bool sift_match_clause(Node *clause, IndexOptInfo *index, Expr **query);

/*
 * The call of fid with args is sift.match (the @@> operator) or sift.match_idx of a constant index, of a constant query that parses under its analyzer to one with no regular
 * expression, or of NULL: it raises for no document; or sift.score or sift.max_score of the row of a table that the conditions of in (the query of the call) match,
 * which the BM25 scan of the table computes; elsewhere they raise for each row
 */
extern bool sift_bm25_call_quiet(Oid fid, List *args, const Query *in);

/* bm25/planner/post.c: the finished plan, node by node (scans: the ones of the planner hook too; a plan made without the hook only has the first kind of fix) */
extern void sift_finish_plan(PlannedStmt *stmt, bool scans);

/* Is the path a Sift BM25 Search or Score Scan, or an Append of them, projected or not? */
extern bool sift_bm25_scans_only(Path *path);

/* true if expr is sift.score(ctid) / sift.max_score(ctid) of rel relid */
extern bool sift_is_score_expr(Node *expr, Index relid, bool *is_max);

/* Do quals of a policy or a security barrier view sit on the rel (a partition or inheritance child carries its parent's in its restrictions)? */
extern bool rel_secured(PlannerInfo *root, RelOptInfo *rel);
extern uint64 sift_planner_epoch;

typedef struct ScoreRefs
{
	Index		relid;
	List	   *found;
} ScoreRefs;

/* bm25/planner/match.c */
extern bool score_walker(Node *node, ScoreRefs *refs);
extern bool reads_score_of(Node *node, Index relid);
extern List *score_exprs(PlannerInfo *root, RelOptInfo *rel);

/* bm25/planner/plan.c: tlist with each score expression of the scan of rel that it lacks added as a junk column (a copy when one is added) */
extern List *score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist);

/* bm25/planner/path.c */
extern double sift_dict_cost(IndexOptInfo *index, List *queries);

#endif	/* SIFT_BM25_FFI_H */
