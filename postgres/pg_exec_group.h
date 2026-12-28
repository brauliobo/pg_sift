#ifndef SIFT_AGG_EXEC_PG_GROUP_H
#define SIFT_AGG_EXEC_PG_GROUP_H
#include "postgres/ffi.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "utils/sortsupport.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "core/store/ops.h"
typedef struct FirstPgState {
	TupleDesc	desc;
	FmgrInfo	hashfn[SIFT_AGG_FIRST_MAX_COLS];
	FmgrInfo	eqfn[SIFT_AGG_FIRST_MAX_COLS];
	SortSupportData ss[SIFT_AGG_FIRST_MAX_COLS];
	TupleTableSlot *held, *spilled;
	TupleDesc	sdesc;
	TupleTableSlot *sput, *sget;
	MemoryContext row_cx;
} FirstPgState;
typedef struct R3HashRow {
	MinimalTuple tuple;
	uint64		hash;
	bool		matched;
	int64		next;
	Datum	   *key;
	bool	   *isnull;
} R3HashRow;
typedef struct R3TwoHashPg {
	ExprState **cell_key, **spine_key;
	FmgrInfo   *eq, *spine_eq, *cell_hash, *spine_hash;
	ExprState  *match;
	ExprContext *econtext;
} R3TwoHashPg;
typedef struct R3TwoHash {
	int			nkeys;
	R3TwoHashPg *pg_keys;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;
	bool	   *key_byval;
	Oid		   *spine_typid;
	int16	   *cell_len;
	bool	   *cell_byval;
	bool		left, allow_spill, unique_keys, has_match;
	TupleTableSlot *slot;
	R3HashRow  *row;
	int64		nrows;
	Size		bytes;
	uint64		budget;
	MemoryContext cx, rows_cx, eval_cx, probe_cx;
	SiftSpillSet *spill, *cell_spill;
	uint32		nparts;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *cell_buf;
	uint32		cell_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int64	   *bucket;
	uint64		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint64		probe_hash;
	int64		at;
} R3TwoHash;
#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/planmain.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"
#include "core/sift.h"
#include "access/heapam.h"
#include "datatype/timestamp.h"
#include "access/nbtree.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_amop.h"
#include "catalog/pg_amproc.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language.h"
#include "catalog/pg_opfamily.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "executor/functions.h"
#include "executor/nodeSubplan.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/subselect.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_relation.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/predicate.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/catcache.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/rls.h"
#include "utils/uuid.h"
#include "bm25/ffi.h"
#include "core/ffi.h"
#define P(T, x) ((T *) (uintptr_t) (x))
#define U(p) SIFT_U64_PTR(p)
#define F64U(d) (((union { double f; uint64 u; }) {.f = (d)}).u)
#define U64F(x) (((union { uint64 u; double f; }) {.u = (x)}).f)
#define MK(T, ...) ile_nd(sizeof(T), &(T){.type = T_##T, __VA_ARGS__})
#define XMK(T, ...) ile_nd(sizeof(T), &(T){.xpr.type = T_##T, __VA_ARGS__})
static inline uint64 p2(uint64 *o, uint64 a, uint64 b) { return (o[0] = a), (o[1] = b), a; }
static inline uint64 p3(uint64 *o, uint64 a, uint64 b, uint64 c) { return (o[0] = a), (o[1] = b), (o[2] = c), a; }
static inline uint64 p4(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d) { return (o[0] = a), (o[1] = b), (o[2] = c), (o[3] = d), a; }
static inline uint64 p5(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e) { return (o[4] = e), p4(o, a, b, c, d); }
static inline uint64 p6(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f) { return (o[4] = e), (o[5] = f), p4(o, a, b, c, d); }
static inline uint64 p8(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f, uint64 g, uint64 h) { return (o[4] = e), (o[5] = f), (o[6] = g), (o[7] = h), p4(o, a, b, c, d); }
static inline void *ile_nd(Size sz, const void *src) { return memcpy(palloc(sz), src, sz); }
typedef struct SiftTestTable
{
	TupleDesc	desc;
	int			nkeys;
	AttrNumber	keys[INDEX_MAX_KEYS];
	int			nrows;
	HeapTuple  *rows;
} SiftTestTable;
extern SiftTestTable *sift_test_load_rows(MemoryContext cx, EState *estate, Oid indexoid);
extern const SiftStoreOps sift_test_bridge_ops;
extern SiftCardStatsView sift_test_card_view;
extern void sift_test_bridge_init(void);
#include "catalog/pg_constraint.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "optimizer/cost.h"
#include "utils/guc.h"
#include "core/compat.h"
typedef struct SiftRsPgCaps
{
	uint16		pg_major;
	bool		json_null_cast_raises;
	bool		supports_semi_unique_path;
	bool		rowcompare_index_quals;
	bool		tracks_disabled_nodes;
	bool		supports_not_enforced;
	bool		supports_explain_sift;
} SiftRsPgCaps;
typedef struct SiftRsPgCostParams
{
	double		seq_page_cost;
	double		random_page_cost;
	double		cpu_tuple_cost;
	double		cpu_index_tuple_cost;
	double		cpu_operator_cost;
	double		parallel_setup_cost;
	double		parallel_tuple_cost;
	uint64		work_mem_bytes;
	double		hash_mem_multiplier;
	double		effective_cache_pages;
	double		shared_buffers_pages;
	int32		max_parallel_workers_per_gather;
	uint32		granule_rows;
	bool		enable_hashagg;
	bool		enable_hashjoin;
	bool		enable_nestloop;
	bool		enable_indexscan;
	bool		enable_seqscan;
} SiftRsPgCostParams;
typedef struct SiftRsPlannerConfig
{
	bool		enable_agg;
	bool		enable_scope;
	bool		enable_star;
	bool		enable_unnest;
	bool		enable_hybrid;
	bool		enable_fuse;
	bool		enable_cte_rewrite;
	bool		enable_adaptive_keys;
	bool		force_agg;
} SiftRsPlannerConfig;
typedef struct SiftRsPartLeafPrice
{
	double		fixed;
	double		open;
	double		run;
	double		emit;
	double		alone;
	double		rows;
	double		tuples;
} SiftRsPartLeafPrice;
extern SiftRsPgCaps sift_pg_plan_caps(void);
extern SiftRsPgCostParams sift_pg_cost_params(void);
extern SiftRsPlannerConfig sift_pg_planner_config(void);
extern int32 sift_pg_path_disabled_nodes(const Path *p);
extern void sift_pg_path_set_disabled_nodes(Path *p, int32 n);
extern void sift_add_path(RelOptInfo *rel, Path *path);
extern bool sift_pg_path_more_disabled(const Path *a, const Path *b);
extern bool sift_pg_path_less_disabled(const Path *a, const Path *b);
extern bool sift_pg_constraint_enforced(Form_pg_constraint con);
extern Node *sift_pg_append_part_prune(const PlannedStmt *stmt, const Plan *plan);
#include "bm25/query/query.h"
#define PG_TRY_LEAF(err, body) \
	do { SiftStatus _st; SIFT_HOST_TRY((err), _st) { body; } SIFT_HOST_CATCH(); return _st; } while (0)
typedef struct Bm25aScanKey
{
	AttrNumber attno;
	uint16 strategy;
	bool is_null;
	Datum arg;
} Bm25aScanKey;
typedef struct Bm25aIndexInfo
{
	Oid relid, heap_relid;
	int nkeyatts, natts;
	bool is_unique, nulls_not_distinct, is_valid, is_ready, has_pred, is_sift_am;
	uint8 relkind;
	bool positions;
	int analyzer_kind, build_segments;
	float4 k1, b;
} Bm25aIndexInfo;
typedef struct Bm25aDocTextState
{
	bool snapshot;
	uint32 batch_left;
	BlockNumber nblocks;
	bool settle, has_window;
	uint32 nwin, wpos, wmax;
} Bm25aDocTextState;
typedef struct Bm25aDirMeta
{
	uint32 version;
	int nsegs;
	uint32 meta_flags;
	bool layout_differs;
} Bm25aDirMeta;
typedef struct Bm25aLexRes
{
	int status, len;
} Bm25aLexRes;
typedef struct Bm25aFuncArgs
{
	int nargs;
	bool isnull[6];
	Datum vals[6];
	Oid arg0_type, collation;
	MemoryContext fn_mcxt;
	void *fn_extra, *rsinfo;
	bool arg0_is_const;
} Bm25aFuncArgs;
typedef struct Bm25aSupportInfo
{
	int kind;
	Oid funcid;
	bool is_match_func, is_match_idx_func, is_join, has_root;
	PlannerInfo *root;
	Node *arg0, *arg1, *arg2;
	int var_relid;
	bool arg1_is_nonnull_const, arg2_is_const;
	Oid arg2_oid;
	bool idx_matches_am_single;
	Oid idx_oid, idx_collation;
} Bm25aSupportInfo;
typedef struct Bm25aSharedInfo
{
	int nparticipants;
	Size budget, scan_budget, resident_budget;
	int unique_partitions;
	bool f21;
	int nworkers_launched;
	double reltuples, indexed;
	int peak_kb;
} Bm25aSharedInfo;
typedef struct BuildStorage
{
	void *fs, *arena, *ref_p, *cut_ptr, *seg_ptr;
	Size budget;
	int npart;
	bool f21;
} BuildStorage;
extern void bm25a_build_storage(const void *shared, BuildStorage *out);
typedef struct Bm25aRangesInfo
{
	int seg_gen;
	bool closed;
	int nruns, nsegs, nranges, writers;
	bool stream, external_fst;
	Size writer_mem;
	uint64 fst_estimate;
	bool is_worker;
	int worker_num;
} Bm25aRangesInfo;
typedef struct Bm25aVarlenaInfo
{
	int kind, raw_size, ext_size, codec;
	Oid toast_relid, toast_valueid;
	const uint8 *data_ptr;
	int data_len;
} Bm25aVarlenaInfo;
typedef struct Bm25aCScanPlanInfo
{
	Oid indexoid, heapoid;
	int mode;
	int64 k, late_rows;
	double gate, gate_to;
	bool ties;
	int group_id;
	bool secure;
	int nqueries, nattrs, nsemi, nkeys, ncols, ngcols;
	bool has_quals, has_cuts, has_bitmap, has_param_attrs, explain_only;
} Bm25aCScanPlanInfo;
typedef struct Bm25aColDesc
{
	int kind, attno, gidx;
} Bm25aColDesc;
typedef struct Bm25aHybridBatch
{
	int n;
	bool has_score;
	const uint64 *tid, *live;
	const uint8 *col_tag;
	const bool *col_isnull;
	const char *const *col_s;
	const uint32 *col_slen;
} Bm25aHybridBatch;
typedef struct SiftBuildParLayoutC
{
	Size participants, partitions, unique_offset, parts_offset, spool_offset, spool_budget, queue_offset, shared_size, budget, resident_budget;
} SiftBuildParLayoutC;
extern SiftStatus bm25a_rs_own_try(MemoryContext cx, void *p, void (*d) (void *), void **o, SiftErrBuf *e);
extern SiftStatus bm25a_run_in_subxact_try(void (*cb) (void *), void *arg, bool *had_err, SiftErrBuf *e);
extern Oid bm25a_rel_must_exist(Oid r);
extern bool bm25a_relid_is_sift_table(Oid r);
#include "bm25/runs.h"
typedef enum SiftBm25ColKind
{
	COL_VAR,					/* heap column attno (0: whole row, < 0: system column) */
	COL_SCORE,
	COL_MAX_SCORE,
	COL_COUNT
} SiftBm25ColKind;
typedef struct SiftCol
{
	SiftBm25ColKind kind;
	int			attno;
	int			gidx;			/* SIFT_MODE_COUNT: index into gcol[] for COL_VAR */
} SiftCol;
#define PREFETCH_PAGES	16
typedef struct KeyRow
{
	ItemPointerData tid;
	float4		score;
	Datum	   *key;
	bool	   *isnull;
} KeyRow;
#include "utils/tuplestore.h"
typedef struct Bm25aWrapState
{
	CustomScanState css;
	void	   *rs;
	TupleTableSlot *(*next_cb) (void *);
} Bm25aWrapState;
typedef struct CScanHead
{
	SiftIndexState *st;
	SiftPlan   *plan;
	SiftFilter *filter;
	SiftFilter *kfilter;
	SiftRanker *rank;
	SiftMatchIter *it;
	SiftHitSpill *ktie_in;
	SiftHitSpill *kties;
	Relation	heap;
	Relation	index;
	TupleTableSlot *heapslot;
	void	   *kcache_rs;
	MemoryContext cxt;
	MemoryContext tmpcx;
	MemoryContext kcx;
	float4	   *group_floor;
	void	   *vis_ptr;
	void	   *par_ptr;
	void	   *bitmap;
	void	   *quals;
	void	   *attr_ptr;
	bool		(*vcb) (void *, ItemPointer, bool, text **);
	void	   *varg;
	int			ncols;
	int			ngcols;
	int			nkeys;
	int			nattr;
	int			nattr_base;
	bool		vis_open;
	bool		has_attr_param;
	bool		heap_is_pg_heap;
	bool		kincluded;
	int			gcol[SIFT_ATTR_MAXCOLS];
	int			ahead_pos;
	int			ahead_n;
	BlockNumber ahead_blk;
	bool		ahead_done;
	SiftPageMatch ahead[PREFETCH_PAGES];
} CScanHead;
typedef struct CScanPg
{
	CScanHead	hd;
	CustomScanState *node;
	bool		heap_opened;
	IndexInfo  *iinfo;
	TupleTableSlot *loadslot, *rowslot;
	List	   *queries, *semi;
	bool	   *query_any;
	ExprState  *cuts, *secure_expr;
	ExprState **attr_param;
	Oid		   *attr_ptype;
	SiftCol    *col;
	AttrNumber	gattno[SIFT_ATTR_MAXCOLS];
	Oid			gtype[SIFT_ATTR_MAXCOLS];
	ExprState **keyexpr;
	SortSupportData *keysort;
	int16	   *keylen;
	Oid		   *keytype;
	int		   *keyinclude;
	bool	   *keybyval;
	SiftVis		vis;
	SiftPar		par;
	Datum	   *kkey;
	bool	   *knull;
	Size		kbytes;
	int			nclause;
	ExprState **fb_doc, **fb_query;
	bool	   *fb_any;
	Oid		   *fb_index;
	SiftAnalyzer **fb_an;
	SiftQuery **fb_q;
	Tuplestorestate *fb_rows;
	TableScanDesc fb_scan;
	TupleTableSlot *fb_saved_slot;
} CScanPg;
extern SiftStatus bm25a_cscan_exec_leaf_try(CustomScanState *node, Oid idxoid, CScanPg *h, TupleTableSlot *(*ncb) (void *), TupleTableSlot *(*ecb) (void *), bool *epq_out, TupleTableSlot **sl_out, SiftErrBuf *err);
extern void bm25a_csc_init_cols(CScanPg *h, CustomScan *cs, int mode);
extern TupleTableSlot *bm25a_csc_fill_slot(CScanPg *h, float4 sc, float4 max_sc);
extern bool bm25a_csc_ranked_vis(CScanPg *h, ItemPointer tid);
extern bool bm25a_csc_verify_kept(void *arg, ItemPointer tid, bool wd, text **doc);
extern bool bm25a_csc_group_verify(void *arg, ItemPointer tid, bool wd, text **doc, int64 *ks, uint8 *nm);

/* === f2_storage_requests.h === */
#pragma once
typedef struct BuildMetadata
{
	uint64 value;
	uint64 reserved_values[5];
	int64 position;
	int64 reserved_positions[1];
	double reserved_costs[2];
	void * index;
	void * info;
	void * descriptor;
	void * reserved_pointers[7];
	uint32 oid;
	uint32 block;
	uint32 reserved_ids[6];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 reserved_indices[3];
} BuildMetadata;

typedef struct BuildRuntime
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 reserved_positions[2];
	double reserved_costs[2];
	void * state;
	void * relation;
	void * page;
	void * reserved_pointers[7];
	uint32 oid;
	uint32 reserved_ids[7];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 reserved_indices[3];
} BuildRuntime;

typedef struct BuildIndex
{
	uint64 value;
	uint64 size;
	uint64 offset;
	uint64 reserved_values[3];
	int64 position;
	int64 reserved_positions[1];
	double rows_estimate;
	double reserved_costs[1];
	void * heap;
	void * index;
	void * info;
	void * state;
	void * slot;
	void * fetch;
	void * context;
	void * snapshot;
	void * worker;
	void * reserved_pointers[1];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 reserved_ids[5];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 reserved_indices[3];
} BuildIndex;

typedef struct StageRows
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 reserved_positions[2];
	double reserved_costs[2];
	void * relation;
	void * rows;
	void * page;
	void * buffer;
	void * source;
	void * target;
	void * entry;
	void * reserved_pointers[3];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 reserved_ids[5];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 ordinal;
	int32 reserved_indices[2];
} StageRows;

typedef struct DeleteMetadata
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 reserved_positions[2];
	void * relation;
	void * state;
	void * context;
	void * descriptor;
	void * reserved_pointers[4];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 reserved_ids[5];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 ordinal;
	int32 width;
	int32 status;
} DeleteMetadata;

typedef struct WriteDeletes
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 reserved_positions[2];
	void * relation;
	void * snapshot;
	void * page;
	void * records;
	void * source;
	void * reserved_pointers[3];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 reserved_ids[5];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 reserved_indices[5];
} WriteDeletes;

typedef struct UniqueIndex
{
	uint64 value;
	uint64 size;
	uint64 offset;
	uint64 reserved_values[3];
	int64 reserved_positions[2];
	void * index;
	void * heap;
	void * key;
	void * slot;
	void * context;
	void * values;
	void * nulls;
	void * reserved_pointers[1];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 reserved_ids[5];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 reserved_indices[5];
} UniqueIndex;

typedef struct StorageMetadata
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 reserved_positions[2];
	double reserved_costs[2];
	void * relation;
	void * name;
	void * descriptor;
	void * snapshot;
	void * owner;
	void * anchors;
	void * reserved_pointers[2];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 xid;
	uint32 flags;
	uint32 reserved_ids[3];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 ordinal;
	int32 width;
	int32 status;
} StorageMetadata;

typedef struct StoreLayout
{
	uint64 value;
	uint64 reserved_values[5];
	int64 reserved_positions[2];
	double reserved_costs[2];
	void * store;
	void * host;
	void * schema;
	void * kinds;
	void * columns;
	void * keys;
	void * parent;
	void * metadata;
	uint32 oid;
	uint32 block;
	uint32 reserved_ids[6];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 ordinal;
	int32 width;
	int32 status;
} StoreLayout;

typedef struct StorageAccess
{
	uint64 value;
	uint64 reserved_values[5];
	int64 reserved_positions[2];
	double rows_estimate;
	double reserved_costs[1];
	void * relation;
	void * context;
	void * result;
	void * source;
	void * reserved_pointers[4];
	uint32 oid;
	uint32 block;
	uint32 reserved_ids[6];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 reserved_indices[4];
} StorageAccess;

typedef struct PartitionTier
{
	uint64 value;
	uint64 size;
	uint64 reserved_values[4];
	int64 position;
	int64 reserved_positions[1];
	double reserved_costs[2];
	void * relation;
	void * partition;
	void * data;
	void * source;
	void * target;
	void * reserved_pointers[3];
	uint32 oid;
	uint32 block;
	uint32 part_id;
	uint32 xid;
	uint32 flags;
	uint32 length;
	uint32 reserved_ids[2];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 reserved_indices[4];
} PartitionTier;

typedef struct ColumnProjection
{
	uint64 value;
	uint64 size;
	uint64 offset;
	uint64 reserved_values[3];
	int64 reserved_positions[2];
	double reserved_costs[2];
	void * relation;
	void * index;
	void * predicate;
	void * context;
	void * values;
	void * columns;
	void * reserved_pointers[2];
	uint32 oid;
	uint32 block;
	uint32 reserved_ids[6];
	int32 kind;
	int32 mode;
	int32 result_code;
	int32 count;
	int32 detail;
	int32 reserved_indices[3];
} ColumnProjection;


#endif /* SIFT_AGG_EXEC_PG_GROUP_H */
