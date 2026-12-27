#ifndef SIFT_COL_PG_H
#define SIFT_COL_PG_H
#include "access/tupdesc.h"
#include "fmgr.h"
#include "nodes/nodes.h"
#include "col/col.h"
#include "core/sift.h"
#include "access/genam.h"
#include "access/skey.h"
#include "executor/tuptable.h"
#include "storage/buf.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
extern const SiftColLeafStats *sift_col_leaf_stats(Relation index, bool scope);
extern const SiftColZones *sift_col_zones(Relation index, bool scope);
typedef struct SiftColLeafMemo
{
	const SiftColLeafStats *leaves;
	const SiftColLeafStats *scope_leaves;	/* the same of the scope segments; NULL: the index has none */
} SiftColLeafMemo;
extern SiftColIndexMeta *sift_col_index_meta(Relation index, SiftColLeafMemo *memo);
extern uint32 sift_col_pagg_hash(Relation index);
extern const SiftColIndexMeta *sift_col_index_defs(Relation index);
extern const char *sift_col_leaf_name(Relation index, const SiftColDef *def);
extern Node *sift_col_att_expr(Relation index, int attno);
extern uint8 sift_col_type_of_oid(Oid typid);
extern bool sift_col_int_datum(Oid typid, Datum d, int64 *out);
extern Oid	sift_col_def_typid(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_path(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_type(TupleDesc desc, const SiftColDef *def);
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
typedef struct SiftColShredAdapter SiftColShredAdapter;
extern SiftColShredAdapter *sift_col_shred_create_for(MemoryContext mcxt, TupleDesc desc, int natts, const char *paths);
extern void sift_col_shred_reset_keys(SiftColShredAdapter *a);
extern void sift_col_shred_keep_payloads(SiftColShredAdapter *a);
extern void sift_col_shred_row(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt);
struct SiftShredRecheck;
extern void sift_col_shred_row_rc(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt,
								  struct SiftShredRecheck *rc);
enum
{
	SIFT_COL_DICT_AUTO,
	SIFT_COL_DICT_ON,
	SIFT_COL_DICT_OFF
};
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
extern int	sift_ix_att_pos(Relation ix, AttrNumber att);
extern void sift_ixscan_init(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, const AttrNumber *atts, int natts);
extern void sift_ixscan_init2(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b);
extern void sift_ixscan_rescan(SiftIxScan *s, ScanKey keys);
extern TupleTableSlot *sift_ixscan_next_slot(SiftIxScan *s);
extern bool sift_ixscan_next(SiftIxScan *s, Datum *a, bool *na, Datum *b, bool *nb);
extern void sift_ixscan_end(SiftIxScan *s);
#include "col/shred/shred.h"
#include "utils/array.h"
#include "utils/jsonb.h"
#include "core/host.h"
typedef struct SiftShredDec
{
	bool		neg;
	const char *ip;				/* integer digits */
	int			nint;
	const char *fp;				/* fraction digits */
	int			nfrac;
	long		ex;				/* exponent, clamped to +-100000 */
} SiftShredDec;
extern bool sift_shred_dec_parse(const char *s, int len, SiftShredDec *d);
extern bool sift_shred_dec_float(const SiftShredDec *d, const char *text, int len, bool is4, double *out);
extern bool sift_shred_array_elem_ok(Oid elem);
typedef struct SiftShredRecheck
{
	const SiftShredSpec *spec;
	uint8	   *col;			/* [spec->ncols] SiftRecheckCol */
	uint8	   *grp;			/* [spec->ngroups] SiftRecheckGroup */
	FmgrInfo   *in;				/* [spec->ncols] the input function of a bool, integer or float column */
	ErrorData  *err;			/* the first error SQL raises for the document being walked (NULL: none) */
	int			poison_grp;		/* the value just read raised in a group read as a whole (SRG_RECORDSET): its list is OVERFLOW; -1: none */
	MemoryContext err_cx;
} SiftShredRecheck;
extern const char *sift_shred_pay_jsonb(const void *ev, uint32 *len);
extern bool sift_shred_held_int(const char *payload, uint32 len, int64 *out);
#define SIFT_DYN_BLOB_THRESHOLD		4096
typedef enum SiftDynTypeTag
{
	SIFT_DYN_ABSENT = 0,
	SIFT_DYN_BOOL = 2,
	SIFT_DYN_INT64 = 3,
	SIFT_DYN_FLOAT64 = 4,
	SIFT_DYN_STRING = 5,
	SIFT_DYN_ARRAY = 6,
	SIFT_DYN_OBJECT = 7,
	SIFT_DYN_BLOB = 8			/* >4 KB string/value stored in direct blob arena */
} SiftDynTypeTag;
#define SIFT_DYN_TAG_BIT(t)			(UINT16_C(1) << (uint32) (t))
typedef struct SiftDynZone
{
	int64		imin;
	int64		imax;
	double		fmin;
	double		fmax;
	uint64		bloom;			/* 64-bit bloom skip index over typed values in this granule */
	uint32		str_min_len;
	uint32		str_max_len;
	uint32		n_present;
	uint32		n_null;
	uint32		n_int;
	uint32		n_float;
	uint32		n_str;
	uint32		n_blob;
	uint16		type_mask;		/* OR of SIFT_DYN_TAG_BIT(tag) seen in this granule */
	uint16		flags;			/* SIFT_DYN_Z_* */
	uint32		pad;
} SiftDynZone;
StaticAssertDecl(sizeof(SiftDynZone) == 80, "SiftDynZone must be 80 bytes");
typedef struct SiftDynValue
{
	SiftDynTypeTag tag;
	bool		b;
	int64		i;
	double		f;
	const char *s;
	uint32		slen;
} SiftDynValue;
typedef struct SiftDynConfig
{
	uint32		max_subcols;		/* max promoted dynamic subcolumns per part (default 256) */
	uint32		min_rows_promote;	/* minimum row occurrences for promotion (default 2) */
	uint32		granule_rows;		/* rows per zone/skip granule (default 1024) */
	uint32		blob_threshold;		/* byte threshold for SIFT_DYN_BLOB (default 4096) */
	int16		jsonb_att;			/* source table AttrNumber (0 = unspecified/legacy) */
	const uint32 *granule_ends;		/* optional ascending cumulative row counts per granule */
	uint32		ngranule_ends;		/* length of granule_ends (0 = uniform granule_rows) */
} SiftDynConfig;
typedef struct SiftDynBuilder SiftDynBuilder;
typedef struct SiftDynPart SiftDynPart;
typedef struct SiftDynStats
{
	uint32		nrows;
	uint32		ngranules;
	uint32		n_distinct_keys;
	uint32		n_subcols;
	uint64		raw_input_bytes;
	uint64		subcol_bytes;
	uint64		residual_bytes;
	uint64		blob_bytes;
	uint32		mixed_type_subcols;
	uint32		blob_values;
} SiftDynStats;
extern SiftDynBuilder *sift_dyn_builder_create(const SiftDynConfig *cfg);
extern void sift_dyn_builder_free(SiftDynBuilder *b);
extern void sift_dyn_builder_add_jsonb(SiftDynBuilder *b, Jsonb *jb);
extern void sift_dyn_builder_put_jbv(SiftDynBuilder *b, const char *ks, uint32 kl, const JsonbValue *v);
extern void sift_dyn_builder_begin_row(SiftDynBuilder *b);
extern void sift_dyn_builder_put_bool(SiftDynBuilder *b, const char *key, uint32 klen, bool v);
extern void sift_dyn_builder_put_i64(SiftDynBuilder *b, const char *key, uint32 klen, int64 v);
extern void sift_dyn_builder_put_f64(SiftDynBuilder *b, const char *key, uint32 klen, double v);
extern void sift_dyn_builder_put_str(SiftDynBuilder *b, const char *key, uint32 klen, const char *s, uint32 slen);
extern void sift_dyn_builder_put_raw_json(SiftDynBuilder *b, const char *key, uint32 klen, SiftDynTypeTag tag, const char *raw, uint32 rlen);
extern void sift_dyn_builder_end_row(SiftDynBuilder *b);
extern SiftDynPart *sift_dyn_builder_finish(SiftDynBuilder *b);
extern void sift_dyn_part_free(SiftDynPart *p);
extern SiftDynStats sift_dyn_part_stats(const SiftDynPart *p);
extern int	sift_dyn_find_subcol(const SiftDynPart *p, const char *key, uint32 klen);
extern uint16 sift_dyn_subcol_type_mask(const SiftDynPart *p, int subcol);
extern const SiftDynZone *sift_dyn_subcol_zone(const SiftDynPart *p, int subcol, uint32 g);
extern bool sift_dyn_zone_may_match_i64(const SiftDynZone *z, int64 lo, int64 hi);
extern bool sift_dyn_skip_may_match_str(const SiftDynZone *z, const char *s, uint32 slen);
extern bool sift_dyn_get_value(const SiftDynPart *p, uint32 row, const char *key, uint32 klen, SiftDynValue *out);
extern void *sift_dyn_serialize(const SiftDynPart *p, uint64 *len_out);
extern void *sift_dyn_serialize_zones(const SiftDynPart *p, uint64 *len_out);
extern SiftDynPart *sift_dyn_deserialize(const void *buf, uint64 len);
#endif	/* SIFT_COL_PG_H */
