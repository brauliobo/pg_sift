#include "postgres.h"
#include "core/pg.h"
#include "core/store/ops.h"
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
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "common/shortest_dec.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/plancat.h"
#include "storage/dsm_registry.h"
#include "storage/proc.h"
#include "storage/read_stream.h"
#include "storage/smgr.h"
#include "utils/array.h"
#include "utils/catcache.h"
#include "utils/dsa.h"
#include "utils/float.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/json.h"
#include "utils/jsonfuncs.h"
#include "utils/lsyscache.h"
#include "utils/relfilenumbermap.h"
#include "utils/syscache.h"
#ifdef SIFT_TESTING
#include "common/pg_prng.h"
#endif
#include "bm25/ffi.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/build_id.h"
#include "core/runtime.h"
#include "core/code_id.h"
#include "core/ffi.h"
#include "core/f1/page.h"
#include "core/limits.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "col/ffi.h"
#include "postgres/callbacks/rt.h"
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
StaticAssertDecl(sizeof(QuarEntry) == 264 && offsetof(QuarEntry, reason) == 44 && offsetof(QuarEntry, refused_scans) == 256, "QuarEntry ABI");
StaticAssertDecl(BLCKSZ - MAXALIGN(SizeOfPageHeaderData) == 8168 && SIFT_OFFMASK_WORDS == 8 && offsetof(SiftVis, heap_pages) + sizeof(int64) == sizeof(SiftVis), "SiftVis ABI");
extern Datum sift_rs_core_cb(uint32 id, void *a, uint64 b);
#define sift_rs_amoptions ((bytea *(*)(Datum reloptions, bool validate)) sift_vtbl_runtime_host_pg[87])
#define sift_rs_vis_stream_next ((SiftStatus (*)(SiftVis *v, BlockNumber *out_blk, uint64 *out_seq, SiftErrBuf *err)) sift_vtbl_runtime_host_pg[106])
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
static void quarantine_xact_cb(XactEvent ev, void *arg) {
	if (sift_xact_is_end(ev))
		sift_rs_core_cb(6, arg, 0);
}
static void adjust_indexes(PlannerInfo *root pg_attribute_unused(), Oid relid pg_attribute_unused(), RelOptInfo *rel)
{
	const SiftCatalog *cat = sift_catalog();
	ListCell   *lc;
	foreach(lc, rel->indexlist) {
		IndexOptInfo *ii = lfirst_node(IndexOptInfo, lc);
		Relation	idx;
		if (ii->hypothetical ||
			(ii->relam != cat->am && ii->relam != cat->col_am && ii->relam != cat->preagg_am && ii->relam != cat->proj_am && ii->relam != cat->scope_am))
			continue;
		if (ii->relam == cat->am)
			ii->amhasgettuple = false;
		idx = index_open(ii->indexoid, NoLock);
		if (sift_index_quarantined(idx)) {
			rel->indexlist = foreach_delete_current(rel->indexlist, lc);
			sift_quarantine_planned(idx);
		}
		index_close(idx, NoLock);
	}
}
SIFT_REL_INFO_HOOK(quarantine, adjust_indexes)
static BlockNumber stream_next_cb(ReadStream *st pg_attribute_unused(), void *arg, void *pb) {
	BlockNumber blk = InvalidBlockNumber;
	uint64		seq = 0;
	SIFT_RS_CALL(NULL, sift_rs_vis_stream_next((SiftVis *) arg, &blk, &seq, &_sift_eb));
	if (blk != InvalidBlockNumber)
		*(uint64 *) pb = seq;
	return blk;
}
static Datum nan_call2(PGFunction fn, Datum a, Datum b) {
	LOCAL_FCINFO(fc, 2);
	InitFunctionCallInfoData(*fc, NULL, 2, InvalidOid, NULL, NULL);
	fc->args[0] = (NullableDatum) {.value = a};
	fc->args[1] = (NullableDatum) {.value = b};
	return fn(fc);
}
static pg_attribute_always_inline bool vis_row_ok(SiftVis *v, Buffer buf, Page page, OffsetNumber maxoff, bool quick, BlockNumber blk, OffsetNumber off) {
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
SiftStatus sift_register_guc_bool(const char *name, const char *brief, const char *detail, bool *var, bool boot, int ctx, void *check, void *assign, SiftErrBuf *err) {
	CORE_TRY(err, DefineCustomBoolVariable(name, brief, detail, var, boot, ctx, 0, check, assign, NULL));
}
SiftStatus sift_register_guc_int(const char *name, const char *brief, const char *detail, int *var, int boot, int min, int max, int ctx, int flags, void *check, void *assign, SiftErrBuf *err) {
	CORE_TRY(err, DefineCustomIntVariable(name, brief, detail, var, boot, min, max, ctx, flags, check, assign, NULL));
}
SiftStatus sift_register_guc_enum(const char *name, const char *brief, const char *detail, int *var, int boot, const struct config_enum_entry *opts, int ctx, SiftErrBuf *err) {
	CORE_TRY(err, DefineCustomEnumVariable(name, brief, detail, var, boot, opts, ctx, 0, NULL, NULL, NULL));
}
SiftStatus sift_register_refresh_scale(double *var, int ctx, SiftErrBuf *err) {
	CORE_TRY(err, DefineCustomRealVariable("sift.derived_refresh_scale_factor", "Live row fraction added to the refresh threshold.", NULL, var, 0.01, 0.0, 1.0, ctx, 0, NULL, NULL, NULL));
}
SiftStatus sift_register_prefix(const char *prefix, SiftErrBuf *err) { CORE_TRY(err, MarkGUCPrefixReserved(prefix)); }
SiftStatus sift_register_relopt_bool(uint32 kind, const char *name, const char *description, bool def, int lock, SiftErrBuf *err) { CORE_TRY(err, add_bool_reloption((relopt_kind) kind, name, description, def, lock)); }
SiftStatus sift_register_relopt_int(uint32 kind, const char *name, const char *description, int def, int min, int max, int lock, SiftErrBuf *err) {
	CORE_TRY(err, add_int_reloption((relopt_kind) kind, name, description, def, min, max, lock));
}
SiftStatus sift_register_relopt_real(uint32 kind, const char *name, const char *description, double def, double min, double max, int lock, SiftErrBuf *err) {
	CORE_TRY(err, add_real_reloption((relopt_kind) kind, name, description, def, min, max, lock));
}
SiftStatus sift_register_relopt_str(uint32 kind, const char *name, const char *description, void *validator, int lock, SiftErrBuf *err) {
	CORE_TRY(err, add_string_reloption((relopt_kind) kind, name, description, "", validator, lock));
}
SiftStatus sift_register_relopt_kind(uint32 *kind, SiftErrBuf *err) { CORE_TRY(err, *kind = (uint32) (sift_relopt_kind = add_reloption_kind())); }
SiftStatus sift_register_relopt_enum(uint32 kind, const char *name, const char *description, relopt_enum_elt_def *members, const char *hint, int lock, SiftErrBuf *err) {
	CORE_TRY(err, add_enum_reloption((relopt_kind) kind, name, description, members, 0, hint, lock));
}
static uint32 vis_vm_blocks(Relation heap) { return smgrexists(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) ? smgrnblocks(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) : 0; }
uint32 sift_vis_host_relid(void *heap) { return RelationGetRelid((Relation) heap); }
SiftStatus sift_vis_host_nblocks(void *heap, uint32 *out, SiftErrBuf *err) { CORE_TRY(err, *out = sift_vis_nblocks(heap)); }
SiftStatus sift_vis_host_vm_nblocks(void *heap, uint32 *out, SiftErrBuf *err) { CORE_TRY(err, *out = vis_vm_blocks(heap)); }
SiftStatus sift_vis_host_read_vm_buf(void *heap, uint32 mapblk, int32 *out_buf, const uint8 **out_contents, SiftErrBuf *err)
{
	*out_buf = 0;
	*out_contents = NULL;
	CORE_TRY(err, {
		Buffer buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, mapblk, RBM_ZERO_ON_ERROR, NULL);
		*out_contents = (const uint8 *) PageGetContents(BufferGetPage(buf));
		*out_buf = buf;
	});
}
const uint8 * sift_vis_host_buf_contents(int32 buf) { return (const uint8 *) PageGetContents(BufferGetPage(buf)); }
SiftStatus sift_vis_host_begin(void *heap, void *snapshot, bool *out_use_vm, void **out_mcxt, void **out_fetch, uint32 *out_heap_nblocks, uint32 *out_vm_nblocks, SiftErrBuf *err) { SIFT_LEAF_TRY(
		#ifdef SIFT_TESTING
		test_masks = 0;
		#endif
		*out_use_vm = IsMVCCSnapshot((Snapshot) snapshot);
		*out_mcxt = CurrentMemoryContext;
		*out_fetch = sift_table_index_fetch_begin(heap);
		*out_heap_nblocks = sift_vis_nblocks(heap);
		*out_vm_nblocks = vis_vm_blocks(heap);
	); }
SiftStatus sift_vis_host_dir_check(void *index, int32 *dirbuf_inout, uint32 dir_version, bool *out_moved, SiftErrBuf *err) {
	CORE_TRY(err, {
		Buffer buf = BufferIsValid(*dirbuf_inout) ? *dirbuf_inout : sift_dir_pin(index);
		*out_moved = sift_dir_version_peek(buf) != dir_version;
		*dirbuf_inout = buf;
	});
}
SiftStatus sift_vis_host_stream_begin(SiftVis *v, void **out_stream, SiftErrBuf *err) {
	CORE_TRY(err, *out_stream = read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, v->heap, MAIN_FORKNUM, stream_next_cb, v, sizeof(uint64)));
}
SiftStatus sift_vis_host_stream_next_buf(void *stream, int32 *out_buf, uint64 *out_seq, SiftErrBuf *err)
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
SiftStatus sift_vis_host_table_filter_page(void *fetch, void *snapshot, uint32 blk, uint64 *offmask, int *out_left, SiftErrBuf *err) {
	CORE_TRY(err, *out_left = ((SiftTblFetchHeader *) fetch)->ops->filter_page(fetch, snapshot, blk, offmask));
}
SiftStatus sift_vis_host_heap_filter_page(SiftVis *v, uint32 blk, int32 buf_in, bool full_scan, uint64 *out_vis_words, uint64 *offmask, int *out_left, SiftErrBuf *err)
{
	SiftStatus st;
	*out_left = 0;
	SIFT_HOST_TRY(err, st) {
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
		if (full_scan) {
			memset(out_vis_words, 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
			for (OffsetNumber off = FirstOffsetNumber; off <= maxoff && off <= SIFT_OFFMASK_WORDS * 64; off++)
				if (vis_row_ok(v, buf, page, maxoff, quick, blk, off))
					out_vis_words[(off - 1) / 64] |= UINT64CONST(1) << ((off - 1) % 64);
		} else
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
SiftStatus sift_vis_host_tid_test(uint32 blk, uint16 off, SiftTidTest test, void *arg, bool *out_vis, SiftErrBuf *err) {
	CORE_TRY(err, {
		ItemPointerData tid;
		ItemPointerSet(&tid, blk, off);
		*out_vis = test(arg, &tid);
	});
}
SiftStatus sift_vis_host_fetch_tuple(void *fetch, void *tid, void *snapshot, void *slot, bool *out_ok, SiftErrBuf *err) {
	CORE_TRY(err, {
		bool again = false, dead;
		*out_ok = table_index_fetch_tuple(fetch, tid, snapshot, slot, &again, &dead);
	});
}
SiftStatus sift_vis_host_call_next(SiftVisNext next, void *arg, uint32 *out_blk, SiftErrBuf *err) { CORE_TRY(err, *out_blk = next(arg)); }
SiftStatus sift_vis_host_fetch_reset(void *fetch, SiftErrBuf *err) { CORE_TRY(err, table_index_fetch_reset(fetch)); }
SiftStatus sift_vis_host_fetch_end(void *fetch, SiftErrBuf *err) { CORE_TRY(err, table_index_fetch_end(fetch)); }
SIFT_PG_LEAF(sift_entry_pg_reloptions, (void **arg_p0, uint64 arg_u640, bool arg_b0, void **arg_p1, int32 *arg_i320, SiftErrBuf *err)) {
	(*arg_p0) = build_reloptions((Datum) arg_u640, arg_b0, sift_relopt_kind, sizeof(SiftOptions), sift_relopt_tab, lengthof(sift_relopt_tab));
	(*arg_p1) = (*arg_p0) ? untransformRelOptions((Datum) arg_u640) : NIL;
	(*arg_i320) = list_length((List *) (*arg_p1));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_option_name, (void **arg_p1, void *arg_p0, int32 arg_i320, SiftErrBuf *err)) {
	(*arg_p1) = ((DefElem *) list_nth((List *) arg_p0, arg_i320))->defname;
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_build_info, (void **arg_p0, void **arg_p1, bool *arg_b0, SiftErrBuf *err)) {
	(*arg_p0) = find_rendezvous_variable("pg_sift_build_id");
	(*arg_p1) = (void *) SIFT_BUILD_ID;
	(*arg_b0) = process_shared_preload_libraries_in_progress;
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quote, (void **arg_p0, bool arg_b0, uint32 arg_u320, SiftErrBuf *err)) {
	(*arg_p0) = arg_b0 ? psprintf("\"%s\"", (const char *) (*arg_p0)) : psprintf("OID %u", arg_u320);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_report, (int32 arg_i320, int32 arg_i321, void *arg_p0, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	ereport(arg_i320, (arg_i321 ? errcode(arg_i321) : 0, errmsg("%s", (const char *) arg_p0), arg_p1 ? errhint("%s", (const char *) arg_p1) : 0, arg_p2 ? errdetail("%s", (const char *) arg_p2) : 0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_catalog, (int32 arg_i320, uint32 *arg_u320, void *arg_p0, uint32 *arg_u321, int32 arg_i321, void *arg_p1, SiftErrBuf *err)) {
	if (arg_i320 <= 3)
		(*arg_u320) = arg_i320 == 0	  ? get_index_am_oid(arg_p0, true)
					  : arg_i320 == 1 ? get_table_am_oid(arg_p0, true)
					  : arg_i320 == 2 ? get_namespace_oid(arg_p0, true)
									  : OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("@@>")),
														 TEXTOID, TEXTOID);
	else {
		CatCList   *cl = SearchSysCacheList1(PROCNAMEARGSNSP, CStringGetDatum(arg_p0));
		for (int i = 0; i < cl->n_members && !OidIsValid((*arg_u321)); i++) {
			Form_pg_proc p = (Form_pg_proc) GETSTRUCT(&cl->members[i]->tuple);
			if (p->pronamespace == (*arg_u320) && p->pronargs == arg_i321 && memcmp(p->proargtypes.values, arg_p1, arg_i321 * sizeof(Oid)) == 0)
				(*arg_u321) = p->oid;
		}
		ReleaseSysCacheList(cl);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_result_set, (int32 arg_i320, void *arg_p0, void **arg_p1, void *arg_p2, uint64 *arg_u640, int32 *arg_i322, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		InitMaterializedSRF(arg_p0, 0);
	else if (arg_i320 == 1)
		tuplestore_putvalues(((ReturnSetInfo *) ((FunctionCallInfo) arg_p0)->resultinfo)->setResult, ((ReturnSetInfo *) ((FunctionCallInfo) arg_p0)->resultinfo)->setDesc, (*arg_p1), arg_p2);
	else if (arg_i320 == 2)
		(*arg_u640) = (uint64) CStringGetTextDatum(arg_p0);
	else {
		(*arg_p1) = (void *) sift_relopt_tab;
		(*arg_i322) = lengthof(sift_relopt_tab);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_stats, (uint64 arg_u640, int32 arg_i320, uint64 arg_u641, uint32 arg_u320, uint32 arg_u321, uint64 *arg_u642, SiftErrBuf *err)) {
	Datum		st3[3] = {Float8GetDatum(1.0), (Datum) arg_u640, Float8GetDatum(0.0)};
	double sum = arg_i320 == SIFT_NAN_PL8 ? DatumGetFloat8(nan_call2(float8pl, (Datum) arg_u640, (Datum) arg_u641))
				 : arg_i320 == SIFT_NAN_PL4
					 ? (double) DatumGetFloat4(nan_call2(float4pl, (Datum) arg_u320, (Datum) arg_u321))
					 : ((const float8 *) ARR_DATA_PTR(DatumGetArrayTypeP(
						   nan_call2(arg_i320 == SIFT_NAN_ACC8 ? float8_accum : float4_accum,
									 PointerGetDatum(construct_array(st3, 3, FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)),
									 arg_i320 == SIFT_NAN_ACC8 ? (Datum) arg_u641 : (Datum) arg_u321))))[1];
	memcpy(&(*arg_u642), &sum, 8);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_snapshot, (void *arg_p0, bool *arg_b0, bool *arg_b1, bool *arg_b2, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, int32 *arg_i320, void **arg_p1, void **arg_p2, SiftErrBuf *err)) {
	Snapshot	sn = arg_p0;
	bool		mv = sn->snapshot_type == SNAPSHOT_MVCC;
	(*arg_b0) = mv;
	(*arg_b1) = mv && sn->suboverflowed;
	(*arg_b2) = mv && sn->takenDuringRecovery;
	(*arg_u320) = mv ? sn->xmin : InvalidTransactionId;
	(*arg_u321) = mv ? sn->xmax : InvalidTransactionId;
	(*arg_u322) = mv ? sn->xcnt : 0;
	(*arg_i320) = mv ? sn->subxcnt : 0;
	(*arg_p1) = mv ? sn->xip : NULL;
	(*arg_p2) = mv ? sn->subxip : NULL;
} SIFT_PG_END
SiftStatus sift_entry_pg_hash(int32 arg_i320, void **arg_p2, void *arg_p0, uint64 arg_u640, uint64 arg_u641, uint64 arg_u642,
				   void **arg_p1, int32 *arg_i321, void *arg_p3, bool arg_b0, int64 *arg_i640, int64 *arg_i641,
				   int64 *arg_i642, int64 *arg_i643, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;
	if (arg_i320 == 1 && (HASHACTION) (*arg_i321) == HASH_FIND) {
		(*arg_p2) = hash_search(arg_p0, (*arg_p1), HASH_FIND, arg_p3);
		return SIFT_STATUS_OK;
	}
	if (arg_i320 == 4) {
		(*arg_p1) = ((Relation) arg_p0)->rd_options;
		return SIFT_STATUS_OK;
	}
	if (arg_i320 == 6) {
		(*arg_i640) = sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
		(*arg_i641) = sift_limit(prefix_index, SIFT_MAX_PREFIX_INDEX);
		(*arg_i642) = sift_limit(quarantine_entries, QUAR_ENTRIES);
		(*arg_i643) = sift_limit_or(shared_tables, 1024);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		if (arg_i320 == 0)
			(*arg_p2) = hash_create(arg_p0, (long) arg_u640, &(HASHCTL) {.keysize = (Size) arg_u641, .entrysize = (Size) arg_u642, .hcxt = (*arg_p1)}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		else if (arg_i320 == 1)
			(*arg_p2) = hash_search(arg_p0, (*arg_p1), (HASHACTION) (*arg_i321), arg_p3);
		else if (arg_i320 == 2)
			MemoryContextRegisterResetCallback(arg_p0, (*arg_p1));
		else if (arg_i320 == 3)
			sift_phase_visit(sift_resource_id(core_cache_eviction, registry_add_visits, count));
		else if (arg_i320 == 5 && sift_ffi_top != NULL && sift_ffi_top->saved_err != NULL) {
			(*arg_i321) = sift_ffi_top->saved_err->sqlerrcode;
			(*arg_p1) = sift_ffi_top->saved_err;
			if (arg_b0) {
				FreeErrorData(sift_ffi_top->saved_err);
				sift_ffi_top->saved_err = NULL;
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SIFT_PG_LEAF(sift_entry_pg_vacuum_error, (void *arg_p0, SiftErrBuf *err)) {
	SIFT_INVARIANT(false, "%s writes a catalog row in a VACUUM or a parallel operation", (const char *) arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_visibility_gate, (SiftErrBuf *err)) {
#ifdef SIFT_TESTING
	if (sift_test_vis_pause > 0 && ++test_masks == sift_test_vis_pause)
		sift_test_wait(1);
	if (sift_test_vis_jitter_us > 0)
		pg_usleep(pg_prng_uint64_range(&pg_global_prng_state, 0, sift_test_vis_jitter_us));
#endif
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_set, (void **arg_p0, bool arg_b0, uint64 arg_u640, SiftErrBuf *err)) {
	(*arg_p0) = arg_b0 ? sift_dsm_join("sift_quarantine_set_2", (Size) arg_u640, qset_init_cb) : sift_dsm_try("sift_quarantine_2", sizeof(QuarShm), quar_init_cb);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_area, (void *arg_p0, void **arg_p1, bool arg_b0, int32 arg_i320, uint32 arg_u320, bool arg_b1, bool arg_b2, uint32 *arg_u321, SiftErrBuf *err)) {
	MemoryContext old = MemoryContextSwitchTo(arg_p0);
	dsa_area   *a = (*arg_p1) ? (*arg_p1) : arg_b0 ? dsa_create(arg_i320) : dsa_attach((dsa_handle) arg_u320);
	if (arg_b1)
		dsa_pin(a);
	if (arg_b2)
		dsa_pin_mapping(a);
	(*arg_p1) = a;
	(*arg_u321) = (uint32) dsa_get_handle(a);
	MemoryContextSwitchTo(old);
} SIFT_PG_END
SiftStatus sift_entry_pg_locator(void *arg_p0, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323,
			  uint32 *arg_u324, uint32 *arg_u325, int32 *arg_i320, bool *arg_b0, bool *arg_b1, bool *arg_b2,
			  void **arg_p1, void **arg_p2, SiftErrBuf *err)
{
	Relation	idx = arg_p0;
	(*arg_u320) = idx->rd_locator.dbOid;
	(*arg_u321) = idx->rd_locator.spcOid;
	(*arg_u322) = idx->rd_locator.relNumber;
	(*arg_u323) = RelationGetRelid(idx);
	(*arg_u324) = idx->rd_rel->relam;
	(*arg_u325) = idx->rd_index ? idx->rd_index->indrelid : InvalidOid;
	(*arg_i320) = (int32) idx->rd_rel->relkind;
	(*arg_b0) = idx->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
	(*arg_b1) = idx->rd_index != NULL && idx->rd_index->indisready;
	(*arg_b2) = idx->rd_index != NULL && idx->rd_index->indisunique;
	(*arg_p1) = (void *) RelationGetRelationName(idx);
	(*arg_p2) = idx->rd_indexcxt;
	return SIFT_STATUS_OK;
}
SIFT_PG_LEAF(sift_entry_pg_relation_info, (uint32 arg_u320, bool *arg_b0, uint32 *arg_u321, uint32 *arg_u322, SiftErrBuf *err)) {
	HeapTuple	t = SearchSysCache1(RELOID, ObjectIdGetDatum(arg_u320));
	if (((*arg_b0) = HeapTupleIsValid(t))) {
		(*arg_u321) = ((Form_pg_class) GETSTRUCT(t))->relfilenode;
		(*arg_u322) = ((Form_pg_class) GETSTRUCT(t))->reltablespace;
		ReleaseSysCache(t);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_database, (bool *arg_b0, uint32 arg_u320, SiftErrBuf *err)) {
	(*arg_b0) = SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum(arg_u320));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_tablespace, (uint32 arg_u321, bool *arg_b0, uint32 arg_u322, SiftErrBuf *err)) {
	Oid			spc = arg_u321 == MyDatabaseTableSpace ? InvalidOid : arg_u321;
	(*arg_b0) = OidIsValid(RelidByRelfilenumber(spc, arg_u322));
	if (!(*arg_b0)) {
		Relation	pc = table_open(RelationRelationId, AccessShareLock);
		ScanKeyData sk[2];
		SysScanDesc sc;
		ScanKeyInit(&sk[0], Anum_pg_class_reltablespace, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(spc));
		ScanKeyInit(&sk[1], Anum_pg_class_relfilenode, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(arg_u322));
		sc = systable_beginscan(pc, ClassTblspcRelfilenodeIndexId, true, NULL, 2, sk);
		(*arg_b0) = HeapTupleIsValid(systable_getnext(sc));
		systable_endscan(sc);
		table_close(pc, AccessShareLock);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_meta_format, (void *arg_p0, uint32 *arg_u320, uint32 *arg_u321, bool *arg_b0, bool arg_b1, uint32 *arg_u322, SiftErrBuf *err)) {
	SiftMetaPeek pk = sift_meta_peek_format(arg_p0);
	const SiftInspectOps *ops = pk.status == SIFT_FMT_KNOWN ? sift_meta_quarantine_ops(pk) : NULL;
	(*arg_u320) = (uint32) pk.status;
	(*arg_u321) = pk.flags;
	(*arg_b0) = ops != NULL && ops->quarantine_on_write;
	if (arg_b1) {
		if (pk.status == SIFT_FMT_BAD)
			SIFT_CORRUPT((Relation) arg_p0, "Block 0 is not a metapage.");
		(*arg_u322) = ops && ops->quarantine_flags ? ops->quarantine_flags(arg_p0) : pk.flags;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_info, (bool *arg_b0, void *arg_p0, int32 *arg_i320, void *arg_p1, uint64 arg_u640, SiftErrBuf *err)) {
	(*arg_b0) = sift_quar_meta_info(arg_p0, &(*arg_i320), arg_p1, (size_t) arg_u640);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_mark, (void *arg_p0, int32 arg_i321, void *arg_p2, SiftErrBuf *err)) {
	Relation	idx = arg_p0;
	SiftMetaPeek pk = sift_meta_peek_format(idx);
	if (pk.status == SIFT_FMT_BAD)
		SIFT_CORRUPT(idx, "Block 0 is not a metapage.");
	if (pk.status != SIFT_FMT_KNOWN)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the metapage of sift index \"%s\" cannot hold the quarantine flag", RelationGetRelationName(idx)), errhint("REINDEX INDEX %s rebuilds it in a format this release reads.", sift_index_ident(idx))));
	sift_meta_quarantine_ops(pk)->quarantine_mark(idx, (pk.flags & SIFT_META_QUARANTINED) != 0, arg_i321, arg_p2);
	(void) GetCurrentTransactionId();
	CacheInvalidateRelcacheByRelid(RelationGetRelid(idx));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_worker, (int32 arg_i320, uint32 *arg_u320, void **arg_p0, void **arg_p1, bool *arg_b0, int32 *arg_i321, uint64 arg_u640, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		sift_xact_callback(quarantine_xact_cb, NULL);
	else if (arg_i320 == 1 && !sift_maint_register_worker_oid((*arg_u320), SIFT_WK_QUARANTINE, (*arg_p0)))
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId, .rel = (*arg_u320), .kind = SIFT_MK_QUARANTINE_MARK, .tier = SIFT_MAINT_TIER_DEFAULT});
	else if (arg_i320 == 2)
		(*arg_p1) = (void *) sift_index_ident((*arg_p0));
	else if (arg_i320 == 3) {
		for (MemoryContextCallback *cb = ((MemoryContext) (*arg_p0))->reset_cbs; cb != NULL; cb = cb->next)
			(*arg_b0) |= cb->func == flag_forget_cb;
		if (!(*arg_b0))
			MemoryContextRegisterResetCallback((*arg_p0), (((MemoryContextCallback *) (*arg_p1))->func = flag_forget_cb, (*arg_p1)));
	} else if (arg_i320 == 4) {
		ErrorData  *ed = CopyErrorData();
		const char *tx = ed->detail ? ed->detail : ed->message;
		(*arg_i321) = ed->sqlerrcode;
		if (tx != NULL && (*arg_p0) != NULL && arg_u640 > 1) {
			int			clen = pg_mbcliplen(tx, strlen(tx), (int) arg_u640 - 1);
			if (clen > 0)
				memcpy((*arg_p0), tx, (Size) clen);
		}
		FreeErrorData(ed);
	} else if (arg_i320 == 5)
		(*arg_p1) = sift_may_inspect_rel((*arg_u320)) ? sift_try_open_listed((*arg_u320), AccessShareLock, &(*arg_b0)) : NULL;
	else if (arg_i320 == 6)
		relation_close((*arg_p0), AccessShareLock);
	else if (arg_i320 == 7)
		(*arg_u320) = sift_maint_worker_connect((Datum) arg_u640, (*arg_p0));
	else if (arg_i320 == 8)
		(SetCurrentStatementStartTimestamp(), StartTransactionCommand(), (*arg_p0) = sift_try_open_index((*arg_u320), RowExclusiveLock));
	else if (arg_i320 == 9)
		((*arg_p0) ? index_close((*arg_p0), RowExclusiveLock) : (void) 0, CommitTransactionCommand());
	else if (arg_i320 == 10)
		AbortCurrentTransaction();
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_shared_struct, (void **arg_p2, void *arg_p0, uint64 arg_u640, bool *arg_b2, SiftErrBuf *err)) {
	(*arg_p2) = ShmemInitStruct(arg_p0, (Size) arg_u640, &(*arg_b2));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_named_segment, (void **arg_p2, void *arg_p0, uint64 arg_u640, void *arg_p1, bool *arg_b0, SiftErrBuf *err)) {
	(*arg_p2) = sift_pg_named_segment(arg_p0, (Size) arg_u640, arg_p1 ? (SiftDsmInit) arg_p1 : dir_init_cb, &(*arg_b0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_owner_state, (int32 arg_i320, void **arg_p2, void **arg_p3, bool arg_b0, SiftErrBuf *err)) {
	if (arg_i320 == 0) {
		(*arg_p2) = CurrentResourceOwner;
		(*arg_p3) = CurrentResourceOwner = ResourceOwnerCreate(CurrentResourceOwner, "sift shared table");
	} else if (arg_i320 == 1) {
		if (arg_b0)
			ResourceOwnerRelease((*arg_p3), RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
		CurrentResourceOwner = (*arg_p2);
		ResourceOwnerDelete((*arg_p3));
	} else
		CurrentResourceOwner = (*arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_segment_open, (bool arg_b0, int32 arg_i320, uint32 arg_u320, void *arg_p0, uint64 arg_u640, void **arg_p4, SiftErrBuf *err)) {
	MemoryContext volatile old = CurrentMemoryContext;
	ResourceOwner volatile saved = CurrentResourceOwner;
	dsm_segment *volatile seg = NULL;
	PG_TRY();
	{
		if (arg_b0)
			MemoryContextSwitchTo(sift_pg_backend_context());
		if (arg_i320 == 0) {
			CurrentResourceOwner = NULL;
			seg = dsm_attach(arg_u320);
			CurrentResourceOwner = saved;
			SIFT_INVARIANT(seg != NULL, "sift: the pinned shared table %s is gone", (const char *) arg_p0);
		} else {
			seg = dsm_create((Size) arg_u640, 0);
			dsm_pin_mapping(seg);
		}
		(*arg_p4) = seg;
	}
	PG_FINALLY();
	{
		CurrentResourceOwner = saved;
		if (arg_b0)
			MemoryContextSwitchTo(old);
	}
	PG_END_TRY();
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_segment_pin, (bool arg_b0, void *arg_p4, void *arg_p1, void *arg_p2, bool arg_b1, SiftErrBuf *err)) {
	MemoryContext old = arg_b0 ? MemoryContextSwitchTo(sift_pg_backend_context()) : CurrentMemoryContext;
	dsm_segment *seg = arg_p4;
	if (arg_p1 != NULL)
		SIFT_DSM_INIT_CALL((SiftDsmInit) arg_p1, dsm_segment_address(seg));
	on_dsm_detach(seg, release_users, PointerGetDatum(arg_p2));
	dsm_pin_mapping(seg);
	pg_atomic_fetch_add_u32((pg_atomic_uint32 *) arg_p2, 1);
	if (arg_b1)
		dsm_pin_segment(seg);
	if (arg_b0)
		MemoryContextSwitchTo(old);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_area_attach, (uint32 arg_u320, void **arg_p0, SiftErrBuf *err)) {
	dsm_segment *seg = dsm_attach(arg_u320);
	dsa_handle	ah = *(dsa_handle *) TYPEALIGN(PG_CACHE_LINE_SIZE, dsm_segment_address(seg));
	dsm_detach(seg);
	(*arg_p0) = ah == DSA_HANDLE_INVALID ? NULL : dsa_attach(ah);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_area_unpin, (void *arg_p0, SiftErrBuf *err)) {
	dsa_unpin(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_subtransaction, (void *arg_p6, void *arg_p7, bool *arg_b2, void *arg_p3, uint64 arg_u641, void *arg_p4, uint64 arg_u642, SiftErrBuf *err)) {
	ErrorData  *e = sift_run_in_subxact((void (*) (void *)) arg_p6, arg_p7, NULL, NULL, 0);
	if (((*arg_b2) = e != NULL)) {
		strlcpy(arg_p3, e->message ? e->message : "", (size_t) arg_u641);
		strlcpy(arg_p4, e->hint ? e->hint : "", (size_t) arg_u642);
		FreeErrorData(e);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_init_lock, (int32 arg_i320, bool arg_b0, int32 *arg_i321, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		LWLockAcquire(AddinShmemInitLock, arg_b0 ? LW_EXCLUSIVE : LW_SHARED);
	else if (arg_i320 == 1)
		LWLockRelease(AddinShmemInitLock);
	else if (arg_i320 == 3)
		(*arg_i321) = sift_tranche_new(arg_p0);
	else if (arg_i320 == 4)
		sift_tranche_register((*arg_i321), arg_p0);
	else
		SIFT_INVARIANT(false, "%s (%s)", (const char *) arg_p0, (const char *) arg_p1);
} SIFT_PG_END
void _PG_init(void) {
	sift_ffi_bind_backend();
	sift_rs_core_cb(0, NULL, 0);
}
IndexAmRoutine * sift_am_routine(int strategies, int support, bool multicol) {
	IndexAmRoutine *am = makeNode(IndexAmRoutine);
	am->amstrategies = strategies;
	am->amsupport = support;
	am->amcanmulticol = am->amoptionalkey = multicol;
	am->amcanbuildparallel = am->amusemaintenanceworkmem = true;
	am->amparallelvacuumoptions = VACUUM_OPTION_PARALLEL_BULKDEL;
	am->amkeytype = InvalidOid;
	return am;
}
Datum sift_result_row(FunctionCallInfo fcinfo, Datum *values, bool *nulls) {
	TupleDesc	td;
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	return HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), values, nulls));
}
Datum sift_handler(PG_FUNCTION_ARGS)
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
void sift_host_pin_heap(void) {
#ifdef __GLIBC__
	mallopt(M_MMAP_THRESHOLD, 128 * 1024);
#endif
}
MemoryContext sift_host_codec_context(void) {
	static MemoryContext cx;
	return cx != NULL ? cx : (cx = sift_cache_create_context("sift cache codec"));
}
static SiftCacheKind leaf_b_colstat_cache;
SiftStatus sift_pg_f2store_cache_room(uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_room((Size) u_0))); }
SiftStatus sift_pg_f2store_cache_register(void *p_0, void *p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(leaf_b_colstat_cache = (SiftCacheKind){"part column totals", (uint64 (*)(void *)) p_0, (bool (*)(void *)) p_1, NULL},
				  sift_cache_register(&leaf_b_colstat_cache));
}
SiftStatus sift_pg_f2store_cache_commit(bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_commit())); }
const char *sift_library_build(void) { return SIFT_CODE_ID; }
BlockNumber sift_vis_nblocks(Relation heap) { return sift_tbl_is_table(heap) ? (BlockNumber) sift_tbl_ops(heap)->nvblocks(heap) : RelationGetNumberOfBlocks(heap); }

typedef struct JbSlot {
	JsonTypeCategory cat;
	Oid outf;
	bool raw;
	bool stable;
	char *pre;
	int prelen;
	FmgrInfo out;
} JbSlot;

typedef struct JbCache {
	uint64 gen;
	int n;
	bool direct;
	Oid *types;
	JbSlot *slot;
	StringInfoData buf;
	bool busy;
} JbCache;

static uint64 jb_gen = 1;
static bool jb_registered;

static void
jb_invalidate(Datum arg pg_attribute_unused(), int cacheid pg_attribute_unused(), uint32 hashvalue pg_attribute_unused()) {
	jb_gen++;
}

static void
jb_fill(JbCache *c, MemoryContext cx, int n, const Oid *types) {
	if (c->types) {
		for (int i = 0; i < c->n; i++)
			if (c->slot[i].pre)
				pfree(c->slot[i].pre);
		pfree(c->types);
		if (c->slot)
			pfree(c->slot);
		c->types = NULL;
		c->slot = NULL;
		c->n = 0;
	}
	c->types = MemoryContextAlloc(cx, mul_size((Size) Max(n, 1), sizeof(Oid)));
	c->slot = MemoryContextAllocZero(cx, mul_size((Size) Max(n, 1), sizeof(JbSlot)));
	c->n = 0;
	for (int i = 0; i < n; i++) {
		JbSlot *s = &c->slot[i];
		if (types[i] == InvalidOid)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift.json_build_object: could not determine input data type")));
		json_categorize_type(types[i], false, &s->cat, &s->outf);
		if (OidIsValid(s->outf))
			fmgr_info_cxt(s->outf, &s->out, cx);
		c->types[i] = types[i];
	}
	c->n = n;
	c->gen = jb_gen;
}

static bool
jb_number(StringInfo out, const JbSlot *s, Datum v) {
	char buf[32];
	int len;
	switch (s->outf) {
		case F_INT2OUT:
			len = pg_ltoa((int32) DatumGetInt16(v), buf);
			break;
		case F_INT4OUT:
			len = pg_ltoa(DatumGetInt32(v), buf);
			break;
		case F_INT8OUT:
			len = pg_lltoa(DatumGetInt64(v), buf);
			break;
		case F_FLOAT8OUT:
			if (extra_float_digits <= 0 || isnan(DatumGetFloat8(v)) || isinf(DatumGetFloat8(v)))
				return false;
			len = double_to_shortest_decimal_buf(DatumGetFloat8(v), buf);
			break;
		default:
			return false;
	}
	appendBinaryStringInfo(out, buf, len);
	return true;
}

static void
jb_value(StringInfo out, JbSlot *s, Datum v, bool isnull, bool key) {
	if (isnull) {
		appendStringInfoString(out, "null");
		return;
	}
	if (s->raw) {
		escape_json(out, DatumGetCString(v));
		return;
	}
	switch (s->cat) {
		case JSONTYPE_BOOL:
			if (key)
				appendStringInfoChar(out, '"');
			appendStringInfoString(out, DatumGetBool(v) ? "true" : "false");
			if (key)
				appendStringInfoChar(out, '"');
			return;
		case JSONTYPE_OTHER:
			escape_json(out, OutputFunctionCall(&s->out, v));
			return;
		case JSONTYPE_JSON:
			if (!key) {
				if (s->outf == F_JSON_OUT) {
					text *t = DatumGetTextPP(v);
					appendBinaryStringInfo(out, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
					return;
				}
				appendStringInfoString(out, OutputFunctionCall(&s->out, v));
				return;
			}
			break;
		case JSONTYPE_NUMERIC:
			if (key) {
				appendStringInfoChar(out, '"');
				appendStringInfoString(out, OutputFunctionCall(&s->out, v));
				appendStringInfoChar(out, '"');
				return;
			}
			if (jb_number(out, s, v))
				return;
			break;
		default: break;
	}
	if (key && (s->cat == JSONTYPE_ARRAY || s->cat == JSONTYPE_COMPOSITE || s->cat == JSONTYPE_JSON ||
				s->cat == JSONTYPE_JSONB || s->cat == JSONTYPE_CAST))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
						errmsg("sift.json_build_object: key value must be scalar, not array, composite, or json")));
	{
		text *t = DatumGetTextPP(datum_to_json(v, s->cat, s->outf));
		appendBinaryStringInfo(out, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
	}
}

static bool
jb_const_string_arg(FmgrInfo *flinfo, int i) {
	Node *arg;
	Oid type;
	if (flinfo->fn_expr == NULL || !IsA(flinfo->fn_expr, FuncExpr))
		return false;
	arg = (Node *) list_nth(((FuncExpr *) flinfo->fn_expr)->args, i);
	type = exprType(arg);
	return IsA(arg, Const) && (type == TEXTOID || type == VARCHAROID || type == UNKNOWNOID || type == NAMEOID);
}

Datum
sift_json_build_object(PG_FUNCTION_ARGS) {
	Datum own[FUNC_MAX_ARGS];
	bool own_null[FUNC_MAX_ARGS];
	Datum *args;
	bool *nulls;
	Oid *types;
	int nargs = PG_NARGS();
	JbCache *c = fcinfo->flinfo->fn_extra;
	StringInfoData own_out;
	StringInfo out;
	text *result;
	if (!jb_registered) {
		sift_syscache_register(TYPEOID, jb_invalidate, (Datum) 0);
		sift_syscache_register(CASTSOURCETARGET, jb_invalidate, (Datum) 0);
		jb_registered = true;
	}
	if (c == NULL)
		c = fcinfo->flinfo->fn_extra = MemoryContextAllocZero(fcinfo->flinfo->fn_mcxt, sizeof(JbCache));
	if (!(c->direct && c->gen == jb_gen && c->n == nargs)) {
		bool direct = !get_fn_expr_variadic(fcinfo->flinfo);
		nargs = extract_variadic_args(fcinfo, 0, true, &args, &types, &nulls);
		if (nargs < 0)
			PG_RETURN_NULL();
		if (nargs % 2 != 0)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift.json_build_object: argument list must have even number of elements"),
							errhint("The arguments of %s must consist of alternating keys and values.", "json_build_object()")));
		if (c->gen != jb_gen || c->n != nargs || (nargs > 0 && memcmp(c->types, types, nargs * sizeof(Oid)) != 0))
			jb_fill(c, fcinfo->flinfo->fn_mcxt, nargs, types);
		for (int i = 0; i < nargs; i++) {
			c->slot[i].raw = direct && get_fn_expr_argtype(fcinfo->flinfo, i) == UNKNOWNOID;
			c->slot[i].stable = direct && i % 2 == 0 && jb_const_string_arg(fcinfo->flinfo, i);
		}
		c->direct = direct;
	}
	if (c->direct) {
		for (int i = 0; i < nargs; i++) {
			own[i] = fcinfo->args[i].value;
			own_null[i] = fcinfo->args[i].isnull;
		}
		args = own;
		nulls = own_null;
	}
	if (c->direct && !c->busy) {
		if (c->buf.data == NULL) {
			MemoryContext old = MemoryContextSwitchTo(fcinfo->flinfo->fn_mcxt);
			initStringInfo(&c->buf);
			MemoryContextSwitchTo(old);
		}
		resetStringInfo(&c->buf);
		out = &c->buf;
		c->busy = true;
	} else {
		initStringInfo(&own_out);
		out = &own_out;
	}
	appendStringInfoChar(out, '{');
	for (int i = 0; i < nargs; i += 2) {
		JbSlot *k = &c->slot[i];
		if (k->pre) {
			appendBinaryStringInfo(out, k->pre, k->prelen);
		} else {
			int start = out->len;
			if (i > 0)
				appendStringInfoString(out, ", ");
			if (nulls[i])
				ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED),
								errmsg("sift.json_build_object: null value not allowed for object key")));
			jb_value(out, k, args[i], false, true);
			appendStringInfoString(out, " : ");
			if (k->stable) {
				k->prelen = out->len - start;
				k->pre = MemoryContextAlloc(fcinfo->flinfo->fn_mcxt, k->prelen);
				memcpy(k->pre, out->data + start, k->prelen);
			}
		}
		jb_value(out, &c->slot[i + 1], args[i + 1], nulls[i + 1], false);
	}
	appendStringInfoChar(out, '}');
	result = cstring_to_text_with_len(out->data, out->len);
	if (out == &c->buf)
		c->busy = false;
	PG_RETURN_TEXT_P(result);
}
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
void sift_test_wait_inval(int key) {
	sift_test_wait(key);
	AcceptInvalidationMessages();
}
void sift_test_hold(int64 key) {
	if (key > 0)
		(DirectFunctionCall1(pg_advisory_lock_int8, Int64GetDatum(key)), DirectFunctionCall1(pg_advisory_unlock_int8, Int64GetDatum(key)));
}
#endif
