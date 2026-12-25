/*
 * src/host_pg/f1_pg_maint.c - Thin PG leaf shims, maint_col_ops vtable, and SQL/worker entrypoints for Format 1 maintenance
 * (all orchestration lives in rust/crates/sift-ffi/src/r3_f1_bm_ffi/maint/{ops,sql_worker}.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/f1/tomb/dv.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "access/parallel.h"
#include "access/xlog.h"
#include "commands/vacuum.h"
#include "common/int.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "postmaster/autovacuum.h"
#include "storage/lock.h"
#include "storage/procarray.h"
#include "utils/resowner.h"
#include "col/f1/maint/int.h"
#include "col/f1/order/bound.h"
#include "col/f1/wbuf.h"
#include "col/track_hear.h"
#include "core/cmp.h"
#include "core/explain.h"
#include "core/f1/dirpart.h"
#include "core/f1/live/live.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/options.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/subxact.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
extern uint32_t sift_r3_f1_made_ring_slot(void);
extern void *sift_cpg_dv_settle_rs(DvSettle *st);
extern SiftDvRec *sift_cpg_dv_settle_rec(DvSettle *st);
extern void sift_cpg_mnt_roots_check_commit(Relation index, Relation heap, uint64 *gens, int ngens, uint64 nd);
extern void sift_cpg_mnt_reap_begin(CpgCall *c);
extern void sift_cpg_mnt_reap_end(void *state);
extern bool maint_scope_refill(Relation index, bool report);
extern bool maint_scope_merge_step(Relation index, bool force);
typedef struct R3Adopt {
	int			n;
	uint64	   *gens;
	SiftSegEntry *neu;
	uint8		(*lo)[SIFT_BOUND_BYTES];
} R3Adopt;
typedef struct R3DvWalkState {
	Relation	index;
	SiftTombLog *log;
	DvSettle   *st;
	SiftTombWalk w;
	SiftTomb	buf[SIFT_TOMB_CAP];
	SiftTomb   *cur;
	uint32		cur_n;
	TransactionId hz;
} R3DvWalkState;
typedef struct R3StampChg {
	uint64		gen;
	SiftXStamp	stamp;
} R3StampChg;
typedef struct R3ExtRow {
	const char *what;
	uint64		gen;
	BlockNumber start;
	uint64		nblocks;
	bool		pending;
} R3ExtRow;
typedef struct R3ExtRows {
	R3ExtRow   *row;
	int			n,
				max;
} R3ExtRows;
typedef struct R3Space {
	int64		used,
				reusable,
				pending,
				largest;
	int			extents;
	uint64		tail_end,
				tail_gen;
	const char *tail_what;
} R3Space;
typedef struct PromotePrepC {
	MemoryContext cx,
				old_cx;
	SiftWriteTarget *wt;
	SiftCWbufStream *st;
	const SiftColSchema *schema;
	const void *policy;
	SiftCPaggSpec *pagg;
	SiftColFill *fill;
	uint16		s_flags;
	bool		is_index,
				key_cut;
	const int  *cut;
	int			ncut;
	uint32		unit_floor,
				aim;
	Size		budget;
	SiftColBatch *ba;
	SiftSegEntry *neu0;
	int			nb,
				fmt;
	void	   *ctx_state;
} PromotePrepC;
typedef struct PromoteState {
	Relation	index;
	const SiftSegEntry *s;
	MemoryContext cx;
	const SiftColRel *r;
	SiftSegEntry neu[1 + SIFT_SCOPE_MAX];
	int			nneu,
				nb;
	uint64		records;
	TimestampTz start;
	SiftCPaggSpec rw;
	SiftXWait	xw;
	SiftScopeStamps stamps;
	SiftCWbufStream *st;
	SiftColBatch *ba;
	SiftWriteTarget *wt;
	SiftColFill *fill;
	struct SiftScopeFill *sf;
} PromoteState;
const SiftMaintOps maint_col_ops;
void maint_use_partitions(Relation index, const SiftDirSnapshot *snap) {
	(void) index;
	sift_rs_maint_use_partitions(snap->segs, snap->nsegs, sift_vacuum_rewrite_cap(), sift_vacuum_rewrite_limit, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
}
uint32 maint_floor_rows(Relation index) {
	if (sift_col_unit_floor == 0 || !sift_col_is_index(index) || sift_col_key_cut(sift_col_rel(index)) || sift_col_format_minor < SIFT_COL_FORMAT_PRESENCE)
		return 0;
	uint32 aim = sift_colk_aim_rows(index);
	return Max(aim > 0 ? Min(aim, (uint32) sift_col_unit_floor) : (uint32) sift_col_unit_floor, 64);
}
SiftStatus sift_cpg_mnt_seg_bound_cb(SiftColSegment *seg, bool hi, SiftBound *b, bool *ok, SiftErrBuf *eb) { CF_TRY(eb, *ok = sift_colk_segment_bound(seg, hi, b)); }
bool sift_cpg_mnt_is_ov_cb(uint64 a, uint64 b) { return maint_is_overlay(a, b); }
SiftStatus sift_cpg_mnt_pagg_rewrite_cb(void *idx, const SiftSegEntry *in, int nin, SiftCPaggSpec *rw, SiftErrBuf *eb) { CF_TRY(eb, sift_col_pagg_rewrite((Relation) idx, in, nin, rw)); }
void sift_cpg_mnt_repair_gate_cb(int g) { SIFT_TEST_GATE(sift_test_repair_gate, g); }
void sift_cpg_mnt_leaves_unit_cb(const uint8 *rec, uint32 len, const SiftColSchema *sc, int64 *ch, int64 *by, bool *ok_out) {
	SiftCUnitView v;
	if (!sift_cunit_parse(rec, len, sc, &v)) {
		*ok_out = false;
		return;
	}
	for (int c = 0; c < sc->ncols; c++) {
		SiftCChunk cc;
		if (sift_cunit_chunk(&v, c, &cc)) {
			ch[c * 5 + (cc.enc == SIFT_COLENC_ISTR ? 4 : Min(cc.enc, 3))]++;
			by[c] += v.chunk_len[c];
		}
	}
	*ok_out = true;
}
static void r3_adopt_switch(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	R3Adopt *a = arg;
	(void) meta;
	(void) extra;
	for (int j = 0; j < a->n; j++) {
		bool f = false;
		for (int i = 0; i < dir->nsegs && !f; i++)
			f = dir->segs[i].gen == a->gens[j];
		SIFT_INVARIANT(f, "segment %llu left the directory while its partitions were recorded", (unsigned long long) a->gens[j]);
	}
	sift_dir_part_replace(a->gens, a->n, a->neu, a->n, a->lo);
}
static void r3_stamp_settled(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *a) {
	const R3StampChg *c = a;
	(void) m;
	(void) e;
	for (int i = 0; i < d->nsegs; i++)
		if (d->segs[i].gen == c->gen && (d->segs[i].flags & SIFT_SEG_XPENDING))
			sift_seg_set_xstamp(&d->segs[i], c->stamp);
}
static void r3_col_ext(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p) {
	R3ExtRows *r = a;
	if (r->n == r->max)
		r->row = repalloc(r->row, (r->max *= 2) * sizeof(R3ExtRow)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	r->row[r->n++] = (R3ExtRow){w, g, s, nb, p};
}
static void r3_tally_ext(void *a, const char *w, uint64 g, BlockNumber s, uint64 nb, bool p) {
	R3Space *t = a;
	if (strcmp(w, "free extent") == 0) {
		if (p)
			t->pending += nb;
		else
			t->reusable += nb;
		t->extents++;
		t->largest = Max(t->largest, (int64) nb);
		return;
	}
	t->used += nb;
	if ((uint64) s + nb > t->tail_end) {
		t->tail_end = (uint64) s + nb;
		t->tail_what = w;
		t->tail_gen = g;
	}
}
static bool r3_worker_ready(Relation index) {
	return sift_col_is_index(index) && sift_maint_worker_options(index) && !sift_index_quarantined(index) && sift_meta_peek_format(index).major == SIFT_FORMAT_MAJOR;
}
static bool r3_rebaseline_step(Oid indexoid, MemoryContext cx, const char *volatile *name) {
	bool rearmed = false, done = false;
	Relation index, heap;
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	Oid heapoid = IndexGetRelation(indexoid, true);
	if (OidIsValid(heapoid) && !RecoveryInProgress() && sift_col_hear_lock_briefly(heapoid, ShareUpdateExclusiveLock) && (index = try_index_open(indexoid, RowExclusiveLock)) != NULL) {
		*name = MemoryContextStrdup(cx, RelationGetRelationName(index));
		if (r3_worker_ready(index) && sift_index_ready(index) && index->rd_index->indisvalid && index->rd_index->indrelid == heapoid) {
			TimestampTz start = GetCurrentTimestamp();
			heap = table_open(heapoid, AccessShareLock);
			if (sift_col_track_rearmable(index, heap) && ConditionalLockRelationOid(heapoid, ShareRowExclusiveLock)) {
				PushActiveSnapshot(GetTransactionSnapshot());
				done = rearmed = sift_col_track_rearm(index, heap);
				PopActiveSnapshot();
				if (rearmed)
					sift_log_maint(index, "column track triggers enabled again", start, -1, -1);
			}
			else if ((done = sift_col_track_rebaseline(index, heap)))
				sift_log_maint(index, "column track re-baseline finished", start, -1, -1);
			if (done)
				sift_worker_ok(index, SIFT_JOB_TRACK, start);
			table_close(heap, NoLock);
		}
		index_close(index, RowExclusiveLock);
	}
	CommitTransactionCommand();
	return rearmed;
}
static SiftStepResult r3_worker_step_cb(Oid indexoid, TimestampTz start, bool last) {
	(void) start;
	CF_RET(NULL, int, SIFT_STEP_IDLE, sift_rs_maint_worker_step(indexoid, last, &_cf_o, &_sift_eb));
}
SiftStatus sift_cpg_mnt_op(int op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
			case 1: {
				Relation index = c->p[0];
				MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift_col adopt partitions"), old = MemoryContextSwitchTo(cx);
				c->p[4] = cx;
				c->p[5] = old;
				c->p[1] = NULL;
				c->b[0] = false;
				if (sift_col_is_index(index) && sift_col_key_cut(sift_col_rel(index))
#ifdef SIFT_TESTING
					&& sift_test_col_record_partitions
#endif
				) {
					SiftDirSnapshot *snap = sift_col_dir_read(index, false);
					SiftSegEntry *ents;
					SiftDirPart *parts;
					maint_use_partitions(index, snap);
					if (maint_part_kb != 0 && !((Oid) c->u[0] == RelationGetRelid(index) && c->u[1] == snap->version) && sift_dir_parts_read(index, snap, &ents, &parts) == 0) {
						c->p[0] = snap->segs;
						c->p[1] = maint_segment_cx();
						c->p[2] = snap;
						c->i[0] = snap->nsegs;
						c->u[0] = RelationGetRelid(index);
						c->u[1] = snap->version;
						c->b[0] = true;
					}
				}
				break;
			}
			case 2: {
				Relation index = c->p[0];
				SiftDirSnapshot *snap = c->p[1];
				const int *idx = c->p[2];
				const SiftBound *los = c->p[3];
				int np = (int) c->i[0];
				R3Adopt a = {np, palloc(np * sizeof(uint64)), palloc(np * sizeof(SiftSegEntry)), palloc(np * SIFT_BOUND_BYTES)};
				for (int k = 0; k < np; k++) {
					SiftBound em;
					sift_bound_clear(&em);
					a.neu[k] = snap->segs[idx[k]];
					a.gens[k] = a.neu[k].gen;
					sift_bound_pack(k == 0 ? &em : &los[k], a.lo[k]);
				}
				sift_dir_update(index, &(SiftDirChange){.fn = r3_adopt_switch, .arg = &a, .extra = InvalidBuffer});
				break;
			}
			case 4: {
				Relation index = c->p[0];
				SiftTombLog *log = c->p[1];
				R3DvWalkState *ws = palloc0(sizeof(R3DvWalkState));
				(void) sift_wal_snapshot_conflict(index, InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId) c->u[1]));
				ws->index = index;
				ws->log = log;
				ws->hz = (TransactionId) c->u[0];
				ws->st = sift_col_dv_settle_begin(index);
				sift_tomb_walk_begin(&ws->w, log);
				c->p[2] = ws;
				c->p[3] = sift_cpg_dv_settle_rs(ws->st);
				break;
			}
			case 5: {
				R3DvWalkState *ws = c->p[0];
				bool foldable_only = c->b[0];
				SiftTomb *e;
				uint32 n;
				c->b[0] = false;
				while ((e = sift_tomb_walk_next_rec(&ws->w, ws->buf, &n)) != NULL) {
					if (n == 1 || (foldable_only && !(TransactionIdIsNormal(e->xid) && TransactionIdPrecedes(e->xid, ws->hz) && sift_xid_state(e->xid) == SIFT_XID_COMMITTED)))
						continue;
					SiftDvRec *rec = sift_cpg_dv_settle_rec(ws->st);
					ws->cur = e;
					ws->cur_n = n;
					sift_dv_decode(e, n, rec);
					c->p[1] = rec;
					c->u[0] = rec->gen;
					c->u[1] = rec->desc.part;
					c->u[2] = rec->desc.row_lo;
					c->u[3] = rec->desc.span;
					c->u[4] = rec->desc.count;
					c->b[0] = true;
					c->b[1] = TransactionIdIsNormal(rec->xid) && sift_xid_state(rec->xid) == SIFT_XID_ABORTED;
					break;
				}
				break;
			}
			case 6:
			case 9: {
				R3DvWalkState *ws = c->p[0];
				sift_tomb_walk_end(&ws->w);
				sift_col_dv_settle_end(ws->st);
				if (op == 6 && c->u[0] > 0)
					sift_dir_update(ws->index, &(SiftDirChange){.extra = InvalidBuffer});
				pfree(ws);
				break;
			}
			case 7: {
				Relation index = c->p[0];
				LockPage(index, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock);
				SiftTombLog *log = sift_col_log(index);
				c->b[0] = log != NULL && log->dvecs > 0;
				if (c->b[0]) {
					R3DvWalkState *ws = palloc0(sizeof(R3DvWalkState));
					ws->index = index;
					ws->log = log;
					ws->st = sift_col_dv_settle_begin(index);
					sift_tomb_walk_begin(&ws->w, log);
					c->p[1] = ws;
					c->p[2] = sift_cpg_dv_settle_rs(ws->st);
				}
				break;
			}
			case 8: {
				R3DvWalkState *ws = c->p[0];
				if (c->b[0]) {
					SiftTomb *cp = palloc(ws->cur_n * sizeof(SiftTomb));
					memcpy(cp, ws->cur, ws->cur_n * sizeof(SiftTomb));
					sift_dv_rekey_slots(cp, ws->cur_n, c->u[0], (uint32) c->u[1]);
					sift_tomb_append_many(ws->index, ws->log, cp, (int) ws->cur_n);
					pfree(cp);
				} else {
					const SiftKey *at = c->p[1];
					const SiftDvRec *rec = sift_cpg_dv_settle_rec(ws->st);
					uint32 nm = (uint32) c->u[0];
					SiftTomb *mk = palloc(Max(nm, 1) * sizeof(SiftTomb));
					for (uint32 i = 0; i < nm; i++)
						mk[i] = (SiftTomb) {.key = at[i], .xid = rec->xid, .cid = rec->cid, .kind = SIFT_TOMB_DELETE};
					sift_tomb_append_many(ws->index, ws->log, mk, (int) nm);
					pfree(mk);
				}
				break;
			}
			case 10: {
				Relation index = c->p[0];
				c->b[0] = !(RecoveryInProgress() || index->rd_rel->relpersistence == RELPERSISTENCE_TEMP
#ifdef SIFT_TESTING
					|| !sift_test_col_net
#endif
				);
				if (c->b[0]) {
					SiftDirSnapshot *snap = sift_dir_read(index);
					c->p[0] = maint_segment_cx();
					c->p[1] = snap->segs;
					c->p[2] = snap;
					c->i[0] = snap->nsegs;
				}
				break;
			}
			case 12:
				sift_cpg_mnt_reap_begin(c);
				break;
			case 13:
				sift_cpg_mnt_reap_end(c->p[0]);
				break;
			case 14:
				sift_cpg_mnt_roots_check_commit(c->p[0], c->p[1], c->p[2], (int) c->i[0], c->u[0]);
				break;
			case 15: {
				Relation index = c->p[0];
				SiftDirSnapshot *snap = c->p[1];
				const size_t *xpend = c->p[2];
				PromotePrepC *pp = c->p[3];
				for (int k = 0; k < c->i[0]; k++) {
					R3StampChg chg = {snap->segs[xpend[k]].gen, sift_seg_xstamp_of(&snap->segs[xpend[k]])};
					if (!sift_xstamp_settle(&chg.stamp) || chg.stamp.open == 0)
						sift_dir_update(index, &(SiftDirChange){.fn = r3_stamp_settled, .arg = &chg, .extra = InvalidBuffer});
				}
				if (c->i[1] >= 0) {
					const SiftSegEntry *s = &snap->segs[c->i[1]];
					MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col promote", ALLOCSET_DEFAULT_SIZES), old = MemoryContextSwitchTo(cx);
					PromoteState *ps = palloc0(sizeof(PromoteState));
					uint64 bpages;
					ps->index = index;
					ps->s = s;
					ps->cx = cx;
					ps->r = sift_col_rel_private(index, cx);
					ps->nneu = 1;
					ps->start = GetCurrentTimestamp();
					ps->rw = ps->r->f1->pagg;
					ps->xw = (SiftXWait){InvalidTransactionId};
					sift_cwbuf_flag_sealed(index, s);
					sift_cwbuf_summary(index, s, &ps->records, &bpages);
					ps->st = sift_cwbuf_stream_open(index, s, ps->r->schema, &ps->xw);
					ps->nb = sift_cwbuf_stream_batches(ps->st);
					ps->ba = sift_cbatch_create(cx, ps->r->schema);
					if (ps->nb > 0) {
						ps->wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
						ps->fill = maint_scope_fill_begin(index, cx, sift_cwbuf_stream_rows(ps->st), &ps->sf);
					}
					*pp = (PromotePrepC){.cx = cx, .old_cx = old, .wt = ps->wt, .st = ps->st, .schema = ps->r->schema, .policy = ps->r->f1->policy, .pagg = &ps->rw, .fill = ps->fill,
										 .s_flags = s->flags, .is_index = sift_col_is_index(index), .key_cut = sift_col_key_cut(ps->r), .cut = ps->r->f1->cut, .ncut = ps->r->f1->ncut,
										 .unit_floor = maint_floor_rows(index), .aim = sift_colk_aim_rows(index), .budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2), .ba = ps->ba,
										 .neu0 = &ps->neu[0], .nb = ps->nb, .fmt = sift_col_format_minor, .ctx_state = ps};
				}
				break;
			}
			case 16: {
				PromoteState *ps = c->p[0];
				if (ps->sf != NULL) {
					ScopeRun *run = maint_scope_run_begin(ps->index, ps->sf, ps->cx);
					sift_cwbuf_stream_rewind(ps->st);
					while (sift_cwbuf_stream_next(ps->st, ps->ba)) {
						maint_scope_run_batch(run, ps->ba);
						maint_scope_run_add(run, ps->ba, 0, ps->ba->nrows);
					}
					ps->nneu += maint_scope_run_write(run, ps->wt, ps->fill, c->u[0], (int) c->i[0], ps->neu + 1);
					maint_scope_run_end(run);
					for (int i = 1; i < ps->nneu; i++)
						ps->neu[i].flags |= ps->neu[0].flags & SIFT_SEG_ROOTS;
					sift_scope_fill_stamps(ps->sf, &ps->stamps);
				}
				sift_conn_fill_end(ps->fill);
				if (ps->r->track)
					sift_seg_set_xstamp(&ps->neu[0], sift_xstamp_make(&ps->xw));
				sift_wt_finish(ps->wt);
				break;
			}
			case 17: {
				PromoteState *ps = c->p[0];
				sift_cwbuf_stream_close(ps->st);
				if (c->b[0]) {
					int npages = 0;
					SiftExtent *pages = sift_cwbuf_pages(ps->index, ps->s, &npages);
					if (ps->stamps.n > 0)
						sift_scope_floor_lower(ps->index, &ps->stamps);
					sift_maint_promote_n(ps->index, ps->s->gen, (uint32) ps->records, ps->neu, ps->nb > 0 ? ps->nneu : 0, pages, npages, "promoted a sealed column segment of", ps->start, c->u[0]);
					sift_cwbuf_arena_drop(ps->index, ps->s->gen);
				}
				break;
			}
			case 18: {
				Relation index = c->p[0];
				uint32 gap = (uint32) c->u[0], gapn = (uint32) c->u[1];
				int workers = (int) c->i[0];
				bool merged = false;
				if (gapn > 0) {
					SiftExtent ext = {gap, gapn};
					sift_dir_update(index, &(SiftDirChange){.release = &ext, .nrelease = 1, .immediate = true, .extra = InvalidBuffer});
				}
#ifdef SIFT_TESTING
				if (sift_test_col_merge_workers >= 0)
					workers = Min(workers, sift_test_col_merge_workers);
#endif
				maint_merge_workers = workers;
				maint_after_build = true;
				PG_TRY();
				{
					merged = sift_mops_rewrite(&maint_col_ops, index) > 0;
				}
				PG_FINALLY();
				{
					maint_merge_workers = 0;
					maint_after_build = false;
				}
				PG_END_TRY();
				if (merged || gapn > 0) {
					sift_maint_lock(index, true);
					sift_recycle(index);
					sift_maint_orphan_sweep(index);
					if (sift_col_options(index)->vacuum_truncate)
						sift_maint_space_rounds(index, NULL, DEBUG1, (uint64) RelationGetNumberOfBlocks(index) * BLCKSZ);
					sift_maint_unlock(index);
				}
				break;
			}
			case 19: {
				Relation index = c->p[0];
				TimestampTz start = GetCurrentTimestamp();
				int step = SIFT_MSTEP_DONE;
				if (!RecoveryInProgress() && r3_worker_ready(index) && sift_index_ready(index) && index->rd_index->indisvalid && OidIsValid(index->rd_index->indrelid)) {
					Oid heapoid = index->rd_index->indrelid;
					Relation heap = table_open(heapoid, AccessShareLock);
					if (!sift_col_track_on(index))
						step = sift_col_track_clean_orphans(heapoid) ? SIFT_MSTEP_DONE : SIFT_MSTEP_BUSY;
					else if (sift_col_track_rearmable(index, heap)) {
						if (!ConditionalLockRelationOid(heapoid, ShareRowExclusiveLock) || !sift_col_track_rearm(index, heap))
							step = SIFT_MSTEP_BUSY;
						else {
							sift_log_maint(index, "column track triggers enabled again", start, -1, -1);
							sift_worker_ok(index, SIFT_JOB_TRACK, start);
							step = SIFT_MSTEP_MORE;
						}
					} else {
						if (sift_col_track_rebaseline(index, heap)) {
							sift_log_maint(index, "column track re-baseline finished", start, -1, -1);
							sift_worker_ok(index, SIFT_JOB_TRACK, start);
						}
						step = sift_col_track_clean_orphans(heapoid) ? SIFT_MSTEP_DONE : SIFT_MSTEP_BUSY;
					}
					table_close(heap, NoLock);
				}
				c->i[0] = step;
				break;
			}
			case 20: {
				int kind = (int) c->i[0];
				ErrorContextCallback errctx;
				TimestampTz start = GetCurrentTimestamp();
				Oid indexoid = sift_maint_worker_connect((Datum) c->u[0], &errctx);
				MemoryContext cx = CurrentMemoryContext;
				const char *volatile name = psprintf("%u", indexoid);
				if (kind == 2) {
					PG_TRY();
					{
						if (r3_rebaseline_step(indexoid, cx, &name))
							r3_rebaseline_step(indexoid, cx, &name);
					}
					PG_CATCH();
					{
						sift_maint_worker_failed("sift_col", indexoid, name, cx);
					}
					PG_END_TRY();
				} else if (sift_maint_stay_begin(indexoid, kind == 1 ? SIFT_WK_COL_READ_PROMOTE : SIFT_WK_COL_MAINT)) {
					volatile bool failed = false;
					PG_TRY();
					{
						if (r3_rebaseline_step(indexoid, cx, &name))
							r3_rebaseline_step(indexoid, cx, &name);
						for (int pass = (kind == 1 ? 0 : 1); pass < 2; pass++) {
							SetCurrentStatementStartTimestamp();
							StartTransactionCommand();
							Relation idx = sift_try_open_index(indexoid, RowExclusiveLock);
							if (idx != NULL) {
								name = MemoryContextStrdup(cx, RelationGetRelationName(idx));
								if (r3_worker_ready(idx)) {
									if (pass == 0 && (maint_wbuf_read_due(idx) || maint_wbuf_share_due(idx)))
										sift_cwbuf_seal(idx, true);
									else if (pass == 1 && sift_col_fold_due(idx)) {
										TimestampTz fs = GetCurrentTimestamp();
										uint64 r = sift_col_fold_marks(idx);
										if (r > 0) {
											sift_log_maint(idx, "folded the marks of the log into", fs, r, -1);
											sift_worker_ok(idx, SIFT_JOB_TRACK, fs);
										}
									}
								}
								index_close(idx, RowExclusiveLock);
							}
							CommitTransactionCommand();
						}
					}
					PG_CATCH();
					{
						sift_maint_worker_failed("sift_col", indexoid, name, cx);
						failed = true;
					}
					PG_END_TRY();
					if (!failed)
						sift_maint_worker_stay(indexoid, start, r3_worker_step_cb);
				}
				break;
			}
			case 21:
				c->p[0] = sift_col_open_inspect((Oid) c->u[0], c->p[0]);
				break;
			case 22:
				index_close(c->p[0], c->b[0] ? RowExclusiveLock : AccessShareLock);
				break;
			case 23: {
				Relation index = c->p[0];
				SiftDirSnapshot *snap = c->b[0] ? sift_col_dir_read(index, false) : sift_dir_read(index);
				const SiftColSchema *sc = sift_col_is_index(index) ? sift_col_rel(index)->schema : NULL;
				c->p[0] = snap;
				c->p[1] = snap->segs;
				c->p[2] = (void *) sift_shrink_block_name(snap->meta.shrink_blocked);
				c->p[3] = (void *) sc;
				c->i[0] = snap->nsegs;
				c->i[1] = RelationGetNumberOfBlocks(index);
				c->i[2] = snap->meta.high_water;
				c->i[3] = snap->meta.shrink_blocked;
				c->i[4] = snap->meta.last_shrink;
				c->i[5] = sift_tomb_find_seg(snap) != NULL ? (int64) sift_tomb_entries(index, snap) : 0;
				c->u[0] = sc ? (uint64) sc->ncols : 0;
				c->b[0] = RecoveryInProgress();
				break;
			}
			case 24:
				sift_dir_free(c->p[0]);
				break;
			case 25: {
				Relation index = c->p[0];
				const char *why = maint_rewrite_due(index);
				c->p[0] = (void *) why;
				if (!c->b[0]) {
					Relation heap = relation_open(index->rd_index->indrelid, AccessShareLock);
					SiftDirSnapshot *snap = sift_dir_read(index);
					const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(RelationGetRelid(heap));
					c->p[1] = (void *) sift_col_index_ref(index);
					c->u[0] = RelationGetRelid(heap);
					c->i[3] = snap->meta.maint_requested_at;
					c->b[0] = tab != NULL;
					c->b[1] = sift_async_maintenance;
					c->b[2] = RecoveryInProgress();
					c->b[3] = index->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
					if (tab != NULL) {
						const StdRdOptions *opt = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID ? (StdRdOptions *) heap->rd_options : NULL;
						int base = opt && opt->autovacuum.vacuum_threshold >= 0 ? opt->autovacuum.vacuum_threshold : autovacuum_vac_thresh;
						double sc = opt && opt->autovacuum.vacuum_scale_factor >= 0 ? opt->autovacuum.vacuum_scale_factor : autovacuum_vac_scale;
						c->i[0] = Max(tab->last_vacuum_time, tab->last_autovacuum_time);
						c->i[1] = (int64) Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0);
						c->i[2] = (int64) (base + sc * Max(tab->live_tuples, 0));
					}
					relation_close(heap, AccessShareLock);
				}
				break;
			}
			case 26: {
				if (c->i[0] == 1)
					((FunctionCallInfo) c->p[0])->isnull = true;
				else if (c->i[1] == 2)
					c->u[0] = (uint64) PointerGetDatum(construct_array(c->p[0], (int) c->i[0], TEXTOID, -1, false, TYPALIGN_INT));
				else {
					PreventCommandIfReadOnly("sift.col_maintain()");
					PreventCommandDuringRecovery("sift.col_maintain()");
					Relation index = sift_mops_open_maintain(&maint_col_ops, (Oid) c->u[0]);
					c->b[0] = sift_mops_rewrite(&maint_col_ops, index) >= 0;
					index_close(index, RowExclusiveLock);
				}
				break;
			}
			case 27: {
				if (c->b[0]) {
					PreventCommandIfReadOnly("sift.col_repair()");
					PreventCommandDuringRecovery("sift.col_repair()");
					Relation index = sift_mops_open_maintain(&maint_col_ops, (Oid) c->u[0]);
					sift_maint_lock(index, true);
					c->p[0] = index;
				} else {
					sift_maint_unlock(c->p[0]);
					index_close(c->p[0], RowExclusiveLock);
				}
				break;
			}
			case 28: {
				if (!c->b[0]) {
					Relation index = c->p[0];
					SiftDirSnapshot *plain = sift_dir_alloc((int) c->i[0]);
					SiftFreeStats fs = sift_store_free_stats(index);
					c->p[0] = plain;
					c->p[1] = plain->segs;
					c->p[2] = &plain->nsegs;
					c->p[3] = (void *) sift_simd_level_name(sift_cpu.active);
					c->i[0] = fs.blocks;
					c->i[1] = fs.reusable;
					c->i[2] = fs.records;
					c->i[3] = sift_col_index_defs(index)->ncols;
					c->b[0] = RecoveryInProgress();
					c->b[1] = !c->b[0] && sift_maintenance_busy(index);
				} else {
					SiftDirSnapshot *plain = c->p[0];
					c->i[0] = sift_cseg_dir_units(plain);
					sift_dir_free(plain);
				}
				break;
			}
			case 29: {
				R3ExtRows rs = {palloc(256 * sizeof(R3ExtRow)), 0, 256};
				sift_store_extent_map(c->p[0], r3_col_ext, &rs);
				c->p[1] = rs.row;
				c->i[0] = rs.n;
				break;
			}
			case 30: {
				R3Space t = {0};
				int64 mov = 0;
				sift_store_extent_map(c->p[0], r3_tally_ext, &t);
				c->u[2] = sift_maint_shrink_target(c->p[0], &mov);
				c->p[1] = (void *) t.tail_what;
				c->i[0] = t.used;
				c->i[1] = t.reusable;
				c->i[2] = t.pending;
				c->i[3] = t.extents;
				c->i[4] = t.largest;
				c->i[5] = mov;
				c->u[0] = t.tail_gen;
				c->u[1] = t.tail_end;
				break;
			}
			case 31: {
				Relation index = c->p[0];
				const SiftColSchema *sc = c->p[1];
				const char **paths = c->p[2], **types = c->p[3];
				for (int k = 0; k < sc->ncols; k++) {
					paths[k] = sift_col_leaf_path(RelationGetDescr(index), &sc->cols[k]);
					types[k] = sift_col_leaf_type(RelationGetDescr(index), &sc->cols[k]);
				}
				break;
			}
			case 32: {
#ifdef SIFT_TESTING
				sift_test_phase_wait(SIFT_TEST_PHASE_COL_FILL);
#endif
				if (maint_scope_refill(c->p[0], true))
					while (maint_scope_merge_step(c->p[0], true))
						;
				break;
			}
			case 33: {
				Oid indexoid = (Oid) c->u[0];
				bool last = c->b[0], worked = c->b[1];
				MemoryContext cx = CurrentMemoryContext;
				const char *volatile name = psprintf("%u", indexoid);
				volatile SiftStepResult r = SIFT_STEP_IDLE;
				PG_TRY();
				{
					SetCurrentStatementStartTimestamp();
					StartTransactionCommand();
					Relation index = sift_try_open_index(indexoid, RowExclusiveLock);
					if (index != NULL && r3_worker_ready(index)) {
						TimestampTz began = GetCurrentTimestamp();
						SiftJob job = SIFT_JOB_PROMOTE;
						name = MemoryContextStrdup(cx, RelationGetRelationName(index));
						if (sift_mops_promote(&maint_col_ops, index, false, INT_MAX) > 0 || (job = SIFT_JOB_MERGE, sift_mops_merge_step(&maint_col_ops, index, false))) {
							r = SIFT_STEP_DONE;
							sift_worker_ok(index, job, began);
						} else if (!sift_maint_lock(index, false))
							r = SIFT_STEP_BUSY;
						else {
							sift_maint_unlock(index);
							if (last && worked)
								sift_mops_cut_free_end(&maint_col_ops, index);
						}
					}
					if (index != NULL)
						index_close(index, RowExclusiveLock);
					CommitTransactionCommand();
				}
				PG_CATCH();
				{
					sift_maint_worker_failed("sift_col", indexoid, name, cx);
					r = SIFT_STEP_FAILED;
				}
				PG_END_TRY();
				c->i[0] = r;
				break;
			}
			case 34: {
				Oid indexoid = (Oid) c->u[0];
				int cut = (int) c->i[0];
				int64 freed = 0;
				SetCurrentStatementStartTimestamp();
				StartTransactionCommand();
				Relation idx = sift_try_open_index(indexoid, RowExclusiveLock);
				if (idx != NULL && r3_worker_ready(idx) && !RecoveryInProgress()) {
					if (cut)
						sift_mops_cut_free_end(&maint_col_ops, idx);
					else if (sift_maint_lock(idx, false)) {
						freed = sift_maint_orphan_sweep(idx);
						sift_maint_unlock(idx);
						if (freed > 0)
							ereport(LOG, (errmsg("sift: returned %lld blocks that no segment lists to index \"%s\"", (long long) freed, RelationGetRelationName(idx)), errdetail("A rewrite or merge that was shut down or failed had written them.")));
					}
				}
				if (idx != NULL)
					index_close(idx, RowExclusiveLock);
				CommitTransactionCommand();
				c->i[1] = freed;
				break;
			}
		}
	);
}
void maint_bulkdelete_wbuf(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *st, IndexBulkDeleteResult *res) {
	SIFT_TEST_MUTANT(3, return);
	sift_cwbuf_bulkdelete(index, e, sift_col_rel(index)->schema, cb, st, res);
}
void maint_net_refresh(Relation index) { CF_CALL(index, sift_rs_maint_net_refresh(index, &_sift_eb)); }
void maint_roots_verify(Relation index, Relation heap) { CF_CALL(index, sift_rs_maint_roots_verify(index, heap, &_sift_eb)); }
void maint_reap_overflow(Relation index, Relation heap) { CF_CALL(index, sift_rs_maint_reap_overflow(index, heap, &_sift_eb)); }
SiftStepResult maint_promote_next(Relation index, bool propagate pg_attribute_unused(), uint64 *busy pg_attribute_unused()) { CF_RET(index, int, SIFT_STEP_IDLE, sift_rs_maint_promote_next(index, &_cf_o, &_sift_eb)); }
void maint_bulkdelete_immutable(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *st, IndexBulkDeleteResult *res) {
	SIFT_TEST_MUTANT(3, return);
	MemoryContext scx = maint_segment_cx();
	SiftColSegment *seg = sift_cseg_open(index, e, scx);
	sift_cseg_bulkdelete(seg, cb, st, res);
	sift_cseg_close(seg);
	MemoryContextDelete(scx);
}
bool maint_is_col(Relation index) { return sift_col_is_index(index); }
bool maint_vacuum_truncates(Relation index) { return sift_col_options(index)->vacuum_truncate; }
static void maint_dv_switching(Relation index, const uint64 *old, int nold) { CF_CALL(index, sift_rs_col_dv_rekey(index, old, nold, NULL, 0, &_sift_eb)); }
static void maint_dv_switched(Relation index) { UnlockPage(index, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock); }
static void maint_relocated(Relation index, uint64 gen, uint64 gen2, uint64 recut) { CF_CALL(index, sift_rs_maint_relocated(index, gen, gen2, recut, &_sift_eb)); }
const SiftMaintOps maint_col_ops = {
	.name = "sift_col", .worker = SIFT_WK_COL_MAINT, .step_lock = ExclusiveLock, .vacuum_to_fixed_point = true, .vacuum_budget = true, .force_seals = true,
	.vacuum_truncate = maint_vacuum_truncates, .vacuum_seal = sift_cwbuf_seal_vacuum, .vacuum_rotate = sift_cwbuf_rotate, .is_index = maint_is_col,
	.seal = sift_cwbuf_seal, .promote_next = maint_promote_next, .merge_next = maint_merge_next, .bulkdelete_immutable = maint_bulkdelete_immutable,
	.bulkdelete_wbuf = maint_bulkdelete_wbuf, .bulkdelete_tomb = maint_bulkdelete_tomb, .vacuum_net = maint_net_refresh, .vacuum_heap = maint_roots_verify,
	.vacuum_log = maint_vacuum_log, .vacuum_skipped = maint_reap_overflow, .switching = maint_dv_switching, .switched = maint_dv_switched,
	.relocated = maint_relocated, .rewrite_due = maint_rewrite_due, .rewrite_all = maint_rewrite_all, .vacuum_done = maint_buffer_request,
};
Relation sift_col_open_index(Oid indexoid, LOCKMODE lock) { return sift_mops_open(&maint_col_ops, indexoid, lock); }
Relation sift_col_open_inspect(Oid relid, const char *bm25_use) {
	sift_inspect_expect(relid, "sift_col", bm25_use);
	Relation index = sift_mops_open(&maint_col_ops, relid, AccessShareLock);
	sift_check_inspect(RelationGetRelid(index));
	return index;
}
void sift_col_maint_after_seal(Relation index) {
	sift_mops_after_seal(&maint_col_ops, index, true);
	if (sift_cwbuf_arena_asked_back(index))
		sift_mops_promote(&maint_col_ops, index, false, INT_MAX);
}
bool sift_col_maint_make_room(Relation index) { return sift_mops_make_room(&maint_col_ops, index); }
void sift_col_maint_init(void) {
	sift_rs_f1_set_made_ring_fn(sift_r3_f1_made_ring_slot);
	sift_mops_register(&maint_col_ops);
}
bool sift_col_fold_tick(Relation index) { return sift_async_maintenance && !RecoveryInProgress() && index->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_fold_due(index) && sift_maint_request_worker(index, SIFT_WK_COL_MAINT); }
IndexBulkDeleteResult *sift_col_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback cb, void *st) {
	if (info->report_progress && sift_col_rel(info->index)->nscope > 0) {
		sift_scope_journals_validate();
		sift_scope_stamp_concurrent(info->index);
	}
	return sift_mops_bulkdelete(&maint_col_ops, info, stats, cb, st);
}
IndexBulkDeleteResult *sift_col_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats) { return sift_mops_vacuumcleanup(&maint_col_ops, info, stats); }
bool sift_col_adopt_partitions(Relation index) { CF_RET(NULL, bool, false, sift_rs_col_adopt_partitions(index, &_cf_o, &_sift_eb)); }
uint64 sift_col_fold_marks(Relation index) { CF_RET(NULL, uint64, 0, sift_rs_col_fold_marks(index, &_cf_o, &_sift_eb)); }
bool sift_col_fold_due(Relation index) { CF_RET(NULL, bool, false, sift_rs_col_fold_due(index, &_cf_o, &_sift_eb)); }
void sift_col_build_merge(Relation index, BlockNumber gap, uint32 gapn, int workers) { CF_CALL(NULL, sift_rs_col_build_merge(index, gap, gapn, workers, &_sift_eb)); }
SiftMaintStep sift_col_f1_track_step(Relation index) { CF_RET(NULL, int, 0, sift_rs_col_f1_track_step(index, &_cf_o, &_sift_eb)); }
void sift_col_maint_worker_main(Datum arg) { CF_CALL(NULL, sift_rs_col_maint_worker(arg, 0, &_sift_eb)); }
void sift_col_read_promote_worker_main(Datum arg) { CF_CALL(NULL, sift_rs_col_maint_worker(arg, 1, &_sift_eb)); }
void sift_col_track_worker_main(Datum arg) { CF_CALL(NULL, sift_rs_col_maint_worker(arg, 2, &_sift_eb)); }
uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId hz) { CF_RET(NULL, uint64, 0, sift_rs_col_dv_fold(index, log, hz, &_cf_o, &_sift_eb)); }
static Datum r3_sql(int w, FunctionCallInfo fcinfo) { CF_RET(NULL, Datum, 0, sift_rs_col_maint_sql(w, fcinfo, &_cf_o, &_sift_eb)); }
Datum sift_col_f1_maintenance_due(PG_FUNCTION_ARGS) { return r3_sql(0, fcinfo); }
Datum sift_col_f1_maintenance_status(PG_FUNCTION_ARGS) { return r3_sql(1, fcinfo); }
Datum sift_col_f1_maintain(PG_FUNCTION_ARGS) { return r3_sql(2, fcinfo); }
Datum sift_col_repair(PG_FUNCTION_ARGS) { return r3_sql(3, fcinfo); }
Datum sift_col_promote(PG_FUNCTION_ARGS) { return sift_mops_sql_promote(&maint_col_ops, fcinfo); }
Datum sift_col_merge(PG_FUNCTION_ARGS) { return sift_mops_sql_merge(&maint_col_ops, fcinfo); }
Datum sift_col_f1_index_info(PG_FUNCTION_ARGS) { return r3_sql(4, fcinfo); }
Datum sift_col_f1_extents(PG_FUNCTION_ARGS) { return r3_sql(5, fcinfo); }
Datum sift_col_f1_space(PG_FUNCTION_ARGS) { return r3_sql(6, fcinfo); }
Datum sift_col_f1_shrink_history(PG_FUNCTION_ARGS) { return r3_sql(7, fcinfo); }
Datum sift_col_f1_segments(PG_FUNCTION_ARGS) { return r3_sql(8, fcinfo); }
Datum sift_col_f1_leaves(PG_FUNCTION_ARGS) { return r3_sql(9, fcinfo); }
void sift_col_stats(Relation index, SiftIndexStats *st) { CF_CALL(NULL, sift_rs_col_stats(index, st, &_sift_eb)); }
