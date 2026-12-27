#ifndef SIFT_COL_FFI_H
#define SIFT_COL_FFI_H

#include "access/amapi.h"
#include "access/genam.h"
#include "access/transam.h"
#include "executor/execdesc.h"
#include "datatype/timestamp.h"
#include "col/pg.h"
#include "col/api/predicate.h"
#include "col/am/format_ops.h"
#include "core/memtrack.h"
#include "core/range.h"
#include "core/visibility/visibility.h"
#include "col/scope/ffi.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "postgres.h"
#include "utils/rel.h"
#include "core/host.h"
#include "funcapi.h"
#include "nodes/execnodes.h"
#include "nodes/pg_list.h"
#include "agg/planning.h"
#include "agg/vec.h"
#include "core/store/ops.h"
#include "storage/lockdefs.h"
#include "utils/relcache.h"
#include "col/codec/codec.h"

/* The relcache entry's amcache: leaves, shredder, insert hint and a scratch context for aminsert */

typedef struct SiftColRel
{
	SiftColRelHeader hdr;		/* first: sift_col_ops reads the format of the relcache entry from it */
	SiftColSchema *schema;
	SiftColIndexMeta meta;		/* cols point into schema->cols; stats zero */
	bool		out;			/* the metapage said the index is out of service when this state was made (core/quarantine/ffi.h); the invalidation of the worker that sets the flag makes it again */
	int			natts;			/* the attributes of the index, the INCLUDE columns after the key ones */
	int			nkeyatts;		/* the key attributes: the ones the scan keys, the unique check and key_order's automatic choice read */
	int16	   *attlen;			/* [natts + 1] typlen and typbyval of each attribute: the image of an opaque leaf is cut by them */
	bool	   *attbyval;
	int			derived_first;	/* the first leaf after the attributes, where connection or scope leaves start */
	int			scope_first;	/* the leaves from this id on are the derived keys of the scopes (SIFT_COLD_SCOPE); none when it is ncols */
	int			nscope;			/* scopes of the index (col/scope/ffi.h) and the leaf of each */
	int			scope_leaf[SIFT_SCOPE_MAX];	/* the leaf of the derived key of each scope */
	bool		scope_cols[SIFT_SCOPE_MAX][SIFT_COL_MAX_COLS];	/* the leaves the scope segments of each scope keep values of (cols(..) of its declaration); the others have no chunk in them */
	int		   *first;			/* [natts] id of the first leaf of attribute i */
	int		   *nleaves;		/* [natts] */
	bool	   *json;			/* [natts + 1] the attribute is a shredded jsonb */
	bool	   *name;			/* [natts + 1] the attribute is a name (a fixed buffer, not a varlena) */
	bool	   *ret;			/* [natts + 1] the attribute is a text, varchar or uuid column named by return_columns */
	SiftColShredAdapter *shred;
	bool		paths_pending;	/* a jsonb column has no leaf yet, its paths are still to be chosen (empty or 'auto'): a qual on it is the heap's */
	bool		stale;			/* the segments were written under another leaf list than the options give now (an ALTER INDEX of an older release, which did not refuse it): the planner leaves the index alone and a read or a write fails until REINDEX */
	bool		rowkey;			/* the option track_changes names a column of the index: its attribute */
	bool		track;			/* the index tracks changes: by a key column (rowkey) or by the address of the rows (track_changes = ctid) */
	int			rowkey_attno;
	bool		journal_known;	/* the lineage of the index journal has been read */
	uint64		journal_lineage;
	AttrNumber	journal_key_att;	/* persisted key attribute from the journal header (InvalidAttrNumber: legacy/none) */
	uint64		journal_hint_lineage;
	uint16		journal_full_mask;
	struct SiftColF1Rel *f1;
	struct SiftF2Rel *f2;		/* what an index of format major 2 derives from the leaves (col/f2/f2.h), made by its first use */
	MemoryContext rowcxt;		/* made by the first aminsert of the backend (sift_col_rel_rowcxt), reset after each */
} SiftColRel;

/* The option track_changes (col/f1/rowkey.c): is a column named, the check of the option, and the preparation of a build */
extern bool sift_col_row_key_on(Relation index);
extern bool sift_col_track_ctid(Relation index);
extern bool sift_col_track_on(Relation index);
extern bool sift_col_row_key_notnull(Relation heap, AttrNumber att);
extern Oid sift_col_primary_key(Relation heap, AttrNumber *pk);
extern Oid sift_col_row_key_unique(Relation heap, AttrNumber att);
extern AttrNumber sift_col_unique_key_att(Oid index, bool *primary);
extern AttrNumber sift_col_row_key_attno(Relation index, Relation rel);
extern AttrNumber sift_col_index_attno_in(Relation index, int att, Relation rel);
extern void sift_list_lookup_check_type(Oid heap, const char *col);
/* The option track_changes (col/f1/track/track.c): why the table is one a statement trigger cannot hear, the triggers and the baseline, their removal, the reconcile after ALTER INDEX, and whether the log may be taken for complete */
extern const char *sift_col_track_deaf(Relation heap);
extern bool sift_col_track_awaits_update(void);
typedef struct SiftColTrackEntry
{
	Oid			trigger;
	Oid			index;
	uint64		generation;
	const SiftColFormatOps *ops;	/* NULL: the index is out of service, its writes are skipped */
	MemoryContext cx;
	void	   *state;
	void		(*release) (void *);
#ifdef SIFT_TESTING
	bool		muted;
#endif
} SiftColTrackEntry;

extern SiftColTrackEntry *sift_col_track_entry(Oid trigger);
extern Oid sift_col_track_trigger_index(Oid trigger);
extern bool sift_col_track_index_live(Oid indexoid);
extern void sift_col_track_orphan_fired(void);
extern void sift_col_track_delete_trigger(Oid trigger);
extern void sift_col_track_check(Relation heap, Relation index);
extern void sift_col_drain_writers(Oid relid, LOCKMODE mode);
extern Oid sift_col_ric_origin(Relation index);
extern Oid sift_col_swap_origin(Relation heap, Relation index, bool triggered);
extern void sift_col_track_reconcile(Relation index);
extern void sift_col_f1_track_reconcile(Relation index);
extern Datum sift_col_f1_track_old_rows(PG_FUNCTION_ARGS);
/* The journal index of a relation of pairs that this transaction made, whose log is complete for the snapshots taken from the command after it (sift_col_track_made: the writers of the relation are held out) */
extern void sift_col_track_made(Oid index);
extern bool sift_col_track_made_before(Oid index, Snapshot snap);
extern bool sift_col_track_rebaseline(Relation index, Relation heap);
/* An UPDATE wrote the version at newtid with these index values: the tombstones of the entries of the key that it replaces (col/f1/supersede.c); speculative_stmt: the statement has an ON CONFLICT clause */
extern bool sift_col_updates_supersede(void);
extern CommandId sift_col_stmt_cid(void);
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_no_supersede;
extern PGDLLIMPORT bool sift_test_tombs_at_once;
extern PGDLLIMPORT bool sift_test_supersede_scan;
extern PGDLLIMPORT bool sift_test_no_track;
extern PGDLLIMPORT int sift_test_col_track_decided_gate;
extern PGDLLIMPORT int sift_test_col_track_gate;	/* sift.test_col_track_gate: the install of the triggers of a log waits for the advisory lock of this number, before it asks for anything of the table */
extern PGDLLIMPORT bool sift_test_no_chain_root;
extern PGDLLIMPORT bool sift_test_no_log_reap;
extern PGDLLIMPORT bool sift_test_no_log_hide;
extern PGDLLIMPORT uint64 sift_test_col_log_hidden_count;
extern PGDLLIMPORT bool sift_test_no_heapfree;
extern PGDLLIMPORT bool sift_test_hf_ignore_tombs;
extern PGDLLIMPORT bool sift_test_hf_ignore_stamp;
#endif
/* Pages, ranges and masks the tombstone log made all-visible where the visibility map did not (tests) */
extern PGDLLIMPORT int64 sift_col_hf_taken;
extern PGDLLIMPORT int64 sift_col_hf_asked;
/* The immutable segments the sources of this backend opened (tests) */
extern PGDLLIMPORT int64 sift_col_segments_opened;
/* The addresses of dead rows the probes of compact order blocks listed (tests) */
extern PGDLLIMPORT int64 sift_col_probe_dead;

#define SIFT_CHOICE_CAP	4
typedef void (*SiftChoiceFn) (void *ctx, const char *id, const char *value);
extern void sift_col_choices_say(Relation heap, Relation index, int kinds, bool build);
extern void sift_col_option_error(const char *option, const char *value, const char *err) __attribute__((noreturn));
extern const char *sift_col_final_name(Relation index);
extern const char *sift_col_index_ref(Relation index);	/* quoted where it needs it, for a statement in a hint */
extern void sift_col_caps(Relation index, SiftChoiceFn add, void *ctx);
extern bool sift_col_options_key_order_auto(Relation index);
/* The column is the key of a foreign key of the table, or alone unique (not a partial index) */
extern bool sift_attr_is_fk(Relation heap, AttrNumber attno);
extern bool sift_attr_is_unique(Relation heap, AttrNumber attno);
extern bool sift_col_key_order_auto_pending(Relation index);

typedef struct SiftColSampleRow
{
	HeapTuple	tuple;
	int			range;
} SiftColSampleRow;

typedef struct SiftColSample
{
	BlockNumber pages;
	BlockNumber page_budget;
	double		tuples;
	int			capacity;
	int			nranges;
	int			nrows;
	SiftColSampleRow *rows;
} SiftColSample;

typedef bool (*SiftColSampleVisit) (TupleTableSlot *slot, int range, void *arg);

extern void sift_col_sample_visit(Relation heap, const SiftColSample *sample, SiftColSampleVisit visit, void *arg);
extern void sift_col_sample_collect(Relation heap, SiftColSample *sample, Size budget);

/* Writes the key_order a bare 'auto' stands for from the rows; true when the table has too few of them to choose and the index stays unkeyed */
extern uint32 sift_f2_resolve_auto(Relation heap, Relation index, const SiftColSample *sample);
extern bool sift_col_options_key_cut_auto(Relation index);
extern void sift_col_auto_paths(Relation heap, Relation index, const SiftColSample *sample);
extern bool sift_col_list_has(const char *list, const char *name);	/* an option list of column names ('a, b' or 'auto: a, b') names the column */
extern void sift_col_set_option(Relation index, const char *name, const char *value);
extern void sift_col_set_options(Relation index, List *defs);
extern bool sift_cschema_same_leaves(const SiftColSchema *old, const SiftColSchema *cur, TupleDesc desc);
extern char *sift_col_suggest_spec(Relation heap, AttrNumber attno, const char *col, int count, int *ncols, int *ngroups, const SiftColSample *sample);
extern const char *sift_col_options_paths_raw(Relation index);
extern bool sift_col_paths_redecide(Relation index);
/* The statistics of column hatt of the heap: distinct values, |correlation| with the order of the rows (1 without that statistic), width; false without statistics (col/f1/keycols/stats.c) */
extern bool keycols_col_stats(Relation heap, AttrNumber hatt, double *ndistinct, double *corr, int32 *width);
#ifdef SIFT_TESTING
extern int	sift_test_col_rollup_panic;
extern int	sift_test_col_rollup_panic_armed;
extern bool sift_test_col_merge_panic;
extern bool sift_test_col_record_partitions;
extern bool sift_test_col_open_all;
extern int	sift_test_col_read_fail;	/* sift.test_col_read_fail: the read of a leaf's values this many reads from now fails once it began */
extern int sift_test_col_merge_error;
extern int	sift_test_col_refresh_sleep_ms;		/* sift.test_col_refresh_sleep_ms: the refresh of a segment sleeps this long once the new segment is written */
extern int	sift_test_col_refresh_sleep_armed;
extern int	sift_test_conn_fill;			/* sift.test_conn_fill: 1 = the fill of the found flags reads the parent, 2 = it probes the btree (0 = by price) */
extern bool	sift_test_conn_no_horizon;		/* sift.test_conn_no_horizon: the stamps of a fill have no insert horizon (segments written before 5.0.2) */
#endif

/* One column of key_order: "name [ASC | DESC] [NULLS FIRST | NULLS LAST]"; flags as SIFT_KEY_* of core/range.h (NULLs go where PostgreSQL puts them when not said: last for ASC, first for DESC) */
typedef struct SiftKeyOrderItem
{
	char	   *name;
	uint8		flags;
} SiftKeyOrderItem;

/* Raises ERRCODE_INVALID_PARAMETER_VALUE unless value is a compression option ("policy" or "policy; column=policy; ...") */
extern void sift_col_validate_compression(const char *value);
extern bool sift_col_numeric_scale(Form_pg_attribute att, uint8 *scale);
/*
 * The leaves of one attribute of a sift_col index (col/types.c): defs[0 .. result) with the type, storage class, scale, lanes, lane and path set;
 * the caller sets id and attno (parent is -1). A range or network column also gets the lanes of its containment operators (col/shape.c). defs has room for SIFT_COL_MAX_LANES. arrlen: an array keeps its lengths as two lanes (option array_lengths). ERROR for a type the engine does not hold.
 */
/* An array type proper (not int2vector, oidvector, a range or a domain): only its image has lengths */
extern bool sift_col_is_array_type(Oid typid);
/* The values of one datum for the leaf def and the leaves after it (its lanes): v[0 .. max(def->lanes, 1)); strings are palloc'd or point into the datum */
extern void sift_col_datum_values(const SiftColDef *def, Datum d, bool name, SiftColValue *v);
extern void sift_col_datum_values_att(const SiftColDef *def, int16 attlen, bool attbyval, Datum d, bool name, SiftColValue *v);
/* The datum of the attribute type typid from the values of the leaves of its head (the inverse of the two above); a NULL head of a numeric is its NaN */
extern Datum sift_col_values_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const SiftColValue *v, MemoryContext cx);

/* Built on first use from the index definition (ERROR for an unsupported type or a jsonb attribute without paths) */
extern SiftColRel *sift_col_rel(Relation index);
/* The cached state of the index when the relcache entry has it built, else NULL: read without building it */
extern const SiftColRel *sift_col_rel_built(Relation index);
/* The format major of a sift_col index (the table of its relcache entry), and of the index of an oid: 0 for one that is not a sift_col index */
extern uint16 sift_col_format_major(Relation index);
/* The format major of the engine that serves the index to a plan: 0 for an index that is out of service (no engine reads it, and its block 0 may be the damage) */
extern uint16 sift_col_index_oid_engine(Oid indexoid);
extern Relation sift_col_rel_file_view(Relation index, const RelFileLocator *loc);
extern void sift_col_rel_file_view_close(Relation view);
extern MemoryContext sift_col_rel_rowcxt(SiftColRel *r);
/*
 * The same in mcxt, for a caller that holds it across a lock or an expression of the index: a reload of the relcache entry (any lock taken
 * meanwhile may cause one) frees the one sift_col_rel returns, which stays only for what the caller reads before it does either.
 */
extern SiftColRel *sift_col_rel_private(Relation index, MemoryContext mcxt);
/* A sibling index of a locked table, read without a lock on it (it may be the one a REINDEX holds), for the layout its options declare */
extern Relation sift_col_peer_open(Oid indexoid);
extern void sift_col_peer_close(Relation peer);

/* The index this backend is building: its metapage is written with the end of the build, and a read of it before would leave a stale page in the buffers of a bulk write */
extern Oid	sift_col_building;

/* Key-cut units */
extern bool sift_col_index_stale(Oid indexoid);
/*
 * numeric(p <= 18, s) leaves hold the number times 10^s as their INT value (SiftColDef.scale). A predicate constant is scaled with
 * sift_col_numeric_key: NEAREST for an equality that the constant has at most s digits for, DOWN for the lower bound of a > or <= and UP for
 * a < or >= (so the key range holds exactly the values that satisfy the predicate); a constant with more digits than s never equals a value.
 * sift_col_key_numeric turns a key back into the numeric of scale s. NaN is stored as NULL with the overflow flag (the row stays a candidate).
 * The constant must be finite and its scaled value fit int64 (ERROR otherwise, like numeric_int8).
 */
typedef enum SiftColRound
{
	SIFT_COL_ROUND_NEAREST,
	SIFT_COL_ROUND_DOWN,
	SIFT_COL_ROUND_UP
} SiftColRound;
extern int64 sift_col_numeric_key(int scale, Datum value, SiftColRound round);
/* A finite constant whose scaled value is below 10^18, which every numeric(p <= 18, s) leaf stays under (so sift_col_numeric_key cannot overflow) */
extern bool sift_col_numeric_key_fits(int scale, Datum value);
/*
 * The key of the leaf of numeric(p <= 18, s) for value; false for a value the typmod does not hold (NaN, +-Infinity, more digits, another scale: a function of a domain's type returns one
 * unchecked), which the leaf keeps as an exception whose payload is the datum (a NaN has none)
 */
extern bool sift_col_numeric_leaf_key(int scale, Datum value, int64 *key);
extern Datum sift_col_key_numeric(int scale, int64 key);
extern Datum sift_col_nan_numeric(void);
/* The value of a numeric leaf's exception: its payload (xplen bytes at xp), NaN when it has none */
extern Datum sift_col_numeric_exception(const char *xp, uint32 xplen);

/*
 * The other forms of numeric and the wide types. The constant of a predicate on a numeric of two lanes is scaled and
 * rounded like the narrow one and comes back as the two lane keys: 0 when it is inside the 128-bit range, -1 / 1 when it is below / above it
 * (the keys are then the least / greatest integer, which no value of a 38-digit column reaches), 2 for a NaN or an infinity. A numeric image is
 * the canonical bytes of the number (core/wide_datum.h) and its display scale; an interval is the lane keys of its total and its month and day counts.
 */
extern int	sift_col_numeric_wide_key(int scale, Datum value, SiftColRound round, int64 *hi, int64 *lo);
extern Datum sift_col_w128_numeric(sift_w128 v, int scale);
extern uint8 *sift_col_numeric_image(Datum value, uint32 *len, int32 *dscale);
extern Datum sift_col_image_numeric(const uint8 *img, uint32 len, int32 dscale);
extern void sift_col_interval_lanes(const Interval *iv, int64 *hi, int64 *lo, int64 *md);
extern Interval *sift_col_lanes_interval(int64 hi, int64 lo, int64 md);

/* The leaves of one index tuple (values/isnull as the AM callbacks receive them), allocated in mcxt */
extern void sift_col_make_row(SiftColRel *r, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row,
							  MemoryContext mcxt);

/* col/f1/amscan/amscan.c: the bitmap scan of the sift.col_*_ops operator classes (docs/COL-SCAN.md) */
extern bool sift_enable_col_scan;
extern void sift_col_scan_init(void);
extern IndexScanDesc sift_col_ambeginscan(Relation index, int nkeys, int norderbys);
extern void sift_col_amrescan(IndexScanDesc scan, ScanKey keys, int nkeys, ScanKey orderbys, int norderbys);
extern int64 sift_col_amgetbitmap(IndexScanDesc scan, TIDBitmap *tbm);
extern bool sift_col_amgettuple(IndexScanDesc scan, ScanDirection dir);
extern void sift_col_ammarkpos(IndexScanDesc scan);
extern void sift_col_amrestrpos(IndexScanDesc scan);
/* After ExecutorStart: the index-only scans of sift_col indexes in the plan form their tuples from the columns the plan reads */
extern void sift_col_ioss_want(QueryDesc *queryDesc);
extern void sift_col_stmt_start(QueryDesc *queryDesc);
extern void sift_col_stmt_finish(QueryDesc *queryDesc);
extern void sift_col_stmt_loaded(void);
/* The rows and tombstones the transaction holds back (they reach the pages when it reads the index): before a worker, which has none of its own, reads them */
extern void sift_col_flush_held(void);
extern void sift_col_f1_flush_held(void);
extern bool sift_col_amcanreturn(Relation index, int attno);
/* The columns of the plan node that begins the scan of the index, from the hook that saw the plan (sift_col_ioss_want): true, with the attributes the node reads in *want (palloc'd) and whether the plan asked the order of the scan, for an index-only scan the hook saw; false for any other, which reads every column */
extern bool sift_col_ioss_take(Relation index, bool *ordered, bool *ordpair, Bitmapset **want);
/* the name of the first entry of the indextlist of an ordered index-only scan's plan node: the path's copy of the index says so, the node says it to the scan (sift_col_ioss_want); a plain scan has the name of the column */
#define COL_ORDERED_MARK "sift_ordered_scan"
#define COL_ORDERED_PAIR_MARK "sift_ordered_pair_scan"
extern void sift_col_amendscan(IndexScanDesc scan);
extern void sift_col_amcostestimate(PlannerInfo *root, IndexPath *path, double loop_count, Cost *indexStartupCost, Cost *indexTotalCost,
									Selectivity *indexSelectivity, double *indexCorrelation, double *indexPages);

/* col/am/am.c */
extern void sift_col_init(void);
extern IndexBuildResult *sift_col_ambuild(Relation heap, Relation index, struct IndexInfo *indexInfo);
extern void sift_col_ambuildempty(Relation index);
extern char *sift_col_ambuildphasename(int64 phase);
extern bool sift_col_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap,
							  IndexUniqueCheck checkUnique, bool indexUnchanged, struct IndexInfo *indexInfo);

/* col/f1/maint/maint.c */
extern IndexBulkDeleteResult *sift_col_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
													IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_col_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
/* Testing builds: sift.test_col_scan_jitter_us sleeps up to that long at the points of a scan where another backend (VACUUM, DML, maintenance)
 * can change what the scan has read and not yet read: after open, after a unit is loaded, between the all-visible mask and the liveness,
 * before the heap checks. Widens the races deterministically in place of host load. */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_col_workers;	/* sift.test_col_workers: the parallel workers the last sift_col build of this session launched, in either format */
extern PGDLLIMPORT int sift_test_col_jitter_us;
extern PGDLLIMPORT bool sift_test_col_verify_inval;	/* sift.test_col_verify_inval: sift.col_verify's heap check invalidates the index's relcache entry at every tuple (and clobbers the cached state it held) */
extern PGDLLIMPORT bool sift_test_col_rel_inval;	/* sift.test_col_rel_inval: the build and the recheck invalidate the index's relcache entry at every tuple (sift_col_test_inval) */
extern PGDLLIMPORT bool sift_test_col_net;	/* sift.test_col_net: VACUUM writes the pre-aggregates net of dead rows (col/f1/maint/net.c, table/net.c); off, the dirty units are left to the delta of sift.agg_dead_delta */
extern void sift_col_test_inval(Relation index);	/* does so when it is on, after it overwrote the cached state the entry held */
extern void sift_col_rel_poison(SiftColRel *rel);
extern PGDLLIMPORT bool sift_test_col_paranoid;	/* sift.test_col_paranoid: rows on all-visible pages are checked against the heap too, and a disagreement is logged */
extern void sift_col_jitter(void);
#define SIFT_COL_JITTER()	sift_col_jitter()
extern PGDLLIMPORT int sift_test_col_open_gate;	/* sift.test_col_open_gate: a scan waits for the advisory lock of this number right after it read the directory */
extern PGDLLIMPORT uint64 sift_col_gkept_stat[4];	/* the kept orders of the write buffers (col/f1/scan/gorder.c): reads that found the order as it was, extended it, made it, dropped it */
extern PGDLLIMPORT uint64 sift_col_gdead_stat[3];	/* the kept lists of dead rows (col/f1/seg/dead.c): lists found as they were, lists made; the entries the cut of an OFFSET took off the sources (agg/gord.c) */
extern PGDLLIMPORT uint64 sift_col_mem_encodes;	/* the units a scan made of a batch of the write buffer (col/f1/scan/scan.c), in this backend */
extern PGDLLIMPORT bool sift_test_col_gkept_fail;	/* sift.test_col_gkept_fail: extending a kept order fails after the new arrays are made, before the order takes them */
/* Holds a scan, with the directory version it read, until the test releases the lock: what runs meanwhile (VACUUM, DML) is after the open for the scan */
#define SIFT_COL_OPEN_GATE()	sift_test_hold(sift_test_col_open_gate)
#else
#define SIFT_COL_JITTER()	((void) 0)
#define SIFT_COL_OPEN_GATE()	((void) 0)
#endif

/* the planner hook opens a planning, within which the statistics of an index are validated once (col/am/am.c leaf_cache_entry); true when this call opened it */
extern bool sift_col_plan_begin(void);
extern void sift_col_plan_end(bool started);
extern MemoryContext sift_col_plan_memo(uint64 *plan);

static inline HTAB *
sift_col_plan_memo_htab(HTAB **table, uint64 *epoch, MemoryContext cx, uint64 plan,
						const char *name, Size keysize, Size entrysize)
{
	if (*epoch != plan)
	{
		HASHCTL		ctl = {.keysize = keysize, .entrysize = entrysize, .hcxt = cx};

		*table = hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		*epoch = plan;
	}
	return *table;
}

typedef struct SiftPlanRelKey
{
	Oid			relid;
	bool		is_table;
	char		zero[3];		/* hashed as a blob: no padding bytes */
} SiftPlanRelKey;

StaticAssertDecl(sizeof(SiftPlanRelKey) == offsetof(SiftPlanRelKey, zero) + 3, "SiftPlanRelKey has padding");

static inline SiftPlanRelKey
sift_col_plan_rel_key(Oid relid, bool is_table)
{
	SiftPlanRelKey key = {0};

	key.relid = relid;
	key.is_table = is_table;
	return key;
}

static inline void *
sift_col_plan_memo_find_rel(HTAB *ht, Oid relid, bool is_table, uint64 *inval, CommandId *cid)
{
	SiftPlanRelKey key = sift_col_plan_rel_key(relid, is_table);

	*inval = SharedInvalidMessageCounter;
	*cid = GetCurrentCommandId(false);
	return hash_search(ht, &key, HASH_FIND, NULL);
}
extern const SiftColRel *sift_col_plan_rel(Relation index);
#ifdef SIFT_TESTING
extern int64 sift_col_key_sorts;	/* the sorts of an IN list by the cost estimates */
extern int64 sift_col_vet_offsets;	/* the row offsets decoded to check rows against the heap (sift_col_vet) */
#endif

/* The strategies past those of a b-tree, 30 and 31 the last of the operator classes of sift_col (col/am/ffi.h has the others): 30 ? (jsonb_exists) of sift.col_jsonb_ops, answered by an index of format major 2 from the rows each granule keeps of a key (SIFT_ENC_KEY_*); 31 && of sift.col_array_ops, of which the index gives the rows whose array is not NULL and the executor tests the rest */
#define COL_STRAT_JSONB_EXISTS	30
#define COL_STRAT_ARRAY_OVERLAP	31
/* Not an operator of a class: the key of the aggregate scan of format major 2 (agg/) for jsonb_typeof(document -> key) = type, whose argument is an int8 made by COL_JSON_TYPE_ARG */
#define COL_STRAT_JSONB_TYPE	32

typedef struct SiftF2BuildSnapshot SiftF2BuildSnapshot;

/* Rewrite column references inside a SQL expression string */
extern char *sift_names_rewrite_expr(const char *text, const char *from, const char *to);

/* True when the build can both compress and decompress with the algorithm (SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD) */
extern bool sift_colz_available(int alg);

/* Refuse cleanly with ERRCODE_FEATURE_NOT_SUPPORTED (never corruption/quarantine) when alg is unavailable */
static inline void
sift_colz_require(int alg, const char *what)
{
	if (!sift_colz_available(alg))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: %s uses unavailable compression algorithm %d", what, alg),
						errhint("Build pg_sift with support for the compression library that wrote the data.")));
}

/* The most compressed bytes n input bytes can need */
extern Size sift_colz_bound(int alg, Size n);

/*
 * Compresses src[0..n) into dst (cap bytes, at least sift_colz_bound). level 0 is the default of the algorithm (lz4 1, zstd 3); for lz4 a
 * level of 3 or more selects the high-compression coder (LZ4HC). Returns the compressed size, or 0 when it did not fit or failed.
 */
extern Size sift_colz_compress(int alg, int level, const void *src, Size n, void *dst, Size cap);

extern bool sift_colz_decompress(int alg, const void *src, Size clen, void *dst, Size rawlen);

/* Frees the compression context of the calling thread: the backend gives its workspace back to the cache budget at the end of every transaction */
extern void sift_colz_cctx_release(void);
extern Size sift_colz_cctx_bytes(void);
extern void sift_colz_thread_fini(void);

#define SIFT_ZSTD_DICT_MAX_BYTES	16384u

/*
 * A dictionary of zstd trained on the nsamples samples (sample i is sample_sizes[i] bytes, one after the other in samples_buf), into dst (cap bytes). Returns its length, or 0 when
 * the build has no zstd, there are too few samples or the training fails. The handles below are opaque (NULL: none), made by the build that has zstd and freed by their owner.
 */
extern Size sift_colz_zstd_train_dict(void *dst, Size cap, const void *samples_buf, const Size *sample_sizes, unsigned nsamples);
extern void *sift_colz_zstd_create_cdict(const void *dict, Size dict_len);
extern void sift_colz_zstd_free_cdict(void *cdict);
extern const void *sift_colz_zstd_create_ddict(MemoryContext cx, const void *dict, Size dict_len);

/* Compresses src[0..slen) with a dictionary of zstd into dst (dcap bytes, at least sift_colz_bound of zstd); returns the compressed size, or 0 when it did not fit or failed */
extern Size sift_colz_compress_zdict(const void *cdict, const void *src, Size slen, void *dst, Size dcap);

/* Decompresses exactly dlen bytes into dst; false on any error, including a stream that does not produce exactly dlen */
extern bool sift_colz_decompress_zdict(const void *ddict, const void *src, Size slen, void *dst, Size dlen);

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

/* What the owner of a column knows about its values that the rows do not tell: the encoding it wants for them */
typedef enum SiftChunkHint
{
	SIFT_CHINT_AUTO = 0,
	SIFT_CHINT_NUM64,			/* an INT column that is a numeric of scale SiftColIn.scale */
	SIFT_CHINT_NUM128,			/* a STR column of 16-byte SiftI128 */
	SIFT_CHINT_UUID,			/* a STR column of 16-byte uuids */
	SIFT_CHINT_INTERVAL,		/* a STR column of 16-byte SiftInterval16 */
	SIFT_CHINT_BOOL,			/* an INT column of 0 and 1 */
	SIFT_CHINT_VIEW,			/* a STR column read as SiftStrView */
	SIFT_CHINT_LIST,			/* an INT column of array lengths */
	SIFT_CHINT_KEY_PRESENT,		/* an INT column that is null where a key of a document is missing and holds no value else (SIFT_CENC_KEY_PRESENT) */
	SIFT_CHINT_DOC_PRESENT,		/* the boolean presence of a shredded document */
	SIFT_CHINT_F4				/* a SIFT_CELL_F8 column whose values are promoted float4s */
} SiftChunkHint;

typedef struct SiftSrcFold SiftSrcFold;

/* What a fold needs of the scan: spec, and where its rows go: group, else emit (a participant of a parallel run), else the pipe of star (into rows for a row Top-N; it hands them to emit when there is one) */
typedef struct SiftSrcFoldArgs
{
	const struct SiftAggSpec *spec;
	struct SiftAggGroup *group;
	struct SiftAggScanStats *stats;
	struct SiftAggStarRun *star;
	struct SiftAggRows *rows;	/* the best rows of a row Top-N the pipe of star joins: the heap addresses of the rows ride its last slot */
	const struct SiftClause *gate;	/* an arm of a pass over the union of the keys of its arms: the rows it takes (NULL: all) */
	void		(*emit) (void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
	void	   *emit_arg;
	Relation	host;				/* the index, or the sift_table, the source reads */
	bool		is_table;			/* host is a sift_table (the spec of a partitioned table is of no one of its partitions) */
	List	   *quals;				/* conjuncts over the heap attributes as Vars of varno 1 (clauses of an index scan are mapped by sift_srcfold_scankey_quals) */
	EState	   *estate;				/* the values of the parameters the quals read, NULL for none */
} SiftSrcFoldArgs;

/* The source of the columns of in, over the rows that pass quals (NULL: all); texts: the batch quals of the fold, whose text quals a source may test on a unit's dictionary (NULL: none) */
struct SiftAggBq;
typedef SiftAggSource *(*SiftSrcOpen) (void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts);

extern SiftSrcFold *sift_srcfold_new(const SiftSrcFoldArgs *a, MemoryContext cx);
/* Opens the source, folds every batch of it and closes it, unless no fact row joins (sift_agg_star_joins_none); the fold can run again (a morsel of a parallel scan) */
extern void sift_srcfold_run(SiftSrcFold *f, SiftSrcOpen open, void *open_arg);
/* A source the fold keeps open across runs, and one run over it: a parallel participant reopens nothing between its morsels, the caller closes the source */
extern SiftAggSource *sift_srcfold_open(SiftSrcFold *f, SiftSrcOpen open, void *open_arg);
/* No fact row joins the star join of the fold: a run reads no source */
extern bool sift_srcfold_joins_none(const SiftSrcFold *f);
extern void sift_srcfold_drain(SiftSrcFold *f, SiftAggSource *src);
/* The group the emit of a parallel morsel folds its batches into: an argument only aggregates with a FILTER take is derived for the rows those FILTERs keep, as when the fold folds into its group */
extern void sift_srcfold_set_into(SiftSrcFold *f, struct SiftAggGroup *into);
/* The last run of this source is over: after the last source of the star join, the rows of a RIGHT or FULL join's dimensions that no row matched are given, once */
extern void sift_srcfold_finish(SiftSrcFold *f);
extern void sift_srcfold_unmatched(SiftSrcFold *f);
/* A text-hit chunk of the scan: the statistics count it and its TIDs */
extern void sift_srcfold_count_chunk(struct SiftAggScanStats *stats, const struct SiftTidBridge *bridge);
/* The columns the fold reads (the score of a text hit among them, as SIFT_AGG_SCORE_ATTNO) and the folding of a batch whose vectors are those, in that order: for a caller that has the rows already
 * (and counts them in the statistics: a run counts the rows of the granules its source read) */
extern const SiftAggInput *sift_srcfold_input(const SiftSrcFold *f);
extern void sift_srcfold_batch(SiftSrcFold *f, const SiftAggBatch *b);
/* The heap addresses of the rows of the batch the fold is folding: what its emit reads to tell the rows it keeps */
extern const uint64 *sift_srcfold_tags(const SiftSrcFold *f);

/* The arms of a cohort (agg/fuse/ffi.h) read the same relation with the same keys: each arm folds its rows into its groups, those its gate takes; args gives the relation, quals and estate */
extern void sift_srcfold_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, const SiftSrcFoldArgs *common, SiftSrcOpen open, void *open_arg);

/* ... or, with nvals, to the values of a list (ascending, within lo and hi): a source with a point directory of the column reads the units that list them */
typedef struct SiftSrcBound
{
	int			slot;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	int			nvals;
	const int64 *vals;
	bool		isnull;			/* a bound of a range of an OR: the column IS NULL */
} SiftSrcBound;

extern int	sift_srcfold_bounds(const SiftAggVexpr *quals, SiftSrcBound *out);

extern int	sift_srcfold_range(const SiftAggVexpr *quals, int set, int range, SiftSrcBound *out);

/* The clauses an index scan's keys say, as conjuncts over the heap attributes (Vars of varno 1) of the table of index: scan keys on a column of the index that is no attribute of the table are refused */
extern List *sift_srcfold_scankey_quals(Relation index, ScanKey keys, int nkeys);
/* The clauses of an index qual (Vars of INDEX_VAR, and the attributes of a table the index quals of a sift_table name the same way) over the heap attributes of host, as Vars of varno 1 */
extern List *sift_srcfold_heap_quals(Relation host, const List *indexqual);

#define HEAR_FUNCTION	"col_track_old_rows"
#define HEAR_EVENT(e)	(1 << (e))
#define HEAR_BOTH		(HEAR_EVENT(0) | HEAR_EVENT(1))

/*
 * The triggers of an index are the rows of pg_trigger that it depends on (NORMAL): for each table whose statements it must hear, an AFTER DELETE and an AFTER UPDATE (an internal trigger gets
 * its oid appended to its name, so they are found by what the index depends on). Those tables are the table of the index and, for a statement trigger, every table above it: a statement on
 * a partitioned or an inheritance parent fires the triggers of the parent alone, and the transition table of the parent holds the old rows of all its children (a row trigger fires on the child
 * itself, so track_changes = ctid has the table of the index alone). The index depends on them, and not they on it, because DROP INDEX CONCURRENTLY refuses to start once a transaction id is
 * assigned and deletes what depends on the index first: an index nothing depends on drops, and sift_col_track_hook removes the triggers in the transaction that deletes the index (or a worker a
 * moment later, when a table is in use: track_drop.c). REINDEX CONCURRENTLY swaps the dependencies of the old and the new index, so the triggers follow the index that stays. Each is checked to be
 * what the option created: calling the function, a statement trigger, always enabled. The identity of an event is the xmin of the catalog rows of its triggers, which any change to a row (disabling
 * and enabling it again, a rename) makes another.
 */
typedef struct HearTrig
{
	Oid			oid;
	Oid			relid;
	NameData	name;
	int			events;			/* HEAR_EVENT(0): AFTER DELETE, HEAR_EVENT(1): AFTER UPDATE; both for the one trigger of an index of format major 2 */
	bool		shape;			/* calls the function as the index's format makes its triggers (row or statement, AFTER, not deferrable): one of another format is replaced */
	bool		ok;
	bool		origin;			/* what ok says, but enabled for the origin only (ENABLE TRIGGER) */
	uint32		witness;
	bool		frozen;
} HearTrig;

/* What the triggers of an index are for one event: [0] AFTER DELETE, [1] AFTER UPDATE */
typedef struct Hear
{
	int			n;
	bool		whole;			/* one on each table that must be heard, none on another */
	bool		ok;				/* whole, each as the option made it */
	bool		origin;			/* whole, each as the option made it or enabled for the origin only, and one of them so */
	uint32		witness;
	bool		frozen;
} Hear;

typedef struct HearPlan
{
	List	   *make;
	List	   *enable;
	List	   *drop;
	bool		bad;
} HearPlan;

extern List *sift_col_hear_find(Relation index, bool row);
extern void sift_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear h[2]);
extern bool sift_col_hear_lock_briefly(Oid relid, LOCKMODE mode);
extern Relation sift_col_open_heap_briefly(Relation index, LOCKMODE mode, const char *what);
extern void sift_col_hear_create(Relation heap, Relation index);
extern void sift_col_hear_drop_all(Relation index);
extern HearPlan sift_col_hear_plan(Relation heap, Relation index, List *trigs);
extern bool sift_col_hear_plan_empty(const HearPlan *plan);
extern bool sift_col_hear_apply(Relation heap, Relation index, const HearPlan *plan);

/*
 * Evidence about a concurrent-reindex or pg_repack swap origin and its triggers, collected from one open of the origin index.
 * trigs is read using the caller's row mode; h[2] is evaluated against the copy's expected event shape.
 */
typedef struct SiftSwapOrigin
{
	Oid			origin;
	bool		ric;
	bool		in_service;
	bool		tracks_addresses;
	bool		ctid;
	bool		whole;			/* origin's own triggers cover every table origin must hear */
	Hear		h[2];			/* origin's triggers evaluated against copy's expected shape */
	bool		per_event_shape;	/* every trigger matches copy's row/statement shape and is single-event */
	Oid			first_trigger;	/* first trigger OID when origin has triggers, else InvalidOid */
} SiftSwapOrigin;

extern bool sift_col_hear_may_make(Relation heap, Relation index, bool concurrent);
extern void sift_col_hear_remove(Relation index);
extern void sift_col_hear_defer_swap(Oid origin, Relation copy);
extern bool sift_col_swap_origin_evidence(Relation heap, Relation index, bool row, SiftSwapOrigin *out);

#define SIFT_KEYSTORE_AM_NAME		"sift_values"
#define SIFT_KEYSTORE_LABEL			"sift_values"
#define SIFT_KEYSTORE_MAX_CODES		(UINT64CONST(1) << 30)	/* keys of one store: a code is 32 bits (all ones: no code) */

/* The store of the column of the table: found by its dependency on the table, else adopted by its name (a restored dump has no dependency), else made; the index depends on it */
/* Adds the store of the column of the table to the needs of an index, which sift_keystore_ensure_all ensures */
extern List *sift_keystore_need(List *needs, Relation heap, AttrNumber attno);
/* sift_keystore_ensure of each need once, in the order of the OIDs of the tables: two indexes that need the same stores lock their tables in one order, and do not deadlock */
extern void sift_keystore_ensure_all(List *needs, Relation index);
/* The store of the column, InvalidOid when there is none */
extern Oid	sift_keystore_find(Relation heap, AttrNumber attno);
/* Whether a relation is a scope key store */
extern bool sift_keystore_is_store(Oid relid);

/* The hooks of src/core/ops.c: the library loads (the transaction callback that drops a store with its last index), an index is being dropped */
typedef struct SiftDropStats
{
	uint64		events;
	uint64		owners;
	uint64		deferred;
	uint64		unique_heaps;
	uint64		cleanups;
	uint64		runs;
	uint64		temp_read;
	uint64		temp_written;
	uint64		queued;
	uint64		peak_bytes;
} SiftDropStats;

extern SiftDropStats sift_drop_stats;
extern void sift_keystore_note_drop(Oid heapoid);
extern bool sift_keystore_finish_drops(void);

/*
 * The keys of a store (col/keystore/run.c). A store is opened with a lock for the length of the call that uses it; the view of its keys
 * is kept by the backend and read up to the newest run when it is asked for.
 */
typedef struct SiftKeyStore SiftKeyStore;
struct SiftCDict;

extern SiftKeyStore *sift_keystore_open(Oid store, LOCKMODE lock);
/* ... the runs of an epoch: a 5.x store reached the epoch of its compactions, a store 6.0 writes has epoch 0 */
extern void sift_keystore_close(SiftKeyStore *ks);
/* map[i] = the code in the store of the key i of the batch; the keys it has not got are appended as one run; returns how many were */
extern uint32 sift_keystore_intern(SiftKeyStore *ks, const struct SiftCDict *batch, const SiftCcPolicy *pol, uint32 *map);

/* The view up to the newest run (sift_keystore_find_code looks in the view as it was last refreshed: a reader refreshes once), and the code of a string in it, -1 when the store has none */
extern void sift_keystore_refresh(SiftKeyStore *ks);
extern int64 sift_keystore_find_code(SiftKeyStore *ks, const char *s, uint32 len);
/* Resolves the journal words[0..nwords) against each run of the store; false if matches pass limit */
extern bool sift_keystore_word_codes(SiftKeyStore *ks, const int64 *words, uint32 nwords, int64 **out, uint32 *nout, uint32 *cap, bool *all_matched, uint32 limit);

/* The string of a code, after reading the runs again when the view has fewer codes; valid until the store is read again */
extern const char *sift_keystore_string(SiftKeyStore *ks, uint32 code, uint32 *len);

#endif	/* SIFT_COL_FFI_H */
