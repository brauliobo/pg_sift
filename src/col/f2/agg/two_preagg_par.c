/* check-memory: allow-allocs scratch for a bounded window of pre-aggregated granules */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/vexpr/str.h"
#include "agg/settings.h"
#include "col/f2/agg/two_preagg_int.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "col/f2/agg/two_keys.h"
#include "core/par/pool.h"

static bool
cell_acc(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const TwoCompIndex *comp, const SiftPreaggCubeDesc *cd,
		 const SiftPreaggGroupHdr *grp, uint64 fcnt, int j, AggAcc *out)
{
	const SiftTwoAggMap *am = &ctx->plan->agg[j];
	const SiftAggCall *oa = &ctx->outer_spec->agg[j];
	const int	m = pb->meas[j];

	*out = (AggAcc) {0};
	switch (am->src)
	{
		case STWO_AGG_FACT_COUNT:
			out->n = fcnt;
			break;
		case STWO_AGG_DIM_COUNT:
			out->n = ((grp->dim_null_mask >> pb->cdim[am->ecol]) & 1) ? 0 : fcnt;
			break;
		case STWO_AGG_FACT_NONNULL:
			out->n = (pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m))->count_nonnull;
			break;
		case STWO_AGG_FACT_AVG:
			return sift_agg_preagg_try_meas_acc(oa, pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m), out);
		case STWO_AGG_ELEM_SUM:
		case STWO_AGG_ELEM_MINMAX:
			return sift_agg_preagg_try_meas_acc(oa, sift_pag_measure(cd, grp, m), out);
		case STWO_AGG_ELEM_SUM_AVG:
			{
				const uint64 fnn = (pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m))->count_nonnull;

				if (!sift_agg_preagg_try_meas_acc(oa, sift_pag_measure(cd, grp, m), out))
					return false;
				if (sift_agg_class(oa->arg.typid) == SAGG_C_F64 && !sift_agg_exact_float)
					out->n = (int64) (((uint64) out->n & ~SIFT_AGG_FSUM_COUNT_MASK) | (fnn & SIFT_AGG_FSUM_COUNT_MASK));
				else
					out->n = (int64) fnn;
			}
			break;
		case STWO_AGG_ELEM_CNT_STAR:
			out->n = fcnt;
			if (ctx->ext != NULL && ctx->ext->agg_fclause[j] > 0)
				out->v0 = (int64) two_preagg_comp_count(pb, comp, grp, j);
			else if (pb->nn_meas >= 0)
				out->v0 = (int64) sift_pag_measure(cd, grp, pb->nn_meas)->count_nonnull;
			else
				out->v0 = (int64) grp->row_count;
			out->v1 = 0;
			break;
		case STWO_AGG_ELEM_CNT_COL:
			out->n = fcnt;
			out->v0 = (int64) sift_pag_measure(cd, grp, m)->count_nonnull;
			out->v1 = 0;
			break;
		case STWO_AGG_BIN_COUNT:
			{
				const SiftPreaggBins *bins = pb->is_list ? sift_pag_fact_bins(cd, grp) : sift_pag_bins(cd, grp);
				const uint8 mask = pb->bin_mask[j];
				uint64		sum = 0,
							tot = 0;

				for (int b = 0; b < SIFT_PAG_NBINS; b++)
				{
					tot += bins->n[b];
					if ((mask >> b) & 1)
						sum += bins->n[b];
				}
				if (mask & 32)
					sum += fcnt - tot;
				out->n = oa->kind == SAGG_SUM ? fcnt : sum;
				out->v0 = oa->kind == SAGG_SUM ? (int64) sum : 0;
			}
			break;
		case STWO_AGG_DIST_ATTR:
		case STWO_AGG_GROUPING:
		default:
			break;
	}
	return true;
}

bool
two_preagg_cell_accs(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const TwoCompIndex *comp,
					const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, AggAcc *out)
{
	const uint64 fcnt = two_preagg_cell_fcnt(cd, pb, grp);

	for (int j = 0; j < ctx->outer_spec->naggs; j++)
		if (!cell_acc(ctx, pb, comp, cd, grp, fcnt, j, &out[j]))
			return false;
	return true;
}

static uint32
native_keys(const TwoPreaggCtx *ctx)
{
	uint32		keys = 0;

	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		const SiftTwoKeyPlan *key = ctx->ext != NULL ? &ctx->ext->keys[i] : NULL;

		if (key == NULL ? (ctx->plan->key_ecol[i] >= 0 || i == ctx->plan->month_key_idx) :
			(key->kind == STWO_KEY_ELEM || key->kind == STWO_KEY_ATTR || key->kind == STWO_KEY_CONST ||
			 ((key->kind == STWO_KEY_MONTH || key->kind == STWO_KEY_SHIFTED_MONTH) &&
			  (!ctx->ext->month_shifted || ctx->ext->month_iv_pay < 0)) ||
			 (key->kind == STWO_KEY_DIM && !((ctx->sp.lookup_expand >> key->dim) & 1))))
			keys |= UINT32_C(1) << i;
	}
	return keys;
}

static bool
native_attr(const SiftVec *v, const SiftKeyDict *dict, int64 value, TwoKeyValue *out)
{
	if (v->type == SVEC_STRVIEW)
	{
		if (value < 0 || value >= dict->d.n)
			return false;
		out->str = sift_vstr_make(dict->d.bytes + dict->d.off[value], dict->d.off[value + 1] - dict->d.off[value]);
	}
	else if (v->type == SVEC_I32)
		((int32 *) out->words)[0] = (int32) value;
	else if (v->type == SVEC_BOOL)
		((uint8 *) out->words)[0] = value != 0;
	else
		out->words[0] = (uint64) value;
	return true;
}

static bool
project_native(const TwoPreaggCtx *ctx, const TwoFoldGran *f,
						  const SiftPreaggGroupHdr *grp, uint32 c)
{
	const TwoPartBind *pb = &f->bind;
	TwoKeyValue *dst = f->keys + (Size) c * f->nkeys;
	uint32		valid = 0;

	for (uint32 m = f->key_mask; m != 0; m &= m - 1, dst++)
	{
		const int i = __builtin_ctz(m);
		const SiftTwoKeyPlan *key = ctx->ext != NULL ? &ctx->ext->keys[i] : NULL;
		const uint8 kind = key != NULL ? key->kind : (i == ctx->plan->month_key_idx ? STWO_KEY_MONTH : STWO_KEY_ELEM);
		const SiftVec *v = ctx->keyvec[i];
		int			dim;
		int64		value;

		if (f->shared_dim[i] != NULL)
		{
			if (!f->shared_dim[i]->ok)
				return false;
			if (f->shared_dim[i]->valid[c])
			{
				*dst = f->shared_dim[i]->vals[c];
				valid |= UINT32_C(1) << i;
			}
			continue;
		}
		if (kind == STWO_KEY_DIM)
		{
			uint64		ok = 0;
			SiftVec		tmp = {.data = dst,.valid = &ok,.type = v->type};

			sift_two_put_payload(ctx->u->pipe->dim[key->dim], f->lookup[c][key->dim], key->pay, &tmp, 0);
			valid |= (uint32) ok << i;
			continue;
		}
		if (kind == STWO_KEY_CONST)
		{
			if ((ctx->sp.const_valid >> i) & 1)
			{
				*dst = ctx->sp.const_key[i];
				valid |= UINT32_C(1) << i;
			}
			continue;
		}
		if (kind == STWO_KEY_MONTH || kind == STWO_KEY_SHIFTED_MONTH)
		{
			const SiftTwoExtPlan *ext = ctx->ext;
			const int	d = pb->eb.month_key_dim;

			if (ext == NULL || (!ext->month_shifted && ext->month_unit == SIFT_MUNIT_MONTH))
			{
				int64		val;

				if (f->has_const_month)
					val = f->const_month;
				else if ((grp->dim_null_mask >> d) & 1)
					continue;
				else if (!sift_agg_preagg_cal_value(&pb->pp->cube[pb->cube], grp, d, pb->eb.cal_stride,
													pb->eb.cal_typid, pb->eb.cal_stride != 0 ? pb->eb.cal_date_source : true, false, &val))
					continue;
				if (v->type == SVEC_I32)
					((int32 *) dst->words)[0] = (int32) val;
				else
					dst->words[0] = (uint64) val;
				valid |= UINT32_C(1) << i;
				continue;
			}
			{
				int32		month;

				if (!f->has_const_month && ((grp->dim_null_mask >> d) & 1))
					continue;
				month = f->has_const_month ? sift_pag_date_month((int32) f->const_month) : sift_agg_preagg_cell_month(&pb->pp->cube[pb->cube], grp, d);
				month = two_preagg_month_unit_id(month, ext->month_unit);
				if (ext->month_shifted)
					month += ext->month_const_iv.month;
				((int32 *) dst->words)[0] = sift_pag_month_first_day(month);
				valid |= UINT32_C(1) << i;
				continue;
			}
		}
		dim = kind == STWO_KEY_ATTR ? pb->attr_dim[i] : pb->cdim[key != NULL ? key->idx : ctx->plan->key_ecol[i]];
		if (dim >= 0)
		{
			if ((grp->dim_null_mask >> dim) & 1)
				continue;
			value = grp->keys[dim];
		}
		else
		{
			const SiftZone *z;

			if (kind != STWO_KEY_ATTR || pb->attr_zleaf[i] < 0)
				continue;
			z = &pb->attr_zones[i][f->g];
			if (z->nnull == f->gd.nrows)
				continue;
			value = z->min;
		}
		if (!native_attr(v, dim >= 0 ? &pb->dict[dim] : NULL, value, dst))
			return false;
		valid |= UINT32_C(1) << i;
	}
	f->key_valid[c] = valid;
	return true;
}

static void
fold_gran(TwoPreaggCtx *ctx, const TwoFoldGran *f)
{
	const SiftPreaggCubeDesc *cd = &f->bind.pp->cube[f->bind.cube];
	const SiftF2GranOffer o = {.g = f->g,.gd = &f->gd};

	ctx->pb = f->bind;
	ctx->comp_ix = f->comp;
	ctx->use_month_cells = f->use_month_cells;
	ctx->has_const_month = f->has_const_month;
	ctx->const_month = f->const_month;
	ctx->has_period_row = false;
	if (ctx->range_dim < 0 || ctx->use_month_cells)
	{
		two_preagg_fold_cells(ctx, &o, cd, f);
		if (ctx->pb.has_dist)
			two_preagg_fold_dist(ctx, &o, cd, f);
	}
	else
	{
		for (uint32 p = 0; p < f->nmatch; p++)
		{
			ctx->has_period_row = true;
			ctx->period_row = f->matches[p];
			two_preagg_fold_cells(ctx, &o, cd, f);
			if (ctx->pb.has_dist)
				two_preagg_fold_dist(ctx, &o, cd, f);
		}
		ctx->has_period_row = false;
	}
}

#define TWO_FOLD_GRANULES 32
#define TWO_PAR_REDUCE_HT_CAP 1024
#define TWO_PAR_REDUCE_MAX_GROUPS 512

typedef struct TwoParWorker
{
	uint32		ngroups;
	uint64		reduced_cells;
	int32	   *ht;
	uint64	   *hashes;
	uint32	   *valid;
	TwoKeyValue *keys;
	AggAcc	   *acc;
} TwoParWorker;

struct TwoPreaggBatch
{
	TwoPreaggCtx *ctx;
	TwoFoldGran *gran[TWO_FOLD_GRANULES];
	pg_atomic_uint32 ready[TWO_FOLD_GRANULES];
	int			threads;
	uint32		key_mask;
	uint32		n;
	uint64		bytes;
	uint64		budget;
	pg_atomic_uint32 next;
	bool	   *pass_buf;
	uint32	   *sel_buf;
	uint32		pass_cap;
	bool		can_reduce;
	AggAccOp	agg_op[SIFT_TWO_CELLS_MAX_AGGS];
	SiftNanOp	agg_nan[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		key_type[SIFT_AGG_MAX_KEYS];
	TwoParWorker *workers;
	int			nworkers_alloc;
};

static bool
can_worker_reduce(const TwoPreaggCtx *ctx, uint32 key_mask)
{
	const SiftAggSpec *spec = ctx->outer_spec;

	if (ctx->range_dim >= 0 || ctx->sp.hash != NULL || spec->nsets > 1 ||
		ctx->sp.lookup_expand != 0 ||
		spec->nkeys >= 32 || spec->naggs > SIFT_TWO_CELLS_MAX_AGGS)
		return false;
	if (key_mask != (spec->nkeys == 0 ? 0 : (UINT32_C(1) << spec->nkeys) - 1))
		return false;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftVecType t = ctx->keyvec[i]->type;

		if (t != SVEC_I32 && t != SVEC_I64 && t != SVEC_BOOL && t != SVEC_STRVIEW)
			return false;
		if (t == SVEC_STRVIEW &&
			spec->key[i].collid != InvalidOid &&
			spec->key[i].collid != DEFAULT_COLLATION_OID &&
			spec->key[i].collid != C_COLLATION_OID)
			return false;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (group_is_gen(a) || group_is_ext(a) || group_acc_op(a) == AGGA_SUM_F64_ROW)
			return false;
	}
	return true;
}

static uint64
reduce_key_hash(const TwoPreaggBatch *batch, int nkeys, uint32 valid, const TwoKeyValue *k)
{
	uint64		h = sift_fmix64(valid);

	for (int i = 0; i < nkeys; i++)
	{
		uint64		v;

		if (!((valid >> i) & 1))
			continue;
		if (batch->key_type[i] == SVEC_I32)
			v = (uint64) (uint32) ((const int32 *) k[i].words)[0];
		else if (batch->key_type[i] == SVEC_BOOL)
			v = ((const uint8 *) k[i].words)[0] != 0;
		else if (batch->key_type[i] == SVEC_STRVIEW)
			v = sift_hash_bytes(sift_vstr_bytes(&k[i].str), k[i].str.len);
		else
			v = k[i].words[0];
		h = sift_fmix64(h ^ v) + (uint64) i;
	}
	return h;
}

static bool
reduce_key_eq(const TwoPreaggBatch *batch, int nkeys, uint32 va, const TwoKeyValue *a, uint32 vb, const TwoKeyValue *b)
{
	if (va != vb)
		return false;
	for (int i = 0; i < nkeys; i++)
	{
		if (!((va >> i) & 1))
			continue;
		if (batch->key_type[i] == SVEC_I32)
		{
			if (((const int32 *) a[i].words)[0] != ((const int32 *) b[i].words)[0])
				return false;
		}
		else if (batch->key_type[i] == SVEC_BOOL)
		{
			if ((((const uint8 *) a[i].words)[0] != 0) != (((const uint8 *) b[i].words)[0] != 0))
				return false;
		}
		else if (batch->key_type[i] == SVEC_STRVIEW)
		{
			if (a[i].str.len != b[i].str.len ||
				(a[i].str.len != 0 && memcmp(sift_vstr_bytes(&a[i].str), sift_vstr_bytes(&b[i].str), a[i].str.len) != 0))
				return false;
		}
		else if (a[i].words[0] != b[i].words[0])
			return false;
	}
	return true;
}

static void
worker_reduce_gran(const TwoPreaggBatch *batch, TwoParWorker *w, TwoFoldGran *f)
{
	const int	nkeys = batch->ctx->outer_spec->nkeys;
	const int	naggs = batch->ctx->outer_spec->naggs;
	const uint32 mask = TWO_PAR_REDUCE_HT_CAP - 1;

	if (f->nsel == 0 || w->ngroups + f->nsel > TWO_PAR_REDUCE_MAX_GROUPS)
		return;
	for (uint32 si = 0; si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];

		if (!f->pass[c] || !f->acc_ok[c] || (nkeys > 0 && !f->key_ok[c]))
			return;
	}
	for (uint32 si = 0; si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];
		const uint32 kv = nkeys > 0 ? f->key_valid[c] : 0;
		const TwoKeyValue *k = nkeys > 0 ? f->keys + (Size) c * nkeys : NULL;
		const AggAcc *src = f->acc + (Size) c * naggs;
		const uint64 h = reduce_key_hash(batch, nkeys, kv, k);
		uint32		at = (uint32) h & mask;

		if (!f->pass[c])
			continue;
		while (w->ht[at] >= 0)
		{
			const int32 g = w->ht[at];

			if (w->hashes[g] == h && reduce_key_eq(batch, nkeys, w->valid[g], w->keys + (Size) g * nkeys, kv, k))
			{
				AggAcc	   *dst = w->acc + (Size) g * naggs;

				for (int j = 0; j < naggs; j++)
					sift_agg_acc_combine(batch->agg_op[j], batch->agg_nan[j], &dst[j], &src[j]);
				w->reduced_cells++;
				goto next_cell;
			}
			at = (at + 1) & mask;
		}
		{
			const uint32 g = w->ngroups++;

			w->ht[at] = (int32) g;
			w->hashes[g] = h;
			w->valid[g] = kv;
			if (nkeys > 0)
				memcpy(w->keys + (Size) g * nkeys, k, (Size) nkeys * sizeof(TwoKeyValue));
			memcpy(w->acc + (Size) g * naggs, src, (Size) naggs * sizeof(AggAcc));
			w->reduced_cells++;
		}
next_cell:
		;
	}
	f->reduced = true;
}

static uint32
dist_capacity(const SiftPreaggDistRef *ref)
{
	switch (ref->mode & SIFT_PDIST_MODE_MASK)
	{
		case SIFT_PDIST_U32_LIST:
			return ref->len / sizeof(uint32);
		case SIFT_PDIST_I64_LIST:
			return ref->count;
		case SIFT_PDIST_I64_DELTA:
			return Min(ref->len, SIFT_PAG_DIST_PACKED_MAX);
		case SIFT_PDIST_I64_FIXED:
			return Min(ref->len / sizeof(int64), SIFT_PAG_DIST_PACKED_MAX);
		case SIFT_PDIST_DICT_BM:
			return (uint32) ref->len * 8;
		default:
			return 0;
	}
}

static void
init_dist(TwoFoldGran *f, const SiftPreaggCubeDesc *cd, const TwoPreaggCtx *ctx)
{
	const int nb = cd->bin_meas != 0 ? TWO_DIST_BINS : 1;

	memset(f->set_slot, -1, sizeof(f->set_slot));
	for (int j = 0; j < ctx->plan->naggs; j++)
		if (f->bind.dist_mode[j] == DIST_SRC_LIST)
		{
			const int d = f->bind.dist[j];

			for (int b = 0; b < nb; b++)
				if ((cd->bin_meas == 0 || ((f->bind.bin_mask[j] >> b) & 1)) && f->set_slot[d][b] < 0)
				{
					SIFT_INVARIANT(f->nsets < lengthof(f->input), "each distinct column and bin has one slot");
					f->input[f->nsets] = (TwoDistInput) {.dim = d,.bin = b,.cap = two_preagg_dist_cap(&f->bind, j)};
					f->set_slot[d][b] = f->nsets++;
				}
		}
}

static uint64
read_dist(TwoFoldGran *f, const SiftPreaggCubeDesc *cd, uint64 budget, uint64 *nvalues)
{
	uint64		lo = UINT64_MAX, hi = 0, used = 0;

	for (uint32 si = 0; f->nsets != 0 && si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, f->gran.cells, c);

		for (int k = 0; k < f->nsets; k++)
		{
			const TwoDistInput *in = &f->input[k];
			const SiftPreaggDistRef *ref;

			if (f->shared_dist[k] != NULL)
				continue;
			ref = two_preagg_dist_ref(cd, grp, in->dim, in->bin);
			if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
				continue;
			*nvalues += Min(in->cap, dist_capacity(ref));
			if (ref->len > 0)
			{
				lo = Min(lo, ref->off);
				hi = Max(hi, (uint64) ref->off + ref->len);
				used += ref->len;
			}
		}
	}
	if (used == 0 || hi - lo > Min(budget, Max(used * 4, (uint64) BLCKSZ)) || !AllocSizeIsValid(hi - lo))
		return 0;
	f->dist_off = lo;
	f->dist_bytes = sift_preagg_dist_span_read(f->gran.rel, f->gran.pp, lo, hi - lo);
	return hi - lo;
}

static void
prep_gran(const TwoPreaggCtx *ctx, TwoFoldGran *f)
{
	const SiftPreaggCubeDesc *cd = &f->bind.pp->cube[f->bind.cube];
	const int naggs = ctx->outer_spec->naggs;
	const SiftF2GranOffer o = {.g = f->g,.gd = &f->gd};
	uint32 off = 0;

	for (uint32 si = 0; si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, f->gran.cells, c);

		if ((f->lookup != NULL && !two_preagg_lookup_rows(ctx, &f->bind, &o, grp, f->lookup[c])) ||
			(f->month_count != NULL &&
			 !two_preagg_month_matches(ctx, &f->bind, grp, f->month_rows + (Size) c * f->month_stride, &f->month_count[c])))
		{
			f->pass[c] = false;
			continue;
		}
		if (f->keys != NULL)
			f->key_ok[c] = project_native(ctx, f, grp, c);
		f->acc_ok[c] = two_preagg_cell_accs(ctx, &f->bind, &f->comp, cd, grp, f->acc + (Size) c * naggs);
		for (int k = 0; f->sets != NULL && k < f->nsets; k++)
		{
			const TwoDistInput *in = &f->input[k];
			const SiftPreaggDistRef *ref;
			TwoDistSet *set = &f->sets[(Size) c * f->nsets + k];
			uint32 cap;
			const uint8 *bytes;

			if (f->shared_dist[k] != NULL)
				continue;
			ref = two_preagg_dist_ref(cd, grp, in->dim, in->bin);
			if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
				continue;
			cap = Min(in->cap, dist_capacity(ref));
			bytes = ref->len != 0 ? f->dist_bytes + (ref->off - f->dist_off) : NULL;
			set->offset = off;
			set->count = sift_preagg_dist_decode(ref, bytes, f->values + off, cap);
			off += cap;
		}
	}
}

static bool
prep_next(TwoPreaggBatch *batch, TwoParWorker *w)
{
	const uint32 i = pg_atomic_fetch_add_u32(&batch->next, 1);

	if (i >= batch->n)
		return false;
	prep_gran(batch->ctx, batch->gran[i]);
	if (w != NULL)
		worker_reduce_gran(batch, w, batch->gran[i]);
	pg_atomic_write_membarrier_u32(&batch->ready[i], 1);
	return true;
}

static void
batch_worker(int worker, void *arg)
{
	TwoPreaggBatch *batch = arg;
	TwoParWorker *w = (batch->can_reduce && batch->workers != NULL && worker < batch->nworkers_alloc)
		? &batch->workers[worker] : NULL;

	while (prep_next(batch, w))
		;
}

static void
batch_stop(void *arg)
{
	TwoPreaggBatch *batch = arg;

	pg_atomic_write_u32(&batch->next, batch->n);
}

void
two_preagg_batch_init(TwoPreaggCtx *ctx)
{
	TwoPreaggBatch *batch = MemoryContextAllocZero(ctx->gcx, sizeof(*batch));

	batch->threads = sift_par_pool_threads();
	for (int j = 0; sift_agg_exact_float && j < ctx->outer_spec->naggs; j++)
		if (sift_agg_folds_overflow(&ctx->outer_spec->agg[j]))
			batch->threads = 1;
	batch->ctx = ctx;
	batch->key_mask = native_keys(ctx);
	batch->budget = Min((uint64) work_mem * 1024, (uint64) MaxAllocSize);
	batch->can_reduce = batch->threads >= 2 && can_worker_reduce(ctx, batch->key_mask);
	if (batch->can_reduce)
	{
		for (int i = 0; i < ctx->outer_spec->nkeys; i++)
			batch->key_type[i] = ctx->keyvec[i]->type;
		for (int j = 0; j < ctx->outer_spec->naggs; j++)
		{
			batch->agg_op[j] = group_acc_op(&ctx->outer_spec->agg[j]);
			batch->agg_nan[j] = sift_agg_nan_op(&ctx->outer_spec->agg[j]);
		}
	}
	pg_atomic_init_u32(&batch->next, 0);
	for (int i = 0; i < lengthof(batch->ready); i++)
		pg_atomic_init_u32(&batch->ready[i], 0);
	ctx->batch = batch;
}

bool
two_preagg_batch_is_sync(const TwoPreaggCtx *ctx)
{
	return ctx->batch == NULL || ctx->batch->threads < 2;
}

void
two_preagg_batch_sel_scratch(TwoPreaggCtx *ctx, uint32 ncells, bool **pass_out, uint32 **sel_out)
{
	TwoPreaggBatch *batch = ctx->batch;

	if (ncells > batch->pass_cap)
	{
		const uint32 ncap = Max(ncells, batch->pass_cap * 2);
		bool	   *nb = MemoryContextAlloc(ctx->gcx, ncap * sizeof(bool));
		uint32	   *ns = MemoryContextAlloc(ctx->gcx, ncap * sizeof(uint32));

		if (batch->pass_buf != NULL)
			pfree(batch->pass_buf);
		if (batch->sel_buf != NULL)
			pfree(batch->sel_buf);
		batch->pass_buf = nb;
		batch->sel_buf = ns;
		batch->pass_cap = ncap;
		SIFT_PREAGG_RSTAT(fold_scratch_allocs);
	}
	*pass_out = batch->pass_buf;
	*sel_out = batch->sel_buf;
}

static void
release_gran(TwoFoldGran *f)
{
	sift_preagg_span_unref(f->gran.span);
	if (f->shared_comp != NULL)
		two_shared_comp_unref(f->shared_comp);
	else if (f->comp.gran != NULL)
		sift_preagg_span_unref(f->comp.gran->span);
	two_shared_sel_unref(f->shared_sel);
	for (int i = 0; i < SIFT_AGG_MAX_KEYS; i++)
		two_shared_dim_unref(f->shared_dim[i]);
	for (int k = 0; k < f->nsets; k++)
		two_shared_dist_unref(f->shared_dist[k]);
	MemoryContextDelete(f->cx);
}

static void
merge_gran(TwoPreaggCtx *ctx, TwoFoldGran *f)
{
	MemoryContext old = MemoryContextSwitchTo(f->cx);

	CHECK_FOR_INTERRUPTS();
	fold_gran(ctx, f);
	MemoryContextSwitchTo(old);
	release_gran(f);
}

static void
ensure_workers(TwoPreaggBatch *batch, int nw)
{
	const int	nkeys = batch->ctx->outer_spec->nkeys;
	const int	naggs = batch->ctx->outer_spec->naggs;

	if (nw > batch->nworkers_alloc)
	{
		MemoryContext old = MemoryContextSwitchTo(batch->ctx->gcx);

		batch->workers = batch->workers != NULL
			? repalloc_array(batch->workers, TwoParWorker, nw)
			: palloc0_array(TwoParWorker, nw);
		for (int w = batch->nworkers_alloc; w < nw; w++)
		{
			batch->workers[w] = (TwoParWorker) {
				.ht = palloc_array(int32, TWO_PAR_REDUCE_HT_CAP),
				.hashes = palloc_array(uint64, TWO_PAR_REDUCE_MAX_GROUPS),
				.valid = palloc_array(uint32, TWO_PAR_REDUCE_MAX_GROUPS),
				.keys = nkeys > 0 ? MemoryContextAllocAligned(batch->ctx->gcx, (Size) TWO_PAR_REDUCE_MAX_GROUPS * nkeys * sizeof(TwoKeyValue), _Alignof(TwoKeyValue), 0) : NULL,
				.acc = palloc_array(AggAcc, (Size) TWO_PAR_REDUCE_MAX_GROUPS * Max(naggs, 1)),
			};
		}
		MemoryContextSwitchTo(old);
		batch->nworkers_alloc = nw;
	}
	for (int w = 0; w < nw; w++)
	{
		batch->workers[w].ngroups = 0;
		batch->workers[w].reduced_cells = 0;
		memset(batch->workers[w].ht, -1, TWO_PAR_REDUCE_HT_CAP * sizeof(int32));
	}
}

/* Workers publish each granule separately so a ready granule can merge while later ones fold. */
static void
run_batch(TwoPreaggBatch *batch)
{
	const int	nw = Min(batch->threads, (int) batch->n);

	pg_atomic_write_u32(&batch->next, 0);
	for (uint32 i = 0; i < batch->n; i++)
		pg_atomic_write_u32(&batch->ready[i], 0);
	if (batch->can_reduce && batch->n > 1)
	{
		ensure_workers(batch, nw);
		sift_par_pool_start(nw, batch_worker, batch_stop, batch);
		sift_par_pool_wait();
		for (int w = 0; w < nw; w++)
		{
			if (batch->workers[w].ngroups > 0)
			{
				two_preagg_emit_reduced(batch->ctx, batch->workers[w].keys, batch->workers[w].valid,
										batch->workers[w].acc, batch->workers[w].ngroups);
#ifdef SIFT_TESTING
				sift_preagg_read_stats.worker_reduced_cells += batch->workers[w].reduced_cells;
				sift_preagg_read_stats.worker_reduced_groups += batch->workers[w].ngroups;
#endif
			}
		}
		for (uint32 i = 0; i < batch->n; i++)
		{
			TwoFoldGran *f = batch->gran[i];

			batch->gran[i] = NULL;
			if (!f->reduced)
				merge_gran(batch->ctx, f);
			else
			{
				if (f->bind.has_dist)
				{
					const SiftPreaggCubeDesc *cd = &f->bind.pp->cube[f->bind.cube];
					const SiftF2GranOffer o = {.g = f->g,.gd = &f->gd};
					MemoryContext old = MemoryContextSwitchTo(f->cx);

					CHECK_FOR_INTERRUPTS();
					batch->ctx->pb = f->bind;
					batch->ctx->comp_ix = f->comp;
					two_preagg_fold_dist(batch->ctx, &o, cd, f);
					MemoryContextSwitchTo(old);
				}
				release_gran(f);
			}
		}
		return;
	}
	if (batch->n > 1)
		sift_par_pool_start(nw, batch_worker, batch_stop, batch);
	for (uint32 i = 0; i < batch->n; i++)
	{
		TwoFoldGran *f;

		while (!pg_atomic_read_membarrier_u32(&batch->ready[i]))
			if (!prep_next(batch, NULL))
			{
				sift_par_pool_wait();
				break;
			}
		f = batch->gran[i];
		batch->gran[i] = NULL;
		merge_gran(batch->ctx, f);
	}
	if (sift_par_pool_busy())
		sift_par_pool_wait();
}

void
two_preagg_batch_flush(void *arg)
{
	TwoPreaggCtx *ctx = arg;
	TwoPreaggBatch *batch = ctx->batch;

	if (batch->n == 0)
		return;
	const TwoPartBind bind = ctx->pb;
	const TwoCompIndex comp = ctx->comp_ix;
	const bool use_month_cells = ctx->use_month_cells, has_const_month = ctx->has_const_month;
	const int64 const_month = ctx->const_month;

	PG_TRY();
	{
		run_batch(batch);
	}
	PG_FINALLY();
	{
		if (sift_par_pool_busy())
		{
			batch_stop(batch);
			sift_par_pool_drain();
		}
		for (uint32 i = 0; i < batch->n; i++)
			if (batch->gran[i] != NULL)
			{
				TwoFoldGran *f = batch->gran[i];

				batch->gran[i] = NULL;
				release_gran(f);
			}
	}
	PG_END_TRY();
	ctx->pb = bind;
	ctx->comp_ix = comp;
	ctx->use_month_cells = use_month_cells;
	ctx->has_const_month = has_const_month;
	ctx->const_month = const_month;
	batch->n = 0;
	batch->bytes = 0;
}

bool
two_preagg_batch_add(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGran *gran, uint32 nmatch,
					 bool *pass, uint32 *sel, uint32 nsel, TwoSharedSel *shared_sel)
{
	TwoPreaggBatch *batch = ctx->batch;
	const bool	sync_only = batch->threads < 2;
	TwoFoldGran f = {.cx = CurrentMemoryContext,.bind = ctx->pb,.comp = ctx->comp_ix,
		.shared_comp = ctx->shared_comp,.shared_sel = shared_sel,
		.gran = *gran,.gd = o->gd != NULL ? *o->gd : (SiftGranuleDesc) {0},.g = o->g,.nmatch = nmatch,
		.use_month_cells = ctx->use_month_cells,
		.has_const_month = ctx->has_const_month,.const_month = ctx->const_month,
		.pass = pass,.sel = sel,.nsel = nsel};
	const SiftPreaggCubeDesc *cd = &f.bind.pp->cube[f.bind.cube];
	Relation	read_rel = gran->rel != NULL ? gran->rel : o->rel;
	const uint64 read_gen = f.bind.record != NULL ? f.bind.record->link.derived_gen : o->desc->part_gen;
	const uint32 read_slot = sift_preagg_stored_slot(f.bind.record, o->g);
	uint64 nvalues = 0;
	uint64 bytes, span, nacc, nsets, nmonth, nkeys;
	const bool lookup = ctx->ext != NULL && ctx->ext->lookup_dims != 0;

	if (ctx->range_dim >= 0 && !ctx->use_month_cells)
	{
		if (sync_only)
			f.matches = ctx->match_rows;
		else
		{
			f.matches = palloc_array(uint32, nmatch);
			memcpy(f.matches, ctx->match_rows, nmatch * sizeof(uint32));
		}
	}

	init_dist(&f, cd, ctx);
	if (ctx->shared != NULL && shared_sel != NULL)
		for (int k = 0; k < f.nsets; k++)
			f.shared_dist[k] = two_preagg_shared_dist_get(ctx, cd, gran, read_rel, read_gen, read_slot,
														  f.input[k].dim, f.input[k].bin, f.input[k].cap,
														  shared_sel, batch->budget);
	span = read_dist(&f, cd, batch->budget, &nvalues);
	if (f.use_month_cells)
		f.month_stride = ctx->u->pipe->dim[ctx->range_dim]->nrng;
	nmonth = (uint64) gran->ncells * f.month_stride;
	f.key_mask = batch->key_mask;
	f.nkeys = pg_popcount32(f.key_mask);
	two_preagg_shared_attach_dims(ctx, &f, cd, read_rel, read_gen, read_slot);
	nkeys = (uint64) gran->ncells * f.nkeys;
	nacc = (uint64) gran->ncells * ctx->outer_spec->naggs;
	nsets = f.dist_bytes != NULL ? (uint64) gran->ncells * f.nsets : 0;
	bytes = span + (uint64) gran->ncells * (2 * sizeof(bool)) + nacc * sizeof(AggAcc) +
		nsets * sizeof(TwoDistSet) + (nsets != 0 ? nvalues * sizeof(int64) : 0) + sizeof(TwoFoldGran) +
		(lookup ? gran->ncells * sizeof(*f.lookup) : 0) +
		(nmonth != 0 ? (nmonth + gran->ncells) * sizeof(uint32) : 0) +
		(nkeys != 0 ? nkeys * sizeof(TwoKeyValue) + gran->ncells * (sizeof(uint32) + sizeof(bool)) : 0);
	if (f.comp.gran != NULL && f.shared_comp == NULL)
		bytes += ((uint64) f.comp.mask + 1) * sizeof(int32);
	bytes += (uint64) f.nmatch * sizeof(uint32) + SIFT_MEM_INIT_BLOCK;
	if (batch->n == lengthof(batch->gran) || bytes + batch->bytes > batch->budget)
		two_preagg_batch_flush(ctx);
	if (sync_only || bytes > batch->budget)
	{
		fold_gran(ctx, &f);
		return false;
	}
	if (f.shared_sel != NULL && (lookup || f.use_month_cells))
	{
		f.pass = palloc_array(bool, gran->ncells);
		memcpy(f.pass, pass, gran->ncells * sizeof(bool));
		f.sel = palloc_array(uint32, Max(nsel, 1));
		if (nsel > 0)
			memcpy(f.sel, sel, nsel * sizeof(uint32));
		f.shared_sel = NULL;
	}
	else if (f.shared_sel != NULL)
		two_shared_sel_ref(f.shared_sel);
	if (f.gran.span != NULL)
		sift_preagg_span_ref(f.gran.span);
	else if (f.gran.borrowed && f.gran.ncells > 0)
	{
		const Size cell_bytes = (Size) f.gran.ncells * sift_pag_cell_size(cd);
		void	   *copy = palloc(cell_bytes);

		memcpy(copy, f.gran.cells, cell_bytes);
		f.gran.cells = copy;
		f.gran.borrowed = false;
		SIFT_PREAGG_RSTAT(cell_allocs);
	}
	if (f.shared_comp != NULL)
		two_shared_comp_ref(f.shared_comp);
	else if (f.comp.gran != NULL && f.comp.gran->span != NULL)
		sift_preagg_span_ref(f.comp.gran->span);
	else if (f.comp.gran != NULL && f.comp.gran->borrowed && f.comp.gran->ncells > 0)
	{
		SiftPreaggGran *cgran = palloc(sizeof(SiftPreaggGran));
		const Size cell_bytes = (Size) f.comp.gran->ncells * sift_pag_cell_size(f.comp.cd);

		*cgran = *f.comp.gran;
		cgran->cells = palloc(cell_bytes);
		memcpy(cgran->cells, f.comp.gran->cells, cell_bytes);
		cgran->borrowed = false;
		f.comp.gran = cgran;
		SIFT_PREAGG_RSTAT(cell_allocs);
	}
	for (int i = 0; i < SIFT_AGG_MAX_KEYS; i++)
		two_shared_dim_ref(f.shared_dim[i]);
	for (int k = 0; k < f.nsets; k++)
		two_shared_dist_ref(f.shared_dist[k]);
	f.acc = palloc_array(AggAcc, nacc);
	f.acc_ok = palloc_array(bool, gran->ncells);
	if (lookup)
		f.lookup = palloc(gran->ncells * sizeof(*f.lookup));
	if (nmonth != 0)
	{
		f.month_rows = palloc_array(uint32, nmonth);
		f.month_count = palloc_array(uint32, gran->ncells);
	}
	if (nkeys != 0)
	{
		f.keys = MemoryContextAllocAligned(CurrentMemoryContext, nkeys * sizeof(TwoKeyValue), _Alignof(TwoKeyValue), 0);
		f.key_valid = palloc_array(uint32, gran->ncells);
		f.key_ok = palloc_array(bool, gran->ncells);
	}
	if (nsets != 0)
	{
		f.sets = palloc_array(TwoDistSet, nsets);
		f.values = palloc_array(int64, Max(nvalues, 1));
	}
	SIFT_INVARIANT(batch->n < lengthof(batch->gran), "two preagg batch must have a free slot");
	batch->gran[batch->n] = palloc_object(TwoFoldGran);
	*batch->gran[batch->n] = f;
	batch->n++;
	batch->bytes += bytes;
	return true;
}
