#ifndef SIFT_F2_ROOT_PG_H
#define SIFT_F2_ROOT_PG_H
#include "postgres.h"
#include "storage/lock.h"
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
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/ffi.h"
#include "col/f2/scan/int.h"
#include "col/f2/vacuum/ffi.h"
#include "core/scan_types.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"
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
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"
#include "col/f2/tier/ffi.h"
#include "col/granule/filter.h"
#include "col/pg.h"
#include "core/maint/maint.h"
#include "table/f2/ffi.h"
#include "table/ffi.h"
typedef struct SiftF2AsPgReq
{
	void	   *p[12];
	uint64		u64[6];
	int64		i64[4];
	double		f64[4];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftF2AsPgReq;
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
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "core/pg.h"
#include "utils/typcache.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/table.h"
#include "common/pg_lzcompress.h"
#include "executor/spi.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/store/store.h"
#include "core/f2/manifest/ffi.h"
#include "core/shm/ffi.h"
#define ST_C(T, x) ((const T *) (x))
#define ST_M(T, x) ((T *) (x))
#define PIN_CX_MAX_BLOCK (16 * 1024)
extern bool sift_vm_rmgr_active(void);
extern uint64 sift_r3_pin_cache_oldest(void *ctx);
extern bool sift_r3_pin_cache_evict_one(void *ctx);
extern void sift_r3_pin_cache_evict_all(void *ctx);
extern void sift_r3_pin_cache_invalidate(uint32 hashvalue);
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
typedef struct SiftF2StorReq {
	uint64		u64s[6];
	int64		i64s[2];
	double		f64s[2];
	void	   *p[8];
	uint32		u32s[8];
	int32		i32s[8];
} SiftF2StorReq;
#define ST_OP_WRAP(fn, call) \
SiftStatus fn(SiftF2StorReq *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/wait_event.h"
#include "access/xlogutils.h"
#include "catalog/pg_am_d.h"
#include "commands/tablespace.h"
#include "tcop/tcopprot.h"
#include "utils/pg_lsn.h"
#include "utils/relfilenumbermap.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/ffi.h"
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
#include "core/shm/budget.h"
#include "core/host.h"
#include "access/transam.h"
#include "storage/ipc.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "col/f2/compact/compact.h"
#include "col/f2/l0/href_fetch.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/sched.h"
#include "core/f2/fsm/fsm.h"
#include "core/page.h"
#define TABLE_NAME		"sift_l0_gc"
#define TRANCHE_NAME	"sift_l0_claim"
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0Table
{
	SiftL0GroupCommit gc;
	SiftL0HotTable hot;
} SiftL0Table;
#include "col/f2/l0/ffi.h"
#include "col/f2/scope/ffi.h"
#define BL_C(T, x) ((const T *) (x))
#define BL_M(T, x) ((T *) (x))
#define BL_DSA_TR "sift_f2_build_dsa"
#define BL_CMT_TR "sift_f2_build_commit"
#define BL_VQ_BYTES (16 * 1024)
#define BL_RMGR_ID 142
#define BL_XLOG_L0_APPEND 0x50
typedef struct SiftF2BlReq {
	uint64		u64s[6];
	int64		i64s[2];
	double		f64s[2];
	void	   *p[10];
	uint32		u32s[8];
	int32		i32s[8];
} SiftF2BlReq;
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
extern void sift_rs_f2_build_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_f2_validate_worker(dsm_segment *seg, shm_toc *toc);
extern SiftStatus sift_r3_build_cb(void *arg, ItemPointer tid, Datum *values, bool *isnull, bool tupleIsAlive, SiftErrBuf *err);
extern SiftStatus sift_r3_build_sample_row(void *sample, ItemPointer tid, Datum *values, bool *isnull, int range, SiftErrBuf *err);
extern void sift_r3_l0_hot_release_held_on_exit(void);
extern SiftStatus sift_r3_stage_xact_cb(int kind, SiftErrBuf *err);
extern SiftStatus sift_r3_stage_subxact_cb(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid, SiftErrBuf *err);
extern void sift_r3_sf_layout_on_xact_end(void);
extern void sift_r3_sf_layout_on_subxact(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid);
extern void sift_rs_l0_apply_page(char *page, const void *rec, const char *batch);
extern void sift_f2_scope_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out, int nranges, bool concurrent);
extern void sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa);
extern void sift_f2_scope_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa);
extern void sift_pg_f2_bl_fast1(SiftF2BlReq *r);
extern void sift_pg_f2_bl_fast2(SiftF2BlReq *r);
extern SiftStatus sift_pg_f2_bl_op1(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op2(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op3(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op4(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op5(SiftF2BlReq *r, SiftErrBuf *err);
#define BL_OP_WRAP(fn, call) \
SiftStatus fn(SiftF2BlReq *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
#endif
