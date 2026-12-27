#ifndef SIFT_F2_BUILD_L0_PG_INTERNAL_H
#define SIFT_F2_BUILD_L0_PG_INTERNAL_H

/*
 * host_pg/f2_build_l0_pg.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API leaf
 * primitives and PGDLLEXPORT worker wrappers for Format 2 build, validate,
 * parallel build, L0 slab/href/hot/shard_dir, and txn staging.
 *
 * Replaces all 8 src/host_pg/f2_{build,l0}_pg*.c files.
 */
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "access/heapam.h"
#include "access/xlogutils.h"
#include "catalog/pg_am_d.h"
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "pgstat.h"
#include "tcop/tcopprot.h"
#include "utils/pg_lsn.h"
#include "utils/relfilenumbermap.h"
#include "col/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/build/int.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/ffi.h"
#include "col/f2/l0/hot/int.h"
#include "col/f2/l0/ffi.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/tier/ffi.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "core/quarantine/ffi.h"
#include "core/shm/ffi.h"
#include "host_pg/ffi_pg.h"
#include "table/utility/ffi.h"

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
