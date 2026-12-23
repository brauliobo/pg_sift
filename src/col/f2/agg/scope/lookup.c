/*
 * col/f2/agg/scope/lookup.c - runtime preparation and emission for deferred
 * unique lookup joins over retained scope keys (fact dims and/or map_each keys).
 */
/* check-memory: allow-allocs bounded to <= SIFT_SCOPE_LOOKUP_MAX_ROWS lookup rows and work_mem bucket budget */
#include "postgres.h"

#include "access/tupdesc.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/lookup.h"
#include "col/f2/agg/scope/acc.h"
#include "col/f2/cube/leaf_f8.h"
#include "col/f2/cube/span.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/memtrack.h"

typedef struct LookupBucket
{
	int			map_grp;
	int32		bucket;
	int64		member_id;
	Datum	   *dvals;
	bool	   *dnulls;
	Datum	   *lvals;
	bool	   *lnulls;
	bool		has_rows;
	uint32		map_gen;
	ScopeAggAcc *aggs;
} LookupBucket;


static bool
probe_lookup_table(const SiftScopeLookupTable *tbl, const ScopeLookupJoin *lk, const SiftF2Scope *sc,
				   const int64 *dim_keys, const int *dim_slot, int64 member_id, Datum map_key,
				   uint32 *slot_out, bool *inexact)
{
	int64		ik[SCOPE_LOOKUP_MAX_KEYS] = {0};
	Datum		tk[SCOPE_LOOKUP_MAX_KEYS] = {0};
	uint32		h;

	for (int j = 0; j < lk->nkeys; j++)
	{
		const ScopeLookupKey *k = &lk->keys[j];

		if (k->kind == SCOPE_LKEY_MAP_KEY)
			tk[j] = map_key;
		else if (k->kind == SCOPE_LKEY_MEMBER)
			ik[j] = member_id;
		else
		{
			const int64 dv = dim_keys[dim_slot[k->dim]];

			if (k->kind == SCOPE_LKEY_DIM_INT)
			{
				if (dv == SIFT_SCOPE_DIM_NULL)
					return false;
				ik[j] = dv;
			}
			else
			{
				char	   *owned = NULL;
				uint32		len = 0;
				const char *s;

				if (dv == SIFT_SCOPE_DIM_DICT_NULL)
					return false;
				if (dv == SIFT_SCOPE_DIM_DICT_UNSEEN)
					return (*inexact = true), false;
				s = sift_scope_dict_get(&sc->meta, (uint32) dv, &len, &owned);
				if (s == NULL)
					return false;
				tk[j] = PointerGetDatum(cstring_to_text_with_len(s, (int) len));
				if (owned != NULL)
					pfree(owned);
			}
		}
	}
	h = sift_f2_scope_lookup_tuple_hash(tbl, ik, tk) & tbl->mask;
	while (tbl->used[h])
	{
		if (sift_f2_scope_lookup_tuple_eq(tbl, h, ik, tk))
			return (*slot_out = h), true;
		h = (h + 1) & tbl->mask;
	}
	return false;
}

static bool
resolve_all_lookups(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeLookupState *ls,
					const int64 *dim_keys, const int *dim_slot, int64 member_id, int map_slot,
					Datum *lvals, bool *lnulls, bool *inexact)
{
	const Datum map_key = map_slot >= 0 ? ls->map_key_datums[map_slot] : (Datum) 0;
	bool		matched[16];
	uint32		slots[16];

	if (sp->nlookups > 16)
		return (*inexact = true), false;
	for (int k = 0; k < sp->nlookups; k++)
	{
		matched[k] = probe_lookup_table(&ls->tables[k], &sp->lookups[k], sc, dim_keys, dim_slot, member_id, map_key,
										&slots[k], inexact);
		if (*inexact)
			return false;
		if (!matched[k] && !sp->lookups[k].left)
			return false;
	}
	for (int s = 0; s < sp->nlookup_groups; s++)
	{
		const ScopeLookupGroup *lg = &sp->lookup_groups[s];
		const int	k = lg->lookup;

		if (matched[k])
		{
			const Size	idx = (Size) slots[k] * (Size) ls->tables[k].nout + lg->attr;

			lvals[s] = ls->tables[k].vals[idx];
			lnulls[s] = ls->tables[k].nulls[idx];
		}
		else if (lg->has_map_key && map_slot >= 0 && ls->map_null_vals[s] != NULL)
		{
			lvals[s] = ls->map_null_vals[s][map_slot];
			lnulls[s] = ls->map_null_nulls[s][map_slot];
		}
		else
		{
			lvals[s] = ls->groups[s].null_val;
			lnulls[s] = ls->groups[s].null_isnull;
		}
	}
	return true;
}

static uint32
lookup_bucket_hash(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeLookupState *ls,
				   int map_grp, int32 bucket, int64 member_id,
				   const Datum *dvals, const bool *dnulls, const Datum *lvals, const bool *lnulls)
{
	uint32		hash = (uint32) sift_fmix64((uint64) map_grp);

	if (sp->by_month)
		hash ^= (uint32) sift_fmix64((uint64) (uint32) bucket + UINT64_C(0x9e3779b97f4a7c15));
	if (sp->by_member)
		hash ^= (uint32) sift_fmix64((uint64) member_id + UINT64_C(0xbf58476d1ce4e5b9));
	for (int i = 0; i < sp->ngroup_key_dims; i++)
	{
		const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;
		const uint32 h = dnulls[i] ? UINT32_C(0x9e3779b9) :
			DatumGetUInt32(FunctionCall1Coll(ext->groups[i].hash, coll, dvals[i]));

		hash ^= (uint32) sift_fmix64((uint64) h + (uint64) (i + 1) * UINT64_C(0x9e3779b97f4a7c15));
	}
	for (int i = 0; i < sp->nlookup_groups; i++)
	{
		if (!sp->lookup_groups[i].is_key)
			continue;
		{
			const Oid	coll = OidIsValid(ls->groups[i].coll) ? ls->groups[i].coll : DEFAULT_COLLATION_OID;
			const uint32 h = lnulls[i] ? UINT32_C(0x517cc1b7) :
				DatumGetUInt32(FunctionCall1Coll(ls->groups[i].hash, coll, lvals[i]));

			hash ^= (uint32) sift_fmix64((uint64) h + (uint64) (i + 17) * UINT64_C(0xbf58476d1ce4e5b9));
		}
	}
	return hash;
}

static LookupBucket *
find_or_add_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeLookupState *ls,
				   SiftScopeLookupAccum *acc, int map_grp, int32 bucket, int64 member_id,
				   const Datum *dvals, const bool *dnulls, const Datum *lvals, const bool *lnulls,
				   bool create, bool *inexact)
{
	const uint32 hash = lookup_bucket_hash(sp, ext, ls, map_grp, bucket, member_id, dvals, dnulls, lvals, lnulls);
	uint32		h = hash & (acc->ht_cap - 1);

	while (acc->ht[h] != 0)
	{
		LookupBucket *b = &acc->buckets[acc->ht[h] - 1];
		bool		same = (b->map_grp == map_grp &&
							(!sp->by_month || b->bucket == bucket) &&
							(!sp->by_member || b->member_id == member_id));

		for (int i = 0; same && i < sp->ngroup_key_dims; i++)
		{
			const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;

			if (b->dnulls[i] != dnulls[i] ||
				(!dnulls[i] && !DatumGetBool(FunctionCall2Coll(ext->groups[i].eq, coll, b->dvals[i], dvals[i]))))
				same = false;
		}
		for (int i = 0; same && i < sp->nlookup_groups; i++)
		{
			if (!sp->lookup_groups[i].is_key)
				continue;
			{
				const Oid	coll = OidIsValid(ls->groups[i].coll) ? ls->groups[i].coll : DEFAULT_COLLATION_OID;

				if (b->lnulls[i] != lnulls[i] ||
					(!lnulls[i] && !DatumGetBool(FunctionCall2Coll(ls->groups[i].eq, coll, b->lvals[i], lvals[i]))))
					same = false;
			}
		}
		if (same)
			return b;
		h = (h + 1) & (acc->ht_cap - 1);
	}
	if (!create)
		return NULL;
	if (acc->nb == acc->ht_cap / 2)
	{
		if ((Size) acc->ht_cap * (acc->entry + 2 * sizeof(uint32) + sizeof(LookupBucket) / 2) > acc->budget)
			return (*inexact = true), NULL;
		pfree(acc->ht);
		acc->buckets = repalloc_array(acc->buckets, LookupBucket, acc->ht_cap);
		acc->ht_cap *= 2;
		acc->ht = palloc0_array(uint32, acc->ht_cap);
		for (uint32 k = 0; k < acc->nb; k++)
		{
			const LookupBucket *item = &acc->buckets[k];
			uint32		nh = lookup_bucket_hash(sp, ext, ls, item->map_grp, item->bucket, item->member_id,
												item->dvals, item->dnulls, item->lvals, item->lnulls) & (acc->ht_cap - 1);

			while (acc->ht[nh])
				nh = (nh + 1) & (acc->ht_cap - 1);
			acc->ht[nh] = k + 1;
		}
		h = hash & (acc->ht_cap - 1);
		while (acc->ht[h])
			h = (h + 1) & (acc->ht_cap - 1);
	}
	{
		LookupBucket *b = &acc->buckets[acc->nb];

		b->map_grp = map_grp;
		b->bucket = bucket;
		b->member_id = member_id;
		b->dvals = sp->ngroup_dims > 0 ? palloc_array(Datum, sp->ngroup_dims) : NULL;
		b->dnulls = sp->ngroup_dims > 0 ? palloc_array(bool, sp->ngroup_dims) : NULL;
		for (int i = 0; i < sp->ngroup_dims; i++)
			b->dvals[i] = dvals[i], b->dnulls[i] = dnulls[i];
		b->lvals = sp->nlookup_groups > 0 ? palloc_array(Datum, sp->nlookup_groups) : NULL;
		b->lnulls = sp->nlookup_groups > 0 ? palloc_array(bool, sp->nlookup_groups) : NULL;
		for (int i = 0; i < sp->nlookup_groups; i++)
			b->lvals[i] = lvals[i], b->lnulls[i] = lnulls[i];
		b->has_rows = false;
		b->map_gen = 0;
		b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc));
		acc->ht[h] = ++acc->nb;
		return b;
	}
}

static void
accumulate_cube_slot(const ScopeSpec *sp, const SiftScopeCubeAcc *cube, int attno, int32 member_seq,
					 LookupBucket *b, bool *inexact)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = sp->map_each && j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;
		const int	use_att = is_map ? attno : a->arg.attno;
		const SiftScopeLeafAgg *lf = (a->kind == SAGG_COUNT_STAR || (a->kind == SAGG_COUNT_DISTINCT && a->fclause == 0)) && !is_map
			? NULL : &cube->leaf[use_att];
		const uint64 nn = lf != NULL ? (cube->row_count > lf->nnull ? cube->row_count - lf->nnull : 0) : cube->row_count;

		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			if (member_seq > 0)
			{
				const bool	hit = a->fclause == 0 ? (cube->row_count > 0) : (nn > 0);

				if (hit && b->aggs[j].last_eid != member_seq)
				{
					b->aggs[j].last_eid = member_seq;
					b->aggs[j].cnt++;
				}
			}
			continue;
		}
		if (a->kind == SAGG_COUNT_STAR)
		{
			b->aggs[j].cnt += is_map ? nn : cube->row_count;
			continue;
		}
		if (sp->map_each && !is_map && cube->leaf[attno].nnull > 0)
			return (void) (*inexact = true);
		if (a->fclause >= 1 && a->fclause <= 63)
		{
			const int	mask = a->fclause - 1;

			if ((lf->zflags & SIFT_SLA_BINS) == 0)
				return (void) (*inexact = true);
			for (int bi = 0; bi < 5; bi++)
				if ((mask >> bi) & 1)
					b->aggs[j].cnt += lf->bin_n[bi];
			if (!is_map && (mask & 32) != 0)
				b->aggs[j].cnt += lf->nnull;
			continue;
		}
		if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			if (nn > 0)
			{
				sift_f2_scope_merge_minmax(&b->aggs[j].min_bits, &b->aggs[j].max_bits, lf->min, lf->max,
										   (lf->zflags & SIFT_SLA_FLOAT) != 0, b->aggs[j].cnt == 0);
				b->aggs[j].cnt += nn;
			}
			continue;
		}
		b->aggs[j].cnt += nn;
		if (lf->zflags & SIFT_SLA_FLOAT)
		{
			if (!sift_scube_f8_add(&b->aggs[j].sum_f, lf->sum_f))
				return (void) (*inexact = true);
		}
		else
			b->aggs[j].sum += lf->sum;
	}
}

static void
accumulate_dim_member_dist(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
						   const SiftScopeDimExt *ext, const int64 *keys, const int *dim_slot,
						   const SiftScopeGroupM *gm, int attno, int32 member_seq,
						   LookupBucket *b, bool *inexact)
{
	for (int j = 0; j < sp->naggs && !*inexact; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = sp->map_each && j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;

		if (a->kind != SAGG_COUNT_DISTINCT)
			continue;
		if (!is_map && a->fclause == SCOPE_FCLAUSE_DIST_NOTNULL && gm[a->arg.attno].nn == 0)
			continue;
		if (is_map && gm[attno].nn == 0)
			continue;
		if (a->fclause != 0 && !(a->fclause & SCOPE_FCLAUSE_DIST_NOTNULL) &&
			!sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, a->fclause, keys, dim_slot, inexact))
			continue;
		if (b->aggs[j].last_eid != member_seq)
		{
			b->aggs[j].last_eid = member_seq;
			b->aggs[j].cnt++;
		}
	}
}

static void
emit_zero_lookup_row(const ScopeSpec *sp, Datum key, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];

		if (c >= 0 && (sp->agg[c].kind == SAGG_COUNT_STAR || sp->agg[c].kind == SAGG_COUNT || sp->agg[c].kind == SAGG_COUNT_DISTINCT))
			v[i] = Int64GetDatum(0);
		else if (c == SCOPE_COL_KEY)
			v[i] = key;
		else
			n[i] = true;
	}
	emit(arg, v, n);
}

static bool
lookup_dim_slots_ok(const ScopeSpec *sp, const int *dim_slot)
{
	for (int k = 0; k < sp->nlookups; k++)
		for (int j = 0; j < sp->lookups[k].nkeys; j++)
			if (sp->lookups[k].keys[j].kind != SCOPE_LKEY_MAP_KEY &&
				sp->lookups[k].keys[j].kind != SCOPE_LKEY_MEMBER &&
				dim_slot[sp->lookups[k].keys[j].dim] < 0)
				return false;
	return true;
}

static void
emit_lookup_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeLookupAccum *acc,
				   const LookupBucket *b, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];

		if (c >= 0)
		{
			const SiftAggCall *a = &sp->agg[c];

			if (a->kind == SAGG_COUNT_DISTINCT)
			{
				v[i] = Int64GetDatum((int64) b->aggs[c].cnt);
				n[i] = false;
			}
			else
			{
				const bool	is_map = sp->map_each && c < 32 && ((sp->map_agg_mask >> c) & 1U) != 0;
				const int	use_att = is_map ? sp->map_slots[acc->grp_rep[b->map_grp]] : a->arg.attno;
				const bool	sf = a->kind != SAGG_COUNT_STAR && sift_mm_test(acc->float_meas, (uint32) use_att);

				v[i] = sift_scope_acc_datum(a, &b->aggs[c], sf, true, &n[i]);
			}
			continue;
		}
		if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, acc->grain, b->bucket);
		else if (c == SCOPE_COL_MEMBER)
			v[i] = Int64GetDatum(b->member_id);
		else if (c == SCOPE_COL_KEY)
			v[i] = acc->key;
		else
		{
			const int64 slot = -6 - (int64) c;
			const int	kind = slot >= 0 ? (int) (slot % SCOPE_COL_KIND_COUNT) : -1;
			const int	idx = slot >= 0 ? (int) (slot / SCOPE_COL_KIND_COUNT) : -1;

			if (kind == SCOPE_COL_LOOKUP)
				n[i] = b->lnulls[idx], v[i] = b->lvals[idx];
			else if (kind == SCOPE_COL_DIM)
				n[i] = b->dnulls[idx], v[i] = b->dvals[idx];
			else if (kind == SCOPE_COL_MAP_KEY)
			{
				const Const *mc = list_nth_node(Const, list_nth(sp->map_slot_vals, acc->grp_rep[b->map_grp]), idx);

				n[i] = mc->constisnull;
				v[i] = mc->constvalue;
			}
			else if (kind == SCOPE_COL_KEY_REL_GROUP && ext != NULL && ext->cur_kr_vals != NULL)
				n[i] = ext->cur_kr_nulls[idx], v[i] = ext->cur_kr_vals[idx];
		}
	}
	emit(arg, v, n);
}

bool
sift_f2_scope_lookup_accum_init(SiftScopeLookupAccum *acc, const ScopeSpec *sp,
								const SiftScopeDimExt *ext, Datum key,
								ScopeTimeGrain grain, bool *inexact)
{
	memset(acc, 0, sizeof(*acc));
	acc->key = key;
	acc->grain = grain;
	acc->ht_cap = 16;
	acc->budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	acc->entry = sizeof(LookupBucket) + (sp->ngroup_dims + sp->nlookup_groups) * (sizeof(Datum) + sizeof(bool)) +
		Max(sp->naggs, 1) * sizeof(ScopeAggAcc) + 4 * MAXIMUM_ALIGNOF;
	if (ext == NULL || ext->lookup == NULL)
		return (*inexact = true), false;
	if (acc->ht_cap / 2 * (acc->entry + 2 * sizeof(uint32)) > acc->budget)
		return (*inexact = true), false;
	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind == SAGG_COUNT_DISTINCT)
		{
			acc->has_dist = true;
			break;
		}
	if (sp->map_each)
		sift_f2_scope_build_slot_groups(sp, acc->slot_grp, acc->grp_rep);
	acc->buckets = palloc_array(LookupBucket, acc->ht_cap / 2);
	acc->ht = palloc0_array(uint32, acc->ht_cap);
	acc->dvals = sp->ngroup_dims > 0 ? palloc_array(Datum, sp->ngroup_dims) : NULL;
	acc->dnulls = sp->ngroup_dims > 0 ? palloc0_array(bool, sp->ngroup_dims) : NULL;
	acc->lvals = sp->nlookup_groups > 0 ? palloc_array(Datum, sp->nlookup_groups) : NULL;
	acc->lnulls = sp->nlookup_groups > 0 ? palloc0_array(bool, sp->nlookup_groups) : NULL;
	return true;
}

static uint32
next_map_gen(SiftScopeLookupAccum *acc)
{
	if (++acc->map_gen == 0)
	{
		for (uint32 i = 0; i < acc->nb; i++)
			acc->buckets[i].map_gen = 0;
		acc->map_gen = 1;
	}
	return acc->map_gen;
}

static void
accum_dim_slot(SiftScopeLookupAccum *acc, const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
			   const SiftScopeDimExt *ext, const SiftScopeLookupState *ls, SiftScopeShape shape,
			   const SiftScopeRecView *rv, const int *dim_slot, int64 member_id, int32 bucket,
			   int32 member_seq, int map_slot, int attno, uint32 map_gen, bool *inexact)
{
	LookupBucket *b;

	if (!resolve_all_lookups(sp, sc, ls, rv->keys, dim_slot, member_id, map_slot, acc->lvals, acc->lnulls, inexact))
		return;
	b = find_or_add_bucket(sp, ext, ls, acc, map_slot >= 0 ? acc->slot_grp[map_slot] : 0, bucket, member_id,
						   acc->dvals, acc->dnulls, acc->lvals, acc->lnulls, true, inexact);
	if (b == NULL)
		return;
	if (sp->map_distinct_id && map_slot >= 0)
	{
		if (b->map_gen == map_gen)
			return (void) (*inexact = true);
		b->map_gen = map_gen;
	}
	sift_f2_scope_map_dim_acc(sp, sc, dx, ext, shape, rv->keys, dim_slot, rv->cnt, rv->gm, rv->ge, rv->gb,
							  attno, b->aggs, &b->has_rows, inexact);
	if (!*inexact && member_seq > 0 && acc->has_dist)
		accumulate_dim_member_dist(sp, sc, dx, ext, rv->keys, dim_slot, rv->gm, attno, member_seq, b, inexact);
}

void
sift_f2_scope_lookup_accum_add(SiftScopeLookupAccum *acc, const ScopeSpec *sp,
							   SiftF2Scope *sc, const SiftScopeDimExec *dx,
							   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
							   int64 member_id, int32 bucket, bool is_member, bool *inexact)
{
	const SiftScopeLookupState *ls = ext != NULL ? ext->lookup : NULL;
	const int32 member_seq = is_member ? ++acc->member_seq : 0;

	if (ls == NULL)
		return (void) (*inexact = true);
	if ((sp->map_each && sp->nmap_active == 0) || cube->row_count == 0)
		return;
	if (!acc->has_float_meas)
	{
		acc->float_meas = cube->shape.float_meas;
		acc->has_float_meas = true;
	}
	if (sp->has_dim_usage)
	{
		const SiftScopeDim *sd;
		int			dim_slot[SIFT_SCOPE_DIMS_CAP];
		uint32		nk;
		Size		rsz;
		bool		has_dist = false;

		if (!sift_f2_scope_dim_setup(sp, ext, cube, &sd, &nk, dim_slot, &has_dist) ||
			!lookup_dim_slots_ok(sp, dim_slot))
			return (void) (*inexact = true);
		rsz = sift_rec_size(&cube->shape, nk);
		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const SiftScopeRecView rv = sift_rec_view(&cube->shape, sd->groups + (Size) i * rsz, nk);

			CHECK_FOR_INTERRUPTS();
			if (rv.cnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, rv.keys, dim_slot, inexact))
			{
				if (*inexact) return;
				continue;
			}
			if (sp->ngroup_dims > 0 && !sift_f2_scope_resolve_dim_out(sp, sc, ext, rv.keys, dim_slot, acc->dvals, acc->dnulls, inexact))
			{
				if (*inexact) return;
				continue;
			}
			if (sp->map_each)
			{
				const uint32 gen = sp->map_distinct_id ? next_map_gen(acc) : 0;

				for (int s = 0; s < sp->nmap_active && !*inexact; s++)
					if (rv.gm[sp->map_slots[s]].nn > 0)
						accum_dim_slot(acc, sp, sc, dx, ext, ls, cube->shape, &rv, dim_slot,
									   member_id, bucket, member_seq, s, sp->map_slots[s], gen, inexact);
			}
			else
				accum_dim_slot(acc, sp, sc, dx, ext, ls, cube->shape, &rv, dim_slot,
							   member_id, bucket, member_seq, -1, 0, 0, inexact);
			if (*inexact) return;
		}
	}
	else if (sp->map_each)
	{
		const uint32 gen = sp->map_distinct_id ? next_map_gen(acc) : 0;

		for (int s = 0; s < sp->nmap_active; s++)
		{
			const int	attno = sp->map_slots[s];
			LookupBucket *b;

			if ((uint32) attno >= cube->shape.nmeas || (cube->leaf[attno].zflags & SIFT_SLA_SKIP))
				return (void) (*inexact = true);
			if (cube->row_count <= cube->leaf[attno].nnull)
				continue;
			if (!resolve_all_lookups(sp, sc, ls, NULL, NULL, member_id, s, acc->lvals, acc->lnulls, inexact))
			{
				if (*inexact) return;
				continue;
			}
			b = find_or_add_bucket(sp, ext, ls, acc, acc->slot_grp[s], bucket, member_id,
								   acc->dvals, acc->dnulls, acc->lvals, acc->lnulls, true, inexact);
			if (b == NULL) return;
			if (sp->map_distinct_id)
			{
				if (b->map_gen == gen)
					return (void) (*inexact = true);
				b->map_gen = gen;
			}
			accumulate_cube_slot(sp, cube, attno, member_seq, b, inexact);
			if (*inexact) return;
		}
	}
	else if (is_member)
	{
		LookupBucket *b;

		if (!resolve_all_lookups(sp, sc, ls, NULL, NULL, member_id, -1, acc->lvals, acc->lnulls, inexact))
			return;
		b = find_or_add_bucket(sp, ext, ls, acc, 0, bucket, member_id,
							   acc->dvals, acc->dnulls, acc->lvals, acc->lnulls, true, inexact);
		if (b == NULL) return;
		accumulate_cube_slot(sp, cube, 0, member_seq, b, inexact);
	}
	else
		*inexact = true;
}

static bool
ent_map_slot_ok(const SiftScopeCubeAcc *ec, int attno, bool *inexact)
{
	if ((uint32) attno >= ec->shape.nmeas || (ec->leaf[attno].zflags & SIFT_SLA_SKIP))
		return !(*inexact = true);
	return true;
}

static bool
count_lookup_distinct(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
					  const SiftScopeDimExt *ext, const SiftScopeLookupState *ls,
					  const SiftScopeCubeAcc *cube, int32 bucket, ScopeTimeGrain grain,
					  SiftScopeLookupAccum *acc, bool *inexact)
{
	int32		mo_lo,
				mo_hi;
	uint32		nent = 0;
	const int64 *ids;
	SiftScopeSpan span;
	MemoryContext scratch;
	MemoryContext old;
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	Datum	   *rvals = sp->ngroup_dims > 0 ? palloc_array(Datum, sp->ngroup_dims) : NULL;
	bool	   *rnulls = sp->ngroup_dims > 0 ? palloc0_array(bool, sp->ngroup_dims) : NULL;
	Datum	   *lvals = sp->nlookup_groups > 0 ? palloc_array(Datum, sp->nlookup_groups) : NULL;
	bool	   *lnulls = sp->nlookup_groups > 0 ? palloc0_array(bool, sp->nlookup_groups) : NULL;

	if (!sift_f2_scope_can_ent_month_dist(sp, sc, ext->w_cur, grain, bucket, cube, &mo_lo, &mo_hi, &ids, &nent))
		return !(*inexact = true);
	if (sp->has_dim_usage)
	{
		const SiftScopeDim *sd;
		uint32		nk;
		bool		hd = false;

		if (!sift_f2_scope_dim_setup(sp, ext, cube, &sd, &nk, dim_slot, &hd) ||
			!lookup_dim_slots_ok(sp, dim_slot))
			return !(*inexact = true);
	}
	span = mo_lo == SIFT_SCOPE_NO_MONTH ? SIFT_SPAN_ALL : sift_scope_span_months(mo_lo, mo_hi);
	if (!sift_f2s_prepare_gone(sc->entity.arg, span))
		return !(*inexact = true);
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup distinct entity");
	old = MemoryContextSwitchTo(scratch);
	for (uint32 ei = 0; ei < nent && !*inexact; ei++)
	{
		SiftScopeCubeAcc ec;
		const int32 seq = (int32) (ei + 1);

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(scratch);
		sift_f2_scope_read_ent_cube(sc, sp, (int64) ids[ei], mo_lo, mo_hi, span, cube, &ec);
		if (ec.row_count == 0)
		{
			sift_scube_free(&ec);
			continue;
		}
		if (sp->has_dim_usage)
		{
			const SiftScopeDim *esd = sift_f2_scope_ent_dim_view(sp, &ec);

			if (esd == NULL)
			{
				*inexact = true;
				sift_scube_free(&ec);
				break;
			}
			{
				const Size	ersz = sift_rec_size(&ec.shape, esd->nk);

				for (uint32 i = 0; i < esd->ngroups && !*inexact; i++)
				{
					const SiftScopeRecView rv = sift_rec_view(&ec.shape, esd->groups + (Size) i * ersz, esd->nk);
					const int	ns = sp->map_each ? sp->nmap_active : 1;

					if (rv.cnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, rv.keys, dim_slot, inexact))
						continue;
					if (sp->ngroup_dims > 0 && !sift_f2_scope_resolve_dim_out(sp, sc, ext, rv.keys, dim_slot, rvals, rnulls, inexact))
						continue;
					for (int s = 0; s < ns && !*inexact; s++)
					{
						const int	ms = sp->map_each ? s : -1;
						const int	attno = sp->map_each ? sp->map_slots[s] : 0;
						LookupBucket *b;

						if (sp->map_each && (!ent_map_slot_ok(&ec, attno, inexact) || rv.gm[attno].nn == 0))
							continue;
						if (!resolve_all_lookups(sp, sc, ls, rv.keys, dim_slot, 0, ms, lvals, lnulls, inexact))
							continue;
						b = find_or_add_bucket(sp, ext, ls, acc, ms >= 0 ? acc->slot_grp[ms] : 0, bucket, 0,
											   rvals, rnulls, lvals, lnulls, false, inexact);
						if (b != NULL)
							accumulate_dim_member_dist(sp, sc, dx, ext, rv.keys, dim_slot, rv.gm, attno, seq, b, inexact);
					}
				}
			}
		}
		else if (sp->map_each)
		{
			for (int s = 0; s < sp->nmap_active && !*inexact; s++)
			{
				const int	attno = sp->map_slots[s];
				LookupBucket *b;

				if (!ent_map_slot_ok(&ec, attno, inexact))
					break;
				if (ec.row_count <= ec.leaf[attno].nnull ||
					!resolve_all_lookups(sp, sc, ls, NULL, NULL, 0, s, lvals, lnulls, inexact))
					continue;
				b = find_or_add_bucket(sp, ext, ls, acc, acc->slot_grp[s], bucket, 0,
									   rvals, rnulls, lvals, lnulls, false, inexact);
				if (b != NULL)
					for (int j = 0; j < sp->naggs; j++)
						if (sp->agg[j].kind == SAGG_COUNT_DISTINCT && b->aggs[j].last_eid != seq)
						{
							b->aggs[j].last_eid = seq;
							b->aggs[j].cnt++;
						}
			}
		}
		sift_scube_free(&ec);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return !*inexact;
}

void
sift_f2_scope_lookup_accum_emit(const SiftScopeLookupAccum *acc, const ScopeSpec *sp,
								const SiftScopeDimExt *ext, SiftScopeEmitRow emit, void *arg)
{
	if (acc->nb == 0)
	{
		if (sift_f2_scope_is_scalar(sp))
			emit_zero_lookup_row(sp, acc->key, emit, arg);
		return;
	}
	for (uint32 bi = 0; bi < acc->nb; bi++)
		if (acc->buckets[bi].has_rows)
			emit_lookup_bucket(sp, ext, acc, &acc->buckets[bi], emit, arg);
}

void
sift_f2_scope_lookup_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
						  const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						  Datum key, int32 bucket, ScopeTimeGrain grain,
						  SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const SiftScopeLookupState *ls = ext != NULL ? ext->lookup : NULL;
	SiftScopeLookupAccum acc;

	if (!sift_f2_scope_lookup_accum_init(&acc, sp, ext, key, grain, inexact))
		return;
	sift_f2_scope_lookup_accum_add(&acc, sp, sc, dx, ext, cube, 0, bucket, false, inexact);
	if (*inexact)
		return;
	if (acc.has_dist && acc.nb > 0 &&
		!count_lookup_distinct(sp, sc, dx, ext, ls, cube, bucket, grain, &acc, inexact))
		return;
	sift_f2_scope_lookup_accum_emit(&acc, sp, ext, emit, arg);
}

typedef struct MemberLookupCb
{
	const ScopeSpec *sp;
	SiftF2Scope *sc;
	const SiftScopeDimExec *dx;
	const SiftScopeDimExt *ext;
	ScopeTimeGrain grain;
	SiftScopeLookupAccum *acc;
	bool	   *inexact;
	const char **fallback;
} MemberLookupCb;

static void
member_lookup_cb(void *arg, const SiftScopeCubeAcc *c, int64 eid, int32 bucket)
{
	MemberLookupCb *cb = (MemberLookupCb *) arg;

	if (cb->sp->by_month && !sift_f2_scope_bucket_ok(cb->sp, cb->grain, bucket))
	{
		*cb->fallback = "a bucket of the dates from 294277-01-01 on, which date_trunc raises on";
		*cb->inexact = true;
		return;
	}
	sift_f2_scope_lookup_accum_add(cb->acc, cb->sp, cb->sc, cb->dx, cb->ext, c, eid, bucket, true, cb->inexact);
}

bool
sift_f2_scope_lookup_read_member(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeDimExec *dx,
								 const SiftScopeDimExt *ext, ScopeTimeGrain grain,
								 const SiftScopeMonthWindow *w, int64 key, Datum kdatum, uint32 nkeys,
								 SiftScopeEmitRow emit, void *emit_arg, uint64 *keys_read,
								 bool *inexact, const char **fallback)
{
	SiftScopeLookupAccum acc;
	MemberLookupCb cb = {.sp = sp,.sc = sc,.dx = dx,.ext = ext,.grain = grain,.acc = &acc,.inexact = inexact,.fallback = fallback};

	if (!sift_f2_scope_lookup_accum_init(&acc, sp, ext, kdatum, grain, inexact))
		return false;
	if (nkeys > 0 && !sift_f2_scope_read_member(sc, sp, grain, w, key, member_lookup_cb, &cb,
												NULL, NULL, keys_read, inexact, fallback))
		return false;
	if (*inexact)
		return false;
	sift_f2_scope_lookup_accum_emit(&acc, sp, ext, emit, emit_arg);
	return !*inexact;
}
