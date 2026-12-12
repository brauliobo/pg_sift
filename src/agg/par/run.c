/*
 * agg/par/run.c - Sift Aggregate on the compute threads of the backend (agg/par/run.h): the lifecycle every operator shares. The scan hands its granules to the window; at the end of the scan
 * the leader sizes the arenas of the threads from what the window holds, feeds the granules to the threads through the ring of core/par/morsel.h, and puts the answer of the operator into the groups
 * or the rows of the statement. What a thread does with a granule calls nothing of the server (par_load, then the operator's fill).
 *
 * The operators are the kinds of run_int.h: the grouped aggregation (run_group.c), COUNT(DISTINCT) (run_distinct.c) and the Top-N of rows (run_rows.c).
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/par/run_int.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/settings.h"
#include "core/memtrack.h"
#include "core/limits.h"
#include "core/par/pool.h"

static const ParKind *const kinds[] = {&par_kind_group, &par_kind_distinct, &par_kind_rows};

int
par_add_leaf(ParShape *sh, int leaf, bool codes)
{
	if (leaf < 0)
		return -1;
	if (sh->leaf == NULL)
		return 0;
	for (int i = 0; i < sh->nleaves; i++)
		if (sh->leaf[i] == leaf)
		{
			sh->codes[i] &= codes;
			return i;
		}
	SIFT_INVARIANT(sh->nleaves < sh->leaf_cap, "parallel scan: more leaves than relation columns");
	sh->leaf[sh->nleaves] = leaf;
	sh->codes[sh->nleaves] = codes;
	return sh->nleaves++;
}

/* a column the threads read as its leaf stores it: no derived, JSON, scaled or numeric value (the leaf holds the NaN of a numeric out of line, as pin_begin of col/f2/agg/scan.c says) */
bool
par_plain_col(const SiftAggCol *c)
{
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && c->jleaf == 0 && c->scale == 0 && c->attno > 0 && c->attno < SIFT_AGG_IXPR_VATT && c->typid != NUMERICOID;
}

bool
par_keys_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	sh->nk = sp->nkeys;
	if (sp->nkeys > sift_limit(par_group_keys, SIFT_PAR_GROUP_MAX_KEYS))
		return false;
	for (int i = 0; i < sp->nkeys; i++)
	{
		const SiftAggClass cls = sift_agg_class(sp->key[i].typid);

		sh->ktext[i] = cls == SAGG_C_TEXT;
		if (!(sh->ktext[i] || cls == SAGG_C_I32 || cls == SAGG_C_I64) || sift_agg_key_generic(sp, &sp->key[i]) || !par_src_of(sh, sp, first, &sp->key[i], &sh->key_src[i]))
			return false;
	}
	return true;
}

static bool
text_result(SiftAggDeriveKind kind)
{
	return kind == SVD_URL_HOST || kind == SVD_CASE_STR;
}

bool
par_src_of(ParShape *sh, const SiftAggSpec *sp, const int *first, const SiftAggCol *c, ParSrc *s)
{
	const bool	text = sift_agg_class(c->typid) == SAGG_C_TEXT;
	const SiftAggDerive *d = c->derive > 0 ? &sp->derive[c->derive - 1] : NULL;

	*s = (ParSrc) {.d = d};
	if (d == NULL)
	{
		s->at = par_plain_col(c) ? par_add_leaf(sh, par_leaf_of(first, c), text) : -1;
		return s->at >= 0;
	}
	if (c->src != SAGG_SRC_ATTR || c->jleaf != 0 || c->scale != 0 || text != text_result(d->kind) || !par_plain_col(&d->src))
		return false;
	s->at = par_add_leaf(sh, par_leaf_of(first, &d->src), true);
	if (s->at < 0)
		return false;
	for (int i = 0; i < d->ncond; i++)
	{
		if (!par_plain_col(&d->cond[i]))
			return false;
		s->cond[i] = par_add_leaf(sh, par_leaf_of(first, &d->cond[i]), false);
		if (s->cond[i] < 0)
			return false;
	}
	return true;
}

static bool
shape_of(const SiftAggSpec *spec, const int *first, ParShape *sh, const ParShape *base, ParQual *quals)
{
	if (spec->nparts != 0 || spec->ext != NULL || spec->jsonqual != NIL || spec->jmembers != NIL || OidIsValid(spec->text_indexoid) || spec->pgexpr != NIL)
		return false;
	for (int k = 0; k < lengthof(kinds); k++)
	{
		*sh = *base;
		sh->kind = kinds[k];
		if (sh->kind->shape(spec, first, sh) && par_quals_of(spec, first, sh, quals))
			return true;
	}
	return false;
}

/* The state each thread gets: what the operator wants within what the budget leaves; false when the least it needs does not fit, which is known before the scan hands a granule over */
static bool
arenas_size(const ParShape *sh, uint32 groups_est, uint64 rows, int nthreads, ParSizes *sz, size_t *state)
{
	const uint64 each = sift_par_thread_hash_bytes(nthreads);

	sh->kind->sizes(sh, groups_est, rows, nthreads, sz);
	if (each < (uint64) sz->scratch + sz->work + sz->state_min)
		return false;
	*state = Min(Min(sz->state_want, each - sz->scratch - sz->work), SIFT_PAR_GROUP_ARENA_MAX);
	return true;
}

/* Largest thread count in [2, max_threads] whose arenas fit the memory of a hash aggregate, or 0 when even 2 do not. */
static int
fit_threads(const ParShape *sh, uint32 groups_est, uint64 rows, int max_threads, ParSizes *sz, size_t *state)
{
	for (int n = max_threads; n >= 2; n--)
		if (arenas_size(sh, groups_est, rows, n, sz, state))
			return n;
	return 0;
}

bool
sift_agg_par_wanted(const SiftAggSpec *spec)
{
	const ParShape base = {.table = spec->is_table};
	ParShape	sh;
	ParSizes	sz;
	size_t		state;

	return shape_of(spec, NULL, &sh, &base, NULL) && fit_threads(&sh, spec->groups_est, 0, sift_par_pool_threads(), &sz, &state) >= 2;
}

bool
par_arena_full(SiftArena *a, SiftErr *err)
{
	sift_err_fill(err, SIFT_ERR_ARENA_FULL, 0, a->cap - a->used, "the arena of the thread has no room for a granule");
	return false;
}

void *
par_rows_array(SiftArena *scratch, uint32 n, size_t size, SiftErr *err)
{
	void	   *a = sift_arena_alloc(scratch, n * size, 8);

	return a != NULL ? a : (par_arena_full(scratch, err), NULL);
}

uint64 *
par_nonnull_flags(const ParLoad *ld, const ColView *cv, SiftArena *scratch, SiftErr *err)
{
	uint64	   *flag = par_rows_array(scratch, ld->nact, sizeof(uint64), err);

	if (flag != NULL)
		PAR_EACH_ROW(ld, r, i)
			flag[i] = cv->isnull[r] ? 0 : 1;
	return flag;
}

bool
par_serial(SiftErr *err, const char *why)
{
	sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, why);
	return false;
}

bool
par_load(const ParShape *sh, const SiftPinSlot *sl, SiftArena *scratch, SiftErr *err, ParLoad *ld)
{
	struct SiftStrMemo *memo = sift_pin_memo_new(scratch);
	uint16	   *rows = NULL;
	int			nrows = 0;

	ld->n = sift_pin_slot_nrows(sl);
	ld->table = sh->table;
	ld->active = sift_arena_alloc(scratch, SIFT_PIN_ACTIVE_WORDS * sizeof(uint64), SIFT_ARENA_ALIGN);
	if (memo == NULL || ld->active == NULL)
		return par_arena_full(scratch, err);
	if (!sift_pin_slot_filter_a(sl, scratch, err, memo, ld->active, &ld->nact))
		return false;
	if (ld->nact == 0)
		return true;
	if (ld->nact * 4 < ld->n && ld->nact <= SIFT_PIN_POINT_ROWS_MAX)
	{
		if ((rows = sift_arena_alloc(scratch, ld->nact * sizeof(uint16), 8)) == NULL)
			return par_arena_full(scratch, err);
		PAR_EACH_ROW(ld, r, i)
			rows[i] = r;
		nrows = ld->nact;
	}
	ld->cv = sift_arena_alloc(scratch, sh->nleaves * sizeof(*ld->cv), _Alignof(ColView));
	if (ld->cv == NULL)
		return par_arena_full(scratch, err);
	for (int i = 0; i < sh->nleaves; i++)
		if (!sift_pin_slot_view_a(sl, scratch, err, memo, sh->leaf[i], sh->codes[i], rows, nrows, &ld->cv[i]))
			return false;
	return par_quals_apply(sh, ld, scratch, err);
}

static bool
op_feed(void *vp, uint32 item)
{
	SiftAggParScan *p = vp;
	const uint32 jobs = sift_pin_win_items(p->win);
	uint32		job = p->next_job;

	while (job < jobs && p->sh.kind->skip != NULL && p->sh.kind->skip(p, job))
		job++;
	p->next_job = Min(job + 1, jobs);
	if (job >= jobs)
		return false;
	p->job_of[item] = job;
	return sift_pin_win_feed(p->win, item, job);
}

static void
op_release(void *vp, uint32 item)
{
	sift_pin_win_release(((SiftAggParScan *) vp)->win, item);
}

static void
op_fallback(void *vp, uint32 item)
{
	SiftAggParScan *p = vp;

	p->pending[p->npending++] = p->job_of[item];
}

static bool
op_phase1(void *vp, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	SiftAggParScan *p = vp;

	return p->sh.kind->ops->phase1(p->op, t, lo, hi, scratch, done, err);
}

static bool
op_partial(const SiftAggParScan *p)
{
	return p->npending > 0 && (p->sh.kind->drains || p->sh.kind->partial != NULL);
}

static bool
op_prepare(void *vp, int t, SiftErr *err)
{
	SiftAggParScan *p = vp;

	return p->sh.kind->ops->prepare(p->op, t, err);
}

static bool
op_seal(void *vp, uint32 *nparts, SiftErr *err)
{
	SiftAggParScan *p = vp;

	*nparts = 0;
	return op_partial(p) || p->sh.kind->ops->seal == NULL || p->sh.kind->ops->seal(p->op, nparts, err);
}

static bool
op_phase2(void *vp, int t, uint32 part, SiftArena *work, SiftErr *err)
{
	SiftAggParScan *p = vp;

	return p->sh.kind->ops->phase2(p->op, t, part, work, err);
}

static void
op_finish(void *vp)
{
	SiftAggParScan *p = vp;

	p->finishing = true;

	if (op_partial(p))
	{
		if (p->sh.kind->partial != NULL)
			p->sh.kind->partial(p);
		else
			p->sh.kind->ops->overflow_drain(p->op, NULL, 0);
		return;
	}
	if (p->sh.kind == &par_kind_group && p->sh.gs.topk == 0 && sift_agg_group_bulk_begin(p->g, sift_par_group_records(p->op)))
	{
		p->sh.kind->ops->finish(p->op);
		sift_agg_group_bulk_end(p->g);
	}
	else if (p->sh.kind->ops->finish != NULL)
		p->sh.kind->ops->finish(p->op);
}

static void
op_overflow(void *vp, const SiftParRange *left, uint32 nleft)
{
	SiftAggParScan *p = vp;

	if (p->sh.kind->drains)
		p->sh.kind->ops->overflow_drain(p->op, left, nleft);
}

static const SiftParOps run_ops = {.feed_slot = op_feed,.release_slot = op_release,.fallback_item = op_fallback,.phase1 = op_phase1,.prepare = op_prepare,.seal = op_seal,.phase2 = op_phase2,.finish = op_finish,
	.overflow_drain = op_overflow};

SiftAggParScan *
sift_agg_par_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg)
{
	const int	pool = sift_par_pool_threads();
	const int	nq = list_length(spec->vqual);
	const int	natts = RelationGetNumberOfAttributes(index);
	MemoryContext cx;
	SiftAggParScan *p;
	ParShape	base;
	ParQual    *quals;
	ParSizes	sz;
	size_t		state;

	if (pool < 2 || spec->rows != (rows != NULL) || (g == NULL) == (rows == NULL))
		return NULL;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg par scan");
	p = MemoryContextAllocZero(cx, sizeof(*p));
	base = (ParShape) {.table = spec->is_table,.leaf_cap = natts,
		.leaf = MemoryContextAlloc(cx, natts * sizeof(int)),.codes = MemoryContextAlloc(cx, natts * sizeof(bool))};
	quals = nq > 0 ? MemoryContextAlloc(cx, nq * sizeof(*quals)) : NULL;
	if (!shape_of(spec, first, &p->sh, &base, quals) || fit_threads(&p->sh, spec->groups_est, 0, pool, &sz, &state) < 2)
	{
		MemoryContextDelete(cx);
		return NULL;
	}
	p->cx = cx;
	p->acc = spec->naggs > 0 ? MemoryContextAlloc(cx, spec->naggs * sizeof(*p->acc)) : NULL;
	p->spec = spec;
	p->g = g;
	p->rows = rows;
	p->stats = stats;
	p->index = index;
	p->win = sift_pin_win_new(index, snap, p->sh.leaf, p->sh.nleaves, 2 * pool, part_ok, part_arg);
	if (p->sh.kind->setup != NULL)
		p->sh.kind->setup(p);
	return p;
}

SiftPinWin *
sift_agg_par_window(SiftAggParScan *p)
{
	return p->win;
}

static void
replay_jobs(SiftAggParScan *p, const uint32 *jobs, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		sift_pin_win_replay(p->win, jobs[i]);
}

static void
replay_from(SiftAggParScan *p, uint32 first)
{
	for (uint32 j = first; j < sift_pin_win_items(p->win); j++)
		sift_pin_win_replay(p->win, j);
}

static void
run_threads(SiftAggParScan *p, int nthreads, const ParSizes *sz, size_t state)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg par");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint32 items = sift_pin_win_items(p->win);
	const ParKind *kind = p->sh.kind;
	SiftParArenas *ar = sift_par_arenas_create(cx, nthreads, sz->scratch, state, sz->work);
	SiftErr		err = {0};
	SiftParOps ops = run_ops;
	bool		done;
	bool		folded;
	uint32		replayed;
	p->pending = palloc(sizeof(uint32) * items);
	p->job_of = palloc(sizeof(uint32) * items);
	p->op = kind->create(p, ar, sift_pin_win_rows(p->win), &err);
	if (p->op == NULL)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		replay_from(p, 0);
		return;
	}
	p->next_job = 0;
	ops.prepare = kind->ops->prepare != NULL ? op_prepare : NULL;
	done = sift_par_run(&(SiftParCfg) {.mode = SIFT_PAR_RING,.nthreads = nthreads,.ring_slots = 2 * nthreads}, &ops, p, ar, p->index);
	MemoryContextSwitchTo(old);
	folded = done ? p->npending == 0 || op_partial(p) : kind->drains;
	if (!folded)
		replay_from(p, 0);
	else if (!done || p->npending > 0)
	{
		replay_jobs(p, p->pending, p->npending);
		replay_from(p, p->next_job);
	}
	else if (kind->done != NULL)
		kind->done(p);
	for (int t = 0; t < nthreads; t++)
		p->stats->rows += p->w[t].rows * (folded && done);
	replayed = folded ? p->npending + items - p->next_job : items;
	if (folded)
		p->stats->grans_threaded += items - replayed;
	p->stats->grans_replayed += replayed;
	if (done && replayed == 0)
		elog(DEBUG1, "sift agg: %u granules on %d threads, folded by the threads", items, nthreads);
	else
		elog(DEBUG1, "sift agg: %u granules on %d threads, %u replayed by the scan", items, nthreads, replayed);
	MemoryContextDelete(cx);
}

void
sift_agg_par_end(SiftAggParScan *p)
{
	const uint32 items = sift_pin_win_items(p->win);
	const int	max_threads = Min(sift_par_pool_threads(), (int) Max(items, 1));
	ParSizes	sz;
	size_t		state;
	int			nthreads;

	PG_TRY();
	{
		if (items == 0)
			;
		else if ((!p->sh.kind->merges && (p->stats->rows > 0 || p->stats->grans_preagg > 0 || sift_pin_win_refused(p->win) > 0)) || items < SIFT_PAR_ITEMS_MIN ||
				 (nthreads = fit_threads(&p->sh, p->spec->groups_est, sift_pin_win_rows(p->win), max_threads, &sz, &state)) < 2)
		{
			elog(DEBUG1, "sift agg: %u granules replayed by the scan (%u refused, %lu rows read)", items, sift_pin_win_refused(p->win), (unsigned long) p->stats->rows);
			replay_from(p, 0);
		}
		else
			run_threads(p, nthreads, &sz, state);
	}
	PG_FINALLY();
	{
		sift_pin_win_end(p->win);
		MemoryContextDelete(p->cx);
	}
	PG_END_TRY();
}
