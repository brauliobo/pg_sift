#ifndef SIFT_HOST_PG_F2_ROOT_PG_H
#define SIFT_HOST_PG_F2_ROOT_PG_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "utils/timestamp.h"
#include "access/heapam.h"
#include "common/percentrepl.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "storage/bulk_write.h"
#include "utils/fmgroids.h"
#include "utils/selfuncs.h"
#include "agg/ext.h"
#include "agg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/journal.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"
static inline bool
ord_is_time(Oid t)
{
	return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}
static inline bool
ord_key_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || ord_is_time(t);
}
static inline int64
ord_value(Oid t, Datum d)
{
	if (t == INT2OID)
		return DatumGetInt16(d);
	if (t == INT4OID || t == DATEOID)
		return DatumGetInt32(d);
	return DatumGetInt64(d);
}
#include "datatype/timestamp.h"
#include "utils/tuplesort.h"
#include "access/visibilitymap.h"
#include "catalog/pg_operator_d.h"
#include "commands/progress.h"
#include "funcapi.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "utils/xid8.h"
#include "col/skip/skip.h"
#include "col/f2/tier/ffi.h"
#include "col/pg.h"
#define F2AGG_TRY_RET(err, ty, defval, stmt) \
	do { \
		ty volatile _res = (defval); \
		SiftStatus _st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _st) { _res = (stmt); } \
		SIFT_HOST_CATCH(); \
		if (_st != SIFT_STATUS_OK) \
			_res = (defval); \
		return _res; \
	} while (0)
#include "utils/typcache.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/table.h"
#include "common/pg_lzcompress.h"
#include "executor/spi.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/l0/shard_dir.h"
#define ST_C(T, x) ((const T *) (x))
#define ST_M(T, x) ((T *) (x))
#define PIN_CX_MAX_BLOCK (16 * 1024)
extern bool sift_vm_rmgr_active(void);
extern uint64 sift_r3_pin_cache_oldest(void *ctx);
extern bool sift_r3_pin_cache_evict_one(void *ctx);
extern void sift_r3_pin_cache_evict_all(void *ctx);
#define sift_r3_pin_cache_invalidate ((void (*)(uint32 hashvalue)) sift_vtbl_f2_storage_host_pg[258])
extern void sift_r3_gbuf_on_xact_end(void);
extern void sift_r3_gbuf_on_subxact(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid);
extern void sift_r3_pin_hold_gone_cb(void *pin);
extern void sift_r3_gbuf_hold_gone_cb(void *gb);
extern bool sift_rs_proj_validate(Relation index, const SiftDerivedBase *base, bool creating);
extern void *sift_rs_proj_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_rs_proj_build_part_cb(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *source, SiftDerivedBuild *build);
extern bool sift_rs_proj_merge_part_cb(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque, const SiftDerivedSourcePart *src, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
extern bool sift_rs_proj_reuse_part_cb(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
extern void sift_rs_proj_hash_options_cb(Relation index, StringInfo spec);
extern uint64 sift_rs_proj_col_delta_bloom_cb(const void *spec);
#define ST_OP_WRAP(fn, type, call) \
SiftStatus fn(type *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/wait_event.h"
#include "access/xlogutils.h"
#include "catalog/pg_am_d.h"
#include "commands/tablespace.h"
#include "tcop/tcopprot.h"
#include "utils/pg_lsn.h"
#include "utils/relfilenumbermap.h"
struct SiftF2Build
{
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	SiftDerivedListBuildView derived;
	SiftRowBuf *rb;
	SiftCell   *cells;
	SiftCell  **elem;
	MemoryContext cx;
	MemoryContext runcx;		/* what writing one run allocates: the part, its sections and the commit; reset after each run */
	MemoryContext rowcxt;
	SiftPendDelRec *ended;		/* the rows of the run the heap has deleted but a snapshot may still see: deleted in the part once it is committed */
	int			nended;
	int			capended;
	SiftPartDesc written[SIFT_PARTLIST_CAP];	/* the parts of the runs not yet in the manifest: one commit takes a page of them */
	int			nwritten;
	uint64		budget;
	uint64		rows;
	SiftF2RowTicker tick;
	int			nparticipants;
	SiftF2UniqueBuild *unique;	/* the rows of a unique index by key, to find two of one key (NULL: the index is not unique) */
	SiftF2BuildHand *hand;		/* a participant of a parallel build: where the parts it ends with wait for the commit of the leader (NULL: it commits them) */
	SiftF2BuildGens *gens;		/* the generations the leader reserved for the runs of the participants */
	LWLock	   *commit_lock;	/* serializes intermediate commits across a parallel build's lock group */
	bool	   *range_gen_taken;	/* a staged parallel build: the ranges whose first part took its reserved generation */
	int			ranges;
	int			range;
	const SiftF2BuildRange *splits;
	double		est_comp_bytes;
	SiftF2BuildRangeOut *range_out;
	bool		ranged_committed;
	SiftF2Stage *stage;
	bool		presorted;
	bool		keys_cover_order;
	bool		tiny;			/* a part of the build is small enough for sift_compact_pack_tails */
	struct SiftF2ScopeFuse *fuse;	/* the summaries written with the parts (NULL: built after them) */
	uint32		scopes_fused;	/* the scopes the leader published, a bit each by ordinal */
	int			parts_written;
#ifdef SIFT_TESTING
	SiftF2StageStats stage_stats;
#endif
};
#include "core/host.h"
#include "storage/ipc.h"
#include "storage/procarray.h"
#include "core/maint/ffi.h"
#define TABLE_NAME		"sift_l0_gc"
#define TRANCHE_NAME	"sift_l0_claim"
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0Table
{
	SiftL0GroupCommit gc;
	SiftL0HotTable hot;
} SiftL0Table;
#include "col/f2/cube/int.h"
#define BL_C(T, x) ((const T *) (x))
#define BL_M(T, x) ((T *) (x))
#define BL_VQ_BYTES (16 * 1024)
#define BL_RMGR_ID 142
#define BL_XLOG_L0_APPEND 0x50
struct SiftF2BuildSnapshot {
	Size		bytes;
	char		snapshot[FLEXIBLE_ARRAY_MEMBER];
};
typedef struct BlSampleWrap {
	void	   *sample;
	IndexInfo  *info;
	EState	   *estate;
	ExprContext *econtext;
	ExprState  *qual;
} BlSampleWrap;
typedef struct BlValInsert {
	Relation	heap, index;
	IndexInfo  *info;
	ValidateIndexState *state;
	EState	   *estate;
	ExprContext *expr;
	ExprState  *predicate;
	TupleTableSlot *slot;
} BlValInsert;
typedef struct BlCandRows {
	MemoryContext cx;
	Size		peak;
	Tuplestorestate *rows;
	TupleDesc	desc;
} BlCandRows;
typedef struct BlHrefCur {
	Relation	heap;
	Snapshot	snap;
	SnapshotData nonvac;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
	IndexInfo  *iinfo;
	EState	   *estate;
	Datum	   *values;
	bool	   *isnull, is_heap, pruned, want_att[INDEX_MAX_KEYS];
	BlockNumber *blks;
	uint32		nblks, bpos;
	ReadStream *stream;
	Buffer		held;
	HeapTupleData htup;
} BlHrefCur;
extern SiftStatus sift_href_open(Relation index, Snapshot snap, bool any, const bool *want_att, BlockNumber *blks, uint32 nblks, Datum **values, bool **isnull, BlHrefCur **out, SiftErrBuf *err);
extern SiftStatus sift_href_close(BlHrefCur *c, SiftErrBuf *err);
extern SiftStatus sift_href_fetch(BlHrefCur *c, const ItemPointerData *ctid, bool *frozen, CommandId *cmin, bool *out, SiftErrBuf *err);
extern SiftStatus sift_href_fetch_own(BlHrefCur *c, const ItemPointerData *ctid, bool *out, SiftErrBuf *err);
extern SiftStatus sift_href_project(BlHrefCur *c, SiftErrBuf *err);
extern SiftStatus sift_href_reset(BlHrefCur *c, SiftErrBuf *err);
#ifdef SIFT_TESTING
extern SiftStatus sift_test_shard_wait(Relation rel, uint64 part_id, uint32 shard, bool second, SiftErrBuf *err);
extern SiftStatus sift_test_hot_exit(uint64 part_id, SiftErrBuf *err);
#endif
extern void sift_rs_f2_build_worker(dsm_segment *seg, shm_toc *toc);
#define sift_rs_f2_validate_worker ((void (*)(dsm_segment *seg, shm_toc *toc)) sift_vtbl_f2_storage_host_pg[274])
extern SiftStatus sift_r3_build_cb(void *arg, ItemPointer tid, Datum *values, bool *isnull, bool tupleIsAlive, SiftErrBuf *err);
extern SiftStatus sift_r3_build_sample_row(void *sample, ItemPointer tid, Datum *values, bool *isnull, int range, SiftErrBuf *err);
#define sift_r3_l0_hot_release_held_on_exit ((void (*)(void)) sift_vtbl_f2_storage_host_pg[257])
extern void sift_l0_note(int event);
extern void sift_l0_phase_visit(int group, int which);
extern uint32 sift_l0_my_shard(void);
extern void sift_stage_note_flush(void);
extern void sift_stage_note_sub_scan(void);
extern SiftStatus sift_l0_hot_table(SiftL0Table **out, SiftErrBuf *err);
extern SiftStatus sift_l0_part_queue(Relation rel, uint64 part_id, pg_atomic_uint32 **streak, pg_atomic_uint32 **epochs, SiftErrBuf *err);
extern bool sift_test_dsm_fails(const char *tag);
extern SiftStatus sift_l0_log_append(Relation rel, Buffer buf, void *rec, uint32 rec_len, bool is_new, char *batch, uint32 batch_len, SiftErrBuf *err);
#define sift_rs_l0_apply_page ((void (*)(char *page, const void *rec, const char *batch)) sift_vtbl_f2_storage_host_pg[276])
#define sift_f2_scope_fuse_par_leader ((void (*)(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out, int nranges, bool concurrent)) sift_vtbl_f2_scope_host_pg[23])
extern void sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa);
#define sift_f2_scope_fuse_par_cleanup ((void (*)(void *fuse_shm, dsa_area *dsa)) sift_vtbl_f2_scope_host_pg[22])
struct BuildIndex;
extern void sift_f2_progress_row(SiftF2RowTicker *t);
extern Oid sift_bl_set_col_building(Oid oid);
extern SiftStatus sift_bl_worker_abort_set(SiftF2Build *bs, SiftErrBuf *err);
extern SiftStatus sift_bl_tuplesort_est(int np, Size *out, SiftErrBuf *err);
extern Size sift_bl_dsa_min_size(void);
extern int sift_bl_max_safe_fds(void);
extern void sift_bl_spin_init(void *lock);
extern void sift_bl_spin_acquire(void *lock);
extern void sift_bl_spin_release(void *lock);
extern SiftStatus sift_bl_buffile_close_slot(void **slot, bool unwind, SiftErrBuf *err);
extern void sift_bl_phase_visit(int32 which);
extern SiftStatus sift_bl_val_heap_blocks(Relation heap, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_bl_file_close(int fd, SiftErrBuf *err);
extern SiftStatus sift_bl_table_endscan(void *scan, SiftErrBuf *err);
extern Size sift_bl_debug_query_len(void);
extern SiftStatus sift_bl_val_ins_end(void *ins, IndexInfo *info, SiftErrBuf *err);
extern SiftStatus sift_bl_log_debug1(const char *msg, SiftErrBuf *err);
extern void sift_bl_stats_monotonic(void);
extern void sift_bl_stats_set(const struct SiftF2StageStats *stats, int32 ranges, int32 parts_written, int32 workers);
extern void sift_bl_stats_on_error(void);
extern void sift_bl_par_add_worker_batches(int *slot);
extern void sift_bl_par_merge_worker_batches(int val);
extern void sift_bl_par_set_col_workers(int n);
extern void sift_bl_stage_stats_set_cur(struct SiftF2StageStats *stats);
extern SiftStatus sift_bl_stage_stats_add(int32 field_id, uint64 count, SiftErrBuf *err);
extern bool sift_bl_stage_in_validation(void);
extern SiftStatus sift_bl_par_workers_info(Relation heap, const IndexInfo *info, int *req_out, BlockNumber *blocks_out, double *tuples_out, SiftErrBuf *err);
extern SiftStatus sift_bl_par_scan_est(Relation heap, Snapshot snap, Size *out, SiftErrBuf *err);
extern SiftStatus sift_bl_par_init_scan(Relation heap, void *pscan, Snapshot snap, SiftErrBuf *err);
extern SiftStatus sift_bl_par_beginscan(Relation heap, void *pscan, void **out, SiftErrBuf *err);
extern uint32 sift_bl_wait_event_par_build(void);
extern SiftStatus sift_bl_par_dsa_create_in_place(void *place, Size sz, int tranche, void *seg, Size init_seg, Size max_seg, SiftErrBuf *err);
extern SiftStatus sift_bl_par_dsa_attach_in_place(void *place, void *seg, void **out, SiftErrBuf *err);
extern SiftStatus sift_bl_par_tuplesort_init(void *ss, int np, void *seg, SiftErrBuf *err);
extern SiftStatus sift_bl_par_tuplesort_attach(void *ss, void *seg, SiftErrBuf *err);
extern void *sift_bl_shared_fileset_fs(void *sfs);
extern void sift_bl_shred_reset_keys(Relation rel);
extern SiftStatus sift_bl_buffile_export_close(void *bf, SiftErrBuf *err);
extern SiftStatus sift_bl_buffile_delete_fileset(void *sfs, const char *name, SiftErrBuf *err);
extern SiftStatus sift_bl_buffile_open_fileset(void *sfs, const char *name, void **out, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op1(struct BuildIndex *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op3(struct BuildIndex *r, SiftErrBuf *err);
#define SIFT_REPORT(call) \
	do { \
		SiftStatus st; \
		SIFT_HOST_TRY(err, st) { call; } \
		SIFT_HOST_CATCH(); \
		return st; \
	} while (0)
#define BL_OP_WRAP(fn, type, call) \
SiftStatus fn(type *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}

/* === f2_planner_requests.h === */
#pragma once

typedef struct F2AsNodeInfo
{
	void * node;
	int32 kind;
	uint32 identifier;
	uint32 metadata;
	void * arguments;
	int32 attribute;
	uint32 type_id;
	uint32 collation;
	bool is_null;
	uint64 datum;
	void * cases;
	void * default_result;
	void * condition;
	void * result;
} F2AsNodeInfo;
typedef struct F2AsRelInfo
{
	void * relation;
	void * indexes;
	void * paths;
	void * restrictions;
	uint32 relid;
	double rows;
} F2AsRelInfo;
typedef struct F2AsIndexInfo
{
	void * index;
	uint32 oid;
	uint32 access_method;
	bool hypothetical;
	bool no_predicate;
	bool predicate_ok;
	int32 columns;
	void * keys;
} F2AsIndexInfo;
typedef struct F2AsPlannerKeys
{
	void * root;
	void * pathkeys;
	void * limit;
	void * offset;
} F2AsPlannerKeys;
typedef struct F2AsPathKey
{
	void * key;
	void * members;
	uint32 collation;
	uint32 family;
	bool descending;
	bool nulls_first;
	void * expression;
} F2AsPathKey;
typedef struct F2AsRestriction
{
	void * clause;
	void * restriction;
} F2AsRestriction;
typedef struct F2AsStringValue
{
	void * value;
	void * node;
} F2AsStringValue;
typedef struct F2AsLimits
{
	void * query;
	void * limit;
	void * offset;
} F2AsLimits;
typedef struct F2AsMakeVar
{
	void * variable;
	int32 attribute;
	uint32 type_id;
	int32 typmod;
	uint32 collation;
} F2AsMakeVar;
typedef struct F2AsNullTest
{
	void * test;
	void * argument;
	bool is_null;
} F2AsNullTest;
typedef struct F2AsRelabel
{
	void * result;
	void * argument;
	uint32 type_id;
	uint32 collation;
} F2AsRelabel;
typedef struct F2AsOpClause
{
	void * clause;
	uint32 operator;
	void * left;
	void * right;
	uint32 collation;
} F2AsOpClause;
typedef struct F2AsBoolNot
{
	void * result;
	void * expression;
} F2AsBoolNot;
typedef struct F2AsScalarArray
{
	uint32 operator;
	bool use_or;
	uint32 collation;
	void * left;
	void * right;
	void * expression;
} F2AsScalarArray;
typedef struct F2AsImplied
{
	bool implied;
	void * predicate;
	void * clauses;
} F2AsImplied;
typedef struct F2AsImmutable
{
	bool immutable;
	void * expression;
} F2AsImmutable;
typedef struct F2AsEstimate
{
	void * result;
	void * root;
	void * expression;
} F2AsEstimate;
typedef struct F2AsVarattnos
{
	void * expression;
	void * attributes;
} F2AsVarattnos;
typedef struct F2AsMutate
{
	void * result;
	void * node;
	int32 attribute;
	uint32 type_id;
	uint32 collation;
	int32 typmod;
} F2AsMutate;
typedef struct F2AsInitExpr
{
	void * state;
	void * expression;
} F2AsInitExpr;
typedef struct F2AsEvalExpr
{
	uint64 datum;
	bool use_context;
	void * state;
	void * context;
	bool is_null;
} F2AsEvalExpr;
typedef struct F2AsCreateContext
{
	uint32 type_id;
	void * context;
	void * params;
} F2AsCreateContext;
typedef struct F2AsResetContext
{
	bool free_context;
	void * context;
} F2AsResetContext;
typedef struct F2AsShapeTest
{
	void * column;
	uint32 type_id;
	int32 strategy;
	uint64 datum;
	int32 alternatives;
	void * predicates;
	int32 count;
} F2AsShapeTest;
typedef struct F2AsZoneEmpty
{
	void * view;
	int32 index;
	uint32 sample;
	int32 column;
	bool empty;
	void * predicates;
	void * spec;
} F2AsZoneEmpty;
typedef struct F2AsCardView
{
	void * view;
	uint32 relid;
	bool required;
} F2AsCardView;
typedef struct F2AsInitInput
{
	void * input;
	void * relation;
} F2AsInitInput;
typedef struct F2AsTimeBound
{
	bool valid;
	void * expression;
	void * spec;
	void * bound;
} F2AsTimeBound;
typedef struct F2AsEvalConst
{
	bool valid;
	void * spec;
	void * expression;
	uint64 datum;
	bool is_null;
} F2AsEvalConst;
typedef struct F2AsJsonMember
{
	bool valid;
	void * expression;
	bool text_output;
	void * document;
	void * key;
} F2AsJsonMember;
typedef struct F2AsMemberCol
{
	void * spec;
	int32 column;
	int32 attribute;
	uint32 type_id;
	bool jsonb_cast;
	void * path;
} F2AsMemberCol;
typedef struct F2AsJsonKeys
{
	void * spec;
	uint32 count;
	void * keys;
	int32 index;
} F2AsJsonKeys;
typedef struct F2AsColPreds
{
	void * keys;
	bool valid;
	void * spec;
	int32 count;
	void * predicates;
	bool recheck;
	int32 lanes;
} F2AsColPreds;
typedef struct F2AsOrConsts
{
	void * column;
	void * expression;
	uint32 type_id;
	void * values;
	int32 count;
} F2AsOrConsts;
typedef struct F2AsParseScope
{
	void * scope;
	void * input;
	void * error;
} F2AsParseScope;
typedef struct F2AsSchemaCreate
{
	void * schema;
	void * relation;
	void * options;
	int32 count;
} F2AsSchemaCreate;
typedef struct F2AsPolicy
{
	void * policy;
	void * relation;
	void * schema;
	int32 count;
	void * keys;
	void * options;
} F2AsPolicy;
typedef struct F2AsKll
{
	void * options;
	void * columns;
	void * relation;
	void * settings;
} F2AsKll;
typedef struct F2AsSkipDecl
{
	uint32 count;
	void * declaration;
} F2AsSkipDecl;
typedef struct F2AsProjColumns
{
	void * columns;
	void * store;
	void * spec;
} F2AsProjColumns;
typedef struct F2AsPartSpec
{
	void * store;
	void * part;
	void * spec;
	void * columns;
} F2AsPartSpec;
typedef struct F2AsRowDead
{
	bool dead;
	void * scan;
	void * part;
	uint64 tid;
} F2AsRowDead;
typedef struct F2AsReadOpen
{
	void * reader;
	void * store;
	void * part;
} F2AsReadOpen;
typedef struct F2AsCursorOpen
{
	void * cursor;
	void * reader;
	void * spec;
} F2AsCursorOpen;
typedef struct F2AsCursorNext
{
	bool found;
	void * cursor;
	void * rows;
	int32 count;
} F2AsCursorNext;
typedef struct F2AsCursorSeek
{
	bool found;
	void * cursor;
	void * key;
	void * position;
} F2AsCursorSeek;
typedef struct F2AsCursorClose
{
	void * cursor;
} F2AsCursorClose;
typedef struct F2AsSeekPrepare
{
	int32 count;
	void * spec;
	void * relation;
	void * predicates;
	int32 length;
	void * keys;
	void * result;
} F2AsSeekPrepare;
typedef struct F2AsProjChoose
{
	void * choice;
	void * context;
	void * spec;
} F2AsProjChoose;
typedef struct F2AsServedGens
{
	void * generations;
	void * context;
	void * choice;
	int32 count;
} F2AsServedGens;
typedef struct F2AsDerivedSpec
{
	bool valid;
	void * relation;
	void * base;
	void * spec;
	void * options;
} F2AsDerivedSpec;
typedef struct F2AsDerivedReady
{
	void * relation;
	bool ready;
	bool force;
	void * ledger;
	bool strict;
	void * base;
} F2AsDerivedReady;
typedef struct F2AsNoteUnusable
{
	void * relation;
	void * base;
	void * reason;
} F2AsNoteUnusable;
typedef struct F2AsQuarantineGuard
{
	bool allowed;
	void * relation;
	void * callback;
	void * state;
	void * message;
} F2AsQuarantineGuard;
typedef struct F2AsDerivedBase
{
	void * base;
	void * relation;
	void * spec;
	void * ledger;
	void * context;
} F2AsDerivedBase;
typedef struct F2AsHorizonGuard
{
	bool release;
	void * relation;
	bool guarded;
} F2AsHorizonGuard;
typedef struct F2AsRefuseCandidate
{
	void * context;
	void * candidate;
} F2AsRefuseCandidate;
typedef struct F2AsQuarantinePlanned
{
	void * relation;
} F2AsQuarantinePlanned;
typedef struct F2AsQuarantined
{
	bool quarantined;
	void * relation;
} F2AsQuarantined;
typedef struct F2AsExplain
{
	void * name;
	void * state;
	int32 parts;
} F2AsExplain;
typedef struct F2AsAdvice
{
	uint32 relid;
	int64 rows;
	void * reason;
} F2AsAdvice;
typedef struct F2AsPrune
{
	int32 verdict;
	void * store;
	uint32 granule;
	void * predicates;
	void * context;
} F2AsPrune;
typedef struct F2AsAnswered
{
	bool answered;
	void * store;
	uint32 granule;
} F2AsAnswered;
typedef struct F2AsRaiseError
{
	int32 code;
	void * message;
	void * hint;
} F2AsRaiseError;
typedef struct F2AsCorrupt
{
	void * relation;
	uint64 segment;
	void * message;
} F2AsCorrupt;
typedef struct F2AsInvariant
{
	void * message;
} F2AsInvariant;
typedef struct F2AsFilterAction
{
	bool accepted;
	void * callback;
	void * context;
	void * filter;
} F2AsFilterAction;
typedef struct F2AsInvoke
{
	void * callback;
	void * context;
} F2AsInvoke;
typedef struct F2AsRecheck
{
	bool accepted;
	void * callback;
	void * context;
	uint64 tid;
} F2AsRecheck;
typedef struct F2AsConsume
{
	void * callback;
	void * context;
	void * row;
} F2AsConsume;
typedef struct F2AsSink
{
	bool accepted;
	void * callback;
	void * context;
	void * part;
	bool last;
	void * result;
} F2AsSink;
typedef struct F2AsCompare
{
	bool matched;
	void * callback;
	void * context;
	void * left;
	void * right;
} F2AsCompare;
typedef struct F2AsLookup
{
	void * result;
	void * callback;
	void * context;
	uint64 key;
	uint32 index;
} F2AsLookup;
typedef struct F2AsUnit
{
	void * callback;
	void * scan;
	void * relation;
	void * entry;
	void * descriptor;
	void * pending;
	void * tail;
	uint64 manifest_version;
	void * argument;
} F2AsUnit;
typedef struct F2AsRow
{
	void * callback;
	void * context;
	uint64 tid;
	void * row;
} F2AsRow;


#endif /* SIFT_HOST_PG_F2_ROOT_PG_H */
