/*
 * host_pg/f2_pdl_pg_c.c - Thin PG C-API leaves for Derived ops/predicate/status/
 * parallel/sched plus SIFT_TESTING globals & SQL trampolines (`pdl_pg`).
 */
/* check-memory: allow-allocs leaf allocations follow PG query/build/test context lifetime */
#include "postgres.h"
#include "core/bounds.h"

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

#include "agg/refuse.h"
#include "col/f2/check_int.h"
#include "col/f2/compact/adopt.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir_int.h"
#include "col/f2/derived/rs.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/build.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/stats_test.h"
#include "core/check.h"
#include "core/crash_point.h"
#include "core/damage.h"
#include "core/errctx.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/gate.h"
#include "core/f2/inspect.h"
#include "core/f2/manifest/source.h"
#include "core/f2/progress.h"
#include "core/float4.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/page_io.h"
#include "core/parbuild.h"
#include "core/sift.h"
#include "core/spool.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/slot.h"
#ifdef SIFT_TESTING
#include "col/f2/test_int.h"
#endif

typedef struct SiftPdlArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftPdlArgs;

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

extern SiftStatus sift_pdl_leaf_c_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err);
extern uint64 sift_pdl_leaf_c_query(uint32 op, const void *p0, const void *p1, int64 i0);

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

static void pdl_check_fsm_cb(void *arg) {
	(void) sift_fsm_check(arg);
}
static void pdl_check_blocks_cb(void *arg) {
	sift_f2_check_blocks(arg);
}
static bool pdl_bad_pred_fn(Oid fn, void *arg) {
	return fn >= FirstNormalObjectId || (*(const bool *) arg && !get_func_leakproof(fn)) || func_volatile(fn) != PROVOLATILE_IMMUTABLE;
}
static bool pdl_bad_pred_walk(Node *node, void *arg) {
	return node != NULL && (check_functions_in_node(node, pdl_bad_pred_fn, arg) || expression_tree_walker(node, pdl_bad_pred_walk, arg));
}

static void leaf_c_body(uint32 op, SiftPdlArgs *a) {
	int64		s = a->i[0], m = a->i[1];

	if (op == 7) {
		if (s == 0) {
			Relation	idx = a->p[0];
			BlockNumber blk = (BlockNumber) a->u[0];
			Buffer		buf = sift_blk_read(idx, blk, SIFT_BUF_LOCK_SHARE);
			Page		pg = BufferGetPage(buf);

			if (m == 0 || m == 1) {
				memcpy(a->p[1], pg, BLCKSZ);
				UnlockReleaseBuffer(buf);
				sift_page_expect(idx, a->p[1], blk, SIFT_PT_DERIVED_LINK, a->u[1], 0);
				a->u[2] = sift_page_sum_ok(a->p[1]);
				a->u[3] = SiftPageGetUsed(a->p[1]);
				if (m == 1 && (!a->u[2] || *(const uint32 *) SiftPageGetData(a->p[1]) != SIFT_DERIVED_LINK_MAGIC))
					SIFT_CORRUPT(idx, "Block %u has an invalid derived link page checksum or magic.", blk);
			} else {
				uint16		pt = sift_page_layout_ok(pg) ? SiftPageGetOpaque(pg)->type : 0;

				a->u[2] = pt;
				a->u[3] = pt ? SiftPageGetOpaque(pg)->gen : 0;
				UnlockReleaseBuffer(buf);
			}
		} else if (s == 1) {
			if (m == 0) {
				SiftDerivedPredicate *p = a->p[2];
				List	   *quals = a->p[1];

				memset(p, 0, sizeof(*p));
				if (quals != NIL) {
					p->estate = CreateExecutorState();
					p->context = GetPerTupleExprContext(p->estate);
					p->qual = ExecPrepareQual(quals, p->estate);
					p->slot = MakeSingleTupleTableSlot(RelationGetDescr((Relation) a->p[0]), &TTSOpsVirtual);
					memset(p->slot->tts_isnull, true, RelationGetDescr((Relation) a->p[0])->natts * sizeof(bool));
					p->context->ecxt_scantuple = p->slot;
					pull_varattnos((Node *) quals, 1, &p->attrs);
				}
			} else if (m == 1) {
				const SiftF2Store *st = a->p[0];
				int			leaf = (int) a->i[2];
				const SiftColValue *val = a->p[2];
				Form_pg_attribute att = a->p[1];

				if (st->host->host_kind == SIFT_F2_HOST_TABLE) {
					SiftColDeltaPatch patch = {.vlen = (uint16) a->u[0]};

					memcpy(&patch.val, &val->v, sizeof(patch.val));
					a->u[1] = sift_f2_slot_patch_datum(st, att, st->kinds[leaf], st->scales[leaf], &patch, a->p[3]);
				} else
					a->u[1] = sift_col_values_datum(&st->schema->cols[leaf], att->atttypid, att->attlen, att->attbyval, val, a->p[3]);
			} else if (m == 2) {
				const SiftDerivedPredicate *p = a->p[0];
				const SiftDerivedBase *base = a->p[1];
				const SiftRowBuf *rows = a->p[2];
				int			r = (int) a->i[2];

				ExecClearTuple(p->slot);
				ResetExprContext(p->context);
				for (int bit = -1; (bit = bms_next_member(p->attrs, bit)) >= 0;) {
					int			att = bit + FirstLowInvalidHeapAttributeNumber, leaf = base->leaf[att];
					SiftCell	cell = sift_rowbuf_cell(rows, leaf, r);

					if (cell.tag != 0) {
						*(bool *) a->p[3] = true;
						a->u[0] = 0;
						return;
					}
					p->slot->tts_isnull[att - 1] = cell.isnull;
					if (!cell.isnull) {
						Form_pg_attribute fa = TupleDescAttr(p->slot->tts_tupleDescriptor, att - 1);
						const SiftColDef *def = &base->store->schema->cols[leaf];
						int			lanes = sift_col_def_value_lanes(def);

						if (base->store->host->host_kind == SIFT_F2_HOST_TABLE || lanes == 1)
							p->slot->tts_values[att - 1] = sift_derived_scalar_datum(base->store, fa, leaf, cell, p->context->ecxt_per_tuple_memory);
						else {
							SiftColValue vals[SIFT_COL_MAX_LANES];

							for (int l = 0; l < lanes; l++) {
								SiftCell	lc = sift_rowbuf_cell(rows, leaf + l, r);

								vals[l] = sift_derived_cell_value(&lc, base->store->kinds[leaf + l]);
							}
							p->slot->tts_values[att - 1] = sift_col_values_datum(def, fa->atttypid, fa->attlen, fa->attbyval, vals, p->context->ecxt_per_tuple_memory);
						}
					} else
						p->slot->tts_values[att - 1] = (Datum) 0;
				}
				ExecStoreVirtualTuple(p->slot);
				a->u[0] = ExecQual(p->qual, p->context);
			} else {
				bool		req = a->u[0] != 0;

				a->u[0] = !pdl_bad_pred_walk(a->p[0], &req);
			}
		} else if (s == 2) {
			Buffer		buf = sift_col_meta_lock(a->p[0], SIFT_BUF_LOCK_EXCLUSIVE);

			*(FullTransactionId *) a->p[2] = ReadNextFullTransactionId();
			*(SiftXlog *) a->p[1] = sift_xlog_start(a->p[0]);
			a->p[3] = sift_xlog_register(a->p[1], buf, 0);
		} else if (s == 3) {
			if (m == 0) {
				sift_inspect_maintain_table_acl(a->p[0]);
				sift_refuse_partitioned_index(get_rel_relkind((Oid) a->u[0]) == RELKIND_PARTITIONED_INDEX, get_rel_name((Oid) a->u[0]));
			} else if (m == 1) {
				SiftErrCtx	err;
				void	   *ctx[2] = {a->p[1], a->p[2]};

				sift_inspect_require_ready(a->p[2]);
				sift_errctx_push_diagnostic(&err, (Oid) a->u[0]);
				if (sift_check_step(a->p[0], SIFT_CHECK_WHOLE, pdl_check_fsm_cb, a->p[2]) && sift_check_step(a->p[0], SIFT_CHECK_WHOLE, (void (*) (void *)) a->p[3], ctx))
					(void) sift_check_step(a->p[0], SIFT_CHECK_WHOLE, pdl_check_blocks_cb, a->p[2]);
				sift_errctx_pop(&err);
			} else if (m == 2 && sift_agg_arms_noted()) {
				Relation	idx = a->p[0];
				SiftRefusalCandidate c = {.indexoid = RelationGetRelid(idx), .amoid = idx->rd_rel->relam, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

				sift_agg_arm_candidate_refused(a->p[1], &c, (AggRefusal) a->u[0], RelationGetRelationName(idx), false);
			} else if (m == 3) {
				StatusRow  *row = a->p[0];
				const SiftColMetaPageData *meta = a->p[1];
				const int64 *v = a->p[2];
				const char *const *st = a->p[3];
				uint64		fl = a->u[0];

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
				if (fl & 2)
					put_i64(row, ST_DIRTY_GRANULES, v[7]);
				if (fl & 4) {
					put(row, ST_SCOPES, Int16GetDatum((int16) v[8]));
					put(row, ST_STALE_SCOPES, Int16GetDatum((int16) v[9]));
				}
				put_i64(row, ST_STRUCT_PENDING_BLOCKS, v[10]);
				put_bool(row, ST_MAINT_RUNNING, (fl & 8) != 0);
				put_i32(row, ST_MAINT_FAILURES, meta->failures_consec);
				put_ts(row, ST_LAST_MAINT_AT, meta->maint_ok_at);
				put_ts(row, ST_LAST_SHRINK_AT, meta->last_shrink_at);
				if (st[4])
					put_text(row, ST_SHRINK_BLOCKED_BY, st[4]);
			}
		} else if (s == 4) {
			if (m == 0)
				SIFT_CRASH_POINT_IF(a->u[0] != 0, f2_derived_tail_move_post_p1_pre_p2);
			else if (m == 1)
				SIFT_CRASH_POINT(f2_derived_tail_move_post_p2);
			else if (m == 2)
				SIFT_CRASH_POINT_IF(a->u[0] != 0, f2_proj_refresh_post_p1_pre_p2);
			else if (m == 3) {
#ifdef SIFT_TESTING
				sift_test_phase_wait((SiftTestPhase) a->u[0]);
#endif
			} else if (m == 4) {
#ifdef SIFT_TESTING
				if (a->p[0]) {
					((PdlRefreshIoSnap *) a->p[0])->io = pgBufferUsage;
					((PdlRefreshIoSnap *) a->p[0])->wal = pgWalUsage;
				}
#endif
				a->i[2] = GetCurrentTimestamp();
			} else if (m == 5) {
#ifdef SIFT_TESTING
				if (a->u[0] && a->p[0]) {
					const PdlRefreshIoSnap *io = a->p[0];

					elog(DEBUG1, "sift preagg io: hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirty=" INT64_FORMAT " writes=" INT64_FORMAT " wal=" UINT64_FORMAT " temp_in=" INT64_FORMAT " temp_out=" INT64_FORMAT, pgBufferUsage.shared_blks_hit - io->io.shared_blks_hit, pgBufferUsage.shared_blks_read - io->io.shared_blks_read, pgBufferUsage.shared_blks_dirtied - io->io.shared_blks_dirtied, pgBufferUsage.shared_blks_written - io->io.shared_blks_written, pgWalUsage.wal_bytes - io->wal.wal_bytes, pgBufferUsage.temp_blks_read - io->io.temp_blks_read, pgBufferUsage.temp_blks_written - io->io.temp_blks_written);
				}
#endif
			} else if (m == 6) {
				a->p[1] = (void *) sift_api_shrink_blocked_by(sift_fsm_shrink_block(a->p[0], (Oid) a->u[0]));
				a->u[1] = sift_f2_maintenance_busy(a->p[0]);
				a->u[2] = sift_fsm_tail_blocks_fast(a->p[0], (BlockNumber) a->u[2], (BlockNumber) a->u[3]);
			} else {
				ErrorData  *e = a->p[0];

				a->p[1] = psprintf("Format %u.%u derived index (unreadable ledger: %s: %s)", (unsigned) a->u[0], (unsigned) a->u[1], unpack_sql_state(e->sqlerrcode), e->detail && e->detail[0] ? e->detail : e->message);
			}
		} else if (s == 5) {
			if (m == 0) {
				BufFile    *f = BufFileCreateFileSet(&((SharedFileSet *) a->p[0])->fs, a->p[1]);

				BufFileWrite(f, a->p[2], (size_t) a->u[0]);
				if (a->p[3])
					BufFileWrite(f, a->p[3], (size_t) a->u[1]);
				if (a->p[4] && a->u[2] > 0)
					BufFileWrite(f, a->p[4], (size_t) a->u[2]);
				BufFileExportFileSet(f);
				BufFileClose(f);
			} else if (m == 1) {
				BufFile    *f = BufFileOpenFileSet(&((SharedFileSet *) a->p[0])->fs, a->p[1], O_RDONLY, false);
				void	   *buf = palloc((size_t) a->u[0]);

				BufFileReadExact(f, buf, (size_t) a->u[0]);
				BufFileClose(f);
				a->p[2] = buf;
			} else if (m == 2) {
				BufFile    *f = BufFileOpenFileSet(&((SharedFileSet *) a->p[0])->fs, a->p[1], O_RDONLY, false);
				uint64		rows = 0;
				int			n = 0;
				void	   *recs = NULL;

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
				a->u[0] = rows;
				a->i[2] = n;
				a->p[2] = recs;
			} else if (m == 3)
				SharedFileSetInit(a->p[0], a->p[1]);
			else if (m == 4)
				SharedFileSetAttach(a->p[0], a->p[1]);
			else if (m == 8)
				sift_par_wait(a->p[0]);
			else if (m == 9)
				sift_par_end(a->p[0]);
			else if (m == 10)
				sift_par_worker_begin(a->p[0], a->p[1]);
			else if (m == 11)
				sift_par_worker_end(a->p[0]);
			else if (m == 12)
				sift_par_barrier_init(a->p[0]);
			else if (m == 13)
				sift_par_barrier_join(a->p[0], a->p[1], a->p[2]);
			else if (m == 14)
				sift_par_barrier_await(a->p[0], (int) a->i[2], PG_WAIT_EXTENSION);
			else if (m == 16)
				sift_par_barrier_lead(a->p[0], PG_WAIT_EXTENSION);
			else if (m == 17)
				sift_par_barrier_finish(a->p[0]);
			else if (m == 18)
				sift_par_barrier_leave(a->p[0]);
			else if (m == 19)
				sift_spool_arena_init(a->p[0], (Size) a->u[0]);
			else if (m == 22)
				sift_spool_delete(a->p[0], &((SharedFileSet *) a->p[1])->fs, a->p[3], *(const SiftSpoolRef *) a->p[4]);
			else if (m == 23)
				sift_struct_read_begin(a->p[0], a->p[1]);
			else if (m == 24)
				sift_struct_read_end(a->p[0]);
			else if (m == 25)
				*(SiftManifestWalk *) a->p[1] = sift_manifest_walk_open(a->p[0]);
			else if (m == 26)
				sift_manifest_walk_close(a->p[0]);
			else if (m == 27)
				sift_fsm_note_orphans(&((Relation) a->p[0])->rd_locator);
			else if (m == 28 && !InterruptHoldoffCount)
				SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
			else if (m == 29)
				sift_mem_init_sub(a->p[0], a->p[1], a->p[2], a->u[0] != 0, (Size) a->u[1]);
			else if (m == 30)
				sift_mem_end(a->p[0]);
			else
				a->u[0] = m == 5 ? (uintptr_t) sift_par_enter(a->u[0] != 0) : m == 6 ? sift_par_setup(a->p[0], a->p[1], (int) a->i[2], (Size) a->u[0], (Size) a->u[1], a->p[2]) : m == 7 ? sift_par_launch(a->p[0], a->p[1], a->p[2], (int) a->i[2], a->p[3]) : m == 15 ? sift_par_barrier_arrive(a->p[0], PG_WAIT_EXTENSION) : m == 20 ? (uintptr_t) sift_spool_shared(a->p[0], &((SharedFileSet *) a->p[1])->fs, a->p[3]) : m == 21 ? (uintptr_t) sift_spool_open(a->p[0], &((SharedFileSet *) a->p[1])->fs, a->p[3], *(const SiftSpoolRef *) a->p[4]) : m == 33 ? sift_spool_arena_size((Size) a->u[0]) : BufferIsValid(sift_struct_read_meta(a->p[0]));
		} else if (s == 6) {
			if (m == 5)
				list_free(a->p[0]);
			else if (m == 8)
				bms_free(a->p[0]);
			else if (m == 11)
				pfree(a->p[0]);
			else if (m == 16)
				MemoryContextReset(a->p[0]);
			else if (m == 17)
				MemoryContextDelete(a->p[0]);
			else if (m == 18)
				MemoryContextRegisterResetCallback(a->p[0], a->p[1]);
			else if (m == 20)
				sift_uncommitted_guard_init(a->p[0], a->p[1]);
			else if (m == 21)
				sift_uncommitted_guard_disarm(a->p[0]);
			else if (m == 22)
				sift_uncommitted_guard_rethrow(a->p[0], a->u[0] != 0);
			else if (m == 23)
				sift_uncommitted_guard_finish(a->p[0], a->u[0] != 0);
			else
				a->u[0] = m == 0 ? (uintptr_t) list_make1_oid((Oid) a->u[0]) : m == 1 ? (uintptr_t) list_make2_oid((Oid) a->u[0], (Oid) a->u[1]) : m == 2 ? (uintptr_t) lappend(a->p[0], a->p[1]) : m == 3 ? (uintptr_t) lappend_oid(a->p[0], (Oid) a->u[0]) : m == 4 ? (uintptr_t) list_concat(a->p[0], a->p[1]) : m == 6 ? list_member_oid(a->p[0], (Oid) a->u[0]) : m == 7 ? (uintptr_t) bms_add_member(a->p[0], (int) a->i[2]) : m == 9 ? (uintptr_t) (a->u[1] ? palloc0((Size) a->u[0]) : palloc((Size) a->u[0])) : m == 10 ? (uintptr_t) (a->p[0] ? repalloc(a->p[0], (Size) a->u[0]) : palloc((Size) a->u[0])) : m == 12 ? (uintptr_t) pstrdup(a->p[0]) : m == 13 ? (uintptr_t) MemoryContextAllocZero(a->p[0], (Size) a->u[0]) : m == 14 ? (uintptr_t) (a->u[0] ? sift_mem_allocset_exact_create(a->p[0], a->p[1]) : sift_mem_allocset_create(a->p[0], a->p[1])) : m == 15 ? (uintptr_t) MemoryContextSwitchTo(a->p[0]) : (uintptr_t) list_append_unique_oid(a->p[0], (Oid) a->u[0]);
		}
	}
#ifdef SIFT_TESTING
	else if (op == 9) {
		FunctionCallInfo fc = a->p[0];

		if (s == 0) {
			MemoryContextCallback *cb = palloc_object(MemoryContextCallback);

			*cb = (MemoryContextCallback) {.func = pdl_retired_reset_cb, .arg = a->p[1]};
			MemoryContextRegisterResetCallback(a->p[0], cb);
		} else if (s == 2) {
			TupleDesc	td;

			SIFT_INVARIANT(get_call_result_type(fc, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
			a->u[0] = HeapTupleGetDatum(heap_form_tuple(td, a->p[1], a->p[2]));
		} else if (s == 6)
			f2t_srf_put(a->p[0], a->p[1], a->p[2]);
		else if (s == 8) {
			int			n = 0;

			a->p[3] = f2t_find_parts(a->p[1], fc, (int) a->i[1], (int) a->i[2], &n, a->p[2]);
			a->i[3] = n;
		} else if (s == 10) {
			int			ng = 0;

			a->p[2] = f2t_compact_gens(a->p[1], fc, &ng);
			a->i[1] = ng;
		} else if (s == 11)
			*(SiftPartSpec *) a->p[1] = a->u[0] ? sift_f2_rel((Relation) a->p[0])->spec : f2t_spec(a->u[1] != 0);
		else if (s == 13)
			f2t_check_compact_locks(a->p[0], (uint64) a->u[0]);
		else if (s == 14)
			f2t_require_nonnull(fc, (int) a->i[1], a->p[1]);
		else if (s == 15)
			sift_test_for_each_part(a->p[0], a->p[1] ? (SiftDerivedPartFn) a->p[1] : sift_rs_pdl_test_list_visit_desc, a->p[2]);
		else if (s == 19) {
			bytea	   *b = palloc(VARHDRSZ + (Size) a->u[0]);

			SET_VARSIZE(b, VARHDRSZ + (Size) a->u[0]);
			memcpy(VARDATA(b), a->p[0], (Size) a->u[0]);
			a->u[1] = PointerGetDatum(b);
		} else if (s == 20) {
			int			nc = 0;

			a->p[1] = sift_compact_candidates(a->p[0], (int) a->i[1], &nc);
			a->i[2] = nc;
		} else if (s == 21) {
			Relation	rel = a->p[0];
			SiftCompactCut cut = a->u[2] ? SIFT_COMPACT_HOT_CUT(sift_f2_hot_cut(sift_f2_rel(rel))) : a->u[1] ? sift_f2_rel_cut(sift_f2_rel(rel)) : SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);

			a->u[0] = sift_partition_compact_opts(rel, a->u[3], a->p[1], a->p[2], (int) a->i[1], a->p[3], cut, sift_horizon(rel), SIFT_COMPACT_TRY_JOIN, false, false, false, a->p[4]);
		} else if (s == 22)
			sift_compact_test_delete_aborted(a->p[0], a->u[0], a->p[1], a->u[1], &sift_f2_rel((Relation) a->p[0])->spec, (int) a->i[1]);
		else if (s == 23) {
			Relation	rel = a->p[0];
			SiftCompactCut cut = (sift_col_is_index(rel) && sift_col_format_major(rel) == SIFT_FORMAT2_MAJOR) ? sift_f2_rel_cut(sift_f2_rel(rel)) : SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
			int			ng = 0;

			a->p[2] = sift_compact_plan_cut(a->p[1], (int) a->i[1], (uint64) sift_mem_maint_kb() * 1024 / 4, &cut, &ng);
			a->i[2] = ng;
		} else if (s == 24)
			sift_qset_add(&((Relation) a->p[0])->rd_locator);
		else if (s == 25) {
			double		da, db, dr;

			memcpy(&da, &a->u[0], 8);
			memcpy(&db, &a->u[1], 8);
			dr = a->u[2] ? sift_f4_datum_wide(DirectFunctionCall2(float4pl, sift_f4_datum(da), sift_f4_datum(db))) : DatumGetFloat8(DirectFunctionCall2(float8pl, Float8GetDatum(da), Float8GetDatum(db)));
			memcpy(&a->u[3], &dr, 8);
		} else if (s == 26) {
			Relation	rel = a->p[0];
			SiftPartSpec sp = f2t_spec(false);
			SiftRowBuf *rb;
			SiftColIn	cols[F2_NCOLS];
			SiftRows	r;
			SiftPartDesc d;
			uint32		gen;

			sp.time_col = 1;
			rb = sift_rowbuf_new(&sp);
			for (int i = 0; i < (int) a->i[1]; i++) {
				SiftCell	c[F2_NCOLS] = {{0}};
				uint8		key[SIFT_BOUND_BYTES];

				c[0].i = i;
				c[1] = (SiftCell) {.s = "", .slen = 0};
				f2t_key(i, key);
				sift_rowbuf_add(rb, f2t_tid(0, i), FrozenTransactionId, 0, 0, key, c, NULL);
			}
			sift_rowbuf_sort(rb, &sp);
			r = sift_rowbuf_rows(rb, cols, &sp);
			gen = (uint32) sift_manifest_new_gen(rel, 1);
			d = sift_part_write_rows(rel, 1, gen, 1, SIFT_TIER_WARM_L1, &r);
			a->u[0] = d.header_blk;
			a->u[1] = gen;
		} else
			a->u[0] = s == 1 ? sift_result_row(fc, a->p[1], a->p[2]) : s == 3 ? (uintptr_t) f2t_open_index(fc, (LOCKMODE) a->u[0]) : s == 4 ? (uintptr_t) f2t_open_col_index(fc, (LOCKMODE) a->u[0]) : s == 5 ? (uintptr_t) f2t_srf_begin(fc) : s == 7 ? f2t_record_result(fc, a->p[1], a->p[2]) : s == 9 ? (uintptr_t) f2t_find_gen(a->p[0], (int) a->i[1], a->u[0]) : s == 12 ? (uintptr_t) f2t_arg_bound(fc, (int) a->i[1], a->p[1]) : s == 16 ? PointerGetDatum(construct_array_builtin(a->p[0], (int) a->i[1], (Oid) a->u[0])) : s == 17 ? PointerGetDatum(a->i[1] >= 0 ? cstring_to_text_with_len(a->p[0], (int) a->i[1]) : cstring_to_text(a->p[0])) : (uintptr_t) text_to_cstring(DatumGetTextPP((Datum) a->u[0]));
	}
#endif
}

SiftStatus sift_pdl_leaf_c_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err) {
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		leaf_c_body(op, a);
	} SIFT_HOST_CATCH();
	return st;
}

uint64 sift_pdl_leaf_c_query(uint32 op pg_attribute_unused(), const void *p0, const void *p1, int64 i0) {
#ifdef SIFT_TESTING
	uint64	   *o = (uint64 *) p0;

	if (i0 == 0) {
		o[0] = pdl_deps_scans;
		o[1] = pdl_deps_hits;
		if (p1)
			pdl_deps_scans = pdl_deps_hits = 0;
	} else if (i0 == 1)
		pdl_deps_hits++;
	else if (i0 == 2)
		pdl_deps_scans++;
	else if (i0 == 3) {
		pdl_pages_read += (uint64) (uintptr_t) p0;
		pdl_records_read += (uint64) (uintptr_t) p1;
	} else if (i0 == 4) {
		o[0] = pdl_pages_read;
		o[1] = pdl_records_read;
		pdl_pages_read = pdl_records_read = 0;
	} else if (i0 == 5) {
		QueryCancelPending = true;
		InterruptPending = true;
	} else if (i0 == 7)
		sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, (int) (uintptr_t) p0);
	else if (i0 == 8) {
		const FunctionCallInfo fc = (const FunctionCallInfo) p0;
		uint64	   *out = (uint64 *) p1;

		out[0] = fc->nargs;
		for (int k = 0; k < Min(fc->nargs, 8); k++) {
			out[1 + k] = fc->args[k].isnull ? 0 : fc->args[k].value;
			out[9 + k] = fc->args[k].isnull;
		}
	} else if (i0 == 9)
		sift_test_granule_dir_loads = 0;
	else if (i0 == 13)
		memcpy(o, (uint64[5]) {(uintptr_t) &sift_compact_dict_remap, (uintptr_t) &sift_compact_fold, (uintptr_t) &sift_test_compact_delete, (uintptr_t) &sift_test_compact_delete_xid, (uintptr_t) &sift_vacuum_parallel_workers}, 40);
	else
		return i0 == 6 ? (uint64) (int64) sift_test_derived_entity_batches : i0 == 10 ? sift_test_granule_dir_loads : i0 == 11 ? (uint64) (int64) sift_pag_date_month((int32) (int64) (uintptr_t) p0) : i0 == 12 ? (uint64) (int64) sift_f2_rel((Relation) p0)->key_cols[0] : i0 == 14 ? (uintptr_t) &sift_preagg_engine_probes : (uintptr_t) &sift_derived_request_keys;
#else
	(void) p0;
	(void) p1;
	(void) i0;
#endif
	return 0;
}
