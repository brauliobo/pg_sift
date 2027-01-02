#ifndef SIFT_HOST_PG_F2_ROOT_PG_H
#define SIFT_HOST_PG_F2_ROOT_PG_H
#include "postgres/callbacks/vtbl.h"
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
#define sift_r3_pin_cache_invalidate ((void (*)(uint32 hashvalue)) sift_vtbl_f2_storage_host_pg[213])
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
#define sift_f2_scope_fuse_par_leader ((void (*)(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out, int nranges, bool concurrent)) sift_vtbl_f2_scope_host_pg[23])
#define sift_f2_scope_fuse_par_cleanup ((void (*)(void *fuse_shm, dsa_area *dsa)) sift_vtbl_f2_scope_host_pg[22])
extern SiftStatus sift_hot_chain_ends_try(Page page, OffsetNumber root, HeapTupleHeader *first, HeapTupleHeader *last, SiftErrBuf *err);


#endif /* SIFT_HOST_PG_F2_ROOT_PG_H */
