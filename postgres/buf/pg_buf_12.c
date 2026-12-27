/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "core/cachebudget.h"
#include "access/genam.h"
#include "access/parallel.h"
#include "access/sysattr.h"
#include "access/transam.h"
#include "catalog/pg_proc.h"
#include "executor/executor.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "storage/sharedfileset.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/timestamp.h"
#include "utils/wait_event.h"
#include "agg/planning.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/meta.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "executor/spi.h"
#include "pgstat.h"
#include "tcop/pquery.h"
#include "agg/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/cube/int.h"
#include "col/f2/tier/ffi.h"
#include "col/granule/filter.h"
#include "core/runtime.h"
#include "core/store/ops.h"
#include "col/ffi.h"

/*
 * host_pg/f2_pdl_pg_derived.c - Thin PG C-API leaves for Derived ops/predicate/status/
 * parallel/sched plus SIFT_TESTING globals & SQL trampolines (`pdl_pg`).
 */
/* check-memory: allow-allocs leaf allocations follow PG query/build/test context lifetime */



extern const struct {
	SiftPartSpec (*f2t_spec)(bool preagg);
	void (*f2t_key)(int64 v, uint8 *out);
	uint64 (*f2t_tid)(int64 base, int i);
	SiftPartDesc * (*f2t_find_parts)(Relation rel, FunctionCallInfo fcinfo, int idarg, int loarg, int *n, SiftPartitionEntry *entry);
	SiftPartDesc * (*f2t_find_gen)(SiftPartDesc *parts, int n, uint64 gen);
	void (*f2t_check_compact_locks)(Relation rel, uint64 part_id);
} sift_fn_tbl_13_common_capi;
#define f2t_spec (sift_fn_tbl_13_common_capi.f2t_spec)
#define f2t_key (sift_fn_tbl_13_common_capi.f2t_key)
#define f2t_tid (sift_fn_tbl_13_common_capi.f2t_tid)
#define f2t_find_parts (sift_fn_tbl_13_common_capi.f2t_find_parts)
#define f2t_find_gen (sift_fn_tbl_13_common_capi.f2t_find_gen)
#define f2t_check_compact_locks (sift_fn_tbl_13_common_capi.f2t_check_compact_locks)

static inline void put_ratio(StatusRow *row, int col, int64 num, int64 den) {
	if (den > 0)
		put(row, col, sift_api_ratio((uint64) Max(num, 0), (uint64) den));
}

#ifdef SIFT_TESTING
#include "col/f2/journal.h"
#endif

typedef struct PdlRefreshIoSnap {
	BufferUsage io;
	WalUsage	wal;
} PdlRefreshIoSnap;

/* ---- Required PG globals ---- */
extern int	sift_test_preagg_cancel_runs;
int			sift_test_preagg_cancel_runs = 0;

#ifdef SIFT_TESTING
SiftPreaggReadStats sift_preagg_read_stats;
SiftPreaggRefreshStats sift_preagg_refresh_stats;
extern int	sift_test_fail_relink_rewrite;
int			sift_test_fail_relink_rewrite = 0;
extern int	sift_test_fail_contrib_level;
int			sift_test_fail_contrib_level = 0;
extern int64 sift_preagg_engine_probes;
int64		sift_preagg_engine_probes = 0;
bool		sift_test_lookup_reverse_dims = false;
uint64		sift_merge_width = 0, sift_link_reused = 0, sift_link_streamed = 0, sift_retired_peak = 0;
extern uint64 sift_test_full_ledger_walks;
uint64		sift_test_full_ledger_walks = 0;
extern uint64 sift_test_epoch_pages_read;
uint64		sift_test_epoch_pages_read = 0;
extern uint64 sift_test_dirty_plan_builds;
uint64		sift_test_dirty_plan_builds = 0;
extern int	sift_test_check_base_walks;
int			sift_test_check_base_walks = 0;
extern int	sift_test_check_base_dirs;
int			sift_test_check_base_dirs = 0;
bool		sift_test_derived_change_audit = false;
uint64		sift_derived_request_keys = 0;
extern uint64 sift_test_derived_plan_hydrations;
uint64		sift_test_derived_plan_hydrations = 0;
extern uint64 sift_test_derived_l1_parts_walked;
uint64		sift_test_derived_l1_parts_walked = 0;
static uint64 pdl_pages_read = 0, pdl_records_read = 0, pdl_deps_scans = 0, pdl_deps_hits = 0;
extern Datum sift_rs_pdl_sql(FunctionCallInfo fcinfo, int32 which);
extern void sift_rs_pdl_test_list_visit_desc(Relation rel, uint64 part_id, const SiftPartDesc *desc, void *arg);
#endif

#ifdef SIFT_TESTING
#define PDL_SQL_TRAMP(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { return sift_rs_pdl_sql(fcinfo, id); }
PDL_SQL_TRAMP(sift_test_derived_deps_stats, 0)
PDL_SQL_TRAMP(sift_test_refresh_bounds, 1)
PDL_SQL_TRAMP(sift_test_derived_diag_work, 2)
PDL_SQL_TRAMP(sift_test_ledger_work, 3)
PDL_SQL_TRAMP(sift_test_derived_v4_state, 4)
PDL_SQL_TRAMP(sift_test_derived_v3_state, 5)
PDL_SQL_TRAMP(sift_test_derived_baseline, 6)
PDL_SQL_TRAMP(sift_test_derived_format, 7)
PDL_SQL_TRAMP(sift_test_derived_scope_key_rows, 8)
PDL_SQL_TRAMP(sift_test_derived_requests, 9)
PDL_SQL_TRAMP(sift_test_derived_list, 10)
PDL_SQL_TRAMP(sift_test_derived_list_cubes, 11)
PDL_SQL_TRAMP(sift_test_derived_list_payloads, 12)
PDL_SQL_TRAMP(sift_test_entity_batches, 13)
PDL_SQL_TRAMP(sift_test_f2_preagg_refresh_stats, 14)
PDL_SQL_TRAMP(sift_test_f2_preagg_build_stats, 15)
PDL_SQL_TRAMP(sift_test_f2_preagg_dir_stats, 16)
PDL_SQL_TRAMP(sift_test_f2_preagg_contrib_stats, 17)
PDL_SQL_TRAMP(sift_test_f2_preagg_storage_breakdown, 18)
PDL_SQL_TRAMP(sift_test_f2_preagg_soa_stats, 19)
PDL_SQL_TRAMP(sift_test_f2_preagg_soa_info, 20)
PDL_SQL_TRAMP(sift_test_f2_lookup_plan_stats, 21)
PDL_SQL_TRAMP(sift_test_f2_preagg_contrib_tree_state, 22)
PDL_SQL_TRAMP(sift_test_f2_derived_granule_coverage, 23)
PDL_SQL_TRAMP(sift_test_preagg_v2_check, 24)
PDL_SQL_TRAMP(sift_test_f2_preagg, 25)
PDL_SQL_TRAMP(sift_test_f2_preagg_index, 26)
PDL_SQL_TRAMP(sift_test_f2_preagg_excl, 27)
PDL_SQL_TRAMP(sift_test_f2_candidates, 28)
PDL_SQL_TRAMP(sift_test_f2_compact, 29)
PDL_SQL_TRAMP(sift_test_f2_compact_racing, 30)
PDL_SQL_TRAMP(sift_test_f2_plan, 31)
PDL_SQL_TRAMP(sift_test_f2_tstride, 32)
PDL_SQL_TRAMP(sift_test_f2_part_bytes, 33)
PDL_SQL_TRAMP(sift_test_f2_part_digest, 34)
PDL_SQL_TRAMP(sift_test_f2_order, 35)
PDL_SQL_TRAMP(sift_test_f2_qset, 36)
#undef PDL_SQL_TRAMP
static void pdl_retired_reset_cb(void *arg) {
	(*(uint64 *) arg)--;
}
#endif

static void pdl_check_fsm_cb(void *arg) { (void) sift_fsm_check(arg); }
static void pdl_check_blocks_cb(void *arg) { sift_f2_check_blocks(arg); }
static bool pdl_bad_pred_fn(Oid fn, void *arg) { return fn >= FirstNormalObjectId || (*(const bool *) arg && !get_func_leakproof(fn)) || func_volatile(fn) != PROVOLATILE_IMMUTABLE; }
static bool pdl_bad_pred_walk(Node *node, void *arg) { return node != NULL && (check_functions_in_node(node, pdl_bad_pred_fn, arg) || expression_tree_walker(node, pdl_bad_pred_walk, arg)); }

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }
PG_LEAF(
	SiftStatus sift_pdl_pg_read_link(void *p0, void *p1, uint64 u0, uint64 u1, uint64 *out_u2, uint64 *out_u3,
									 SiftErrBuf *error),
	Relation idx = p0;
	BlockNumber blk = (BlockNumber) u0;
	Buffer buf = sift_blk_read(idx, blk, SIFT_BUF_LOCK_SHARE);
	Page pg = BufferGetPage(buf); {
		memcpy(p1, pg, BLCKSZ);
		UnlockReleaseBuffer(buf);
		sift_page_expect(idx, p1, blk, SIFT_PT_DERIVED_LINK, u1, 0);
		(*out_u2) = sift_page_sum_ok(p1);
		(*out_u3) = SiftPageGetUsed(p1);
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_verify_link(void *p0, void *p1, uint64 u0, uint64 u1, uint64 *out_u2, uint64 *out_u3,
									   SiftErrBuf *error),
	Relation idx = p0;
	BlockNumber blk = (BlockNumber) u0;
	Buffer buf = sift_blk_read(idx, blk, SIFT_BUF_LOCK_SHARE);
	Page pg = BufferGetPage(buf); {
		memcpy(p1, pg, BLCKSZ);
		UnlockReleaseBuffer(buf);
		sift_page_expect(idx, p1, blk, SIFT_PT_DERIVED_LINK, u1, 0);
		(*out_u2) = sift_page_sum_ok(p1);
		(*out_u3) = SiftPageGetUsed(p1);
		if ((!(*out_u2) || *(const uint32 *) SiftPageGetData(p1) != SIFT_DERIVED_LINK_MAGIC))
			SIFT_CORRUPT(idx, "Block %u has an invalid derived link page checksum or magic.", blk);
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_page_type(void *p0, uint64 u0, uint64 *out_u2, uint64 *out_u3, SiftErrBuf *error),
	Relation idx = p0;
	BlockNumber blk = (BlockNumber) u0;
	Buffer buf = sift_blk_read(idx, blk, SIFT_BUF_LOCK_SHARE);
	Page pg = BufferGetPage(buf); {
		uint16 pt = sift_page_layout_ok(pg) ? SiftPageGetOpaque(pg)->type : 0;
		(*out_u2) = pt;
		(*out_u3) = pt ? SiftPageGetOpaque(pg)->gen : 0;
		UnlockReleaseBuffer(buf);
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_predicate_init(void *p0, void *p1, void *p2, SiftErrBuf *error),
	SiftDerivedPredicate *p = p2;
	List *quals = p1;
	memset(p, 0, sizeof(*p));
	if (quals != NIL) {
		p->estate = CreateExecutorState();
		p->context = GetPerTupleExprContext(p->estate);
		p->qual = ExecPrepareQual(quals, p->estate);
		p->slot = MakeSingleTupleTableSlot(RelationGetDescr((Relation) p0), &TTSOpsVirtual);
		memset(p->slot->tts_isnull, true, RelationGetDescr((Relation) p0)->natts * sizeof(bool));
		p->context->ecxt_scantuple = p->slot;
		pull_varattnos((Node *) quals, 1, &p->attrs);
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_f2_slot_patch_datum(int64 i2, void *p0, void *p1, void *p2, void *p3, uint64 u0,
											   uint64 *out_u1, SiftErrBuf *error),
	const SiftF2Store *st = p0;
	int leaf = (int) i2;
	const SiftColValue *val = p2;
	Form_pg_attribute att = p1;
	if (st->host->host_kind == SIFT_F2_HOST_TABLE) {
		SiftColDeltaPatch patch = {.vlen = (uint16) u0};
		memcpy(&patch.val, &val->v, sizeof(patch.val));
		(*out_u1) = sift_f2_slot_patch_datum(st, att, st->kinds[leaf], st->scales[leaf], &patch, p3);
	} else(*out_u1) = sift_col_values_datum(&st->schema->cols[leaf], att->atttypid, att->attlen, att->attbyval, val,
											p3);)
PG_LEAF(
	SiftStatus sift_pdl_pg_predicate_eval(int64 i2, void *p0, void *p1, void *p2, void *p3, uint64 *out_u0,
										  SiftErrBuf *error),
	const SiftDerivedPredicate *p = p0;
	const SiftDerivedBase *base = p1;
	const SiftRowBuf *rows = p2;
	int r = (int) i2;
	ExecClearTuple(p->slot);
	ResetExprContext(p->context); for (int bit = -1; (bit = bms_next_member(p->attrs, bit)) >= 0;) {
		int att = bit + FirstLowInvalidHeapAttributeNumber, leaf = base->leaf[att];
		SiftCell cell = sift_rowbuf_cell(rows, leaf, r);
		if (cell.tag != 0) {
			*(bool *) p3 = true;
			(*out_u0) = 0;
			goto finished;
		}
		p->slot->tts_isnull[att - 1] = cell.isnull;
		if (!cell.isnull) {
			Form_pg_attribute fa = TupleDescAttr(p->slot->tts_tupleDescriptor, att - 1);
			const SiftColDef *def = &base->store->schema->cols[leaf];
			int lanes = sift_col_def_value_lanes(def);
			if (base->store->host->host_kind == SIFT_F2_HOST_TABLE || lanes == 1)
				p->slot->tts_values[att - 1] =
					sift_derived_scalar_datum(base->store, fa, leaf, cell, p->context->ecxt_per_tuple_memory);
			else {
				SiftColValue vals[SIFT_COL_MAX_LANES];
				for (int l = 0; l < lanes; l++) {
					SiftCell lc = sift_rowbuf_cell(rows, leaf + l, r);
					vals[l] = sift_derived_cell_value(&lc, base->store->kinds[leaf + l]);
				}
				p->slot->tts_values[att - 1] = sift_col_values_datum(def, fa->atttypid, fa->attlen, fa->attbyval,
																	 vals, p->context->ecxt_per_tuple_memory);
			}
		}
		else
			p->slot->tts_values[att - 1] = (Datum) 0;
	} ExecStoreVirtualTuple(p->slot);
	(*out_u0) = ExecQual(p->qual, p->context);
	finished :;)
PG_LEAF(SiftStatus sift_pdl_pg_pdl_bad_pred_walk(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error),
		*out_u0 = u0;
		bool req = (*out_u0) != 0;
		(*out_u0) = !pdl_bad_pred_walk(p0, &req);)
PG_LEAF(SiftStatus sift_pdl_pg_col_meta_lock(void *p0, void *p1, void *p2, void **out_p3, SiftErrBuf *error),
		Buffer buf = sift_col_meta_lock(p0, SIFT_BUF_LOCK_EXCLUSIVE);
		*(FullTransactionId *) p2 = ReadNextFullTransactionId();
		*(SiftXlog *) p1 = sift_xlog_start(p0);
		(*out_p3) = sift_xlog_register(p1, buf, 0);)
PG_LEAF(SiftStatus sift_pdl_pg_inspect_maintain_table_acl(void *p0, uint64 u0, SiftErrBuf *error),
		sift_inspect_maintain_table_acl(p0);
		sift_refuse_partitioned_index(get_rel_relkind((Oid) u0) == RELKIND_PARTITIONED_INDEX,
									  get_rel_name((Oid) u0));)
PG_LEAF(SiftStatus sift_pdl_pg_inspect_require_ready(void *p0, void *p1, void *p2, void *p3, uint64 u0,
													 SiftErrBuf *error),
		SiftErrCtx err;
		void *ctx[2] = {p1, p2};
		sift_inspect_require_ready(p2);
		sift_errctx_push_diagnostic(&err, (Oid) u0);
		if (sift_check_step(p0, SIFT_CHECK_WHOLE, pdl_check_fsm_cb, p2) &&
			sift_check_step(p0, SIFT_CHECK_WHOLE, (void (*)(void *)) p3, ctx))(void)
			sift_check_step(p0, SIFT_CHECK_WHOLE, pdl_check_blocks_cb, p2);
		sift_errctx_pop(&err);)
PG_LEAF(SiftStatus sift_pdl_pg_agg_arms_noted(void *p0, void *p1, uint64 u0, SiftErrBuf *error), if (sift_agg_arms_noted()) { Relation	idx = p0;
	SiftRefusalCandidate c = {.indexoid = RelationGetRelid(idx), .amoid = idx->rd_rel->relam, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};
	sift_agg_arm_candidate_refused(p1, &c, (AggRefusal) u0, RelationGetRelationName(idx), false); })
PG_LEAF(
	SiftStatus sift_pdl_pg_status_row(void *p0, void *p1, void *p2, void *p3, uint64 u0, SiftErrBuf *error),
	StatusRow *row = p0;
	const SiftColMetaPageData *meta = p1;
	const int64 *v = p2;
	const char *const *st = p3;
	uint64 fl = u0;
	put(row, ST_FORMAT_MAJOR, Int16GetDatum(meta->common.format_major));
	put(row, ST_FORMAT_MINOR, Int16GetDatum(meta->common.format_minor));
	if (st[0])
		put_text(row, ST_FORMAT_NOTE, st[0]);
		if (st[1])
			row->derived_lag = st[1];
	put_text(row, ST_STATE, st[2]);
	if (st[3])
		put_text(row, ST_MAINT_DUE, st[3]);
	put_i64(row, ST_LIVE_ROWS, v[0]);
	put_ratio(row, ST_B_PER_ROW, v[1], v[0]);
	put_percent(row, ST_UTIL_PCT, v[1] - v[2] - ((fl & 1) ? v[3] : 0), v[1]);
	put_i64(row, ST_DATA_BYTES, v[4]);
	put_i64(row, ST_META_BYTES, Max(0, v[1] - v[4] - v[2] - v[3]));
	put_i64(row, ST_FREE_BYTES, v[2]);
	put_i64(row, ST_REUSABLE_BYTES, v[5]);
	if (fl & 1)
		put_i64(row, ST_SLACK_BYTES, v[3]);
	put_i64(row, ST_DIRTY_ROWS, (fl & 2) ? v[6] : 0);
	put_i64(row, ST_DEAD_ROWS, 0);
	if (fl & 2) put_i64(row, ST_DIRTY_GRANULES, v[7]); if (fl & 4) {
		put(row, ST_SCOPES, Int16GetDatum((int16) v[8]));
		put(row, ST_STALE_SCOPES, Int16GetDatum((int16) v[9]));
	} put_i64(row, ST_STRUCT_PENDING_BLOCKS, v[10]);
	put_bool(row, ST_MAINT_RUNNING, (fl & 8) != 0);
	put_i32(row, ST_MAINT_FAILURES, meta->failures_consec);
	put_ts(row, ST_LAST_MAINT_AT, meta->maint_ok_at);
	put_ts(row, ST_LAST_SHRINK_AT, meta->last_shrink_at);
	if (st[4]) put_text(row, ST_SHRINK_BLOCKED_BY, st[4]);)
PG_LEAF(SiftStatus sift_pdl_pg_tail_move_crash(uint64 u0, SiftErrBuf *error), SIFT_CRASH_POINT_IF(u0 != 0, f2_derived_tail_move_post_p1_pre_p2);)
PG_LEAF(SiftStatus sift_pdl_pg_crash_point(SiftErrBuf *error), SIFT_CRASH_POINT(f2_derived_tail_move_post_p2);)
PG_LEAF(SiftStatus sift_pdl_pg_ledger_crash(uint64 u0, SiftErrBuf *error), SIFT_CRASH_POINT_IF(u0 != 0, f2_proj_refresh_post_p1_pre_p2);)
SiftStatus sift_pdl_pg_test_phase_wait(uint64 u0, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
	#ifdef SIFT_TESTING
	sift_test_phase_wait_id((SiftTestPhase) u0);
	#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pdl_pg_get_current_timestamp(void *p0, int64 *out_i2, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
	#ifdef SIFT_TESTING
		if (p0) {
			((PdlRefreshIoSnap *) p0)->io = pgBufferUsage;
			((PdlRefreshIoSnap *) p0)->wal = pgWalUsage;
		}
#endif
	(*out_i2) = GetCurrentTimestamp();
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pdl_pg_elog(void *p0, uint64 u0, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
	#ifdef SIFT_TESTING
	if (u0 && p0) { const PdlRefreshIoSnap *io = p0;
		elog(DEBUG1,
			 "sift preagg io: hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirty=" INT64_FORMAT
			 " writes=" INT64_FORMAT " wal=" UINT64_FORMAT " temp_in=" INT64_FORMAT " temp_out=" INT64_FORMAT,
			 pgBufferUsage.shared_blks_hit - io->io.shared_blks_hit,
			 pgBufferUsage.shared_blks_read - io->io.shared_blks_read,
			 pgBufferUsage.shared_blks_dirtied - io->io.shared_blks_dirtied,
			 pgBufferUsage.shared_blks_written - io->io.shared_blks_written,
			 pgWalUsage.wal_bytes - io->wal.wal_bytes, pgBufferUsage.temp_blks_read - io->io.temp_blks_read,
			 pgBufferUsage.temp_blks_written - io->io.temp_blks_written);
	}
	#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
PG_LEAF(SiftStatus sift_pdl_pg_api_shrink_blocked_by(void *p0, uint64 u0, uint64 u2, uint64 u3, void **out_p1,
													 uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error),
		*out_u2 = u2;
		(*out_p1) = (void *) sift_api_shrink_blocked_by(sift_fsm_shrink_block(p0, (Oid) u0));
		(*out_u1) = sift_f2_maintenance_busy(p0);
		(*out_u2) = sift_fsm_tail_blocks_fast(p0, (BlockNumber) (*out_u2), (BlockNumber) u3);)
PG_LEAF(SiftStatus sift_pdl_pg_psprintf(void *p0, uint64 u0, uint64 u1, void **out_p1, SiftErrBuf *error), ErrorData  *e = p0;
	(*out_p1) = psprintf("Format %u.%u derived index (unreadable ledger: %s: %s)", (unsigned) u0, (unsigned) u1, unpack_sql_state(e->sqlerrcode), e->detail && e->detail[0] ? e->detail : e->message);)
PG_LEAF(
	SiftStatus sift_pdl_pg_buf_file_create_file_set(void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u0,
													uint64 u1, uint64 u2, SiftErrBuf *error),
	SharedFileSet *files = p0;
	{
		BufFile *f = BufFileCreateFileSet(&files->fs, p1);
		BufFileWrite(f, p2, (size_t) u0);
		if (p3)
			BufFileWrite(f, p3, (size_t) u1);
		if (p4 && u2 > 0)
			BufFileWrite(f, p4, (size_t) u2);
		BufFileExportFileSet(f);
		BufFileClose(f);
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_read_range(void *p0, void *p1, uint64 u0, void **out_p2, SiftErrBuf *error),
	SharedFileSet *files = p0;
	{
		BufFile *f = BufFileOpenFileSet(&files->fs, p1, O_RDONLY, false);
		void *buf = palloc((size_t) u0);
		BufFileReadExact(f, buf, (size_t) u0);
		BufFileClose(f);
		(*out_p2) = buf;
	})
SiftStatus sift_pdl_pg_read_links(void *p0, void *p1, int64 *out_i2, void **out_p2, uint64 *out_u0, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
		SharedFileSet *files = p0;
		{
			BufFile *f = BufFileOpenFileSet(&files->fs, p1, O_RDONLY, false);
			uint64 rows = 0;
			int n = 0;
			void *recs = NULL;
#ifdef SIFT_TESTING
	sift_f2_build_add_derived_temp(BufFileSize(f));
	#endif
	BufFileReadExact(f, &rows, sizeof(rows));
	BufFileReadExact(f, &n, sizeof(n));
	if (n > 0) {
		recs = palloc((Size) n * sizeof(SiftDerivedRecord));
		BufFileReadExact(f, recs, (Size) n * sizeof(SiftDerivedRecord));
	}
	BufFileClose(f);
	(*out_u0) = rows;
	(*out_i2) = n;
	(*out_p2) = recs;
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
PG_LEAF(SiftStatus sift_pdl_pg_shared_file_set_init(void *p0, void *p1, SiftErrBuf *error),
		SharedFileSet *files = p0;
		SharedFileSetInit(files, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_shared_file_set_attach(void *p0, void *p1, SiftErrBuf *error),
		SharedFileSet *files = p0;
		SharedFileSetAttach(files, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_par_enter(uint64 u0, void **out, SiftErrBuf *error), *out = sift_par_enter(u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_setup(int64 i2, void *p0, void *p1, void *p2, uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_par_setup(p0, p1, (int) i2, (Size) u0, (Size) u1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_par_launch(int64 i2, void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_par_launch(p0, p1, p2, (int) i2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_par_wait(void *p0, SiftErrBuf *error), sift_par_wait(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_end(void *p0, SiftErrBuf *error), sift_par_end(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_worker_begin(void *p0, void *p1, SiftErrBuf *error), sift_par_worker_begin(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_par_worker_end(void *p0, SiftErrBuf *error), sift_par_worker_end(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_init(void *p0, SiftErrBuf *error), sift_par_barrier_init(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_join(void *p0, void *p1, void *p2, SiftErrBuf *error), sift_par_barrier_join(p0, p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_await(int64 i2, void *p0, SiftErrBuf *error), sift_par_barrier_await(p0, (int) i2, PG_WAIT_EXTENSION);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_arrive(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_par_barrier_arrive(p0, PG_WAIT_EXTENSION);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_lead(void *p0, SiftErrBuf *error), sift_par_barrier_lead(p0, PG_WAIT_EXTENSION);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_finish(void *p0, SiftErrBuf *error), sift_par_barrier_finish(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_par_barrier_leave(void *p0, SiftErrBuf *error), sift_par_barrier_leave(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_spool_arena_init(void *p0, uint64 u0, SiftErrBuf *error), sift_spool_arena_init(p0, (Size) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_spool_shared(void *p0, void *p1, void *p3, void **out, SiftErrBuf *error), *out = sift_spool_shared(p0, &((SharedFileSet *) p1)->fs, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_spool_open(void *p0, void *p1, void *p3, void *p4, void **out, SiftErrBuf *error), *out = sift_spool_open(p0, &((SharedFileSet *) p1)->fs, p3, *(const SiftSpoolRef *) p4);)
PG_LEAF(SiftStatus sift_pdl_pg_spool_delete(void *p0, void *p1, void *p3, void *p4, SiftErrBuf *error), sift_spool_delete(p0, &((SharedFileSet *) p1)->fs, p3, *(const SiftSpoolRef *) p4);)
PG_LEAF(SiftStatus sift_pdl_pg_struct_read_begin(void *p0, void *p1, SiftErrBuf *error), sift_struct_read_begin(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_struct_read_end(void *p0, SiftErrBuf *error), sift_struct_read_end(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_manifest_walk_open(void *p0, void *p1, SiftErrBuf *error), *(SiftManifestWalk *) p1 = sift_manifest_walk_open(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_manifest_walk_close(void *p0, SiftErrBuf *error), sift_manifest_walk_close(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_fsm_note_orphans(void *p0, SiftErrBuf *error), sift_fsm_note_orphans(&((Relation) p0)->rd_locator);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_gate(SiftErrBuf *error), if (!InterruptHoldoffCount) SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);)
PG_LEAF(SiftStatus sift_pdl_pg_mem_init_sub(void *p0, void *p1, void *p2, uint64 u0, uint64 u1, SiftErrBuf *error), sift_mem_init_sub(p0, p1, p2, u0 != 0, (Size) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_mem_end(void *p0, SiftErrBuf *error), sift_mem_end(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_spool_arena_size(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_spool_arena_size((Size) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_buffer_is_valid(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = BufferIsValid(sift_struct_read_meta(p0));)
PG_LEAF(SiftStatus sift_pdl_pg_list_make1_oid(uint64 u0, void **out, SiftErrBuf *error), *out = list_make1_oid((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_list_make2_oid(uint64 u0, uint64 u1, void **out, SiftErrBuf *error), *out = list_make2_oid((Oid) u0, (Oid) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_lappend(void *p0, void *p1, void **out, SiftErrBuf *error), *out = lappend(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_list_concat(void *p0, void *p1, void **out, SiftErrBuf *error), *out = list_concat(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_list_free(void *p0, SiftErrBuf *error), list_free(p0);)
uint64 sift_pdl_pg_list_member_oid(void *p0, uint64 u0) { return list_member_oid(p0, (Oid) u0); }
PG_LEAF(SiftStatus sift_pdl_pg_bms_add_member(int64 i2, void *p0, void **out, SiftErrBuf *error), *out = bms_add_member(p0, (int) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_bms_free(void *p0, SiftErrBuf *error), bms_free(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_palloc0(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0;
		(*out_u0) = (uintptr_t) (u1 ? palloc0((Size) (*out_u0)) : palloc((Size) (*out_u0)));)
PG_LEAF(SiftStatus sift_pdl_pg_repalloc(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0;
		(*out_u0) = (uintptr_t) (p0 ? repalloc(p0, (Size) (*out_u0)) : palloc((Size) (*out_u0)));)
PG_LEAF(SiftStatus sift_pdl_pg_pfree(void *p0, SiftErrBuf *error), pfree(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_pstrdup(void *p0, char **out, SiftErrBuf *error), *out = pstrdup(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_memory_context_alloc_zero(void *p0, uint64 u0, void **out, SiftErrBuf *error), *out = MemoryContextAllocZero(p0, (Size) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_mem_allocset_exact_create(void *p0, void *p1, uint64 u0, void **out, SiftErrBuf *error), *out = (u0 ? sift_mem_allocset_exact_create(p0, p1) : sift_mem_allocset_create(p0, p1));)
uint64 sift_pdl_pg_memory_context_switch_to(void *p0) { return (uintptr_t) MemoryContextSwitchTo(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_memory_context_reset(void *p0, SiftErrBuf *error), MemoryContextReset(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_memory_context_delete(void *p0, SiftErrBuf *error), MemoryContextDelete(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_memory_context_register_reset_callback(void *p0, void *p1, SiftErrBuf *error), MemoryContextRegisterResetCallback(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_list_append_unique_oid(void *p0, uint64 u0, void **out, SiftErrBuf *error), *out = list_append_unique_oid(p0, (Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_uncommitted_guard_init(void *p0, void *p1, SiftErrBuf *error), sift_uncommitted_guard_init(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_uncommitted_guard_disarm(void *p0, SiftErrBuf *error), sift_uncommitted_guard_disarm(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_uncommitted_guard_rethrow(void *p0, uint64 u0, SiftErrBuf *error), sift_uncommitted_guard_rethrow(p0, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_uncommitted_guard_finish(void *p0, uint64 u0, SiftErrBuf *error), sift_uncommitted_guard_finish(p0, u0 != 0);)
#ifdef SIFT_TESTING
PG_LEAF(SiftStatus sift_pdl_pg_palloc_object(void *p0, void *p1, SiftErrBuf *error), {
	MemoryContextCallback *cb = palloc_object(MemoryContextCallback);
	*cb = (MemoryContextCallback){.func = pdl_retired_reset_cb, .arg = p1};
	MemoryContextRegisterResetCallback(p0, cb);
})
PG_LEAF(SiftStatus sift_pdl_pg_result_row(void *p0, void *p1, void *p2, uint64 *out_u0, SiftErrBuf *error),
		FunctionCallInfo fc = p0;
		(*out_u0) = sift_result_row(fc, p1, p2);)
PG_LEAF(
	SiftStatus sift_pdl_pg_tuple_result(void *p0, void *p1, void *p2, uint64 *out_u0, SiftErrBuf *error),
	FunctionCallInfo fc = p0;
	{
		TupleDesc td;
		SIFT_INVARIANT(get_call_result_type(fc, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
		(*out_u0) = HeapTupleGetDatum(heap_form_tuple(td, p1, p2));
	})
PG_LEAF(SiftStatus sift_pdl_pg_f2t_open_index(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0;
		FunctionCallInfo fc = p0;
		(*out_u0) = (uintptr_t) f2t_open_index(fc, (LOCKMODE) (*out_u0));)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_open_col_index(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error),
		*out_u0 = u0;
		FunctionCallInfo fc = p0;
		(*out_u0) = (uintptr_t) f2t_open_col_index(fc, (LOCKMODE) (*out_u0));)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_srf_begin(void *p0, uint64 *out_u0, SiftErrBuf *error), FunctionCallInfo fc = p0;
		(*out_u0) = (uintptr_t) f2t_srf_begin(fc);)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_srf_put(void *p0, void *p1, void *p2, SiftErrBuf *error), f2t_srf_put(p0, p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_record_result(void *p0, void *p1, void *p2, uint64 *out_u0, SiftErrBuf *error),
		FunctionCallInfo fc = p0;
		(*out_u0) = f2t_record_result(fc, p1, p2);)
PG_LEAF(
	SiftStatus sift_pdl_pg_f2t_find_parts(int64 i1, int64 i2, void *p0, void *p1, void *p2, int64 *out_i3,
										  void **out_p3, SiftErrBuf *error),
	FunctionCallInfo fc = p0;
	{
		int n = 0;
		(*out_p3) = f2t_find_parts(p1, fc, (int) i1, (int) i2, &n, p2);
		(*out_i3) = n;
	})
PG_LEAF(SiftStatus sift_pdl_pg_f2t_find_gen(int64 i1, void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uintptr_t) f2t_find_gen(p0, (int) i1, u0);)
PG_LEAF(
	SiftStatus sift_pdl_pg_f2t_compact_gens(void *p0, void *p1, int64 *out_i1, void **out_p2, SiftErrBuf *error),
	FunctionCallInfo fc = p0;
	{
		int ng = 0;
		(*out_p2) = f2t_compact_gens(p1, fc, &ng);
		(*out_i1) = ng;
	})
PG_LEAF(SiftStatus sift_pdl_pg_f2t_spec(void *p0, void *p1, uint64 u0, uint64 u1, SiftErrBuf *error), *(SiftPartSpec *) p1 = u0 ? sift_f2_rel((Relation) p0)->spec : f2t_spec(u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_arg_bound(int64 i1, void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error),
		FunctionCallInfo fc = p0;
		(*out_u0) = (uintptr_t) f2t_arg_bound(fc, (int) i1, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_check_compact_locks(void *p0, uint64 u0, SiftErrBuf *error), f2t_check_compact_locks(p0, (uint64) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2t_require_nonnull(int64 i1, void *p0, void *p1, SiftErrBuf *error),
		FunctionCallInfo fc = p0;
		f2t_require_nonnull(fc, (int) i1, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_test_for_each_part(void *p0, void *p1, void *p2, SiftErrBuf *error), sift_test_for_each_part(p0, p1 ? (SiftDerivedPartFn) p1 : sift_rs_pdl_test_list_visit_desc, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_construct_array_builtin(int64 i1, void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = PointerGetDatum(construct_array_builtin(p0, (int) i1, (Oid) u0));)
PG_LEAF(SiftStatus sift_pdl_pg_test_text(int64 i1, void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = PointerGetDatum(i1 >= 0 ? cstring_to_text_with_len(p0, (int) i1) : cstring_to_text(p0));)
PG_LEAF(SiftStatus sift_pdl_pg_text_to_cstring(uint64 u0, const char **out, SiftErrBuf *error), *out = text_to_cstring(DatumGetTextPP((Datum) u0));)
PG_LEAF(SiftStatus sift_pdl_pg_palloc(void *p0, uint64 u0, uint64 *out_u1, SiftErrBuf *error), {
	bytea *b = palloc(VARHDRSZ + (Size) u0);
	SET_VARSIZE(b, VARHDRSZ + (Size) u0);
	memcpy(VARDATA(b), p0, (Size) u0);
	(*out_u1) = PointerGetDatum(b);
})
PG_LEAF(SiftStatus sift_pdl_pg_compact_candidates(int64 i1, void *p0, int64 *out_i2, void **out_p1,
												  SiftErrBuf *error),
		{
			int nc = 0;
			(*out_p1) = sift_compact_candidates(p0, (int) i1, &nc);
			(*out_i2) = nc;
		})
PG_LEAF(SiftStatus sift_pdl_pg_compact_hot_cut(int64 i1, void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1, uint64 u2, uint64 u3, uint64 *out_u0, SiftErrBuf *error), { Relation	rel = p0;
	SiftCompactCut cut = u2 ? SIFT_COMPACT_HOT_CUT(sift_f2_hot_cut(sift_f2_rel(rel))) : u1 ? sift_f2_rel_cut(sift_f2_rel(rel)) : SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
	(*out_u0) = sift_partition_compact_opts(rel, u3, p1, p2, (int) i1, p3, cut, sift_horizon(rel), SIFT_COMPACT_TRY_JOIN, false, false, false, p4); })
PG_LEAF(SiftStatus sift_pdl_pg_compact_test_delete_aborted(int64 i1, void *p0, void *p1, uint64 u0, uint64 u1, SiftErrBuf *error), sift_compact_test_delete_aborted(p0, u0, p1, u1, &sift_f2_rel((Relation) p0)->spec, (int) i1);)
PG_LEAF(SiftStatus sift_pdl_pg_test_index(int64 i1, void *p0, void *p1, int64 *out_i2, void **out_p2,
										  SiftErrBuf *error),
		{
			Relation rel = p0;
			SiftCompactCut cut = (sift_col_is_index(rel) && sift_col_format_major(rel) == SIFT_FORMAT2_MAJOR)
									 ? sift_f2_rel_cut(sift_f2_rel(rel))
									 : SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
			int ng = 0;
			(*out_p2) = sift_compact_plan_cut(p1, (int) i1, (uint64) sift_mem_maint_kb() * 1024 / 4, &cut, &ng);
			(*out_i2) = ng;
		})
PG_LEAF(SiftStatus sift_pdl_pg_qset_add(void *p0, SiftErrBuf *error), sift_qset_add(&((Relation) p0)->rd_locator);)
PG_LEAF(SiftStatus sift_pdl_pg_f4_datum_wide(uint64 u0, uint64 u1, uint64 u2, uint64 *out_u3, SiftErrBuf *error), {
	double da, db, dr;
	memcpy(&da, &u0, 8);
	memcpy(&db, &u1, 8);
	dr = u2 ? sift_f4_datum_wide(DirectFunctionCall2(float4pl, sift_f4_datum(da), sift_f4_datum(db))) : DatumGetFloat8(DirectFunctionCall2(float8pl, Float8GetDatum(da), Float8GetDatum(db)));
	memcpy(&(*out_u3), &dr, 8);
})
PG_LEAF(SiftStatus sift_pdl_pg_test_spec(int64 i1, void *p0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error), {
	Relation rel = p0;
	SiftPartSpec sp = f2t_spec(false);
	SiftRowBuf *rb;
	SiftColIn cols[F2_NCOLS];
	SiftRows r;
	SiftPartDesc d;
	uint32 gen;
	sp.time_col = 1;
	rb = sift_rowbuf_new(&sp);
	for (int i = 0; i < (int) i1; i++) {
		SiftCell c[F2_NCOLS] = {{0}};
		uint8 key[SIFT_BOUND_BYTES];
		c[0].i = i;
		c[1] = (SiftCell){.s = "", .slen = 0};
		f2t_key(i, key);
		sift_rowbuf_add(rb, f2t_tid(0, i), FrozenTransactionId, 0, 0, key, c, NULL);
	}
	sift_rowbuf_sort(rb, &sp);
	r = sift_rowbuf_rows(rb, cols, &sp);
	gen = (uint32) sift_manifest_new_gen(rel, 1);
	d = sift_part_write_rows(rel, 1, gen, 1, SIFT_TIER_WARM_L1, &r);
	(*out_u0) = d.header_blk;
	(*out_u1) = gen;
})
#endif

#ifdef SIFT_TESTING
uint64 sift_pdl_dependency_stats(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p0;
	o[0] = pdl_deps_scans;
	o[1] = pdl_deps_hits;
	if (p1)
		pdl_deps_scans = pdl_deps_hits = 0;
	return 0;
}
uint64 sift_pdl_dependency_hit(void) {
	pdl_deps_hits++;
	return 0;
}
uint64 sift_pdl_dependency_scan(void) {
	pdl_deps_scans++;
	return 0;
}
uint64 sift_pdl_note_reads(uintptr_t p0, uintptr_t p1) { pdl_pages_read += (uint64) p0;
	pdl_records_read += (uint64) p1;
	return 0;
}
uint64 sift_pdl_read_stats(const void *p0) {
	uint64 *o = (uint64 *) p0;
	o[0] = pdl_pages_read;
	o[1] = pdl_records_read;
	pdl_pages_read = pdl_records_read = 0;
	return 0;
}
uint64 sift_pdl_cancel(void) { QueryCancelPending = true;
	InterruptPending = true;
	return 0;
}
uint32 sift_pdl_entity_batches(void) { return sift_test_derived_entity_batches; }
uint64 sift_pdl_note_batches(uintptr_t p0) {
	sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, (int) p0);
	return 0;
}
uint64 sift_pdl_arguments(const void *p0, const void *p1) { const FunctionCallInfo fc = (const FunctionCallInfo) p0;
		uint64	   *out = (uint64 *) p1;

		out[0] = fc->nargs;
		for (int k = 0; k < Min(fc->nargs, 8); k++) {
			out[1 + k] = fc->args[k].isnull ? 0 : fc->args[k].value;
			out[9 + k] = fc->args[k].isnull;
		} return 0; }
uint64 sift_pdl_reset_loads(void) {
	sift_test_granule_dir_loads = 0;
	return 0;
}
int32 sift_pdl_date_month(uintptr_t p0) { return sift_pag_date_month((int32) (int64) p0); }
int32 sift_pdl_first_key(const void *p0) { return sift_f2_rel((Relation) p0)->key_cols[0]; }
uint64 sift_pdl_compact_globals(const void *p0) {
	uint64 *o = (uint64 *) p0;
	memcpy(o,
		   (uint64[5]){(uintptr_t) &sift_compact_dict_remap, (uintptr_t) &sift_compact_fold,
					   (uintptr_t) &sift_test_compact_delete, (uintptr_t) &sift_test_compact_delete_xid,
					   (uintptr_t) &sift_vacuum_parallel_workers},
		   40);
	return 0;
}
uint64 * sift_pdl_request_keys(void) { return &sift_derived_request_keys; }
#endif

extern bool sift_rs_tier_sql_clear_policy(Oid relid);
extern void sift_rs_tier_sql_status(ReturnSetInfo *rsi);

void sift_f2c_par_read_wide(SharedFileSet *fs, uint32 share, uint32 n, SiftExtent *dst)
{
	char name[MAXPGPATH];
	BufFile *f;
	snprintf(name, MAXPGPATH, "sift_compact_wide.%u", share);
	f = BufFileOpenFileSet(&fs->fs, name, O_RDONLY, false);
	BufFileReadExact(f, dst, (Size) n * sizeof(SiftExtent));
	BufFileClose(f);
}
void sift_f2c_par_dsm_fail(const char *tag) {
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, tag) != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: parallel compaction injected failure (%s)", tag))); /* check-errors: allow */
#endif
}
void sift_f2v_par_leader_ptrs(SiftParLeader *ldr, void **sh, void **pt) {
	*sh = ldr->shared;
	*pt = ldr->parts;
}
uint64 sift_f2c_derived_part_preagg_off(const SiftDerivedListPart *part) { return part->hdr.preagg_off; }
uint16 sift_f2c_derived_view_nout(const SiftDerivedListBuildView *view) { return view->header.n_out; }
void sift_f2c_derived_cubes_fields(const SiftPreaggPart *part, const void **c, const void **sk, int *nc) {
	*c = part->cube;
	*sk = part->sketches;
	*nc = part->hdr.ncubes;
}
void *sift_f2c_hyb_derived_preagg(const SiftDerivedListPart *part) { return part->preagg; }
void sift_f2c_hyb_copy_preagg_plan(SiftPreaggPlan *pa, const SiftPreaggPart *pp0, const SiftPreaggDecl *decl, int nc, bool extrema)
{
	pa->ncubes = pp0->hdr.ncubes;
	pa->ncols = nc;
	pa->extrema_counts = extrema;
	for (int k = 0; k < pp0->hdr.ncubes; k++) {
		pa->cube[k] = pp0->cube[k];
		memcpy(pa->sketches[k], pp0->sketches[k], sizeof(pp0->sketches[k]));
		if (sift_preagg_cube_declared(decl, &pp0->cube[k]))
			pa->exempt |= UINT64_C(1) << k;
	}
}
Oid sift_f2c_preagg_am(void) { return sift_catalog()->preagg_am; }
Relation sift_f2c_preagg_heap(Relation rel) { return rel->rd_index ? table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock) : rel; }
Oid sift_f2c_index_am(Oid oid) { return sift_relid_relam(oid); }
bool sift_f2c_needs_dicts(Relation idx)
{
	bool needs = false;
	if (idx->rd_options != NULL) {
		const SiftPreaggIndexOptions *o = (const SiftPreaggIndexOptions *) idx->rd_options;
		needs = o->measures != 0 || o->sketches != 0 || o->unnest != 0 || o->dims != 0 || o->list_lookup != 0 || o->element_enum != 0;
	}
	for (int i = 0; !needs && i < idx->rd_att->natts; i++)
		if (!TupleDescAttr(idx->rd_att, i)->attbyval || idx->rd_index->indkey.values[i] <= 0)
			needs = true;
	return needs;
}
bool sift_f2v_vm_bounds(Relation h, BlockNumber *nb, BlockNumber *nvm) {
	if (h->rd_rel->relam != HEAP_TABLE_AM_OID) {
		*nb = *nvm = 0;
		return false;
	}
	*nb = RelationGetNumberOfBlocks(h);
	*nvm = smgrexists(RelationGetSmgr(h), VISIBILITYMAP_FORKNUM) ? smgrnblocks(RelationGetSmgr(h), VISIBILITYMAP_FORKNUM) : 0;
	return true;
}
void sift_f2v_stat_add(int stat, int64 delta) { sift_stat_add((SiftStat) stat, delta); }
void sift_f2v_report_vacuum(Relation rel, uint64 live, uint64 dead) { sift_pgstat_report_vacuum(rel, live, dead, GetCurrentTimestamp()); }
void sift_f2v_drop_dsm_wide_fail(void) {
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "wide_extents") != NULL)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: the wide values of a part cannot be read (wide_extents)"))); /* check-errors: allow */
#endif
}
int sift_f2v_req_check(Relation r, int kind) {
	if (!sift_maint_options(r)->enabled)
		return 0;
	if (r->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker())
		return -1;
	if (kind != SIFT_MK_TAIL_SHRINK ||
		(r->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(r->rd_rel->relam)))
		return 1;
	return (sift_col_meta_read(r).common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0;
}
int sift_f2v_index_delta_fold(int mode) {
	int fold = mode != SIFT_COMPACT_FOREGROUND ? 0 : 1;
	if (fold == 1 && ActivePortal != NULL && ActivePortal->commandTag == CMDTAG_VACUUM) {
		List *options = castNode(VacuumStmt, linitial_node(PlannedStmt, ActivePortal->stmts)->utilityStmt)->options;
		SIFT_LINEAR_WALK(walk, list_length(options));
		foreach_node(DefElem, opt, options)
		{
			SIFT_WALK_STEP(walk);
			if (strcmp(opt->defname, "freeze") == 0 && defGetBoolean(opt))
				fold = 2;
		}
	}
	return fold;
}
void sift_f2v_limits_cd_fold(uint32 *mp, uint64 *fb, uint32 *lm) {
	*mp = (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES);
	*fb = sift_limit(col_delta_fold_budget, SIFT_COL_DELTA_HIGH_FOLD_BUDGET);
	*lm = (uint32) sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX);
}
void sift_f2v_maint_ring_swap(bool open, BufferAccessStrategy *saved) {
	if (open) {
		*saved = sift_maint_ring;
		sift_maint_ring_open();
	}
	else
		sift_maint_ring = (BufferAccessStrategy) (*saved);
}
void sift_f2v_policy_index(Relation rel, int *l0, double *sc) {
	*l0 = sift_col_options(rel)->compact_l0_threshold;
	*sc = sift_col_options(rel)->dead_scale_factor;
}
SiftStatus sift_vac_drop_clock_horizon(Relation rel, const SiftF2Store *store, int slot, int64 cutoff, int64 *clock, uint64 *horizon, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid typid = TupleDescAttr(RelationGetDescr(rel), store->leaf_attno[store->spec.time_cols[slot] - 1] - 1)->atttypid;
		*clock = typid == TIMESTAMPTZOID ? cutoff : DatumGetTimestamp(DirectFunctionCall1(timestamptz_timestamp, TimestampTzGetDatum(cutoff)));
		*horizon = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel)));
	); }
PG_FUNCTION_INFO_V1(sift_clear_tier_policy);
PG_FUNCTION_INFO_V1(sift_tier_status);
Datum sift_clear_tier_policy(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(sift_rs_tier_sql_clear_policy(PG_GETARG_OID(0)));
}
Datum sift_tier_status(PG_FUNCTION_ARGS)
{
	InitMaterializedSRF(fcinfo, 0);
	sift_rs_tier_sql_status((ReturnSetInfo *) fcinfo->resultinfo);
	return (Datum) 0;
}
