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
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/memtrack.h"

typedef struct LookupBucket
{
	int			map_grp;
	Datum	   *dvals;
	bool	   *dnulls;
	Datum	   *lvals;
	bool	   *lnulls;
	bool		has_rows;
	ScopeAggAcc *aggs;
} LookupBucket;

static uint32
lookup_tuple_hash(const SiftScopeLookupTable *tbl, const int64 *ik, const Datum *tk)
{
	uint32		hash = 0;

	for (int j = 0; j < tbl->nkeys; j++)
	{
		uint32		h;

		if (tbl->keys[j].kind == SCOPE_LKEY_DIM_INT)
			h = (uint32) sift_fmix64((uint64) ik[j]);
		else
		{
			const Oid	coll = OidIsValid(tbl->keys[j].coll) ? tbl->keys[j].coll : DEFAULT_COLLATION_OID;

			h = DatumGetUInt32(FunctionCall1Coll(tbl->keys[j].hash, coll, tk[j]));
		}
		hash ^= (uint32) sift_fmix64((uint64) h + (uint64) (j + 1) * UINT64_C(0x9e3779b97f4a7c15));
	}
	return hash;
}

static bool
lookup_tuple_eq(const SiftScopeLookupTable *tbl, uint32 slot, const int64 *ik, const Datum *tk)
{
	const Size	base = (Size) slot * (Size) tbl->nkeys;

	for (int j = 0; j < tbl->nkeys; j++)
	{
		if (tbl->keys[j].kind == SCOPE_LKEY_DIM_INT)
		{
			if (tbl->ikeys[base + j] != ik[j])
				return false;
		}
		else
		{
			const Oid	coll = OidIsValid(tbl->keys[j].coll) ? tbl->keys[j].coll : DEFAULT_COLLATION_OID;

			if (!DatumGetBool(FunctionCall2Coll(tbl->keys[j].eq, coll, tbl->tkeys[base + j], tk[j])))
				return false;
		}
	}
	return true;
}

static Size
lookup_table_array_bytes(uint32 cap, int nk, int no)
{
	return (Size) cap * (sizeof(uint8) + (Size) nk * (sizeof(int64) + sizeof(Datum)) +
						 (Size) no * (sizeof(Datum) + sizeof(bool)));
}

static bool
lookup_table_insert(SiftScopeLookupTable *tbl, uint32 *nrows, uint32 *cap, Size *used_bytes, Size budget,
					const int64 *ik, const Datum *tk, const Datum *vals, const bool *nulls)
{
	const int	nk = tbl->nkeys;
	const int	no = tbl->nout;

	if (*nrows * 2 >= *cap)
	{
		const uint32 old_cap = *cap;
		const uint32 new_cap = old_cap * 2;
		const Size	old_bytes = lookup_table_array_bytes(old_cap, nk, no);
		const Size	new_bytes = lookup_table_array_bytes(new_cap, nk, no);
		uint8	   *nused;
		int64	   *nik;
		Datum	   *ntk;
		Datum	   *nv;
		bool	   *nn;

		if (*used_bytes + new_bytes > budget)
			return false;
		nused = palloc0_array(uint8, new_cap);
		nik = palloc0_array(int64, (Size) new_cap * nk);
		ntk = palloc0_array(Datum, (Size) new_cap * nk);
		nv = no > 0 ? palloc0_array(Datum, (Size) new_cap * no) : NULL;
		nn = no > 0 ? palloc0_array(bool, (Size) new_cap * no) : NULL;

		for (uint32 i = 0; i < old_cap; i++)
		{
			uint32		h;

			if (!tbl->used[i])
				continue;
			h = lookup_tuple_hash(tbl, &tbl->ikeys[(Size) i * nk], &tbl->tkeys[(Size) i * nk]) & (new_cap - 1);
			while (nused[h])
				h = (h + 1) & (new_cap - 1);
			nused[h] = 1;
			memcpy(&nik[(Size) h * nk], &tbl->ikeys[(Size) i * nk], (Size) nk * sizeof(int64));
			memcpy(&ntk[(Size) h * nk], &tbl->tkeys[(Size) i * nk], (Size) nk * sizeof(Datum));
			if (no > 0)
			{
				memcpy(&nv[(Size) h * no], &tbl->vals[(Size) i * no], (Size) no * sizeof(Datum));
				memcpy(&nn[(Size) h * no], &tbl->nulls[(Size) i * no], (Size) no * sizeof(bool));
			}
		}
		pfree(tbl->used);
		pfree(tbl->ikeys);
		pfree(tbl->tkeys);
		if (tbl->vals != NULL) pfree(tbl->vals);
		if (tbl->nulls != NULL) pfree(tbl->nulls);
		tbl->used = nused;
		tbl->ikeys = nik;
		tbl->tkeys = ntk;
		tbl->vals = nv;
		tbl->nulls = nn;
		tbl->mask = new_cap - 1;
		*cap = new_cap;
		*used_bytes += new_bytes - old_bytes;
	}
	{
		uint32		h = lookup_tuple_hash(tbl, ik, tk) & tbl->mask;

		while (tbl->used[h])
		{
			if (lookup_tuple_eq(tbl, h, ik, tk))
				return false;	/* duplicate key: fall back to exact join */
			h = (h + 1) & tbl->mask;
		}
		tbl->used[h] = 1;
		memcpy(&tbl->ikeys[(Size) h * nk], ik, (Size) nk * sizeof(int64));
		memcpy(&tbl->tkeys[(Size) h * nk], tk, (Size) nk * sizeof(Datum));
		if (no > 0)
		{
			memcpy(&tbl->vals[(Size) h * no], vals, (Size) no * sizeof(Datum));
			memcpy(&tbl->nulls[(Size) h * no], nulls, (Size) no * sizeof(bool));
		}
		(*nrows)++;
		return true;
	}
}

static bool
map_key_is_active(const SiftScopeLookupKeyExec *ke, Datum d, const Datum *active, int nactive)
{
	const Oid	coll = OidIsValid(ke->coll) ? ke->coll : DEFAULT_COLLATION_OID;

	for (int s = 0; s < nactive; s++)
		if (DatumGetBool(FunctionCall2Coll(ke->eq, coll, d, active[s])))
			return true;
	return false;
}

static bool
prepare_one_lookup(PlanState *lps, const ScopeLookupJoin *lk, const ScopeSpec *sp,
				   const Datum *map_keys, SiftScopeLookupTable *tbl, Size *used_bytes, Size budget)
{
	TupleDesc	td = ExecGetResultType(lps);
	const int	nk = lk->nkeys;
	const int	no = lk->nout;
	int16	   *out_len = no > 0 ? palloc_array(int16, no) : NULL;
	bool	   *out_byval = no > 0 ? palloc_array(bool, no) : NULL;
	uint32		cap = 16;
	uint32		nrows = 0;
	int64		ik[SCOPE_LOOKUP_MAX_KEYS];
	Datum		tk[SCOPE_LOOKUP_MAX_KEYS];
	Datum	   *ov = no > 0 ? palloc_array(Datum, no) : NULL;
	bool	   *on = no > 0 ? palloc_array(bool, no) : NULL;
	Size		init_bytes;

	if (td == NULL || td->natts < nk + no)
		return false;
	init_bytes = lookup_table_array_bytes(cap, nk, no);
	if (*used_bytes + init_bytes > budget)
		return false;
	*used_bytes += init_bytes;
	tbl->nkeys = nk;
	tbl->nout = no;
	for (int j = 0; j < nk; j++)
	{
		tbl->keys[j].kind = lk->keys[j].kind;
		tbl->keys[j].coll = lk->keys[j].coll;
		if (lk->keys[j].kind != SCOPE_LKEY_DIM_INT)
		{
			TypeCacheEntry *tc = lookup_type_cache(TEXTOID, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

			if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
				return false;
			tbl->keys[j].eq = &tc->eq_opr_finfo;
			tbl->keys[j].hash = &tc->hash_proc_finfo;
		}
	}
	for (int c = 0; c < no; c++)
	{
		Form_pg_attribute attr = TupleDescAttr(td, nk + c);

		out_len[c] = attr->attlen;
		out_byval[c] = attr->attbyval;
	}
	tbl->mask = cap - 1;
	tbl->used = palloc0_array(uint8, cap);
	tbl->ikeys = palloc0_array(int64, (Size) cap * nk);
	tbl->tkeys = palloc0_array(Datum, (Size) cap * nk);
	tbl->vals = no > 0 ? palloc0_array(Datum, (Size) cap * no) : NULL;
	tbl->nulls = no > 0 ? palloc0_array(bool, (Size) cap * no) : NULL;

	for (;;)
	{
		TupleTableSlot *slot = sift_f2_scope_child_next(lps);
		bool		skip = false;

		CHECK_FOR_INTERRUPTS();
		if (TupIsNull(slot))
			break;
		memset(ik, 0, sizeof(ik));
		memset(tk, 0, sizeof(tk));
		for (int j = 0; j < nk; j++)
		{
			bool		isnull = false;
			Datum		d = slot_getattr(slot, 1 + j, &isnull);
			Oid			typid = TupleDescAttr(slot->tts_tupleDescriptor, j)->atttypid;

			if (isnull)
			{
				skip = true;
				break;
			}
			if (lk->keys[j].kind == SCOPE_LKEY_DIM_INT)
			{
				if (!sift_col_int_datum(typid, d, &ik[j]))
					return false;
			}
			else
			{
				Size		ksz;

				if (lk->keys[j].kind == SCOPE_LKEY_MAP_KEY && sp->map_each &&
					!map_key_is_active(&tbl->keys[j], d, map_keys, sp->nmap_active))
				{
					skip = true;
					break;
				}
				ksz = datumGetSize(d, false, -1) + MAXIMUM_ALIGNOF;
				if (*used_bytes + ksz > budget)
					return false;
				*used_bytes += ksz;
				tk[j] = datumCopy(d, false, -1);
			}
		}
		if (skip)
			continue;
		if (nrows >= SIFT_SCOPE_LOOKUP_MAX_ROWS)
			return false;
		for (int c = 0; c < no; c++)
		{
			bool		onull = false;
			Datum		od = slot_getattr(slot, 1 + nk + c, &onull);

			on[c] = onull;
			if (onull)
				ov[c] = (Datum) 0;
			else
			{
				if (!out_byval[c])
				{
					const Size	osz = datumGetSize(od, false, out_len[c]) + MAXIMUM_ALIGNOF;

					if (*used_bytes + osz > budget)
						return false;
					*used_bytes += osz;
				}
				ov[c] = datumCopy(od, out_byval[c], out_len[c]);
			}
		}
		if (!lookup_table_insert(tbl, &nrows, &cap, used_bytes, budget, ik, tk, ov, on))
			return false;
	}
	return true;
}

void
sift_f2_scope_lookup_free(SiftScopeDimExt *ext)
{
	if (ext != NULL && ext->lookup != NULL)
	{
		MemoryContext cx = ext->lookup->cx;

		ext->lookup = NULL;
		if (cx != NULL)
			MemoryContextDelete(cx);
	}
}

bool
sift_f2_scope_lookup_prepare(CustomScanState *css, const ScopeSpec *sp,
							 const SiftF2Scope *sc, SiftScopeDimExt *ext)
{
	const List *exprs = ((CustomScan *) css->ss.ps.plan)->custom_exprs;
	const int	ps_base = 1 + sp->ndim_joins + (sp->key_rel ? 1 : 0) + (sp->has_member_rel ? 1 : 0);
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	MemoryContext lcx;
	MemoryContext old;
	SiftScopeLookupState *ls;
	Size		used_bytes;
	int			n_nulls = 0;
	int			expr_at;

	(void) sc;
	sift_f2_scope_lookup_free(ext);
	lcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg scope lookup");
	old = MemoryContextSwitchTo(lcx);
	ls = palloc0(sizeof(*ls));
	ls->cx = lcx;
	ls->tables = palloc0_array(SiftScopeLookupTable, sp->nlookups);
	used_bytes = sizeof(*ls) + (Size) sp->nlookups * sizeof(SiftScopeLookupTable);
	if (sp->nlookup_groups > 0)
	{
		ls->groups = palloc0_array(SiftScopeDimGroupExec, sp->nlookup_groups);
		used_bytes += (Size) sp->nlookup_groups * sizeof(SiftScopeDimGroupExec);
	}
	if (sp->map_each && sp->nmap_active > 0)
	{
		ls->map_key_datums = palloc_array(Datum, sp->nmap_active);
		used_bytes += (Size) sp->nmap_active * sizeof(Datum);
		for (int s = 0; s < sp->nmap_active; s++)
		{
			const List *entry = list_nth(sp->map_meas, s);
			const char *ks = strVal(lthird(entry));

			ls->map_key_datums[s] = CStringGetTextDatum(ks);
		}
	}
	for (int k = 0; k < sp->nlookups; k++)
	{
		if (ps_base + k >= list_length(css->custom_ps) ||
			!prepare_one_lookup((PlanState *) list_nth(css->custom_ps, ps_base + k),
								&sp->lookups[k], sp, ls->map_key_datums, &ls->tables[k], &used_bytes, budget))
		{
			MemoryContextSwitchTo(old);
			MemoryContextDelete(lcx);
			return false;
		}
	}
	for (int s = 0; s < sp->nlookup_groups; s++)
	{
		const ScopeLookupGroup *lg = &sp->lookup_groups[s];
		TypeCacheEntry *tc = lookup_type_cache(lg->type, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

		if (lg->is_key && (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid)))
		{
			MemoryContextSwitchTo(old);
			MemoryContextDelete(lcx);
			return false;
		}
		ls->groups[s].coll = lg->coll;
		get_typlenbyval(lg->type, &ls->groups[s].typlen, &ls->groups[s].typbyval);
		ls->groups[s].eq = &tc->eq_opr_finfo;
		ls->groups[s].hash = &tc->hash_proc_finfo;
		if (sp->lookups[lg->lookup].left)
			n_nulls++;
	}
	expr_at = list_length(exprs) - (sp->has_member_cover ? 1 : 0) - n_nulls;
	if (expr_at < 0)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(lcx);
		return false;
	}
	for (int s = 0; s < sp->nlookup_groups; s++)
	{
		const ScopeLookupGroup *lg = &sp->lookup_groups[s];
		Expr	   *ne;
		Datum		val;

		if (!sp->lookups[lg->lookup].left)
			continue;
		ne = list_nth(exprs, expr_at++);
		val = ExecEvalExprSwitchContext(ExecInitExpr(ne, &css->ss.ps), css->ss.ps.ps_ExprContext,
										&ls->groups[s].null_isnull);
		ls->groups[s].null_val = ls->groups[s].null_isnull ? (Datum) 0 :
			datumCopy(val, ls->groups[s].typbyval, ls->groups[s].typlen);
	}
	MemoryContextSwitchTo(old);
	ext->lookup = ls;
	return true;
}

static bool
probe_lookup_table(const SiftScopeLookupTable *tbl, const ScopeLookupJoin *lk, const SiftF2Scope *sc,
				   const int64 *dim_keys, const int *dim_slot, Datum map_key,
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
	h = lookup_tuple_hash(tbl, ik, tk) & tbl->mask;
	while (tbl->used[h])
	{
		if (lookup_tuple_eq(tbl, h, ik, tk))
			return (*slot_out = h), true;
		h = (h + 1) & tbl->mask;
	}
	return false;
}

static bool
resolve_all_lookups(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeLookupState *ls,
					const int64 *dim_keys, const int *dim_slot, Datum map_key,
					Datum *lvals, bool *lnulls, bool *inexact)
{
	bool		matched[16];
	uint32		slots[16];

	if (sp->nlookups > 16)
		return (*inexact = true), false;
	for (int k = 0; k < sp->nlookups; k++)
	{
		matched[k] = probe_lookup_table(&ls->tables[k], &sp->lookups[k], sc, dim_keys, dim_slot, map_key,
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
				   int map_grp, const Datum *dvals, const bool *dnulls, const Datum *lvals, const bool *lnulls)
{
	uint32		hash = (uint32) sift_fmix64((uint64) map_grp);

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
				   LookupBucket **buckets_p, uint32 *nb, uint32 **ht_p, uint32 *ht_cap_p, Size entry, Size budget,
				   int map_grp, const Datum *dvals, const bool *dnulls, const Datum *lvals, const bool *lnulls,
				   bool *inexact)
{
	LookupBucket *buckets = *buckets_p;
	uint32	   *ht = *ht_p;
	uint32		ht_cap = *ht_cap_p;
	const uint32 hash = lookup_bucket_hash(sp, ext, ls, map_grp, dvals, dnulls, lvals, lnulls);
	uint32		h = hash & (ht_cap - 1);

	while (ht[h] != 0)
	{
		LookupBucket *b = &buckets[ht[h] - 1];
		bool		same = (b->map_grp == map_grp);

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
		h = (h + 1) & (ht_cap - 1);
	}
	if (*nb == ht_cap / 2)
	{
		if ((Size) ht_cap * (entry + 2 * sizeof(uint32) + sizeof(LookupBucket) / 2) > budget)
			return (*inexact = true), NULL;
		pfree(ht);
		buckets = repalloc_array(buckets, LookupBucket, ht_cap);
		ht_cap *= 2;
		ht = palloc0_array(uint32, ht_cap);
		for (uint32 k = 0; k < *nb; k++)
		{
			const LookupBucket *item = &buckets[k];
			uint32		nh = lookup_bucket_hash(sp, ext, ls, item->map_grp, item->dvals, item->dnulls,
												item->lvals, item->lnulls) & (ht_cap - 1);

			while (ht[nh])
				nh = (nh + 1) & (ht_cap - 1);
			ht[nh] = k + 1;
		}
		*buckets_p = buckets;
		*ht_p = ht;
		*ht_cap_p = ht_cap;
		h = hash & (ht_cap - 1);
		while (ht[h])
			h = (h + 1) & (ht_cap - 1);
	}
	{
		LookupBucket *b = &buckets[*nb];

		b->map_grp = map_grp;
		b->dvals = sp->ngroup_dims > 0 ? palloc_array(Datum, sp->ngroup_dims) : NULL;
		b->dnulls = sp->ngroup_dims > 0 ? palloc_array(bool, sp->ngroup_dims) : NULL;
		for (int i = 0; i < sp->ngroup_dims; i++)
			b->dvals[i] = dvals[i], b->dnulls[i] = dnulls[i];
		b->lvals = sp->nlookup_groups > 0 ? palloc_array(Datum, sp->nlookup_groups) : NULL;
		b->lnulls = sp->nlookup_groups > 0 ? palloc_array(bool, sp->nlookup_groups) : NULL;
		for (int i = 0; i < sp->nlookup_groups; i++)
			b->lvals[i] = lvals[i], b->lnulls[i] = lnulls[i];
		b->has_rows = false;
		b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

static void
accumulate_cube_slot(const ScopeSpec *sp, const SiftScopeCubeAcc *cube, int attno, LookupBucket *b, bool *inexact)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = sp->map_each && j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;
		const int	use_att = is_map ? attno : a->arg.attno;
		const SiftScopeLeafAgg *lf = &cube->leaf[use_att];
		const uint64 nn = cube->row_count > lf->nnull ? cube->row_count - lf->nnull : 0;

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
emit_zero_lookup_row(const ScopeSpec *sp, Datum key, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];
		const bool	is_cnt = c >= 0 && (sp->agg[c].kind == SAGG_COUNT_STAR || sp->agg[c].kind == SAGG_COUNT);

		if (is_cnt)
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
			if (sp->lookups[k].keys[j].kind != SCOPE_LKEY_MAP_KEY && dim_slot[sp->lookups[k].keys[j].dim] < 0)
				return false;
	return true;
}

static void
emit_lookup_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
				   Datum key, int32 bucket, ScopeTimeGrain grain, const int *grp_rep,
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
			const bool	is_map = sp->map_each && c < 32 && ((sp->map_agg_mask >> c) & 1U) != 0;
			const int	use_att = is_map ? sp->map_slots[grp_rep[b->map_grp]] : a->arg.attno;
			const bool	sf = a->kind != SAGG_COUNT_STAR && (((cube->shape.float_meas >> use_att) & 1) != 0);

			v[i] = sift_scope_acc_datum(a, &b->aggs[c], sf, true, &n[i]);
			continue;
		}
		if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, grain, bucket);
		else if (c == SCOPE_COL_KEY || c == SCOPE_COL_MEMBER)
			v[i] = key;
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
				const Const *mc = list_nth_node(Const, list_nth(sp->map_slot_vals, grp_rep[b->map_grp]), idx);

				n[i] = mc->constisnull;
				v[i] = mc->constvalue;
			}
			else if (kind == SCOPE_COL_KEY_REL_GROUP && ext != NULL && ext->cur_kr_vals != NULL)
				n[i] = ext->cur_kr_nulls[idx], v[i] = ext->cur_kr_vals[idx];
		}
	}
	emit(arg, v, n);
}

void
sift_f2_scope_lookup_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
						  const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						  Datum key, int32 bucket, ScopeTimeGrain grain,
						  SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const SiftScopeLookupState *ls = ext != NULL ? ext->lookup : NULL;
	const bool	grouped = sp->by_key || sp->by_member || sp->by_month || sp->grouped_const ||
		sp->ngroup_key_dims > 0 || sp->nkey_rel_groups > 0 || sp->nmap_groups > 0 || sp->nlookup_key_groups > 0;
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS] = {0};
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS] = {0};
	uint32		ht_cap = 16,
				nb = 0;
	uint32	   *ht;
	LookupBucket *buckets;
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	const Size	entry = sizeof(LookupBucket) + (sp->ngroup_dims + sp->nlookup_groups) * (sizeof(Datum) + sizeof(bool)) +
		Max(sp->naggs, 1) * sizeof(ScopeAggAcc) + 4 * MAXIMUM_ALIGNOF;
	Datum	   *dvals = sp->ngroup_dims > 0 ? palloc_array(Datum, sp->ngroup_dims) : NULL;
	bool	   *dnulls = sp->ngroup_dims > 0 ? palloc0_array(bool, sp->ngroup_dims) : NULL;
	Datum	   *lvals = sp->nlookup_groups > 0 ? palloc_array(Datum, sp->nlookup_groups) : NULL;
	bool	   *lnulls = sp->nlookup_groups > 0 ? palloc0_array(bool, sp->nlookup_groups) : NULL;

	if (ls == NULL)
		return (void) (*inexact = true);
	if ((sp->map_each && sp->nmap_active == 0) || cube->row_count == 0)
	{
		if (!grouped)
			emit_zero_lookup_row(sp, key, emit, arg);
		return;
	}
	if (ht_cap / 2 * (entry + 2 * sizeof(uint32)) > budget)
		return (void) (*inexact = true);
	if (sp->map_each)
		sift_f2_scope_build_slot_groups(sp, slot_grp, grp_rep);
	buckets = palloc_array(LookupBucket, ht_cap / 2);
	ht = palloc0_array(uint32, ht_cap);

	if (sp->has_dim_usage)
	{
		const SiftScopeDim *sd;
		int			dim_slot[SIFT_SCOPE_DIMS_CAP];
		uint32		nk;
		Size		rsz;
		bool		has_dist = false;

		if (!sift_f2_scope_map_dim_setup(sp, ext, cube, &sd, &nk, dim_slot, &has_dist) ||
			has_dist || !lookup_dim_slots_ok(sp, dim_slot))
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
			if (sp->ngroup_dims > 0 && !sift_f2_scope_resolve_dim_out(sp, sc, ext, rv.keys, dim_slot, dvals, dnulls, inexact))
			{
				if (*inexact) return;
				continue;
			}
			if (sp->map_each)
			{
				for (int s = 0; s < sp->nmap_active; s++)
				{
					const int	attno = sp->map_slots[s];
					LookupBucket *b;

					if (rv.gm[attno].nn == 0)
						continue;
					if (!resolve_all_lookups(sp, sc, ls, rv.keys, dim_slot, ls->map_key_datums[s], lvals, lnulls, inexact))
					{
						if (*inexact) return;
						continue;
					}
					b = find_or_add_bucket(sp, ext, ls, &buckets, &nb, &ht, &ht_cap, entry, budget,
										   slot_grp[s], dvals, dnulls, lvals, lnulls, inexact);
					if (b == NULL) return;
					sift_f2_scope_map_dim_acc(sp, sc, dx, ext, cube->shape, rv.keys, dim_slot, rv.cnt, rv.gm, rv.ge, rv.gb, attno, b->aggs, &b->has_rows, inexact);
					if (*inexact) return;
				}
			}
			else
			{
				LookupBucket *b;

				if (!resolve_all_lookups(sp, sc, ls, rv.keys, dim_slot, (Datum) 0, lvals, lnulls, inexact))
				{
					if (*inexact) return;
					continue;
				}
				b = find_or_add_bucket(sp, ext, ls, &buckets, &nb, &ht, &ht_cap, entry, budget,
									   0, dvals, dnulls, lvals, lnulls, inexact);
				if (b == NULL) return;
				sift_f2_scope_map_dim_acc(sp, sc, dx, ext, cube->shape, rv.keys, dim_slot, rv.cnt, rv.gm, rv.ge, rv.gb, 0, b->aggs, &b->has_rows, inexact);
				if (*inexact) return;
			}
		}
	}
	else
	{
		if (!sp->map_each)
			return (void) (*inexact = true);
		for (int s = 0; s < sp->nmap_active; s++)
		{
			const int	attno = sp->map_slots[s];
			LookupBucket *b;

			if ((uint32) attno >= cube->shape.nmeas || (cube->leaf[attno].zflags & SIFT_SLA_SKIP))
				return (void) (*inexact = true);
			if (cube->row_count <= cube->leaf[attno].nnull)
				continue;
			if (!resolve_all_lookups(sp, sc, ls, NULL, NULL, ls->map_key_datums[s], lvals, lnulls, inexact))
			{
				if (*inexact) return;
				continue;
			}
			b = find_or_add_bucket(sp, ext, ls, &buckets, &nb, &ht, &ht_cap, entry, budget,
								   slot_grp[s], dvals, dnulls, lvals, lnulls, inexact);
			if (b == NULL) return;
			accumulate_cube_slot(sp, cube, attno, b, inexact);
			if (*inexact) return;
		}
	}

	if (nb == 0)
	{
		if (!grouped)
			emit_zero_lookup_row(sp, key, emit, arg);
		return;
	}
	for (uint32 bi = 0; bi < nb; bi++)
		if (buckets[bi].has_rows)
			emit_lookup_bucket(sp, ext, cube, key, bucket, grain, grp_rep, &buckets[bi], emit, arg);
}
