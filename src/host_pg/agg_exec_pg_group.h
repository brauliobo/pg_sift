#ifndef SIFT_AGG_EXEC_PG_GROUP_H
#define SIFT_AGG_EXEC_PG_GROUP_H
#include "host_pg/ffi_pg.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "utils/sortsupport.h"
#include "agg/ffi.h"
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
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/join/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/ffi.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"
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
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/topn/ffi.h"
#include "agg/win/ffi.h"
#include "bm25/ffi.h"
#include "core/ffi.h"
#include "core/maint/maint.h"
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
extern bool sift_pg_path_more_disabled(const Path *a, const Path *b);
extern bool sift_pg_path_less_disabled(const Path *a, const Path *b);
extern bool sift_pg_constraint_enforced(Form_pg_constraint con);
extern Node *sift_pg_append_part_prune(const PlannedStmt *stmt, const Plan *plan);
#endif
