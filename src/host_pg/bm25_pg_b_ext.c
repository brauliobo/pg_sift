/*
 * host_pg/bm25_pg_b_ext.c - Thin PG-only leaf primitives for BM25 wbuf/wread,
 * seg_sql/seg_test, statement staging hooks, and SQL trampolines.
 */
#include "host_pg/bm25_pg_b_int.h"
#include "datatype/timestamp.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "tcop/utility.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "bm25/build/int.h"
#include "bm25/doc.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/posting/int.h"
#include "bm25/segment/sql.h"
#include "bm25/semi_cache.h"
#include "bm25/wbuf.h"
#include "bm25/wbuf_int.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/check.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f1/lane.h"
#include "core/float4.h"
#include "core/maint/int.h"
#include "core/maint/maint.h"
#include "core/maint/options.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/reads.h"
#include "core/shm/dsmreg.h"
#include "core/spill_gate.h"
#include "core/sql/sql.h"

extern bool sift_col_is_index(Relation index);
extern bool sift_col_is_index_oid(Oid oid);
extern PGDLLEXPORT Datum sift_col_verify(PG_FUNCTION_ARGS);
extern void bm25_wbuf_dsm_init_cb(void *base, Size stride);
extern void bm25_wbuf_fill_piece_cb(Page cp, Page np, void *arg);
extern void bm25_wbuf_fill_stage_cb(Page cp, Page np, void *arg);
extern bool bm25_wbuf_page_skip_cb(void *arg, Page page);
extern int	bm25_wbuf_collect_docs_cb(void *arg, Page page, Size *offs, ItemPointerData *tids);
extern void bm25_wbuf_flag_doc_cb(Page page, Size off);
extern void bm25_wbuf_verify_page_cb(void *arg, Page page, BlockNumber blk);
extern void bm25_v_step_seg(void *arg);
extern void bm25_v_step_totals(void *arg);
extern void bm25_v_step_heap(void *arg);
extern bool bm25_heap_check_doc_cb(void *arg, const ItemPointerData *tid, const char *text_ptr, int text_len);
#ifdef SIFT_TESTING
extern bool bm25_mem_watch_gone_cb(void *arg);
extern void bm25_test_merge_term_cb(uint32 nterms, uint64 df);
#endif

bool		sift_test_wbuf_narrow = false;
#ifdef SIFT_TESTING
int			sift_test_build_peak = 0, sift_test_page_text = 0, sift_test_fail_merge = 0, sift_test_fail_who = 0, sift_test_phase_gate = 0;
#endif
static _Thread_local SiftPageEdit pg_b_ed;
static _Thread_local uint16 pg_b_fdl[SIFT_MAX_FIELDS];
static int	pg_b_speculating = 0;
static char pg_b_oos;
static ExecutorRun_hook_type prev_run;
static ProcessUtility_hook_type prev_utility;

typedef struct SiftInsertState
{
	SiftAnalyzer *analyzer;
	SiftUniqueProbe *prober;
	SiftDocKeys keys;
	uint32		layout, stmt_docs;
	uint8		deferred_seals;
	bool		pos_eligible;
} SiftInsertState;

typedef struct Bm25VerifyWrap
{
	Relation	index;
	SiftDirSnapshot *snap;
	const SiftSegEntry *seg;
	MemoryContext cxt;
	Snapshot	snapshot;
	void	   *rs_vctx;
	SiftErrCtx	errctx;
} Bm25VerifyWrap;

typedef struct HeapScanWrap
{
	Relation	index;
	SiftDocKeys keys;
	MemoryContext rowcx;
	void	   *rs_ctx;
} HeapScanWrap;

void
bm25_pg_b_call(int32 id, Bm25PgCall *c)
{
	SIFT_RS_CALL(NULL, sift_rs_bm25_pg_entry(id, c, &_sift_eb));
}

static Datum
pg_b_sql(int32 id, FunctionCallInfo fcinfo)
{
	uint64		out = 0;
	bool		isnull = false;

	SIFT_RS_CALL(NULL, sift_rs_bm25_sql_entry(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return (Datum) out;
}

static void
v_step_store(void *arg)
{
	Bm25VerifyWrap *bv = (Bm25VerifyWrap *) arg;
	const SiftOptions *opts;
	SiftAnalyzerConfig cfg;

	sift_store_verify(bv->index);
	bv->snap = sift_dir_read(bv->index);
	opts = sift_index_options(bv->index);
	sift_analyzer_config_from_index(bv->index, &cfg);
	if (bv->snap->meta.k1 != (float4) opts->k1 || bv->snap->meta.b != (float4) opts->b || sift_dir_layout_differs(bv->snap, cfg.hash))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\" was built with other options", RelationGetRelationName(bv->index)),
						bv->snap->meta.analyzer_config[0] || cfg.tsconfig[0] ? errdetail("The index was built with text search configuration \"%s\", the stemmer option names \"%s\".", bv->snap->meta.analyzer_config[0] ? bv->snap->meta.analyzer_config : "(none)", cfg.tsconfig[0] ? cfg.tsconfig : "(none)") : 0,
						errhint("REINDEX the index after changing k1, b or analyzer options.")));
}

static void
v_after_store(void *arg)
{
	(void) arg;
}

static const SiftF1VerifyOps bm25_vops = {
	.tracker_name = "bm25_verify", .cxt_name = "sift verify",
	.step_store = v_step_store, .after_store = v_after_store,
	.step_segment = bm25_v_step_seg, .step_totals = bm25_v_step_totals, .step_heap = bm25_v_step_heap,
};

static void
heap_check_tramp(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state)
{
	HeapScanWrap *hw = (HeapScanWrap *) state;
	text	   *t;

	if (!alive)
		return;
	MemoryContextReset(hw->rowcx);
	t = sift_bm25_keys_doc(&hw->keys, values, isnull, hw->rowcx);
	if (t != NULL)
		(void) bm25_heap_check_doc_cb(hw->rs_ctx, tid, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
}

#ifdef SIFT_TESTING
static MemoryContextCallback mem_watch_cb;
static void
mem_watch_gone(void *arg)
{
	if (bm25_mem_watch_gone_cb(arg))
		sift_test_merge_term = NULL;
}
#endif

static Relation
open_bm25_rel(Oid relid, const char *col_fn)
{
	Relation	idx = index_open(sift_rel_must_exist(relid), AccessShareLock);

	if (idx->rd_rel->relam != sift_catalog()->am)
	{
		bool		is_col = col_fn != NULL && sift_col_is_index(idx);

		index_close(idx, AccessShareLock);
		if (is_col)
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a sift_col index, not a sift BM25 index", get_rel_name(relid)), errhint("Use sift.%s() for sift_col indexes.", col_fn)));
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift index", get_rel_name(relid))));
	}
	return idx;
}

static Relation
worker_open_pg(Oid relid)
{
	Relation	idx;

	sift_inspect_expect(relid, NULL, NULL);
	idx = try_relation_open(relid, AccessShareLock);
	if (idx == NULL)
		return NULL;
	if (idx->rd_rel->relkind != RELKIND_INDEX && idx->rd_rel->relkind != RELKIND_PARTITIONED_INDEX)
	{
		relation_close(idx, AccessShareLock);
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not an index", get_rel_name(relid))));
	}
	if (idx->rd_rel->relam != sift_catalog()->am && !sift_col_is_index(idx))
	{
		relation_close(idx, AccessShareLock);
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift or sift_col index", get_rel_name(relid))));
	}
	return idx;
}

static void
pg_form_datums(const uint8 *kinds, const uint64 *raw, const bool *nulls, int n, Datum *out)
{
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
			out[i] = (Datum) 0;
		else if (kinds[i] == 0)
			out[i] = Int64GetDatum((int64) raw[i]);
		else if (kinds[i] == 1)
			out[i] = Int32GetDatum((int32) raw[i]);
		else if (kinds[i] == 2)
			out[i] = BoolGetDatum(raw[i] != 0);
		else if (kinds[i] == 3)
		{
			double		d;

			memcpy(&d, &raw[i], sizeof(double));
			out[i] = Float8GetDatum(d);
		}
		else if (kinds[i] == 4)
			out[i] = CStringGetTextDatum((const char *) (uintptr_t) raw[i]);
		else if (kinds[i] == 5)
			out[i] = TimestampTzGetDatum((TimestampTz) raw[i]);
		else if (kinds[i] == 6)
			out[i] = (Datum) raw[i];
		else
		{
			uint32		bits = (uint32) raw[i];
			float4		f;

			memcpy(&f, &bits, sizeof(float4));
			out[i] = sift_f4_datum(f);
		}
	}
}


static void
wbuf_dsm_init_cb(SIFT_DSM_INIT_ARGS)
{
	bm25_wbuf_dsm_init_cb((void *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr), PG_CACHE_LINE_SIZE);
}

static void
exec_wbuf(int32 op, Bm25PgCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 1)
		*c = (Bm25PgCall) {.p = {(void *) TYPEALIGN(PG_CACHE_LINE_SIZE, sift_dsm_join("sift_bm25_wbuf_open", 257 * PG_CACHE_LINE_SIZE, wbuf_dsm_init_cb))}, .u = {PG_CACHE_LINE_SIZE}};
	else if (op == 2)
	{
		if (sub == 0 || sub == 3)
		{
			Buffer		hb = sift_lane_read_locked((Relation) c->p[0], (BlockNumber) c->u[0], sub == 3 ? BUFFER_LOCK_SHARE : (int) c->i[1]);
			Page		hp = BufferGetPage(hb);
			bool		ok = sift_page_layout_ok(hp);

			if (sub == 3)
				sift_store_check_page((Relation) c->p[0], hb, SIFT_PT_WBUFHEADER, c->u[1]);
			*c = (Bm25PgCall) {.p = {c->p[0], SiftPageGetData(hp)}, .i = {0, 0, hb}, .u = {0, ok ? SiftPageGetOpaque(hp)->type : 0, sub == 3 ? 1 + sift_lane_npages(SiftLaneHdr(hp)) : (ok ? SiftPageGetOpaque(hp)->gen : 0), SiftPageGetUsed(hp)}, .b = {ok}};
		}
		else if (sub == 1)
			UnlockReleaseBuffer((Buffer) c->i[1]);
		else if (sub == 2)
		{
			SiftXlog	st = sift_xlog_start((Relation) c->p[0]);
			Page		hp = sift_xlog_register(&st, (Buffer) c->i[1], 0);

			memcpy(SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, c->p[1], sizeof(SiftWbufSummaryData));
			if (c->b[0])
				SiftPageSetUsed(hp, SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData));
			sift_xlog_finish(&st);
		}
	}
	else if (op == 3)
	{
		if (sub == 0)
		{
			SiftLaneIter *it = MemoryContextAllocZero((MemoryContext) c->p[0], sizeof(*it));

			sift_lane_iter_init(it, (Relation) c->p[1], (const SiftSegEntry *) c->p[2]);
			it->skip = bm25_wbuf_page_skip_cb;
			it->skip_arg = c->p[3];
			c->p[4] = it;
		}
		else if (sub == 1)
		{
			SiftLaneIter *it = (SiftLaneIter *) c->p[0];
			Page		pg = (Page) c->p[1];
			bool		ok = sift_lane_iter_next(it, pg, (Size) c->u[0]);

			*c = (Bm25PgCall) {.p = {it, pg, ok ? SiftPageGetData(pg) : NULL}, .u = {0, ok ? SiftPageGetUsed(pg) : 0}, .b = {ok, ok && it->skipped, ok && BlockNumberIsValid(it->nextblk)}};
		}
		else if (sub == 2)
			c->i[1] = sift_lane_bulkdelete((Relation) c->p[0], (const SiftSegEntry *) c->p[1], (Size) c->u[0], sizeof(SiftWbufDocData), (Page) c->p[2], bm25_wbuf_collect_docs_cb, bm25_wbuf_flag_doc_cb, c->p[3], (IndexBulkDeleteCallback) c->p[4], c->p[5], (IndexBulkDeleteResult *) c->p[6]);
		else if (sub == 3)
		{
			Bm25PgCall	va = {.p = {c->p[2]}};

			sift_lane_verify((Relation) c->p[0], (const SiftSegEntry *) c->p[1], (Size) c->u[0], bm25_wbuf_verify_page_cb, &va);
			c->u[1] = va.u[0];
		}
		else if (sub == 4)
		{
			FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];

			c->b[0] = PG_GETARG_BOOL(0);
		}
		else if (sub == 5)
			c->b[0] = ((SiftWbufPageFilter) c->p[0]) (c->p[1], (const uint64 *) c->p[2], (int) c->i[1]);
	}
	else if (op == 4)
	{
		Relation	idx = (Relation) c->p[0];

		if (sub == 0)
		{
			const SiftOptions *o = sift_index_options(idx);
			SiftAnalyzerConfig cfg;
			bool		pos = sift_store_meta_has_flag(idx, SIFT_META_BM25_64BIT) && o->positions
#ifdef SIFT_TESTING
				&& !sift_test_no_heap_positions
#endif
				;

			if (pos)
			{
				sift_analyzer_config_from_options(o, &cfg);
				pos = !cfg.keyword;
			}
			*c = (Bm25PgCall) {.b = {sift_test_wbuf_narrow, pos, IndexRelationGetNumberOfKeyAttributes(idx) > 1 || *sift_options_fields(o)}};
		}
		else if (sub == 1)
			*c = (Bm25PgCall) {.u = {sift_index_options(idx)->write_buffer_limit}, .b = {idx->rd_index->indisunique}};
		else if (sub == 3)
			c->u[3] = sift_lane_seal_ex(idx, c->b[0], (Size) c->u[0], (uint16) c->u[1], 0, (uint32) c->u[2], sift_wbuf_has_docs, (SiftSegEntry *) c->p[1]);
		else if (sub == 4)
			c->u[3] = sift_lane_rotate_ex(idx, (Size) c->u[0], (uint16) c->u[1], 0, (SiftSegEntry *) c->p[1]);
		else if (sub == 5)
		{
			if (idx->rd_amcache == NULL)
				idx->rd_amcache = MemoryContextAllocZero(idx->rd_indexcxt, (Size) c->u[0]);
			c->p[1] = idx->rd_amcache;
		}
		else if (sub == 6)
		{
			uint64		g = 0;
			BlockNumber h = InvalidBlockNumber;
			uint16		rf = 0;

			sift_lane_refresh(idx, (uint32) c->u[0], "analyzer options", (Size) c->u[1], (uint16) c->u[2], 0, sift_maint_make_room, &g, &h, &rf, (BlockNumber *) c->p[1]);
			*c = (Bm25PgCall) {.u = {0, 0, 0, g, h, rf}};
		}
		else if (sub == 7)
		{
			int			lane = 0;

			c->i[1] = sift_lane_lock_tail(idx, c->u[0], (const BlockNumber *) c->p[1], SIFT_LANES, &lane);
			c->i[2] = lane;
		}
	}
	else if (op == 5)
	{
		if (sub == 0)
		{
			Page		p = BufferGetPage((Buffer) c->i[1]);

			*c = (Bm25PgCall) {.p = {p, SiftPageGetData(p)}, .u = {SiftPageGetUsed(p)}};
		}
		else if (sub == 1)
			SiftPageSetUsed((Page) c->p[0], (Size) c->u[0]);
		else if (sub == 2)
		{
			sift_page_edit_begin(&pg_b_ed, (Buffer) c->i[1], SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufPageHeaderData));
			if (c->u[0] >= SIFT_WBUF_FORMAT_FIELDS)
				sift_page_edit_extra(&pg_b_ed, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufWideHeaderData), sizeof(SiftWbufFieldHeaderData) - sizeof(SiftWbufWideHeaderData));
			*c = (Bm25PgCall) {.p = {&pg_b_ed, pg_b_ed.page, SiftPageGetData(pg_b_ed.page)}, .u = {SiftPageGetUsed(pg_b_ed.page)}};
		}
		else if (sub == 3)
			sift_page_edit_end((Relation) c->p[0], (SiftPageEdit *) c->p[1], 1);
		else if (sub == 4)
		{
			bool		crossed = c->b[1];

			c->i[3] = sift_lane_link((Relation) c->p[0], c->u[0], (BlockNumber) c->u[1], (int) c->i[1], (Buffer) c->i[2], (Size) c->u[2], (uint32) c->u[3], c->b[0] ? bm25_wbuf_fill_stage_cb : bm25_wbuf_fill_piece_cb, c->p[1], &crossed);
			c->b[1] = crossed;
		}
		else if (sub == 5)
		{
			c->u[0] = BufferGetBlockNumber((Buffer) c->i[1]);
			UnlockReleaseBuffer((Buffer) c->i[1]);
		}
		else if (sub == 6)
			*c = (Bm25PgCall) {.p = {c->p[0], SiftPageGetData((Page) c->p[0])}, .u = {SiftPageGetUsed((Page) c->p[0])}};
		else if (sub == 7)
			sift_lane_init_page((Page) c->p[0], (Size) c->u[0]);
	}
	else if (op == 6)
	{
		if (sub == 0)
		{
			c->b[0] = sift_index_quarantined((Relation) c->p[0]);
			if (c->b[0])
				sift_quarantine_stopped((Relation) c->p[0], SIFT_SKIP_WRITE);
		}
		else if (sub == 1)
			sift_maint_after_seal((Relation) c->p[0], c->b[0]);
		else if (sub == 2)
			c->p[0] = try_relation_open((Oid) c->u[0], RowExclusiveLock);
		else if (sub == 3)
			relation_close((Relation) c->p[0], NoLock);
		else if (sub == 4)
			sift_xact_touch();
		else if (sub == 5)
		{
			Relation	index = (Relation) c->p[0], heap = (Relation) c->p[4];
			Datum	   *values = (Datum *) c->p[1];
			bool	   *isnull = (bool *) c->p[2];
			ItemPointer htid = (ItemPointer) c->p[3];
			IndexInfo  *ii = (IndexInfo *) c->p[5];
			IndexUniqueCheck cu = (IndexUniqueCheck) c->i[1];
			SiftInsertState *st;
			SiftTermFreq *terms;
			uint32		dl;
			uint64		key = 0;
			bool		keyed, unique = true, use_pos, stage_ok = true;
			text	   *t;
			int			n;

			if (ii->ii_AmCache == &pg_b_oos || sift_index_quarantined(index))
			{
				c->b[0] = true;
				c->b[1] = !index->rd_index->indisunique && sift_bm25_assemble_doc(index, values, isnull, CurrentMemoryContext) == NULL;
				if (!c->b[1])
				{
					ii->ii_AmCache = &pg_b_oos;
					sift_quarantine_stopped(index, SIFT_SKIP_WRITE);
				}
				return;
			}
			if ((st = ii->ii_AmCache) == NULL)
			{
				const SiftOptions *opts = sift_index_options(index);
				Bm25WbufHint *hint = index->rd_amcache;
				SiftAnalyzerConfig cfg;

				if (hint == NULL)
					hint = index->rd_amcache = MemoryContextAllocZero(index->rd_indexcxt, sizeof(*hint));
				sift_analyzer_config_from_index(index, &cfg);
				st = ii->ii_AmCache = MemoryContextAllocZero(ii->ii_Context, sizeof(*st));
				st->layout = cfg.hash;
				cfg.prefix_len = 0;
				st->analyzer = sift_analyzer_create(&cfg, ii->ii_Context);
				if (!hint->has_bm25_64bit)
				{
					hint->bm25_64bit = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT);
					hint->has_bm25_64bit = true;
				}
				st->pos_eligible = opts->positions && !cfg.keyword && hint->bm25_64bit;
				sift_bm25_doc_keys(index, &st->keys, ii->ii_Context);
			}
			if ((t = sift_bm25_keys_doc(&st->keys, values, isnull, CurrentMemoryContext)) == NULL)
			{
				*c = (Bm25PgCall) {.b = {true, true}};
				return;
			}
			use_pos = st->pos_eligible && !sift_test_wbuf_narrow
#ifdef SIFT_TESTING
				&& !sift_test_no_heap_positions
#endif
				;
			sift_analyzer_set_positions(st->analyzer, use_pos);
			keyed = index->rd_index->indisunique && sift_bm25_keys_unique(&st->keys, values, isnull, &key);
			if (keyed && cu != UNIQUE_CHECK_NO && st->prober == NULL)
				st->prober = sift_bm25_unique_probe(heap, index, ii->ii_Context);
			if (keyed && cu == UNIQUE_CHECK_EXISTING)
			{
				*c = (Bm25PgCall) {.b = {true, sift_bm25_unique_check(st->prober, values, isnull, htid, cu, key, st->layout)}};
				return;
			}
			n = sift_analyze_doc(st->analyzer, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), &terms, &dl);
			if (keyed)
				n = sift_bm25_unique_terms(st->analyzer, terms, n, key, &dl, &terms);
			sift_field_dl(terms, n, sift_analyzer_nfields(st->analyzer), pg_b_fdl);
			if (keyed && cu != UNIQUE_CHECK_NO)
				unique = sift_bm25_unique_check(st->prober, values, isnull, htid, cu, key, st->layout);
			if (pg_b_speculating > 0)
			{
				if (heap->rd_rel->relam != HEAP_TABLE_AM_OID)
					stage_ok = false;
				else
				{
					Buffer		b = ReadBuffer(heap, ItemPointerGetBlockNumber(htid));
					Page		pg;

					LockBuffer(b, BUFFER_LOCK_SHARE);
					pg = BufferGetPage(b);
					stage_ok = !HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(pg, PageGetItemId(pg, ItemPointerGetOffsetNumber(htid))));
					UnlockReleaseBuffer(b);
				}
			}
			st->stmt_docs++;
			*c = (Bm25PgCall) {.p = {terms, pg_b_fdl, st->analyzer}, .i = {0, n, sift_analyzer_nfields(st->analyzer), unique ? 1 : 0}, .u = {dl, RelationGetRelid(index), GetCurrentSubTransactionId(), st->stmt_docs, st->deferred_seals, key}, .b = {false, keyed, stage_ok, use_pos}};
		}
		else if (sub == 6)
		{
			sift_analyzer_reset((SiftAnalyzer *) c->p[1]);
			if (c->b[0] && (IndexUniqueCheck) c->i[1] != UNIQUE_CHECK_NO)
				sift_bm25_unique_release((Relation) c->p[0], c->u[0]);
		}
		else if (sub == 7)
			sift_maint_self_promote((Relation) c->p[0]);
		else if (sub == 8)
			((SiftInsertState *) ((IndexInfo *) c->p[0])->ii_AmCache)->deferred_seals = (uint8) c->u[0];
	}
}


static void
exec_sql(int32 op, Bm25PgCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 30)
	{
		if (sub == 0)
		{
			FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];
			Relation	idx;
			SiftDirSnapshot *snap;
			SiftFreeStats fs = {0};

			if (c->b[0])
				InitMaterializedSRF(fcinfo, 0);
			idx = open_bm25_rel(PG_GETARG_OID(0), (const char *) c->p[1]);
			snap = sift_dir_read(idx);
			if (c->b[1])
				fs = sift_store_free_stats(idx);
			*c = (Bm25PgCall) {.p = {fcinfo, idx, snap, sift_mem_allocset_create(CurrentMemoryContext, "sift sql")}, .u = {snap->meta.format_minor, c->b[1] ? RelationGetNumberOfBlocks(idx) : 0, snap->meta.high_water, fs.blocks, fs.reusable, fs.records, snap->meta.ndocs, snap->meta.sum_dl}, .b = {c->b[1] && RecoveryInProgress()}};
		}
		else if (sub == 1 || sub == 2)
		{
			Datum		v[20];
			const bool *nl = (const bool *) c->p[3];

			pg_form_datums((const uint8 *) c->p[1], (const uint64 *) c->p[2], nl, (int) c->i[1], v);
			if (sub == 1)
				tuplestore_putvalues(((ReturnSetInfo *) ((FunctionCallInfo) c->p[0])->resultinfo)->setResult, ((ReturnSetInfo *) ((FunctionCallInfo) c->p[0])->resultinfo)->setDesc, v, (bool *) nl);
			else
				c->u[0] = (uint64) sift_result_row((FunctionCallInfo) c->p[0], v, (bool *) nl);
		}
		else if (sub == 3)
			index_close((Relation) c->p[0], c->b[0] ? RowExclusiveLock : AccessShareLock);
		else if (sub == 4)
		{
			c->b[0] = !ConditionalLockPage((Relation) c->p[0], SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
			if (!c->b[0])
				UnlockPage((Relation) c->p[0], SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
		}
		else if (sub == 5)
		{
			FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];
			Relation	idx = worker_open_pg(PG_GETARG_OID(0));
			SiftDirSnapshot *snap;

			if (idx == NULL)
			{
				*c = (Bm25PgCall) {.b = {true}};
				return;
			}
			if (c->b[0])
			{
				if (idx->rd_rel->relkind != RELKIND_INDEX)
				{
					relation_close(idx, AccessShareLock);
					*c = (Bm25PgCall) {.b = {false, true}};
					return;
				}
				snap = sift_dir_read(idx);
				*c = (Bm25PgCall) {.p = {fcinfo, (void *) (sift_job_name(snap->meta.maint_ok_job) ? sift_job_name(snap->meta.maint_ok_job) : "")}, .i = {0, snap->meta.maint_ok_at, snap->meta.maint_ok_ms}, .u = {snap->meta.failures_total}};
				relation_close(idx, AccessShareLock);
			}
			else
			{
				int			sealed = 0;
				uint32		fails;
				bool		in_rec = RecoveryInProgress(), busy = !in_rec && sift_maintenance_busy(idx);
				static char msg[SIFT_MAINT_ERRMSG_LEN];

				snap = sift_dir_read(idx);
				for (int i = 0; i < snap->nsegs; i++)
					sealed += snap->segs[i].kind == SIFT_SEG_WBUF_SEALED;
				fails = snap->meta.flags & SIFT_META_FAILURES_MASK;
				memcpy(msg, snap->meta.maint_errmsg, sizeof(msg));
				msg[sizeof(msg) - 1] = '\0';
				*c = (Bm25PgCall) {.p = {fcinfo, (void *) unpack_sql_state(snap->meta.maint_errcode), pg_verifymbstr(msg, strlen(msg), true) ? (void *) msg : (void *) "(unreadable)"}, .i = {0, 0, snap->meta.maint_failed_at, fails ? snap->meta.maint_requested_at + backoff_ms(&snap->meta) * INT64CONST(1000) : 0}, .u = {(uint64) snap->nsegs, (uint64) sealed, fails}, .b = {false, in_rec, busy}};
				relation_close(idx, AccessShareLock);
			}
		}
		else if (sub == 6)
			sift_seg_walk((SiftSegment *) c->p[0], (const SiftScoreRef *) c->p[1], c->b[0], (SiftSegStats *) c->p[2], (SiftWalkVisit) c->p[3], c->p[4]);
		else if (sub == 7)
		{
			if (c->b[1])
			{
				FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];
				Oid			oid = PG_GETARG_OID(0);
				bool		heap = PG_GETARG_BOOL(1), is_col = sift_col_is_index_oid(oid);

				*c = (Bm25PgCall) {.u = {is_col ? (uint64) sift_col_verify(fcinfo) : 0, oid}, .b = {is_col, heap}};
			}
			else
			{
				Oid			oid = (Oid) c->u[0];
				Relation	idx;
				Bm25VerifyWrap *bv;

				sift_inspect_expect(sift_rel_must_exist(oid), "sift", NULL);
				sift_check_maintain(oid);
				idx = open_bm25_rel(oid, NULL);
				sift_check_maintain(RelationGetRelid(idx));
				bv = palloc0(sizeof(*bv));
				bv->index = idx;
				bv->rs_vctx = c->p[1];
				sift_f1_verify_run((SiftCheck *) c->p[0], idx, c->b[0], &bm25_vops, bv, &bv->snap, &bv->seg, &bv->cxt, &bv->snapshot, &bv->errctx);
				index_close(idx, AccessShareLock);
			}
		}
		else if (sub == 8)
		{
			Relation	idx = (Relation) c->p[0], heap = table_open(IndexGetRelation(RelationGetRelid(idx), false), AccessShareLock);
			IndexInfo  *info = BuildIndexInfo(idx);
			HeapScanWrap hw = {.index = idx, .rs_ctx = c->p[3]};

			sift_bm25_doc_keys(idx, &hw.keys, (MemoryContext) c->p[2]);
			hw.rowcx = sift_mem_allocset_create((MemoryContext) c->p[2], "sift verify heap row");
			info->ii_Concurrent = true;
			table_index_build_scan(heap, idx, info, true, false, heap_check_tramp, &hw, table_beginscan_strat(heap, (Snapshot) c->p[1], 0, NULL, true, false));
			MemoryContextDelete(hw.rowcx);
			table_close(heap, AccessShareLock);
		}
		else if (sub == 9)
			*c = (Bm25PgCall) {.u = {((const SiftDirSnapshot *) c->p[0])->meta.ndocs, ((const SiftDirSnapshot *) c->p[0])->meta.sum_dl}};
	}
#ifdef SIFT_TESTING
	else if (op == 32)
	{
		FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];

		if (sub == 0)
		{
			int			k = (int) c->i[1];

			if (k == 0)
				c->p[1] = sift_test_open_index_am(PG_GETARG_OID(0), c->b[0] ? RowExclusiveLock : AccessShareLock, "sift");
			else if (k == 1)
			{
				Relation	idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);

				if (idx->rd_rel->relam != sift_catalog()->am)
				{
					index_close(idx, RowExclusiveLock);
					ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift BM25 index", RelationGetRelationName(idx))));
				}
				*c = (Bm25PgCall) {.p = {fcinfo, idx}, .b = {sift_store_meta_upgrade_bm25_f21(idx)}};
			}
			else if (k == 2 || k == 3)
			{
				struct varlena *v = k == 2 ? PG_GETARG_BYTEA_PP(0) : PG_GETARG_TEXT_PP(1);

				*c = (Bm25PgCall) {.p = {fcinfo, VARDATA_ANY(v)}, .u = {VARSIZE_ANY_EXHDR(v)}};
			}
			else if (k == 4)
				*c = (Bm25PgCall) {.i = {0, 0, PG_GETARG_INT32(1)}, .u = {(uint64) PG_GETARG_INT64(0)}};
			else if (k == 5)
			{
				Relation	idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
				text	   *q = PG_GETARG_TEXT_PP(1);
				Datum	   *el;
				int			n;
				ItemPointerData *tids;

				InitMaterializedSRF(fcinfo, 0);
				deconstruct_array(PG_GETARG_ARRAYTYPE_P(2), TIDOID, sizeof(ItemPointerData), false, TYPALIGN_SHORT, &el, NULL, &n);
				tids = palloc(Max(n, 1) * sizeof(ItemPointerData));
				for (int i = 0; i < n; i++)
					tids[i] = *DatumGetItemPointer(el[i]);
				*c = (Bm25PgCall) {.p = {fcinfo, idx, VARDATA_ANY(q), tids}, .i = {0, 0, n, PG_GETARG_INT64(3)}, .u = {VARSIZE_ANY_EXHDR(q), (uint64) PG_GETARG_INT32(4)}};
			}
			else if (k == 6)
				c->u[0] = (uint64) PointerGetDatum(cstring_to_text((const char *) c->p[0]));
			else if (k == 7)
			{
				bytea	   *b = palloc(VARHDRSZ + (Size) c->u[0]);

				SET_VARSIZE(b, VARHDRSZ + (Size) c->u[0]);
				memcpy(VARDATA(b), c->p[0], (Size) c->u[0]);
				c->u[0] = (uint64) PointerGetDatum(b);
			}
		}
		else if (sub == 1)
		{
			bytea	   *b = PG_GETARG_BYTEA_PP(0);
			Size		len = VARSIZE_ANY_EXHDR(b);
			SiftTermInfo info = {.flags = PG_GETARG_INT32(1), .df = PG_GETARG_INT32(2), .codec_len = PG_GETARG_INT32(3), .nnib = PG_GETARG_INT32(4), .post_len = len};
			uint8	   *blob = MemoryContextAllocAligned(CurrentMemoryContext, len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, MCXT_ALLOC_ZERO), *tf = palloc(SIFT_GRP_MAXTIDS + SIFT_KERN_PAD);
			SiftPostingCursor *pc;
			sift_cur   *cur;
			const sift_grp *g;
			uint64		posts = 0, tfsum = 0, grps = 0;

			memcpy(blob, VARDATA_ANY(b), len);
			pc = sift_post_open_blob(&info, blob, CurrentMemoryContext);
			cur = sift_post_cursor(pc);
			while ((g = sift_next(cur)) != NULL)
			{
				uint64		cnt = sift_grp_count(g);

				if (cnt > SIFT_GRP_MAXTIDS || ++grps > Min(info.df, 1 << 24))
					SIFT_DAMAGE_DATA(NULL, errmsg("cursor does not end: group of %llu postings, group number %llu", (unsigned long long) cnt, (unsigned long long) grps));
				CHECK_FOR_INTERRUPTS();
				sift_post_group_tf(pc, tf);
				for (uint64 i = 0; i < cnt; i++)
					tfsum += tf[i];
				posts += cnt;
			}
			*c = (Bm25PgCall) {.u = {posts, tfsum}};
		}
		else if (sub == 2)
		{
			uint64	   *o = (uint64 *) c->p[1], us = 0, uh = 0;

			InitMaterializedSRF(fcinfo, 0);
			sift_uniq_persist_stats(&us, &uh);
			memcpy(o, &sift_facet_stats, sizeof(sift_facet_stats));
			{
				const uint64 tail[] = {
					sift_facet_f2_hits, sift_facet_f2_fallbacks, us, uh,
					sift_docdir_stats.loads, sift_docdir_stats.hits, sift_docdir_stats.bytes_read, sift_semi_cache_hits,
					sift_segcache_bytes(), sift_cache_total_bytes(), sift_segcache_stats.evicted, sift_segcache_stats.refused,
					sift_preagg_read_stats.source_traversals, sift_preagg_read_stats.gran_reads, sift_preagg_read_stats.payload_cache_hits,
					sift_preagg_read_stats.cell_allocs, sift_preagg_read_stats.cell_borrows, sift_preagg_read_stats.fold_scratch_allocs,
					sift_preagg_read_stats.whole_part_folds, sift_preagg_read_stats.lookup_qual_parses, sift_preagg_read_stats.lookup_qual_hits,
					sift_preagg_read_stats.stored_opens, sift_preagg_read_stats.stored_reuses, sift_preagg_read_stats.shared_pass_hits,
					sift_preagg_read_stats.shared_dim_hits, sift_preagg_read_stats.shared_dist_hits, sift_preagg_read_stats.shared_comp_hits,
					sift_preagg_read_stats.cell_pass_evals, sift_preagg_read_stats.worker_reduced_cells, sift_preagg_read_stats.worker_reduced_groups,
					sift_preagg_read_stats.spine_probe_hits, sift_preagg_read_stats.spine_probe_misses, sift_preagg_read_stats.rank_sort_skips,
					sift_preagg_read_stats.soa_cells_decoded, sift_preagg_read_stats.rollup_priced, sift_preagg_read_stats.rollup_priced_pages,
				};

				memcpy(o + 23, tail, sizeof(tail));
			}
			if (c->b[0])
			{
				sift_semi_cache_hits = 0;
				memset(&sift_facet_stats, 0, sizeof(sift_facet_stats));
				sift_facet_f2_hits = sift_facet_f2_fallbacks = 0;
				memset(&sift_docdir_stats, 0, sizeof(sift_docdir_stats));
				memset(&sift_segcache_stats, 0, sizeof(sift_segcache_stats));
				memset(&sift_preagg_read_stats, 0, sizeof(sift_preagg_read_stats));
			}
		}
		else if (sub == 3)
		{
			if (c->i[1] == 0)
			{
				Size		local = c->p[0] ? MemoryContextMemAllocated((MemoryContext) c->p[0], true) : 0;
				SiftBuildShared *sh = (SiftBuildShared *) c->p[2];

				if (c->p[1] != NULL)
					sift_memtrack_note((SiftMemTracker *) c->p[1], local);
				if (sh == NULL)
					sift_test_build_peak = Max(sift_test_build_peak, (int) Min((local + 1023) / 1024, INT_MAX));
				else
				{
					Size	   *parts = (Size *) ((char *) sh + sh->part_live_offset);
					int			kb;

					SpinLockAcquire(&sh->mutex);
					sh->parts_live = sh->parts_live - parts[c->i[2]] + local;
					parts[c->i[2]] = local;
					local = sh->parts_live + sift_spool_arena_used(sift_build_spool_arena(sh)) + sh->spool_offset + sift_spool_arena_size(0) + (sh->nparticipants - 1) * (sizeof(SiftBuildPart) + RANGE_QUEUE_BYTES);
					kb = sh->peak_kb = Max(sh->peak_kb, (int) Min((local + 1023) / 1024, INT_MAX));
					SpinLockRelease(&sh->mutex);
					sift_test_build_peak = Max(sift_test_build_peak, kb);
				}
			}
			else if (c->i[1] == 1)
				*c = (Bm25PgCall) {.i = {0, 0, sift_test_fail_merge}, .b = {sift_test_merge_participant()}};
			else if (c->i[1] == 2)
			{
				sift_test_merge_term = bm25_test_merge_term_cb;
				mem_watch_cb = (MemoryContextCallback) {.func = mem_watch_gone, .arg = c->p[0]};
				MemoryContextRegisterResetCallback((MemoryContext) c->p[0], &mem_watch_cb);
			}
			else
				ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to sift.test_fail_merge")));
		}
	}
#endif
}


SiftStatus
sift_bm25_pg_op(int32 op, Bm25PgCall *c, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (op < 10)
			exec_wbuf(op, c);
		else if (op < 20)
			bm25_pg_b_exec_maint(op, c);
		else if (op < 22)
			bm25_pg_b_exec_plan_a(op, c);
		else if (op < 30)
			bm25_pg_b_exec_plan_b(op, c);
		else
			exec_sql(op, c);
	}
	SIFT_HOST_CATCH();
	return st;
}

static void
stage_flush_all(void)
{
	Bm25PgCall	c = {0};

	bm25_pg_b_call(25, &c);
}

static bool
plan_on_conflict(const Plan *p)
{
	return p != NULL && IsA(p, ModifyTable) && ((const ModifyTable *) p)->onConflictAction != ONCONFLICT_NONE;
}

static bool
stmt_speculates(const PlannedStmt *ps)
{
	if (plan_on_conflict(ps->planTree))
		return true;
	foreach_ptr(Plan, sub, ps->subplans)
		if (plan_on_conflict(sub))
			return true;
	return false;
}

static void
stage_run(SIFT_RUN_PARAMS)
{
	bool		spec = stmt_speculates(qd->plannedstmt);

	stage_flush_all();
	pg_b_speculating += spec;
	PG_TRY();
	{
		if (prev_run)
			prev_run(SIFT_RUN_ARGS);
		else
			standard_ExecutorRun(SIFT_RUN_ARGS);
	}
	PG_FINALLY();
	{
		pg_b_speculating -= spec;
	}
	PG_END_TRY();
	stage_flush_all();
}

static void
stage_utility(PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc)
{
	stage_flush_all();
	if (prev_utility)
		prev_utility(ps, q, ro, cx, p, e, d, qc);
	else
		standard_ProcessUtility(ps, q, ro, cx, p, e, d, qc);
	stage_flush_all();
}

static void
stage_xact(XactEvent ev, void *arg)
{
	Bm25PgCall	c = {0};

	if (ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE)
	{
		bm25_pg_b_call(26, &c);
		if (c.b[0])
		{
			PushActiveSnapshot(GetTransactionSnapshot());
			stage_flush_all();
			PopActiveSnapshot();
		}
	}
	else if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_ABORT)
	{
		bm25_pg_b_call(27, &c);
		pg_b_speculating = 0;
	}
}

static void
stage_subxact(SubXactEvent ev, SubTransactionId mine, SubTransactionId parent, void *arg)
{
	Bm25PgCall	c = {.u = {mine, parent}, .b = {ev == SUBXACT_EVENT_COMMIT_SUB, ev == SUBXACT_EVENT_ABORT_SUB}};

	if (c.b[0] || c.b[1])
		bm25_pg_b_call(28, &c);
}

void
sift_wbuf_stage_init(void)
{
	prev_run = ExecutorRun_hook;
	ExecutorRun_hook = stage_run;
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = stage_utility;
	sift_xact_callback(stage_xact, NULL);
	sift_subxact_callback(stage_subxact, NULL);
}


#define BM25_SQL_DEF(fn, id) \
Datum \
fn(PG_FUNCTION_ARGS) \
{ \
	return pg_b_sql((id), fcinfo); \
}

#define BM25_SQL(fn, id) \
PG_FUNCTION_INFO_V1(fn); \
BM25_SQL_DEF(fn, id)

BM25_SQL_DEF(sift_segments, 4)
BM25_SQL_DEF(sift_index_info, 5)
BM25_SQL(sift_worker_state_dir, 6)
BM25_SQL(sift_worker_history_dir, 7)
BM25_SQL_DEF(sift_segment_postings, 8)
BM25_SQL_DEF(sift_verify, 9)
#ifdef SIFT_TESTING
BM25_SQL(sift_test_wbuf_walk_calls, 1)
BM25_SQL(sift_test_merge_work, 2)
BM25_SQL(sift_test_merge_claim, 3)
BM25_SQL(sift_test_wbuf_legacy_summary, 10)
BM25_SQL(sift_test_postings, 11)
BM25_SQL(sift_test_segment_parts, 12)
BM25_SQL(sift_test_attr_dump, 13)
BM25_SQL(sift_test_segment_formats, 14)
BM25_SQL(sift_test_bm25_upgrade_format, 15)
BM25_SQL(sift_test_blob_check, 16)
BM25_SQL(sift_test_term_blob, 17)
BM25_SQL(sift_test_blob_read, 18)
BM25_SQL(sift_test_posblk, 19)
BM25_SQL(sift_test_bridge_search, 20)
BM25_SQL(sift_test_read_stats, 21)
BM25_SQL(sift_test_wbuf_reads, 22)
BM25_SQL(sift_test_bm25_wbuf_seal, 23)

void
sift_test_bm25_spool_wait(void)
{
	if (!IsInParallelMode() && !IsParallelWorker())
		SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
}

void
sift_test_phase_wait(int phase)
{
	if (sift_test_phase_gate > 0)
		sift_test_hold(sift_test_phase_gate + phase);
}
#endif
