#ifndef SIFT_COL_PG_H
#define SIFT_COL_PG_H

#include "access/tupdesc.h"
#include "fmgr.h"
#include "nodes/nodes.h"
#include "col/col.h"
#include "core/range.h"
#include "access/genam.h"
#include "access/skey.h"
#include "executor/tuptable.h"
#include "storage/buf.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

/*
 * Per leaf (ncols entries, memoized per backend, valid until the index changes or the memo of 8192 indexes is dropped): what the zones and dictionaries of the immutable segments say, no chunk read.
 * The statistics are of the segments a read reads: the entity segments, or, with scope, the scope segments of an index that has a scope (NULL for an index that has none): their units are
 * cut by the scope key and the time, so their zones and sections are not those of the entity units.
 */
extern const SiftColLeafStats *sift_col_leaf_stats(Relation index, bool scope);
/* The sample of the unit zones of the integer leaves (same memo and validity as sift_col_leaf_stats) */
extern const SiftColZones *sift_col_zones(Relation index, bool scope);

/* What the planner takes of an index with its meta (sift_col_index_meta): the memos of the two functions above for the directory it read */
typedef struct SiftColLeafMemo
{
	const SiftColLeafStats *leaves;
	const SiftColLeafStats *scope_leaves;	/* the same of the scope segments; NULL: the index has none */
} SiftColLeafMemo;
/*
 * The leaf list and statistics of a sift_col index (allocates in CurrentMemoryContext; the stats read the directory and the visibility map).
 * With memo, the leaf statistics of the same directory read come with it.
 */
extern SiftColIndexMeta *sift_col_index_meta(Relation index, SiftColLeafMemo *memo);
/* A hash of what decides the sections a unit is written with: the options preagg, rollup and cube_minmax, and sift.col_format_minor */
extern uint32 sift_col_pagg_hash(Relation index);

/* Just the leaf list (cached in the relcache entry: no I/O), same struct with zero stats */
extern const SiftColIndexMeta *sift_col_index_defs(Relation index);
extern const char *sift_col_leaf_name(Relation index, const SiftColDef *def);

/*
 * The expression of index attribute attno (1-based): a Var with varno 1 for a plain column, else the index expression as stored
 * (varno 1, ready for ChangeVarNodes). Allocates in CurrentMemoryContext.
 */
extern Node *sift_col_att_expr(Relation index, int attno);

/* The format's type tag of a PostgreSQL type (OTHER for one the tags do not name), and the type a leaf yields to SQL (desc: the relation the leaf's attno refers to) */
extern uint8 sift_col_type_of_oid(Oid typid);
/* The int8 value of an int2, int4 or int8 datum; false for any other type */
extern bool sift_col_int_datum(Oid typid, Datum d, int64 *out);
extern Oid	sift_col_def_typid(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_path(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_type(TupleDesc desc, const SiftColDef *def);

/* Is relam the sift_col access method (the catalog lookup is cached) */
extern bool sift_col_is_index(Relation index);
extern bool sift_col_is_index_oid(Oid indexoid);
extern Oid	sift_col_am_oid(void);
/*
 * The index of an SQL function that is given its oid, with its table locked first in the same mode (the lock order of the statements: DROP TABLE and
 * ALTER TABLE lock the table and then its indexes, so a function that held the index and asked for the table would deadlock with them); an error where it
 * is no sift_col index
 */
extern Relation sift_col_open_index(Oid indexoid, LOCKMODE lock);
/* The same for an inspector (AccessShareLock): the caller must be able to look at the table (core/inspect.c); bm25_use: the function that does the same for a sift index, or NULL */
extern Relation sift_col_open_inspect(Oid relid, const char *bm25_use);

extern PGDLLIMPORT int sift_col_format_minor;	/* the minor of the segments written: 4, or 3 to stay readable by 3.0 */

/* ---------------------------------------------------------------------------
 * 4. Shred adapter (col/jsonb.c): the index's jsonb attributes, shredded by col-json's col/shred/shred.h
 * ------------------------------------------------------------------------- */

typedef struct SiftColShredAdapter SiftColShredAdapter;

/* The same for a paths specification over the first natts attributes of a tuple descriptor (a sift_table's declared paths) */
extern SiftColShredAdapter *sift_col_shred_create_for(MemoryContext mcxt, TupleDesc desc, int natts, const char *paths);
extern void sift_col_shred_reset_keys(SiftColShredAdapter *a);
extern void sift_col_shred_keep_payloads(SiftColShredAdapter *a);
/* All the shredded attributes of one tuple (values/isnull as the index build gives them, indexed by attribute) into row->val / row->elem, whose leaf ids start at first[attno]; the values own their bytes in mcxt, past the next row */
extern void sift_col_shred_row(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt);
/* The same read as the SQL of a query reads the values */
struct SiftShredRecheck;
extern void sift_col_shred_row_rc(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt,
								  struct SiftShredRecheck *rc);

/* ---------------------------------------------------------------------------
 * 5. Options and SQL entry points (PG_FUNCTION_INFO_V1 are in core/handler.c)
 * ------------------------------------------------------------------------- */

/* The values of the option dict_lookup: auto stores the dictionaries of the leaves a lookup structure reads (point_tid_columns, key_columns, return_columns) */
enum
{
	SIFT_COL_DICT_AUTO,
	SIFT_COL_DICT_ON,
	SIFT_COL_DICT_OFF
};

/* The values of the option array_lengths: the build writes on for an index with an array column (auto is an index built before it, which keeps the images alone) */
enum
{
	SIFT_COL_ARRLEN_AUTO,
	SIFT_COL_ARRLEN_ON,
	SIFT_COL_ARRLEN_OFF
};

typedef struct SiftColOptions
{
	SiftMaintOptions maintenance;
	int			compact_l0_threshold;
	double		dead_scale_factor;
	int			write_buffer_limit;	/* kB */
	int			paths;			/* offset of the shredder's "paths" string, 0 = none */
	int			compression;	/* offset of the "compression" string, 0 = auto */
	int			preagg;			/* offset of the "preagg" string (docs/COL-PREAGG.md), 0 = default */
	int			buckets;		/* offset of the "buckets" string (the bins of the element cubes, format major 2), 0 = none */
	int			rollup;			/* the older name of rollup_leaves: am_col_amoptions copies its offset to rollup_leaves when that is empty */
	int			rollup_leaves;	/* offset of the "rollup_leaves" string (the dims of the element rollups, docs/COL-PREAGG.md), 0 = automatic */
	int			calendar_columns;	/* offset of the "calendar_columns" string (the date and timestamp columns that get calendar cells in every unit, docs/COL-PREAGG.md section 2; column format minor 8), 0 = none */
	int			rollup_dims;	/* the older name of rollup_columns, copied the same way */
	int			rollup_columns;	/* offset of the "rollup_columns" string (the columns of the rollup of the rows of a unit, docs/COL-PREAGG.md; column format minor 8), 0 = none */
	bool		rollup_on_demand;	/* a SELECT that scans a unit for lack of its rollup asks for a refresh (docs/COL-PREAGG.md section 7) */
	int			return_columns;	/* offset of the "return_columns" string (the text, varchar and uuid columns an index-only scan returns), 0 = none */
	int			key_columns;	/* offset of the "key_columns" string, 0 = not set */
	int			key_cut;		/* offset of the "key_cut" string, 0 = none */
	int			key_cut_rows;	/* ignored since 5.0: parsed so that a stored value and a dump load, never read */
	int			order_columns;	/* ignored since 5.0: parsed so that a stored value and a dump load, never read */
	int			hll_columns;	/* offset of the "hll_columns" string, 0 = none */
	int			sketches;		/* offset of the "sketches" string (format major 2: kll and hll groups), 0 = none */
	int			skip_index;		/* offset of the "skip_index" string (format major 2: the columns that get a Bloom or trigram skipping index), 0 = none */
	int			time_slice;		/* offset of the "time_slice" string (format major 2: N-epoch partitioning interval), 0 = off */
	int			point_columns;	/* ignored since 5.0: parsed so that a stored value and a dump load, never read */
	int			count_columns;	/* offset of the "count_columns" string, 0 = none */
	int			point_tid_columns;	/* offset of the "point_tid_columns" string, 0 = none */
	int			track_changes;		/* offset of the "track_changes" string (the column that identifies a row: the index replaces the older entries of a row when it is updated), 0 = off */
	int			connect;		/* offset of the "connect" string (the parent index this one is connected to, col/f1/conn/conn.h), 0 = none */
	int			scope;			/* offset of the "scope" string (the derived keys of the index, col/scope/ffi.h), 0 = none */
	int			list_lookup;
	int			projection;		/* offset of the "projection" string (the named projections the index holds or serves, sift.projection_index), 0 = none */
	int			array_lengths;	/* SIFT_COL_ARRLEN_*: the arrays of the index keep their cardinality and array_length(x, 1) as two integer lanes */
	int			dict_lookup;	/* SIFT_COL_DICT_*: which dictionaries of many strings are stored with the order of their strings, to be searched in place (column format minor 14) */
	int			order_layout;	/* offset of the "order_layout" string (the layout of the global orders, col/f1/gorder/gorder.h), 0 = auto */
	int			order_array_group;	/* offset of the "order_array_group" string (the column the global orders are grouped by), 0 = none */
	int			order_array_columns;	/* offset of the "order_array_columns" string, 0 = none */
	int			key_order;		/* offset of the "key_order" string, 0 = none */
	int			ko_lead;		/* what key_order stands for (am_col_amoptions), offsets of its columns: the first ... */
	int			ko_last;		/* ... the last (order_array_columns) ... */
	int			ko_group;		/* ... the first of 'group, key' (order_array_group; a cut by the group and its point directory made count(*) of one group 5 to 18 times dearer and a global ORDER BY .. LIMIT 4 to 12 times) ... */
	bool		ko_auto;		/* ... all of it chosen by the build with key_cut ('auto: a[, b]'): the directory and key_cut are the build's, not key_order's */
	int			ko_n;			/* ... and how many columns key_order lists (at most SIFT_KEY_ORDER_MAX), at offsets ko_name[0 .. ko_n) */
	int			ko_name[SIFT_KEY_ORDER_MAX];
	uint8		ko_flags[SIFT_KEY_ORDER_MAX];	/* how each is ordered: SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST (format major 2 only) */
	int			ko_key;			/* ... the column of a key_order of one column (key_cut and point_tid_columns); all 0 while key_order is not set */
	bool		cube_minmax;	/* the cube of every unit written from now on also holds min and max of each integer measure per group (column format minor 7) */
	bool		key_table;		/* the segments written from now on keep a key table of each key_columns leaf where it fits 3% of the segment */
	int			superunit;		/* units per superunit summary of the segments written from now on (column format minor 8); 0: none, else 2 to 256 */
	int			dead_rewrite_pct;	/* percent of dead rows above which maintenance rewrites a lone segment, 0: by the bytes of a row (maintenance only, not part of the format) */
	bool		vacuum_truncate;	/* VACUUM gives the free blocks at the end of the file back (maintenance only, not part of the format) */
	bool		cluster_advice;	/* sift.cluster_advice() may recommend an order for the table (advice only, not part of the format) */
} SiftColOptions;

/* dead_rewrite_pct 0, the default: a lone segment is rewritten once the scans of the rows of its dirty units cost more than the rewrite (rewrite_pays in col/f1/maint/maint.c) */
#define SIFT_COL_DEAD_AUTO	0

extern const SiftColOptions *sift_col_options(Relation index);
extern const char *sift_col_options_paths(Relation index);	/* "" when none; the shredder parses it */
extern const char *sift_col_options_preagg(Relation index);	/* "" when none (default) */
extern const char *sift_col_options_buckets(Relation index);	/* "" when none */
extern const char *sift_col_options_rollup_leaves(Relation index);	/* "" when none (automatic) */
extern const char *sift_col_options_rollup_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_calendar_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_key_columns(Relation index);	/* NULL when the option is not set (CREATE INDEX before its default is chosen, or an index written without it) */
extern const char *sift_col_options_point_tid_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_connect(Relation index);	/* "" when none */
extern const char *sift_col_options_row_key(Relation index);	/* "" when off, "auto" before the build has chosen the primary key */
extern bool sift_col_is_scope_journal(Relation index);
extern const char *sift_col_options_count_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_key_cut(Relation index);	/* "" when none */
extern const char *sift_col_options_order_array_columns(Relation index);	/* NULL when not set: the build chooses */
extern const char *sift_col_options_order_layout(Relation index);	/* "" when not set (auto) */
extern const char *sift_col_options_order_array_group(Relation index);	/* "" when none */
extern const char *sift_col_options_key_order(Relation index);	/* "" when none */
extern const char *sift_col_options_hll_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_sketches(Relation index);	/* "" when none */
extern const char *sift_col_options_skip_index(Relation index);	/* "" when none */
extern const char *sift_col_options_time_slice(Relation index);	/* "" when none (off) */
extern void sift_col_warn_f2_deprecated_relopts(Relation index, Datum before);
extern void sift_col_warn_f2_build_relopts(Relation heap, Relation index);

extern PGDLLEXPORT Datum sift_col_handler(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_index_info(PG_FUNCTION_ARGS);	/* (index regclass): rows, segments, bytes, units, simd level name, ... */
extern PGDLLEXPORT Datum sift_col_f1_extents(PG_FUNCTION_ARGS);	/* (index regclass): where every run of blocks of the file lies */
extern PGDLLEXPORT Datum sift_col_f1_shrink_history(PG_FUNCTION_ARGS);	/* (index regclass): why the last cut left free blocks, and when the file was last cut */
extern PGDLLEXPORT Datum sift_col_f1_space(PG_FUNCTION_ARGS);	/* (index regclass): the free space of the file and what the shrink still has to move */
extern PGDLLEXPORT Datum sift_col_f1_segments(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_leaves(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_sections(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_verify(PG_FUNCTION_ARGS);
extern Datum sift_col_f1_verify(PG_FUNCTION_ARGS);
struct SiftCheck;
extern void sift_col_f1_check(struct SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern Datum sift_col_f1_tracking(PG_FUNCTION_ARGS);
extern Datum sift_col_f1_refresh(PG_FUNCTION_ARGS);
extern Datum sift_col_f1_clustering(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_repair(PG_FUNCTION_ARGS);	/* (index regclass, dry_run bool): the segments whose liveness pages it restored */
extern PGDLLEXPORT Datum sift_col_promote(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_merge(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_maintain(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_maintenance_due(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_f1_maintenance_status(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_suggest_paths(PG_FUNCTION_ARGS);

#define SIFT_IXSCAN_ATTS 2

typedef struct SiftIxScan
{
	Relation	rel;
	Relation	ix;
	Snapshot	snap;
	int			nkeys;
	int			natts;
	AttrNumber	att[SIFT_IXSCAN_ATTS];
	int			pos[SIFT_IXSCAN_ATTS];
	bool		ios;
	IndexScanDesc scan;
	TupleTableSlot *slot;		/* the heap row */
	TupleTableSlot *islot;		/* an index only row: the asked columns of the index tuple, every other column NULL */
	Buffer		vmbuf;
} SiftIxScan;

/* The position of att in the btree (a key or INCLUDE column it can return), 0: none */
extern int	sift_ix_att_pos(Relation ix, AttrNumber att);
/* The reader asks for the columns atts[0..natts) of rel and no other; nothing opens until the first rescan */
extern void sift_ixscan_init(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, const AttrNumber *atts, int natts);
/* ... the reader asks for (a, b) */
extern void sift_ixscan_init2(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b);
extern void sift_ixscan_rescan(SiftIxScan *s, ScanKey keys);
/* The next visible row (NULL: none), valid until the next call */
extern TupleTableSlot *sift_ixscan_next_slot(SiftIxScan *s);
/* ... its columns (a, b) of sift_ixscan_init2 */
extern bool sift_ixscan_next(SiftIxScan *s, Datum *a, bool *na, Datum *b, bool *nb);
extern void sift_ixscan_end(SiftIxScan *s);

#endif	/* SIFT_COL_PG_H */
