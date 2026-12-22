/*
 * col/f2/f2.h - the sift_col access method on format major 2: a CREATE INDEX with format_major = 2 builds parts of 8192-row granules in a partitioned manifest (col/col_meta.h,
 * core/manifest.h), a row an INSERT writes is staged by the transaction and reaches the index as an L0 part or a slab batch (col/l0_stage.h), VACUUM deletes the dead TIDs through the
 * deletion vectors (col/delete.h) and compacts (col/compact.h), and a scan reads the parts, the slab and the pending deletes of every partition.
 *
 * The leaves of the index are those of format major 1 (col/am/rel.c: the columns, the shredded paths, the numeric, uuid and text images); what changes is where their values are kept.
 * A scan returns the TIDs of the rows whose stored values pass the quals; the heap tests the quals again only for the rows a leaf could not hold (and checks visibility for all).
 */
#ifndef SIFT_F2_H
#define SIFT_F2_H

#include "access/amapi.h"
#include "access/genam.h"
#include "access/relscan.h"
#include "commands/trigger.h"
#include "datatype/timestamp.h"
#include "nodes/tidbitmap.h"

#include "col/am.h"
#include "col/am/format_ops.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/meta.h"
#include "core/maint/sched.h"
#include "core/scan_types.h"
#include "col/f2/kll/kll.h"
#include "col/f2/l0/stage.h"
#include "col/f2/rowbuf/rowbuf.h"

StaticAssertDecl(SIFT_SCAN_TIME_COLS == SIFT_MANIFEST_TIME_COLS, "scan windows cover every manifest time column");

/* What a relation of format major 2 derives from its leaves, kept with the leaves (SiftColRel.f2) */
typedef struct SiftF2Rel
{
	int			ncols;
	SiftCellKind *kinds;
	uint8	   *hints;
	uint8	   *scales;
	uint16		key_cols[SIFT_KEY_ORDER_MAX];	/* the leaves of key_order, in order; none: the index is unkeyed and its rows are in the order of their TIDs */
	int			nkey;
	int16	   *parent;			/* per leaf the leaf of the lengths of the array it is an element of, -1: a leaf of the rows */
	bool	   *key_leaf;		/* per leaf: the leaf of a top-level key of a jsonb document (its chunks keep on which rows jsonb_exists(document, key) holds) */
	const char **key;			/* of such a leaf the key, not terminated (a pointer into the path of its definition), and its length */
	uint16	   *key_len;
	int16	   *key_attno;		/* and the attribute of the index it is a key of */
	bool		has_keys;
	bool		has_groups;
	int64		time_unit[SIFT_MANIFEST_TIME_COLS];	/* microseconds in one step of the time column: 1 for a timestamp, a day for a date; 0: no such time column */
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	/* MEM[MEM-COL-15]: SiftF2Rel 280 B; the 1 KB SiftF2KllCols is allocated only with the sketches option (-1028 B) */
	SiftF2KllCols *kll;			/* the columns of the kll groups of the sketches option, as leaves */
	SiftPartSpec spec;			/* spec.time_cols names the time columns */
} SiftF2Rel;

extern SiftF2Rel *sift_f2_rel(Relation index);
static inline bool
sift_f2_rel_has_embedded_preagg(Relation rel)
{
	return rel != NULL && rel->rd_rel->relkind == RELKIND_INDEX && sift_f2_rel(rel)->spec.preagg;
}
/* Clone declarations and schema metadata into cx. The caller owns the leaf layout. */
extern SiftPartSpec sift_part_spec_clone_options(const SiftPartSpec *src, MemoryContext cx);
extern const char *sift_f2_scope_key_order(Relation index, const SiftColRel *r);
/* The types of the member and of the key of a pair a summary is made of */
extern bool sift_f2s_pair_types(Oid member, Oid key);

/* The leaf of the key of the jsonb attribute attno that jsonb_exists(document, key) is answered from (-1: none keeps it) */
extern int	sift_f2_key_leaf(const SiftF2Rel *f, int attno, const char *key, int len);

/* What a leaf definition makes of its cells: their kind and the hint of their chunk, and the key it is the leaf of at the top of its jsonb document (NULL path or not a top-level key: false) */
extern SiftCellKind sift_f2_def_kind(const SiftColDef *d);
extern uint8 sift_f2_def_hint(const SiftColDef *d);
extern bool sift_f2_def_map_key(const SiftColDef *d);
extern bool sift_f2_def_top_key(const SiftColDef *d, const char **key, int *len);

/* Whether the index holds a row: a part, a slab or pending deletes in a partition, or a row its transaction staged */
extern bool sift_f2_holds_rows(Relation rel);

/* The cell of a value the shredder made for a leaf of the kind */
extern SiftCell sift_f2_value_cell(SiftCellKind kind, const SiftColValue *v);
/* Marks any shredded group (JSONB array or map) exceeding SIFT_GRANULE_ROWS elements as overflow for heap recheck */
extern void sift_f2_overflow_large_groups(const SiftColSchema *schema, int ncols, SiftCell *cells);

/* The cells of a row, the cells of the elements of its arrays (elem[c] for a leaf of elements, made in rowcxt) and its key (the 40 bytes of core/range.h that route it to its partition and order it) */
extern void sift_f2_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull, SiftCell *cells, SiftCell **elem, uint8 *key);
extern void sift_f2_write_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull,
							  SiftCell *cells, SiftCell **elem, uint8 *key);

/* The key of the row an index entry was made for, from the values of the index columns of its tuple (the key columns only: the row is not shredded); cells: f->ncols zeroed cells the keys' leaves are written to */
extern void sift_f2_key_of(const SiftColRel *r, const SiftF2Rel *f, SiftCell *cells, const ItemPointerData *tid, const Datum *values, const bool *isnull, uint8 *key);

/* The row trigger of track_changes of an index of format major 2 (track_f2.c): the one AFTER UPDATE OR DELETE trigger of the table; the version of a row a statement ended, at the address of
 * the root of its chain, is a delete of the index at the commit. The triggers of an index follow its option (col/track.c); a NOTICE when the table is held and they are left to ALTER INDEX */
extern Datum sift_f2_track_trigger(PG_FUNCTION_ARGS);
extern void sift_f2_track_reconcile(Relation index);
extern void sift_f2_track_install(Relation heap, Relation index, bool concurrent);
extern bool sift_f2_track_swap_witness(Relation heap, Relation index, uint32 witness[2]);

/* The build, which holds the writers out and left the trigger in place, tells the index that every delete from now on reaches it; a concurrent build never does */
extern void sift_f2_track_seal(Relation heap, Relation index);
extern SiftMaintStep sift_f2_track_seal_step(Relation index, bool allow_rearm, bool allow_probe, TimestampTz enqueued_at);
extern void sift_f2_track_probe_heap(Relation rel, Relation heap);
extern void sift_f2_track_state(Relation index, bool *triggers, bool *heard);

/* Is every delete the snapshot sees committed in the deletion vectors and pending deletes of the index (SiftColFormatOps.deletes_heard) */
extern bool sift_f2_deletes_heard(Relation index, Relation heap, Snapshot snap);
extern bool sift_f2_deletes_heard_ver(Relation index, Relation heap, Snapshot snap, uint64 *manifest_ver, bool *have_ver);

typedef enum ZoneVerdict
{
	Z_MAYBE,					/* the zone does not decide */
	Z_NONE,						/* no row of the granule passes the predicate */
	Z_ALL						/* every row of the granule passes it: it is not tested */
} ZoneVerdict;

/* What the zone of a granule of nrows rows says of a predicate on column d; exceptions: some row of the granule holds a value the column could not */
struct SiftPredSet;
extern ZoneVerdict sift_f2_zone_verdict(const SiftColDef *d, const SiftColPred *p, const SiftZone *z, uint32 nrows, bool exceptions, struct SiftPredSet *ps);

#ifdef SIFT_TESTING
/* What the scans of this backend did since the last read (sift._test_f2_scan_counters): the addresses they returned exact and those the heap has to test again, the granules the zones ruled out and the granules they read, and those read for the rows a sparse column lists */
typedef struct SiftF2ScanStats
{
	int64		exact;
	int64		recheck;
	int64		zone_skipped;
	int64		read;
	int64		sparse;
	int64		parts_read;				/* the parts whose header a scan opened */
	int64		parts_time_skipped;		/* the parts, and */
	int64		partitions_time_skipped;	/* the partitions (their whole part lists), the bounds of their time columns ruled out */
	int64		skip_probed;			/* the predicates of a granule the skipping indexes were asked about, and */
	int64		skip_pruned;			/* the granules they ruled out */
	int64		part_pruned;			/* the parts the dictionary of a leaf rules out whole */
	int64		compressed;				/* the predicates of a granule that ran on a chunk as it is stored */
	int64		late_skipped;			/* the granules the chunks left no row of before the _tid and the other columns were read */
	int64		prefetched;				/* the pages a scan asked of the storage ahead of reading the granules that lie on them */
	int64		strides_pruned;
} SiftF2ScanStats;

extern SiftF2ScanStats sift_f2_scan_stats;
#endif

/* The key set of the predicates on rel; false when no row can satisfy them */
extern SiftF2KeyRange sift_f2_scan_lead_range(Relation index, const ScanKeyData *keys, int nkeys);
extern void sift_f2_key_set_union(const SiftF2Rel *f, const SiftScanSpans *ranges, SiftF2KeySet *keys, MemoryContext cx);
/* Whether a numeric NaN, which a numeric(p <= 18, s) column holds as a NULL above every number, satisfies a predicate of the op whatever its constant */
extern bool sift_f2_nan_passes(SiftColOp op);
extern bool sift_f2_key_set(Relation rel, const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks);

/* The time window of the predicates; false when no row can satisfy them */
extern bool sift_f2_time_window_leaf(int col, const SiftColPred *preds, int npreds, bool *use, int64 *lo, int64 *hi);
extern bool sift_f2_time_window(const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2TimeWin *w);

/* May the immutable parts of a partition, or a part, hold a row inside the window (by the exact bounds of their time columns); the slab of a partition is not judged here: it is always read */
extern bool sift_f2_entry_meets_time(const SiftPartitionEntry *e, const SiftF2TimeWin *w);
extern bool sift_f2_part_meets_time(const SiftPartDesc *d, const SiftF2TimeWin *w);
extern bool sift_f2_l0_bounds_wanted(const SiftPartTailView *tv, const SiftF2KeySet *keys, const SiftF2TimeWin *win, uint32 key_sig);

/* The first time column's value below which rows are cold (30 days before now, from a day boundary), in the unit of that column; PG_INT64_MIN when the index has no time column */
extern int64 sift_f2_hot_cut(const SiftF2Rel *f);
extern SiftCompactCut sift_f2_rel_cut(const SiftF2Rel *f);

struct SiftF2Store;

/* VACUUM, after its compactions: what pins the high-water mark above the free space under it (a part, a scope summary, a projection part, the pages of a projection directory) is rewritten into that space, so that the cut of the file can take its old place (f2_tail.c) */
extern void sift_f2_tail_relocate(Relation rel, const struct SiftF2Store *store, FullTransactionId horizon, int64 hot_cut);
extern bool sift_f2_tail_relocate_ex(Relation rel, const struct SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead, uint64 skip_gen_from, bool *lock_skipped);
extern bool sift_f2_tail_rehome_settled(Relation rel);
extern void sift_tail_write_preferred(Relation rel, const SiftExtent *ext, int n, void (*write_fn)(void *arg), void *arg);
extern bool sift_tail_write_below_cut(Relation rel, uint64 want_blocks, BlockNumber cut, struct SiftUncommittedGuard *guard, void (*write_fn)(void *arg), void *arg);

/* May a part hold a key of one of the ranges (by the exact bounds of its keys) */
extern bool sift_f2_entry_overlaps(const SiftPartitionEntry *e, const SiftF2KeySet *ks);
extern bool sift_f2_row_key_range(const SiftPartSpec *spec, const SiftCell *cells, SiftF2KeyRange *range);
extern int sift_f2_key_partitions(const SiftPartitionEntry *entries, int n, const SiftF2KeyRange *range, int *end);
extern bool sift_f2_key_range_meets(const SiftPartDesc *d, const SiftF2KeyRange *k);
struct SiftKeyPlan;
extern bool sift_f2_key_range_plan(const SiftF2Rel *f, const SiftF2KeyRange *range, struct SiftKeyPlan *plan);
extern bool sift_f2_part_overlaps(const SiftPartDesc *d, const SiftF2KeySet *ks);

struct SiftKeyPlan;

typedef struct SiftF2Spans
{
	uint32		(*items)[2];
	uint32		local[SIFT_F2_MAX_RANGES][2];
} SiftF2Spans;

static inline void
sift_f2_spans_release(SiftF2Spans *spans)
{
	if (spans->items != spans->local)
		pfree(spans->items);
}

/* The ascending disjoint spans of granules the key marks or lead zones leave. */
extern int	sift_f2_granule_spans(Relation rel, const SiftPart *part, const SiftF2Rel *f, const SiftF2KeySet *ks, const struct SiftKeyPlan *plan, SiftF2Spans *out, MemoryContext cx);

/* The addresses a snapshot sees deleted by the pending deletes of a partition, ascending (NULL: none) */
extern uint64 *sift_f2_pending_dead_head(Relation rel, uint64 part_id, BlockNumber pd_head, Snapshot snap, int *n);
extern uint64 *sift_f2_pending_dead(Relation index, const SiftPartitionEntry *e, Snapshot snap, int *n);
struct SiftPendDelIndex;
extern struct SiftPendDelIndex *sift_f2_staged_index(const uint64 *staged, int nstaged);
extern struct SiftPendDelIndex *sift_f2_pending_index_head(Relation index, uint64 part_id, BlockNumber pd_head, Snapshot snap, const struct SiftPendDelIndex *staged_px);

/* The manifest with the slabs of the partitions written out as parts and the delta tails of their deletion vectors folded into the vectors */
extern bool sift_f2_try_settled_manifest(Relation rel, const SiftPartSpec *spec, uint64 budget, SiftManifestRead *out);
extern SiftManifestRead sift_f2_settled_manifest(Relation rel, const SiftPartSpec *spec);

/* The SQL functions of the file of the index (f2_maint.c) */
extern Datum sift_col_v2_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo);
extern Datum sift_f2_col_clustering(PG_FUNCTION_ARGS);
extern void sift_f2_check(struct SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern void sift_f2_check_relation(struct SiftCheck *ck, Relation rel);
extern void sift_f2_check_heap(Relation index);

/* Checks the key invariants of every part (f2_check.c); ERROR when one fails, else a summary */
extern char *sift_f2_check_keys(Relation index);

/* Every block below the high-water mark has one owner: a part, a list, a chain or a free list (f2_check_blocks.c); ERROR when a block has two or none */
extern void sift_f2_check_blocks(Relation rel);

#ifdef SIFT_TESTING
/* Testing: walks of the blocks of a relation (sift_f2_check_blocks), of the manifest of a base for the deletion vectors of its packed pre-aggregates, and granule directories of base parts read for them */
extern PGDLLIMPORT int sift_test_check_owner_walks;
extern PGDLLIMPORT int sift_test_check_base_walks;
extern PGDLLIMPORT int sift_test_check_base_dirs;
/* Testing: passes of sift_f2_check_heap over the index and over the heap, and the heap addresses it found in the index one by one */
extern PGDLLIMPORT int sift_test_check_index_passes;
extern PGDLLIMPORT int sift_test_check_heap_passes;
extern PGDLLIMPORT int sift_test_check_rechecks;
#endif

extern IndexBuildResult *sift_f2_ambuild(Relation heap, Relation index, IndexInfo *info);
extern void sift_f2_ambuildempty(Relation index);
/* The row of a heap tuple in the stage of the transaction (col/f2/l0/stage.h) */
extern void sift_f2_stage_row(Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid, SiftStageBy by);
extern void sift_f2_href_row_bounds(Relation index, const Datum *values, const bool *isnull, const uint8 *key, SiftL0Bounds *row_b);
extern void sift_f2_href_tuple_bounds(Relation index, Relation heap, HeapTuple tup, const uint8 *key, SiftL0Bounds *row_b);
extern bool sift_f2_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged, IndexInfo *indexInfo);
extern IndexBulkDeleteResult *sift_f2_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_f2_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
/* The steps of a VACUUM on the index, without the heap's: the slab, the compaction, the summaries, the end of the file; the table held in ShareUpdateExclusiveLock */
extern void sift_f2_amcostestimate(struct PlannerInfo *root, struct IndexPath *path, double loop_count, Cost *indexStartupCost, Cost *indexTotalCost, Selectivity *indexSelectivity,
								   double *indexCorrelation, double *indexPages);
/* An index-only scan returns the columns of a fixed size that the leaves hold as they are: integers, dates, timestamps, booleans and floats */
extern IndexScanDesc sift_f2_ambeginscan(Relation index, int nkeys, int norderbys);
extern void sift_f2_amrescan(IndexScanDesc scan, ScanKey scankey, int nscankeys, ScanKey orderbys, int norderbys);
extern int64 sift_f2_amgetbitmap(IndexScanDesc scan, TIDBitmap *tbm);
extern bool sift_f2_amgettuple(IndexScanDesc scan, ScanDirection dir);
extern bool sift_f2_amcanreturn(Relation index, int attno);
extern void sift_f2_amendscan(IndexScanDesc scan);

#endif							/* SIFT_F2_H */
