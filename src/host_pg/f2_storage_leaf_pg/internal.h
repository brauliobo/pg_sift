#ifndef SIFT_F2_STORAGE_LEAF_PG_INTERNAL_H
#define SIFT_F2_STORAGE_LEAF_PG_INTERNAL_H

/*
 * host_pg/f2_storage_leaf_pg.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API
 * leaf primitives for Format 2 storage, gbuf, GPU, KLL, part I/O, projections,
 * pruning/tiering, and xform/L0 group-commit.
 *
 * Replaces all 11 src/host_pg/f2_storage_pg_*.c files.
 */
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "postgres.h"
#include "core/pg/memory.h"
#include "utils/typcache.h"
#include "core/spool.h"
#include "core/steps.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/table.h"
#include "common/pg_lzcompress.h"
#include "executor/spi.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/proj/ffi.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/pred/ffi.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/ffi.h"
#include "col/granule/cfilt/ffi.h"
#include "col/granule/part/int.h"
#include "col/shred/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/manifest/ffi.h"
#include "core/quarantine/ffi.h"
#include "core/shm/ffi.h"
#include "host_pg/ffi_pg.h"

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

#endif
