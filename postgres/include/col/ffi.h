#ifndef SIFT_COL_FFI_H
#define SIFT_COL_FFI_H
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_col_host[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_table_am[])(void);
extern void (*const sift_vtbl_table_col_am[])(void);
#include "access/amapi.h"
#include "access/genam.h"
#include "access/transam.h"
#include "executor/execdesc.h"
#include "datatype/timestamp.h"
#include "col/pg.h"
#include "col/col.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "core/span.h"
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
#include "col/hll.h"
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
extern bool sift_col_row_key_on(Relation index);
extern bool sift_col_track_ctid(Relation index);
#define sift_col_track_on ((bool (*)(Relation index)) sift_vtbl_f1_host_pg[17])
extern bool sift_col_row_key_notnull(Relation heap, AttrNumber att);
extern Oid sift_col_primary_key(Relation heap, AttrNumber *pk);
extern Oid sift_col_row_key_unique(Relation heap, AttrNumber att);
extern AttrNumber sift_col_unique_key_att(Oid index, bool *primary);
extern AttrNumber sift_col_row_key_attno(Relation index, Relation rel);
extern AttrNumber sift_col_index_attno_in(Relation index, int att, Relation rel);
extern void sift_list_lookup_check_type(Oid heap, const char *col);
#define sift_col_track_deaf ((const char *(*)(Relation heap)) sift_vtbl_col_host_pg[22])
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
extern void sift_col_track_made(Oid index);
extern bool sift_col_track_made_before(Oid index, Snapshot snap);
extern bool sift_col_track_rebaseline(Relation index, Relation heap);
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
extern PGDLLIMPORT int64 sift_col_hf_taken;
extern PGDLLIMPORT int64 sift_col_hf_asked;
extern PGDLLIMPORT int64 sift_col_segments_opened;
extern PGDLLIMPORT int64 sift_col_probe_dead;
#define SIFT_CHOICE_CAP	4
typedef void (*SiftChoiceFn) (void *ctx, const char *id, const char *value);
extern void sift_col_choices_say(Relation heap, Relation index, int kinds, bool build);
extern void sift_col_option_error(const char *option, const char *value, const char *err) __attribute__((noreturn));
extern const char *sift_col_final_name(Relation index);
extern const char *sift_col_index_ref(Relation index);	/* quoted where it needs it, for a statement in a hint */
#define sift_col_caps ((void (*)(Relation index, SiftChoiceFn add, void *ctx)) sift_vtbl_f1_host_pg[6])
extern bool sift_col_options_key_order_auto(Relation index);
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
extern uint32 sift_f2_resolve_auto(Relation heap, Relation index, const SiftColSample *sample);
extern bool sift_col_options_key_cut_auto(Relation index);
extern void sift_col_auto_paths(Relation heap, Relation index, const SiftColSample *sample);
#define sift_col_list_has ((bool (*)(const char *list, const char *name)) sift_vtbl_f1_host_pg[8])	/* an option list of column names ('a, b' or 'auto: a, b') names the column */
extern void sift_col_set_option(Relation index, const char *name, const char *value);
extern void sift_col_set_options(Relation index, List *defs);
extern bool sift_cschema_same_leaves(const SiftColSchema *old, const SiftColSchema *cur, TupleDesc desc);
extern char *sift_col_suggest_spec(Relation heap, AttrNumber attno, const char *col, int count, int *ncols, int *ngroups, const SiftColSample *sample);
extern const char *sift_col_options_paths_raw(Relation index);
extern bool sift_col_paths_redecide(Relation index);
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
typedef struct SiftKeyOrderItem
{
	char	   *name;
	uint8		flags;
} SiftKeyOrderItem;
extern void sift_col_validate_compression(const char *value);
extern bool sift_col_numeric_scale(Form_pg_attribute att, uint8 *scale);
extern bool sift_col_is_array_type(Oid typid);
extern void sift_col_datum_values(const SiftColDef *def, Datum d, bool name, SiftColValue *v);
extern void sift_col_datum_values_att(const SiftColDef *def, int16 attlen, bool attbyval, Datum d, bool name, SiftColValue *v);
extern Datum sift_col_values_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const SiftColValue *v, MemoryContext cx);
#define sift_col_rel ((SiftColRel *(*)(Relation index)) sift_vtbl_col_host_pg[17])
extern const SiftColRel *sift_col_rel_built(Relation index);
#define sift_col_format_major ((uint16 (*)(Relation index)) sift_vtbl_col_am[21])
extern uint16 sift_col_index_oid_engine(Oid indexoid);
extern Relation sift_col_rel_file_view(Relation index, const RelFileLocator *loc);
extern void sift_col_rel_file_view_close(Relation view);
extern MemoryContext sift_col_rel_rowcxt(SiftColRel *r);
extern SiftColRel *sift_col_rel_private(Relation index, MemoryContext mcxt);
extern Relation sift_col_peer_open(Oid indexoid);
extern void sift_col_peer_close(Relation peer);
extern Oid	sift_col_building;
extern bool sift_col_index_stale(Oid indexoid);
typedef enum SiftColRound
{
	SIFT_COL_ROUND_NEAREST,
	SIFT_COL_ROUND_DOWN,
	SIFT_COL_ROUND_UP
} SiftColRound;
extern int64 sift_col_numeric_key(int scale, Datum value, SiftColRound round);
extern bool sift_col_numeric_key_fits(int scale, Datum value);
extern bool sift_col_numeric_leaf_key(int scale, Datum value, int64 *key);
extern Datum sift_col_key_numeric(int scale, int64 key);
extern Datum sift_col_nan_numeric(void);
extern Datum sift_col_numeric_exception(const char *xp, uint32 xplen);
extern int	sift_col_numeric_wide_key(int scale, Datum value, SiftColRound round, int64 *hi, int64 *lo);
extern Datum sift_col_w128_numeric(sift_w128 v, int scale);
extern uint8 *sift_col_numeric_image(Datum value, uint32 *len, int32 *dscale);
#define sift_col_image_numeric ((Datum (*)(const uint8 *img, uint32 len, int32 dscale)) sift_vtbl_col_host_pg[16])
extern void sift_col_interval_lanes(const Interval *iv, int64 *hi, int64 *lo, int64 *md);
extern Interval *sift_col_lanes_interval(int64 hi, int64 lo, int64 md);
extern void sift_col_make_row(SiftColRel *r, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row, MemoryContext mcxt);
extern bool sift_enable_col_scan;
#define sift_col_scan_init ((void (*)(void)) sift_vtbl_f1_host_pg[12])
extern IndexScanDesc sift_col_ambeginscan(Relation index, int nkeys, int norderbys);
extern void sift_col_amrescan(IndexScanDesc scan, ScanKey keys, int nkeys, ScanKey orderbys, int norderbys);
extern int64 sift_col_amgetbitmap(IndexScanDesc scan, TIDBitmap *tbm);
extern bool sift_col_amgettuple(IndexScanDesc scan, ScanDirection dir);
extern void sift_col_ammarkpos(IndexScanDesc scan);
extern void sift_col_amrestrpos(IndexScanDesc scan);
extern void sift_col_ioss_want(QueryDesc *queryDesc);
extern void sift_col_stmt_start(QueryDesc *queryDesc);
extern void sift_col_stmt_finish(QueryDesc *queryDesc);
extern void sift_col_stmt_loaded(void);
extern void sift_col_flush_held(void);
extern void sift_col_f1_flush_held(void);
#define sift_col_amcanreturn ((bool (*)(Relation index, int attno)) sift_vtbl_f1_host_pg[3])
extern bool sift_col_ioss_take(Relation index, bool *ordered, bool *ordpair, Bitmapset **want);
#define COL_ORDERED_MARK "sift_ordered_scan"
#define COL_ORDERED_PAIR_MARK "sift_ordered_pair_scan"
extern void sift_col_amendscan(IndexScanDesc scan);
extern void sift_col_amcostestimate(PlannerInfo *root, IndexPath *path, double loop_count, Cost *indexStartupCost, Cost *indexTotalCost, Selectivity *indexSelectivity, double *indexCorrelation, double *indexPages);
extern void sift_col_init(void);
extern IndexBuildResult *sift_col_ambuild(Relation heap, Relation index, struct IndexInfo *indexInfo);
extern void sift_col_ambuildempty(Relation index);
extern char *sift_col_ambuildphasename(int64 phase);
extern bool sift_col_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged, struct IndexInfo *indexInfo);
extern IndexBulkDeleteResult *sift_col_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_col_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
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
#define SIFT_COL_OPEN_GATE()	sift_test_hold(sift_test_col_open_gate)
#else
#define SIFT_COL_JITTER()	((void) 0)
#define SIFT_COL_OPEN_GATE()	((void) 0)
#endif
#define sift_col_plan_begin ((bool (*)(void)) sift_vtbl_table_col_am[4])
#define sift_col_plan_end ((void (*)(bool started)) sift_vtbl_col_am[34])
extern MemoryContext sift_col_plan_memo(uint64 *plan);
typedef struct SiftPlanRelKey
{
	Oid			relid;
	bool		is_table;
	char		zero[3];		/* hashed as a blob: no padding bytes */
} SiftPlanRelKey;
StaticAssertDecl(sizeof(SiftPlanRelKey) == offsetof(SiftPlanRelKey, zero) + 3, "SiftPlanRelKey has padding");
extern const SiftColRel *sift_col_plan_rel(Relation index);
#ifdef SIFT_TESTING
extern int64 sift_col_key_sorts;	/* the sorts of an IN list by the cost estimates */
extern int64 sift_col_vet_offsets;	/* the row offsets decoded to check rows against the heap (sift_col_vet) */
#endif
#define COL_STRAT_JSONB_EXISTS	30
#define COL_STRAT_ARRAY_OVERLAP	31
#define COL_STRAT_JSONB_TYPE	32
typedef struct SiftF2BuildSnapshot SiftF2BuildSnapshot;
extern char *sift_names_rewrite_expr(const char *text, const char *from, const char *to);
extern bool sift_colz_available(int alg);
static inline void
sift_colz_require(int alg, const char *what)
{
	if (!sift_colz_available(alg))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: %s uses unavailable compression algorithm %d", what, alg),
						errhint("Build pg_sift with support for the compression library that wrote the data.")));
}
extern Size sift_colz_bound(int alg, Size n);
extern Size sift_colz_compress(int alg, int level, const void *src, Size n, void *dst, Size cap);
#define sift_colz_decompress ((bool (*)(int alg, const void *src, Size clen, void *dst, Size rawlen)) sift_vtbl_col_host[2])
#define sift_colz_cctx_release ((void (*)(void)) sift_vtbl_col_host[1])
#define sift_colz_cctx_bytes ((Size (*)(void)) sift_vtbl_col_host[0])
#define sift_colz_thread_fini ((void (*)(void)) sift_vtbl_col_host[4])
#define SIFT_ZSTD_DICT_MAX_BYTES	16384u
extern Size sift_colz_zstd_train_dict(void *dst, Size cap, const void *samples_buf, const Size *sample_sizes, unsigned nsamples);
extern void *sift_colz_zstd_create_cdict(const void *dict, Size dict_len);
extern void sift_colz_zstd_free_cdict(void *cdict);
#define sift_colz_zstd_create_ddict ((const void *(*)(MemoryContext cx, const void *dict, Size dict_len)) sift_vtbl_col_host[5])
extern Size sift_colz_compress_zdict(const void *cdict, const void *src, Size slen, void *dst, Size dcap);
#define sift_colz_decompress_zdict ((bool (*)(const void *ddict, const void *src, Size slen, void *dst, Size dlen)) sift_vtbl_col_host[3])
typedef struct SiftClusterZone SiftClusterZone;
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
extern void sift_col_leaf_clustering(SiftClusterZone *za, int64 n, int64 nbad, double width, SiftLeafClust *o);
extern void sift_col_emit_clustering_row(ReturnSetInfo *rsi, Relation index, int c, const SiftColDef *def, int64 units, const SiftLeafClust *lc, bool scored);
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
struct SiftAggBq;
typedef SiftAggSource *(*SiftSrcOpen) (void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts);
extern SiftSrcFold *sift_srcfold_new(const SiftSrcFoldArgs *a, MemoryContext cx);
extern void sift_srcfold_run(SiftSrcFold *f, SiftSrcOpen open, void *open_arg);
extern SiftAggSource *sift_srcfold_open(SiftSrcFold *f, SiftSrcOpen open, void *open_arg);
extern bool sift_srcfold_joins_none(const SiftSrcFold *f);
extern void sift_srcfold_drain(SiftSrcFold *f, SiftAggSource *src);
extern void sift_srcfold_set_into(SiftSrcFold *f, struct SiftAggGroup *into);
extern void sift_srcfold_finish(SiftSrcFold *f);
extern void sift_srcfold_unmatched(SiftSrcFold *f);
extern void sift_srcfold_count_chunk(struct SiftAggScanStats *stats, const struct SiftTidBridge *bridge);
extern const SiftAggInput *sift_srcfold_input(const SiftSrcFold *f);
extern void sift_srcfold_batch(SiftSrcFold *f, const SiftAggBatch *b);
extern const uint64 *sift_srcfold_tags(const SiftSrcFold *f);
extern void sift_srcfold_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, const SiftSrcFoldArgs *common, SiftSrcOpen open, void *open_arg);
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
extern List *sift_srcfold_scankey_quals(Relation index, ScanKey keys, int nkeys);
extern List *sift_srcfold_heap_quals(Relation host, const List *indexqual);
#define HEAR_FUNCTION	"col_track_old_rows"
#define HEAR_EVENT(e)	(1 << (e))
#define HEAR_BOTH		(HEAR_EVENT(0) | HEAR_EVENT(1))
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
#define sift_col_hear_find ((List *(*)(Relation index, bool row)) sift_vtbl_col_host_pg[13])
#define sift_col_hear_read ((void (*)(Oid heapoid, Relation index, List *trigs, Hear h[2])) sift_vtbl_col_host_pg[15])
extern bool sift_col_hear_lock_briefly(Oid relid, LOCKMODE mode);
extern Relation sift_col_open_heap_briefly(Relation index, LOCKMODE mode, const char *what);
#define sift_col_hear_plan_empty ((bool (*)(const HearPlan *plan)) sift_vtbl_col_host_pg[14])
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
#define SIFT_KEYSTORE_AM_NAME		"sift_values"
#define SIFT_KEYSTORE_LABEL			"sift_values"
#define SIFT_KEYSTORE_MAX_CODES		(UINT64CONST(1) << 30)	/* keys of one store: a code is 32 bits (all ones: no code) */
extern List *sift_keystore_need(List *needs, Relation heap, AttrNumber attno);
extern void sift_keystore_ensure_all(List *needs, Relation index);
extern Oid	sift_keystore_find(Relation heap, AttrNumber attno);
extern bool sift_keystore_is_store(Oid relid);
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
typedef struct SiftKeyStore SiftKeyStore;
struct SiftCDict;
extern SiftKeyStore *sift_keystore_open(Oid store, LOCKMODE lock);
extern void sift_keystore_close(SiftKeyStore *ks);
extern uint32 sift_keystore_intern(SiftKeyStore *ks, const struct SiftCDict *batch, const SiftCcPolicy *pol, uint32 *map);
extern void sift_keystore_refresh(SiftKeyStore *ks);
extern int64 sift_keystore_find_code(SiftKeyStore *ks, const char *s, uint32 len);
extern bool sift_keystore_word_codes(SiftKeyStore *ks, const int64 *words, uint32 nwords, int64 **out, uint32 *nout, uint32 *cap, bool *all_matched, uint32 limit);
extern const char *sift_keystore_string(SiftKeyStore *ks, uint32 code, uint32 *len);
#include "access/htup_details.h"
#include "access/relscan.h"
#include "catalog/pg_type_d.h"
#include "nodes/pathnodes.h"
typedef struct SiftChainRoots
{
	Oid			rel;
	RelFileNumber relnumber;
	BlockNumber blk;
	CommandId	cid;
	bool		roots_read;
	OffsetNumber roots[MaxHeapTuplesPerPage];
} SiftChainRoots;
extern OffsetNumber sift_chain_root(SiftChainRoots *memo, Relation heap, ItemPointer tid);
typedef struct ColKeys
{
	const SiftColDef *defs;		/* the leaves of the index */
	int			ndefs;			/* the number of leaves */
	const int  *first;			/* first[attno]: the leaf of attribute attno */
	TupleDesc	idesc;
	bool		bare_bytea;
	bool		whole_jsonb;		/* a table stores the whole document in its first leaf */
	bool		infix;			/* a LIKE with no literal prefix but a literal run is a substring test of the leaf (the skipping indexes of format major 2 keep the three byte windows) */
	int			(*key_leaf) (const void *arg, int attno, const char *key, int len);	/* the leaf that answers jsonb_exists(document, key) (-1: none keeps it); NULL: the index cannot */
	const void *key_leaf_arg;
	bool		recheck;		/* a key replaced by IS NOT NULL because the leaf cannot test its constant exactly: the heap scan applies the clause */
} ColKeys;
#define COL_STRAT_NE			6
#define COL_STRAT_LIKE			7
#define COL_STRAT_NOT_LIKE		9
extern const Var *sift_col_or_consts(const Node *q, Oid *opno, Datum **vals, int *nvals);
extern int	sift_col_shape_op(const SiftColDef *def, StrategyNumber s);
extern void key_value(Oid argtype, int32 typmod, Datum d, SiftColValue *v);
extern bool xtime_pair(Oid coltype, Oid argtype);
extern int	xtime_bound(Oid coltype, Oid argtype, Datum d, int *strat, int64 *v);
extern Selectivity sift_col_handed_sel(PlannerInfo *root, const IndexPath *path, bool infix);
extern bool sift_col_key_preds(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds);
extern int	sift_col_preds_keep(SiftColPred *preds, int n);
extern bool scan_preds(IndexScanDesc scan, ColKeys *k, SiftColPred *preds);
typedef struct SiftColJournalOps
{
	bool		accepts_auto_key;
	bool		(*ready) (Relation heap, Relation index);
	bool		(*on) (Relation index);
	SiftConnWhy (*take) (Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
	SiftConnWhy (*vouches) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	uint64		(*inserted_rows) (Relation heap, Relation index, const SiftConnStamp *stamp);
	SiftConnWhy (*changed) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
	bool		(*unchanged) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	bool		(*state) (Relation index, uint64 *lineage, uint64 *records);
	void		(*alter) (Relation heap, Relation index);
	Datum		(*fill) (Relation index, FunctionCallInfo fcinfo);
} SiftColJournalOps;
#define sift_conn_fill_none ((Datum (*)(Relation index, FunctionCallInfo fcinfo)) sift_vtbl_col_host_pg[23])
extern bool sift_jrnl_on(Relation index);
extern bool sift_jrnl_covers_rows(Relation heap, Relation index);
extern SiftConnWhy sift_jrnl_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnStamp sift_scope_journal_read_stamp(Relation rel, const SiftConnStamp *stamp, Snapshot snap);
extern bool sift_jrnl_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
typedef struct SiftConnParent
{
	Oid			table;
	Oid			index;
	const SiftConnSpec *spec;
} SiftConnParent;
extern int sift_conn_parents(Relation heap, Relation index, const SiftConnSpecs *specs, SiftConnParent *out);
extern Oid	sift_conn_route_serving(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent);
extern void sift_conn_route_check_parents(Relation heap, Relation index, uint16 major);
extern uint64 am_leaf_plan;
extern uint32 sift_col_sketch_columns(const char *sketches, SiftKllSpecCol *cols);
extern void sift_col_parse_compression(Relation index, char **names, int n, SiftCcPolicy *policies);
extern void sift_col_alter_reconcile(Relation index);
extern void sift_list_lookup_format1(Relation index);
extern bytea *	am_col_amoptions(Datum reloptions, bool validate);
#ifdef SIFT_TESTING
extern void sift_col_test_gucs(void);
#endif
#include "access/rmgr.h"
#include "access/htup.h"
#include "executor/tuptable.h"
#include "fmgr.h"
#include "utils/memutils.h"
#include "commands/vacuum.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/predicate.h"
#include "utils/snapshot.h"
#include "core/compat.h"
#include "core/runtime.h"
typedef Cost (*SiftTblFetchPrice) (PlannerInfo *root, const IndexPath *path, double rows, double correlation);
extern void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages, SiftTblFetchPrice price);
typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);
extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);
#define SIFT_TBL_RMGR_ID			152
#define SIFT_TBL_RMGR_NAME			"sift_table"
#define SIFT_TBL_LEGACY_RMGR_ID		RM_EXPERIMENTAL_ID
#define SIFT_TBL_LEGACY_RMGR_NAME	"sift_table_legacy"
#ifndef SIFT_TBL_LOG_MAX_BYTES
#define SIFT_TBL_LOG_MAX_BYTES		((uint64) (MaxAllocSize / 2))
#endif
typedef enum SiftTblOp
{
	SIFT_TBL_OP_INSERT,
	SIFT_TBL_OP_UPDATE,
	SIFT_TBL_ACT_DELETE
} SiftTblOp;
extern void sift_tbl_init(void);
extern bool sift_tbl_rmgr_active(void);
extern bool sift_vm_rmgr_active(void);
extern Datum sift_tbl_rmgr_registered(PG_FUNCTION_ARGS);
extern bool sift_tbl_check_publication(Relation rel);
extern void sift_tbl_log_key(Relation rel, SiftTblOp op, MinimalTuple newrow, HeapTuple key);
extern HeapTuple sift_tbl_slot_old_key(Relation rel, TupleTableSlot *old);
extern Datum *sift_tbl_slot_values(TupleDesc desc, TupleTableSlot *slot);
extern void sift_tbl_slot_values_free(TupleDesc desc, TupleTableSlot *slot, Datum *values);
extern MinimalTuple sift_tbl_detoast_slot_tuple(Relation rel, TupleTableSlot *slot, bool *should_free);
struct SiftCheck;
typedef struct SiftTableFormatOps
{
	uint16		format_major;
	const char *name;
	const TableAmRoutine *tam;
	bool		stages_rows;
	Datum		(*slot_getattr_single) (TupleTableSlot *slot, int attnum, bool *isnull);
	bool		(*option_check_set) (Relation rel, const char *name, const char *value, const char **why);
	bool		(*options_unapplied) (Relation rel);
	bool		(*option_known) (const char *name);
	Datum		(*option_names) (void);
	char	   *(*option_default) (const char *name, const char **setting);
	void		(*ddl_before) (Relation rel, AlterTableStmt *stmt);
	void		(*ddl_after) (Relation rel, Node *parsetree);
	void		(*paths_changed) (Relation rel);
	void		(*paths_check) (Relation rel, AttrNumber attno, const char *spec);
	int			(*filter_page) (IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask);
	uint64		(*fetch_order) (IndexFetchTableData *fetch, const ItemPointerData *tid);
	uint64		(*nvblocks) (Relation rel);
	bool		(*row_ends) (Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
	void		(*check) (struct SiftCheck *ck, Relation rel);
	void		(*dropping) (Oid relid);
} SiftTableFormatOps;
typedef struct SiftTblRelHeader
{
	const SiftTableFormatOps *ops;
} SiftTblRelHeader;
typedef struct SiftTblScanHeader
{
	TableScanDescData base;
	const SiftTableFormatOps *ops;
} SiftTblScanHeader;
typedef struct SiftTblFetchHeader
{
	IndexFetchTableData base;
	const SiftTableFormatOps *ops;
} SiftTblFetchHeader;
StaticAssertDecl(sizeof(SiftTblFetchHeader) <= 3 * sizeof(void *), "fetch header room");
static inline uint64
sift_tbl_fetch_order(IndexFetchTableData *fetch, const ItemPointerData *tid)
{
	return ((SiftTblFetchHeader *) fetch)->ops->fetch_order(fetch, tid);
}
extern const SiftTableFormatOps sift_tbl_f1_ops;
extern const SiftTableFormatOps sift_tbl_v2_ops;
extern void sift_tbl_f1_init(void);
extern void sift_tbl_v2_init(void);
extern void sift_tbl_utility_init(void);
extern const SiftTableFormatOps *sift_tbl_ops(Relation rel);
extern const SiftTableFormatOps *sift_tbl_ops_of_major(uint16 major);
extern const SiftTableFormatOps *sift_tbl_ops_for_new(void);
extern const TableAmRoutine *sift_tbl_routine(void);
extern bool sift_tbl_is_table(Relation rel);
static inline Datum
sift_tbl_slot_getattr(Relation rel, TupleTableSlot *slot, int attnum, bool *isnull)
{
	const SiftTableFormatOps *ops = sift_tbl_is_table(rel) ? sift_tbl_ops(rel) : NULL;
	return ops != NULL && ops->slot_getattr_single != NULL ? ops->slot_getattr_single(slot, attnum, isnull) : slot_getattr(slot, attnum, isnull);
}
extern bool sift_tbl_is_f2_oid(Oid relid);
extern bool sift_tbl_is_f1_oid(Oid relid);
#define sift_tbl_require ((void (*)(Relation rel)) sift_vtbl_table_am[9])
extern Relation sift_tbl_open_verifiable(Oid relid);
#ifndef SIFT_COLTAG_WIDE_BLOB
#define SIFT_COLTAG_WIDE_BLOB		0xFE
#endif
typedef struct SiftTblBlobRef
{
	uint32		magic;
	uint32		raw_len;
	uint32		stored_len;
	uint32		crc32c;			/* of the stored bytes */
	uint16		flags;
	uint16		nextents;
	uint32		pad;
	uint64		gen;			/* the generation of the pages: a page of an extent that was reused tells itself */
	SiftExtent	ext[FLEXIBLE_ARRAY_MEMBER];
} SiftTblBlobRef;
StaticAssertDecl(offsetof(SiftTblBlobRef, ext) == 32, "SiftTblBlobRef header is 32 bytes");
static inline void
sift_tbl_tid_unpack(ItemPointer tid, uint64 addr)
{
	ItemPointerSet(tid, (BlockNumber) (addr >> 16), (OffsetNumber) (addr & 0xFFFF));
}
typedef struct SiftTblTidPool
{
	uint64		next_vblock;
	uint64		end_vblock;
	uint64		ensure_nrows;
	uint64		ensure_epoch;
	uint32		refill_vblocks;
	OffsetNumber next_off;
} SiftTblTidPool;
struct SiftTblBulkState;
extern void sift_tbl_track_reindex_build(Oid oid, bool concurrent);
extern bool sift_tbl_defer_derived_build(Oid oid);
extern void sift_concurrent_validation_remember(Relation heap, Relation index, TableScanDesc scan);
extern bool sift_concurrent_validation_start(Relation heap, Relation index);
extern void sift_concurrent_validation_arm(Relation heap);
#endif /* SIFT_COL_FFI_H */
