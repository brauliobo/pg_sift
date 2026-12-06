/*
 * agg/par/run_distinct.c - COUNT(DISTINCT x) of Sift Aggregate on the compute threads (agg/par/run.h): x is an integer or a text column, the statement has no key or keys (integer columns, one
 * text, or what agg/par/derive.h computes from columns), and COUNT(*), COUNT(column), SUM and AVG of int2 and int4 columns or lengths and MIN and MAX of text columns next to the one distinct count
 * (agg/par/distinct.h). With no distinct count, the groups of a key with the text minimums and maximums (the group kind has none) are this kind's too. NULL group keys, NULL aggregate arguments,
 * NULL distinct values, and NULL text extremes are handled natively on compute threads with exact PostgreSQL semantics. The plan takes a text MIN or MAX only of a column in the C collation
 * (agg/plan/plan.c), the order of the bytes that the threads compare by.
 */
#include "postgres.h"

#include "agg/group/int.h"
#include "agg/par/keytab.h"
#include "agg/par/run_int.h"
#include "core/limits.h"

#define AGGS_MAX		16
#define STATE_MIN		(1u << 20)
#define DIRECT_MAX		(1u << 16)

static bool
int_col(const SiftAggCol *c)
{
	const SiftAggClass cls = sift_agg_class(c->typid);

	return par_plain_col(c) && (cls == SAGG_C_I32 || cls == SAGG_C_I64);
}

static bool
text_col(const SiftAggCol *c)
{
	return par_plain_col(c) && sift_agg_class(c->typid) == SAGG_C_TEXT;
}

static bool
keys_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	if (!par_keys_of(sp, first, sh))
		return false;
	for (int i = 0; i < sh->nk; i++)
	{
		sh->ds.kstr |= sh->ktext[i];
		sh->ds.kw += !sh->ktext[i];
	}
	return sh->nk - sh->ds.kw <= 1;
}

static bool
value_of(const SiftAggCall *a, const int *first, ParShape *sh)
{
	if (!int_col(&a->arg) && !text_col(&a->arg))
		return false;
	sh->ds.vstr = text_col(&a->arg);
	sh->val_at = par_add_leaf(sh, par_leaf_of(first, &a->arg), sh->ds.vstr);
	return sh->val_at >= 0;
}

static bool
min_max_of(const SiftAggCall *a, const int *first, ParShape *sh)
{
	int			at;

	if (a->fclause != 0 || a->nxcols != 0 || !text_col(&a->arg) || sh->ds.nmm == SIFT_PAR_DISTINCT_MM_MAX)
		return false;
	if ((at = par_add_leaf(sh, par_leaf_of(first, &a->arg), true)) < 0)
		return false;
	sh->ds.mm_max |= (a->kind == SAGG_MAX) << sh->ds.nmm;
	sh->mm_at[sh->ds.nmm++] = at;
	return true;
}

/* The one distinct count, the text minimums and maximums, and the counts and sums that go with them, with the leaves they read */
static bool
aggs_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	int			ndistinct = 0;

	if (sp->naggs > AGGS_MAX)
		return false;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->fclause != 0 || a->nxcols != 0)
			return false;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			ndistinct++;
			if (!value_of(a, first, sh))
				return false;
		}
		else if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			if (!min_max_of(a, first, sh))
				return false;
		}
		else if (a->kind == SAGG_COUNT_STAR)
			continue;
		else if (a->kind == SAGG_COUNT)
		{
			if (!par_plain_col(&a->arg) || sh->nsum + 1 > sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM))
				return false;
			sh->sum_src[sh->nsum] = (ParSrc) {.at = par_add_leaf(sh, par_leaf_of(first, &a->arg), false)};
			if (sh->sum_src[sh->nsum].at < 0)
				return false;
			sh->nsum += 1;
		}
		else if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && (a->arg.typid == INT2OID || a->arg.typid == INT4OID) && sh->nsum + 2 <= sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM) &&
				 par_src_of(sh, sp, first, &a->arg, &sh->sum_src[sh->nsum]))
			sh->nsum += 2;
		else
			return false;
	}
	sh->ds.nsum = sh->nsum;
	sh->ds.novalue = ndistinct == 0;
	return ndistinct == 1 || (ndistinct == 0 && sh->nk > 0 && sh->ds.nmm > 0);
}

static bool
distinct_shape(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	if (sp->rows || sp->nsets != 0 || sp->nbins != 0 || sp->nfcols != 0 || sp->nfilters != 0 || sp->lock_k != 0 || sp->affine)
		return false;
	return keys_of(sp, first, sh) && aggs_of(sp, first, sh);
}

static void
distinct_sizes(const ParShape *sh, uint32 groups_est, uint64 rows, int nthreads, ParSizes *sz)
{
	const uint64 per = rows / nthreads;
	const uint64 per_hi = Min(rows, per * 2);
	const bool	grouped = sh->ds.kw > 0 || sh->ds.kstr;
	const uint64 keys = grouped ? Min(per_hi, groups_est > 0 ? groups_est : per_hi / 8) : 0;
	const uint64 texts = sh->ds.vstr ? per_hi / 8 : 0;
	const bool	direct = sh->ds.kw == 1 && !sh->ds.kstr;
	const uint32 kw = sh->ds.kw + (sh->ds.kw > 0 && sh->ds.kw < SIFT_PAR_GROUP_MAX_KEYS);
	const uint32 pay = 2 + sh->ds.nsum + 3 * sh->ds.nmm;
	const uint64 key_bytes = (uint64) (5 * (SIFT_KEY_HEAD + kw + pay) + 8 + pay) * sizeof(uint64) + (sh->ds.kstr ? 64 : 0);
	const uint64 each = sift_par_thread_hash_bytes(nthreads);
	const uint64 base = STATE_MIN + (direct ? Min((uint64) DIRECT_MAX * pay * sizeof(uint64), each / 8) : 0) +
		3 * (grouped ? sizeof(uint64) * 2 : sizeof(uint64)) * per_hi + key_bytes * keys + 256 * texts;

	sz->scratch = Min(4u << 20, each / 6);
	sz->work = Min((4u << 20) + rows / 16, each / 6);
	sz->state_min = STATE_MIN;
	sz->state_want = base + base / 4;
}

static void *
batch_array(SiftArena *scratch, uint32 n, size_t size, SiftErr *err)
{
	void	   *a = sift_arena_alloc(scratch, n * size, 8);

	return a != NULL ? a : (par_arena_full(scratch, err), NULL);
}

static bool
fill_keys(const ParShape *sh, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	uint64	   *knulls = NULL;
	int			word = 0;

	if (sh->dist_knulls)
	{
		knulls = batch_array(scratch, ld->nact, sizeof(uint64), err);
		if (knulls == NULL)
			return false;
		memset(knulls, 0, ld->nact * sizeof(uint64));
	}
	for (int i = 0; i < sh->nk; i++)
	{
		void	   *out = batch_array(scratch, ld->nact, sh->ktext[i] ? sizeof(SiftStrRef) : sizeof(uint64), err);

		if (out == NULL)
			return false;
		if (sh->ktext[i])
		{
			par_fill_str_src(&sh->key_src[i], ld, out);
			b->kstr = out;
		}
		else
		{
			bool		saw_null = false;

			if (!par_fill_int_src(&sh->key_src[i], ld, 0, out, knulls, i, NULL, &saw_null))
				return par_serial(err, "a timestamp with no field to extract");
			if (saw_null && knulls == NULL)
				return par_serial(err, "a NULL integer key when max key slots are full");
			SIFT_INVARIANT(word < SIFT_PAR_GROUP_MAX_KEYS, "parallel distinct: more keys than the batch holds");
			b->key[word++] = out;
		}
	}
	if (sh->dist_knulls)
	{
		SIFT_INVARIANT(word < SIFT_PAR_GROUP_MAX_KEYS, "parallel distinct: no slot for key nulls word");
		b->key[word++] = knulls;
	}
	return true;
}

static bool
fill_sums(const SiftAggSpec *sp, const ParShape *sh, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	int			m = 0;

	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->kind == SAGG_COUNT)
		{
			const ColView *cv = &ld->cv[sh->sum_src[m].at];
			uint64	   *cnt = batch_array(scratch, ld->nact, sizeof(uint64), err);

			if (cnt == NULL)
				return false;
			PAR_EACH_ROW(ld, r, k)
				cnt[k] = cv->isnull[r] ? 0 : 1;
			b->sum[m++] = cnt;
		}
		else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			uint64	   *sum = batch_array(scratch, ld->nact, sizeof(uint64), err);
			uint64	   *cnt = batch_array(scratch, ld->nact, sizeof(uint64), err);

			if (sum == NULL || cnt == NULL)
				return false;
			if (!par_fill_int_src(&sh->sum_src[m], ld, 0, sum, NULL, 0, cnt, NULL))
				return par_serial(err, "a timestamp with no field to extract");
			b->sum[m] = sum;
			b->sum[m + 1] = cnt;
			m += 2;
		}
	}
	return true;
}

static bool
fill_text_values(const ColView *cv, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	SiftStrRef *s = batch_array(scratch, ld->nact, sizeof(SiftStrRef), err);

	if (s == NULL)
		return false;
	PAR_EACH_ROW(ld, r, k)
		s[k] = cv->isnull[r] ? (SiftStrRef) {NULL, SIFT_STR_NULL} : par_str_at(ld, cv, r);
	b->vstr = s;
	return true;
}

static bool
fill_word_values(const ColView *cv, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	uint64	   *v = batch_array(scratch, ld->nact, sizeof(uint64), err);
	uint8	   *null = batch_array(scratch, ld->nact, sizeof(uint8), err);

	if (v == NULL || null == NULL)
		return false;
	PAR_EACH_ROW(ld, r, k)
	{
		v[k] = (uint64) cv->i[r];
		null[k] = cv->isnull[r];
	}
	b->val = v;
	b->vnull = null;
	return true;
}

static bool
fill_mm(const ParShape *sh, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	for (int m = 0; m < sh->ds.nmm; m++)
	{
		const ColView *cv = &ld->cv[sh->mm_at[m]];
		SiftStrRef *s = batch_array(scratch, ld->nact, sizeof(SiftStrRef), err);

		if (s == NULL)
			return false;
		PAR_EACH_ROW(ld, r, k)
			s[k] = cv->isnull[r] ? (SiftStrRef) {NULL, SIFT_STR_NULL} : par_str_at(ld, cv, r);
		b->mm[m] = s;
	}
	return true;
}

static bool
fill_values(const ParShape *sh, const ParLoad *ld, SiftArena *scratch, SiftParDistinctBatch *b, SiftErr *err)
{
	const ColView *cv = &ld->cv[sh->val_at];

	if (sh->ds.novalue)
		return true;
	return sh->ds.vstr ? fill_text_values(cv, ld, scratch, b, err) : fill_word_values(cv, ld, scratch, b, err);
}

static bool
distinct_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParDistinctBatch *out, SiftErr *err)
{
	SiftAggParScan *p = arg;
	const ParShape *sh = &p->sh;
	ParLoad		ld;

	if (!par_load(sh, sift_pin_win_slot(p->win, lo), scratch, err, &ld))
		return false;
	if (ld.nact == 0)
		return true;
	if (!fill_keys(sh, &ld, scratch, out, err) || !fill_sums(p->spec, sh, &ld, scratch, out, err) || !fill_mm(sh, &ld, scratch, out, err) || !fill_values(sh, &ld, scratch, out, err))
		return false;
	p->w[worker].rows += ld.nact;
	out->n = ld.nact;
	return true;
}

/* True if any granule lacks a zone map or has NULLs in the tracked integer key. */
static bool
window_key_has_nulls(const SiftPinWin *win)
{
	const uint32 n = sift_pin_win_items(win);

	for (uint32 j = 0; j < n; j++)
	{
		int64		lo,
					hi;
		bool		has_null = true;

		if (!sift_pin_win_job_zone(win, j, &lo, &hi, &has_null) || has_null)
			return true;
	}
	return false;
}

/* The zone of the one integer key of every granule: the keys of the run are then in a range, which may be narrow */
static void
distinct_setup(SiftAggParScan *p)
{
	if (p->sh.ds.kw == 1 && !p->sh.ds.kstr && p->sh.key_src[0].d == NULL)
		sift_pin_win_track_zone(p->win, p->sh.leaf[p->sh.key_src[0].at]);
}

static void *
distinct_create(SiftAggParScan *p, SiftParArenas *ar, uint64 rows, SiftErr *err)
{
	const SiftParDistinctHooks hooks = {.fill = distinct_fill,.arg = p};
	SiftParDistinctSpec *ds = &p->sh.ds;
	int64		lo,
				hi;

	if (ds->kw == 1 && !ds->kstr && p->sh.key_src[0].d == NULL && sift_pin_win_zone_range(p->win, &lo, &hi) &&
		!window_key_has_nulls(p->win) &&
		(uint64) hi - (uint64) lo < Min(DIRECT_MAX, ar->w[0].state.cap / 4 / ((SIFT_KEY_HEAD + 3 + ds->nsum + 3 * ds->nmm) * sizeof(uint64))))
	{
		ds->direct_lo = lo;
		ds->direct_n = (uint32) ((uint64) hi - (uint64) lo + 1);
	}
	else if (!p->sh.dist_knulls && ds->kw > 0 && ds->kw < SIFT_PAR_GROUP_MAX_KEYS)
	{
		p->sh.dist_knulls = true;
		ds->kw++;
	}

	return sift_par_distinct_create(ar, &p->sh.ds, &hooks, err);
}

static uint64
decode_keys(const ParShape *sh, const uint64 *raw_keys, const uint8 *str_p, uint32 str_len, int64 *key, SiftAggStrIn *str)
{
	const uint64 knulls = sh->dist_knulls ? raw_keys[sh->ds.kw - 1] : 0;
	uint64		nulls = 0;
	int			word = 0;

	for (int i = 0; i < sh->nk; i++)
	{
		if (sh->ktext[i])
		{
			if (str_len == SIFT_STR_NULL)
				nulls |= UINT64CONST(1) << i;
			else
				str[i] = (SiftAggStrIn) {str_p != NULL ? (const char *) str_p : "", str_len};
		}
		else
		{
			const int64 v = (int64) raw_keys[word++];

			if ((knulls >> i) & 1)
				nulls |= UINT64CONST(1) << i;
			else
				key[i] = v;
		}
	}
	return nulls;
}

/* A group of the answer into the groups of the statement: the distinct count is a piece the aggregate adds up, and each group comes once */
static void
distinct_emit(void *arg, const SiftParDistinctRow *row)
{
	SiftAggParScan *p = arg;
	const SiftAggSpec *sp = p->spec;
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	SiftAggAccIn acc[AGGS_MAX] = {{0}};
	const uint64 nulls = decode_keys(&p->sh, row->key, row->str, row->len, key, str);
	int			m = 0,
				mm = 0;

	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->kind == SAGG_COUNT_DISTINCT)
			acc[j].v0 = row->distinct;
		else if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			acc[j].str = row->mm[mm].p;
			acc[j].len = row->mm[mm++].len;
		}
		else if (a->kind == SAGG_COUNT_STAR)
			acc[j].n = (int64) row->rows;
		else if (a->kind == SAGG_COUNT)
			acc[j].n = (int64) row->sum[m++];
		else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			acc[j].v0 = row->sum[m++];
			acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
			acc[j].n = (int64) row->sum[m++];
		}
	}
	sift_agg_group_fold_rec(p->g, key, str, nulls, acc);
}

static void
distinct_done(SiftAggParScan *p)
{
	sift_par_distinct_each(p->op, distinct_emit, p);
}

static void
distinct_value(void *arg, const uint64 *keys, SiftStrRef key_str, uint64 value, SiftStrRef value_str)
{
	SiftAggParScan *p = arg;
	int64		words[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	const uint64 nulls = decode_keys(&p->sh, keys, key_str.p, key_str.len, words, str);
	uint32		slot = 0;

	for (int j = 0; j < p->spec->naggs; j++)
		if (p->spec->agg[j].kind == SAGG_COUNT_DISTINCT)
		{
			slot = (uint32) p->g->dslot[j];
			break;
		}
	group_dist_fold_value(p->g, slot, words, str, nulls, value, value_str.p, value_str.len, p->sh.ds.vstr);
}

static void
distinct_partial(SiftAggParScan *p)
{
	sift_par_distinct_each_input(p->op, distinct_emit, distinct_value, p);
}

const ParKind par_kind_distinct = {.shape = distinct_shape,.sizes = distinct_sizes,.create = distinct_create,.ops = &sift_par_distinct_ops,.setup = distinct_setup,.done = distinct_done,.partial = distinct_partial};
