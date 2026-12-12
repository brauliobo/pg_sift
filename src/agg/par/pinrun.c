/*
 * agg/par/pinrun.c - the driver of agg/par/pinrun.h.
 *
 * A thread folds the batch of a granule into agg/par/group.h; every group that comes out of it, from a thread or from the drain of an overflow, is a record in the stream of that thread, and the
 * leader reads the streams to the operator's fold when the run is over. A stream that is full says so, and the groups of the threads are then not the whole answer: every granule is read by the scan.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/par/gsink.h"
#include "agg/par/pinrun.h"
#include "agg/par/star_run.h"
#include "agg/par/tseries_run.h"
#include "core/memtrack.h"
#include "core/par/pool.h"

#define WORK_BYTES		(4u << 20)
#define STATE_MIN		(8u << 20)
#define SINK_MIN_BYTES	(1u << 20)
#define TSERIES_SCRATCH_BYTES	(2u << 20)

/* Largest thread count in [2, max_threads] whose fixed + minimum arenas fit the budget of the threads (sift_par_thread_hash_bytes), or 0 when even 2 do not. */
static int
pin_fit_threads(size_t scratch_bytes, int max_threads)
{
	const uint64 budget = sift_par_thread_hash_bytes(1);
	const uint64 min_per_thread = (uint64) scratch_bytes + WORK_BYTES + STATE_MIN + SINK_MIN_BYTES;

	if (max_threads < 2)
		return 0;
	return (int) Min((uint64) max_threads, budget / min_per_thread);
}

struct SiftAggPinRun
{
	SiftAggPinDesc d;
	const SiftAggSpec *spec;
	SiftAggScanStats *stats;
	Relation	index;
	SiftPinWin *win;
	SiftParGroup *grp;
	SiftAggGSink *sink;
	uint32		fed;
	uint32		npending;
	uint32	   *pending;		/* the granules a thread left to the leader */
	struct
	{
		uint64		rows;
		char		pad[56];
	}			w[SIFT_PAR_MAX_THREADS];
};

static void
pin_emit(void *arg, int worker, const SiftParGroupRow *row)
{
	sift_agg_gsink_emit(((SiftAggPinRun *) arg)->sink, worker, row);
}

/* ---- a thread ---- */

static bool
pin_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	SiftAggPinRun *r = arg;

	if (!r->d.fill(r->d.arg, worker, sift_pin_win_slot(r->win, lo), scratch, out, err))
		return false;
	r->w[worker].rows += out->n;
	return true;
}

/* ---- the driver ---- */

static bool
op_feed(void *vr, uint32 item)
{
	SiftAggPinRun *r = vr;
	const bool	fed = sift_pin_win_feed(r->win, item, item);

	r->fed += fed;
	return fed;
}

static void
op_release(void *vr, uint32 item)
{
	sift_pin_win_release(((SiftAggPinRun *) vr)->win, item);
}

static void
op_fallback(void *vr, uint32 item)
{
	SiftAggPinRun *r = vr;

	r->pending[r->npending++] = item;
}

static bool
op_phase1(void *vr, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	return sift_par_group_ops.phase1(((SiftAggPinRun *) vr)->grp, t, lo, hi, scratch, done, err);
}

static bool
op_prepare(void *vr, int t, SiftErr *err)
{
	return sift_par_group_ops.prepare(((SiftAggPinRun *) vr)->grp, t, err);
}

static bool
op_seal(void *vr, uint32 *nparts, SiftErr *err)
{
	return sift_par_group_ops.seal(((SiftAggPinRun *) vr)->grp, nparts, err);
}

static bool
op_phase2(void *vr, int t, uint32 part, SiftArena *work, SiftErr *err)
{
	return sift_par_group_ops.phase2(((SiftAggPinRun *) vr)->grp, t, part, work, err);
}

static void
op_finish(void *vr)
{
	sift_par_group_ops.finish(((SiftAggPinRun *) vr)->grp);
}

static void
op_overflow(void *vr, const SiftParRange *left, uint32 nleft)
{
	sift_par_group_ops.overflow_drain(((SiftAggPinRun *) vr)->grp, left, nleft);
}

static const SiftParOps pin_ops = {.feed_slot = op_feed,.release_slot = op_release,.fallback_item = op_fallback,.phase1 = op_phase1,.prepare = op_prepare,.seal = op_seal,.phase2 = op_phase2,
	.finish = op_finish,.overflow_drain = op_overflow};

SiftAggPinRun *
sift_agg_pinrun_new(const SiftAggPinDesc *d, const SiftAggSpec *spec, SiftAggScanStats *stats, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg)
{
	SiftAggPinRun *r;

	if (pin_fit_threads(d->scratch_bytes, sift_par_pool_threads()) < 2)
		return NULL;
	r = palloc0(sizeof(SiftAggPinRun));
	r->d = *d;
	r->spec = spec;
	r->stats = stats;
	r->index = index;
	r->win = sift_pin_win_new(index, snap, d->leaf, d->nleaves, 2 * sift_par_pool_threads(), part_ok, part_arg);
	return r;
}

SiftPinWin *
sift_agg_pinrun_window(SiftAggPinRun *r)
{
	return r->win;
}

static void
replay_items(SiftAggPinRun *r, const uint32 *items, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		sift_pin_win_replay(r->win, items[i]);
}

static void
replay_from(SiftAggPinRun *r, uint32 first)
{
	for (uint32 i = first; i < sift_pin_win_items(r->win); i++)
		sift_pin_win_replay(r->win, i);
}

/*
 * The bytes of the state arena and of the stream of each of nthreads threads: what the rows of the window can fill at most, within the share of the hash aggregate memory that is left after the decode and phase 2
 * arenas (the planner's number of groups is no bound of either: a window of rows holds at most that many groups, and a state arena that fills hands what it folded to the scan)
 */
static bool
arenas_fit(const SiftAggPinRun *r, int nthreads, size_t *state, size_t *sink)
{
	const SiftParGroupSpec *gs = &r->d.gs;
	const uint64 rows = sift_pin_win_rows(r->win);
	const uint32 words = gs->nk + gs->nsum;
	const uint64 rec = gs->strs ? 64 : 8 * (words <= 1 ? 1 : pg_nextpower2_32(words));
	const uint64 out_rec = sift_agg_gsink_record_bytes(gs);
	const uint64 per_thread = sift_par_thread_hash_bytes(nthreads);
	const uint64 fixed = r->d.scratch_bytes + WORK_BYTES;
	uint64		share;

	if (per_thread < fixed + STATE_MIN + SINK_MIN_BYTES)
		return false;
	share = per_thread - fixed;
	*state = Max((uint64) STATE_MIN, Min(Min(4 * rec * rows / nthreads, share * 5 / 6), (uint64) SIFT_PAR_GROUP_ARENA_MAX));
	*sink = Max((uint64) SINK_MIN_BYTES, Min(2 * out_rec * rows / nthreads, Min(share / 6, share - *state)));
	return true;
}

static void
run_threads(SiftAggPinRun *r, int nthreads, size_t state, size_t sink)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg pin run");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint32 items = sift_pin_win_items(r->win);
	SiftParArenas *ar = sift_par_arenas_create(cx, nthreads, r->d.scratch_bytes, state, WORK_BYTES);
	const SiftParGroupHooks hooks = {.fill = pin_fill,.emit = pin_emit,.arg = r};
	SiftErr		err = {0};
	bool		done;
	bool		kept;

	if (r->d.prepare != NULL)
		r->d.prepare(r->d.arg, cx, nthreads);
	r->pending = palloc(sizeof(uint32) * items);
	r->sink = sift_agg_gsink_new(cx, &r->d.gs, nthreads, sink);
	r->grp = sift_par_group_create(ar, &r->d.gs, false, sift_pin_win_rows(r->win), &hooks, &err);
	if (r->grp == NULL)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		replay_from(r, 0);
		return;
	}
	done = sift_par_run(&(SiftParCfg) {.mode = SIFT_PAR_RING,.nthreads = nthreads,.ring_slots = 2 * nthreads}, &pin_ops, r, ar, r->index);
	MemoryContextSwitchTo(old);
	kept = !sift_agg_gsink_full(r->sink);
	if (kept)
	{
		const bool	bulk = done && r->d.bulk != NULL && sift_agg_group_bulk_begin(r->d.bulk, sift_agg_gsink_records(r->sink));

		sift_agg_gsink_drain(r->sink, r->d.fold, r->d.arg);
		if (bulk)
			sift_agg_group_bulk_end(r->d.bulk);
		for (int t = 0; t < nthreads; t++)
			r->stats->rows += r->w[t].rows;
		replay_items(r, r->pending, r->npending);
		if (!done)
			replay_from(r, r->fed);
	}
	else
		replay_from(r, 0);
	elog(DEBUG1, "sift agg %s: %u granules on %d threads, %s (%u left to the scan)", r->d.name, items, nthreads, kept ? "folded by the threads" : "the groups outgrew the stream: replayed by the scan",
		 kept ? r->npending + (done ? 0 : items - r->fed) : items);
	MemoryContextDelete(cx);
}

void
sift_agg_pinrun_end(SiftAggPinRun *r)
{
	const uint32 items = sift_pin_win_items(r->win);
	const int	max_threads = Min(sift_par_pool_threads(), (int) Max(items, 1));
	const int	nthreads = pin_fit_threads(r->d.scratch_bytes, max_threads);
	size_t		state = 0,
				sink = 0;

	PG_TRY();
	{
		if (items == 0)
			elog(DEBUG1, "sift agg %s: no granule handed over (%u refused)", r->d.name, sift_pin_win_refused(r->win));
		else if (nthreads < 2 || !arenas_fit(r, nthreads, &state, &sink))
		{
			elog(DEBUG1, "sift agg %s: %u granules replayed by the scan (the arenas do not fit the hash aggregate memory: %d threads, %zu state, %zu sink, scratch %zu)", r->d.name, items, max_threads, state, sink, r->d.scratch_bytes);
			replay_from(r, 0);
		}
		else
			run_threads(r, nthreads, state, sink);
	}
	PG_FINALLY();
	{
		sift_pin_win_end(r->win);
	}
	PG_END_TRY();
	pfree(r);
}

/* ---- the statements ---- */

bool
sift_agg_pin_slot_cols(const SiftPinSlot *sl, SiftArena *a, SiftErr *err, const int *leaf, int nleaves, SiftParCol *col, uint64 **active, uint32 *nact)
{
	struct SiftStrMemo *memo = sift_pin_memo_new(a);
	uint16	   *rows = NULL;
	const int	n = sift_pin_slot_nrows(sl);

	*active = sift_arena_alloc(a, SIFT_PIN_ACTIVE_WORDS * sizeof(uint64), SIFT_ARENA_ALIGN);
	if (memo == NULL || *active == NULL)
		return sift_err_fill(err, SIFT_ERR_ARENA_FULL, 0, a->cap - a->used, "the arena of the thread has no room for a granule"), false;
	if (!sift_pin_slot_filter_a(sl, a, err, memo, *active, nact))
		return false;
	if (*nact == 0)
		return true;
	if (*nact * 4 < (uint32) n && *nact <= SIFT_PIN_POINT_ROWS_MAX)
	{
		uint32		i = 0;

		rows = sift_arena_alloc(a, *nact * sizeof(uint16), 8);
		if (rows == NULL)
			return sift_err_fill(err, SIFT_ERR_ARENA_FULL, 0, a->cap - a->used, "the arena of the thread has no room for a granule"), false;
		for (int w = 0; w < (n + 63) / 64; w++)
			for (uint64 bits = (*active)[w]; bits != 0; bits &= bits - 1)
				rows[i++] = w * 64 + __builtin_ctzll(bits);
	}
	for (int i = 0; i < nleaves; i++)
	{
		ColView		cv;

		if (!sift_pin_slot_view_a(sl, a, err, memo, leaf[i], false, rows, rows != NULL ? (int) *nact : 0, &cv))
			return false;
		col[i] = (SiftParCol) {.v = cv.i,.isnull = cv.isnull};
	}
	return true;
}

void
sift_agg_pin_fold_row(SiftAggGroup *g, const SiftAggSpec *spec, const SiftParGroupRow *row, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftParWordShape *sh)
{
	SiftAggAccIn acc[SIFT_PAR_WORD_AGGS];
	int			m = 0;

	Assert(spec->naggs <= lengthof(acc));
	for (int j = 0; j < spec->naggs; j++)
	{
		const int	n_at = sh != NULL ? sh->n_slot[j] : -1,
					v_at = sh != NULL ? sh->v_slot[j] : spec->agg[j].kind == SAGG_SUM || spec->agg[j].kind == SAGG_AVG ? m++ : -1;

		acc[j] = (SiftAggAccIn) {.n = (int64) (n_at >= 0 ? row->sum[n_at] : row->count)};
		if (v_at >= 0)
		{
			acc[j].v0 = row->sum[v_at];
			acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
		}
	}
	sift_agg_group_fold_rec(g, key, str, key_nulls, acc);
}

void
sift_agg_pin_fold_words(SiftAggGroup *g, const SiftAggSpec *spec, const SiftParWordShape *sh, const SiftParGroupRow *row)
{
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	uint64		nulls = 0;

	for (int i = 0; i < sh->nk; i++)
	{
		const bool	text = sift_par_group_is_str(&sh->gs, i);
		const bool	null = text ? row->str[i].len == SIFT_STR_NULL : row->key[i] == UINT64_MAX;

		nulls |= (uint64) null << i;
		if (text)
			str[i] = (SiftAggStrIn) {(const char *) row->str[i].p, row->str[i].len};
		else
			key[i] = null ? 0 : (int64) (row->key[i] ^ (UINT64CONST(1) << 63));
	}
	sift_agg_pin_fold_row(g, spec, row, key, str, nulls, sh);
}

/* the threads read the columns of a slot filtered by its scan keys alone: not the members of a document, nor a condition the scan tests on a batch */
static bool
pin_reads(const SiftAggSpec *spec)
{
	return spec->jmembers == NIL && spec->vqual == NIL;
}

bool
sift_agg_pin_wanted(const SiftAggSpec *spec)
{
	return pin_reads(spec) && sift_agg_tseries_wanted(spec) && pin_fit_threads(TSERIES_SCRATCH_BYTES, sift_par_pool_threads()) >= 2;
}

SiftAggPinRun *
sift_agg_pin_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg,
				  const SiftAggPipe *pipe, const SiftAggPinCol *cols, int ncols)
{
	if (sift_par_pool_threads() < 2 || !pin_reads(spec))
		return NULL;
	if (spec->ext != NULL)
		return sift_agg_star_pin_begin(spec, g, stats, index, snap, part_ok, part_arg, pipe, cols, ncols);
	return sift_agg_tseries_begin(spec, g, stats, first, index, snap, part_ok, part_arg);
}
