/*
 * host_pg/core_entry_pg.c - Thin PostgreSQL entrypoint, module magic, GUCs/globals,
 * PG_FUNCTION_INFO_V1 declarations, and SIFT_HOST_TRY-guarded C-API leaf dispatcher
 * for core handler, restrict, flip7, visibility, quarantine/qset, and DSM registry.
 */
#include "postgres.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#ifdef __GLIBC__
#include <malloc.h>
#endif
#include "access/amapi.h"
#include "access/heapam.h"
#include "access/reloptions.h"
#include "access/xact.h"
#include "catalog/heap.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_database.h"
#include "catalog/pg_proc.h"
#include "commands/defrem.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "funcapi.h"
#include "optimizer/plancat.h"
#include "storage/dsm_registry.h"
#include "storage/proc.h"
#include "storage/read_stream.h"
#include "storage/smgr.h"
#include "utils/array.h"
#include "utils/catcache.h"
#include "utils/dsa.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/relfilenumbermap.h"
#include "utils/syscache.h"
#ifdef SIFT_TESTING
#include "common/pg_prng.h"
#endif

#include "bm25/ffi.h"
#include "col/scope/ffi.h"
#include "core/bounds.h"
#include "core/build_id.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/code_id.h"
#include "core/ffi.h"
#include "core/f1/store/store.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/maint/ffi.h"
#include "core/maint/sched.h"
#include "core/quarantine/ffi.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"
#include "table/ffi.h"

PG_MODULE_MAGIC_EXT(.name = "pg_sift", .version = SIFT_BUILD_ID);

PG_FUNCTION_INFO_V1(sift_handler);
PG_FUNCTION_INFO_V1(sift_match);
PG_FUNCTION_INFO_V1(sift_match_idx);
PG_FUNCTION_INFO_V1(sift_match_support);
PG_FUNCTION_INFO_V1(sift_matchsel);
PG_FUNCTION_INFO_V1(sift_score);
PG_FUNCTION_INFO_V1(sift_max_score);
PG_FUNCTION_INFO_V1(sift_highlight);
PG_FUNCTION_INFO_V1(sift_tokenize);
PG_FUNCTION_INFO_V1(sift_parse_query);
PG_FUNCTION_INFO_V1(sift_field_query);
PG_FUNCTION_INFO_V1(sift_promote);
PG_FUNCTION_INFO_V1(sift_merge);
PG_FUNCTION_INFO_V1(sift_segments);
PG_FUNCTION_INFO_V1(sift_segment_postings);
PG_FUNCTION_INFO_V1(sift_verify);
PG_FUNCTION_INFO_V1(sift_facet_counts);
PG_FUNCTION_INFO_V1(sift_version);
PG_FUNCTION_INFO_V1(sift_build_info);
PG_FUNCTION_INFO_V1(sift_json_build_object);
PG_FUNCTION_INFO_V1(sift_index_info);
PG_FUNCTION_INFO_V1(sift_index_format);
PG_FUNCTION_INFO_V1(sift_worker_state);
PG_FUNCTION_INFO_V1(sift_worker_history);
PG_FUNCTION_INFO_V1(sift_col_handler);
PG_FUNCTION_INFO_V1(sift_col_index_info);
PG_FUNCTION_INFO_V1(sift_col_extents);
PG_FUNCTION_INFO_V1(sift_col_space);
PG_FUNCTION_INFO_V1(sift_col_shrink_history);
PG_FUNCTION_INFO_V1(sift_col_segments);
PG_FUNCTION_INFO_V1(sift_col_leaves);
PG_FUNCTION_INFO_V1(sift_col_sections);
PG_FUNCTION_INFO_V1(sift_col_verify);
PG_FUNCTION_INFO_V1(sift_col_repair);
PG_FUNCTION_INFO_V1(sift_col_promote);
PG_FUNCTION_INFO_V1(sift_col_merge);
PG_FUNCTION_INFO_V1(sift_col_maintain);
PG_FUNCTION_INFO_V1(sift_col_maintenance_due);
PG_FUNCTION_INFO_V1(sift_col_maintenance_status);
PG_FUNCTION_INFO_V1(sift_col_suggest_paths);
PG_FUNCTION_INFO_V1(sift_quarantine_rows);
PG_FUNCTION_INFO_V1(sift_meta_quarantined);
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_reloptions);
PG_FUNCTION_INFO_V1(sift_test_quarantine_active);
#endif

int			sift_max_expansions = 512, sift_maintenance_work_mem = -1, sift_derived_refresh_delay = 30000, sift_derived_refresh_threshold = 1000;
int			sift_maintenance_naptime = 2000, sift_maintenance_cost_delay = 0, sift_maintenance_wal_rate = 0, sift_vacuum_rewrite_limit = 0;
int			sift_format_version = 4, sift_format_write_ceiling = 4, sift_format_24_compat = 1, sift_on_corruption = SIFT_ON_CORRUPTION_QUARANTINE;
bool		sift_enable_scan = true, sift_parallel_scan = true, sift_rls_scores = false, sift_prefetch = true, sift_vis_page_cache = true, sift_async_maintenance = true;
double		sift_derived_refresh_scale_factor = 0.01;
uint64		sift_xlog_pages_written;
SiftCatalogState sift_catalog_state;
/* MEM[MEM-CORE-02]: backend BSS local quarantine (COW clean until error) */
QuarEntry	sift_quar_local[QUAR_LOCAL];
#ifdef SIFT_TESTING
int			sift_test_vis_pause = 0, sift_test_vis_jitter_us = 0, sift_test_bulkdelete_gate = 0, sift_test_mutant = 0;
bool		sift_test_count_gate, sift_test_cleanup_gate, sift_test_stay_gate, sift_test_shrink_gate, sift_test_merge_gate, sift_test_worker_gate;
bool		sift_test_release_gate, sift_test_export_gate, sift_test_drop_gate, sift_test_build_gate, sift_test_alter_gate, sift_test_step_gate;
bool		sift_test_repair_gate, sift_test_check_gate, sift_test_par_gate, sift_test_rebuild_gate, sift_test_intern_gate;
char	   *sift_test_dsm_fail = NULL, sift_dsm_test_build[SIFT_DSM_CODE_ID_BYTES];
SiftDsmDeferred sift_dsm_deferred[SIFT_DSM_DEFERRED_MAX];
static int	test_masks = 0;
#endif

typedef struct SiftCorePgReq
{
	void	   *p[8];
	uint64		u64[4];
	int64		i64[4];
	double		f64[2];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftCorePgReq;

StaticAssertDecl(sizeof(QuarEntry) == 264 && offsetof(QuarEntry, reason) == 44 && offsetof(QuarEntry, refused_scans) == 256, "QuarEntry ABI");
StaticAssertDecl(BLCKSZ - MAXALIGN(SizeOfPageHeaderData) == 8168 && SIFT_OFFMASK_WORDS == 8 && offsetof(SiftVis, heap_pages) + sizeof(int64) == sizeof(SiftVis), "SiftVis ABI");

extern SiftStatus sift_register_guc_bool(const char *name, const char *brief, const char *detail, bool *var, bool boot, int ctx, void *check, void *assign, SiftErrBuf *err);
extern SiftStatus sift_register_guc_int(const char *name, const char *brief, const char *detail, int *var, int boot, int min, int max, int ctx, int flags, void *check, void *assign, SiftErrBuf *err);
extern SiftStatus sift_register_guc_enum(const char *name, const char *brief, const char *detail, int *var, int boot, const struct config_enum_entry *opts, int ctx, SiftErrBuf *err);
extern SiftStatus sift_register_refresh_scale(double *var, int ctx, SiftErrBuf *err);
extern SiftStatus sift_register_prefix(const char *prefix, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_bool(uint32 kind, const char *name, const char *description, bool def, int lock, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_int(uint32 kind, const char *name, const char *description, int def, int min, int max, int lock, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_real(uint32 kind, const char *name, const char *description, double def, double min, double max, int lock, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_str(uint32 kind, const char *name, const char *description, void *validator, int lock, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_kind(uint32 *kind, SiftErrBuf *err);
extern SiftStatus sift_register_relopt_enum(uint32 kind, const char *name, const char *description, relopt_enum_elt_def *members, const char *hint, int lock, SiftErrBuf *err);
extern uint32 sift_vis_host_relid(void *heap);
extern SiftStatus sift_vis_host_nblocks(void *heap, uint32 *out, SiftErrBuf *err);
extern SiftStatus sift_vis_host_vm_nblocks(void *heap, uint32 *out, SiftErrBuf *err);
extern SiftStatus sift_vis_host_read_vm_buf(void *heap, uint32 mapblk, int32 *out_buf, const uint8 **out_contents, SiftErrBuf *err);
extern uint32 sift_vis_host_buf_block_num(int32 buf);
extern const uint8 *sift_vis_host_buf_contents(int32 buf);
extern SiftStatus sift_vis_host_begin(void *heap, void *snapshot, bool *out_use_vm, void **out_mcxt, void **out_fetch, uint32 *out_heap_nblocks, uint32 *out_vm_nblocks, SiftErrBuf *err);
extern SiftStatus sift_vis_host_dir_check(void *index, int32 *dirbuf_inout, uint32 dir_version, bool *out_moved, SiftErrBuf *err);
extern SiftStatus sift_vis_host_stream_begin(SiftVis *v, void **out_stream, SiftErrBuf *err);
extern SiftStatus sift_vis_host_stream_next_buf(void *stream, int32 *out_buf, uint64 *out_seq, SiftErrBuf *err);
extern SiftStatus sift_vis_host_table_filter_page(void *fetch, void *snapshot, uint32 blk, uint64 *offmask, int *out_left, SiftErrBuf *err);
extern SiftStatus sift_vis_host_heap_filter_page(SiftVis *v, uint32 blk, int32 buf_in, bool full_scan, uint64 *out_vis_words, uint64 *offmask, int *out_left, SiftErrBuf *err);
extern SiftStatus sift_vis_host_tid_test(uint32 blk, uint16 off, SiftTidTest test, void *arg, bool *out_vis, SiftErrBuf *err);
extern SiftStatus sift_vis_host_fetch_tuple(void *fetch, void *tid, void *snapshot, void *slot, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_vis_host_call_next(SiftVisNext next, void *arg, uint32 *out_blk, SiftErrBuf *err);
extern SiftStatus sift_vis_host_fetch_reset(void *fetch, SiftErrBuf *err);
extern SiftStatus sift_vis_host_fetch_end(void *fetch, SiftErrBuf *err);
extern SiftStatus sift_pg_core_op(uint32 op, SiftCorePgReq *r, SiftErrBuf *err);
extern Datum sift_rs_core_cb(uint32 id, void *a, uint64 b);
extern bytea *sift_rs_amoptions(Datum reloptions, bool validate);
extern SiftStatus sift_rs_vis_stream_next(SiftVis *v, BlockNumber *out_blk, uint64 *out_seq, SiftErrBuf *err);

static const relopt_parse_elt sift_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"k1", RELOPT_TYPE_REAL, offsetof(SiftOptions, k1)}, {"b", RELOPT_TYPE_REAL, offsetof(SiftOptions, b)},
	{"stemmer", RELOPT_TYPE_STRING, offsetof(SiftOptions, stemmer)}, {"case_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, case_folding)},
	{"accent_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, accent_folding)}, {"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, write_buffer_limit)},
	{"mutable_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, mutable_limit)}, {"vacuum_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, vacuum_segments)},
	{"merge_fanin", RELOPT_TYPE_INT, offsetof(SiftOptions, merge_fanin)}, {"build_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, build_segments)},
	{"prefix_index", RELOPT_TYPE_INT, offsetof(SiftOptions, prefix_index)}, {"fields", RELOPT_TYPE_STRING, offsetof(SiftOptions, fields)},
	{"analyzer", RELOPT_TYPE_ENUM, offsetof(SiftOptions, analyzer)}, {"positions", RELOPT_TYPE_BOOL, offsetof(SiftOptions, positions)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftOptions, dead_rewrite_pct)}, {"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftOptions, vacuum_truncate)},
};
static relopt_kind sift_relopt_kind;

static bool sift_amvalidate(Oid o pg_attribute_unused()) { return true; }
#if PG_VERSION_NUM >= 180000
static StrategyNumber sift_amtranslatecmptype(CompareType c, Oid o pg_attribute_unused()) { return c == COMPARE_EQ ? SIFT_STRATEGY_KEY_EQUAL : InvalidStrategy; }
#endif
static void dir_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_core_cb(2, ptr, 0); }
static void qset_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_core_cb(3, ptr, 0); }
static void quar_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_core_cb(4, ptr, 0); }
static void release_users(dsm_segment *s pg_attribute_unused(), Datum u) { pg_atomic_fetch_sub_u32((pg_atomic_uint32 *) DatumGetPointer(u), 1); }
static void flag_forget_cb(void *arg) { sift_rs_core_cb(5, arg, 0); }
static void quarantine_xact_cb(XactEvent ev, void *arg) { sift_rs_core_cb(6, arg, (uint64) ev); }

static void
adjust_indexes(PlannerInfo *root pg_attribute_unused(), Oid relid pg_attribute_unused(), RelOptInfo *rel)
{
	const SiftCatalog *cat = sift_catalog();
	ListCell   *lc;
	foreach(lc, rel->indexlist)
	{
		IndexOptInfo *ii = lfirst_node(IndexOptInfo, lc);
		Relation	idx;
		if (ii->relam != cat->am && ii->relam != cat->col_am && ii->relam != cat->preagg_am && ii->relam != cat->proj_am && ii->relam != cat->scope_am)
			continue;
		if (ii->relam == cat->am)
			ii->amhasgettuple = false;
		idx = index_open(ii->indexoid, NoLock);
		if (sift_index_quarantined(idx))
		{
			rel->indexlist = foreach_delete_current(rel->indexlist, lc);
			sift_quarantine_planned(idx);
		}
		index_close(idx, NoLock);
	}
}
SIFT_REL_INFO_HOOK(quarantine, adjust_indexes)

static BlockNumber
stream_next_cb(ReadStream *st pg_attribute_unused(), void *arg, void *pb)
{
	BlockNumber blk = InvalidBlockNumber;
	uint64		seq = 0;
	SIFT_RS_CALL(NULL, sift_rs_vis_stream_next((SiftVis *) arg, &blk, &seq, &_sift_eb));
	if (blk != InvalidBlockNumber)
		*(uint64 *) pb = seq;
	return blk;
}

static Datum
nan_call2(PGFunction fn, Datum a, Datum b)
{
	LOCAL_FCINFO(fc, 2);
	InitFunctionCallInfoData(*fc, NULL, 2, InvalidOid, NULL, NULL);
	fc->args[0] = (NullableDatum) {.value = a};
	fc->args[1] = (NullableDatum) {.value = b};
	return fn(fc);
}

static pg_attribute_always_inline bool
vis_row_ok(SiftVis *v, Buffer buf, Page page, OffsetNumber maxoff, bool quick, BlockNumber blk, OffsetNumber off)
{
	ItemPointerData tid;
	HeapTupleData tup;
	bool		all_dead;
	ItemId		lp = quick && off >= FirstOffsetNumber && off <= maxoff ? PageGetItemId(page, off) : NULL;
	HeapTupleHeader th = lp != NULL && ItemIdIsNormal(lp) ? (HeapTupleHeader) PageGetItem(page, lp) : NULL;
	if (th != NULL && (th->t_infomask & HEAP_XMAX_INVALID) && (th->t_infomask & HEAP_XMIN_COMMITTED) != 0 && (HeapTupleHeaderXminFrozen(th) || (int32) (HeapTupleHeaderGetRawXmin(th) - v->snapshot->xmin) < 0))
		return true;
	ItemPointerSet(&tid, blk, off);
	return heap_hot_search_buffer(&tid, v->heap, buf, v->snapshot, &tup, &all_dead, true);
}

#define CORE_TRY(err, ...) \
	do { \
		SiftStatus status; \
		SIFT_HOST_TRY((err), status) { __VA_ARGS__; } \
		SIFT_HOST_CATCH(); \
		return status; \
	} while (0)

SiftStatus
sift_register_guc_bool(const char *name, const char *brief, const char *detail, bool *var, bool boot, int ctx, void *check, void *assign, SiftErrBuf *err)
{
	CORE_TRY(err, DefineCustomBoolVariable(name, brief, detail, var, boot, ctx, 0, check, assign, NULL));
}

SiftStatus
sift_register_guc_int(const char *name, const char *brief, const char *detail, int *var, int boot, int min, int max, int ctx, int flags, void *check, void *assign, SiftErrBuf *err)
{
	CORE_TRY(err, DefineCustomIntVariable(name, brief, detail, var, boot, min, max, ctx, flags, check, assign, NULL));
}

SiftStatus
sift_register_guc_enum(const char *name, const char *brief, const char *detail, int *var, int boot, const struct config_enum_entry *opts, int ctx, SiftErrBuf *err)
{
	CORE_TRY(err, DefineCustomEnumVariable(name, brief, detail, var, boot, opts, ctx, 0, NULL, NULL, NULL));
}

SiftStatus
sift_register_refresh_scale(double *var, int ctx, SiftErrBuf *err)
{
	CORE_TRY(err, DefineCustomRealVariable("sift.derived_refresh_scale_factor", "Live row fraction added to the refresh threshold.", NULL, var, 0.01, 0.0, 1.0, ctx, 0, NULL, NULL, NULL));
}

SiftStatus
sift_register_prefix(const char *prefix, SiftErrBuf *err)
{
	CORE_TRY(err, MarkGUCPrefixReserved(prefix));
}

SiftStatus
sift_register_relopt_bool(uint32 kind, const char *name, const char *description, bool def, int lock, SiftErrBuf *err)
{
	CORE_TRY(err, add_bool_reloption((relopt_kind) kind, name, description, def, lock));
}

SiftStatus
sift_register_relopt_int(uint32 kind, const char *name, const char *description, int def, int min, int max, int lock, SiftErrBuf *err)
{
	CORE_TRY(err, add_int_reloption((relopt_kind) kind, name, description, def, min, max, lock));
}

SiftStatus
sift_register_relopt_real(uint32 kind, const char *name, const char *description, double def, double min, double max, int lock, SiftErrBuf *err)
{
	CORE_TRY(err, add_real_reloption((relopt_kind) kind, name, description, def, min, max, lock));
}

SiftStatus
sift_register_relopt_str(uint32 kind, const char *name, const char *description, void *validator, int lock, SiftErrBuf *err)
{
	CORE_TRY(err, add_string_reloption((relopt_kind) kind, name, description, "", validator, lock));
}

SiftStatus
sift_register_relopt_kind(uint32 *kind, SiftErrBuf *err)
{
	CORE_TRY(err, *kind = (uint32) (sift_relopt_kind = add_reloption_kind()));
}

SiftStatus
sift_register_relopt_enum(uint32 kind, const char *name, const char *description, relopt_enum_elt_def *members, const char *hint, int lock, SiftErrBuf *err)
{
	CORE_TRY(err, add_enum_reloption((relopt_kind) kind, name, description, members, 0, hint, lock));
}

static uint32
vis_vm_blocks(Relation heap)
{
	return smgrexists(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) ? smgrnblocks(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) : 0;
}

uint32
sift_vis_host_relid(void *heap)
{
	return RelationGetRelid((Relation) heap);
}

SiftStatus
sift_vis_host_nblocks(void *heap, uint32 *out, SiftErrBuf *err)
{
	CORE_TRY(err, *out = sift_vis_nblocks(heap));
}

SiftStatus
sift_vis_host_vm_nblocks(void *heap, uint32 *out, SiftErrBuf *err)
{
	CORE_TRY(err, *out = vis_vm_blocks(heap));
}

SiftStatus
sift_vis_host_read_vm_buf(void *heap, uint32 mapblk, int32 *out_buf, const uint8 **out_contents, SiftErrBuf *err)
{
	*out_buf = 0;
	*out_contents = NULL;
	CORE_TRY(err, {
		Buffer buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, mapblk, RBM_ZERO_ON_ERROR, NULL);
		*out_contents = (const uint8 *) PageGetContents(BufferGetPage(buf));
		*out_buf = buf;
	});
}

uint32
sift_vis_host_buf_block_num(int32 buf)
{
	return BufferGetBlockNumber(buf);
}

const uint8 *
sift_vis_host_buf_contents(int32 buf)
{
	return (const uint8 *) PageGetContents(BufferGetPage(buf));
}

SiftStatus
sift_vis_host_begin(void *heap, void *snapshot, bool *out_use_vm, void **out_mcxt, void **out_fetch, uint32 *out_heap_nblocks, uint32 *out_vm_nblocks, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		#ifdef SIFT_TESTING
		test_masks = 0;
		#endif
		*out_use_vm = IsMVCCSnapshot((Snapshot) snapshot);
		*out_mcxt = CurrentMemoryContext;
		*out_fetch = sift_table_index_fetch_begin(heap);
		*out_heap_nblocks = sift_vis_nblocks(heap);
		*out_vm_nblocks = vis_vm_blocks(heap);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_vis_host_dir_check(void *index, int32 *dirbuf_inout, uint32 dir_version, bool *out_moved, SiftErrBuf *err)
{
	CORE_TRY(err, {
		Buffer buf = BufferIsValid(*dirbuf_inout) ? *dirbuf_inout : sift_dir_pin(index);
		*out_moved = sift_dir_version_peek(buf) != dir_version;
		*dirbuf_inout = buf;
	});
}

SiftStatus
sift_vis_host_stream_begin(SiftVis *v, void **out_stream, SiftErrBuf *err)
{
	CORE_TRY(err, *out_stream = read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, v->heap, MAIN_FORKNUM, stream_next_cb, v, sizeof(uint64)));
}

SiftStatus
sift_vis_host_stream_next_buf(void *stream, int32 *out_buf, uint64 *out_seq, SiftErrBuf *err)
{
	*out_buf = 0;
	*out_seq = 0;
	CORE_TRY(err, {
		void *seqp = NULL;
		Buffer buf = read_stream_next_buffer(stream, &seqp);
		*out_buf = buf;
		*out_seq = BufferIsValid(buf) && seqp != NULL ? *(uint64 *) seqp : 0;
	});
}

SiftStatus
sift_vis_host_table_filter_page(void *fetch, void *snapshot, uint32 blk, uint64 *offmask, int *out_left, SiftErrBuf *err)
{
	CORE_TRY(err, *out_left = ((SiftTblFetchHeader *) fetch)->ops->filter_page(fetch, snapshot, blk, offmask));
}

SiftStatus
sift_vis_host_heap_filter_page(SiftVis *v, uint32 blk, int32 buf_in, bool full_scan, uint64 *out_vis_words, uint64 *offmask, int *out_left, SiftErrBuf *err)
{
	SiftStatus st;
	*out_left = 0;

	SIFT_HOST_TRY(err, st)
	{
		Buffer		buf = BufferIsValid(buf_in) ? buf_in : ReadBuffer(v->heap, blk);
		Page		page;
		OffsetNumber maxoff;
		bool		quick = IsMVCCSnapshot(v->snapshot) && !IsolationIsSerializable();
		int			left = 0;
		SIFT_INVARIANT(BufferGetBlockNumber(buf) == blk, "sift: the heap page stream is out of step (block %u, expected %u)", BufferGetBlockNumber(buf), blk);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		maxoff = PageGetMaxOffsetNumber(page);
		v->heap_pages++;
		if (full_scan)
		{
			memset(out_vis_words, 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
			for (OffsetNumber off = FirstOffsetNumber; off <= maxoff && off <= SIFT_OFFMASK_WORDS * 64; off++)
				if (vis_row_ok(v, buf, page, maxoff, quick, blk, off))
					out_vis_words[(off - 1) / 64] |= UINT64CONST(1) << ((off - 1) % 64);
		}
		else
			for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
				for (uint64 m = offmask[wd]; m; m &= m - 1)
					if (vis_row_ok(v, buf, page, maxoff, quick, blk, wd * 64 + __builtin_ctzll(m) + 1))
						left++;
					else
						offmask[wd] &= ~(m & -m);
		UnlockReleaseBuffer(buf);
		*out_left = left;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_vis_host_tid_test(uint32 blk, uint16 off, SiftTidTest test, void *arg, bool *out_vis, SiftErrBuf *err)
{
	CORE_TRY(err, {
		ItemPointerData tid;
		ItemPointerSet(&tid, blk, off);
		*out_vis = test(arg, &tid);
	});
}

SiftStatus
sift_vis_host_fetch_tuple(void *fetch, void *tid, void *snapshot, void *slot, bool *out_ok, SiftErrBuf *err)
{
	CORE_TRY(err, {
		bool again = false, dead;
		*out_ok = table_index_fetch_tuple(fetch, tid, snapshot, slot, &again, &dead);
	});
}

SiftStatus
sift_vis_host_call_next(SiftVisNext next, void *arg, uint32 *out_blk, SiftErrBuf *err)
{
	CORE_TRY(err, *out_blk = next(arg));
}

SiftStatus
sift_vis_host_fetch_reset(void *fetch, SiftErrBuf *err)
{
	CORE_TRY(err, table_index_fetch_reset(fetch));
}

SiftStatus
sift_vis_host_fetch_end(void *fetch, SiftErrBuf *err)
{
	CORE_TRY(err, table_index_fetch_end(fetch));
}

SiftStatus
sift_pg_core_op(uint32 op, SiftCorePgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 11)
		{
			r->p[0] = build_reloptions((Datum) r->u64[0], r->b[0], sift_relopt_kind, sizeof(SiftOptions), sift_relopt_tab, lengthof(sift_relopt_tab));
			r->p[1] = r->p[0] ? untransformRelOptions((Datum) r->u64[0]) : NIL;
			r->i32[0] = list_length((List *) r->p[1]);
		}
		else if (op == 12)
			r->p[1] = ((DefElem *) list_nth((List *) r->p[0], r->i32[0]))->defname;
		else if (op == 13)
		{
			r->p[0] = find_rendezvous_variable("pg_sift_build_id");
			r->p[1] = (void *) SIFT_BUILD_ID;
			r->b[0] = process_shared_preload_libraries_in_progress;
		}
		else if (op == 14)
			r->p[0] = r->b[0] ? psprintf("\"%s\"", (const char *) r->p[0]) : psprintf("OID %u", r->u32[0]);
		else if (op == 15)
			ereport(r->i32[0], (r->i32[1] ? errcode(r->i32[1]) : 0, errmsg("%s", (const char *) r->p[0]), r->p[1] ? errhint("%s", (const char *) r->p[1]) : 0, r->p[2] ? errdetail("%s", (const char *) r->p[2]) : 0));
		else if (op == 16)
		{
			if (r->i32[0] <= 3)
				r->u32[0] = r->i32[0] == 0 ? get_index_am_oid(r->p[0], true) : r->i32[0] == 1 ? get_table_am_oid(r->p[0], true) : r->i32[0] == 2 ? get_namespace_oid(r->p[0], true) : OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("@@>")), TEXTOID, TEXTOID);
			else
			{
				CatCList   *cl = SearchSysCacheList1(PROCNAMEARGSNSP, CStringGetDatum(r->p[0]));
				for (int i = 0; i < cl->n_members && !OidIsValid(r->u32[1]); i++)
				{
					Form_pg_proc p = (Form_pg_proc) GETSTRUCT(&cl->members[i]->tuple);
					if (p->pronamespace == r->u32[0] && p->pronargs == r->i32[1] && memcmp(p->proargtypes.values, r->p[1], r->i32[1] * sizeof(Oid)) == 0)
						r->u32[1] = p->oid;
				}
				ReleaseSysCacheList(cl);
			}
		}
		else if (op == 17)
		{
			if (r->i32[0] == 0)
				InitMaterializedSRF(r->p[0], 0);
			else if (r->i32[0] == 1)
				tuplestore_putvalues(((ReturnSetInfo *) ((FunctionCallInfo) r->p[0])->resultinfo)->setResult, ((ReturnSetInfo *) ((FunctionCallInfo) r->p[0])->resultinfo)->setDesc, r->p[1], r->p[2]);
			else if (r->i32[0] == 2)
				r->u64[0] = (uint64) CStringGetTextDatum(r->p[0]);
			else
			{
				r->p[1] = (void *) sift_relopt_tab;
				r->i32[2] = lengthof(sift_relopt_tab);
			}
		}
		else if (op == 18)
		{
			Datum		st3[3] = {Float8GetDatum(1.0), (Datum) r->u64[0], Float8GetDatum(0.0)};
			double		sum = r->i32[0] == SIFT_NAN_PL8 ? DatumGetFloat8(nan_call2(float8pl, (Datum) r->u64[0], (Datum) r->u64[1])) : r->i32[0] == SIFT_NAN_PL4 ? (double) DatumGetFloat4(nan_call2(float4pl, (Datum) r->u32[0], (Datum) r->u32[1])) : ((const float8 *) ARR_DATA_PTR(DatumGetArrayTypeP(nan_call2(r->i32[0] == SIFT_NAN_ACC8 ? float8_accum : float4_accum, PointerGetDatum(construct_array(st3, 3, FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)), r->i32[0] == SIFT_NAN_ACC8 ? (Datum) r->u64[1] : (Datum) r->u32[1]))))[1];
			memcpy(&r->u64[2], &sum, 8);
		}
		else if (op == 19)
		{
			Snapshot	sn = r->p[0];
			bool		mv = sn->snapshot_type == SNAPSHOT_MVCC;
			r->b[0] = mv;
			r->b[1] = mv && sn->suboverflowed;
			r->b[2] = mv && sn->takenDuringRecovery;
			r->u32[0] = mv ? sn->xmin : InvalidTransactionId;
			r->u32[1] = mv ? sn->xmax : InvalidTransactionId;
			r->u32[2] = mv ? sn->xcnt : 0;
			r->i32[0] = mv ? sn->subxcnt : 0;
			r->p[1] = mv ? sn->xip : NULL;
			r->p[2] = mv ? sn->subxip : NULL;
		}
		else if (op == 20)
		{
			if (r->i32[0] == 0)
				r->p[2] = hash_create(r->p[0], (long) r->u64[0], &(HASHCTL) {.keysize = (Size) r->u64[1], .entrysize = (Size) r->u64[2], .hcxt = r->p[1]}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			else if (r->i32[0] == 1)
				r->p[2] = hash_search(r->p[0], r->p[1], (HASHACTION) r->i32[1], r->p[3]);
			else if (r->i32[0] == 2)
				MemoryContextRegisterResetCallback(r->p[0], r->p[1]);
			else if (r->i32[0] == 3)
				sift_phase_visit(sift_resource_id(core_cache_eviction, registry_add_visits, count));
			else if (r->i32[0] == 4)
				r->p[1] = ((Relation) r->p[0])->rd_options;
			else if (r->i32[0] == 5 && sift_ffi_top != NULL && sift_ffi_top->saved_err != NULL)
			{
				r->i32[1] = sift_ffi_top->saved_err->sqlerrcode;
				r->p[1] = sift_ffi_top->saved_err;
				if (r->b[0])
				{
					FreeErrorData(sift_ffi_top->saved_err);
					sift_ffi_top->saved_err = NULL;
				}
			}
			else if (r->i32[0] == 6)
			{
				r->i64[0] = sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
				r->i64[1] = sift_limit(prefix_index, SIFT_MAX_PREFIX_INDEX);
				r->i64[2] = sift_limit(quarantine_entries, QUAR_ENTRIES);
				r->i64[3] = sift_limit_or(shared_tables, 1024);
			}
		}
		else if (op == 30)
			CatalogTupleUpdate(r->p[0], &((HeapTuple) r->p[1])->t_self, r->p[1]);
		else if (op == 31)
			CatalogTupleInsert(r->p[0], r->p[1]);
		else if (op == 32)
			CatalogTupleDelete(r->p[0], r->p[1]);
		else if (op == 33)
			recordDependencyOn(r->p[0], r->p[1], (DependencyType) r->i32[0]);
		else if (op == 34)
			recordDependencyOnExpr(r->p[0], r->p[1], r->p[2], (DependencyType) r->i32[0]);
		else if (op == 35)
			deleteDependencyRecordsForSpecific(r->u32[0], r->u32[1], (DependencyType) r->i32[0], r->u32[2], r->u32[3]);
		else if (op == 36)
			*(ObjectAddress *) r->p[1] = CreateTriggerFiringOn(r->p[0], "", r->u32[0], InvalidOid, InvalidOid, InvalidOid, r->u32[1], InvalidOid, NULL, true, false, TRIGGER_FIRES_ALWAYS);
		else if (op == 37)
		{
			performDeletion(r->p[0], DROP_RESTRICT, PERFORM_DELETION_INTERNAL);
			if (r->b[0])
			{
				CommandCounterIncrement();
				sift_scope_journal_drop_unused();
			}
		}
		else if (op == 38)
			*(ObjectAddress *) r->p[1] = sift_define_index(r->u32[0], r->p[0]);
		else if (op == 39)
			index_set_state_flags(r->u32[0], (IndexStateFlagsAction) r->i32[0]);
		else if (op == 40)
			r->u32[0] = heap_create_with_catalog(r->p[0], r->u32[0], InvalidOid, InvalidOid, InvalidOid, InvalidOid, r->u32[1], r->u32[2], r->p[1], NIL, RELKIND_MATVIEW, (char) r->i32[0], false, false, ONCOMMIT_NOOP, (Datum) 0, false, false, true, InvalidOid, NULL);
		else if (op == 41)
			ATExecChangeOwner(r->u32[0], r->u32[1], false, AccessExclusiveLock);
		else if (op == 42)
			SIFT_INVARIANT(false, "%s writes a catalog row in a VACUUM or a parallel operation", (const char *) r->p[0]);
		else if (op == 55)
		{
#ifdef SIFT_TESTING
			if (sift_test_vis_pause > 0 && ++test_masks == sift_test_vis_pause)
				sift_test_wait(1);
			if (sift_test_vis_jitter_us > 0)
				pg_usleep(pg_prng_uint64_range(&pg_global_prng_state, 0, sift_test_vis_jitter_us));
#endif
		}
		else if (op == 70)
			r->p[0] = r->b[0] ? sift_dsm_join("sift_quarantine_set_2", (Size) r->u64[0], qset_init_cb) : sift_dsm_try("sift_quarantine_2", sizeof(QuarShm), quar_init_cb);
		else if (op == 71)
		{
			MemoryContext old = MemoryContextSwitchTo(r->p[0]);
			dsa_area   *a = r->p[1] ? r->p[1] : r->b[0] ? dsa_create(r->i32[0]) : dsa_attach((dsa_handle) r->u32[0]);
			if (r->b[1])
				dsa_pin(a);
			if (r->b[2])
				dsa_pin_mapping(a);
			r->p[1] = a;
			r->u32[1] = (uint32) dsa_get_handle(a);
			MemoryContextSwitchTo(old);
		}
		else if (op == 72)
		{
			Relation	idx = r->p[0];
			r->u32[0] = idx->rd_locator.dbOid;
			r->u32[1] = idx->rd_locator.spcOid;
			r->u32[2] = idx->rd_locator.relNumber;
			r->u32[3] = RelationGetRelid(idx);
			r->u32[4] = idx->rd_rel->relam;
			r->u32[5] = idx->rd_index ? idx->rd_index->indrelid : InvalidOid;
			r->i32[0] = (int32) idx->rd_rel->relkind;
			r->b[0] = idx->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
			r->b[1] = idx->rd_index != NULL && idx->rd_index->indisready;
			r->b[2] = idx->rd_index != NULL && idx->rd_index->indisunique;
			r->p[1] = (void *) RelationGetRelationName(idx);
			r->p[2] = idx->rd_indexcxt;
		}
		else if (op == 73)
		{
			HeapTuple	t = SearchSysCache1(RELOID, ObjectIdGetDatum(r->u32[0]));
			if ((r->b[0] = HeapTupleIsValid(t)))
			{
				r->u32[1] = ((Form_pg_class) GETSTRUCT(t))->relfilenode;
				r->u32[2] = ((Form_pg_class) GETSTRUCT(t))->reltablespace;
				ReleaseSysCache(t);
			}
		}
		else if (op == 74)
			r->b[0] = SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum(r->u32[0]));
		else if (op == 75)
		{
			Oid			spc = r->u32[1] == MyDatabaseTableSpace ? InvalidOid : r->u32[1];
			r->b[0] = OidIsValid(RelidByRelfilenumber(spc, r->u32[2]));
			if (!r->b[0])
			{
				Relation	pc = table_open(RelationRelationId, AccessShareLock);
				ScanKeyData sk[2];
				SysScanDesc sc;
				ScanKeyInit(&sk[0], Anum_pg_class_reltablespace, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(spc));
				ScanKeyInit(&sk[1], Anum_pg_class_relfilenode, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(r->u32[2]));
				sc = systable_beginscan(pc, ClassTblspcRelfilenodeIndexId, true, NULL, 2, sk);
				r->b[0] = HeapTupleIsValid(systable_getnext(sc));
				systable_endscan(sc);
				table_close(pc, AccessShareLock);
			}
		}
		else if (op == 76)
		{
			SiftMetaPeek pk = sift_meta_peek_format(r->p[0]);
			const SiftInspectOps *ops = pk.status == SIFT_FMT_KNOWN ? sift_meta_quarantine_ops(pk) : NULL;
			r->u32[0] = (uint32) pk.status;
			r->u32[1] = pk.flags;
			r->b[0] = ops != NULL && ops->quarantine_on_write;
			if (r->b[1])
			{
				if (pk.status == SIFT_FMT_BAD)
					SIFT_CORRUPT((Relation) r->p[0], "Block 0 is not a metapage.");
				r->u32[2] = ops && ops->quarantine_flags ? ops->quarantine_flags(r->p[0]) : pk.flags;
			}
		}
		else if (op == 77)
			r->b[0] = sift_quar_meta_info(r->p[0], &r->i32[0], r->p[1], (size_t) r->u64[0]);
		else if (op == 78)
		{
			Relation	idx = r->p[0];
			SiftMetaPeek pk = sift_meta_peek_format(idx);
			if (pk.status == SIFT_FMT_BAD)
				SIFT_CORRUPT(idx, "Block 0 is not a metapage.");
			if (pk.status != SIFT_FMT_KNOWN)
				ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the metapage of sift index \"%s\" cannot hold the quarantine flag", RelationGetRelationName(idx)), errhint("REINDEX INDEX %s rebuilds it in a format this release reads.", sift_index_ident(idx))));
			sift_meta_quarantine_ops(pk)->quarantine_mark(idx, (pk.flags & SIFT_META_QUARANTINED) != 0, r->i32[1], r->p[2]);
			(void) GetCurrentTransactionId();
			CacheInvalidateRelcacheByRelid(RelationGetRelid(idx));
		}
		else if (op == 79)
		{
			if (r->i32[0] == 0)
				sift_xact_callback(quarantine_xact_cb, NULL);
			else if (r->i32[0] == 1 && !sift_maint_register_worker_oid(r->u32[0], SIFT_WK_QUARANTINE, r->p[0]))
				(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId, .rel = r->u32[0], .kind = SIFT_MK_QUARANTINE_MARK, .tier = SIFT_MAINT_TIER_DEFAULT});
			else if (r->i32[0] == 2)
				r->p[1] = (void *) sift_index_ident(r->p[0]);
			else if (r->i32[0] == 3)
			{
				for (MemoryContextCallback *cb = ((MemoryContext) r->p[0])->reset_cbs; cb != NULL; cb = cb->next)
					r->b[0] |= cb->func == flag_forget_cb;
				if (!r->b[0])
					MemoryContextRegisterResetCallback(r->p[0], (((MemoryContextCallback *) r->p[1])->func = flag_forget_cb, r->p[1]));
			}
			else if (r->i32[0] == 4)
			{
				ErrorData  *ed = CopyErrorData();
				const char *tx = ed->detail ? ed->detail : ed->message;
				r->i32[1] = ed->sqlerrcode;
				memcpy(r->p[0], tx, pg_mbcliplen(tx, strlen(tx), (int) r->u64[0] - 1));
				FreeErrorData(ed);
			}
			else if (r->i32[0] == 5)
				r->p[1] = sift_may_inspect_rel(r->u32[0]) ? sift_try_open_listed(r->u32[0], AccessShareLock, &r->b[0]) : NULL;
			else if (r->i32[0] == 6)
				relation_close(r->p[0], AccessShareLock);
			else if (r->i32[0] == 7)
				r->u32[0] = sift_maint_worker_connect((Datum) r->u64[0], r->p[0]);
			else if (r->i32[0] == 8)
				(SetCurrentStatementStartTimestamp(), StartTransactionCommand(), r->p[0] = sift_try_open_index(r->u32[0], RowExclusiveLock));
			else if (r->i32[0] == 9)
				(r->p[0] ? index_close(r->p[0], RowExclusiveLock) : (void) 0, CommitTransactionCommand());
			else if (r->i32[0] == 10)
				AbortCurrentTransaction();
		}
		else if (op == 90)
			r->p[2] = ShmemInitStruct(r->p[0], (Size) r->u64[0], &r->b[2]);
		else if (op == 91)
			r->p[2] = sift_get_named_dsm_segment(r->p[0], (Size) r->u64[0], r->p[1] ? (SiftDsmInit) r->p[1] : dir_init_cb, &r->b[0]);
		else if (op == 92)
		{
			if (r->i32[0] == 0)
			{
				r->p[2] = CurrentResourceOwner;
				r->p[3] = CurrentResourceOwner = ResourceOwnerCreate(CurrentResourceOwner, "sift shared table");
			}
			else if (r->i32[0] == 1)
			{
				if (r->b[0])
					ResourceOwnerRelease(r->p[3], RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
				CurrentResourceOwner = r->p[2];
				ResourceOwnerDelete(r->p[3]);
			}
			else
				CurrentResourceOwner = r->p[2];
		}
		else if (op == 94 || op == 95)
		{
			MemoryContext old = r->b[0] ? MemoryContextSwitchTo(TopMemoryContext) : CurrentMemoryContext;
			ResourceOwner saved = CurrentResourceOwner;
			dsm_segment *seg = r->p[4];
			if (op == 94 && r->i32[0] == 0)
			{
				CurrentResourceOwner = NULL;
				seg = dsm_attach(r->u32[0]);
				CurrentResourceOwner = saved;
				SIFT_INVARIANT(seg != NULL, "sift: the pinned shared table %s is gone", (const char *) r->p[0]);
			}
			else if (op == 94)
			{
				seg = dsm_create((Size) r->u64[0], 0);
				dsm_pin_mapping(seg);
			}
			else
			{
				if (r->p[1] != NULL)
					SIFT_DSM_INIT_CALL((SiftDsmInit) r->p[1], dsm_segment_address(seg));
				on_dsm_detach(seg, release_users, PointerGetDatum(r->p[2]));
				dsm_pin_mapping(seg);
				pg_atomic_fetch_add_u32((pg_atomic_uint32 *) r->p[2], 1);
				if (r->b[1])
					dsm_pin_segment(seg);
			}
			r->p[4] = seg;
			if (r->b[0])
				MemoryContextSwitchTo(old);
		}
		else if (op == 96)
		{
			dsm_segment *seg = dsm_attach(r->u32[0]);
			dsa_handle	ah = *(dsa_handle *) TYPEALIGN(PG_CACHE_LINE_SIZE, dsm_segment_address(seg));
			dsm_detach(seg);
			r->p[0] = ah == DSA_HANDLE_INVALID ? NULL : dsa_attach(ah);
		}
		else if (op == 97)
			dsa_unpin(r->p[0]);
		else if (op == 98)
		{
			ErrorData  *e = sift_run_in_subxact((void (*) (void *)) r->p[6], r, NULL, NULL, 0);
			if ((r->b[2] = e != NULL))
			{
				strlcpy(r->p[3], e->message ? e->message : "", (size_t) r->u64[1]);
				strlcpy(r->p[4], e->hint ? e->hint : "", (size_t) r->u64[2]);
				FreeErrorData(e);
			}
		}
		else if (op == 99)
		{
			if (r->i32[0] == 0)
				LWLockAcquire(AddinShmemInitLock, r->b[0] ? LW_EXCLUSIVE : LW_SHARED);
			else if (r->i32[0] == 1)
				LWLockRelease(AddinShmemInitLock);
			else if (r->i32[0] == 3)
				r->i32[1] = sift_tranche_new(r->p[0]);
			else if (r->i32[0] == 4)
				sift_tranche_register(r->i32[1], r->p[0]);
			else
				SIFT_INVARIANT(false, "%s (%s)", (const char *) r->p[0], (const char *) r->p[1]);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Irreducible thin PG entrypoints & macro leaves ---- */
void _PG_init(void) { sift_rs_core_cb(0, NULL, 0); }
IndexAmRoutine *
sift_am_routine(int strategies, int support, bool multicol)
{
	IndexAmRoutine *am = makeNode(IndexAmRoutine);
	am->amstrategies = strategies;
	am->amsupport = support;
	am->amcanmulticol = am->amoptionalkey = multicol;
	am->amcanbuildparallel = am->amusemaintenanceworkmem = true;
	am->amparallelvacuumoptions = VACUUM_OPTION_PARALLEL_BULKDEL;
	am->amkeytype = InvalidOid;
	return am;
}
Datum
sift_result_row(FunctionCallInfo fcinfo, Datum *values, bool *nulls)
{
	TupleDesc	td;
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	return HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), values, nulls));
}
Datum
sift_handler(PG_FUNCTION_ARGS)
{
	IndexAmRoutine *am = sift_am_routine(SIFT_STRATEGY_KEY_EQUAL, 0, false);
	am->amparallelvacuumoptions = 0;
	am->amcaninclude = am->amcanmulticol = am->amcanunique = true;
	am->ambuild = sift_ambuild;
	am->ambuildempty = sift_ambuildempty;
	am->aminsert = sift_aminsert;
	am->ambulkdelete = sift_ambulkdelete;
	am->amvacuumcleanup = sift_amvacuumcleanup;
	am->amcostestimate = sift_amcostestimate;
	am->amoptions = sift_rs_amoptions;
	am->ambuildphasename = sift_ambuildphasename;
	am->amvalidate = sift_amvalidate;
	am->ambeginscan = sift_ambeginscan;
	am->amrescan = sift_amrescan;
	am->amgetbitmap = sift_amgetbitmap;
	am->amgettuple = sift_amgettuple;
#if PG_VERSION_NUM >= 180000
	am->amtranslatecmptype = sift_amtranslatecmptype;
#endif
	am->amendscan = sift_amendscan;
	PG_RETURN_POINTER(am);
}
Datum sift_quarantine_rows(PG_FUNCTION_ARGS) { return sift_rs_core_cb(10, fcinfo, 0); }
Datum sift_meta_quarantined(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_rs_core_cb(11, NULL, PG_GETARG_OID(0)) != 0); }
void sift_quarantine_plan_init(void) { quarantine_install(); }
void sift_quarantine_main(Datum main_arg) { sift_rs_core_cb(12, NULL, (uint64) main_arg); }
bool sift_in_vacuum(void) { return (MyProc->statusFlags & PROC_IN_VACUUM) != 0; }
bool sift_xid_unassignable(void) { return IsInParallelMode() && !FullTransactionIdIsValid(GetTopFullTransactionIdIfAny()); }
bool sift_catalog_write_ok(void) { return !IsInParallelMode() && !sift_in_vacuum(); }
void sift_host_pin_heap(void)
{
#ifdef __GLIBC__
	mallopt(M_MMAP_THRESHOLD, 128 * 1024);
#endif
}
MemoryContext sift_host_codec_context(void)
{
	static MemoryContext cx;
	return cx != NULL ? cx : (cx = sift_cache_create_context("sift cache codec"));
}
const char *sift_library_build(void) { return SIFT_CODE_ID; }
BlockNumber sift_vis_nblocks(Relation heap) { return sift_tbl_is_table(heap) ? (BlockNumber) sift_tbl_ops(heap)->nvblocks(heap) : RelationGetNumberOfBlocks(heap); }
#ifdef SIFT_TESTING
Datum sift_test_reloptions(PG_FUNCTION_ARGS) { return sift_rs_core_cb(13, fcinfo, 0); }
Datum sift_test_quarantine_active(PG_FUNCTION_ARGS) { PG_RETURN_DATUM(sift_rs_core_cb(14, fcinfo, 0)); }
void sift_test_wait(int key)
{
	LOCKTAG		tag;
	SIFT_INVARIANT(!sift_extension_any_held(), "sift: a test gate waits for a heavyweight lock under the relation extension lock");
	SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F7, key, 2);
	(void) LockAcquire(&tag, ShareLock, false, false);
	LockRelease(&tag, ShareLock, false);
}
void sift_test_wait_inval(int key)
{
	sift_test_wait(key);
	AcceptInvalidationMessages();
}
void sift_test_hold(int64 key)
{
	if (key > 0)
		(DirectFunctionCall1(pg_advisory_lock_int8, Int64GetDatum(key)), DirectFunctionCall1(pg_advisory_unlock_int8, Int64GetDatum(key)));
}
#endif
