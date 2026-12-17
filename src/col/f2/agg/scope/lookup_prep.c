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

static inline bool
lkey_is_int(uint8 kind)
{
	return kind == SCOPE_LKEY_DIM_INT || kind == SCOPE_LKEY_MEMBER;
}

uint32
sift_f2_scope_lookup_tuple_hash(const SiftScopeLookupTable *tbl, const int64 *ik, const Datum *tk)
{
	uint32		hash = 0;

	for (int j = 0; j < tbl->nkeys; j++)
	{
		uint32		h;

		if (lkey_is_int(tbl->keys[j].kind))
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

bool
sift_f2_scope_lookup_tuple_eq(const SiftScopeLookupTable *tbl, uint32 slot, const int64 *ik, const Datum *tk)
{
	const Size	base = (Size) slot * (Size) tbl->nkeys;

	for (int j = 0; j < tbl->nkeys; j++)
	{
		if (lkey_is_int(tbl->keys[j].kind))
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
			h = sift_f2_scope_lookup_tuple_hash(tbl, &tbl->ikeys[(Size) i * nk], &tbl->tkeys[(Size) i * nk]) & (new_cap - 1);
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
		uint32		h = sift_f2_scope_lookup_tuple_hash(tbl, ik, tk) & tbl->mask;

		while (tbl->used[h])
		{
			if (sift_f2_scope_lookup_tuple_eq(tbl, h, ik, tk))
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
		if (!lkey_is_int(lk->keys[j].kind))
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
			if (lkey_is_int(lk->keys[j].kind))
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
			n_nulls += lg->has_map_key ? sp->nmap_active : 1;
	}
	expr_at = list_length(exprs) - (sp->has_member_cover ? 1 : 0) - n_nulls;
	if (expr_at < 0)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(lcx);
		return false;
	}
	if (sp->nlookup_groups > 0)
	{
		ls->map_null_vals = palloc0_array(Datum *, sp->nlookup_groups);
		ls->map_null_nulls = palloc0_array(bool *, sp->nlookup_groups);
	}
	for (int s = 0; s < sp->nlookup_groups; s++)
	{
		const ScopeLookupGroup *lg = &sp->lookup_groups[s];

		if (!sp->lookups[lg->lookup].left)
			continue;
		if (lg->has_map_key)
		{
			if (sp->nmap_active > 0)
			{
				ls->map_null_vals[s] = palloc0_array(Datum, sp->nmap_active);
				ls->map_null_nulls[s] = palloc0_array(bool, sp->nmap_active);
				for (int ms = 0; ms < sp->nmap_active; ms++)
				{
					Expr	   *ne = list_nth(exprs, expr_at++);
					Datum		val = ExecEvalExprSwitchContext(ExecInitExpr(ne, &css->ss.ps),
																css->ss.ps.ps_ExprContext,
																&ls->map_null_nulls[s][ms]);

					ls->map_null_vals[s][ms] = ls->map_null_nulls[s][ms] ? (Datum) 0 :
						datumCopy(val, ls->groups[s].typbyval, ls->groups[s].typlen);
				}
			}
		}
		else
		{
			Expr	   *ne = list_nth(exprs, expr_at++);
			Datum		val = ExecEvalExprSwitchContext(ExecInitExpr(ne, &css->ss.ps),
														css->ss.ps.ps_ExprContext,
														&ls->groups[s].null_isnull);

			ls->groups[s].null_val = ls->groups[s].null_isnull ? (Datum) 0 :
				datumCopy(val, ls->groups[s].typbyval, ls->groups[s].typlen);
		}
	}
	MemoryContextSwitchTo(old);
	ext->lookup = ls;
	return true;
}
