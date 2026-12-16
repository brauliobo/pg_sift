/*
 * agg/group/group.c - the groups of Sift Aggregate: the keys and aggregates of a batch of up to 2048 rows folded into a table of groups, and the groups as the Datums of the plan.
 *
 * A set of keys with none: one set of accumulators folded by the vector kernels. A key of one column of 64 bits or less is the key of a slot of agg/ht/ht.h; any other key is
 * the bytes of its columns (8 for a number, 4 and the string for a text) in the arena of a wide table. The state of an aggregate is a AggAcc in the state block of the
 * slot, zero until its first value (n == 0). A plain GROUP BY is one set of every key; GROUPING SETS, ROLLUP and CUBE are one set each, all folded from the same batches, or all
 * summed from the one the others lie inside (agg/group/sets.c).
 */
#include "postgres.h"
#include "core/bounds.h"

#include <math.h>

#include "executor/executor.h"
#include "libpq/pqformat.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/memutils.h"
#include "utils/numeric.h"

#include "agg/gpu/scan.h"
#include "agg/ht/ht.h"
#include "agg/ht/spill.h"
#include "agg/ht/state.h"
#include "agg/group/int.h"
#include "agg/group/nan.h"
#include "agg/engine.h"
#include "agg/argext/argext.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/gen/gen.h"
#include "agg/settings.h"
#include "agg/group/compact.h"
#include "agg/group/rows.h"
#include "core/memtrack.h"

/* NaN rows a numeric aggregate folds: counted in aux, but the sum of a derived numeric is NaN for good (agg/acc_wide.h) */
static inline void
fold_nan(const SiftAggCall *a, AggAcc *acc, uint64 rows)
{
	if (rows == 0)
		return;
	if (group_sum_wide(a))
		acc_wide_set_nan(acc);
	else
		acc->aux += rows;
}

static void
wide_row(AggAcc *acc, const SiftVec *v, uint16 r)
{
	switch (v->type)
	{
		case SVEC_NUM256:
			acc_wide_add_i256(acc, &((const SiftI256 *) v->data)[r]);
			break;
		case SVEC_NUM128:
			acc_wide_add_i128(acc, ((const SiftI128 *) v->data)[r]);
			break;
		default:
			acc_wide_add_i64(acc, sift_vec_int(v, r));
			break;
	}
}

/* the rows of mk (all with a value) of a derived numeric: a vector of int64 is summed by the kernel (2048 of them fit 128 bits), the others a row at a time */
static void
wide_batch(AggAcc *acc, const SiftVec *v, const uint64 *mk, uint16 n_raw)
{
	uint32		r;

	if (v->type == SVEC_NUM64)
		acc_wide_add_i128(acc, sift_aggk->sum_i64_to_i128(v->data, mk, n_raw, (SiftI128) {0}));
	else
		AGG_FOR_EACH_ROW(mk, n_raw, r)
			wide_row(acc, v, (uint16) r);
}

/* the rows of mk of a float sum, counted by the caller after them, a NaN after another by op: under sift.agg_exact_float in their order from the running sum, else into the bins */
static void
sum_f64_batch(AggAcc *acc, const double *x, const uint64 *mk, uint16 n_raw, SiftNanOp op)
{
	uint32		r;

	if (sift_agg_exact_float)
	{
		double		sum = acc_f64_row(acc);

		AGG_FOR_EACH_ROW(mk, n_raw, r)
			sum = sift_f8_add(op, sum, x[r]);
		acc_set_f64(acc, sum);
	}
	else if (!group_sum_f64_batch(acc, x, mk, n_raw))
		AGG_FOR_EACH_ROW(mk, n_raw, r)
			fsum_add(acc, x[r], op);
}

/* sift.arg_max, sift.arg_min: n the rows with a cmp, v0 the order key of the best cmp, v1 its val, aux 1 when that val is NULL (agg/argext/argext.h) */
void
fold_row(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const SiftVec *v2, uint16 r)
{
	if (a->kind == SAGG_COUNT_STAR)
	{
		acc->n++;
		return;
	}
	if (a->kind == SAGG_ARG_MAX || a->kind == SAGG_ARG_MIN)
	{
		if (is_valid(v2, r))
			sift_argacc_offer(&acc->n, &acc->v0, &acc->v1, &acc->aux, a->kind == SAGG_ARG_MAX ? SIFT_ARG_MAX : SIFT_ARG_MIN, sift_argext_cmp_key(v2, r), sift_vec_int(v, r), !is_valid(v, r));
		return;
	}
	if (a->kind == SAGG_GROUPING)
		return;
	if (!is_valid(v, r))
	{
		fold_nan(a, acc, sift_agg_agg_takes_nan(a) && acc_nan_row(v, r));
		return;
	}
	if (group_is_ext(a))
	{
		group_ext_fold_row(g, a, acc, v, r);
		return;
	}
	switch (a->kind)
	{
		case SAGG_COUNT:
			acc->n++;
			break;
		case SAGG_SUM:
		case SAGG_AVG:
			if (v->type == SVEC_F64)
				group_sum_f64(acc, ((const double *) v->data)[r], sift_agg_nan_op(a));
			else if (group_sum_wide(a))
				wide_row(acc, v, r);
			else
			{
				SiftI128	s = acc_i128(acc);

				sift_i128_add(&s, sift_i128_of_i64(sift_vec_int(group_sum_narrow(v), r)));
				acc_set_i128(acc, s);
			}
			acc->n++;
			break;
		case SAGG_MIN:
		case SAGG_MAX:
			{
				const bool	mn = a->kind == SAGG_MIN;

				if (v->type == SVEC_F64)
				{
					double		x = ((const double *) v->data)[r];

					if (acc->n == 0 || sift_f8_takes(x, acc_f64(acc), mn))
						acc_set_f64(acc, x);
				}
				else
				{
					int64		x = sift_vec_int(v, r);

					if (acc->n == 0 || (mn ? x < (int64) acc->v0 : x > (int64) acc->v0))
						acc->v0 = (uint64) x;
				}
				acc->n++;
			}
			break;
		default:
			break;
	}
}

static void
plain_batch(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	for (int j = 0; j < g->spec->naggs; j++)
	{
		const SiftAggCall *a = &g->spec->agg[j];
		const SiftVec *v = argvec[j];
		AggAcc	   *acc = &set->plain[j];
		uint64		m[SIFT_VEC_WORDS];
		uint16		cnt;
		const uint64 *mk = group_filter_take(g, a, bs, &cnt);

		if (a->kind == SAGG_COUNT_STAR)
		{
			acc->n += cnt;
			continue;
		}
		if (a->kind == SAGG_GROUPING)
			continue;
		if (group_is_gen(a))
		{
			AggGenAgg  *ga = g->gen->agg[j];

			if (ga->hll_vec)
				sift_approx_fold_vec_plain(ga, acc, argvec[ga->col[ga->arg[0].col].vec], mk, bs->n_raw);
			else
			{
				uint32		r;

				AGG_FOR_EACH_ROW(mk, bs->n_raw, r)
					agg_gen_fold(g->gen, j, acc, argvec, (uint16) r);
			}
			continue;
		}
		if (a->kind == SAGG_ARG_MAX || a->kind == SAGG_ARG_MIN)
		{
			uint32		r;

			AGG_FOR_EACH_ROW(mk, bs->n_raw, r)
				fold_row(g, a, acc, v, argvec[g->spec->naggs + j], (uint16) r);
			continue;
		}
		if (v->nan != NULL && sift_agg_agg_takes_nan(a))
			fold_nan(a, acc, acc_nan_rows(v, mk, bs->n_raw));
		if (sift_agg_kind_distinct(a->kind))
		{
			const int	slot = g->dslot[j];

			if (group_dist_tiers(g) && g->dfused[slot] >= 0)
			{
				if (g->dfused_arm[slot] == 0)
					group_dist_fused_plain(g, set, g->dfused[slot], bs, argvec);
			}
			else
				group_dist_plain(g, set, j, bs->n_raw, mk, argvec);
			continue;
		}
		if (group_is_ext(a))
		{
			group_ext_plain(g, a, acc, v, mk, bs->n_raw);
			continue;
		}
		if (v->type == SVEC_STRVIEW)
		{
			uint32		r;

			AGG_FOR_EACH_ROW(mk, bs->n_raw, r)
				if (is_valid(v, r))
					fold_row(g, a, acc, v, NULL, (uint16) r);
			continue;
		}
		if (!v->all_valid)
		{
			cnt = sift_aggk->mask_and(m, mk, v->valid, bs->n_raw);
			mk = m;
		}
		if (cnt == 0)
			continue;
		switch (a->kind)
		{
			case SAGG_COUNT:
				acc->n += cnt;
				break;
			case SAGG_SUM:
			case SAGG_AVG:
				if (v->type == SVEC_F64)
					sum_f64_batch(acc, v->data, mk, bs->n_raw, sift_agg_nan_op(a));
				else if (group_sum_wide(a))
					wide_batch(acc, v, mk, bs->n_raw);
				else if (v->type == SVEC_I32)
				{
					SiftI128	s = acc_i128(acc);

					sift_i128_add(&s, sift_i128_of_i64(sift_aggk->sum_i32(v->data, mk, bs->n_raw)));
					acc_set_i128(acc, s);
				}
				else
					acc_set_i128(acc, sift_aggk->sum_i64_to_i128(group_sum_narrow(v)->data, mk, bs->n_raw, acc_i128(acc)));
				acc->n += cnt;
				break;
			case SAGG_MIN:
			case SAGG_MAX:
				{
					const bool	mn = a->kind == SAGG_MIN;
					bool		got;
					int64		lo,
								hi;
					int32		lo32,
								hi32;
					double		flo,
								fhi;

					if (v->type == SVEC_F64)
					{
						got = sift_aggk->minmax_f64(&flo, &fhi, v->data, mk, bs->n_raw);
						if (got && (acc->n == 0 || sift_f8_takes(mn ? flo : fhi, acc_f64(acc), mn)))
							acc_set_f64(acc, mn ? flo : fhi);
					}
					else
					{
						if (v->type == SVEC_I32)
						{
							got = sift_aggk->minmax_i32(&lo32, &hi32, v->data, mk, bs->n_raw);
							lo = lo32;
							hi = hi32;
						}
						else
							got = sift_aggk->minmax_i64(&lo, &hi, v->data, mk, bs->n_raw);
						if (got && (acc->n == 0 || (mn ? lo < (int64) acc->v0 : hi > (int64) acc->v0)))
							acc->v0 = (uint64) (mn ? lo : hi);
					}
					acc->n += cnt;
				}
				break;
			default:
				break;
		}
	}
}

uint64
group_group_hash(const AggSet *set, const void *key, uint32 klen, uint64 nulls)
{
	int64		x;

	if (set->wide)
		return sift_aggk_hash1(sift_aggk_hash_bytes(key, klen) ^ nulls);
	if (set->packed)
	{
		SiftInlineKey16 ik;

		memcpy(&ik, key, sizeof(ik));
		return sift_pack_hash(&ik);
	}
	memcpy(&x, key, sizeof(x));
	return sift_aggk_hash1((uint64) x);
}

void
group_append_key_str(SiftAggGroup *g, const char *p, uint32 len)
{
	sift_hbytes_put(&g->kbuf, &len, sizeof(len));
	sift_hbytes_put(&g->kbuf, p, len);
}

/* The group of each distinct code of a dictionary, found once for the batch and not for each row: set->ht holds a slot of every group the batch makes, with the bytes sift_wide_batch_build gives a string */
static AggCodeSlot
code_slot(SiftAggGroup *g, AggSet *set, const SiftGranuleDict *d, uint32 code)
{
	const bool	null = code == d->n;
	uint64		hash;
	bool		found;

	sift_hbytes_reset(&g->kbuf);
	if (!null)
		group_append_key_str(g, d->bytes + d->off[code], d->off[code + 1] - d->off[code]);
	hash = sift_aggk_hash1(sift_aggk_hash_bytes(sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len) ^ null);
	return (AggCodeSlot) {.slot = sift_ht_upsert_wide_lazy(&set->ht, hash, sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len, null, &found), .hash = hash};
}

/* A new epoch of code_slots: every code is then unresolved, with no pass over the codes (the epochs are zeroed only when the counter wraps) */
static void
code_epoch_next(SiftAggGroup *g, uint32 ncodes)
{
	if (ncodes > g->code_cap)
	{
		const uint32 cap = Max(256u, pg_nextpower2_32(ncodes));

		g->code_slots = g->code_slots ? repalloc(g->code_slots, cap * sizeof(*g->code_slots)) : palloc(cap * sizeof(*g->code_slots));
		g->code_epoch = g->code_epoch ? repalloc(g->code_epoch, cap * sizeof(*g->code_epoch)) : palloc(cap * sizeof(*g->code_epoch));
		memset(g->code_epoch + g->code_cap, 0, (cap - g->code_cap) * sizeof(*g->code_epoch));
		g->code_cap = cap;
	}
	if (++g->code_epoch_cur == 0)
	{
		memset(g->code_epoch, 0, g->code_cap * sizeof(*g->code_epoch));
		g->code_epoch_cur = 1;
	}
}

static inline uint32
code_of(const SiftAggGroup *g, const SiftVec *kv, uint16 k)
{
	return is_valid(kv, g->sel[k]) ? ((const uint32 *) kv->data)[g->sel[k]] : ((const SiftGranuleDict *) kv->dict)->n;
}

static inline AggCodeSlot
code_resolve(SiftAggGroup *g, AggSet *set, const SiftGranuleDict *d, uint32 c)
{
	if (g->code_epoch[c] != g->code_epoch_cur)
	{
		g->code_slots[c] = code_slot(g, set, d, c);
		g->code_epoch[c] = g->code_epoch_cur;
	}
	return g->code_slots[c];
}

/* The slots of the rows of a batch of one dictionary-coded key: a code is resolved once. */
static void
code_slots(SiftAggGroup *g, AggSet *set, const SiftVec *kv, uint16 n)
{
	const SiftGranuleDict *d = kv->dict;

	sift_ht_reserve_batch(&set->ht, Min(n, d->n + 1));
	code_epoch_next(g, d->n + 1);
	for (uint16 k = 0; k < n; k++)
	{
		const AggCodeSlot entry = code_resolve(g, set, d, code_of(g, kv, k));

		g->slots[k] = entry.slot;
		g->hash[k] = entry.hash;
	}
}

/* The rows of the batch the groups take: those of the mask, and once the table is locked only those whose first key is one of its groups' (when that is an integer) */
static uint16
batch_rows(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec)
{
	const SiftVec *k0 = keyvec[set->kidx[0]];
	uint64		hit[SIFT_VEC_WORDS];

	if (!group_set_locked(set))
		return sift_aggk->mask_to_sel16(g->sel, bs->mask, bs->n_raw);
	if (!set->lock.built)
		sift_lock_set_build(&set->lock, &set->ht, set->packed, &set->pack, k0->type == SVEC_I64);
	if (!set->lock.usable || k0->type != SVEC_I64)
		return sift_aggk->mask_to_sel16(g->sel, bs->mask, bs->n_raw);
	sift_lock_set_rows(&set->lock, k0, bs->mask, bs->n_raw, hit);
	return sift_aggk->mask_to_sel16(g->sel, hit, bs->n_raw);
}

const uint64 *
group_grouped_slots(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *keyvec)
{
	const bool	coded = set->wide && set->nk == 1 && keyvec[set->kidx[0]]->type == SVEC_DICT32;

	if (coded)
		code_slots(g, set, keyvec[set->kidx[0]], n);
	else if (set->packed)
	{
		SiftVec    *kvs[SIFT_PACK_MAX_KEYS];

		for (int i = 0; i < set->nk; i++)
			kvs[i] = keyvec[set->kidx[i]];
		sift_pack_batch(&set->pack, kvs, g->sel, n, g->hash, g->ikey);
		if (set->tlht != NULL)
			sift_tlht_upsert_batch(set->tlht, g->hash, g->ikey, n, g->slots);
		else
			sift_ht_upsert_batch(&set->ht, g->hash, g->ikey, n, g->slots);
	}
	else if (set->wide && set->nk == 1 && keyvec[set->kidx[0]]->type == SVEC_STRVIEW)
		sift_str_batch_upsert(&set->ht, keyvec[set->kidx[0]], g->sel, n, g->hash, g->slots);
	else if (set->wide)
	{
		if (g->wb.buf == NULL)
			sift_wide_batch_init(&g->wb, g->cx, Max(n, (uint16) 64));
		if (sift_wide_dict_upsert(&g->wb, g->cx, &set->ht, set->kidx, set->nk, keyvec, g->sel, n, g->hash, g->slots))
			return g->hash;
		sift_wide_batch_build(&g->wb, set->kidx, set->nk, keyvec, g->sel, n);
		sift_wide_batch_upsert(&set->ht, &g->wb, n, g->slots);
		return g->wb.hash;
	}
	else
	{
		const SiftVec *kv = keyvec[set->kidx[0]];

		for (uint16 k = 0; k < n; k++)
		{
			const uint16 r = g->sel[k];
			const bool	valid = is_valid(kv, r);
			const int64 x = valid ? sift_vec_int(kv, r) : 0;

			g->ikey[k].i64[0] = x;
			g->ikey[k].i64[1] = !valid;
			g->hash[k] = sift_aggk_hash1((uint64) x);
		}
		if (set->tlht != NULL)
			sift_tlht_upsert_batch(set->tlht, g->hash, g->ikey, n, g->slots);
		else
			sift_ht_upsert_batch(&set->ht, g->hash, g->ikey, n, g->slots);
	}
	return g->hash;
}

static void
grouped_slice(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *keyvec, SiftVec *const *raw_keyvec, SiftVec *const *argvec)
{
	const uint64 *hash = NULL;

	if (set->frozen && set->ht.count == 0)
		memset(g->slots, 0, n * sizeof(*g->slots));
	else
		hash = group_grouped_slots(g, set, n, keyvec);
	if (set->frozen)
		n = group_rows_split(g, set, raw_keyvec, argvec, hash, n);
	else if (group_set_locked(set))
		n = sift_lock_compact(g->sel, g->slots, n);
	for (int d = 0; d < g->ndist; d++)
		if (!group_dist_tiers(g) || g->dfused[d] < 0)
			group_dist_group_rows(g, set, g->dagg[d], argvec, n);
	if (group_dist_tiers(g))
		for (int f = 0; f < g->nfused; f++)
			group_dist_fused_group(g, set, f, argvec, n);
	group_gid_fold_slice(g, set, n, argvec);
}

static void
grouped_batch(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *raw_keyvec, SiftVec *const *argvec)
{
	const uint16 row_cap = (!set->frozen && !group_set_locked(set)) ? group_batch_chunk_cap(g) : SIFT_VEC_LEN;
	uint64		cap = 0;
	bool		wide_over = false;
	uint16		n;

	if (group_compact_batch(g, set, bs, keyvec, argvec) || (n = batch_rows(g, set, bs, keyvec)) == 0)
		return;
	g->filters_active = g->nfilters > 0;
	if ((set->wide || g->own_recs) && n > 1)
	{
		const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
		uint64		total = 0;

		cap = Max(Min(avail / 4, MaxAllocSize / 4), 16 * 1024);
		for (uint16 k = 0; k < n && total <= cap; k++)
			total += group_wide_row_bytes(g, set, keyvec, argvec, g->sel[k]);
		wide_over = total > cap;
	}
	if (!wide_over && row_cap >= n)
	{
		grouped_slice(g, set, n, keyvec, raw_keyvec, argvec);
		return;
	}
	{
		uint16		saved[SIFT_VEC_LEN];

		memcpy(saved, g->sel, n * sizeof(uint16));
		for (uint16 off = 0; off < n;)
		{
			const uint64 arena_cap = g->tx.cap, ht_bytes = agg_set_bytes(set);
			const bool	unfrozen = !set->frozen && !group_set_locked(set);
			const uint16 lim = unfrozen ? Min(row_cap, (uint16) (n - off)) : (uint16) (n - off);
			const bool	was_near = unfrozen && set->ht.count + row_cap > set->ht.grow_at;
			uint16		chunk = wide_over ? 0 : lim;

			if (wide_over)
				for (uint64 bytes = 0; chunk < lim; chunk++)
				{
					const uint64 rb = group_wide_row_bytes(g, set, keyvec, argvec, saved[off + chunk]);

					if (chunk > 0 && bytes + rb > cap)
						break;
					bytes += rb;
				}
			if (g->spilled && unfrozen && set->ht.count + chunk > set->ht.grow_at)
				group_rows_if_over(g, arena_cap);
			memcpy(g->sel, saved + off, chunk * sizeof(uint16));
			grouped_slice(g, set, chunk, keyvec, raw_keyvec, argvec);
			off += chunk;
			if (off < n && (wide_over || g->tx.cap != arena_cap || group_set_needs_check(g, set, ht_bytes, was_near, row_cap)))
				group_rows_if_over(g, arena_cap);
		}
	}
}

bool
sift_agg_spec_count_only(const SiftAggSpec *spec)
{
	bool		only = spec->nkeys == 0 && spec->nsets == 0 && spec->nbins == 0 && spec->nfilters == 0;

	for (int j = 0; only && j < spec->naggs; j++)
		only = spec->agg[j].kind == SAGG_COUNT_STAR && spec->agg[j].fclause == 0;
	return only;
}

void
sift_agg_group_add_rows(SiftAggGroup *g, uint64 n)
{
	for (int j = 0; j < g->spec->naggs; j++)
		g->set[0].plain[j].n += n;
	if (g->spec->constant_groups && n > 0)
		g->set[0].plain_row = true;
}

static void
update_slice(SiftAggGroup *g, int only, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	const uint64 arena_cap = g->tx.cap;
	const uint16 chunk_cap = group_batch_chunk_cap(g);
	MemoryContext old = MemoryContextSwitchTo(g->cx);
	SiftVec *const *raw_keyvec = keyvec;

	group_filter_use(g, bs, argvec);
	if (g->gkeys != NULL)
		keyvec = sift_agg_genkeys_apply(g->gkeys, bs, keyvec, !g->frozen);
	g->codes_in_flight = g->gkeys != NULL;
	if (only < 0 && g->fold >= 0 && !g->fold_off)
	{
		only = g->fold;
		g->fold_owed = true;
	}
	for (int s = 0; s < g->nsets; s++)
		if (only >= 0 && s != only)
			continue;
		else if (g->set[s].nk == 0)
		{
			g->set[s].plain_row |= g->spec->constant_groups;
			plain_batch(g, &g->set[s], bs, argvec);
		}
		else
		{
			const uint64 ht_bytes = agg_set_bytes(&g->set[s]);
			const bool	was_near = !g->set[s].frozen && !group_set_locked(&g->set[s]) && g->set[s].ht.count + chunk_cap > g->set[s].ht.grow_at;
			const uint64 tx_before = g->tx.cap;

			grouped_batch(g, &g->set[s], bs, keyvec, raw_keyvec, argvec);
			if (only < 0 && g->nsets > 1 && s + 1 < g->nsets &&
				(g->tx.cap != tx_before || group_set_needs_check(g, &g->set[s], ht_bytes, was_near, chunk_cap)))
				group_rows_if_over(g, arena_cap);
		}
	if (g->gen != NULL)
		ResetExprContext(g->gen->tmp);
	g->codes_in_flight = false;
	group_rows_if_over(g, arena_cap);
	MemoryContextSwitchTo(old);
}

/* The generic keys of a batch of wide values are interned a slice at a time, so that the groups may spill between slices */
void
group_update_set(SiftAggGroup *g, int only, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 cap = Max(Min(avail / 4, MaxAllocSize / 4), 16 * 1024);
	SiftBatchSel slice;
	SiftBatchIter it;

	if (bs->n_active == 0)
		return;
	if (g->gkeys == NULL || bs->n_active == 1)
	{
		update_slice(g, only, bs, keyvec, argvec);
		return;
	}
	sift_batch_iter_init(&it, bs);
	while (sift_agg_genkeys_slice(g->gkeys, bs, keyvec, cap, &it, &slice))
		update_slice(g, only, &slice, keyvec, argvec);
}

void
sift_agg_group_update(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	group_update_set(g, -1, bs, keyvec, argvec);
}

void
group_merge_acc(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s)
{
	if (group_is_gen(a))
		agg_gen_combine(g->gen, (int) (a - g->spec->agg), d, s);
	else if (group_is_ext(a))
		group_ext_merge(g, a, d, s);
	else
		sift_agg_acc_combine(group_acc_op(a), sift_agg_nan_op(a), d, s);
}

static void
shape_init(const SiftRadixShape *sh, SiftAggSlot64 *slot, uint8 *ext)
{
}

static void
shape_merge(const SiftRadixShape *sh, SiftAggSlot64 *dst, uint8 *dst_ext, const SiftAggSlot64 *src, const uint8 *src_ext)
{
	SiftAggGroup *g = (SiftAggGroup *) sh->ctx;
	const SiftAggSpec *spec = g->spec;

	for (int j = 0; j < spec->naggs; j++)
		group_merge_acc(g, &spec->agg[j], (AggAcc *) dst_ext + j, (const AggAcc *) src_ext + j);
}

/* the keys of the set as fixed-width integers of at most 12 bytes in all: one inline key (agg/group/fast.h) */
static bool
pack_plan(const SiftAggSpec *spec, AggSet *set)
{
	uint8		width[SIFT_AGG_MAX_KEYS];
	bool		sign[SIFT_AGG_MAX_KEYS];

	for (int i = 0; i < set->nk; i++)
	{
		const Oid	t = spec->key[set->kidx[i]].typid;

		width[i] = t == BOOLOID ? 1 : t == INT2OID ? 2 : (t == INT4OID || t == DATEOID) ? 4 : (t == INT8OID || t == TIMESTAMPOID || t == TIMESTAMPTZOID) ? 8 : 0;
		sign[i] = t != BOOLOID;
	}
	return set->nk <= SIFT_PACK_MAX_KEYS && sift_pack_plan(width, sign, set->nk, &set->pack);
}

#define SET_INIT_SLOTS		64
#define SET_PRESIZE_MAX		131072
#define SET_FILTERED_PRESIZE_MAX	16384

static void
set_init(SiftAggGroup *g, AggSet *set, uint32 mask)
{
	const SiftAggSpec *spec = g->spec;

	set->owner = g;
	set->mask = mask;
	for (int i = 0; i < spec->nkeys; i++)
		if ((mask >> i) & 1)
			set->kidx[set->nk++] = i;
	set->packed = pack_plan(spec, set);
	set->wide = !set->packed && (set->nk > 1 || (set->nk == 1 && sift_agg_class(spec->key[set->kidx[0]].typid) == SAGG_C_TEXT));
	set->plain_row = !spec->constant_groups;
	set->shape = (SiftRadixShape) {.wide_key = set->wide,.inline_ext = spec->naggs <= 1,.ext_stride = g->stride,.ext_dist_off = g->dist_off,
		.ctx = g,.init = shape_init,.merge = shape_merge};
	if (set->nk == 0)
		set->plain = palloc0(Max(spec->naggs, 1) * sizeof(AggAcc));
	else
		/* MEM[MEM-AGG-03]: SiftAggGroup set_init table (SET_INIT_SLOTS=64 slots * 65B = 4KB per grouping set, grown with the groups; was 1024 slots = 66.5KB, 1MB for CUBE of 4) */
		sift_rec_table_init(&set->ht, SET_INIT_SLOTS, &set->shape);
	if (spec->nsets == 0 && g->ndist == 0 && set->nk > 0)
		set->ht.lock_at = spec->lock_k;
}

/* the group table of a set for the groups the planner expects, bounded by its share of budget */
void
group_presize_set(SiftAggGroup *g, AggSet *set)
{
	const bool	filtered = g->spec->indexqual != NIL || g->spec->vqual != NIL || g->spec->jsonqual != NIL;
	const uint64 max_presize = filtered ? SET_FILTERED_PRESIZE_MAX : SET_PRESIZE_MAX;
	const uint64 room = group_presize_room(g, set, max_presize);
	const uint64 est = Min(g->spec->groups_est / g->nsets, max_presize);

	if (set->nk > 0 && est >= 4 * SIFT_VEC_LEN && room > SET_INIT_SLOTS)
		sift_ht_presize(&set->ht, (uint32) Min(est, room));
}

/* The state of a participant of a parallel run: its rows of a COUNT(DISTINCT) go to put, and its table holds what a participant may hold before it hands its groups over */
void
sift_agg_group_scan_sink(SiftAggGroup *g, SiftAggDistPut put, void *arg)
{
	sift_phase_visit(sift_resource_id(agg_parallel_distinct, agg_group_scan_sink_visits, count));
	g->dist_put = put;
	g->dist_arg = arg;
	/* Only the export table reaches the parallel merge. Compact growth can spill to a private file. */
	for (int s = 0; s < g->nsets; s++)
		g->set[s].cmp_off = true;
	if (g->gen != NULL)
		agg_gen_unbound(g->gen);
	g->dist_budget = 0;
}

/* the group tables of the sets that have no compact table to take the groups first */
static void
presize(SiftAggGroup *g)
{
	if (g->gkeys != NULL)
		sift_agg_genkeys_presize(g->gkeys, g->spec->groups_est, g->budget > g->dist_budget ? g->budget - g->dist_budget : 0);
	for (int s = 0; s < g->nsets; s++)
		if (!group_compact_eligible(g, &g->set[s]))
			group_presize_set(g, &g->set[s]);
}

SiftAggGroup *
sift_agg_group_new(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc)
{
	return sift_agg_group_new_within(spec, cx, desc, get_hash_memory_limit());
}

SiftAggGroup *
sift_agg_group_new_within(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc, uint64 budget)
{
	SiftAggGroup *g = MemoryContextAllocZero(cx, sizeof(SiftAggGroup));
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint32 all = spec->nkeys >= 32 ? UINT32_MAX : (((uint32) 1) << spec->nkeys) - 1;

	g->gkeys = sift_agg_genkeys_new(cx, spec, false);
	g->spec = g->gkeys != NULL ? sift_agg_genkeys_spec(g->gkeys) : spec;
	g->cx = cx;
	g->desc = desc;
	g->budget = budget;
	sift_agg_budget_init(&g->local_budget, budget);
	g->exec_budget = &g->local_budget;
	g->tx.cx = cx;
	g->dist_off = SIFT_HT_NO_EXT;
	group_dist_init(g);
	group_filter_init(g);
	g->off = palloc(Max(spec->naggs, 1) * sizeof(uint32));
	for (int j = 0; j < spec->naggs; j++)
		g->off[j] = j * sizeof(AggAcc);
	g->stride = Max(spec->naggs, 1) * sizeof(AggAcc);
	g->nsets = Max(spec->nsets, 1);
	g->set = palloc0(g->nsets * sizeof(AggSet));
	g->fold = sift_agg_spec_fold_set(spec);
	for (int j = 0; j < g->spec->naggs; j++)
	{
		g->may_overflow |= group_call_may_overflow(&g->spec->agg[j]);
		g->merge_raises |= sift_agg_merge_may_raise(&g->spec->agg[j]);
	}
	sift_hbytes_init(&g->kbuf, cx);
	for (int s = 0; s < g->nsets; s++)
		set_init(g, &g->set[s], spec->nsets == 0 ? all : spec->set_mask[s]);
	if (sift_agg_spec_has_gen(spec))
		g->gen = agg_gen_new(spec, cx, g->budget);
	group_spill_own(g);
	group_mem_begin(g);
	presize(g);
	MemoryContextSwitchTo(old);
	return g;
}

static void finish_in_cx(SiftAggGroup *g);

void
sift_agg_group_finish(SiftAggGroup *g)
{
	MemoryContext old = MemoryContextSwitchTo(g->cx);

	group_rows_drain(g);
	group_dist_finish(g);
	group_bulk_settle(g);
	group_sets_settle(g);
	group_spill_if_over(g);
	group_mem_check(g, true);
	if (g->gen != NULL)
	{
		agg_gen_finish(g->gen, g);
		group_mem_check(g, true);
	}
	finish_in_cx(g);
	MemoryContextSwitchTo(old);
}

/* fn on the states of each group the tables hold (not the spill's) until it returns true */
static bool
held_any(const SiftAggGroup *g, GroupAccFn fn)
{
	for (int s = 0; s < g->nsets; s++)
	{
		const AggSet *set = &g->set[s];

		if (set->nk == 0 ? set->plain_row && fn(g, set->mask, set->plain) :
			set->cmp != NULL ? group_compact_any(g, set, fn) : group_ht_any(g, set->mask, &set->ht, fn))
			return true;
	}
	return group_bulk_any(g, fn);
}

bool
sift_agg_group_may_overflow(const SiftAggGroup *g)
{
	return g->merge_raises || (g->may_overflow && (g->spill_overflow || held_any(g, group_acc_may_overflow)));
}

/* The overflow PostgreSQL raises as it folds the rows, raised before the first group leaves: of the groups in the tables, and of those in the partitions when a spilled state may overflow
 * or two may raise as they merge (each pass of the partitions merges their records into tables of its own) */
static void
raise_overflow(SiftAggGroup *g)
{
	if (g->may_overflow)
		held_any(g, group_raise_overflow);
	for (int s = 0; s < g->nsets && (g->spill_overflow || g->merge_raises); s++)
		if (g->set[s].spill != NULL)
		{
			SiftGroupSpillIter *it = sift_gspill_iter_begin(g->set[s].spill, g->budget / 4 * 3, false);

			for (const SiftSaltedHT *ht; (ht = sift_gspill_iter_next(it)) != NULL;)
				group_ht_any(g, g->set[s].mask, ht, group_raise_overflow);
			sift_gspill_iter_end(it);
		}
}

static void
finish_in_cx(SiftAggGroup *g)
{
	g->cur = 0;
	for (int s = 0; s < g->nsets; s++)
	{
		AggSet	   *set = &g->set[s];

		Assert(set->cmp == NULL || (set->ht.count == 0 && set->tlht == NULL && !g->spilled && !g->frozen));
		set->emit_at = 0;
		set->tlht_bucket = 0;
		set->emitted = false;
	}
	if (g->spilled)
		group_spill_all(g);
	raise_overflow(g);
	group_note_peak(g);
	if (!g->spilled)
		return;
	/* MEM[MEM-AGG-02]: SiftAggGroup spill-emit peak (the tables are destroyed before the partitions are read, a budget * 3/4 table at a time; no store of the groups: each partition's are returned, and its file is gone) */
	group_spill_open(g);
}

static const AggAcc *
next_group(SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull)
{
	const SiftSaltedHT *ht = set->it != NULL ? set->out : &set->ht;
	const SiftAggSlot64 *s;
	uint32		ahead;

	if (set->cmp != NULL)
		return group_compact_next(g, set, values, isnull);
	if (set->nk == 0)
	{
		if (set->emitted || !set->plain_row)
			return NULL;
		set->emitted = true;
		return set->plain;
	}
	if (set->tlht != NULL)
		return group_tlht_next(g, set, values, isnull);
	for (;;)
	{
		if (ht != NULL)
			set->emit_at = sift_ht_next_occupied(ht, set->emit_at);
		if (ht != NULL && set->emit_at < ht->capacity)
			break;
		if (set->it == NULL || (ht = group_spill_next(set)) == NULL)
			return NULL;
	}
	s = &ht->slots[set->emit_at++];
	ahead = sift_ht_next_occupied(ht, set->emit_at + SIFT_HT_PREFETCH_SLOT);

	if (ahead < ht->capacity)
	{
		const SiftAggSlot64 *next = &ht->slots[ahead];

		__builtin_prefetch(sift_ht_ext(ht, next));
		if (set->wide)
			__builtin_prefetch(next->key.wide.ref);
	}
	group_key_datums(g, set, ht, s, values, isnull, AGG_KEYS_ALL);
	return (const AggAcc *) sift_ht_ext(ht, s);
}

bool
sift_agg_group_next(SiftAggGroup *g, Datum *values, bool *isnull)
{
	if (g->bulk != NULL)
		return group_bulk_next(g, values, isnull);
	if (group_rows_hold(g, values, isnull))
		return group_rows_held_next(g, values, isnull);
	return group_tables_next(g, values, isnull);
}

bool
group_tables_next(SiftAggGroup *g, Datum *values, bool *isnull)
{
	const SiftAggSpec *spec = g->spec;

	do
		for (; g->cur < g->nsets; g->cur++)
		{
			AggSet	   *set = &g->set[g->cur];
			const AggAcc *acc;

			memset(isnull, true, spec->nkeys * sizeof(bool));
			memset(values, 0, spec->nkeys * sizeof(Datum));
			if ((acc = next_group(g, set, values, isnull)) == NULL)
				continue;
			for (int j = 0; j < spec->naggs; j++)
				values[spec->nkeys + j] = group_agg_datum(g, &spec->agg[j], &acc[j], set->mask, &isnull[spec->nkeys + j]);
			return true;
		}
	while (group_rows_replay(g));
	return false;
}

void
sift_agg_group_free(SiftAggGroup *g)
{
	group_rows_free(g);
	for (int s = 0; s < g->nsets; s++)
		group_compact_free(&g->set[s]);
	group_dist_free(g);
	group_filter_free(g);
	group_bulk_free(g);
	if (g->gen != NULL)
		agg_gen_free(g->gen);
	if (g->wb.buf != NULL)
		sift_wide_batch_free(&g->wb);
	for (int s = 0; s < g->nsets; s++)
	{
		if (g->set[s].tlht != NULL)
		{
			sift_tlht_destroy(g->set[s].tlht);
			pfree(g->set[s].tlht);
			g->set[s].tlht = NULL;
		}
		if (g->set[s].spill != NULL)
		{
			if (g->set[s].it != NULL)
				sift_gspill_iter_end(g->set[s].it);
			sift_gspill_free(g->set[s].spill);
		}
	}
	if (g->tx.chunks != NULL)
		MemoryContextDelete(g->tx.chunks);
	if (g->gkeys != NULL)
		sift_agg_genkeys_free(g->gkeys);
	sift_agg_budget_update(g->exec_budget, SIFT_AMEM_GROUP, &g->tracked_group, 0);
	sift_agg_budget_update(g->exec_budget, SIFT_AMEM_DIST, &g->tracked_dist, 0);
	sift_mem_end(&g->mt);
}
