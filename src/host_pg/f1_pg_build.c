/*
 * src/host_pg/f1_pg_build.c - Thin PostgreSQL index build host glue for Format 1
 * (open-unit, spill, compaction, range, and flush orchestration in r3_f1_bm_ffi/build/).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <math.h>
#include <sys/statvfs.h>
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "datatype/timestamp.h"
#include "pgstat.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "utils/varlena.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/f1/build/int.h"
#include "col/f1/colspool.h"
#include "col/f1/conn/conn.h"
#include "col/f1/rowfile.h"
#include "col/f1/runs.h"
#include "core/build_progress.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/test_phase.h"
struct ColSpill {
	ColRanges g;
	MemoryContext cx;
	SiftChunkPlan *plan;
	SiftChunkSpool **chunk;
	SiftRowFile **file;
	uint64 *rows;
	StringInfoData scratch;
};
typedef struct BuildWriterEnvC {
	void *index, *wt;
	MemoryContext cxt;
	const SiftColSchema *schema;
	const void *policy;
	const SiftCPaggSpec *pagg;
	void *fill;
	const int *cut;
	int ncut;
	bool shared_or_meta;
	uint64 total_rows;
	uint32 aim;
	Size budget;
	uint32 *unit_base;
	SiftSegEntry **segs;
	uint8 *lvl;
	int *nsegs, *segcap;
	bool segs_fixed;
	int maxruns;
	void (*peak_cb)(void);
	SiftStatus (*room_cb)(void *, int, SiftErrBuf *);
	void *room_ctx;
} BuildWriterEnvC;
typedef struct ColPublish {
	SiftSegEntry *segs;
	int nsegs;
} ColPublish;
typedef struct R3Price {
	SiftColRel *r;
	SiftColBatch *batch;
	MemoryContext cx, tmpcx;
	ItemPointerData last;
	uint32 stride, seen, n;
} R3Price;
typedef struct R3SampleKeys {
	ColBuild *b;
	int leaf, scope;
	AttrNumber att;
	Oid type;
	int64 *keys;
	uint32 n, cap;
	uint64 rows, entries;
} R3SampleKeys;
typedef struct R3Sample {
	ColBuild *b;
	uint32 stride;
	uint64 seen, next;
	R3SampleKeys of[1 + SIFT_SCOPE_MAX];
	int nof;
	uint32 *row;
	int64 *key;
	uint32 rowcap;
	MemoryContext cx;
} R3Sample;
extern int sift_rs_colb_range_of_val(const ColRanges *g, const SiftColValue *v);
extern int sift_rs_colb_range_of_row(const ColRanges *g, const SiftColBatch *batch, uint32 r);
extern SiftStatus sift_rs_colb_ranges_cut(void *cx, ColRanges *g, int leaf, const void *def, int nr, const int64 *sample, uint32 nsample, bool *out_ok, SiftErrBuf *eb);
extern SiftStatus sift_rs_colb_ranges_isolate(void *cx, ColRanges *g, int leaf, const void *def, int nr, uint64 entries, const int64 *ksample, uint32 nksample, uint64 heavy_rows, int max_single, int *out_nsingle, SiftErrBuf *eb);
extern SiftStatus sift_rs_colb_open_plan(MemoryContext cxt, const SiftColSchema *sc, Size budget, uint64 entries, const int64 *ksample, uint32 nksample, int leaf, uint32 unit_rows, double raw_unit, double packed_unit, int nranges, ColOpen **out, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_open_take_held(const BuildWriterEnvC *env, ColOpen *o, SiftColBatch *const *batches, int nbatches, MemoryContext heldcxt, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_open_finish(const BuildWriterEnvC *env, ColOpen *o, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_make_room(const BuildWriterEnvC *env, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_flush_page(SiftColRow *rows, int nrows, uint32 sb_shift, ColOpen **open_io, const BuildWriterEnvC *open_env, SiftColBatch **batch_io, SiftStatus (*flush_cb)(void *, SiftErrBuf *), void *flush_ctx, MemoryContext pagecxt, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_spill_start_run(void *index, const char *fname, MemoryContext cxt, MemoryContext heldcxt, const SiftColSchema *sc, int leaf, int scope_leaf, Size budget, Size run_cap, uint64 entries, const int64 *ksample, uint32 nksample, SiftColBatch *const *held, int nheld, uint64 held_rows, bool open_ok, bool (*fits_cb)(double, double *, double *), uint32 (*run_rows_cb)(Relation, SiftColBatch *const *, int), ColRanges *g_out, ColOpen **open_out, MemoryContext *scx_out, SiftChunkPlan **plan_out, SiftChunkSpool ***chunks_out, SiftRowFile ***files_out, uint64 **rows_out, StringInfo scratch_out, uint32 *spill_aim_io, uint64 *spill_run_rows_out, bool *started_out, SiftErrBuf *err);
extern SiftStatus sift_rs_colb_spill_batch(const ColRanges *g, MemoryContext scx, SiftChunkPlan *plan, SiftChunkSpool **chunks, SiftRowFile **files, uint64 *rows_cnt, const SiftColBatch *batch, SiftErrBuf *eb);
extern SiftStatus sift_rs_colb_spill_finish_drain(int ng, bool has_plan, SiftChunkSpool **chunks, SiftRowFile **files, const uint64 *rows_cnt, uint64 target, MemoryContext rcx, SiftColRow *row, SiftColBatch **batch_io, SiftStatus (*flush_run_cb)(void *, SiftErrBuf *), MemoryContext (*switch_rcx_cb)(MemoryContext), void *ctx, SiftErrBuf *eb);
#ifdef SIFT_TESTING
extern void r3_peak_begin(void);
static void r3_peak_cb(void) {
	sift_colb_peak_note();
}
#else
static void r3_peak_cb(void) {}
#endif
static SiftStatus r3_room_cb(void *ctx, int n, SiftErrBuf *eb) { CF_TRY(eb, colb_segs_room((ColBuild *) ctx, n)); }
static BuildWriterEnvC r3_env(ColBuild *b) {
	return (BuildWriterEnvC) {
		.index = b->index, .wt = b->wt, .cxt = b->cxt, .schema = b->r->schema,
		.policy = b->r->f1->policy, .pagg = &b->r->f1->pagg, .fill = b->fill,
		.cut = b->r->f1->cut, .ncut = b->r->f1->ncut, .shared_or_meta = b->shared || b->metagen,
		.total_rows = b->total_rows, .aim = b->aim, .budget = b->budget,
		.unit_base = &b->unit_base, .segs = &b->segs, .lvl = b->lvl,
		.nsegs = &b->nsegs, .segcap = &b->segcap, .segs_fixed = b->segs_fixed,
		.maxruns = b->maxruns, .peak_cb = r3_peak_cb, .room_cb = r3_room_cb, .room_ctx = b,
	};
}
static void r3_publish_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	ColPublish *p = arg;
	(void) extra;
	memcpy(dir->segs, p->segs, p->nsegs * sizeof(SiftSegEntry));
	dir->nsegs = p->nsegs;
	for (int i = 0; i < p->nsegs; i++) {
		meta->ndocs += (p->segs[i].flags & SIFT_SEG_SCOPE) ? 0 : p->segs[i].ndocs;
		meta->next_gen = Max(meta->next_gen, p->segs[i].gen + 1);
	}
}
SiftStatus sift_r3_bld_publish_dir(void *index_p, SiftSegEntry *segs, int nsegs, bool stamped, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		ColPublish p = {segs, nsegs};
		for (int i = 0; i < nsegs; i++)
			segs[i].flags |= SIFT_SEG_ROOTS_NOW;
		if (stamped) {
			TransactionId next = ReadNextTransactionId();
			for (int i = 0; i < nsegs; i++)
				sift_seg_set_xstamp(&segs[i], (SiftXStamp) {next, InvalidTransactionId, 0});
		}
		sift_dir_update(index, &(SiftDirChange) {.fn = r3_publish_cb, .arg = &p, .nadd = nsegs, .extra = InvalidBuffer});
	);
}
SiftStatus sift_r3_bld_init_meta(void *index_p, bool is_empty, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftWriteTarget *wt = sift_wt_begin(index, is_empty ? SIFT_WRITE_INIT : SIFT_WRITE_BULK);
		sift_store_init_meta_ex(wt, 0, 0, sift_col_rel(index)->schema->hash, SIFT_COL_META_FLAG);
		sift_wt_finish(wt);
	);
}
int sift_r3_bld_segs_bound(void *index_p, uint32 nsbs) {
	Relation index = (Relation) index_p;
	return (int) Min((uint64) SIFT_DIR_WIDE_MAX, (sift_col_key_cut(sift_col_rel(index)) ? SIFT_COL_BUILD_RUNS : (uint64) nsbs) + (uint64) sift_col_rel(index)->nscope * SIFT_COL_BUILD_RUNS);
}
static ColScanAcc *r3_scan_acc;
static void r3_scan_add(int leaf, int kind, const SiftCcScanSum *chosen, const SiftCcScanSum *kept) {
	if (leaf >= SIFT_COL_SCAN_LEAVES)
		return;
	SpinLockAcquire(&r3_scan_acc->mutex);
	for (int i = 0; i < 2; i++) {
		SiftCcScanSum *to = &r3_scan_acc->sum[kind][leaf][i];
		const SiftCcScanSum *fr = i == 0 ? chosen : kept;
		to->n += fr->n;
		to->raw += fr->raw;
		to->z += fr->z;
		to->l += fr->l;
	}
	SpinLockRelease(&r3_scan_acc->mutex);
}
void sift_colb_scan_watch(ColScanAcc *acc) {
	r3_scan_acc = acc;
	sift_cenc_scan_hook = acc ? r3_scan_add : NULL;
}
static const char *r3_scan_leaf_name(void *ctx, int leaf) { return quote_identifier(NameStr(TupleDescAttr((TupleDesc) ctx, leaf)->attname)); }
void sift_colb_scan_report(Relation index, ColScanAcc *acc) {
	int nlz4 = 0, nkept = 0;
	char *detail = NULL;
	if (!sift_rs_colb_scan_report_fmt(CurrentMemoryContext, RelationGetDescr(index)->natts, SIFT_SCAN_KINDS, SIFT_COL_SCAN_LEAVES, &acc->sum[0][0][0], r3_scan_leaf_name, sift_cc_scan_terms, RelationGetDescr(index), &nlz4, &nkept, &detail))
		return;
	ereport(DEBUG1, (errmsg("sift_col index \"%s\": compression = 'auto' takes lz4 for %d and keeps zstd for %d of the %d text column%s", RelationGetRelationName(index), nlz4, nkept, nlz4 + nkept, nlz4 + nkept == 1 ? "" : "s"), errdetail_internal("%s", detail)));
}
static double r3_temp_room(void) {
	Oid ts[8];
	int n;
	double room = -1;
	PrepareTempTablespaces();
	n = GetTempTablespaces(ts, lengthof(ts));
	for (int i = 0; i < Max(n, 1); i++) {
		char path[MAXPGPATH], *sl;
		struct statvfs sv;
		TempTablespacePath(path, n > 0 ? ts[i] : InvalidOid);
		if (statvfs(path, &sv) != 0 && ((sl = strrchr(path, '/')) == NULL || (*sl = '\0', statvfs(path, &sv) != 0)))
			continue;
		room = room < 0 ? (double) sv.f_bavail * sv.f_frsize : Min(room, (double) sv.f_bavail * sv.f_frsize);
	}
#ifdef SIFT_TESTING
	if (sift_test_col_temp_free_kb >= 0)
		room = sift_test_col_temp_free_kb * 1024.0;
#endif
	return room < 0 ? -1 : room * Max(n, 1) / 2;
}
static bool r3_spill_fits(double need, double *limit, double *room) {
	*room = r3_temp_room();
	*limit = temp_file_limit >= 0 ? (double) temp_file_limit * 1024.0 : -1;
	return (*limit < 0 || need <= *limit) && (*room < 0 || need <= *room);
}
bool colb_spill_fits(double need, double *allowed) {
	double l, r;
	bool f = r3_spill_fits(need, &l, &r);
	*allowed = l < 0 ? r : r < 0 ? l : Min(l, r);
	return f;
}
static Size r3_spill_run_cap(Size run_cap) {
#ifdef SIFT_TESTING
	if (sift_test_col_spill_run_kb > 0)
		return (Size) sift_test_col_spill_run_kb * 1024;
#endif
	return Min(Max(run_cap, SIFT_MEM_MIN_MAINT_BYTES), MaxAllocSize / 4 * 3);
}
int64 colb_key_of(const SiftColDef *def, const SiftColValue *v) {
	return sift_rs_colb_key_of(def, v);
}
int colb_key_leaf(const SiftColRel *r) {
	return sift_rs_colb_key_leaf(r->schema, r->f1->cut, r->f1->ncut);
}
int colb_spill_leaf_of(const SiftColRel *r, uint64 nblocks, uint64 total_rows, Size budget) {
	return sift_rs_colb_spill_leaf_of(r->schema, r->f1->cut, r->f1->ncut, nblocks, total_rows, budget);
}
void colb_open_take_held(ColBuild *b) {
	int nb = list_length(b->held), i = 0;
	SiftColBatch **arr = palloc(Max(nb, 1) * sizeof(SiftColBatch *));
	BuildWriterEnvC env = r3_env(b);
	ListCell *lc;
	foreach (lc, b->held)
		arr[i++] = lfirst(lc);
	CF_CALL(b->index, sift_rs_colb_open_take_held(&env, b->open, arr, nb, b->heldcxt, &_sift_eb));
	pfree(arr);
	list_free(b->held);
	b->held = NIL;
	b->held_rows = 0;
}
void colb_open_finish(ColBuild *b) {
	BuildWriterEnvC env = r3_env(b);
	CF_CALL(b->index, sift_rs_colb_open_finish(&env, b->open, &_sift_eb));
	b->open = NULL;
}
void colb_make_room(ColBuild *b) {
	BuildWriterEnvC env = r3_env(b);
	CF_CALL(b->index, sift_rs_colb_make_room(&env, &_sift_eb));
}
static void r3_price_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state) {
	R3Price *p = state;
	SiftColRow row;
	(void) index;
	(void) alive;
	if (++p->seen % p->stride != 0 || p->n == 16384 || MemoryContextMemAllocated(p->cx, false) > ((Size) 8 << 20) || ItemPointerCompare(tid, &p->last) <= 0)
		return;
	p->last = *tid;
	sift_col_make_row(p->r, tid, values, isnull, &row, p->tmpcx);
	sift_cbatch_add(p->batch, &row);
	p->n++;
	MemoryContextReset(p->tmpcx);
}
double colb_spill_price(Relation heap, Relation index, IndexInfo *info, uint64 total_rows) {
	BlockNumber nb = RelationGetNumberOfBlocks(heap);
	uint32 nsb = (nb + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES, take = Min(nsb, 16), n = 0;
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col build price", ALLOCSET_DEFAULT_SIZES), old = MemoryContextSwitchTo(cx);
	R3Price p = {.r = sift_col_rel_private(index, cx), .cx = cx, .tmpcx = AllocSetContextCreate(cx, "sift_col build price row", ALLOCSET_SMALL_SIZES)};
	List *held = NIL;
	SiftColRowRef *ref = palloc(16384 * sizeof(SiftColRowRef));
	Size share = sift_colb_budget(1);
	ListCell *lc;
	p.stride = (uint32) Max(((double) total_rows / nsb * take) / 16384, 1);
	for (uint32 i = 0; i < take; i++) {
		BlockNumber st = (BlockNumber) ((uint64) i * nsb / take + nsb / take / 2) * SIFT_SB_PAGES;
		if (st >= nb)
			continue;
		p.batch = sift_cbatch_create(cx, p.r->schema);
		sift_cbatch_reset(p.batch, sift_block_sb(st));
		ItemPointerSet(&p.last, 0, 0);
		(void) table_index_build_range_scan(heap, index, info, false, false, false, st, Min(SIFT_SB_PAGES, nb - st), r3_price_cb, &p, NULL);
		held = lappend(held, p.batch);
	}
	foreach (lc, held)
		for (uint32 r = 0; r < ((const SiftColBatch *) lfirst(lc))->nrows; r++)
			ref[n++] = (SiftColRowRef) {lfirst(lc), r};
	int nr = (int) Min(Max(ceil((double) 4 * total_rows / Max((double) r3_spill_run_cap(share) * n / Max(MemoryContextMemAllocated(cx, true), 1), 1)), 3), 512);
	void *plan = NULL;
	if (n > 0)
		CF_CALL(NULL, sift_rs_chunkplan_make(p.r->schema, ref, n, nr, share, &plan, &_sift_eb));
	double pr = 0;
	if (plan != NULL)
		pr = sift_rs_chunkplan_row_bytes(plan);
	else if (n > 0) {
		int nb_h = list_length(held), idx = 0;
		const SiftColBatch **arr = palloc(Max(nb_h, 1) * sizeof(SiftColBatch *));
		StringInfoData scr;
		foreach (lc, held)
			arr[idx++] = lfirst(lc);
		initStringInfo(&scr);
		CF_CALL(NULL, sift_rs_colb_spill_row_bytes(p.r->schema, arr, nb_h, n, Min(Max(share / ((Size) nr * 2), SIFT_ROWFILE_BLOCK_MIN), SIFT_ROWFILE_BLOCK_MAX), &scr, &pr, &_sift_eb));
		pfree(scr.data);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return pr;
}
bool colb_spill_start(ColBuild *b) {
	int leaf = b->shared ? -1 : colb_key_leaf(b->r);
	if (leaf < 0 || b->ksample == NULL || b->entries == 0 || b->held_rows == 0)
		return false;
#ifdef SIFT_TESTING
	if (sift_test_col_build_runs_overlap)
		return false;
#endif
	int nh = list_length(b->held), i = 0;
	SiftColBatch **arr = palloc(Max(nh, 1) * sizeof(SiftColBatch *));
	ColSpill *s = MemoryContextAllocZero(b->cxt, sizeof(ColSpill));
	ColOpen *op = NULL;
	bool started = false;
	ListCell *lc;
	foreach (lc, b->held)
		arr[i++] = lfirst(lc);
	CF_CALL(b->index, sift_rs_colb_spill_start_run(b->index, sift_col_final_name(b->index), b->cxt, b->heldcxt, b->r->schema, leaf, b->scope_leaf, b->budget, r3_spill_run_cap(b->run_cap), b->entries, b->ksample, b->nksample, arr, nh, b->held_rows, sift_rs_colb_open_allowed(b->shared, b->scope_leaf, OidIsValid(b->btree)), r3_spill_fits, sift_colk_run_rows, &s->g, &op, &s->cx, &s->plan, &s->chunk, &s->file, &s->rows, &s->scratch, &b->spill_aim, &b->spill_run_rows, &started, &_sift_eb));
	pfree(arr);
	if (!started)
		return false;
	if (op != NULL) {
		b->open = op;
		colb_open_take_held(b);
		return true;
	}
	b->spill = s;
	list_free(b->held);
	b->held = NIL;
	b->held_rows = 0;
	b->trimmed = 0;
	return true;
}
static void r3_spill_run(ColBuild *b) {
	if (b->batch->nrows == 0)
		return;
	sift_cbatch_trim(b->batch);
	b->held = list_make1(b->batch);
	b->held_rows = b->batch->nrows;
	colb_write_run(b, false);
	b->batch = sift_cbatch_create(b->heldcxt, b->r->schema);
	b->batch->keyed = b->batch->unsorted = true;
}
static SiftStatus r3_spill_run_cb(void *ctx, SiftErrBuf *eb) { CF_TRY(eb, r3_spill_run((ColBuild *) ctx)); }
static MemoryContext r3_switch_mcxt_cb(MemoryContext cx) { return MemoryContextSwitchTo(cx); }
void colb_spill_batch(ColBuild *b, const SiftColBatch *batch) {
	ColSpill *s = b->spill;
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_build_spool", s->cx, false, sift_colb_budget(1));
	CF_CALL(b->index, sift_rs_colb_spill_batch(&s->g, s->cx, s->plan, s->chunk, s->file, s->rows, batch, &_sift_eb));
	if (s->plan != NULL)
		sift_mem_assert_within(&mt);
}
void colb_spill_finish(ColBuild *b) {
	ColSpill *s = b->spill;
	const SiftColSchema *sc = b->r->schema;
	MemoryContext rcx = AllocSetContextCreate(b->cxt, "sift_col build range row", ALLOCSET_DEFAULT_SIZES);
	SiftColRow row;
	b->spill = NULL;
	b->spill_final = true;
	row.val = MemoryContextAlloc(b->cxt, sc->ncols * sizeof(SiftColValue));
	row.elem = MemoryContextAllocZero(b->cxt, (sc->ncols + 1) * sizeof(SiftColValue *));
	MemoryContextReset(b->heldcxt);
	b->held = NIL;
	b->held_rows = 0;
	b->trimmed = 0;
	b->batch = sift_cbatch_create(b->heldcxt, sc);
	b->batch->keyed = b->batch->unsorted = true;
	CF_CALL(b->index, sift_rs_colb_spill_finish_drain(s->g.n, s->plan != NULL, s->chunk, s->file, s->rows, b->spill_run_rows, rcx, &row, &b->batch, r3_spill_run_cb, r3_switch_mcxt_cb, b, &_sift_eb));
	if (s->plan == NULL)
		pfree(s->scratch.data);
	MemoryContextDelete(s->cx);
	MemoryContextDelete(rcx);
}
static void r3_sample_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state) {
	R3Sample *sm = state;
	(void) index;
	(void) alive;
	if (sm->seen++ != sm->next)
		return;
	sm->next = sift_sample_next(sm->next, sm->stride);
	for (int i = 0; i < sm->nof; i++) {
		R3SampleKeys *k = &sm->of[i];
		if (k->scope < 0) {
			SiftColRow row;
			sift_col_make_row(sm->b->r, tid, values, isnull, &row, sm->cx);
			if (!row.val[k->leaf].isnull && !row.val[k->leaf].overflow && k->n < k->cap)
				k->keys[k->n++] = colb_key_of(&sm->b->r->schema->cols[k->leaf], &row.val[k->leaf]);
		} else if (!isnull[k->att - 1]) {
			MemoryContext old = MemoryContextSwitchTo(sm->b->cxt);
			int64 m = sift_scope_fill_member(sm->b->sfill, k->scope, k->type, values[k->att - 1]);
			uint32 n = sift_scope_fill_expand(sm->b->sfill, k->scope, &m, NULL, 1, &sm->row, &sm->key, &sm->rowcap);
			MemoryContextSwitchTo(old);
			k->rows++;
			k->entries += n;
			for (uint32 j = 0; j < n && k->n < k->cap; j++)
				k->keys[k->n++] = sm->key[j];
		}
	}
	MemoryContextReset(sm->cx);
}
static void r3_sample_add(R3Sample *sm, ColBuild *b, int scope) {
	R3SampleKeys *k = &sm->of[sm->nof++];
	k->b = b;
	k->leaf = colb_key_leaf(b->r);
	k->scope = scope;
	k->cap = 200000;
	if (scope >= 0) {
		const SiftColRel *r = sm->b->r;
		k->att = r->schema->cols[r->scope_leaf[scope]].attno;
		k->type = TupleDescAttr(RelationGetDescr(sm->b->index), k->att - 1)->atttypid;
		k->cap = 100000 * SCOPE_ROWS_FACTOR;
	}
	k->keys = MemoryContextAlloc(b->cxt, k->cap * sizeof(int64));
}
void colb_spill_sample(ColBuild *b, Relation heap, IndexInfo *info) {
	BlockNumber nb = RelationGetNumberOfBlocks(heap);
	uint32 nsb = (nb + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES, take;
	R3Sample sm = {.b = b};
	if (sift_col_key_cut(b->r) && !b->shared && colb_spill_leaf_of(b->r, nb, b->total_rows, b->budget) >= 0)
		r3_sample_add(&sm, b, -1);
	for (int s = 0; s < b->nscope; s++)
		if (!b->scope[s]->shared && colb_spill_leaf_of(b->scope[s]->r, (uint64) nb * SCOPE_ROWS_FACTOR, b->scope[s]->total_rows, b->scope[s]->budget) >= 0)
			r3_sample_add(&sm, b->scope[s], s);
	if (sm.nof == 0)
		return;
	take = Min(nsb, 512);
	sm.stride = (uint32) Max(((double) b->total_rows / nsb * take) / 100000, 1);
	sm.cx = AllocSetContextCreate(b->cxt, "sift_col build sample", ALLOCSET_SMALL_SIZES);
	for (uint32 i = 0; i < take; i++) {
		BlockNumber st = (BlockNumber) ((uint64) i * nsb / take + nsb / take / 2) * SIFT_SB_PAGES;
		if (st < nb)
			(void) table_index_build_range_scan(heap, b->index, info, false, false, false, st, Min(SIFT_SB_PAGES, nb - st), r3_sample_cb, &sm, NULL);
	}
	MemoryContextDelete(sm.cx);
	for (int i = 0; i < sm.nof; i++) {
		R3SampleKeys *k = &sm.of[i];
		qsort(k->keys, k->n, sizeof(int64), sift_cmp_i64);
		k->b->ksample = k->keys;
		k->b->nksample = k->n;
		if (k->scope >= 0 && k->rows > 0)
			k->b->entries = (uint64) ((double) k->b->total_rows * k->entries / k->rows);
	}
}
void colb_scope_cut(SiftColRel *r, int scope) { r->f1->ncut = sift_scope_cut(r, scope, r->f1->cut); }
void colb_scope_begin(ColBuild *b) {
	b->nscope = b->r->nscope;
	b->metagen = true;
	b->sfill = sift_scope_fill_begin(b->index, b->cxt, b->share);
	b->fill = sift_scope_fill_hook(b->sfill, b->fill, b->r->f1->nconn);
	for (int s = 0; s < b->nscope; s++) {
		ColBuild *sb = colb_alloc(b->index, b->wt, b->budget, NULL, 0, false, 1, s, b->nscope);
		sb->fill = b->fill;
		sb->share = sb->entries = b->total_rows * SCOPE_ROWS_FACTOR;
		b->scope[s] = sb;
	}
}
void colb_scope_feed(ColBuild *b, const SiftColBatch *src) {
	for (int s = 0; s < b->nscope; s++) {
		ColBuild *sb = b->scope[s];
		const SiftCVals *fk = &src->col[sift_scope_fill_fk_leaf(b->sfill, s)];
		uint32 n = sift_scope_fill_expand(b->sfill, s, sift_scope_fill_members(b->sfill, s, src), fk->nulls, src->nrows, &b->srow, &b->skey, &b->scap);
		sb->batch->keyed = sb->batch->unsorted = true;
		for (uint32 i = 0; i < n; i++)
			sift_cbatch_add_scoped(sb->batch, src, b->srow[i], sb->scope_leaf, b->skey[i], sb->r->scope_cols[s]);
		colb_flush_batch(sb);
	}
}
static uint64 r3_segs_sum(const SiftSegEntry *segs, int n, bool bytes) {
	uint64 sum = 0;
	for (int i = 0; i < n; i++)
		sum += bytes ? segs[i].bytes : segs[i].ndocs;
	return sum;
}
SiftStatus sift_r3_ch_scope_report(void *index_p, const void *r_p, int s, uint64 rows, uint64 entries, uint64 before, uint64 added, SiftErrBuf *eb) {
	Relation index = (Relation) index_p;
	const SiftColRel *r = (const SiftColRel *) r_p;
	const char *name = r->schema->cols[r->scope_leaf[s]].path;
	char *what = NULL;
	double limit = 0;
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(eb, st) {
		what = pnstrdup(name, strlen(name) - strlen("#scope"));
		limit = sift_scope_specs(index)->s[s]->max_multiplicity;
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK)
		return st;
	return sift_rs_colb_scope_report_msg(what, limit, rows, entries, before, added, eb);
}
void colb_scope_gather(ColBuild *b) {
	for (int s = 0; s < b->nscope; s++)
		sift_scope_report(b->index, b->r, s, r3_segs_sum(b->segs, b->nsegs, false), r3_segs_sum(b->scope[s]->segs, b->scope[s]->nsegs, false), r3_segs_sum(b->segs, b->nsegs, true), r3_segs_sum(b->scope[s]->segs, b->scope[s]->nsegs, true));
	for (int s = 0; s < b->nscope; s++) {
		const ColBuild *sb = b->scope[s];
		colb_segs_room(b, sb->nsegs);
		memcpy(b->segs + b->nsegs, sb->segs, sb->nsegs * sizeof(SiftSegEntry));
		for (int i = 0; i < sb->nsegs; i++) {
			b->segs[b->nsegs + i].flags |= SIFT_SEG_SCOPE;
			b->segs[b->nsegs + i].pad = s;
		}
		b->nsegs += sb->nsegs;
	}
}
void colb_scope_say_rollup(Relation index) {
	SiftDirSnapshot *snap = sift_dir_read(index);
	CF_CALL(index, sift_rs_colb_scope_say_rollup(index, sift_col_final_name(index), sift_col_options_rollup_columns(index), CurrentMemoryContext, snap->segs, snap->nsegs, (double) RelationGetNumberOfBlocks(index) * BLCKSZ, &_sift_eb));
}
void colb_segs_room(ColBuild *b, int n) {
	if (b->nsegs + n <= b->segcap)
		return;
	if (b->segs_fixed || b->nsegs + n > SIFT_DIR_WIDE_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_col build needs more than %d segments", Min(b->segcap, SIFT_DIR_WIDE_MAX)), errhint("Raise maintenance_work_mem: each segment holds up to half of it.")));
	int ncap = Min(Max(b->segcap * 2, b->nsegs + n), SIFT_DIR_WIDE_MAX);
	b->segs = repalloc(b->segs, ncap * sizeof(SiftSegEntry));
	b->segcap = ncap;
}
static uint64 r3_next_gen(ColBuild *b) { return b->shared || b->lvl || b->metagen ? sift_store_new_gen(b->index) : b->nsegs + 1; }
SiftColSegWriter *colb_writer_begin(ColBuild *b, MemoryContext *wcxt, Size budget) {
	*wcxt = AllocSetContextCreate(b->cxt, "sift_col build segment", ALLOCSET_DEFAULT_SIZES);
	SiftColSegWriter *w = sift_colw_begin(b->wt, r3_next_gen(b), b->r->schema, b->r->f1->policy, sift_col_format_minor, *wcxt, budget);
	if (b->fill != NULL)
		sift_colw_set_fill(w, b->fill);
	sift_colw_set_index_rows(w, b->total_rows);
	sift_colw_set_preagg(w, &b->r->f1->pagg);
	sift_colw_set_keyed(w, b->aim, b->r->f1->cut, b->r->f1->ncut);
	return w;
}
void colb_writer_end(ColBuild *b, SiftColSegWriter *w, MemoryContext wcxt) {
	colb_segs_room(b, 1);
	sift_colb_peak_note();
	sift_colw_finish(w, &b->segs[b->nsegs++]);
	sift_colb_peak_note();
	MemoryContextDelete(wcxt);
}
static void r3_end_segment(ColBuild *b) {
	if (b->w != NULL) {
		colb_writer_end(b, b->w, b->wcxt);
		b->w = NULL;
	}
}
void colb_write_run(ColBuild *b, bool last) {
	int n = list_length(b->held), i = 0;
	SiftColBatch **in = palloc_array(SiftColBatch *, n);
	ListCell *lc;
	foreach (lc, b->held)
		in[i++] = lfirst(lc);
	b->aim = b->spill_aim > 0 ? b->spill_aim : sift_colk_run_rows(b->index, in, n);
	b->w = colb_writer_begin(b, &b->wcxt, b->budget);
	MemoryContext old = MemoryContextSwitchTo(b->wcxt);
	b->unit_base += sift_colk_write(b->w, in, n, b->r->schema, b->r->f1->cut, b->r->f1->ncut, sift_colk_unit_rows(b->aim), b->wcxt, b->spill_final ? b->unit_base : 0) * (b->spill_final ? 1 : 0);
	MemoryContextSwitchTo(old);
	sift_colb_peak_note();
	r3_end_segment(b);
	b->lvl[b->nsegs - 1] = 0;
	pfree(in);
	list_free(b->held);
	b->held = NIL;
	b->held_rows = 0;
	b->trimmed = 0;
	MemoryContextReset(b->heldcxt);
	if (!last)
		colb_make_room(b);
}
void colb_flush_batch(ColBuild *b) {
	if (b->batch == NULL || b->batch->nrows == 0)
		return;
	sift_colb_peak_note();
	colb_scope_feed(b, b->batch);
	if (b->spill != NULL) {
		colb_spill_batch(b, b->batch);
		sift_cbatch_reset(b->batch, 0);
		return;
	}
	if (sift_col_key_cut(b->r)) {
		Size bef = MemoryContextMemAllocated(b->heldcxt, true), held;
		sift_cbatch_trim(b->batch);
		held = MemoryContextMemAllocated(b->heldcxt, true);
		b->trimmed += bef - held;
		b->held = lappend(b->held, b->batch);
		b->held_rows += b->batch->nrows;
		if (held > (Size) ((double) b->budget * held / (held + b->trimmed)))
			if (b->spill_tried || (b->spill_tried = true, !colb_spill_start(b)))
				colb_write_run(b, false);
		b->batch = sift_cbatch_create(b->heldcxt, b->r->schema);
		return;
	}
	if (b->w == NULL) {
		b->wcxt = AllocSetContextCreate(b->cxt, "sift_col build segment", ALLOCSET_DEFAULT_SIZES);
		b->w = sift_colw_begin(b->wt, r3_next_gen(b), b->r->schema, b->r->f1->policy, sift_col_format_minor, b->wcxt, b->budget);
		if (b->fill != NULL)
			sift_colw_set_fill(b->w, b->fill);
		sift_colw_set_index_rows(b->w, b->total_rows);
		sift_colw_set_preagg(b->w, &b->r->f1->pagg);
	}
	sift_colw_add(b->w, b->batch);
	if (sift_colw_full(b->w))
		r3_end_segment(b);
	sift_cbatch_reset(b->batch, 0);
}
static SiftStatus r3_flush_batch_cb(void *ctx, SiftErrBuf *eb) { CF_TRY(eb, colb_flush_batch((ColBuild *) ctx)); }
static void r3_flush_page(ColBuild *b) {
	if (b->nrows == 0)
		return;
	BuildWriterEnvC env = r3_env(b);
	CF_CALL(b->index, sift_rs_colb_flush_page(b->rows, b->nrows, SIFT_SB_SHIFT, &b->open, &env, &b->batch, r3_flush_batch_cb, b, b->pagecxt, &_sift_eb));
	b->nrows = 0;
}
static void r3_build_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state) {
	ColBuild *b = state;
	SiftColRow row;
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	(void) alive;
#ifdef SIFT_TESTING
	sift_col_test_inval(index);
#endif
	if (blk != b->page) {
		r3_flush_page(b);
		b->page = blk;
		b->pages_seen++;
	}
	if (b->nrows == b->maxrows) {
		b->maxrows *= 2;
		b->rows = repalloc(b->rows, b->maxrows * sizeof(SiftColRow)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	}
	sift_col_make_row(b->r, tid, values, isnull, &row, b->tmpcxt);
	sift_rs_colb_copy_row(b->r->schema, &row, &b->rows[b->nrows++], b->pagecxt);
	MemoryContextReset(b->tmpcxt);
	if (++b->indexed - b->reported >= 1024)
		colb_report_rows(b);
}
static double r3_heap_tuples(Relation heap, BlockNumber pages) {
	BlockNumber take = Min(pages, 64);
	uint64 rows = 0;
	for (BlockNumber i = 0; i < take; i++) {
		Buffer buf = ReadBuffer(heap, (BlockNumber) ((uint64) i * pages / take));
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		Page pg = BufferGetPage(buf);
		for (OffsetNumber off = FirstOffsetNumber, last = PageGetMaxOffsetNumber(pg); off <= last; off++)
			rows += ItemIdIsNormal(PageGetItemId(pg, off));
		UnlockReleaseBuffer(buf);
	}
	return take > 0 ? (double) rows * pages / take : 0;
}
ColBuild *colb_alloc(Relation index, SiftWriteTarget *wt, Size budget, SiftSegEntry *segs, int segcap, bool shared, int nslots, int scope, int nscope) {
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col build", ALLOCSET_DEFAULT_SIZES);
	ColBuild *b = MemoryContextAllocZero(cxt, sizeof(ColBuild));
	int parts = nslots * (1 + nscope);
	b->index = index;
	b->r = sift_col_rel_private(index, cxt);
	b->scope_leaf = -1;
	if (scope >= 0) {
		colb_scope_cut(b->r, scope);
		sift_cpagg_spec_keep(&b->r->f1->pagg, b->r->schema, b->r->scope_cols[scope]);
		b->scope_leaf = b->r->scope_leaf[scope];
	}
	b->cxt = cxt;
	b->pagecxt = AllocSetContextCreate(cxt, "sift_col build page", ALLOCSET_DEFAULT_SIZES);
	b->tmpcxt = AllocSetContextCreate(cxt, "sift_col build tuple", ALLOCSET_DEFAULT_SIZES);
	b->wt = wt;
	b->budget = sift_col_key_cut(b->r) ? budget : sift_colb_budget(parts);
	b->run_cap = Max(budget, (Size) maintenance_work_mem * 1024 * 11 / 16 / parts);
#ifdef SIFT_TESTING
	if (sift_test_col_segment_kb > 0)
		b->run_cap = b->budget = (Size) sift_test_col_segment_kb * 1024;
#endif
	if (sift_col_key_cut(b->r)) {
		b->maxruns = Max(SIFT_COL_BUILD_RUNS / parts, 3);
#ifdef SIFT_TESTING
		if (sift_test_col_build_runs > 0)
			b->maxruns = Max(sift_test_col_build_runs / (1 + nscope), 3);
#endif
		b->heldcxt = AllocSetContextCreate(cxt, "sift_col build rows", ALLOCSET_DEFAULT_SIZES);
		b->lvl = MemoryContextAllocZero(cxt, b->maxruns);
	}
	b->batch = sift_cbatch_create(b->heldcxt ? b->heldcxt : cxt, b->r->schema);
	b->maxrows = 512;
	b->rows = MemoryContextAlloc(cxt, b->maxrows * sizeof(SiftColRow)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	b->page = InvalidBlockNumber;
	b->segs_fixed = segs != NULL;
	b->segcap = segs != NULL ? segcap : 16;
	b->segs = segs != NULL ? segs : MemoryContextAlloc(cxt, b->segcap * sizeof(SiftSegEntry));
	b->shared = shared;
	Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
	BlockNumber pages;
	double tuples, avf;
	if (heap->rd_rel->relam == HEAP_TABLE_AM_OID) {
		pages = RelationGetNumberOfBlocks(heap);
		tuples = r3_heap_tuples(heap, pages);
	} else
		table_relation_estimate_size(heap, NULL, &pages, &tuples, &avf);
	b->total_rows = b->entries = tuples >= (double) PG_UINT64_MAX ? PG_UINT64_MAX : (uint64) tuples;
	b->share = b->total_rows / nslots;
	b->heap_pages = pages;
	b->nslots = nslots;
	table_close(heap, NoLock);
	return b;
}
double sift_colb_scan(ColBuild *b, Relation heap, IndexInfo *info) {
	MemoryContext old = MemoryContextSwitchTo(b->cxt);
	double tuples;
	if (OidIsValid(b->btree)) {
		Snapshot snap = RegisterSnapshot(info->ii_Concurrent ? GetTransactionSnapshot() : GetLatestSnapshot());
		info->ii_BrokenHotChain = true;
		tuples = colb_btree_scan(b, heap, info, snap, b->btree, NULL);
		UnregisterSnapshot(snap);
	} else {
		if (sift_col_key_cut(b->r) || b->nscope > 0)
			colb_spill_sample(b, heap, info);
		tuples = table_index_build_scan(heap, b->index, info, false, true, r3_build_cb, b, NULL);
	}
	MemoryContextSwitchTo(old);
	colb_report_rows(b);
	return tuples;
}
double sift_colb_scan_sb(ColBuild *b, Relation heap, IndexInfo *info, Snapshot snapshot, uint32 sb, BlockNumber nblocks) {
	MemoryContext old = MemoryContextSwitchTo(b->cxt);
	BlockNumber st = (BlockNumber) sb << SIFT_SB_SHIFT;
	TableScanDesc scan = table_beginscan_strat(heap, snapshot, 0, NULL, true, false);
	heap_setscanlimits(scan, st, Min(SIFT_SB_PAGES, nblocks - st));
	double tuples = table_index_build_range_scan(heap, b->index, info, true, false, false, 0, InvalidBlockNumber, r3_build_cb, b, scan);
	MemoryContextSwitchTo(old);
	pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, Min(SIFT_SB_PAGES, nblocks - st));
	colb_report_rows(b);
	return tuples;
}
static void r3_finish_runs(ColBuild *b) {
	if (b->open != NULL)
		colb_open_finish(b);
	if (b->spill != NULL)
		colb_spill_finish(b);
	if (b->held != NIL)
		colb_write_run(b, true);
	r3_end_segment(b);
}
int sift_colb_end(ColBuild *b) {
	r3_flush_page(b);
	colb_flush_batch(b);
	r3_finish_runs(b);
	for (int s = 0; s < b->nscope; s++)
		r3_finish_runs(b->scope[s]);
	sift_conn_fill_end(b->fill);
	colb_scope_gather(b);
	colb_report_rows(b);
	return b->nsegs;
}
SiftSegEntry *sift_colb_segments(const ColBuild *b) { return b->segs; }
void colb_report_rows(ColBuild *b) {
	pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (int64) (b->indexed - b->reported));
	b->reported = b->indexed;
}
ColBuild *sift_colb_begin(Relation index, SiftWriteTarget *wt, Size budget, SiftSegEntry *segs, int segcap, bool shared, int nslots, bool scopes) {
	int nscope = scopes ? sift_col_rel(index)->nscope : 0;
	ColBuild *b = colb_alloc(index, wt, nscope > 0 ? budget / (1 + nscope) : budget, segs, segcap, shared, nslots, -1, nscope);
	b->fill = sift_conn_fill_begin(index, b->cxt, b->share);
	if (nscope > 0)
		colb_scope_begin(b);
	return b;
}
double sift_colb_rows(const ColBuild *b) { return b->indexed; }
void sift_colb_free(ColBuild *b) {
	for (int s = 0; s < b->nscope; s++)
		MemoryContextDelete(b->scope[s]->cxt);
	MemoryContextDelete(b->cxt);
}
static IndexBuildResult *r3_serial_build(Relation heap, Relation index, IndexInfo *info, const BtPlan *plan) {
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	bool key_cut = sift_col_key_cut(sift_col_rel(index)) || sift_col_rel(index)->nscope > 0;
	if (key_cut)
		sift_colb_init_meta(index);
	SiftWriteTarget *wt = sift_wt_begin(index, key_cut ? SIFT_WRITE_SHARED : SIFT_WRITE_BULK);
	ColBuild *b = sift_colb_begin(index, wt, sift_colb_budget(1), NULL, 0, false, 1, !info->ii_Concurrent);
	b->btree = plan ? plan->btree : InvalidOid;
	int nsegs = 0;
	ColScanAcc *acc = palloc0(sizeof(ColScanAcc));
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_build", b->cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	SpinLockInit(&acc->mutex);
	PG_TRY();
	{
		sift_colb_scan_watch(acc);
		sift_build_heap_total(heap);
		pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_SCAN);
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN);
#endif
		res->heap_tuples = sift_col_journal_empty ? 0 : sift_colb_scan(b, heap, info);
		pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_WRITE);
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE);
#endif
		nsegs = sift_colb_end(b);
		sift_mem_assert_within(&mt);
	}
	PG_FINALLY();
	{
		sift_colb_scan_watch(NULL);
	}
	PG_END_TRY();
	sift_colb_scan_report(index, acc);
	res->index_tuples = sift_colb_rows(b);
	if (!key_cut)
		sift_store_init_meta_ex(wt, 0, 0, b->r->schema->hash, SIFT_COL_META_FLAG);
	sift_wt_finish(wt);
	sift_colb_publish(index, sift_colb_segments(b), nsegs, !info->ii_Concurrent && sift_col_track_on(index));
	sift_colb_free(b);
	return res;
}
SiftStatus sift_cpg_bld_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(eb, st) {
		switch (op) {
		case 0: {
			Relation heap = c->p[0], index = c->p[1];
			IndexInfo *info = c->p[2];
			Oid buffered;
			bool chosen, scoped;
#ifdef SIFT_TESTING
			c->i[1] = heap->pgstat_info == NULL ? 0 : heap->pgstat_info->counts.blocks_fetched;
#endif
			c->b[0] = sift_cwbuf_pending(&buffered) && buffered == RelationGetRelid(index);
			sift_cwbuf_discard(RelationGetRelid(index));
			sift_cwbuf_arena_forget(RelationGetRelid(index));
			sift_cwbuf_batches_forget(index);
			sift_cwbuf_lookup_forget(index);
			if (heap->rd_tableam != GetHeapamTableAmRoutine())
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes require a heap table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
			sift_list_lookup_format1(index);
			sift_conn_auto(heap, index);
			sift_conn_route_check_parents(heap, index, SIFT_FORMAT_MAJOR);
			sift_conn_resolve(heap, index);
			sift_scope_resolve(heap, index, false, info->ii_Concurrent ? SIFT_JOURNAL_DEFER : SIFT_JOURNAL_PLAIN);
			sift_scope_precheck(heap, index);
#ifdef SIFT_TESTING
			sift_test_col_merge_slices = 0;
			r3_peak_begin();
#endif
			sift_col_auto_arrlen(index);
			sift_col_auto_paths(heap, index, NULL);
			sift_col_auto_cube(heap, index);
			sift_col_auto_rows(heap, index);
			chosen = sift_col_auto_keys(heap, index);
			sift_col_auto_gorder(heap, index, true);
			sift_col_row_key_prepare(heap, index);
			sift_col_track_check(heap, index);
			sift_col_auto_point(heap, index);
			scoped = !info->ii_Concurrent && sift_scope_specs(index) != NULL;
			if (scoped) {
				sift_scope_start(heap, index, true);
				PushActiveSnapshot(GetLatestSnapshot());
			}
			if (RelationGetNumberOfBlocks(heap) == 0)
				info->ii_ParallelWorkers = 0;
			c->b[1] = chosen;
			c->b[2] = scoped;
			c->b[3] = info->ii_Concurrent;
			c->u[0] = sift_col_journal_empty ? 1 : 0;
			c->i[0] = info->ii_ParallelWorkers;
			break;
		}
		case 1:
			c->p[3] = sift_colp_build(c->p[0], c->p[1], c->p[2]);
			break;
		case 2:
			c->p[4] = r3_serial_build(c->p[0], c->p[1], c->p[2], c->p[3]);
			break;
		case 3: {
			Relation heap = c->p[0], index = c->p[1];
			if (c->b[0])
				PopActiveSnapshot();
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL);
#endif
			if (c->b[1] && sift_scope_specs(index) != NULL)
				sift_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY);
			if (sift_col_track_on(index)) {
				sift_col_log_create(index);
				sift_col_track_install(heap, index, c->b[1]);
				sift_conn_build(heap, index);
			} else
				sift_col_track_reconcile(index);
			sift_conn_start(heap, index);
			sift_scope_start(heap, index, c->b[1]);
			if (sift_scope_specs(index) != NULL)
				sift_scope_floor_after_build(index);
			if (c->b[2])
				sift_col_auto_keys_report(index);
			sift_col_choices_say(heap, index, (int)c->i[0], true);
#ifdef SIFT_TESTING
			sift_test_col_build_table_buffers = (int)((heap->pgstat_info == NULL ? 0 : heap->pgstat_info->counts.blocks_fetched) - c->i[1]);
#endif
			break;
		}
		default:
			break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
char *sift_col_ambuildphasename(int64 phase) {
	return unconstify(char *, sift_rs_col_ambuildphasename(phase));
}
IndexBuildResult *sift_col_ambuild(Relation heap, Relation index, IndexInfo *info) {
	Oid outer = sift_col_building;
	IndexBuildResult *volatile res = NULL;
	sift_col_building = RelationGetRelid(index);
	PG_TRY();
	{
		void *out = NULL;
		SIFT_RS_CALL(NULL, sift_rs_col_ambuild(heap, index, info, &out, &_sift_eb));
		res = out;
	}
	PG_FINALLY();
	{
		sift_col_building = outer;
	}
	PG_END_TRY();
	return res;
}
void sift_col_ambuildempty(Relation index) {
	CF_CALL(NULL, sift_rs_colb_init_meta(index, true, &_sift_eb));
}
void sift_colb_init_meta(Relation index) {
	CF_CALL(NULL, sift_rs_colb_init_meta(index, false, &_sift_eb));
}
void sift_colb_publish(Relation index, SiftSegEntry *segs, int nsegs, bool stamped) {
	CF_CALL(NULL, sift_rs_colb_publish(index, segs, nsegs, stamped, &_sift_eb));
}
Size sift_colb_budget(int nslots) {
	return sift_rs_colb_budget(nslots);
}
int sift_colb_segs_bound(Relation index, uint32 nsbs) {
	return sift_rs_colb_segs_bound(index, nsbs);
}
void sift_scope_refuse(const char *what, double limit, uint64 entries, uint64 rows, bool estimated, double before, double added) {
	CF_CALL(NULL, sift_rs_scope_refuse(what, limit, entries, rows, estimated, before, added, &_sift_eb));
}
void sift_scope_report(Relation index, const SiftColRel *r, int s, uint64 rows, uint64 entries, uint64 before, uint64 added) {
	CF_CALL(NULL, sift_rs_scope_report(index, r, s, rows, entries, before, added, &_sift_eb));
}
