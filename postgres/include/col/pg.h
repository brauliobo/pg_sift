#ifndef SIFT_COL_PG_H
#define SIFT_COL_PG_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_col_scope[])(void);
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
#include "access/amapi.h"
#include "fmgr.h"
struct SiftCheck;
struct SiftColDef;
struct SiftColRel;
struct SiftColSchema;
struct SiftColJournalOps;
typedef enum SiftColSqlFn
{
	SIFT_SQL_SPACE,
	SIFT_SQL_EXTENTS,
	SIFT_SQL_SHRINK_HISTORY,
	SIFT_SQL_INDEX_INFO,
	SIFT_SQL_SEGMENTS,
	SIFT_SQL_LEAVES,
	SIFT_SQL_SECTIONS,
	SIFT_SQL_VERIFY,
	SIFT_SQL_MAINTAIN,
	SIFT_SQL_MAINTENANCE_DUE,
	SIFT_SQL_MAINTENANCE_STATUS,
	SIFT_SQL_TRACKING,
	SIFT_SQL_WORKER_STATE,
	SIFT_SQL_WORKER_HISTORY,
	SIFT_SQL_REFRESH,
	SIFT_SQL_CLUSTERING
} SiftColSqlFn;
#define SIFT_SQL_CHOICES ((SiftColSqlFn) (SIFT_SQL_CLUSTERING + 1))
typedef struct SiftColFormatOps
{
	uint16		major;
	const char *name;
	int64		first_build_phase;
	int			(*max_leaves) (void);
	bool		infer_paths;
	int			(*derived_leaves) (Relation index, struct SiftColRel *rel, struct SiftColDef *defs, int n, int max);
	void		(*init_rel) (Relation index, struct SiftColRel *rel, const struct SiftColDef *defs, char **names);
	bool		(*stored_layout) (Relation index, uint32 *hash, uint32 *flags);
	bool		(*rekey_layout) (Relation index, const struct SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
	bool		(*take_leaves) (Relation index);
	void		(*alter_check) (Relation index, Datum before);
	void		(*check_build_features) (Relation heap, Relation index);
	ambuild_function ambuild;
	ambuildempty_function ambuildempty;
	ambuildphasename_function ambuildphasename;
	aminsert_function aminsert;
	ambulkdelete_function ambulkdelete;
	amvacuumcleanup_function amvacuumcleanup;
	amcostestimate_function amcostestimate;
	ambeginscan_function ambeginscan;
	amrescan_function amrescan;
	amgetbitmap_function amgetbitmap;
	amgettuple_function amgettuple;
	amendscan_function amendscan;
	amcanreturn_function amcanreturn;
	ammarkpos_function ammarkpos;
	amrestrpos_function amrestrpos;
	void		(*flush_held) (void);
	Datum		(*track_trigger) (PG_FUNCTION_ARGS);
	void		(*track_reconcile) (Relation index);
	bool		tracks_addresses;
	bool		(*deletes_heard) (Relation index, Relation heap, Snapshot snap);
	Datum		(*sql) (SiftColSqlFn fn, FunctionCallInfo fcinfo);
	const struct SiftColJournalOps *journal;
	void		(*check) (struct SiftCheck *ck, Oid indexoid, bool heapallindexed);
} SiftColFormatOps;
typedef struct SiftColRelHeader
{
	const SiftColFormatOps *ops;
} SiftColRelHeader;
typedef struct SiftColScanHeader
{
	const SiftColFormatOps *ops;
} SiftColScanHeader;
extern const SiftColFormatOps sift_col_f1_ops;
#define sift_col_ops ((const SiftColFormatOps * (*)(Relation index)) sift_vtbl_col_am[30])
extern const SiftColFormatOps *sift_col_ops_of_major(uint16 major);
#include "access/tupdesc.h"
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
typedef struct SiftColLeafMemo SiftColLeafMemo;
extern SiftColIndexMeta *sift_col_index_meta(Relation index, SiftColLeafMemo *memo);
#define sift_col_pagg_hash ((uint32 (*)(Relation index)) sift_vtbl_f1_host_pg[10])
extern const SiftColIndexMeta *sift_col_index_defs(Relation index);
extern const char *sift_col_leaf_name(Relation index, const SiftColDef *def);
extern Node *sift_col_att_expr(Relation index, int attno);
extern uint8 sift_col_type_of_oid(Oid typid);
extern bool sift_col_int_datum(Oid typid, Datum d, int64 *out);
extern Oid	sift_col_def_typid(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_path(TupleDesc desc, const SiftColDef *def);
extern char *sift_col_leaf_type(TupleDesc desc, const SiftColDef *def);
#define sift_col_is_index ((bool (*)(Relation index)) sift_vtbl_col_am[26])
extern bool sift_col_is_index_oid(Oid indexoid);
extern Oid	sift_col_am_oid(void);
extern Relation sift_col_open_index(Oid indexoid, LOCKMODE lock);
extern Relation sift_col_open_inspect(Oid relid, const char *bm25_use);
extern PGDLLIMPORT int sift_col_format_minor;	/* the minor of the segments written: 4, or 3 to stay readable by 3.0 */
typedef struct SiftColShredAdapter SiftColShredAdapter;
extern SiftColShredAdapter *sift_col_shred_create_for(MemoryContext mcxt, TupleDesc desc, int natts, const char *paths);
extern void sift_col_shred_reset_keys(SiftColShredAdapter *a);
extern void sift_col_shred_keep_payloads(SiftColShredAdapter *a);
extern void sift_col_shred_row(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt);
struct SiftShredRecheck;
extern void sift_col_shred_row_rc(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt, struct SiftShredRecheck *rc);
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
#include "col/hll.h"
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
#define sift_shred_dec_parse ((bool (*)(const char *s, int len, SiftShredDec *d)) sift_vtbl_core_host[102])
#define sift_shred_dec_float ((bool (*)(const SiftShredDec *d, const char *text, int len, bool is4, double *out)) sift_vtbl_core_host[101])
#define sift_shred_array_elem_ok ((bool (*)(Oid elem)) sift_vtbl_col_host_pg[80])
typedef struct SiftShredRecheck SiftShredRecheck;
extern const char *sift_shred_pay_jsonb(const void *ev, uint32 *len);
#define sift_shred_held_int ((bool (*)(const char *payload, uint32 len, int64 *out)) sift_vtbl_col_host_pg[81])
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
#define sift_dyn_builder_create ((SiftDynBuilder *(*)(const SiftDynConfig *cfg)) sift_vtbl_f2_storage_host_pg[73])
#define sift_dyn_builder_free ((void (*)(SiftDynBuilder *b)) sift_vtbl_f2_storage_host_pg[76])
extern void sift_dyn_builder_add_jsonb(SiftDynBuilder *b, Jsonb *jb);
extern void sift_dyn_builder_put_jbv(SiftDynBuilder *b, const char *ks, uint32 kl, const JsonbValue *v);
#define sift_dyn_builder_begin_row ((void (*)(SiftDynBuilder *b)) sift_vtbl_f2_storage_host_pg[72])
#define sift_dyn_builder_put_bool ((void (*)(SiftDynBuilder *b, const char *key, uint32 klen, bool v)) sift_vtbl_f2_storage_host_pg[77])
#define sift_dyn_builder_put_i64 ((void (*)(SiftDynBuilder *b, const char *key, uint32 klen, int64 v)) sift_vtbl_f2_storage_host_pg[79])
#define sift_dyn_builder_put_f64 ((void (*)(SiftDynBuilder *b, const char *key, uint32 klen, double v)) sift_vtbl_f2_storage_host_pg[78])
#define sift_dyn_builder_put_str ((void (*)(SiftDynBuilder *b, const char *key, uint32 klen, const char *s, uint32 slen)) sift_vtbl_f2_storage_host_pg[80])
extern void sift_dyn_builder_put_raw_json(SiftDynBuilder *b, const char *key, uint32 klen, SiftDynTypeTag tag, const char *raw, uint32 rlen);
#define sift_dyn_builder_end_row ((void (*)(SiftDynBuilder *b)) sift_vtbl_f2_storage_host_pg[74])
#define sift_dyn_builder_finish ((SiftDynPart *(*)(SiftDynBuilder *b)) sift_vtbl_f2_storage_host_pg[75])
#define sift_dyn_part_free ((void (*)(SiftDynPart *p)) sift_vtbl_f2_storage_host_pg[84])
#define sift_dyn_part_stats ((SiftDynStats (*)(const SiftDynPart *p)) sift_vtbl_f2_storage_host_pg[85])
#define sift_dyn_find_subcol ((int (*)(const SiftDynPart *p, const char *key, uint32 klen)) sift_vtbl_f2_storage_host_pg[82])
#define sift_dyn_subcol_type_mask ((uint16 (*)(const SiftDynPart *p, int subcol)) sift_vtbl_f2_storage_host_pg[88])
#define sift_dyn_subcol_zone ((const SiftDynZone *(*)(const SiftDynPart *p, int subcol, uint32 g)) sift_vtbl_f2_storage_host_pg[89])
#define sift_dyn_zone_may_match_i64 ((bool (*)(const SiftDynZone *z, int64 lo, int64 hi)) sift_vtbl_f2_storage_host_pg[90])
#define sift_dyn_skip_may_match_str ((bool (*)(const SiftDynZone *z, const char *s, uint32 slen)) sift_vtbl_f2_storage_host_pg[87])
#define sift_dyn_get_value ((bool (*)(const SiftDynPart *p, uint32 row, const char *key, uint32 klen, SiftDynValue *out)) sift_vtbl_f2_storage_host_pg[83])
#define sift_dyn_serialize ((void *(*)(const SiftDynPart *p, uint64 *len_out)) sift_vtbl_f2_storage_host_pg[86])
extern void *sift_dyn_serialize_zones(const SiftDynPart *p, uint64 *len_out);
#define sift_dyn_deserialize ((SiftDynPart *(*)(const void *buf, uint64 len)) sift_vtbl_f2_storage_host_pg[81])
#include "nodes/pg_list.h"
typedef enum SiftConnWhy
{
	SIFT_CONN_OK = 0,
	SIFT_CONN_NO_JOURNAL,		/* the parent index keeps no journal (no connection was made to it), or is not ready, or is a table that cannot be tracked */
	SIFT_CONN_NOT_COMPLETE,		/* the tombstone log is not complete for this snapshot: triggers, baseline, concurrent build, subscription target */
	SIFT_CONN_LINEAGE,			/* the parent index was rebuilt (REINDEX, TRUNCATE, a new file): the stamp names another journal */
	SIFT_CONN_TRIMMED,			/* records at or after the stamp's horizon were dropped (VACUUM, size cap, a log made complete again) */
	SIFT_CONN_SNAPSHOT,			/* the snapshot is not an MVCC one, or SERIALIZABLE, or a standby snapshot that cannot be compared with the stamp */
	SIFT_CONN_OLDER,			/* S.xmin < X: the snapshot may not see what the value was derived from */
	SIFT_CONN_AGED,				/* the stamp is too old to compare with a current transaction id (wrap-around guard) */
	SIFT_CONN_OVERFLOW			/* more changed keys than the caller's cap: no keys are returned */
} SiftConnWhy;
typedef struct SiftConnKeys
{
	int64	   *keys;
	bool	   *kept;			/* [n] every record of the key is of an update that wrote a new version of the same key (no delete, no key change): a row holds the key for every snapshot */
	bool	   *added;			/* [n] the last record of the key is of an entry inserted (changed_by with adds): the key probably has an entry now, which a read of a scope expects to patch */
	uint32		n;
	uint32		cap;
	uint64		nkept;			/* sift_conn_moved: the records of updates that kept their key, which it leaves out (each wrote an entry the insert horizon counts, for a key the index held) */
} SiftConnKeys;
#define sift_conn_keys_free ((void (*)(SiftConnKeys *k)) sift_vtbl_f1_host_pg[22])
typedef struct SiftConnSpec
{
	char	   *fk;				/* column of the child index that holds the parent key */
	char	   *parent_schema;	/* NULL: the schema of the child's table */
	char	   *parent_table;
	char	   *parent_key;
} SiftConnSpec;
typedef struct SiftConnSpecs
{
	int			n;
	bool		automatic;		/* the option is 'auto: ..': the connections were chosen from the foreign keys (sift_conn_auto) */
	SiftConnSpec *c[SIFT_CONN_MAX_CONNECTIONS];
} SiftConnSpecs;
extern AttrNumber sift_conn_index_column(Relation index, AttrNumber heap_att);
extern AttrNumber sift_conn_journal_tagatt(Relation index);
extern bool sift_conn_integer_type(Oid typid);
extern Oid	sift_conn_relation_oid(Oid index_table, const char *schema, const char *name, LOCKMODE lock, bool missing_ok);
typedef enum SiftJournalIdentityStatus
{
	SIFT_JID_OK = 0,
	SIFT_JID_NONE,
	SIFT_JID_NOT_INTEGER,
	SIFT_JID_AMBIGUOUS,
	SIFT_JID_CONFLICT
} SiftJournalIdentityStatus;
typedef struct SiftJournalIdentity
{
	SiftJournalIdentityStatus status;
	AttrNumber	attnum;
	Oid			unique_oid;
	AttrNumber	bound_attnum;
} SiftJournalIdentity;
#define sift_f2_journal_resolve ((SiftJournalIdentity (*)(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header)) sift_vtbl_f2_storage_host_pg[122])
extern SiftJournalIdentity sift_f2_journal_bind_lock(Relation heap, Relation index, AttrNumber referenced_key, const char *context);
#define sift_check_alter_table_deps ((void (*)(Node *parse, Oid named, LOCKMODE lock)) sift_vtbl_table_host_pg[6])
extern SiftConnSpecs *sift_conn_specs(Relation child_index);
extern void sift_conn_specs_free(SiftConnSpecs *all);
extern AttrNumber sift_conn_parent_key(Relation child_index, Oid parent);
extern char *sift_conn_text(const SiftConnSpec *s);
struct SiftDependEdge;
extern bool sift_conn_is_consumer_edge(const struct SiftDependEdge *e, Oid parent_heap);
extern List *sift_conn_children(Oid parent_index);
extern List *sift_conn_build_children(Relation heap, Relation index, Oid *origin_out);
extern void sift_conn_depend(Relation child_index, Relation parent_index);
extern void sift_conn_resolve(Relation child_heap, Relation child_index);
extern void sift_conn_auto(Relation child_heap, Relation child_index);
extern PGDLLIMPORT bool sift_col_auto_connect;
typedef struct SiftConnProbe SiftConnProbe;
typedef struct SiftKeyMap SiftKeyMap;
struct SiftCDict;
typedef struct SiftConnPred
{
	struct EState *estate;
	struct ExprState *qual;
} SiftConnPred;
typedef struct SiftConnProbeScan
{
	Relation	heap,
				idx;
	SiftIxScan	ix;
} SiftConnProbeScan;
typedef bool (*SiftConnProbeFn) (void *arg, TupleTableSlot *slot);
extern SiftConnProbe *sift_conn_probe_begin_on(MemoryContext cx, Relation parent, Oid btree, AttrNumber key, Snapshot snap);
extern void sift_conn_probe_reads(SiftConnProbe *p, AttrNumber a, AttrNumber b);
extern void sift_conn_probe_open(SiftConnProbe *p, SiftConnProbeScan *s);
extern void sift_conn_probe_key(SiftConnProbe *p, SiftConnProbeScan *s, int64 key, SiftConnProbeFn each, void *arg);
extern void sift_conn_probe_close(SiftConnProbeScan *s);
#define sift_keymap_type ((bool (*)(Oid typid)) sift_vtbl_agg_plan_host_pg[358])
extern const char *sift_keymap_column_refusal(Oid typid, Oid collation);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_member_hash_bits;
#endif
extern SiftKeyMap *sift_keymap_transient(Relation rel, AttrNumber att);
extern void sift_keymap_forget(SiftKeyMap *m);
extern void sift_keymap_hold(SiftKeyMap *m);
extern void sift_keymap_release(SiftKeyMap *m);
extern const char *sift_keymap_bytes(SiftKeyMap *m, int64 code, uint32 *len);
extern bool sift_keymap_find_bytes(SiftKeyMap *m, const char *s, uint32 len, int64 *code);
extern void sift_list_lookup_reset(Relation index, Datum before);
#include "utils/memutils.h"
#include "core/cachebudget.h"
#include "postgres/ffi.h"
#include <math.h>
typedef struct SiftScopeMemoSlot
{
	MemoryContext cx;			/* NULL: the slot was never filled */
	uint64		used;
} SiftScopeMemoSlot;
typedef struct SiftScopeMemoRing
{
	void	   *ring;
	Size		stride;
	int			n;
} SiftScopeMemoRing;
#define SIFT_SCOPE_MEMO_RING(arr) {(arr), sizeof((arr)[0]), lengthof(arr)}
#define SIFT_SCOPE_MEMO_KIND(kind_name, ring_ptr) {(kind_name), sift_scope_memo_oldest, sift_scope_memo_evict_oldest, NULL, NULL, NULL, (ring_ptr)}
extern bool sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx);
extern uint64 sift_scope_memo_oldest(void *ctx);
extern bool sift_scope_memo_evict_oldest(void *ctx);
extern void sift_scope_memo_register(bool *registered, const SiftCacheKind *kind);
extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);
extern bool sift_rs_f2b_managed_journal_comment(const char *comment);
extern void sift_rs_f2b_pending_journal_add(uint32 index_oid, uint32 subxid);
extern void sift_rs_f2b_pending_journal_forget(uint32 index_oid);
extern void sift_rs_f2b_pending_journal_subxact(bool is_abort, uint32 subxid, uint32 parent_subxid);
#define sift_rs_f2b_plan_journal_fill ((void (*)(const int16 (*indkeys)[2], uint32 n, uint32 blocks, bool can_parallel, int32 max_pw, int32 max_pmw, int32 maint_kb, int16 *attrs_out, int32 *nattrs_out, int16 (*lanes_out)[2], int32 *workers_out, int32 *work_kb_out)) sift_vtbl_f2_scope_host_pg[146])
extern uint32 sift_rs_f2b_journal_range_start(uint32 blocks, int32 workers, int32 worker);
typedef struct SiftScopeRel
{
	char	   *schema;				/* NULL: the schema of the fact table */
	char	   *name;
	char	   *a;
	char	   *b;
	char	   *index_name;			/* using name: the btree of the relation that defines its rows, NULL: chosen by the rule (sift_scope_resolve) */
} SiftScopeRel;
typedef struct SiftScopeSpec
{
	char	   *key_name;			/* the name of the derived leaf, "<key_name>#scope" */
	char	   *fk;					/* column of the fact index that holds the member key */
	SiftScopeRel rel;				/* the pairs (member, scope_key) */
	SiftScopeRel *joined;			/* two-hop: | rel2(via, scope_key) via vrel(via, member): the pairs are those of rel and, for each row of rel2, the members of vrel with its via */
	SiftScopeRel *via;				/* ... vrel; both NULL for a scope of one path */
	List	   *cols;				/* cols(a, b, c): the columns of the index its scope segments keep (with the member key and the time column of the cut); NIL: all of them */
	double		max_multiplicity;	/* max_multiplicity(n): the most entries a row the scope accepts, recorded by CREATE INDEX from sift.scope_max_multiplicity when the declaration states none; 0: not stated yet */
	char	   *text;				/* the declaration of this scope as written, without the separator */
} SiftScopeSpec;
typedef struct SiftScopeSpecs
{
	int			n;
	SiftScopeSpec *s[SIFT_SCOPE_MAX];
} SiftScopeSpecs;
extern SiftScopeSpecs *sift_scope_parse(const char *text, const char **err);
extern const char *sift_scope_am_pairs(Relation index);
extern SiftScopeSpecs *sift_scope_specs(Relation index);
extern Oid	sift_scope_fact_oid(Relation owner);
extern int	sift_scope_time_leaf(const SiftColDef *defs, int n);
#define sift_scope_relation ((void (*)(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key)) sift_vtbl_col_host_pg[79])
extern Oid	sift_scope_relation_index(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key);
extern Oid	sift_scope_hop_index(Relation heap, Relation index, const SiftScopeSpec *s, int hop, Relation *rel, AttrNumber *a, AttrNumber *b);
typedef enum SiftJournalMake
{
	SIFT_JOURNAL_PLAIN,
	SIFT_JOURNAL_DEFER,
	SIFT_JOURNAL_EMPTY
} SiftJournalMake;
extern void sift_scope_resolve(Relation heap, Relation index, bool sticky, SiftJournalMake make);
extern List *sift_scope_keystore_needs(List *keys, Relation rel, AttrNumber member, AttrNumber key);
extern void sift_scope_keystores(Relation heap, Relation index);
extern List *sift_scope_users(Oid index);
extern bool sift_scope_is_journal(Oid index);
extern bool sift_col_journal_empty;
extern bool sift_col_journal_validating;
extern void sift_scope_journals_validate(void);
#define sift_scope_journal_managed ((bool (*)(Oid index)) sift_vtbl_col_scope[12])
#define sift_scope_journal_drop_unused ((void (*)(void)) sift_vtbl_col_host_pg[78])
typedef struct SiftScopeLeg
{
	Oid			rel;
	AttrNumber	member;
	AttrNumber	key;
	Oid			btree;
	List	   *pred;
	Oid			via_rel;
	AttrNumber	via_join;
	AttrNumber	via_member;
	Oid			via_btree;
	List	   *via_pred;
} SiftScopeLeg;
extern int	sift_scope_legs(Relation index, int scope, SiftScopeLeg legs[2]);
struct SiftColRel;
#define sift_scope_njournals(s) ((s)->joined != NULL ? SIFT_SCOPE_JOURNALS : 1)
extern List *sift_scope_index_predicate(Oid indexoid);
extern bool sift_scope_has_journal(Relation index, int scope);
extern bool sift_scope_stamp_key(Relation index);
extern bool sift_scope_stamp_key_of(Relation index, int ord);
extern void sift_scope_start(Relation heap, Relation index, bool read_after);
extern SiftConnWhy sift_scope_take(Relation index, int scope, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnWhy sift_scope_vouch(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap);
extern SiftConnWhy sift_scope_changed(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out);
typedef struct SiftScopeStale SiftScopeStale;
extern SiftScopeStale *sift_scope_stale_begin(Relation index, MemoryContext mcxt);
struct SiftColSegment;
extern bool sift_scope_stale(SiftScopeStale *st, const struct SiftColSegment *seg);
extern bool sift_scope_floor_stale(SiftScopeStale *st);
extern void sift_scope_stale_end(SiftScopeStale *st);
typedef struct SiftScopeStamps SiftScopeStamps;
extern void sift_scope_floor_get(const struct SiftMetaPageData *meta, int scope, SiftConnStamp *out);
extern bool sift_scope_am_stamps(Relation summary, SiftConnStamp *stamps, int max_stamps);
extern bool sift_scope_f2_stamps(Relation user, int scope, SiftConnStamp *stamps, int max_stamps);
#define SIFT_SCOPE_BATCH_MAX_ENTRIES	(UINT64CONST(1) << 31)	/* entries (a row and a key each) that one batch of rows expands to: the counts are 32 bits and the arrays double */
extern uint64 sift_scope_paid(Relation index, const struct SiftMetaPageData *meta, int ord);
extern void sift_scope_columns(Relation index, const char *key_name, int *kept, int *all);
extern int64 *sift_scope_groups(Relation heap, Relation index, int ord, SiftKeyMap *km, Snapshot snap, const int64 *keys, uint32 nkeys, uint32 *n);
extern int64 *sift_scope_members(Relation heap, Relation index, const char *key_name, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys, uint32 *n);
#define sift_scope_word_type ((bool (*)(Oid typid)) sift_vtbl_agg_plan_host_pg[416])
extern int64 sift_scope_key_code(Oid typid, SiftKeyMap *km, Datum d);
extern Datum sift_scope_key_datum(Oid typid, SiftKeyMap *km, int64 code);
extern void sift_scope_key_eq_init(ScanKey sk, AttrNumber attno, Oid typid, Oid collation, Datum value);
extern PGDLLIMPORT bool sift_agg_scope;
extern PGDLLIMPORT double sift_scope_max_multiplicity;
extern PGDLLIMPORT int sift_col_scope_refresh_pct;
extern void sift_scope_report(Relation index, const struct SiftColRel *r, int s, uint64 rows, uint64 entries, uint64 before, uint64 added);
extern void sift_scope_refuse(const char *what, double limit, uint64 entries, uint64 rows, bool estimated, double before, double added);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_scope_sample_blocks;
extern int	sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed);
#endif
#endif /* SIFT_COL_PG_H */
