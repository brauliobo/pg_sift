/*
 * col/api/rel.h - the shared sift_col relation cache and access method interface.
 */
#ifndef SIFT_COL_REL_H
#define SIFT_COL_REL_H

#include "access/amapi.h"
#include "access/genam.h"
#include "access/transam.h"
#include "executor/execdesc.h"
#include "datatype/timestamp.h"

#include "col/pg.h"
#include "col/api/schema.h"
#include "col/am/format_ops.h"
#include "core/memtrack.h"
#include "core/range.h"
#include "core/visibility/visibility.h"
#include "col/scope/scope.h"

/* The relcache entry's amcache: leaves, shredder, insert hint and a scratch context for aminsert */

typedef struct SiftColRel
{
	SiftColRelHeader hdr;		/* first: sift_col_ops reads the format of the relcache entry from it */
	SiftColSchema *schema;
	SiftColIndexMeta meta;		/* cols point into schema->cols; stats zero */
	bool		out;			/* the metapage said the index is out of service when this state was made (core/quarantine/quarantine.h); the invalidation of the worker that sets the flag makes it again */
	int			natts;			/* the attributes of the index, the INCLUDE columns after the key ones */
	int			nkeyatts;		/* the key attributes: the ones the scan keys, the unique check and key_order's automatic choice read */
	int16	   *attlen;			/* [natts + 1] typlen and typbyval of each attribute: the image of an opaque leaf is cut by them */
	bool	   *attbyval;
	int			derived_first;	/* the first leaf after the attributes, where connection or scope leaves start */
	int			scope_first;	/* the leaves from this id on are the derived keys of the scopes (SIFT_COLD_SCOPE); none when it is ncols */
	int			nscope;			/* scopes of the index (col/scope/scope.h) and the leaf of each */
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
extern Oid	sift_col_repack_origin(Relation rel);
extern void sift_col_row_key_check(Relation index);
extern void sift_col_row_key_prepare(Relation heap, Relation index);
extern bool sift_col_row_key_notnull(Relation heap, AttrNumber att);
extern Oid sift_col_primary_key(Relation heap, AttrNumber *pk);
extern Oid sift_col_row_key_unique(Relation heap, AttrNumber att);
extern AttrNumber sift_col_unique_key_att(Oid index, bool *primary);
extern AttrNumber sift_col_row_key_attno(Relation index, Relation rel);
extern AttrNumber sift_col_index_attno_in(Relation index, int att, Relation rel);
extern void sift_list_lookup_check_type(Oid heap, const char *col);
extern void sift_col_prepare_connect(Node *parse);
/* The option track_changes (col/f1/track/track.c): why the table is one a statement trigger cannot hear, the triggers and the baseline, their removal, the reconcile after ALTER INDEX, and whether the log may be taken for complete */
extern const char *sift_col_track_deaf(Relation heap);
extern bool sift_col_track_awaits_update(void);
extern void sift_col_track_init(void);
extern void sift_col_track_dropping(Oid indexoid, Oid heapoid, bool concurrent);
extern Oid sift_col_track_function(bool missing_ok);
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
extern bool sift_col_track_clean_orphans(Oid heapoid);
extern void sift_col_track_orphans_main(Datum main_arg);
extern void sift_col_track_delete_trigger(Oid trigger);
extern const char *sift_col_row_key_why(Relation heap, Relation index, AttrNumber *pk);
extern bool sift_col_track_incomplete(Relation index);
extern void sift_col_track_check(Relation heap, Relation index);
extern void sift_col_track_install(Relation heap, Relation index, bool concurrent);
extern void sift_col_drain_writers(Oid relid, LOCKMODE mode);
extern void sift_col_ric_record(Oid copy, Oid am);
extern Oid sift_col_ric_origin(Relation index);
extern Oid sift_col_swap_origin(Relation heap, Relation index, bool triggered);
extern void sift_col_track_rechain(Oid relid);
extern void sift_col_track_reconcile(Relation index);
extern void sift_col_f1_track_reconcile(Relation index);
extern Datum sift_col_f1_track_old_rows(PG_FUNCTION_ARGS);
extern bool sift_col_track_ok(Relation index, Relation heap, Snapshot snap);
extern uint64 sift_catalog_memo_hits;
/* The journal index of a relation of pairs that this transaction made, whose log is complete for the snapshots taken from the command after it (sift_col_track_made: the writers of the relation are held out) */
extern void sift_col_track_made(Oid index);
extern bool sift_col_track_made_before(Oid index, Snapshot snap);
extern bool sift_col_track_rebaseline(Relation index, Relation heap);
extern void sift_col_track_ask(Relation index, Relation heap);
extern bool sift_col_track_rearmable(Relation index, Relation heap);
extern bool sift_col_track_rearm(Relation index, Relation heap);
extern void sift_col_track_worker_main(Datum main_arg);
/* An UPDATE wrote the version at newtid with these index values: the tombstones of the entries of the key that it replaces (col/f1/supersede.c); speculative_stmt: the statement has an ON CONFLICT clause */
extern bool sift_col_updates_supersede(void);
extern bool sift_col_writing(void);
extern bool sift_col_ends_rows(Oid heapoid);
extern CommandId sift_col_stmt_cid(void);
extern bool sift_col_is_speculative(Relation heap, ItemPointer newtid);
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
extern PGDLLIMPORT int64 sift_col_hf_block_hits;
/* The immutable segments the lookup of the dead addresses of this backend's statements opened (tests) */
extern PGDLLIMPORT int64 sift_col_dead_segments;
/* The addresses of dead rows the probes of compact order blocks listed (tests) */
extern PGDLLIMPORT int64 sift_col_probe_dead;

extern bool sift_cluster_advice;
/* A NOTICE for each cap of the options (cube(...) groups per unit, key_columns) that leaves 10% of the units or more without a histogram or the keys of a leaf; after a build and a refresh */
/* What the build says about an index, in one NOTICE (col/f1/build/choices.c): the kinds of rows it derives, as bits */
#define SIFT_CHOICE_AUTO	1
#define SIFT_CHOICE_ADVICE	2
#define SIFT_CHOICE_CAP	4
#define SIFT_CHOICE_ACTION	8
#define SIFT_CHOICE_ALL		15
typedef void (*SiftChoiceFn) (void *ctx, const char *id, const char *value);
extern void sift_col_choices_say(Relation heap, Relation index, int kinds, bool build);
extern void sift_col_option_error(const char *option, const char *value, const char *err) __attribute__((noreturn));
extern const char *sift_col_final_name(Relation index);
extern const char *sift_col_index_ref(Relation index);	/* quoted where it needs it, for a statement in a hint */
extern void sift_col_caps(Relation index, SiftChoiceFn add, void *ctx);
extern char *sift_col_key_cut_note(Relation index);
extern double sift_col_leaf_rows_per_value(Relation index, const SiftColDef *def, double rows);
/* The default of key_columns (col/f1/keycols/keycols.c): before a build, the columns chosen and written to the option (true: the build keeps the choice and says so); after it, those that hold a key list or bitmap in half of the units, and a NOTICE */
#define SIFT_COL_AUTO_KEEP_PCT	50		/* a column that holds no key list or bitmap in this share of the units, or more, is not kept; the cube answers a column it holds in as many */
extern bool sift_col_auto_keys(Relation heap, Relation index);
extern bool sift_col_options_key_order_auto(Relation index);
/* The column is the key of a foreign key of the table, or alone unique (not a partial index) */
extern bool sift_attr_is_fk(Relation heap, AttrNumber attno);
extern bool sift_attr_is_unique(Relation heap, AttrNumber attno);
extern bool sift_col_key_order_auto_pending(Relation index);
extern bool sift_col_paths_unresolved(Relation index);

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
/* a column name that looks rewritten often (a timestamp of the last change, a counter, a version): an UPDATE of it is not a HOT update while the index covers it (col/f1/build/build.c) */
#define SIFT_COL_AUTO_ADD_PCT	40		/* a merge of every segment adds a key list to a column the cube holds in fewer of the units than this; the report drops one it holds in SIFT_COL_AUTO_KEEP_PCT or more, so a column that sits between is not added and dropped in turn */
extern bool sift_col_redecide_busy(Relation index);
extern void sift_col_auto_redecide(Relation index);
/* paths = 'auto' (col/f1/keycols/keycols.c, col/suggest.c): before a build, the paths read from a sample of the jsonb documents and written to the option as 'auto: spec' */
#define SIFT_COL_AUTO_PATHS_SAMPLE	2000
extern void sift_col_auto_paths(Relation heap, Relation index, const SiftColSample *sample);
/* preagg = 'auto' or none (col/f1/keycols/keycols.c): before a build of an index with more plain columns than the cube holds, the columns ranked by data and written to the option as 'auto: a, b' */
extern void sift_col_auto_cube(Relation heap, Relation index);
/* rollup_columns = 'auto' (col/f1/keycols/keycols.c): the columns whose combinations fit the rollup of the rows of a unit, written to the option as 'auto: a, b' */
extern void sift_col_auto_rows(Relation heap, Relation index);
/* array_lengths = auto (col/f1/keycols/keycols.c): written as on for an index with an array column, before the build */
extern void sift_col_auto_arrlen(Relation index);
/* Before a build with order_array_columns unset or 'auto': the columns that get the global order array, written to the option */
extern void sift_col_auto_gorder(Relation heap, Relation index, bool layout);
extern const char *sift_col_group_reason(Relation heap, Relation index, const char *name);
extern void sift_col_auto_point(Relation heap, Relation index);
extern bool sift_col_list_has(const char *list, const char *name);	/* an option list of column names ('a, b' or 'auto: a, b') names the column */
extern void sift_col_set_option(Relation index, const char *name, const char *value);
extern void sift_col_set_options(Relation index, List *defs);
extern bool sift_cschema_same_leaves(const SiftColSchema *old, const SiftColSchema *cur, TupleDesc desc);
extern bool sift_col_rekey(Relation index, int attno, const char *from, const char *to);
extern char *sift_col_suggest_spec(Relation heap, AttrNumber attno, const char *col, int count, int *ncols, int *ngroups, const SiftColSample *sample);
extern const char *sift_col_options_paths_raw(Relation index);
extern bool sift_col_paths_auto(const char *opt);
extern bool sift_col_paths_redecide(Relation index);
extern void sift_col_auto_keys_report(Relation index);
/* The columns the default of key_columns looks at: a foreign key or *_id column of those types that is not unique, and a column that is unique alone */
extern bool sift_col_key_shaped(Relation heap, Relation index, const SiftColSchema *schema, const SiftColDef *d);
/* ... of the heap column hatt itself (the keys of a sift_table's columns: the leaf's attno) */
extern bool sift_col_key_attr(Relation heap, AttrNumber hatt, const SiftColSchema *schema, const SiftColDef *d);
extern bool sift_col_leaf_unique(Relation heap, Relation index, const SiftColDef *d);
/* The statistics of column hatt of the heap: distinct values, |correlation| with the order of the rows (1 without that statistic), width; false without statistics (col/f1/keycols/stats.c) */
extern bool keycols_col_stats(Relation heap, AttrNumber hatt, double *ndistinct, double *corr, int32 *width);
/* The first column of an index on a table shaped like a denormalised copy (a tenant or group key before the entity it was copied by): the key the build cuts and orders by, or NULL (col/f1/keycols/keycols.c) */
extern const char *sift_col_scope_key(Relation heap, Relation index, bool build);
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
extern int	sift_test_col_floor_sbs;		/* sift.test_col_floor_sbs: the superblocks a promotion or merge must reach for sift.col_unit_floor to apply (0 = 16) */
#endif

/* Raises ERRCODE_INVALID_PARAMETER_VALUE unless value is a preagg option ("default", "off", "cube(dim: measure, ...; ...)"), as far as it can tell without the index */
extern void sift_col_validate_preagg(const char *value);
extern void sift_col_validate_rollup(const char *value);
extern void sift_col_validate_rollup_dims(const char *value);
extern void sift_col_validate_rollup_leaves(const char *value);
extern void sift_col_validate_rollup_columns(const char *value);
extern void sift_col_validate_calendar_columns(const char *value);
extern void sift_col_validate_order_array_columns(const char *value);
extern void sift_col_validate_order_layout(const char *value);
extern void sift_col_validate_order_array_group(const char *value);
extern void sift_col_validate_hll_columns(const char *value);
extern void sift_col_validate_sketches(const char *value);
extern void sift_col_validate_skip_index(const char *value);
extern void sift_col_validate_buckets(const char *value);
extern void sift_col_validate_point_tid_columns(const char *value);
extern void sift_col_validate_track_changes(const char *value);
extern void sift_col_validate_connect(const char *value);
extern void sift_col_validate_scope(const char *value);
extern void sift_col_validate_projection(const char *value);
extern void sift_col_validate_key_order(const char *value);
extern void sift_col_validate_time_slice(const char *value);

/* One column of key_order: "name [ASC | DESC] [NULLS FIRST | NULLS LAST]"; flags as SIFT_KEY_* of core/range.h (NULLs go where PostgreSQL puts them when not said: last for ASC, first for DESC) */
typedef struct SiftKeyOrderItem
{
	char	   *name;
	uint8		flags;
} SiftKeyOrderItem;

/* Parses into items (room for SIFT_KEY_ORDER_MAX) and *n. Table keys default to NULLS LAST for either direction. Returns a syntax error or NULL. */
extern const char *sift_key_order_parse(const char *text, SiftKeyOrderItem *items, int *n, bool table);
extern const char *sift_skip_index_syntax(const char *value);
extern void sift_col_validate_count_columns(const char *value);
extern void sift_col_validate_return_columns(const char *value);
/* Whether attribute a (leaves of it, a shredded jsonb or not) is a text, varchar or uuid column a tuple scan can return */
extern bool sift_col_returns_str(TupleDesc desc, int a, int nleaves, bool json);
/* Raises ERRCODE_INVALID_PARAMETER_VALUE unless value is a compression option ("policy" or "policy; column=policy; ...") */
extern void sift_col_validate_compression(const char *value);
/* The storage class of a type the table AM holds as one leaf (false: not natively); the scale of a numeric(p, s) leaf that is one INT leaf, p <= 18 and 0 <= s <= 18 (false: it is not) */
extern bool sift_col_leaf_store(Oid typid, SiftColStore *store);
extern int32 sift_col_att_typmod(Form_pg_attribute att);
extern bool sift_col_numeric_scale(Form_pg_attribute att, uint8 *scale);
/*
 * The leaves of one attribute of a sift_col index (col/types.c): defs[0 .. result) with the type, storage class, scale, lanes, lane and path set;
 * the caller sets id and attno (parent is -1). A range or network column also gets the lanes of its containment operators (col/shape.c). defs has room for SIFT_COL_MAX_LANES. arrlen: an array keeps its lengths as two lanes (option array_lengths). ERROR for a type the engine does not hold.
 */
/* An array type proper (not int2vector, oidvector, a range or a domain): only its image has lengths */
extern bool sift_col_is_array_type(Oid typid);
extern int	sift_col_att_leaves(Form_pg_attribute att, SiftColDef *defs, int arr);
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
extern uint16 sift_col_index_oid_format(Oid indexoid);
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
extern bool sift_col_numeric_key_exact(int scale, Datum value, int64 *key);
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
/* The ExecutorStart and ExecutorFinish hooks of the access method (col/am/exec_hooks.c) */
extern void sift_col_executor_init(void);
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
extern void sift_col_am_init(void);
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
extern PGDLLIMPORT int sift_test_col_log_max_read;	/* sift.test_col_log_max_read: the newest column format whose tombstone log is opened (0 = the build's own); a newer log is refused */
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
extern MemoryContext sift_col_plan_cache_memo(uint64 *epoch);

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

static inline HTAB *
sift_col_plan_cache_memo_htab(HTAB **table, uint64 *epoch, MemoryContext cx, uint64 plan,
							  const char *name, Size keysize, Size entrysize, long max_entries)
{
	if (*epoch != plan || *table == NULL || hash_get_num_entries(*table) >= max_entries)
	{
		HASHCTL		ctl = {.keysize = keysize, .entrysize = entrysize, .hcxt = cx};

		if (*epoch == plan && *table != NULL)
			hash_destroy(*table);
		*table = hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		*epoch = plan;
	}
	return *table;
}

typedef struct SiftPlanRelKey
{
	Oid			relid;
	bool		is_table;
} SiftPlanRelKey;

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

/* The strategies past those of a b-tree, 30 and 31 the last of the operator classes of sift_col (col/am/preds.h has the others): 30 ? (jsonb_exists) of sift.col_jsonb_ops, answered by an index of format major 2 from the rows each granule keeps of a key (SIFT_ENC_KEY_*); 31 && of sift.col_array_ops, of which the index gives the rows whose array is not NULL and the executor tests the rest */
#define COL_STRAT_JSONB_EXISTS	30
#define COL_STRAT_ARRAY_OVERLAP	31
/* Not an operator of a class: the key of the aggregate scan of format major 2 (agg/) for jsonb_typeof(document -> key) = type, whose argument is an int8 made by COL_JSON_TYPE_ARG */
#define COL_STRAT_JSONB_TYPE	32
#define COL_JSON_TYPE_ARG(leaf, mask)	((((int64) (leaf)) << 16) | (mask))
#define COL_JSON_TYPE_LEAF(arg)			((int) ((arg) >> 16))
#define COL_JSON_TYPE_MASK(arg)			((uint32) ((arg) & 0xFFFF))
/* Not an operator of a class either: the key of the aggregate scan of format major 2 for jsonb_array_length(document [-> key]) <op> n, an int8 made by COL_JSON_LENGTH_ARG of the group leaf of the list, the b-tree strategy (COL_STRAT_NE for <>) and the int4 n */
#define COL_STRAT_JSONB_LENGTH	33
#define COL_JSON_LENGTH_ARG(leaf, strat, n)	((((int64) (leaf)) << 36) | (((int64) (strat)) << 32) | (int64) (uint32) (n))
#define COL_JSON_LENGTH_LEAF(arg)			((int) ((arg) >> 36))
#define COL_JSON_LENGTH_STRAT(arg)			((int) (((arg) >> 32) & 0xF))
#define COL_JSON_LENGTH_N(arg)				((int32) (uint32) (arg))

#endif							/* SIFT_COL_REL_H */
