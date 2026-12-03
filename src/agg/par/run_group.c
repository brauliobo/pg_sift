/*
 * agg/par/run_group.c - the grouped aggregation ORDER BY count or sum LIMIT K of Sift Aggregate on the compute threads (agg/par/run.h), by integer and text keys in the order of the statement: the
 * keys and sums a thread decodes of a granule are given to agg/par/group.h as arrays of 64-bit words and of texts. The key word of an integer is the value with its sign bit flipped, so that the
 * unsigned order of the words is the signed order of the values (the K best are ranked by the count or a sum, then by the keys in ascending order, as the statement says).
 */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"

#include "agg/par/run_int.h"
#include "agg/expr/str.h"
#include "agg/fsum.h"
#include "agg/group/cmp.h"
#include "core/granule_rows.h"
#include "core/compat.h"
#include "core/popcount.h"

#define STATE_MIN		(1u << 20)
#define PAR_GROUP_AGGS_MAX	(SIFT_AGG_MAX_KEYS + 16)

static bool
keys_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	if (sp->nkeys < 1 || !par_keys_of(sp, first, sh))
		return false;
	sh->gs.nk = sh->nk;
	for (int i = 0; i < sh->nk; i++)
		sh->gs.strs |= sh->ktext[i] << i;
	return true;
}

/* The count and the sums the aggregates need, and the leaves they read */
static bool
aggs_of(const SiftAggSpec *sp, const int *first, ParShape *sh)
{
	for (int j = 0; j < sp->naggs; j++)
		if (!par_count_sum_of(&sp->agg[j], sp, first, sh, true))
			return false;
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
	int			sum = 0;

	if (m->pos >= sp->nkeys + sp->naggs)
		return false;
	a = &sp->agg[m->pos - sp->nkeys];
	for (int j = 0; j < m->pos - sp->nkeys; j++)
		if (sp->agg[j].kind == SAGG_SUM || sp->agg[j].kind == SAGG_AVG)
			sum += sp->agg[j].arg.typid == FLOAT8OID ? 4 : 1 + (sp->agg[j].arg.typid == INT8OID);
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
		sh->gs.order = 0;
	else if (a->kind == SAGG_SUM && (a->arg.typid == INT2OID || a->arg.typid == INT4OID))
		sh->gs.order = 1 + sum;
	else
		return false;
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
	const uint32 words = sh->nk + sh->nsum;
	const uint32 texts = sift_pc64(sh->gs.strs);
	const uint64 rec = texts > 0 ? 8 * words + 56 * texts : 8 * (words <= 1 ? 1 : pg_nextpower2_32(words));

	const uint64 each = (uint64) work_mem * 1024 / nthreads;
	const uint64 slot = 8 * cmp_slot_words(words + 1);
	const uint64 batch_state = groups_est <= SIFT_PAR_GROUP_LOW ? 6 * Max(rec, slot) * (SIFT_GRANULE_ROWS + SIFT_PAR_GROUP_LOW) : 0;

	sz->scratch = Min(8u << 20, each / 4);
	sz->work = Min(8u << 20, each / 4);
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

/* The words of key j (the integers with their sign bit flipped) or its texts, for the rows that pass */
static bool
fill_key(const ParShape *sh, int j, const ParLoad *ld, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	if (sift_par_group_is_str(&sh->gs, j))
	{
		SiftStrRef *str = scratch_array(scratch, ld->nact, sizeof(SiftStrRef), err);

		if (str == NULL)
			return false;
		par_src_strs(&sh->key_src[j], ld, str);
		out->str[j] = str;
	}
	else
	{
		uint64	   *key = scratch_array(scratch, ld->nact, sizeof(uint64), err);

		if (key == NULL)
			return false;
		if (!par_src_ints(&sh->key_src[j], ld, PAR_SIGN_FLIP, key))
			return par_serial(err, "a key with no value");
		out->key[j] = key;
	}
	return true;
}

/* The first key is in the range where none of the keys that were elided (the first key plus a constant) overflows: else the scan raises the error of PostgreSQL */
static bool
affine_holds(const SiftAggSpec *sp, const uint64 *key, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		if (!sift_vx_affine_holds(sp, (int64) (key[i] ^ PAR_SIGN_FLIP)))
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
			continue;
		}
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
leaf_handles_null(const ParShape *sh, int leaf_idx)
{
	for (int m = 0; m < sh->nsum; m++)
		if (((sh->gs.float_sums >> m) & 1) && sh->sum_src[m].at == leaf_idx)
			return true;
	for (int j = 0; j < sh->nk; j++)
		if (sift_par_group_is_str(&sh->gs, j) && sh->key_src[j].d == NULL && sh->key_src[j].at == leaf_idx)
			return true;
	return false;
}

/* The keys and the sums of the rows that pass, into the batch (native NULL handling for float8 & string keys) */
static bool
group_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	SiftAggParScan *p = arg;
	const ParShape *sh = &p->sh;
	ParLoad		ld;

	if (!par_load(sh, sift_pin_win_slot(p->win, lo), scratch, err, &ld))
		return false;
	if (ld.nact == 0)
		return true;
	for (int c = 0; c < sh->nchk; c++)
		if (!leaf_handles_null(sh, sh->chk[c]) && par_has_null(&ld, &ld.cv[sh->chk[c]]))
			return par_serial(err, "a NULL in a column of the aggregate");
	for (int j = 0; j < sh->nk; j++)
		if (!fill_key(sh, j, &ld, scratch, out, err))
			return false;
	if (p->spec->affine && !affine_holds(p->spec, out->key[0], ld.nact))
		return par_serial(err, "a first key out of the range of the keys elided");
	for (int m = 0; m < sh->nsum; m++)
	{
		uint64	   *sum;

		if ((sh->gs.float_sums >> m) & 1)
		{
			if (!fill_float_sum(&ld, &sh->sum_src[m], scratch, out->arg + m, err))
				return false;
			m += 3;
			continue;
		}
		if (sh->sum_src[m].at >= 0 && par_has_null(&ld, &ld.cv[sh->sum_src[m].at]))
			return par_serial(err, "a NULL in an integer sum argument");
		sum = scratch_array(scratch, ld.nact, sizeof(uint64), err);
		if (sum == NULL)
			return false;
		if (!par_src_ints(&sh->sum_src[m], &ld, 0, sum))
			return par_serial(err, "an argument with no value");
		out->arg[m] = sum;
		if ((sh->wide_sums >> m) & 1)
		{
			uint64	   *high = scratch_array(scratch, ld.nact, sizeof(uint64), err);

			if (high == NULL)
				return false;
			for (uint32 i = 0; i < ld.nact; i++)
				high[i] = (uint64) ((int64) sum[i] >> 63);
			out->arg[++m] = high;
		}
	}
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
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	SiftAggAccIn acc[PAR_GROUP_AGGS_MAX];
	uint64		nulls = 0;
	int			m = 0;

	Assert(sp->naggs <= lengthof(acc));
	for (int i = 0; i < p->sh.nk; i++)
		if (sift_par_group_is_str(&p->sh.gs, i))
		{
			str[i] = (SiftAggStrIn) {(const char *) row->str[i].p, row->str[i].len};
			nulls |= (uint64) (row->str[i].len == SIFT_STR_NULL) << i;
		}
		else
			key[i] = (int64) (row->key[i] ^ PAR_SIGN_FLIP);
	for (int j = 0; j < sp->naggs; j++)
	{
		acc[j] = (SiftAggAccIn) {.n = (int64) row->count};
		if (sp->agg[j].kind == SAGG_SUM || sp->agg[j].kind == SAGG_AVG)
		{
			if ((p->sh.gs.float_sums >> m) & 1)
			{
				acc[j].n = row->sum[m++];
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = row->sum[m++];
				acc[j].aux = row->sum[m++];
				acc[j].fsum = true;
			}
			else if ((p->sh.wide_sums >> m) & 1)
			{
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = (int64) row->sum[m++];
			}
			else
			{
				acc[j].v0 = row->sum[m++];
				acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
			}
		}
	}
	sift_agg_group_fold_rec(p->g, key, str, nulls, acc);
}

static void *
group_create(SiftAggParScan *p, SiftParArenas *ar, uint64 rows, SiftErr *err)
{
	const SiftParGroupHooks hooks = {.fill = group_fill,.emit = group_emit,.arg = p};

	return sift_par_group_create(ar, &p->sh.gs, p->spec->groups_est > SIFT_PAR_GROUP_LOW, rows, &hooks, err);
}

const ParKind par_kind_group = {.shape = group_shape,.sizes = group_sizes,.create = group_create,.ops = &sift_par_group_ops,.drains = true};
