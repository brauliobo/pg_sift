/*
 * host_pg/bm25_pg_a_ext.c - Thin PG leaf primitives for BM25 Build, Extract,
 * and Parallel Ranges (Rust `r3_bm25_ffi::pg_a::{build*,build_ranges}`).
 */
#include "host_pg/bm25_pg_a.h"
#include "access/detoast.h"
#include "access/htup_details.h"
#include "access/toast_compression.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "pgstat.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/wait_event.h"
#include "bm25/build/int.h"
#include "bm25/deadkeys.h"
#include "bm25/dict/fst.h"
#include "bm25/estimate.h"
#include "bm25/prefix.h"
#include "bm25/runs/int.h"
#include "bm25/runs_int.h"
#include "bm25/wmemo.h"
#include "core/bounds.h"
#include "core/build_progress.h"
#include "core/compat.h"
#include "core/f1/store/store.h"
#include "core/format_ux.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/progress.h"
#include "core/spill_gate.h"
#include "core/sql/sql.h"

#define RANGE_MESSAGE_BYTES (RANGE_QUEUE_BYTES / 2)

extern SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e);
extern void bm25a_build_home_merge_progress(RunHome *h, bool set_cb, void (*cb) (uint64, uint64), uint64 *d, uint64 *t, uint64 add);
extern SiftStatus bm25a_build_par_adopt_runs_try(SiftParLeader *ldr, MemoryContext cxt, void (*emit) (void *, void *), void *ectx, SiftErrBuf *e);
extern SiftStatus bm25a_build_unique_part_read_try(SiftBuildShared *sh, int src, int part, SiftStatus (*cb) (void *, uint64, uint32, uint16), void *ctx, SiftErrBuf *e);
extern SiftStatus bm25a_extract_analyze_source_try(SiftAnalyzer *an, int len, SiftTextRead rcb, void *rarg, SiftTermEmit ecb, void *earg, uint32 *dl, SiftErrBuf *e);
extern SiftStatus bm25a_ranges_exec_write_try(SiftBuildShared *sh, ParallelContext *pcxt, Relation idx, SiftWriteTarget *wt, SiftRun **runs, int nr, bool spool, bool has_attrs, int ncuts, int writers, uint64 gen, const SiftScoreRef *sref, void *po, void (*pcb) (void *, uint64), void *parg, SiftSegEntry *entry, SiftErrBuf *e);

typedef struct BuildScanBridge
{
	void (*cb) (void *, uint32, uint16, Datum *, bool *, bool);
	void *ctx;
} BuildScanBridge;
static void build_scan_tramp(Relation idx, ItemPointer tid, Datum *vs, bool *ns, bool alive, void *st)
{
	BuildScanBridge *b = st;
	(void) idx;
	b->cb(b->ctx, ItemPointerGetBlockNumber(tid), ItemPointerGetOffsetNumber(tid), vs, ns, alive);
}
SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e)
{
	BuildScanBridge br = {cb, ctx};
	PG_TRY_LEAF(e, *rt = table_index_build_scan(h, idx, info, sh != NULL, prog, build_scan_tramp, &br, sh ? sift_table_beginscan_parallel(h, SCAN_OF(sh)) : NULL));
}
void bm25a_build_home_merge_progress(RunHome *h, bool set_cb, void (*cb) (uint64, uint64), uint64 *d, uint64 *t, uint64 add)
{
	if (set_cb)
	{
		h->merge_done = 0;
		h->merge_total = add;
		h->progress = cb;
	}
	*d = h->merge_done;
	*t = h->merge_total;
}
static const char *ufile(int s, int p)
{
	static char n[40];
	snprintf(n, sizeof(n), "sift-unique-%d-%d", s, p);
	return n;
}
static const char *rfile(int g, int r, char k)
{
	static char n[48];
	snprintf(n, sizeof(n), "sift-range-%d-%d-%c", g, r, k);
	return n;
}
static SiftSpoolRef *pk_slot(SiftBuildShared *sh, int s, int p) { return &((SiftSpoolRef *) ((char *) sh + sh->unique_offset))[s * sh->unique_partitions + p]; }
static void drop_run_files_cb(void *arg) { FileSetDeleteAll(arg); }
static void publish_dir_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page ex, void *arg)
{
	Bm25aCall *a = arg;
	int ns = (int) a->i[0];
	const SiftSegEntry *segs = a->p[1];
	(void) ex;
	m->next_gen = ns + 1;
	memcpy(d->segs, segs, ns * sizeof(SiftSegEntry));
	d->nsegs = ns;
	for (int i = 0; i < ns; i++)
	{
		m->ndocs += segs[i].ndocs;
		m->sum_dl += segs[i].sum_dl;
	}
}
SiftStatus bm25a_build_par_adopt_runs_try(SiftParLeader *ldr, MemoryContext cxt, void (*emit) (void *, void *), void *ectx, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		SiftBuildShared *sh = ldr->shared;
		SiftBuildPart *parts = ldr->parts;
		int nw = ldr->pcxt->nworkers_launched;
		ConditionVariablePrepareToSleep(&sh->scan_cv);
		for (;;)
		{
			bool done;
			SpinLockAcquire(&sh->mutex);
			done = sh->nscanned == nw;
			SpinLockRelease(&sh->mutex);
			if (done)
				break;
			ConditionVariableSleep(&sh->scan_cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		}
		ConditionVariableCancelSleep();
		sift_read_parallel_messages();
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN_DONE);
		for (int w = 0; w < nw; w++)
		{
			SiftSpoolArena *ar = sift_build_spool_arena(sh);
			SiftSpool *mf = sift_spool_open(ar, &sh->fileset.fs, sift_run_file(w, -1), parts[w].runs);
			for (int i = 0; i < parts[w].nruns; i++)
			{
				SiftBuildRun m;
				SiftRun *r;
				sift_spool_read(mf, &m, sizeof(m));
				r = MemoryContextAlloc(cxt, offsetof(SiftRun, sum_fdl) + (Size) m.nfields * sizeof(uint64));
				*r = (SiftRun) {.ndocs = m.ndocs, .sum_dl = m.sum_dl, .trailer = m.trailer, .maxdf = m.maxdf, .maxblob = m.maxblob, .dict = m.dict, .fileset = &sh->fileset.fs, .worker = w, .id = m.id, .arena = ar, .storage = m.storage, .nfields = m.nfields};
				memcpy(r->sum_fdl, m.sum_fdl, (Size) m.nfields * sizeof(uint64));
				emit(ectx, r);
			}
			sift_spool_close(mf);
			sift_spool_delete(ar, &sh->fileset.fs, sift_run_file(w, -1), parts[w].runs);
		}
#ifdef SIFT_TESTING
		sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
#endif
	}
	SIFT_HOST_CATCH();
	return st;
}
typedef struct Bm25aKeyRow
{
	uint64 key;
	ItemPointerData tid;
} Bm25aKeyRow;

SiftStatus bm25a_build_unique_part_read_try(SiftBuildShared *sh, int src, int part, SiftStatus (*cb) (void *, uint64, uint32, uint16), void *ctx, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		SiftSpoolRef ref = *pk_slot(sh, src, part);
		SiftSpool *sp = sift_spool_open(sift_build_spool_arena(sh), &sh->fileset.fs, ufile(src, part), ref);
		for (uint64 pos = 0; pos < ref.len; pos += sizeof(Bm25aKeyRow))
		{
			Bm25aKeyRow row;
			sift_spool_read(sp, &row, sizeof(row));
			cb(ctx, row.key, ItemPointerGetBlockNumber(&row.tid), ItemPointerGetOffsetNumber(&row.tid));
		}
		sift_spool_close(sp);
		sift_spool_delete(sift_build_spool_arena(sh), &sh->fileset.fs, ufile(src, part), ref);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus bm25a_extract_analyze_source_try(SiftAnalyzer *an, int len, SiftTextRead rcb, void *rarg, SiftTermEmit ecb, void *earg, uint32 *dl, SiftErrBuf *e)
{
	uint8 buf[BLCKSZ];
	PG_TRY_LEAF(e, *dl = sift_analyze_source(an, len, rcb, rarg, buf, BLCKSZ, ecb, earg));
}

typedef struct RangeSend
{
	shm_mq_handle *mq;
	Size used;
	char buf[RANGE_MESSAGE_BYTES];
} RangeSend;
typedef struct RangeRecv
{
	shm_mq_handle *mq;
	Size left;
	const char *at;
} RangeRecv;
static shm_mq *rqueue(SiftBuildShared *sh, int w) { return (shm_mq *) ((char *) sh + sh->queue_offset + (Size) w * RANGE_QUEUE_BYTES); }
static void rsend_flush(RangeSend *s)
{
	if (shm_mq_send(s->mq, s->used, s->buf, false, true) != SHM_MQ_SUCCESS)
		ereport(ERROR, (errcode(ERRCODE_CONNECTION_FAILURE), errmsg("posting range receiver detached")));
	s->used = 0;
}
static void rsend_bytes(void *arg, const void *data, Size len)
{
	RangeSend *s = arg;
	const char *p = data;
	while (len > 0)
	{
		Size n = Min(len, sizeof(s->buf) - s->used);
		memcpy(s->buf + s->used, p, n);
		s->used += n;
		p += n;
		len -= n;
		if (s->used == sizeof(s->buf))
			rsend_flush(s);
	}
}
static void rsend_term(void *arg, const char *t, int l, const SiftTermInfo *info)
{
	uint8 b = l;
	rsend_bytes(arg, &b, 1);
	rsend_bytes(arg, t, l);
	rsend_bytes(arg, info, sizeof(*info));
	if ((info->flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS))
		rsend_bytes(arg, info->inline_pos, info->pos_len);
}
static void rrecv_bytes(void *arg, void *data, Size len)
{
	RangeRecv *r = arg;
	char *d = data;
	while (len > 0)
	{
		Size n;
		if (r->left == 0)
		{
			void *ch;
			CHECK_FOR_INTERRUPTS();
			if (shm_mq_receive(r->mq, &r->left, &ch, false) != SHM_MQ_SUCCESS)
				ereport(ERROR, (errcode(ERRCODE_CONNECTION_FAILURE), errmsg("posting range sender detached")));
			r->at = ch;
		}
		n = Min(len, r->left);
		memcpy(d, r->at, n);
		r->at += n;
		r->left -= n;
		d += n;
		len -= n;
	}
}
static void rwrite_terms(SiftBuildShared *sh, Relation idx, int i, SiftSegmentWriter *rw, Size budget)
{
	SiftBuildRanges *rg = &sh->ranges;
	const SiftTermCut *lo = i > 0 ? &rg->cut[i - 1] : NULL, *hi = i < rg->nranges - 1 ? &rg->cut[i] : NULL;
	sift_phase_visit(sift_resource_id(bm25_build_partition, write_terms_visits, count));
	if (rg->nsegs == 0)
	{
		SiftSpool *off = sift_spool_open(sift_build_spool_arena(sh), &sh->fileset.fs, rfile(rg->gen, 0, 's'), rg->starts);
		Size nb = rg->nruns * sizeof(uint64);
		uint64 *st = palloc(nb);
		SiftRun **rs = palloc(rg->nruns * sizeof(SiftRun *));
		sift_spool_seek(off, i * nb);
		sift_spool_read(off, st, nb);
		sift_spool_close(off);
#ifdef SIFT_TESTING
		rg->range[i].start_bytes = nb;
#endif
		for (int k = 0; k < rg->nruns; k++)
		{
			rs[k] = palloc0(sizeof(SiftRun));
			rs[k]->fileset = &sh->fileset.fs;
			rs[k]->worker = rg->run[k].worker;
			rs[k]->id = rg->run[k].id;
			rs[k]->arena = sift_build_spool_arena(sh);
			rs[k]->storage = rg->run[k].storage;
		}
		sift_runs_write_range(rs, rg->nruns, budget, st, lo, hi, rw);
		return;
	}
	{
		SiftSegment *segs[MAX_MERGE_FANIN];
		for (int s = 0; s < rg->nsegs; s++)
			segs[s] = sift_seg_open_once(idx, &rg->seg[s], CurrentMemoryContext);
		sift_segs_write_range(segs, rg->nsegs, budget, lo, hi, rw);
		for (int s = 0; s < rg->nsegs; s++)
			sift_seg_close(segs[s]);
	}
}
static void rclose_ent(SiftBuildShared *sh, int g, int i, SiftSpool *ent)
{
	bool last = true;
	sift_spool_close(ent);
	if (sh->ranges.external_fst)
	{
		SpinLockAcquire(&sh->mutex);
		last = sh->ranges.range[i].ent_read;
		sh->ranges.range[i].ent_read = true;
		SpinLockRelease(&sh->mutex);
	}
	if (last)
		sift_spool_delete(sift_build_spool_arena(sh), &sh->fileset.fs, rfile(g, i, 'e'), sh->ranges.range[i].ent);
}
static bool rwait_pred(SiftBuildShared *sh, int kind, int arg)
{
	bool ok = false;
	SpinLockAcquire(&sh->mutex);
	if (kind == 0)
		ok = sh->ranges.gen > arg || sh->ranges.closed;
	else if (kind == 1)
		ok = sh->unique_sources > 0;
	else if (kind == 2)
		ok = sh->unique_done == sh->unique_partitions;
	else if (kind == 3)
		ok = sh->ranges.range[arg].fin;
	else if (kind == 4)
		ok = sh->ranges.fst_finished;
	else if (kind == 5)
		ok = sh->ranges.stream_done == arg;
	SpinLockRelease(&sh->mutex);
	return ok;
}
static void rwait(SiftBuildShared *sh, int kind, int arg)
{
	ConditionVariablePrepareToSleep(&sh->ranges.cv);
	while (!rwait_pred(sh, kind, arg))
		ConditionVariableSleep(&sh->ranges.cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	ConditionVariableCancelSleep();
}
SiftStatus bm25a_ranges_exec_write_try(SiftBuildShared *sh, ParallelContext *pcxt, Relation idx, SiftWriteTarget *wt, SiftRun **runs, int nr, bool spool, bool has_attrs, int ncuts, int writers, uint64 gen, const SiftScoreRef *sref, void *po, void (*pcb) (void *, uint64), void *parg, SiftSegEntry *entry, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		SiftBuildRanges *rg = &sh->ranges;
		MemoryContext cx;
		SiftSegmentWriter *sw;
		(void) po;
		if (spool && !has_attrs)
			sift_ranges_publish(sh, ncuts, writers, false);
		cx = sift_mem_allocset_create(CurrentMemoryContext, "sift segment write");
		sw = sift_runs_write_docs(runs, nr, sh->budget * (Size) sh->nparticipants, wt, gen, sref, cx, pcb, parg);
		if (!spool)
		{
			RangeRecv *rv;
			writers = Min(writers, ncuts + 1);
			rv = MemoryContextAllocZero(cx, writers * sizeof(*rv));
			for (int w = 0; w < writers; w++)
			{
				shm_mq *mq = shm_mq_create(rqueue(sh, w), RANGE_QUEUE_BYTES);
				shm_mq_set_receiver(mq, MyProc);
				rv[w].mq = shm_mq_attach(mq, pcxt->seg, pcxt->worker[w].bgwhandle);
			}
			sift_segw_finish_docs(sw);
			sift_ranges_publish(sh, ncuts, writers, true);
			for (int i = 0; i < rg->nranges; i++)
			{
				RangeRecv *r = &rv[i % rg->writers];
				uint8 len;
				rrecv_bytes(r, &len, 1);
				while (len > 0)
				{
					char term[SIFT_MAX_TERM_BYTES];
					SiftTermInfo info;
					rrecv_bytes(r, term, len);
					rrecv_bytes(r, &info, sizeof(info));
					sift_segw_receive_term(sw, term, len, &info, rrecv_bytes, r);
#ifdef SIFT_TESTING
					sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + info.df);
#endif
					rrecv_bytes(r, &len, 1);
				}
			}
			rwait(sh, 5, rg->writers);
			for (int w = 0; w < rg->writers; w++)
				shm_mq_detach(rv[w].mq);
			sift_runs_close(runs, nr);
			sift_segw_finish(sw, entry);
		}
		else
		{
			if (has_attrs)
			{
				sift_segw_finish_docs(sw);
				sift_ranges_publish(sh, ncuts, writers, false);
			}
			sift_ranges_stitch(sh, idx, sw, entry);
			sift_runs_close(runs, nr);
		}
		sift_spool_delete(sift_build_spool_arena(sh), &sh->fileset.fs, rfile(rg->gen, 0, 's'), rg->starts);
		MemoryContextDelete(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus bm25a_leaf_build(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0 && ((Relation) a->p[0])->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(a->p[0]))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift indexes require a heap or sift_table table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
		else if (op == 1)
			a->f[0] = ((Relation) a->p[0])->rd_rel->reltuples;
		else if (op == 2)
		{
			a->i[0] = ((IndexInfo *) a->p[0])->ii_ParallelWorkers;
			a->b[0] = ((IndexInfo *) a->p[0])->ii_Concurrent;
		}
		else if (op == 3)
		{
			RelFileLocator *l = &((Relation) a->p[0])->rd_locator;
			sift_segcache_drop_file(l);
			sift_prefix_drop_file(l);
			sift_deadkeys_drop_file(l);
			sift_wide_memo_drop_file(l);
			sift_estimate_drop_file(l);
		}
		else if (op == 4)
		{
			sift_progress_build(a->p[0], a->p[1], "scan");
			if (a->f[0] > 0)
				sift_progress_build_phase("scan", a->f[0]);
			sift_build_heap_total(a->p[0]);
		}
		else if (op == 5 && !a->b[0])
		{
			pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, a->i[0]);
#ifdef SIFT_TESTING
			if (a->i[0] == PHASE_SCAN)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN);
			else if (a->i[0] == PHASE_SPILL)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SPILL);
			else if (a->i[0] == PHASE_MERGE)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE);
			else if (a->i[0] == PHASE_WRITE)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_WRITE);
#endif
		}
		else if (op == 6)
		{
			sift_progress_build_rows(a->u[0]);
			pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (int64) a->u[0]);
		}
		else if (op == 7 && !a->b[0] && a->u[1] > 0)
		{
			int ps[] = {PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE};
			int64 vs[] = {PHASE_MERGE, (int64) a->u[1], (int64) Min(a->u[0], a->u[1])};
			sift_progress_build_phase("spill_merge", a->u[1]);
			sift_progress_build_count(Min(a->u[0], a->u[1]), a->u[1]);
			pgstat_progress_update_multi_param(3, ps, vs);
#ifdef SIFT_TESTING
			if (a->u[0] == PROGRESS_DOCS && a->u[0] < a->u[1])
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE_PROGRESS);
			if (a->u[0] == a->u[1])
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE_DONE);
#endif
		}
		else if (op == 8 && a->b[0] && !a->b[1])
		{
			uint64 wd = a->u[0], wn = a->u[1] + a->u[3], wb = a->u[2];
			int ps[] = {PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE};
			int64 vs[] = {PHASE_WRITE, (int64) wd, (int64) wn, (int64) wb, (int64) ((double) wn * wb / Max(wd, 1))};
			if (a->b[2])
				sift_progress_build_phase("write", wd);
			else
				sift_progress_build_count(wn, wd);
			pgstat_progress_update_multi_param(5, ps, vs);
#ifdef SIFT_TESTING
			if (!a->b[2] && a->u[3] == PROGRESS_DOCS)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_WRITE_PROGRESS);
#endif
		}
		else if (op == 10)
		{
			sift_progress_build_end();
			if (sift_ux_should_emit_build(a->i[1], (uint64) a->f[0], false, false))
			{
				char c[SIFT_UX_QUANTITY], t[SIFT_UX_QUANTITY], s[SIFT_UX_QUANTITY];
				ereport(NOTICE, (errmsg("sift index \"%s\": built %s docs in %s (%s, %d segments, Format %u.%u)", RelationGetRelationName((Relation) a->p[0]), sift_fmt_count(c, sizeof(c), (uint64) a->f[0]), sift_fmt_duration(t, sizeof(t), a->i[1]), sift_fmt_bytes(s, sizeof(s), (uint64) RelationGetNumberOfBlocks((Relation) a->p[0]) * BLCKSZ), (int) a->i[0], SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR)));
			}
		}
		else if (op == 22)
		{
			Relation idx = a->p[0];
			a->u[0] = 12 * BLCKSZ;
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
				if (getBaseType(TupleDescAttr(RelationGetDescr(idx), i)->atttypid) == JSONBOID)
					a->u[0] = 256 * 1024;
		}
		else if (op == 23)
		{
			Relation idx = a->p[0];
			const SiftDocKeys *k = a->p[1];
			const Datum *vs = a->p[2];
			const bool *ns = a->p[3];
			int nv = 0;
			a->b[0] = false;
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
			{
				struct varlena *d;
				if (ns[i])
					continue;
				if (OidIsValid(k->out[i].fn_oid))
				{
					a->b[0] = true;
					break;
				}
				d = (struct varlena *) DatumGetPointer(vs[i]);
				if (VARATT_IS_EXTERNAL_INDIRECT(d))
				{
					struct varatt_indirect ind;
					VARATT_EXTERNAL_GET_POINTER(ind, d);
					d = ind.pointer;
				}
				((Size *) a->p[4])[nv] = toast_raw_datum_size(PointerGetDatum(d));
				((bool *) a->p[6])[nv] = VARATT_IS_EXTERNAL(d) || VARATT_IS_COMPRESSED(d);
				((Size *) a->p[5])[nv] = ((bool *) a->p[6])[nv] ? toast_datum_size(PointerGetDatum(d)) : 0;
				nv++;
			}
			a->i[0] = nv;
		}
		else if (op == 24)
		{
			SiftOptions opts = *sift_index_options(a->p[0]);
			SiftWriteTarget *wt = sift_wt_begin(a->p[0], a->b[0] ? SIFT_WRITE_INIT : SIFT_WRITE_BULK);
			if (!a->b[0])
				sift_wt_bulk_pages(wt, (Size) a->u[0]);
			sift_store_init_meta(wt, &opts, (uint32) a->u[1], a->p[1]);
			a->p[2] = wt;
		}
		else if (op == 26)
		{
			sift_progress_build_phase("publish", 0);
			sift_dir_update(a->p[0], &(SiftDirChange) {.fn = publish_dir_cb, .arg = a, .nadd = (int) a->i[0], .extra = InvalidBuffer});
		}
		else if (op == 27)
		{
			IndexBuildResult *r = palloc0(sizeof(IndexBuildResult));
			r->heap_tuples = a->f[0];
			r->index_tuples = a->f[1];
			a->p[0] = r;
		}
		else if (op == 28)
		{
			MemoryContext cx = a->p[0];
			RunHome *h = MemoryContextAllocZero(cx, sizeof(RunHome));
			if (a->p[1] == NULL)
			{
				MemoryContextCallback *cb = MemoryContextAlloc(cx, sizeof(*cb));
				h->fileset = MemoryContextAlloc(cx, sizeof(FileSet));
				FileSetInit(h->fileset);
				*cb = (MemoryContextCallback) {.func = drop_run_files_cb, .arg = h->fileset};
				MemoryContextRegisterResetCallback(cx, cb);
			}
			else
			{
				SiftBuildShared *sh = a->p[1];
				*h = (RunHome) {.fileset = &sh->fileset.fs, .arena = sift_build_spool_arena(sh), .worker = (int) a->i[0], .resident_budget = (Size) a->u[0]};
			}
			a->p[2] = h;
		}
		else if (op == 29)
		{
			const SiftRun *r = a->p[0];
			Bm25aRunMeta *m = a->p[1];
			memset(m, 0, sizeof(*m));
			m->ndocs = r->ndocs;
			m->sum_dl = r->sum_dl;
			m->trailer = r->trailer;
			m->maxdf = r->maxdf;
			m->maxblob = r->maxblob;
			m->dict = r->dict;
			m->level = r->level;
			m->id = r->id;
			m->worker = r->worker;
			m->nfields = r->nfields;
			m->is_spilled = r->storage.mem < r->storage.len;
			m->resident_bytes = sift_spool_resident(r->storage);
			memcpy(m->sum_fdl, r->sum_fdl, (Size) r->nfields * sizeof(uint64));
		}
		else if (op == 30)
			((SiftRun *) a->p[0])->level = (int32) a->i[0];
		else if (op == 35)
		{
			int sub = (int) a->i[0];
			if (sub == 0 && a->p[1] != NULL)
			{
				SiftMemTracker *tr = MemoryContextAllocZero(a->p[0], sizeof(*tr));
				sift_mem_init_sub(tr, a->p[1], a->p[0], false, (Size) a->u[0]);
				a->p[2] = tr;
			}
			else if (sub == 1 && a->p[0] != NULL)
				sift_mem_assert_within(a->p[0]);
#ifdef SIFT_TESTING
			else if (sub == 0)
				mem_watch(a->p[0]);
			else if (sub == 2)
				mem_clear();
			else if (sub == 3)
				mem_track(a->p[0], (int) a->i[1]);
#endif
		}
		else if (op == 36)
		{
			IndexInfo *ii = a->p[2];
			const SiftBuildParLayoutC *lay = a->p[3];
			int nw = (int) a->i[0];
			SiftParLeader *ldr = sift_par_enter(ii->ii_Concurrent);
			if (sift_par_setup(ldr, "sift_build_worker", nw, lay->shared_size, mul_size(sizeof(SiftBuildPart), nw), NULL))
			{
				SiftBuildShared *sh = ldr->shared;
				int nest;
				MemSet(sh, 0, sizeof(*sh));
				sh->common = (SiftParCommon) {RelationGetRelid((Relation) a->p[0]), RelationGetRelid((Relation) a->p[1]), ii->ii_Concurrent};
				sh->nparticipants = (int) lay->participants;
				sh->scan_budget = (Size) a->u[0];
				sh->budget = lay->budget;
				sh->unique_offset = lay->unique_offset;
				sh->spool_offset = lay->spool_offset;
				sh->queue_offset = lay->queue_offset;
				sh->resident_budget = lay->resident_budget;
#ifdef SIFT_TESTING
				sh->part_live_offset = lay->parts_offset;
#endif
				sh->unique_partitions = (int) lay->partitions;
				MemSet((char *) sh + lay->unique_offset, 0, lay->spool_offset - lay->unique_offset);
				sift_spool_arena_init(sift_build_spool_arena(sh), lay->spool_budget);
				sh->f21 = a->b[0];
				ConditionVariableInit(&sh->ranges.cv);
				ConditionVariableInit(&sh->scan_cv);
				SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
				SpinLockInit(&sh->mutex);
				nest = NewGUCNestLevel();
				set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				table_parallelscan_initialize(a->p[0], SCAN_OF(sh), ldr->snapshot);
				AtEOXact_GUC(false, nest);
				if (sift_par_launch(ldr, "sift", a->p[1], nw, NULL))
				{
					a->p[4] = ldr;
					a->p[5] = sh;
					a->p[6] = ldr->pcxt;
				}
			}
		}
		else if (op == 37)
		{
			SiftParLeader *ldr = sift_par_enter(a->b[0]);
			a->u[0] = MAXALIGN(add_size(BUFFERALIGN(sizeof(SiftBuildShared)), table_parallelscan_estimate(a->p[0], ldr->snapshot)));
			a->u[1] = sizeof(SiftSpoolRef);
			sift_par_end(ldr);
		}
		else if (op == 40)
		{
			const SiftBuildShared *sh = a->p[0];
			const SiftParLeader *ldr = a->p[1];
			*(Bm25aSharedInfo *) a->p[2] = (Bm25aSharedInfo) {sh->nparticipants, sh->budget, sh->scan_budget, sh->resident_budget, sh->unique_partitions, sh->f21, ldr ? ldr->pcxt->nworkers_launched : 0, sh->reltuples, sh->indexed, sh->peak_kb};
		}
		else if (op == 41)
		{
			SiftBuildShared *sh = a->p[0];
			SpinLockAcquire(&sh->mutex);
			sh->reltuples += a->f[0];
			sh->indexed += a->f[1];
			SpinLockRelease(&sh->mutex);
		}
		else if (op == 42)
		{
			SiftBuildShared *sh = a->p[0];
			SiftBuildPart *pt = a->p[1];
			SiftRun **rs = a->p[2];
			int w = (int) a->i[0], nr = (int) a->i[1];
			SiftSpool *mf = sift_spool_shared(sift_build_spool_arena(sh), &sh->fileset.fs, sift_run_file(w, -1));
			for (int i = 0; i < nr; i++)
			{
				SiftRun *r = rs[i];
				SiftBuildRun m = {.storage = r->storage, .id = r->id, .ndocs = r->ndocs, .sum_dl = r->sum_dl, .trailer = r->trailer, .maxdf = r->maxdf, .maxblob = r->maxblob, .dict = r->dict, .nfields = r->nfields};
				memcpy(m.sum_fdl, r->sum_fdl, (Size) r->nfields * sizeof(uint64));
				sift_spool_write(mf, &m, sizeof(m));
			}
			*pt = (SiftBuildPart) {.nruns = nr, .runs = sift_spool_export(mf)};
		}
		else if (op == 43)
		{
			SiftParLeader *ldr = a->p[0];
			sift_par_wait(ldr);
#ifdef SIFT_TESTING
			sift_test_build_peak = Max(sift_test_build_peak, ((SiftBuildShared *) ldr->shared)->peak_kb);
#endif
			sift_par_end(ldr);
		}
		else if (op == 44)
		{
			SiftParWorker *w = palloc0(sizeof(*w));
			SiftBuildShared *sh;
			sift_par_worker_begin(w, a->p[1]);
			sh = w->shared;
			SharedFileSetAttach(&sh->fileset, a->p[0]);
			a->p[2] = w;
			a->p[3] = sh;
			a->p[4] = &((SiftBuildPart *) w->parts)[ParallelWorkerNumber];
			a->p[5] = w->heap;
			a->p[6] = w->index;
			a->p[7] = w->info;
			a->i[0] = ParallelWorkerNumber;
		}
		else if (op == 45)
		{
			SiftBuildShared *sh = a->p[0];
			sift_progress_checkpoint();
			SpinLockAcquire(&sh->mutex);
			sh->nscanned++;
			SpinLockRelease(&sh->mutex);
			ConditionVariableSignal(&sh->scan_cv);
		}
		else if (op == 47)
		{
			SiftBuildShared *sh = a->p[0];
			SiftSpool **slot = a->p[2];
			Bm25aKeyRow row;
			row.key = a->u[0];
			ItemPointerSet(&row.tid, (BlockNumber) a->u[1], (OffsetNumber) a->u[2]);
			if (*slot == NULL)
			{
				MemoryContext old = MemoryContextSwitchTo(a->p[1]);
				*slot = sift_spool_shared(sift_build_spool_arena(sh), &sh->fileset.fs, ufile((int) a->i[0], (int) a->i[1]));
				MemoryContextSwitchTo(old);
			}
			sift_spool_write(*slot, &row, sizeof(row));
		}
		else if (op == 48)
			*pk_slot(a->p[0], (int) a->i[0], (int) a->i[1]) = sift_spool_export(a->p[1]);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus bm25a_leaf_ranges(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftBuildShared *sh = a->p[0];
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;
		if (op == 0)
		{
			SpinLockAcquire(&sh->mutex);
			*(Bm25aRangesInfo *) a->p[1] = (Bm25aRangesInfo) {rg->gen, rg->closed, rg->nruns, rg->nsegs, rg->nranges, rg->writers, rg->stream, rg->external_fst, rg->writer_mem, rg->fst_estimate, IsParallelWorker(), ParallelWorkerNumber};
			SpinLockRelease(&sh->mutex);
		}
		else if (op == 1)
			rwait(sh, (int) a->i[0], (int) a->i[1]);
		else if (op == 2)
		{
			int sub = (int) a->i[0], arg = (int) a->i[1], r = 0;
			bool skip = false;
#ifdef SIFT_TESTING
			if (sub == 0 && sift_test_fail_merge > 0 && !sift_test_merge_participant())
			{
				a->i[2] = -1;
				skip = true;
			}
#endif
			if (!skip)
			{
				SpinLockAcquire(&sh->mutex);
				if (sub == 0)
					r = (rg->gen == arg && rg->next < rg->nranges) ? rg->next++ : -1;
				else if (sub == 1)
				{
					r = rg->gen == arg && rg->external_fst && !rg->fst_claimed;
					if (r)
						rg->fst_claimed = true;
				}
				else if (sub == 2)
					r = sh->unique_next++;
				else if (sub == 3)
					sh->unique_done++;
				else if (sub == 4)
					rg->closed = true;
				else if (sub == 5)
					r = rg->range[arg].fin;
				else if (sub == 6)
					r = rg->next > arg;
				else if (sub == 7)
					sh->unique_sources = arg;
				SpinLockRelease(&sh->mutex);
				if (sub == 3 || sub == 4 || sub == 7)
					ConditionVariableBroadcast(&rg->cv);
				a->i[2] = r;
			}
		}
		else if (op == 3)
		{
			bool fst = sh->f21;
#ifdef SIFT_TESTING
			if (sift_test_create_format1)
				fst = false;
			else if (sift_test_segfmt > 0)
				fst = Min(sift_test_segfmt, sh->f21 ? SIFT_SEGFMT_FMT11 : SIFT_WRITE_SEGFMT) >= SIFT_SEGFMT_F21;
#endif
			SpinLockAcquire(&sh->mutex);
			rg->gen++;
			rg->next = 0;
			rg->nranges = (int) a->i[0] + 1;
			rg->fst_claimed = rg->fst_finished = false;
			rg->writers = (int) a->i[1];
			rg->stream = a->b[0];
			rg->external_fst = fst && !a->b[0];
			rg->stream_done = 0;
			MemSet(rg->range, 0, sizeof(rg->range));
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
#ifdef SIFT_TESTING
			sift_test_range_pieces += rg->nranges;
#endif
		}
		else if (op == 4)
		{
			int g = (int) a->i[0], i = (int) a->i[1];
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift range"), old = MemoryContextSwitchTo(cx);
			SiftSpoolArena *ar = sift_build_spool_arena(sh);
			SiftSpool *post = sift_spool_shared(ar, &sh->fileset.fs, rfile(g, i, 'p'));
			SiftSpool *ent = sift_spool_shared(ar, &sh->fileset.fs, rfile(g, i, 'e'));
			SiftSegmentWriter *rw = sift_segw_begin_range(sift_sw_begin_spool(post), ent, &rg->ref, cx, sh->f21);
			sift_segw_spool(rw, sift_merge_term_bytes((Size) a->u[0]));
			rwrite_terms(sh, a->p[1], i, rw, (Size) a->u[0]);
			rg->range[i].post = sift_spool_export(post);
			rg->range[i].ent = sift_spool_export(ent);
			SpinLockAcquire(&sh->mutex);
			rg->range[i].nterms = sift_segw_range_terms(rw);
#ifdef SIFT_TESTING
			if (rg->nsegs == 0 && IsParallelWorker())
				rg->range[i].worker_postings = sift_segw_range_postings(rw);
#endif
			rg->range[i].fin = true;
			SpinLockRelease(&sh->mutex);
			MEM_SAMPLE();
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			ConditionVariableBroadcast(&rg->cv);
		}
		else if (op == 5)
		{
			int g = (int) a->i[0], nr;
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift range fst"), old = MemoryContextSwitchTo(cx);
			SiftSpoolArena *ar = sift_build_spool_arena(sh);
			SiftSpool *out = sift_spool_shared(ar, &sh->fileset.fs, rfile(g, 0, 'f'));
			SiftFstBuilder *fst = sift_fst_builder_stream(sift_sw_begin_spool(out));
			uint64 ord = 0;
			SpinLockAcquire(&sh->mutex);
			nr = rg->gen == g ? rg->nranges : 0;
			SpinLockRelease(&sh->mutex);
			for (int i = 0; i < nr; i++)
			{
				SiftSpool *ent;
				rwait(sh, 3, i);
				ent = sift_spool_open(ar, &sh->fileset.fs, rfile(g, i, 'e'), rg->range[i].ent);
				for (uint64 j = 0; j < rg->range[i].nterms; j++)
				{
					SiftTermInfo info;
					char term[SIFT_MAX_TERM_BYTES];
					int l = sift_segw_range_entry(ent, term, &info);
					sift_fst_builder_add(fst, term, l, ord++ / SIFT_DICT_BLOCK);
#ifdef SIFT_TESTING
					if (ord == 1)
						TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_FST_PROGRESS);
#endif
					if ((info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS))
						sift_spool_skip(ent, info.pos_len);
					if ((j & 1023) == 0)
						CHECK_FOR_INTERRUPTS();
				}
				rclose_ent(sh, g, i, ent);
			}
			rg->fst_estimate = sift_fst_builder_bytes(fst);
			sift_fst_builder_finish_stream(fst);
			rg->fst = sift_spool_export(out);
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			SpinLockAcquire(&sh->mutex);
			rg->fst_finished = true;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
		}
		else if (op == 6)
		{
			shm_mq *mq = rqueue(sh, ParallelWorkerNumber);
			RangeSend snd;
			shm_mq_set_sender(mq, MyProc);
			snd = (RangeSend) {.mq = shm_mq_attach(mq, a->p[2], NULL)};
			for (int i = ParallelWorkerNumber; i < rg->nranges; i += rg->writers)
			{
				MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift resident range"), old = MemoryContextSwitchTo(cx);
				SiftSegmentWriter *rw = sift_segw_begin_emit(sift_sw_begin_emit(rsend_bytes, &snd), rsend_term, &snd, &rg->ref, cx, sh->f21);
				rwrite_terms(sh, a->p[1], i, rw, rg->writer_mem);
				rsend_bytes(&snd, "", 1);
				if (snd.used > 0)
					rsend_flush(&snd);
				MemoryContextSwitchTo(old);
				MemoryContextDelete(cx);
			}
			shm_mq_detach(snd.mq);
			SpinLockAcquire(&sh->mutex);
			rg->stream_done++;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
		}
		else if (op == 7)
		{
			SiftSegReadPlan plan = {0};
			Size cand = sh->budget >= 2 * SIFT_MEM_MIN_MAINT_BYTES ? sh->budget - SIFT_MEM_MIN_MAINT_BYTES : 0;
			for (int i = 0; i < rg->nsegs; i++)
				sift_seg_read_plan_add(&plan, &rg->seg[i]);
			a->b[0] = sift_seg_read_plan_fits(&plan, cand);
		}
		else if (op == 8)
		{
			int g = (int) a->i[0], i = (int) a->i[1];
			SiftSpoolArena *ar = sift_build_spool_arena(sh);
			SiftSpool *post = sift_spool_open(ar, &sh->fileset.fs, rfile(g, i, 'p'), rg->range[i].post);
			SiftSpool *ent = sift_spool_open(ar, &sh->fileset.fs, rfile(g, i, 'e'), rg->range[i].ent);
#ifdef SIFT_TESTING
			if (rg->nsegs > 0 && i == 0)
				SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
#endif
			sift_segw_adopt_range(a->p[1], post, ent, rg->range[i].nterms, &rg->ref);
#ifdef SIFT_TESTING
			sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + rg->range[i].worker_postings);
#endif
			rclose_ent(sh, g, i, ent);
			sift_spool_delete(ar, &sh->fileset.fs, rfile(g, i, 'p'), rg->range[i].post);
		}
		else if (op == 9)
		{
			if (a->b[0])
			{
				SiftSpool *fst;
				rwait(sh, 4, 0);
				fst = sift_spool_open(sift_build_spool_arena(sh), &sh->fileset.fs, rfile((int) a->i[0], 0, 'f'), rg->fst);
				sift_segw_adopt_fst(a->p[1], fst, rg->fst_estimate);
			}
			sift_segw_finish(a->p[1], a->p[2]);
			if (a->b[0])
				sift_spool_delete(sift_build_spool_arena(sh), &sh->fileset.fs, rfile((int) a->i[0], 0, 'f'), rg->fst);
		}
		else if (op == 10)
		{
			SiftRun **rs = a->p[1];
			int nr = (int) a->i[0], wr = (int) a->i[1];
			a->b[1] = sift_runs_splittable(rs, nr);
			a->u[1] = sift_runs_reader_mem(nr);
			if (a->b[1] && wr > 0)
			{
				SiftRunPlan pl = {.cuts = rg->cut};
				int nc = sift_runs_cuts(rs, nr, TEST_KNOB(sift_test_range_bytes, RANGE_BYTES), Min(MAX_RANGES, RANGES_PER_PARTICIPANT * (a->b[0] ? sh->nparticipants : wr)), &pl, rfile(rg->gen + 1, 0, 's'));
				a->i[2] = nc;
				if (nc > 0)
				{
					for (int i = 0; i < nr; i++)
					{
						rg->run[i].worker = rs[i]->worker;
						rg->run[i].id = rs[i]->id;
						rg->run[i].storage = rs[i]->storage;
					}
					rg->starts = pl.starts;
					rg->nruns = nr;
					rg->nsegs = 0;
					rg->writer_mem = (Size) a->u[0];
					rg->ref = *(const SiftScoreRef *) a->p[2];
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
