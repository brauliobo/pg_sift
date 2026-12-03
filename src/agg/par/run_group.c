/*
 * agg/par/run_group.c - the grouped aggregation of Sift Aggregate on the compute threads (agg/par/run.h), by integer and text keys in the order of the statement: the
 * keys and aggregates a thread decodes of a granule are given to agg/par/group.h as arrays of 64-bit words and of texts. The key word of an integer is the value with its sign bit flipped, so that the
 * unsigned order of the words is the signed order of the values. NULL group keys and NULL aggregate arguments are handled natively on compute threads with exact PostgreSQL semantics.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"

#include "agg/par/run_int.h"
#include "agg/expr/str.h"
#include "agg/fsum.h"
#include "agg/group/cmp.h"
#include "agg/kern/int.h"
#include "core/granule_rows.h"
#include "core/compat.h"
#include "core/popcount.h"

#define STATE_MIN		(1u << 20)
#define PAR_GROUP_AGGS_MAX	(SIFT_AGG_MAX_KEYS + 16)

static bool
is_int_minmax_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID ||
		typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static bool
keys_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	bool		has_int = false;

	if (sp->nkeys < 1 || !par_keys_of(sp, first, sh))
		return false;
	for (int i = 0; i < sh->nk; i++)
	{
		sh->gs.strs |= sh->ktext[i] << i;
		has_int |= !sh->ktext[i];
	}
	/* Append one hidden key_nulls bitmask word when any integer key is present and fits within max keys. */
	sh->gs.has_knulls = has_int && sh->nk < SIFT_PAR_GROUP_MAX_KEYS;
	sh->gs.nk = sh->gs.has_knulls ? sh->nk + 1 : sh->nk;
	sh->gs.str_nulls_last = true;
	return true;
}

/* Number of 64-bit accumulator words used by aggregate call a in SiftParGroupSpec, or -1 if unsupported */
static int
agg_words(const SiftAggCall *a)
{
	if (a->fclause != 0 || a->nxcols != 0)
		return -1;
	if (a->kind == SAGG_COUNT_STAR)
		return 0;
	if (a->kind == SAGG_COUNT)
		return 1;
	if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
	{
		if (a->arg.typid == FLOAT8OID && a->arg.derive == 0 && !sift_agg_exact_float)
			return 4;
		if (a->arg.typid == INT8OID)
			return 3;			/* (lo, hi, non_null_cnt) */
		if (a->arg.typid == INT2OID || a->arg.typid == INT4OID)
			return 2;			/* (sum, non_null_cnt) */
		return -1;
	}
	if ((a->kind == SAGG_MIN || a->kind == SAGG_MAX) && a->arg.derive == 0)
	{
		if (is_int_minmax_type(a->arg.typid) || a->arg.typid == FLOAT8OID)
			return 2;			/* (has_val, val_or_f64_bits) */
	}
	return -1;
}

/* The count, sums, and min/max the aggregates need, and the leaves they read */
static bool
aggs_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const int	w = agg_words(a);
		const int	m = sh->nsum;

		if (w < 0 || m + w > SIFT_PAR_GROUP_MAX_SUM)
			return false;
		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->kind == SAGG_COUNT)
		{
			if (!par_plain_col(&a->arg))
				return false;
			sh->sum_src[m] = (ParSrc) {.at = par_add_leaf(sh, par_leaf_of(first, &a->arg), false)};
			if (sh->sum_src[m].at < 0)
				return false;
			sh->nsum += 1;
			continue;
		}
		if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			const bool	floating = a->arg.typid == FLOAT8OID;
			const bool	bigint = a->arg.typid == INT8OID;

			if (!par_src_of(sh, sp, first, &a->arg, &sh->sum_src[m]))
				return false;
			if (floating)
				sh->gs.float_sums |= (uint16) (1u << m);
			else if (bigint)
			{
				sh->wide_sums |= (unsigned) (1u << m);
				sh->gs.wide_sums |= (uint16) (1u << m);
			}
			sh->nsum += w;
			continue;
		}
		if (!par_plain_col(&a->arg))
			return false;
		sh->sum_src[m] = (ParSrc) {.at = par_add_leaf(sh, par_leaf_of(first, &a->arg), false)};
		if (sh->sum_src[m].at < 0)
			return false;
		if (a->arg.typid == FLOAT8OID)
		{
			if (a->kind == SAGG_MIN)
				sh->gs.min_f64 |= (uint16) (1u << m);
			else
				sh->gs.max_f64 |= (uint16) (1u << m);
		}
		else if (a->kind == SAGG_MIN)
			sh->gs.min_i64 |= (uint16) (1u << m);
		else
			sh->gs.max_i64 |= (uint16) (1u << m);
		sh->nsum += w;
	}
	return true;
}

/* The metric of the item, as the K best rank by it */
static bool
metric_of(const SiftAggSpec *sp, const SiftAggTopKItem *m, ParShape *sh)
{
	const SiftAggCall *a;
	Oid			opfamily,
				opcintype;
	SiftCmpStrategy cmptype;
	int			word = 0;

	if (m->pos >= sp->nkeys + sp->naggs)
		return false;
	a = &sp->agg[m->pos - sp->nkeys];
	for (int j = 0; j < m->pos - sp->nkeys; j++)
		word += agg_words(&sp->agg[j]);
	if (a->kind == SAGG_COUNT_STAR)
		sh->gs.order = 0;
	else if (a->kind == SAGG_COUNT)
		sh->gs.order = (uint8) (1 + word);
	else
		return false;			/* nullable metrics (SUM/AVG/MIN/MAX) are ranked on the leader after threaded folding */
	get_ordering_op_properties(m->sortop, &opfamily, &opcintype, &cmptype);
	sh->gs.desc = cmptype == SIFT_CMP_GT;
	return true;
}

/* The item is key `key` in ascending order (a text in the collation C, which is the order of its bytes) */
static bool
key_item(const SiftAggTopKItem *it, int key, const ParShape *sh)
{
	Oid			opfamily,
				opcintype;
	SiftCmpStrategy cmptype;

	get_ordering_op_properties(it->sortop, &opfamily, &opcintype, &cmptype);
	return it->pos == key && cmptype == SIFT_CMP_LT && !it->nulls_first && (!sift_par_group_is_str(&sh->gs, key) || sift_collate_is_c(it->collid));
}

/* The K best groups, by the metric of the first item of ORDER BY (none: by the keys alone) and then by the keys, ascending, after it */
static bool
rank_of(const SiftAggSpec *sp, ParShape *sh)
{
	const int	metric = sp->ntopk > 0 && sp->topk_item[0].pos >= sp->nkeys;

	if (sp->topk > SIFT_PAR_GROUP_TOPK_MAX || sp->ntopk < 1 || sp->ntopk > metric + sp->nkeys)
		return false;
	sh->gs.topk = sp->topk;
	sh->gs.order = SIFT_PAR_GROUP_BY_KEY;
	if (metric && !metric_of(sp, &sp->topk_item[0], sh))
		return false;
	for (int i = metric; i < sp->ntopk; i++)
		if (!key_item(&sp->topk_item[i], i - metric, sh))
			return false;
	return true;
}

/* The K best of the threads when the statement keeps the best groups of all and the order is one they rank; else every group, when the planner expects few: the node ranks them, and runs its HAVING */
static bool
order_of(const SiftAggSpec *sp, ParShape *sh)
{
	if (sp->topk > 0 && !sp->having && rank_of(sp, sh))
		return true;
	sh->gs.topk = sh->gs.order = sh->gs.desc = 0;
	return sp->groups_est > 0;
}

static bool
group_shape(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	if (sp->rows || sp->nsets != 0 || sp->nbins != 0 || sp->nfcols != 0 || sp->nfilters != 0 || sp->lock_k != 0 || sp->naggs < 1 || sp->naggs > PAR_GROUP_AGGS_MAX)
		return false;
	if (!keys_of(sp, first, sh) || !aggs_of(sp, first, sh) || !order_of(sp, sh))
		return false;
	sh->gs.nsum = sh->nsum;
	return sift_par_group_spec_holds(&sh->gs);
}

static void
group_sizes(const ParShape *sh, uint32 groups_est, uint64 rows, int nthreads, ParSizes *sz)
{
	const uint32 words = sh->gs.nk + sh->nsum;
	const uint32 texts = sift_pc64(sh->gs.strs);
	const uint64 rec = texts > 0 ? 8 * words + 56 * texts : 8 * (words <= 1 ? 1 : pg_nextpower2_32(words));

	const uint64 each = (uint64) work_mem * 1024 * 3 / 4 / nthreads;
	const uint64 slot = 8 * cmp_slot_words(words + 1);
	const uint64 batch_state = groups_est <= SIFT_PAR_GROUP_LOW ? 6 * Max(rec, slot) * (SIFT_GRANULE_ROWS + SIFT_PAR_GROUP_LOW) : 0;

	sz->scratch = Min(4u << 20, each / 6);
	sz->work = Min(4u << 20, each / 6);
	sz->state_min = STATE_MIN;
	sz->state_want = STATE_MIN + batch_state + 4 * rec * (groups_est > SIFT_PAR_GROUP_LOW ? rows / nthreads : Min(rows / nthreads, (uint64) groups_est)) +
		(sh->gs.topk == 0 ? 2 * rec * groups_est / nthreads : 0);
}

static void *
scratch_array(SiftArena *scratch, uint32 n, size_t size, SiftErr *err)
{
	void	   *a = sift_arena_alloc(scratch, n * size, 8);

	return a != NULL ? a : (par_arena_full(scratch, err), NULL);
}

static bool
case_cond_holds(const ParSrc *s, const ParLoad *ld, uint32 r)
{
	for (int i = 0; i < s->d->ncond; i++)
	{
		const ColView *ccv = &ld->cv[s->cond[i]];

		if (ccv->isnull[r] || ccv->i[r] != s->d->cval[i])
			return false;
	}
	return true;
}

static void
fill_str_src(const ParSrc *s, const ParLoad *ld, SiftStrRef *out)
{
	const ColView *cv = &ld->cv[s->at];
	const SiftStrRef nullref = {NULL, SIFT_STR_NULL};

	if (s->d == NULL)
	{
		PAR_EACH_ROW(ld, r, i)
			out[i] = cv->isnull[r] ? nullref : par_str_at(ld, cv, r);
	}
	else if (s->d->kind == SVD_URL_HOST)
	{
		PAR_EACH_ROW(ld, r, i)
		{
			if (cv->isnull[r])
				out[i] = nullref;
			else
			{
				const SiftStrRef v = par_str_at(ld, cv, r);

				sift_vx_url_host(v.p, v.len, &out[i].p, &out[i].len);
			}
		}
	}
	else
	{
		const SiftStrRef other = {s->d->else_bytes, s->d->else_len};

		PAR_EACH_ROW(ld, r, i)
			out[i] = case_cond_holds(s, ld, r) ? (cv->isnull[r] ? nullref : par_str_at(ld, cv, r)) : other;
	}
}

/* Fill integer source s into vals[] and isnull_out[] (NULL when caller wants non-null count/mask): returns false only on extract overflow */
static bool
fill_int_src(const ParSrc *s, const ParLoad *ld, uint64 flip, uint64 *out, uint64 *knulls, int kbit, uint64 *nonnull_cnt, bool *saw_null)
{
	const ColView *cv = &ld->cv[s->at];
	bool		all_ok = true;

	PAR_EACH_ROW(ld, r, i)
	{
		if (cv->isnull[r])
		{
			if (saw_null != NULL)
				*saw_null = true;
			if (knulls != NULL)
			{
				out[i] = UINT64_MAX;
				knulls[i] |= UINT64CONST(1) << kbit;
			}
			else
				out[i] = 0;
			if (nonnull_cnt != NULL)
				nonnull_cnt[i] = 0;
			continue;
		}
		if (s->d == NULL)
			out[i] = (uint64) cv->i[r] ^ flip;
		else if (s->d->kind == SVD_STRLEN)
		{
			const SiftStrRef v = par_str_at(ld, cv, r);

			out[i] = (uint64) sift_vx_strlen(s->d, v.p, v.len) ^ flip;
		}
		else
		{
			int64		x = 0;

			all_ok &= sift_vx_extract_one(cv->i[r], s->d->aux, &x);
			out[i] = (uint64) x ^ flip;
		}
		if (nonnull_cnt != NULL)
			nonnull_cnt[i] = 1;
	}
	return all_ok;
}

/* The words of key j (the integers with their sign bit flipped) or its texts, for the rows that pass */
static bool
fill_key(const ParShape *sh, int j, const ParLoad *ld, SiftArena *scratch, uint64 *knulls, SiftParGroupBatch *out, SiftErr *err)
{
	if (sift_par_group_is_str(&sh->gs, j))
	{
		SiftStrRef *str = scratch_array(scratch, ld->nact, sizeof(SiftStrRef), err);

		if (str == NULL)
			return false;
		fill_str_src(&sh->key_src[j], ld, str);
		out->str[j] = str;
	}
	else
	{
		uint64	   *key = scratch_array(scratch, ld->nact, sizeof(uint64), err);
		bool		saw_null = false;

		if (key == NULL)
			return false;
		if (!fill_int_src(&sh->key_src[j], ld, PAR_SIGN_FLIP, key, knulls, j, NULL, &saw_null))
			return par_serial(err, "a key with no value");
		if (saw_null && knulls == NULL)
			return par_serial(err, "a NULL integer key when max key slots are full");
		out->key[j] = key;
	}
	return true;
}

/* The first key is in the range where none of the keys that were elided (the first key plus a constant) overflows: else the scan raises the error of PostgreSQL */
static bool
affine_holds(const SiftAggSpec *sp, const uint64 *key, const uint64 *knulls, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		if ((knulls == NULL || (knulls[i] & 1) == 0) && !sift_vx_affine_holds(sp, (int64) (key[i] ^ PAR_SIGN_FLIP)))
			return false;
	return true;
}

static bool
fill_float_sum(const ParLoad *ld, const ParSrc *src, SiftArena *scratch, const uint64 **args, SiftErr *err)
{
	const ColView *cv = &ld->cv[src->at];
	uint64	   *words[4];

	for (int m = 0; m < lengthof(words); m++)
	{
		words[m] = scratch_array(scratch, ld->nact, sizeof(uint64), err);
		if (words[m] == NULL)
			return false;
		args[m] = words[m];
	}
	PAR_EACH_ROW(ld, r, i)
	{
		if (cv->isnull[r])
		{
			words[0][i] = 0;
			words[1][i] = 0;
			words[2][i] = 0;
			words[3][i] = 0;
		}
		else
		{
			AggAcc		a = {.n = 1};

			fsum_add(&a, cv->f[r]);
			words[0][i] = (uint64) a.n;
			words[1][i] = a.v0;
			words[2][i] = (uint64) a.v1;
			words[3][i] = (uint64) a.aux;
		}
	}
	return true;
}

static bool
fill_agg_args(const SiftAggSpec *sp, const ParShape *sh, const ParLoad *ld, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	int			m = 0;

	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->kind == SAGG_COUNT)
		{
			const ColView *cv = &ld->cv[sh->sum_src[m].at];
			uint64	   *cnt = scratch_array(scratch, ld->nact, sizeof(uint64), err);

			if (cnt == NULL)
				return false;
			PAR_EACH_ROW(ld, r, i)
				cnt[i] = cv->isnull[r] ? 0 : 1;
			out->arg[m++] = cnt;
			continue;
		}
		if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			if ((sh->gs.float_sums >> m) & 1)
			{
				if (!fill_float_sum(ld, &sh->sum_src[m], scratch, out->arg + m, err))
					return false;
				m += 4;
				continue;
			}
			{
				uint64	   *sum = scratch_array(scratch, ld->nact, sizeof(uint64), err);
				uint64	   *cnt = scratch_array(scratch, ld->nact, sizeof(uint64), err);

				if (sum == NULL || cnt == NULL)
					return false;
				if (!fill_int_src(&sh->sum_src[m], ld, 0, sum, NULL, 0, cnt, NULL))
					return par_serial(err, "an argument with no value");
				out->arg[m] = sum;
				if ((sh->wide_sums >> m) & 1)
				{
					uint64	   *high = scratch_array(scratch, ld->nact, sizeof(uint64), err);

					if (high == NULL)
						return false;
					for (uint32 i = 0; i < ld->nact; i++)
						high[i] = (uint64) ((int64) sum[i] >> 63);
					out->arg[m + 1] = high;
					out->arg[m + 2] = cnt;
					m += 3;
				}
				else
				{
					out->arg[m + 1] = cnt;
					m += 2;
				}
			}
			continue;
		}
		{
			const ColView *cv = &ld->cv[sh->sum_src[m].at];
			uint64	   *has = scratch_array(scratch, ld->nact, sizeof(uint64), err);
			uint64	   *val = scratch_array(scratch, ld->nact, sizeof(uint64), err);
			const bool	is_f8 = a->arg.typid == FLOAT8OID;

			if (has == NULL || val == NULL)
				return false;
			PAR_EACH_ROW(ld, r, i)
			{
				if (cv->isnull[r])
				{
					has[i] = 0;
					val[i] = 0;
				}
				else if (is_f8)
				{
					const double d = ak_f8_norm(cv->f[r]);
					uint64		bits;

					memcpy(&bits, &d, sizeof(bits));
					has[i] = 1;
					val[i] = bits;
				}
				else
				{
					has[i] = 1;
					val[i] = (uint64) cv->i[r];
				}
			}
			out->arg[m++] = has;
			out->arg[m++] = val;
		}
	}
	return true;
}

/* The keys and the aggregates of the rows that pass, into the batch */
static bool
group_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	SiftAggParScan *p = arg;
	const ParShape *sh = &p->sh;
	const bool	has_knulls = sh->gs.nk > sh->nk;
	uint64	   *knulls = NULL;
	ParLoad		ld;

	if (!par_load(sh, sift_pin_win_slot(p->win, lo), scratch, err, &ld))
		return false;
	if (ld.nact == 0)
		return true;
	if (has_knulls)
	{
		knulls = scratch_array(scratch, ld.nact, sizeof(uint64), err);
		if (knulls == NULL)
			return false;
		memset(knulls, 0, ld.nact * sizeof(uint64));
	}
	for (int j = 0; j < sh->nk; j++)
		if (!fill_key(sh, j, &ld, scratch, knulls, out, err))
			return false;
	if (has_knulls)
		out->key[sh->nk] = knulls;
	if (p->spec->affine && !affine_holds(p->spec, out->key[0], knulls, ld.nact))
		return par_serial(err, "a first key out of the range of the keys elided");
	if (!fill_agg_args(p->spec, sh, &ld, scratch, out, err))
		return false;
	p->w[worker].rows += ld.nact;
	out->n = ld.nact;
	return true;
}

/* A group of the K best, or a partial aggregate of one, into the groups of the statement */
static void
group_emit(void *arg, int worker, const SiftParGroupRow *row)
{
	SiftAggParScan *p = arg;
	const SiftAggSpec *sp = p->spec;
	const ParShape *sh = &p->sh;
	const uint64 knulls = sh->gs.nk > sh->nk ? row->key[sh->nk] : 0;
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	SiftAggAccIn acc[PAR_GROUP_AGGS_MAX];
	uint64		nulls = 0;
	int			m = 0;

	Assert(sp->naggs <= lengthof(acc));
	for (int i = 0; i < sh->nk; i++)
		if (sift_par_group_is_str(&sh->gs, i))
		{
			str[i] = (SiftAggStrIn) {(const char *) row->str[i].p, row->str[i].len};
			nulls |= (uint64) (row->str[i].len == SIFT_STR_NULL) << i;
		}
		else if ((knulls >> i) & 1)
			nulls |= UINT64CONST(1) << i;
		else
			key[i] = (int64) (row->key[i] ^ PAR_SIGN_FLIP);
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		acc[j] = (SiftAggAccIn) {0};
		if (a->kind == SAGG_COUNT_STAR)
			acc[j].n = (int64) row->count;
		else if (a->kind == SAGG_COUNT)
			acc[j].n = (int64) row->sum[m++];
		else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			if ((sh->gs.float_sums >> m) & 1)
			{
				acc[j].n = (int64) row->sum[m++];
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = (int64) row->sum[m++];
				acc[j].aux = (int64) row->sum[m++];
				acc[j].fsum = true;
			}
			else if ((sh->wide_sums >> m) & 1)
			{
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = (int64) row->sum[m++];
				acc[j].n = (int64) row->sum[m++];
			}
			else
			{
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
				acc[j].n = (int64) row->sum[m++];
			}
		}
		else
		{
			acc[j].n = row->sum[m++] != 0 ? 1 : 0;
			acc[j].v0 = row->sum[m++];
		}
	}
	sift_agg_group_fold_rec(p->g, key, str, nulls, acc);
}

static void *
group_create(SiftAggParScan *p, SiftParArenas *ar, uint64 rows, SiftErr *err)
{
	const SiftParGroupHooks hooks = {.fill = group_fill,.emit = group_emit,.arg = p};

	/* Top-K drops groups outside each thread's top K, so it cannot merge with leader/preagg groups */
	if (p->sh.gs.topk > 0 && (p->stats->rows > 0 || p->stats->grans_preagg > 0 || sift_pin_win_refused(p->win) > 0))
		return NULL;
	return sift_par_group_create(ar, &p->sh.gs, p->spec->groups_est > SIFT_PAR_GROUP_LOW, rows, &hooks, err);
}

const ParKind par_kind_group = {.shape = group_shape,.sizes = group_sizes,.create = group_create,.ops = &sift_par_group_ops,.drains = true,.merges = true};
