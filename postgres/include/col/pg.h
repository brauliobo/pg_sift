#ifndef SIFT_COL_PG_H
#define SIFT_COL_PG_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_col_scope[])(void);
extern void (*const sift_vtbl_core_host[])(void);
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
#define sift_col_ops ((const SiftColFormatOps * (*)(Relation index)) sift_vtbl_col_am[27])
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
typedef struct SiftColLeafMemo SiftColLeafMemo;
#define sift_col_is_index ((bool (*)(Relation index)) sift_vtbl_col_am[23])
extern PGDLLIMPORT int sift_col_format_minor;	/* the minor of the segments written: 4, or 3 to stay readable by 3.0 */
typedef struct SiftColShredAdapter SiftColShredAdapter;
struct SiftShredRecheck;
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
extern const char *sift_col_options_buckets(Relation index);	/* "" when none */
extern const char *sift_col_options_rollup_leaves(Relation index);	/* "" when none (automatic) */
extern const char *sift_col_options_rollup_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_calendar_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_key_columns(Relation index);	/* NULL when the option is not set (CREATE INDEX before its default is chosen, or an index written without it) */
extern const char *sift_col_options_point_tid_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_connect(Relation index);	/* "" when none */
extern const char *sift_col_options_row_key(Relation index);	/* "" when off, "auto" before the build has chosen the primary key */
extern const char *sift_col_options_count_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_order_layout(Relation index);	/* "" when not set (auto) */
extern const char *sift_col_options_key_order(Relation index);	/* "" when none */
extern const char *sift_col_options_hll_columns(Relation index);	/* "" when none */
extern const char *sift_col_options_sketches(Relation index);	/* "" when none */
extern const char *sift_col_options_skip_index(Relation index);	/* "" when none */
extern const char *sift_col_options_time_slice(Relation index);	/* "" when none (off) */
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
extern Datum sift_col_f1_tracking(PG_FUNCTION_ARGS);
extern Datum sift_col_f1_refresh(PG_FUNCTION_ARGS);
extern Datum sift_col_f1_clustering(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_col_repair(PG_FUNCTION_ARGS);	/* (index regclass, dry_run bool): the segments whose liveness pages it restored */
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
#define sift_shred_dec_parse ((bool (*)(const char *s, int len, SiftShredDec *d)) sift_vtbl_core_host[93])
#define sift_shred_dec_float ((bool (*)(const SiftShredDec *d, const char *text, int len, bool is4, double *out)) sift_vtbl_core_host[92])
#define sift_shred_array_elem_ok ((bool (*)(Oid elem)) sift_vtbl_col_host_pg[74])
typedef struct SiftShredRecheck SiftShredRecheck;
extern const char *sift_shred_pay_jsonb(const void *ev, uint32 *len);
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
#define sift_f2_journal_resolve ((SiftJournalIdentity (*)(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header)) sift_vtbl_f2_storage_host_pg[82])
#define sift_check_alter_table_deps ((void (*)(Node *parse, Oid named, LOCKMODE lock)) sift_vtbl_table_host_pg[6])
struct SiftDependEdge;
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
#define sift_keymap_type ((bool (*)(Oid typid)) sift_vtbl_agg_plan_host_pg[320])
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_member_hash_bits;
#endif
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
extern uint64 sift_scope_memo_oldest(void *ctx);
extern bool sift_scope_memo_evict_oldest(void *ctx);
extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);
#define sift_rs_f2b_plan_journal_fill ((void (*)(const int16 (*indkeys)[2], uint32 n, uint32 blocks, bool can_parallel, int32 max_pw, int32 max_pmw, int32 maint_kb, int16 *attrs_out, int32 *nattrs_out, int16 (*lanes_out)[2], int32 *workers_out, int32 *work_kb_out)) sift_vtbl_f2_scope_host_pg[96])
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
extern const char *sift_scope_am_pairs(Relation index);
#define sift_scope_relation ((void (*)(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key)) sift_vtbl_col_host_pg[73])
typedef enum SiftJournalMake
{
	SIFT_JOURNAL_PLAIN,
	SIFT_JOURNAL_DEFER,
	SIFT_JOURNAL_EMPTY
} SiftJournalMake;
extern void sift_scope_resolve(Relation heap, Relation index, bool sticky, SiftJournalMake make);
extern bool sift_col_journal_empty;
extern bool sift_col_journal_validating;
#define sift_scope_journal_managed ((bool (*)(Oid index)) sift_vtbl_col_scope[11])
#define sift_scope_journal_drop_unused ((void (*)(void)) sift_vtbl_col_host_pg[72])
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
#define sift_scope_njournals(s) ((s)->joined != NULL ? SIFT_SCOPE_JOURNALS : 1)
extern List *sift_scope_index_predicate(Oid indexoid);
extern void sift_scope_floor_get(const struct SiftMetaPageData *meta, int scope, SiftConnStamp *out);
typedef struct SiftScopeStale SiftScopeStale;
struct SiftColSegment;
typedef struct SiftScopeStamps SiftScopeStamps;
#define SIFT_SCOPE_BATCH_MAX_ENTRIES	(UINT64CONST(1) << 31)	/* entries (a row and a key each) that one batch of rows expands to: the counts are 32 bits and the arrays double */
#define sift_scope_word_type ((bool (*)(Oid typid)) sift_vtbl_agg_plan_host_pg[373])
extern PGDLLIMPORT bool sift_agg_scope;
extern PGDLLIMPORT double sift_scope_max_multiplicity;
extern PGDLLIMPORT int sift_col_scope_refresh_pct;
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_scope_sample_blocks;
extern int	sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed);
#endif
#endif /* SIFT_COL_PG_H */
