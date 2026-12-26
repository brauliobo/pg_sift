/*
 * host_pg/bm25_pg_b_maint.c - Thin PG-only leaf primitives and hooks for BM25
 * maintenance, promotion, merge steps, and parallel merge worker entry.
 */
#include "host_pg/bm25_pg_b_int.h"
#include "datatype/timestamp.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type.h"
#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "utils/builtins.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "bm25/am.h"
#include "bm25/build/int.h"
#include "bm25/doctext.h"
#include "bm25/merge/merge.h"
#include "bm25/wbuf.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/f1/lane.h"
#include "core/limits.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/maint.h"
#include "core/maint/options.h"
#include "core/maint/pacer.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/parbuild.h"
#include "core/progress.h"
#include "core/quarantine/quarantine.h"
#include "core/reads.h"
#include "core/restrict.h"
#include "core/sql/sql.h"
#include "core/subxact.h"
#include "core/worker.h"

extern void bm25_bd_imm_cb(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *s, IndexBulkDeleteResult *st);
extern void bm25_refresh_dead_cb(Relation i);
extern SiftStepResult bm25_promote_step_cb(Oid oid, TimestampTz start, bool last);
extern SiftStepResult bm25_merge_step_cb(Oid oid, TimestampTz start, bool last);

static _Thread_local SiftMemTracker pg_b_mt;
static _Thread_local SiftMemTracker pg_b_mt_inner;
static _Thread_local SiftMaintInputs pg_b_mi;

typedef struct RunStepCbCtx
{
	Relation	index;
	SiftWriteTarget *wt;
	StepFn		fn;
	const void *arg;
} RunStepCbCtx;

typedef struct FailureNoteCb
{
	const ErrorData *err;
	bool		p0_drain;
	TimestampTz next_retry;
} FailureNoteCb;

typedef struct HealCtx
{
	DocText    *dt;
	SiftInvBuf *inv;
	SiftRun   **run;
	int			n, max;
} HealCtx;

static Size
merge_budget_for_cb(int n)
{
	return sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, n, 1);
}

static void
run_step_tramp(void *arg)
{
	RunStepCbCtx *x = (RunStepCbCtx *) arg;

	x->fn(x->index, x->wt, x->arg);
}

static bool
stamp_failure_tramp(SiftMetaPageData *meta, void *arg)
{
	FailureNoteCb *fn = (FailureNoteCb *) arg;
	Bm25PgCall	c = {.p = {(void *) fn->err->message}, .i = {0, GetCurrentTimestamp(), fn->err->sqlerrcode, meta->maint_failed_at, meta->maint_requested_at}, .u = {meta->flags, meta->failures_total}, .b = {fn->p0_drain}};

	bm25_pg_b_call(46, &c);
	meta->flags = (uint32) c.u[1];
	meta->failures_total = c.u[2];
	meta->maint_failed_at = c.i[1];
	meta->maint_requested_at = c.i[2];
	meta->maint_errcode = (int32) c.i[3];
	strlcpy(meta->maint_errmsg, fn->err->message ? fn->err->message : "", sizeof(meta->maint_errmsg));
	fn->next_retry = meta->maint_requested_at + sift_maint_kind_backoff_ms(meta, fn->p0_drain) * INT64CONST(1000);
	return true;
}

static void
runlist_add(HealCtx *h, SiftRun *r)
{
	if (h->n == h->max)
		h->run = repalloc(h->run, (Size) (h->max *= 2) * sizeof(SiftRun *));
	h->run[h->n++] = r;
}

static void
inv_add_one(HealCtx *h, DocText *dt, ItemPointer tid, SiftTermFreq *t, int n, uint32 dl, int len)
{
	if (dt != NULL && len >= sift_inv_small_doc(h->inv) && !sift_inv_empty(h->inv) && !sift_inv_fits(h->inv, n, len))
		runlist_add(h, sift_inv_spill(h->inv));
	sift_inv_add(h->inv, tid, t, n, dl);
	if (dt != NULL)
		sift_analyzer_reset(dt->an);
	if (sift_inv_full(h->inv))
		runlist_add(h, sift_inv_spill(h->inv));
}

static void
heal_docs_cb(void *arg, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n)
{
	HealCtx    *h = (HealCtx *) arg;

	for (int i = 0; i < n; i++)
	{
		ItemPointerData tid;
		SiftTermFreq *terms;
		int			nt, len;
		uint32		doclen;

		CHECK_FOR_INTERRUPTS();
		sift_key_to_tid(keys[i], &tid);
		if (sift_doctext_terms(h->dt, &tid, &terms, &nt, &doclen, &len))
			inv_add_one(h, h->dt, &tid, terms, nt, doclen, len);
	}
}

static SiftInvBuf *
inv_create_for(Relation index, Size budget, MemoryContext cx, bool positions)
{
	SiftAnalyzerConfig cfg;
	SiftInvBuf *inv = sift_inv_create(budget, cx, positions);

	sift_inv_f21(inv, sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT));
	sift_analyzer_config_from_index(index, &cfg);
	if (cfg.nfields)
		sift_inv_fields(inv, cfg.nfields);
	return inv;
}


static void
warn_failure_msg(const char *kind, const char *name, Relation index, ErrorData *err)
{
	ereport(WARNING, (errcode(err->sqlerrcode), errmsg("%s index \"%s\": maintenance failed: %s", kind, name, err->message),
					  errdetail("It is retried later, after a growing delay."),
					  index ? errhint("Inspect SELECT * FROM sift.health(%s); or retry with SELECT sift.merge(%s);", quote_literal_cstr(sift_index_ident(index)), quote_literal_cstr(sift_index_ident(index))) : 0));
}

static void
record_meta_fail_pg(Relation index, const ErrorData *err)
{
	FailureNoteCb fn = {.err = err, .p0_drain = sift_maint_f1_has_sealed(index)};

	sift_meta_update(index, stamp_failure_tramp, &fn);
	if (err->sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED)
		sift_maint_schedule_f1_retry(index, fn.next_retry);
}


void
bm25_pg_b_exec_maint(int32 op, Bm25PgCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 10)
	{
		if (sub == 0)
			sift_vacuum_delay_point();
		else if (sub == 1)
		{
			SiftDirSnapshot *snap = sift_dir_read((Relation) c->p[0]);

			*c = (Bm25PgCall) {.p = {c->p[0], snap}, .f = {(double) snap->meta.k1, (double) snap->meta.b}};
		}
		else if (sub == 2)
			sift_dir_free((SiftDirSnapshot *) c->p[0]);
		else if (sub == 4)
			c->u[1] = sift_cwbuf_decoded((Relation) c->p[0], &((const SiftDirSnapshot *) c->p[1])->meta, c->u[0]);
		else if (sub == 5)
		{
			Relation	idx = (Relation) c->p[0];

			sift_cwbuf_decoded_note(idx, c->u[0], c->u[1]);
			*c = (Bm25PgCall) {.i = {0, GetCurrentTimestamp(), sift_maintenance_naptime}, .u = {0, 0, RelationGetRelid(idx)}, .b = {sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && idx->rd_rel->relpersistence != RELPERSISTENCE_TEMP}};
		}
		else if (sub == 6 && !sift_index_known_out((Relation) c->p[0]))
			sift_maint_register_worker((Relation) c->p[0], (SiftWorkerKind) c->i[1]);
	}
	else if (op == 11)
	{
		if (sub == 0)
		{
			MemoryContext cx, old;
			Relation	idx;
			bool		is_bm;

			SetCurrentStatementStartTimestamp();
			StartTransactionCommand();
			cx = sift_mem_allocset_create(CurrentMemoryContext, "sift maintenance step");
			old = MemoryContextSwitchTo(cx);
			sift_mem_init_sub(&pg_b_mt, "maint_worker_step", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
			idx = sift_try_open_index((Oid) c->u[0], RowExclusiveLock);
			is_bm = idx != NULL && idx->rd_rel->relam == sift_catalog()->am;
			*c = (Bm25PgCall) {.p = {cx, old, &pg_b_mt, idx}, .i = {0, GetCurrentTimestamp()}, .b = {is_bm && sift_maint_worker_options(idx) && ConditionalLockPage(idx, (BlockNumber) c->u[1], ExclusiveLock) && maint_lock_mode(idx, false, RowExclusiveLock), is_bm}};
		}
		else if (sub == 1)
			maint_unlock_mode((Relation) c->p[0], RowExclusiveLock);
		else if (sub == 2)
		{
			sift_worker_ok((Relation) c->p[0], (SiftJob) c->i[1], c->i[2]);
			if (c->b[0])
				sift_maint_request_worker((Relation) c->p[0], (SiftWorkerKind) c->i[3]);
		}
		else if (sub == 3)
			sift_log_maint((Relation) c->p[0], "maintenance worker finished", c->i[1], -1, -1);
		else if (sub == 4)
		{
			if (c->p[0] != NULL)
				index_close((Relation) c->p[0], RowExclusiveLock);
			sift_mem_assert_within((SiftMemTracker *) c->p[1]);
			MemoryContextSwitchTo((MemoryContext) c->p[2]);
			MemoryContextDelete((MemoryContext) c->p[3]);
			CommitTransactionCommand();
		}
		else if (sub == 5)
		{
			static ErrorContextCallback errctx;
			Oid			oid = sift_maint_worker_connect((Datum) c->u[0], &errctx);

			*c = (Bm25PgCall) {.i = {0, 0, GetCurrentTimestamp()}, .u = {0, oid}, .b = {sift_maint_stay_begin(oid, (SiftWorkerKind) c->i[1])}};
		}
		else if (sub == 6)
		{
			Relation	idx;

			SetCurrentStatementStartTimestamp();
			StartTransactionCommand();
			idx = sift_try_open_index((Oid) c->u[0], RowExclusiveLock);
			*c = (Bm25PgCall) {.p = {idx}, .b = {idx != NULL && idx->rd_rel->relam == sift_catalog()->am && sift_maint_worker_options(idx)}};
		}
		else if (sub == 7)
		{
			if (c->p[0] != NULL)
				index_close((Relation) c->p[0], RowExclusiveLock);
			CommitTransactionCommand();
		}
		else if (sub == 8)
			sift_maint_worker_stay((Oid) c->u[0], c->i[1], c->b[0] ? bm25_promote_step_cb : bm25_merge_step_cb);
	}
	else if (op == 12)
	{
		if (sub == 0)
			record_meta_fail_pg((Relation) c->p[0], (const ErrorData *) c->p[1]);
		else if (sub == 1)
		{
			bool		damaged = sift_damage_caught((ErrorData *) c->p[2]);
			Relation	idx;

			SetCurrentStatementStartTimestamp();
			StartTransactionCommand();
			idx = sift_try_open_index((Oid) c->u[0], AccessShareLock);
			if (damaged)
				ereport(WARNING, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("%s index \"%s\" is quarantined; maintenance stopped", (const char *) c->p[0], (const char *) c->p[1]), idx ? errhint("Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;", sift_index_ident(idx)) : 0));
			else
				warn_failure_msg((const char *) c->p[0], (const char *) c->p[1], idx, (ErrorData *) c->p[2]);
			if (idx != NULL)
				index_close(idx, AccessShareLock);
			CommitTransactionCommand();
			c->b[0] = damaged;
		}
		else if (sub == 2)
		{
			Relation	idx;

			SetCurrentStatementStartTimestamp();
			StartTransactionCommand();
			idx = sift_try_open_index((Oid) c->u[0], RowExclusiveLock);
			if (idx != NULL)
			{
				if (sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR)
					record_meta_fail_pg(idx, (const ErrorData *) c->p[0]);
				index_close(idx, RowExclusiveLock);
			}
			CommitTransactionCommand();
		}
		else if (sub == 3)
			FreeErrorData((ErrorData *) c->p[0]);
		else if (sub == 4)
		{
			SiftWriteTarget *wt;
			RunStepCbCtx ctx;
			ErrorData  *e;

			sift_recycle((Relation) c->p[0]);
			wt = sift_wt_begin((Relation) c->p[0], SIFT_WRITE_SHARED);
			ctx = (RunStepCbCtx) {(Relation) c->p[0], wt, (StepFn) c->p[1], c->p[2]};
			e = sift_run_in_subxact(run_step_tramp, &ctx, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL);
			if (e != NULL)
				sift_wt_abort(wt);
			*c = (Bm25PgCall) {.p = {0, 0, 0, e}, .b = {false, e != NULL && sift_subxact_must_rethrow(e), e != NULL && sift_damage_caught(e)}};
		}
		else if (sub == 5)
		{
			sift_quarantine_stopped((Relation) c->p[0], SIFT_SKIP_VACUUM);
			FreeErrorData((ErrorData *) c->p[1]);
		}
		else if (sub == 6)
			warn_failure_msg("sift", RelationGetRelationName((Relation) c->p[0]), (Relation) c->p[0], (ErrorData *) c->p[1]);
		else if (sub == 7)
			sift_subxact_rethrow((ErrorData *) c->p[0]);
	}
	else if (op == 13)
	{
		if (sub == 0)
			*c = (Bm25PgCall) {.i = {0, max_parallel_maintenance_workers}, .b = {sift_in_vacuum() || sift_xid_unassignable()}};
		else if (sub == 3)
		{
			if (c->b[0])
			{
				MemoryContext cx = c->b[1] ? AllocSetContextCreate(CurrentMemoryContext, "sift segment merge", ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create(CurrentMemoryContext, "sift segment stream merge");
				MemoryContext old = MemoryContextSwitchTo(cx);
				Size		bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);

				sift_mem_init_sub(&pg_b_mt_inner, "bm25_merge", cx, false, bud);
#ifdef SIFT_TESTING
				mem_watch_tracker(&pg_b_mt_inner);
#endif
				*c = (Bm25PgCall) {.p = {cx, old, &pg_b_mt_inner, c->b[1] ? GetAccessStrategy(BAS_BULKREAD) : NULL}, .u = {bud}};
			}
			else
			{
				sift_mem_assert_within((SiftMemTracker *) c->p[2]);
				MemoryContextSwitchTo((MemoryContext) c->p[1]);
				MemoryContextDelete((MemoryContext) c->p[0]);
				sift_mem_trim_if_free((Size) c->u[0]);
			}
		}
		else if (sub == 4)
		{
			if (c->i[1] == 0)
				c->p[3] = sift_run_from_segment((SiftSegment *) c->p[0], (const SiftScoreRef *) c->p[1], (MemoryContext) c->p[2]);
			else if (c->i[1] == 1)
				sift_runs_write((SiftRun **) c->p[2], (int) c->i[2], (SiftWriteTarget *) c->p[1], sift_store_new_gen((Relation) c->p[0]), (const SiftScoreRef *) c->p[3], (SiftSegEntry *) c->p[4]);
			else
				sift_segs_write((SiftSegment **) c->p[2], (int) c->i[2], (Size) c->u[0], (SiftWriteTarget *) c->p[1], sift_store_new_gen((Relation) c->p[0]), (const SiftScoreRef *) c->p[3], (SiftSegEntry *) c->p[4]);
		}
		else if (sub == 5)
		{
			int			nw = (int) c->i[2];
			bool		stream = false;

			c->i[3] = sift_seg_read_plan_admit((const SiftSegEntry *) c->p[0], (int) c->i[1], nw, merge_budget_for_cb, &nw, &stream);
			c->i[2] = nw;
			c->b[0] = stream;
		}
		else if (sub == 6)
		{
			MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift segment merge", ALLOCSET_SMALL_SIZES), old;

#ifdef SIFT_TESTING
			mem_watch(cx);
#endif
			old = MemoryContextSwitchTo(cx);
			c->p[1] = GetAccessStrategy(BAS_BULKREAD);
			MemoryContextSwitchTo(old);
			c->p[0] = cx;
		}
		else if (sub == 7)
#ifdef SIFT_TESTING
			c->i[1] = sift_test_range_bytes;
#else
			c->i[1] = 0;
#endif
		else if (sub == 8)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) c->p[0]);
			SiftSegment **segs = (SiftSegment **) c->p[1];
			SiftTermCut *cuts = palloc((MAX_RANGES - 1) * sizeof(SiftTermCut));

			c->i[3] = sift_segs_cuts(segs, (int) c->i[1], c->u[0], (int) c->i[2], cuts);
			MemoryContextSwitchTo(old);
			c->p[2] = cuts;
			c->b[0] = sift_seg_index_nfields(segs[0]) > 0;
		}
		else if (sub == 10)
		{
			SiftParLeader *ldr;
			SiftBuildShared *sh;
			int			nlive = (int) c->i[1], ncuts = (int) c->i[2], nw = (int) c->i[3];

			GetCurrentTransactionId();
			PushActiveSnapshot(GetTransactionSnapshot());
			ldr = sift_par_enter(false);
			if (!sift_par_setup(ldr, "sift_merge_worker", nw, sizeof(SiftBuildShared), sizeof(int), NULL))
			{
				PopActiveSnapshot();
				c->b[0] = false;
				return;
			}
			sh = ldr->shared;
			MemSet(sh, 0, sizeof(SiftBuildShared));
			sh->common = (SiftParCommon) {InvalidOid, RelationGetRelid((Relation) c->p[0]), false};
			sh->nparticipants = nw + 1;
			sh->budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nw + 1, 1);
			sh->f21 = sift_wt_bm25_f21((SiftWriteTarget *) c->p[1]);
			ConditionVariableInit(&sh->ranges.cv);
			SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
			SpinLockInit(&sh->mutex);
			sh->ranges.nsegs = nlive;
			memcpy(sh->ranges.seg, c->p[2], (Size) nlive * sizeof(SiftSegEntry));
			memcpy(sh->ranges.cut, c->p[3], (Size) ncuts * sizeof(SiftTermCut));
			if (!sift_par_launch(ldr, "sift merge for", (Relation) c->p[0], nw, NULL))
			{
				PopActiveSnapshot();
				c->b[0] = false;
				return;
			}
			*c = (Bm25PgCall) {.p = {0, 0, 0, 0, ldr, sh}, .u = {sift_store_new_gen((Relation) c->p[0])}, .b = {true}};
		}
		else if (sub == 11)
		{
			SiftBuildShared *sh = (SiftBuildShared *) c->p[2];
			SiftSegment **segs = (SiftSegment **) c->p[3];
			SiftSegmentWriter *sw;

			if (!c->b[0])
			{
				sh->ranges.ref = *(const SiftScoreRef *) c->p[4];
				sh->ranges.ref.avgdl = (float4) c->f[0];
				sift_ranges_publish(sh, (int) c->i[2], (int) c->i[3], false);
			}
			sw = sift_segs_write_docs(segs, (int) c->i[1], sh->budget, (SiftWriteTarget *) c->p[1], c->u[0], (const SiftScoreRef *) c->p[4], (MemoryContext) c->p[5]);
			if (c->b[0])
			{
				sh->ranges.ref = sift_segw_score_ref(sw);
				sift_ranges_publish(sh, (int) c->i[2], (int) c->i[3], false);
			}
			for (int i = 0; i < (int) c->i[1]; i++)
				sift_seg_close(segs[i]);
			sift_ranges_stitch(sh, (Relation) c->p[0], sw, (SiftSegEntry *) c->p[6]);
			MEM_SAMPLE();
		}
		else if (sub == 12)
		{
			if (c->b[0])
			{
				sift_par_stop((SiftParLeader *) c->p[0]);
				sift_ranges_close((SiftBuildShared *) c->p[1]);
			}
			else
			{
				sift_ranges_close((SiftBuildShared *) c->p[1]);
				sift_par_wait((SiftParLeader *) c->p[0]);
			}
			sift_par_end((SiftParLeader *) c->p[0]);
			PopActiveSnapshot();
			MemoryContextDelete((MemoryContext) c->p[2]);
		}
	}
	else if (op == 14)
	{
		if (sub == 0 || sub == 1)
		{
			LOCKTAG		tag;

			SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid((Relation) c->p[0]), (uint32) c->u[0], (uint16) (c->u[0] >> 32));
			if (sub == 0)
				c->b[0] = LockAcquire(&tag, ExclusiveLock, false, !c->b[0]) != LOCKACQUIRE_NOT_AVAIL;
			else
				LockRelease(&tag, ExclusiveLock, false);
		}
		else if (sub == 2)
			c->p[0] = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, sift_mem_maint_kb() / 2, NULL, TUPLESORT_RANDOMACCESS);
		else if (sub == 3)
		{
			Size		sz = VARHDRSZ + (Size) c->u[0];
			char	   *buf = MemoryContextAllocHuge(CurrentMemoryContext, sz);

			memcpy(buf + VARHDRSZ, c->p[1], (Size) c->u[0]);
			SET_VARSIZE(buf, sz);
			tuplesort_putdatum((Tuplesortstate *) c->p[0], PointerGetDatum(buf), false);
			pfree(buf);
		}
		else if (sub == 4)
			tuplesort_performsort((Tuplesortstate *) c->p[0]);
		else if (sub == 5)
		{
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift promote"), old = MemoryContextSwitchTo(cx);
			SiftExtent *pages;
			int			npages = 0;
			uint64		bytes = 0;

			sift_mem_init_sub(&pg_b_mt, "bm25_promote", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
			sift_vacuum_delay_point();
			sift_lane_flag_sealed((Relation) c->p[0], (const SiftSegEntry *) c->p[2]);
			pages = sift_lane_extents((Relation) c->p[0], (const SiftSegEntry *) c->p[2], &npages);
			for (int i = 0; i < npages; i++)
				bytes += (uint64) pages[i].nblocks * BLCKSZ;
			sift_wt_expect((SiftWriteTarget *) c->p[1], bytes);
			*c = (Bm25PgCall) {.p = {0, 0, 0, cx, old, &pg_b_mt, pages}, .i = {0, npages, GetCurrentTimestamp(), temp_file_limit}, .u = {bytes, (uint64) sift_mem_maint_kb() * 1024}, .b = {
#ifdef SIFT_TESTING
				!sift_test_no_heap_positions
#else
				true
#endif
			}};
		}
		else if (sub == 6)
			c->p[1] = sift_doctext_open((Relation) c->p[0], c->b[0], c->b[1]);
		else if (sub == 7)
		{
			Relation	idx = (Relation) c->p[0];
			Tuplesortstate *sort = (Tuplesortstate *) c->p[2];
			DocText    *dt = (DocText *) c->p[3];
			const SiftSegEntry *sealed = (const SiftSegEntry *) c->p[6];
			const SiftOptions *opts = sift_index_options(idx);
			SiftScoreRef ref = {(float4) opts->k1, (float4) opts->b, 0};
			TuplesortInstrumentation tst;
			Size		bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
			HealCtx		h = {.dt = dt, .run = palloc(sizeof(SiftRun *)), .max = 1};
			DocCursor	dc = {.sort = sort, .terms = palloc(sizeof(SiftTermFreq)), .maxterms = 1};
			SiftAnalyzer *pfx_an = NULL;
			SiftSegEntry neu;
			bool		any;

			sift_mem_assert_within((SiftMemTracker *) c->p[4]);
			tuplesort_get_stats(sort, &tst);
			bud = tst.sortMethod == SORT_TYPE_QUICKSORT ? bud - Min(bud - bud / 4, (Size) tst.spaceUsed * 1024) : bud / 2;
			h.inv = inv_create_for(idx, bud, CurrentMemoryContext, dt != NULL || c->b[0]);
			if (c->b[0] || dt == NULL)
			{
				SiftAnalyzerConfig cfg;

				sift_analyzer_config_from_index(idx, &cfg);
				if (cfg.prefix_len)
					pfx_an = sift_analyzer_create(&cfg, CurrentMemoryContext);
			}
			for (;;)
			{
				ItemPointerData tid;
				SiftTermFreq *terms;
				int			nt, len = 0;
				uint32		dl;

				if (dt != NULL && !c->b[0] && dt->wcx != NULL && dt->wpos == dt->nwin)
					sift_doctext_prime(dt, &dc);
				if (!sift_doc_next(&dc))
					break;
				CHECK_FOR_INTERRUPTS();
				terms = dc.terms;
				nt = dc.nterms;
				dl = dc.dl;
				sift_key_to_tid(dc.key, &tid);
				if (c->b[0])
				{
					if (dt != NULL && !sift_doctext_exists(dt, &tid))
						continue;
				}
				else if (dt != NULL && !sift_doctext_terms(dt, &tid, &terms, &nt, &dl, &len))
					continue;
				if (pfx_an != NULL)
					nt = sift_analyzer_expand_prefixes(pfx_an, terms, nt, &terms);
				inv_add_one(&h, c->b[0] ? NULL : dt, &tid, terms, nt, dl, len);
				if (pfx_an != NULL)
					sift_analyzer_reset(pfx_an);
			}
			sift_doctext_close(dt);
			any = h.n > 0 || !sift_inv_empty(h.inv);
			if (any)
			{
				if (h.n == 0)
					sift_inv_write(h.inv, (SiftWriteTarget *) c->p[1], sift_store_new_gen(idx), &ref, &neu);
				else
				{
					if (!sift_inv_empty(h.inv))
						runlist_add(&h, sift_inv_spill(h.inv));
					sift_runs_write(h.run, h.n, (SiftWriteTarget *) c->p[1], sift_store_new_gen(idx), &ref, &neu);
				}
			}
			sift_mem_assert_within((SiftMemTracker *) c->p[4]);
			tuplesort_end(sort);
			sift_wt_finish((SiftWriteTarget *) c->p[1]);
			sift_maint_replace(idx, (SiftWriteTarget *) c->p[1], &sealed->gen, 1, any ? &neu : NULL, (SiftExtent *) c->p[5], (int) c->i[1], "promoted a sealed segment of", c->i[2], sealed->ndocs);
		}
		else if (sub == 8)
			c->b[0] = sift_doctext_writers_busy((Relation) c->p[0]);
	}
	else if (op == 15)
	{
		if (sub == 0)
		{
			SiftMergeQueue *q = (SiftMergeQueue *) c->p[0];

			if (q->order != NULL)
				pfree(q->order);
			*q = (SiftMergeQueue) {0};
		}
		else if (sub == 1)
			*c = (Bm25PgCall) {.i = {0, temp_file_limit}, .u = {merge_max_bytes()}, .b = {sift_store_meta_has_flag((Relation) c->p[0], SIFT_META_BM25_64BIT)}};
		else if (sub == 2)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift index \"%s\" directory exhausted: %d of %d segments are irreducible under the merge size cap (%llu bytes)", RelationGetRelationName((Relation) c->p[0]), (int) c->i[1], (int) c->i[2], (unsigned long long) c->u[0]), errdetail("No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed."), errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.")));
		else if (sub == 3)
		{
			const SiftOptions *o = sift_index_options((Relation) c->p[0]);
			SiftMergeGoal goal = (SiftMergeGoal) c->i[1];
			SiftPhaseInputs inp = sift_phase_inputs();

			*c = (Bm25PgCall) {.i = {0, o->merge_fanin, o->dead_rewrite_pct, o->vacuum_segments, (int64) inp.lim_bm25_merge_inputs.value}, .u = {o->write_buffer_limit, goal == SIFT_GOAL_VACUUM ? sift_vacuum_rewrite_budget(false) : PG_UINT64_MAX}};
		}
		else if (sub == 4)
		{
			SiftMergePolicy pol = {.tier_base = c->u[0], .fanin = (int) c->i[1], .dead_pct = (int) c->i[2], .max_merge_bytes = c->u[1], .subtier_ratio = c->b[2], .queue = (SiftMergeQueue *) c->p[2]};

			c->i[3] = c->b[1] ? sift_merge_pick_dead((Relation) c->p[0], &pol, (const SiftDirSnapshot *) c->p[1], (SiftSegEntry *) c->p[3]) : sift_merge_pick((Relation) c->p[0], &pol, (const SiftDirSnapshot *) c->p[1], c->b[0], (SiftSegEntry *) c->p[3]);
		}
		else if (sub == 5)
		{
			SiftPhaseInputs inp = sift_phase_inputs();

			inp.fanin = sift_bound_value((int) c->i[1]);
			inp.feasible_readers = sift_bound_value((int) c->i[2]);
			c->i[3] = (int64) sift_resource_bound(sift_resource_id(bm25_merge_step_select, inputs_segments, segments), &inp).value;
		}
		else if (sub == 6)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("insufficient capacity for the minimum BM25 merge inputs"), errhint("Increase maintenance_work_mem or reduce max_parallel_maintenance_workers.")));
		else if (sub == 7)
		{
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift merge"), old = MemoryContextSwitchTo(cx);
			const SiftSegEntry *in = (const SiftSegEntry *) c->p[2];
			int			n = (int) c->i[1];
			const SiftOptions *o = sift_index_options((Relation) c->p[0]);

			sift_mem_init_sub(&pg_b_mt, "bm25_merge", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
			pg_b_mi = sift_maint_inputs((Relation) c->p[0], in, n);
			sift_wt_expect((SiftWriteTarget *) c->p[1], pg_b_mi.bytes);
			sift_wt_pace_worker((SiftWriteTarget *) c->p[1]);
			SIFT_TEST_GATE(sift_test_merge_gate && MyBackendType == B_BG_WORKER, 4);
			for (int i = 0; i < n; i++)
			{
				sift_vacuum_delay_point();
				sift_wt_charge((SiftWriteTarget *) c->p[1], in[i].bytes / BLCKSZ);
			}
			*c = (Bm25PgCall) {.p = {0, 0, 0, cx, old, &pg_b_mt, &pg_b_mi, c->b[0] ? sift_doctext_open((Relation) c->p[0], false, false) : NULL}, .i = {0, 0, GetCurrentTimestamp()}, .f = {(double) (float4) o->k1, (double) (float4) o->b}};
		}
		else if (sub == 8)
		{
			int			n = (int) c->i[1];
			const SiftSegEntry *in = (const SiftSegEntry *) c->p[2];
			HealCtx		h = {.dt = (DocText *) c->p[3], .inv = inv_create_for((Relation) c->p[0], sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, (MemoryContext) c->p[4], true), .run = palloc((Size) n * sizeof(SiftRun *)), .max = n};

			for (int i = 0; i < n; i++)
			{
				SiftSegment *seg = sift_seg_open_once((Relation) c->p[0], &in[i], (MemoryContext) c->p[4]);
				SiftRun    *run;

				if (!(in[i].flags & SIFT_SEG_POSITIONS))
				{
					sift_seg_stream(seg, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, &(SiftSegSink) {.docs = heal_docs_cb}, &h);
					if (!sift_inv_empty(h.inv))
						runlist_add(&h, sift_inv_spill(h.inv));
				}
				else if ((run = sift_run_from_segment(seg, (const SiftScoreRef *) c->p[5], (MemoryContext) c->p[4])) != NULL)
					runlist_add(&h, run);
				sift_seg_close(seg);
			}
			sift_doctext_close(h.dt);
			c->b[0] = h.n > 0;
			if (c->b[0])
				sift_runs_write(h.run, h.n, (SiftWriteTarget *) c->p[1], sift_store_new_gen((Relation) c->p[0]), (const SiftScoreRef *) c->p[5], (SiftSegEntry *) c->p[6]);
		}
		else if (sub == 9)
		{
			SiftMaintInputs *mi = (SiftMaintInputs *) c->p[3];

			sift_mem_assert_within((SiftMemTracker *) c->p[2]);
			sift_wt_finish((SiftWriteTarget *) c->p[1]);
			sift_maint_replace((Relation) c->p[0], (SiftWriteTarget *) c->p[1], mi->gens, (int) c->i[1], (const SiftSegEntry *) c->p[4], mi->release, mi->nrelease, psprintf("merged %d segments of", (int) c->i[1]), c->i[2], c->u[0]);
		}
		else if (sub == 10)
			((SiftDirSnapshot *) c->p[0])->version++;
		else if (sub == 11)
			sift_phase_visit(c->i[1] == 0 ? sift_resource_id(bm25_merge_choose, claim_all_visits, count) : sift_resource_id(bm25_merge_choose, merge_locked_visits, count));
		else if (sub == 12)
		{
			SiftMergeQueue *q = (SiftMergeQueue *) c->p[0];
			SiftDirSnapshot *snap = (SiftDirSnapshot *) c->p[1];

			if (q != NULL && q->order != NULL)
				sift_merge_exclude(q, (int) c->i[1]);
			else
				for (int j = 0; j < snap->nsegs; j++)
					if (snap->segs[j].gen == c->u[0])
						snap->segs[j].kind = SIFT_SEG_WBUF_SEALED;
		}
	}
	else if (op == 16)
	{
		if (sub == 0 || sub == 2)
			*c = (Bm25PgCall) {.i = {0, pgBufferUsage.shared_blks_hit, pgBufferUsage.shared_blks_read, pgBufferUsage.shared_blks_dirtied, pgBufferUsage.shared_blks_written, pgBufferUsage.temp_blks_read, sub == 2 ? (int64) (MemoryContextMemAllocated((MemoryContext) c->p[0], false) + sizeof(SiftMergeQueue) + sizeof(SiftSegReadPlan) + sizeof(SiftPhaseInputs) + sizeof(BufferUsage) + sizeof(WalUsage) + 128) : 0}, .u = {(uint64) pgBufferUsage.temp_blks_written, (uint64) pgWalUsage.wal_bytes}};
		else if (sub == 1)
			c->u[0] = sift_dir_version((Relation) c->p[0]);
		else if (sub == 3)
		{
			SiftDirSnapshot *snap = (SiftDirSnapshot *) c->p[1];
			SiftMergeQueue *q = (SiftMergeQueue *) c->p[2];

			if (snap->nsegs > SIFT_MERGE_ENTRIES(sift_index_options((Relation) c->p[0])->merge_fanin))
			{
				int			irred = q != NULL ? q->irreducible : sift_merge_irreducible(snap, c->u[0]);

				if (irred > 0)
					ereport(WARNING, (errmsg("sift index \"%s\" merge exhausted: %d/%d segments irreducible under the merge size cap (%llu B)", RelationGetRelationName((Relation) c->p[0]), irred, snap->nsegs, (unsigned long long) c->u[0]), errdetail("Remaining directory entries exceed the merge pressure threshold, but no pair fits within the merge size cap."), errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.")));
			}
		}
		else if (sub == 5)
			sift_recycle((Relation) c->p[0]);
		else if (sub == 6)
			*c = (Bm25PgCall) {.p = {sift_mem_allocset_create(CurrentMemoryContext, c->b[0] ? "sift merge selection" : "sift merge step"), palloc0(sizeof(SiftMergeQueue))}};
		else if (sub == 8)
		{
			FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];

			*c = (Bm25PgCall) {.p = {fcinfo, index_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock)}, .u = {(uint64) PG_GETARG_INT64(1)}};
		}
	}
}


static bool
is_sift_rel(Relation idx)
{
	return idx->rd_rel->relam == sift_catalog()->am;
}

static bool
vac_trunc(Relation idx)
{
	return sift_index_options(idx)->vacuum_truncate;
}

static void
bd_wbuf_wrap(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *s, IndexBulkDeleteResult *st)
{
	(void) sift_wbuf_bulkdelete(i, e, cb, s, st);
}

static const SiftMaintOps bm25_ops = {
	.name = "sift", .worker = SIFT_WK_BM25_READ_PROMOTE, .step_lock = RowExclusiveLock,
	.vacuum_to_fixed_point = true, .vacuum_budget = true, .is_index = is_sift_rel,
	.seal = sift_wbuf_seal, .vacuum_seal = sift_wbuf_seal_vacuum, .promote_next = promote_next,
	.merge_next = merge_next, .merge_locked = merge_locked, .bulkdelete_immutable = bm25_bd_imm_cb,
	.bulkdelete_wbuf = bd_wbuf_wrap, .vacuum_truncate = vac_trunc, .vacuum_refresh = bm25_refresh_dead_cb,
};

void
sift_maint_after_seal(Relation i, bool a)
{
	sift_mops_after_seal(&bm25_ops, i, a);
}

void
sift_maint_self_promote(Relation i)
{
	sift_mops_self_promote(&bm25_ops, i);
}

bool
sift_maint_make_room(Relation i)
{
	if (sift_mops_make_room(&bm25_ops, i))
		return true;
	sift_bm25_report_exhaustion(i);
	return false;
}

IndexBulkDeleteResult *
sift_ambulkdelete(IndexVacuumInfo *i, IndexBulkDeleteResult *s, IndexBulkDeleteCallback cb, void *cs)
{
	s = sift_mops_bulkdelete(&bm25_ops, i, s, cb, cs);
	sift_mem_trim_os();
	return s;
}

IndexBulkDeleteResult *
sift_amvacuumcleanup(IndexVacuumInfo *i, IndexBulkDeleteResult *s)
{
	return sift_mops_vacuumcleanup(&bm25_ops, i, s);
}

void
sift_bm25_maint_init(void)
{
	sift_mops_register(&bm25_ops);
	sift_wbuf_stage_init();
}

void
sift_maint_worker_failed(const char *kind, Oid oid, const char *name, MemoryContext cx)
{
	ErrorData  *err;
	Bm25PgCall	c;

	MemoryContextSwitchTo(cx);
	err = CopyErrorData();
	FlushErrorState();
	AbortCurrentTransaction();
	c = (Bm25PgCall) {.p = {(void *) kind, (void *) name, err}, .u = {oid}};
	bm25_pg_b_call(47, &c);
}

SiftStepResult
run_step(Relation i, bool prop, StepFn fn, const void *arg)
{
	Bm25PgCall	c = {.p = {i, (void *) fn, (void *) arg}, .b = {prop}};

	bm25_pg_b_call(48, &c);
	if (c.p[3] != NULL)
		sift_subxact_rethrow((ErrorData *) c.p[3]);
	return (SiftStepResult) c.i[0];
}

PGDLLEXPORT void sift_merge_worker(dsm_segment *seg, shm_toc *toc);

void
sift_merge_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	SiftBuildShared *shared;

	sift_par_worker_begin(&w, toc);
	shared = w.shared;
	SharedFileSetAttach(&shared->fileset, seg);
#ifdef SIFT_TESTING
	mem_watch(AllocSetContextCreate(CurrentMemoryContext, "sift merge worker", ALLOCSET_SMALL_SIZES));
#endif
	sift_ranges_worker(shared, NULL, w.index, seg);
	sift_par_worker_end(&w);
}

