/*
 * col/f2/agg/scope/run_list_cube.c - O(1) Scope Summary executor for
 * CROSS JOIN LATERAL jsonb_to_recordset over Format 2.5 SEC_SCOPE_LIST_CUBE.
 */
/* check-memory: allow-allocs hash table bounded by distinct element groups of one query */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"
#include "utils/numeric.h"

#include "col/f2/agg/scope/run.h"
#include "col/f2/cube/list_cube.h"
#include "core/float4.h"
#include "core/memtrack.h"

typedef struct LcAggAcc
{
	uint64		cnt;
	double		sum;
	double		comp;
	double		mn;
	double		mx;
} LcAggAcc;

typedef struct LcGroupKey
{
	int64		scope_key;
	int32		bucket;
	int32		str_id[SIFT_SCOPE_LAYOUT_LC_STR];
} LcGroupKey;

typedef struct LcGroupEntry
{
	LcGroupKey	key;
	LcAggAcc   *aggs;
} LcGroupEntry;

typedef struct LcGroupTable
{
	uint32		n;
	uint32		cap;
	uint32		nslots;
	uint32	   *slots;
	LcGroupEntry *entries;
	int			naggs;
} LcGroupTable;

static uint32
lc_group_hash(const LcGroupKey *k)
{
	uint64		h = (uint64) k->scope_key * UINT64CONST(0x9E3779B97F4A7C15);

	h ^= (uint32) k->bucket;
	h *= UINT64CONST(0xBF58476D1CE4E5B9);
	for (int i = 0; i < SIFT_SCOPE_LAYOUT_LC_STR; i++)
	{
		h ^= (uint32) k->str_id[i];
		h *= UINT64CONST(0x94D049BB133111EB);
	}
	return (uint32) (h ^ (h >> 32));
}

static bool
lc_group_eq(const LcGroupKey *a, const LcGroupKey *b)
{
	if (a->scope_key != b->scope_key || a->bucket != b->bucket)
		return false;
	for (int i = 0; i < SIFT_SCOPE_LAYOUT_LC_STR; i++)
		if (a->str_id[i] != b->str_id[i])
			return false;
	return true;
}

static void
lc_table_init(LcGroupTable *t, int naggs)
{
	t->n = 0;
	t->cap = 64;
	t->nslots = 128;
	t->slots = palloc0(t->nslots * sizeof(uint32));
	t->entries = palloc(t->cap * sizeof(LcGroupEntry));
	t->naggs = naggs;
}

static void
lc_table_grow(LcGroupTable *t)
{
	uint32		ncap = Min(t->cap * 2, (uint32) (MaxAllocSize / sizeof(LcGroupEntry)));

	t->entries = repalloc(t->entries, (Size) ncap * sizeof(LcGroupEntry));
	t->cap = ncap;
}

static uint32
lc_entry_hash_at(const void *ctx, uint32 idx)
{
	const LcGroupTable *t = (const LcGroupTable *) ctx;

	return lc_group_hash(&t->entries[idx].key);
}

static bool
lc_entry_eq_at(const void *ctx, uint32 idx, const void *key)
{
	const LcGroupTable *t = (const LcGroupTable *) ctx;

	return lc_group_eq(&t->entries[idx].key, (const LcGroupKey *) key);
}

static LcGroupEntry *
lc_table_find_or_add(LcGroupTable *t, const LcGroupKey *k)
{
	uint32		pos = 0;
	int32		found = sift_slc_probe_slot(t->slots, t->nslots, lc_group_hash(k),
											lc_entry_eq_at, t, k, &pos);

	if (found >= 0)
		return &t->entries[found];
	{
		uint32		id = t->n++;

		if (t->n > t->cap)
			lc_table_grow(t);
		t->entries[id].key = *k;
		t->entries[id].aggs = palloc0(Max(t->naggs, 1) * sizeof(LcAggAcc));
		t->slots[pos] = id + 1;
		if (t->n * 2 >= t->nslots)
			sift_slc_rehash_slots(&t->slots, &t->nslots, t->n, lc_entry_hash_at, t);
		return &t->entries[id];
	}
}

static void
lc_kahan_add(double *sum, double *comp, double v)
{
	double		t = *sum + v;

	*comp += fabs(*sum) >= fabs(v) ? (*sum - t) + v : (v - t) + *sum;
	*sum = t;
}

static int32
lc_dict_find(uint32 nstrings, const uint32 *offs, const char *data, const char *s)
{
	size_t		len = strlen(s);

	for (uint32 i = 0; i < nstrings; i++)
	{
		uint32		dlen = offs[i + 1] - offs[i];

		if (dlen == len && (len == 0 || memcmp(data + offs[i], s, len) == 0))
			return (int32) i;
	}
	return -2;
}

static bool
lc_eval_filter(const ScopeListCubeFilter *f, int32 target_id, const int32 *str_ids)
{
	int32		sid = str_ids[f->str_idx];

	switch (f->op)
	{
		case SLC_FLT_EQ:
			return sid >= 0 && sid == target_id;
		case SLC_FLT_NE:
			return sid >= 0 && sid != target_id;
		case SLC_FLT_IS_NULL:
			return sid < 0;
		case SLC_FLT_IS_NOT_NULL:
			return sid >= 0;
		default:
			return false;
	}
}

static int32
lc_bucket_of(int32 month, ScopeTimeGrain grain)
{
	if (grain == SCOPE_GRAIN_YEAR)
		return month >= 0 ? month / 12 : (month - 11) / 12;
	if (grain == SCOPE_GRAIN_QUARTER)
		return sift_scope_quarter_of(month);
	return month;
}

static Datum
lc_float_to_datum(double val, Oid restype)
{
	switch (restype)
	{
		case FLOAT8OID:
			return Float8GetDatum(val);
		case FLOAT4OID:
			return sift_f4_datum(val);
		case INT8OID:
			return Int64GetDatum((int64) llrint(val));
		case INT4OID:
			return Int32GetDatum((int32) llrint(val));
		case INT2OID:
			return Int16GetDatum((int16) llrint(val));
		case NUMERICOID:
			return DirectFunctionCall1(float8_numeric, Float8GetDatum(val));
		default:
			return Float8GetDatum(val);
	}
}

static void
lc_emit_group(ScopeState *st, const LcGroupKey *gk, const LcAggAcc *aggs,
			  const uint32 *dict_offs, const char *dict_data)
{
	const ScopeSpec *sp = st->spec;
	MemoryContext old = MemoryContextSwitchTo(st->row_cx);
	Datum	   *v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];
		const int	lcs = scope_col_idx(c, SCOPE_COL_LC_STR);

		if (c == SCOPE_COL_KEY)
			v[i] = key_datum(st, gk->scope_key);
		else if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, st->time_grain, gk->bucket);
		else if (lcs >= 0)
		{
			int32		sid = gk->str_id[lcs];

			if (sid < 0)
				n[i] = true;
			else
				v[i] = PointerGetDatum(cstring_to_text_with_len(dict_data + dict_offs[sid],
																(int) (dict_offs[sid + 1] - dict_offs[sid])));
		}
		else if (c >= 0 && c < sp->naggs)
		{
			const SiftAggCall *a = &sp->agg[c];
			const LcAggAcc *acc = &aggs[c];

			if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
				v[i] = Int64GetDatum((int64) acc->cnt);
			else if (acc->cnt == 0)
				n[i] = true;
			else if (a->kind == SAGG_SUM)
				v[i] = lc_float_to_datum(acc->sum + acc->comp, a->restype);
			else if (a->kind == SAGG_AVG)
				v[i] = lc_float_to_datum((acc->sum + acc->comp) / (double) acc->cnt, a->restype);
			else if (a->kind == SAGG_MIN)
				v[i] = lc_float_to_datum(acc->mn, a->restype);
			else if (a->kind == SAGG_MAX)
				v[i] = lc_float_to_datum(acc->mx, a->restype);
			else
				n[i] = true;
		}
		else
			n[i] = true;
	}
	sift_f2_scope_dim_push_row(st, v, n);
	MemoryContextSwitchTo(old);
	MemoryContextReset(st->row_cx);
}

bool
sift_f2_scope_list_cube_run(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w,
							const int64 *keys, uint32 nkeys)
{
	const ScopeSpec *sp = st->spec;
	SiftScopeListCubeHdr hdr;
	SiftScopeListCubeGroup groups[SIFT_SLC_MAX_GROUPS];
	uint32	   *dict_offs = NULL;
	char	   *dict_data = NULL;
	int32		flt_target[SCOPE_MAX_LC_FILTERS];
	LcGroupTable tab;
	MemoryContext work_cx;
	MemoryContext old_cx;

	if (st->merge != NULL || !sift_f2_scope_list_cube_clean(sc))
	{
		st->inexact = true;
		st->fallback = "list cube summary has unrefreshed overlay changes";
		return false;
	}
	if (w->ranged && !w->empty)
	{
		if ((w->has_lo && sift_scope_month_start(w->first) != w->lo) ||
			(!w->hi_max && sift_scope_month_end(w->last) != w->hi))
		{
			st->inexact = true;
			st->fallback = "list cube time window is not calendar-month aligned";
			return false;
		}
	}
	if (!sift_slc_read_header(&sc->meta.list_cube, &hdr, groups) ||
		sp->lc_group_idx >= hdr.ngroups || !groups[sp->lc_group_idx].complete)
	{
		st->inexact = true;
		st->fallback = "list cube section is missing or incomplete";
		return false;
	}

	work_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope list cube run");
	old_cx = MemoryContextSwitchTo(work_cx);

	sift_slc_read_dict(&sc->meta.list_cube, &hdr, &dict_offs, &dict_data);
	for (uint8 f = 0; f < sp->lc_nfilters; f++)
	{
		if (sp->lc_filters[f].op == SLC_FLT_EQ || sp->lc_filters[f].op == SLC_FLT_NE)
		{
			const char *s = strVal(list_nth_node(String, sp->lc_filter_vals, sp->lc_filters[f].val_idx));

			flt_target[f] = lc_dict_find(hdr.nstrings, dict_offs, dict_data, s);
		}
		else
			flt_target[f] = -1;
	}

	lc_table_init(&tab, sp->naggs);
	if (!w->empty)
	{
		const bool	bound = sift_agg_scope_keys_bound(sp);
		const uint32 niter = bound ? nkeys : hdr.nkeys;

		for (uint32 ki = 0; ki < niter; ki++)
		{
			int64		sk;
			SiftScopeListCubeCell *cells = NULL;
			uint32		ncells = 0;

			CHECK_FOR_INTERRUPTS();
			if (bound)
				sk = keys[ki];
			else
			{
				SiftScopeListCubeKeyEntry ke;

				sift_scope_bytes_read(&sc->meta.list_cube, hdr.key_dir_off + (uint64) ki * sizeof(ke), sizeof(ke), &ke);
				sk = ke.scope_key;
			}
			st->keys_read++;
			if (!sift_slc_read_key(&sc->meta.list_cube, &hdr, sk, &cells, &ncells))
			{
				MemoryContextSwitchTo(old_cx);
				MemoryContextDelete(work_cx);
				st->inexact = true;
				return false;
			}
			for (uint32 ci = 0; ci < ncells; ci++)
			{
				const SiftScopeListCubeCell *c = &cells[ci];
				bool		keep = true;
				LcGroupKey	gk;
				LcGroupEntry *ge;

				if (c->group_idx != sp->lc_group_idx)
					continue;
				if (w->ranged && (c->month < w->first || c->month > w->last))
					continue;
				for (uint8 f = 0; f < sp->lc_nfilters; f++)
					if (sp->lc_filters[f].is_where && !lc_eval_filter(&sp->lc_filters[f], flt_target[f], c->str_id))
					{
						keep = false;
						break;
					}
				if (!keep)
					continue;

				gk.scope_key = sp->by_key ? sk : 0;
				gk.bucket = sp->by_month ? lc_bucket_of(c->month, st->time_grain) : 0;
				for (int s = 0; s < SIFT_SCOPE_LAYOUT_LC_STR; s++)
					gk.str_id[s] = s < sp->lc_ngroup_strs ? c->str_id[sp->lc_group_str[s]] : -1;
				if (sp->by_month && !sift_f2_scope_bucket_ok(sp, st->time_grain, gk.bucket))
				{
					MemoryContextSwitchTo(old_cx);
					MemoryContextDelete(work_cx);
					st->inexact = true;
					return false;
				}

				ge = lc_table_find_or_add(&tab, &gk);
				for (int j = 0; j < sp->naggs; j++)
				{
					const SiftAggCall *a = &sp->agg[j];
					LcAggAcc   *acc = &ge->aggs[j];

					if (a->fclause > 0)
					{
						int			fidx = a->fclause - 1;

						if (!lc_eval_filter(&sp->lc_filters[fidx], flt_target[fidx], c->str_id))
							continue;
					}
					if (a->kind == SAGG_COUNT_STAR)
						acc->cnt += c->elem_count;
					else if (a->kind == SAGG_COUNT && a->arg.attno >= 100)
					{
						int			sidx = a->arg.attno - 100;

						if (c->str_id[sidx] >= 0)
							acc->cnt += c->elem_count;
					}
					else if (a->arg.attno >= 0 && a->arg.attno < SIFT_SLC_MAX_VAL)
					{
						int			vidx = a->arg.attno;

						if (c->val_count[vidx] > 0)
						{
							if (acc->cnt == 0)
							{
								acc->mn = c->val_min[vidx];
								acc->mx = c->val_max[vidx];
							}
							else
							{
								if (c->val_min[vidx] < acc->mn)
									acc->mn = c->val_min[vidx];
								if (c->val_max[vidx] > acc->mx)
									acc->mx = c->val_max[vidx];
							}
							acc->cnt += c->val_count[vidx];
							lc_kahan_add(&acc->sum, &acc->comp, c->val_sum[vidx]);
						}
					}
				}
			}
			if (cells != NULL)
				pfree(cells);
		}
	}

	if (tab.n > 0)
	{
		for (uint32 i = 0; i < tab.n; i++)
			lc_emit_group(st, &tab.entries[i].key, tab.entries[i].aggs, dict_offs, dict_data);
	}
	else if (!sp->by_key && !sp->by_month && sp->lc_ngroup_strs == 0 && !sp->grouped_const)
	{
		LcGroupKey	gk = {0};
		LcAggAcc   *zeros = palloc0(Max(sp->naggs, 1) * sizeof(LcAggAcc));

		for (int s = 0; s < SIFT_SCOPE_LAYOUT_LC_STR; s++)
			gk.str_id[s] = -1;
		lc_emit_group(st, &gk, zeros, dict_offs, dict_data);
	}

	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(work_cx);
	return true;
}
