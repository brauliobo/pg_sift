#ifndef SIFT_V1_AM_H
#define SIFT_V1_AM_H

#include "datatype/timestamp.h"

#include "col/am.h"
#include "col/v1/conn/conn.h"
#include "col/v1/seg/seg.h"
#include "col/v1/wbuf.h"

typedef struct SiftColV1Rel
{
	int			nconn;			/* connections of the index (col/v1/conn/conn.h) and the leaves of each */
	int			conn_found[SIFT_CONN_MAX_CONNECTIONS];	/* the leaf of the found flag of each connection */
	SiftCcPolicy *policy;		/* [ncols] compression policy of each leaf (the compression option) */
	SiftCPaggSpec pagg;			/* the pre-aggregates of every unit the index writes (the preagg option, docs/COL-PREAGG.md) */
	SiftCWbufHint hint;
	int			cut[SIFT_COL_CUT_MAX];	/* the leaves of the option key_cut, most significant first; ncut 0: units are cut by superblock */
	int			ncut;
	uint16		journal_tagatt;	/* the column the records of the journal are tagged by (SIFT_TOMB_KEYS_TAGATT): 0 for none */
} SiftColV1Rel;

/* The tombstone log of a heap index with track_changes, synced with what is appended (core/v1_col/tomb/tomb.h); NULL when the index keeps none. sift_col_log_create adds the segment */
struct SiftTombLog;
extern struct SiftTombLog *sift_col_log(Relation index);
/* ... with the header alone read (completeness, key journal): for what asks what the log vouches for, and holds none of its entries in memory */
extern struct SiftTombLog *sift_col_log_header(Relation index);
extern void sift_col_log_cache_stats(int64 *entries, int64 *bytes);
extern void sift_col_log_create(Relation index);
/* The log to append to (made when the index has none): no read of the directory, for the writer of many tombstones */
extern struct SiftTombLog *sift_col_log_appender(Relation index);
/* The tombstones of the replaced entries that a statement holds back (col/v1/supersede.c): written before the log is read, before commit and before a savepoint starts, dropped when the transaction or the savepoint aborts */
extern void sift_col_batch_hook(void);
extern void sift_col_tomb_hold_tid(Relation index, ItemPointer tid);
extern void sift_col_tomb_hold_rec(Relation index, const SiftTomb *rec);
extern void sift_col_tombs_flush(void);
extern void sift_col_tombs_discard(void);
extern void sift_col_tombs_end(void);
extern bool sift_col_track_ok_log(Relation index, Relation heap, Snapshot snap, SiftTombLog *log);
extern bool sift_col_track_own(const struct SiftTombLog *log);
/* Tombstones for the addresses the unique index lists for key that no version is live for (col/v1/rowkey.c) */
extern void sift_col_tomb_dead_keys(Relation index, Relation heap, Relation old_rel, struct Tuplestorestate *old_rows);

/*
 * The addresses a statement left dead in the index, held until it is done with them and then written to the log (col/v1/track/dv.c): as deletion records for the units that hold enough of them, as
 * marks for the rest
 */
typedef struct SiftColDead SiftColDead;
extern SiftColDead *sift_col_dead_begin(Relation index, struct SiftTombLog *log, Relation old_rel);
/* A row of the statement (a slot of old_rel, of which the caller reads the attributes to upto): the units of the partitions that may hold none of the keys of such rows are not read to look the addresses up */
extern void sift_col_dead_note_row(SiftColDead *d, TupleTableSlot *old, AttrNumber upto);
extern void sift_col_dead_add(SiftColDead *d, uint64 key);
extern void sift_col_dead_end(SiftColDead *d);
/* Are the units this index writes now cut by key? The option names the key, and sift.col_format_minor lets minor 17 be written (a lowered setting writes superblock units again, for a rollback) */
static inline bool
sift_col_key_cut(const SiftColRel *r)
{
	return r->v1->ncut > 0 && sift_col_format_minor >= SIFT_COL_FORMAT_PRESENCE;
}

/* The first leaf of the key_cut when it is a scalar integer leaf, whose values are the integers of the bounds of the partitions: -1 for an index cut by anything else */
static inline int
sift_col_int_cut_leaf(const SiftColRel *r)
{
	const SiftColDef *def;

	if (!sift_col_key_cut(r))
		return -1;
	def = &r->schema->cols[r->v1->cut[0]];
	return def->parent < 0 && def->kind == SIFT_COLK_SCALAR && def->store == SIFT_COLS_INT ? r->v1->cut[0] : -1;
}

extern bool sift_col_auto_keys_merge(Relation index, const SiftSegEntry *in, int n);
extern void sift_col_pagg_rewrite(Relation index, const SiftSegEntry *in, int n, SiftCPaggSpec *spec);
extern uint32 sift_colk_unit_rows(uint32 aim);
extern uint32 sift_colk_run_rows(Relation index, SiftColBatch *const *in, int n);
/* the rows of a unit of a key that fills at least two such units and is sorted by a second leaf (below ~2,000 the per-unit bytes outgrow what a narrower zone saves) */
#define SIFT_COLK_SECOND_ROWS	4096
/* the rows below which a scope key shares its unit with the keys after it (col/v1/order/order.c): the most rows a read of one small key tests */
#define SIFT_COLK_SCOPE_FLOOR	2048
extern uint32 sift_colk_aim_rows(Relation index);
extern uint64 sift_colk_heap_sbs(Relation index);
/*
 * Called with NULL for the writer of the next output segment, and after each unit with the writer in hand: returns the writer to go on with (NULL: it was finished, the next unit asks for one).
 * open: the row after the unit has the value of the first key leaf the unit ends with, so a cut here splits a value between two segments
 */
typedef SiftColSegWriter *(*SiftColCutFn) (void *arg, SiftColSegWriter *w, bool open);
extern int	sift_colk_write(SiftColSegWriter *w, SiftColBatch *const *in, int nin, const SiftColSchema *schema, const int *leaf, int nleaf, uint32 unit_rows, MemoryContext cx, uint32 unit_base);
/*
 * A window of the key range of a merge: the rows of the inputs flagged in bounded that are below lo (when has_lo) or from hi on (when has_hi) of the first leaf of the
 * cut are left out, for another merge to write; the rows of the other inputs are all taken. unit_base: the number of its first unit.
 */
typedef struct SiftColWindow
{
	bool		has_lo;
	bool		has_hi;
	SiftBound	lo;
	SiftBound	hi;
	const bool *bounded;
	uint32		unit_base;
} SiftColWindow;

typedef struct SiftColSorter SiftColSorter;
extern int	sift_colk_merge(SiftColSegWriter *w, const SiftSegEntry *ent, SiftColSegment *const *seg, int n, SiftColFreezeFn freeze, void *freeze_arg, const SiftColSchema *schema,
							const int *leaf, int nleaf, uint32 unit_rows, uint64 memory_kb, MemoryContext cx, SiftColCutFn cutfn, void *cutarg,
							int slice, int nslices, uint32 unit_base, const bool *stream, const SiftColWindow *win, SiftColSorter *sorted, SiftMemTracker *inputs);
/* sorted: a sort (col/v1/order/sort.h) of rows whose order is the merge's, already over (the merge ends it): they are the one input, and n is 0. stream[i]: whether a merge that reads the order of the leaves leaf[nleaf] (the TIDs for none) takes input seg[i] as a stream; the rows of an input that is not are sorted again, loaded whole when they fit memory_kb and else by a sort that spills (col/v1/order/sort.c). An input cut like the merge reads is; one cut another way is not; one that does not record its cut (SIFT_SEG_CUTREC) is checked unit by unit (cut unknown), unless resort says the cut changed since it was written. Returns whether some keyed input is not a stream */
/* Is every one of the n segments cut by the key_cut of the index, as its record says? */
extern bool sift_colk_recorded(Relation index, const SiftSegEntry *sel, int n);
/* The order of row ra of batch a and row rb of batch b by the leaves, then by address, as the cut sorts the rows */
extern int	sift_colk_row_cmp(const SiftColSchema *schema, const int *leaf, int nleaf, const SiftColBatch *a, uint32 ra, const SiftColBatch *b, uint32 rb);
extern bool sift_colk_streams(bool *stream, SiftColSegment *const *seg, int n, const int *leaf, int nleaf, MemoryContext cx);

/* col/v1/widescan.c: the hooks of the column source for wide integers (two INT lanes): the pair test of a predicate, and the zone pruning of one */
struct SiftColSegment;
extern bool sift_colw_is_wide_int(const SiftColDef *d);
extern bool sift_colw_is_wide_pred(const SiftColDef *d, const SiftColPred *p);
extern bool sift_colw_filter(const SiftColUnit *unit, const SiftColPred *p, SiftColSel *sel);
extern void sift_colw_prune(struct SiftColSegment *seg, const SiftColPred *p, uint64 *keep);

/* The bytes a row takes while the rows of a key-cut build, promotion or merge are held to be sorted (an estimate: a reference and a value of every leaf) */
extern uint64 sift_colk_row_bytes(const SiftColSchema *schema);
/*
 * Merges the segments in[0..n) (written for schema; all of the page store rel, an index or a table) into one, dropping their dead rows.
 * format is the column format minor written (a sift_table writes SIFT_COL_FORMAT_VERS at least: its groups may carry versions). The rows of a table that are not final keep their versions, except those freeze (NULL: none) says are final now (sift_cseg_decode_unit_freeze).
 */
extern void sift_col_merge_segments(Relation rel, const SiftColSchema *schema, const SiftCcPolicy *policy, const SiftCPaggSpec *pagg,
									const SiftSegEntry *in, int n, int format, SiftColFreezeFn freeze, void *freeze_arg);
/* Is more than half of the segment's rows dead (the merge policy's "mostly dead" test) */
extern bool sift_col_mostly_dead(Relation rel, const SiftSegEntry *e);
extern void sift_col_maint_after_seal(Relation index);
extern bool sift_col_maint_make_room(Relation index);
extern int	sift_col_maint_promote(Relation index, bool wait);
/* A maintenance step counts at half the price of what the reads owe for it (the weighted formula): a step is asked for when the reads owe half of its cost */
#define MAINT_HALF		0.5
/* The rows whose delete or update every snapshot sees as committed are cleared in the segments and the write buffer and their tombstones dropped, without waiting for a VACUUM (maintenance lock free) */
extern uint64 sift_col_fold_marks(Relation index);
#ifdef SIFT_TESTING
extern int64 sift_col_fold_counts;
#endif
/* Have the reads of the server paid for the fold of the marks, and the worker asked for when they have */
extern bool sift_col_fold_due(Relation index);
extern void sift_col_reads_flush(Relation index);
/* A scan of the index begins on the source (the aggregate scan, a bitmap or index scan): counted for the merge of the overlays when the index has a key cut (maint/rewrite.c) */
struct SiftColSource;
extern void sift_col_scan_note(Relation index, const struct SiftColSource *src);
extern bool sift_col_fold_tick(Relation index);
extern bool sift_col_maint_merge_step(Relation index, bool wait);
extern void sift_col_maint_worker_main(Datum main_arg);
extern void sift_col_read_promote_worker_main(Datum main_arg);
extern void sift_col_rollup_worker_main(Datum main_arg);
/* sift.col_auto_merge* (col/am/am.c): the promotions and merges the worker makes when the churn has scattered the index (col/v1/maint/maint.c) */
extern PGDLLIMPORT double sift_col_auto_merge_fragmentation;
extern PGDLLIMPORT double sift_col_auto_merge_buffer_pct;
extern PGDLLIMPORT double sift_col_auto_merge_wal_pct;
extern PGDLLIMPORT int sift_col_unit_floor;
extern PGDLLIMPORT int sift_col_unit_rows;	/* sift.col_unit_rows */
extern BlockNumber sift_col_build_gap(Relation heap, Relation index);
extern void sift_col_build_merge(Relation index, BlockNumber gap, uint32 gapn, int workers);
extern Size sift_col_merge_writer_budget(int nparticipants);
extern void sift_col_merge_slice(Relation index, const SiftSegEntry *in, int n, int i, int nslices, int nparticipants, int nmax, SiftSegEntry *out);
/* The merge of the build of a REINDEX: in[0..nfrom) are segments of the relation from, in[nfrom..n) of the index; returns the *nout segments written, which are not in the directory */
extern SiftSegEntry *sift_col_merge_from(Relation index, Relation from, const SiftSegEntry *in, int n, int nfrom, int *nout);
/* Records the partitions of a key-cut index that no step has (an index of 5.0): one directory update, no segment written, no generation changed. Under the maintenance lock; whether it recorded any */
extern bool sift_col_adopt_partitions(Relation index);
extern void sift_col_merge_switch(Relation index, const SiftSegEntry *in, int n, const SiftSegEntry *out, int nout, TimestampTz start, int part_first, int part_n, const SiftBound *lo0,
								 const uint8 (*known)[SIFT_BOUND_BYTES]);
/* A statement that touched an index writes the reads it noted and, once per naptime, asks for the promotion or the fold the reads and writes paid for (col/v1/maint/tick.c) */
extern void sift_col_maint_tick(Oid indexoid, int64 dirty_rows);
extern bool sift_col_promote_tick(Relation index);
extern void sift_col_maint_init(void);

#ifdef SIFT_TESTING
static inline void
sift_col_rel_poison(SiftColRel *r)
{
	if (r->v1)
		memset(r->v1, 0x7f, sizeof(*r->v1));
	memset(r, 0x7f, sizeof(*r));
}

typedef struct SiftCDictCacheStats
{
	uint64		loads;			/* dictionaries parsed from a segment */
	uint64		hits;			/* dictionaries found in the cache */
	uint64		head_loads;		/* segment heads (schema, unit directory) read from a segment */
	uint64		head_hits;		/* segment heads found in the cache */
	uint64		zone_loads;		/* zone arrays of a leaf read from a segment */
	uint64		zone_hits;		/* zone arrays found in the cache */
} SiftCDictCacheStats;
extern SiftCDictCacheStats sift_cdict_cache_stats;
typedef struct SiftStreamDictStats
{
	uint64		parsed;			/* dictionaries parsed for a maintenance read (sift_cseg_dict_stream) */
	uint64		live;			/* ... that a segment holds now */
	uint64		peak;			/* the most held at once since the reset */
} SiftStreamDictStats;
extern SiftStreamDictStats sift_stream_dict_stats;
extern Size sift_cdict_cache_bytes(void);
#endif

#endif
