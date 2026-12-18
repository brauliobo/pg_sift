/*
 * col/f2/agg/scope/run_read.c - the reads of the summary of a scope node of Format 2 (run.c): the cube of each key, of each of its time buckets,
 * of the keys merged, or of each group of the relations joined to the key, added as the rows of the node.
 */
#include "postgres.h"

#include "col/f2/agg/scope/run.h"

static void
emit_bucket_cb(void *arg, const SiftScopeCubeAcc *c, int64 key, int32 bucket)
{
	sift_f2_scope_add_row((ScopeState *) arg, c, key, bucket);
}

/* A tuple for each time bucket (month/year/day) the key has rows in: false when rows have NULL time */
static bool
read_months(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w)
{
	return sift_f2_scope_read_months(sc, st->spec, st->time_grain, st->merge != NULL, root, key, q, w,
									 emit_bucket_cb, st, &st->keys_read, &st->inexact, &st->fallback);
}

static void
read_key(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeCubeAcc cube;

	st->keys_read++;
	if (sift_f2_scope_read_cube(sc, root, key, *q, w, &cube, &st->inexact))
	{
		sift_f2_scope_add_row(st, &cube, key, 0);
		sift_scube_free(&cube);
	}
	else if (sift_f2_scope_is_scalar(st->spec))
		sift_f2_scope_add_row(st, sift_scube_none(), 0, 0);
}

/* The cubes of the keys added, for a statement that names several keys or none and does not group by them: the aggregates of the join over all of them (a row of the facts counts once for each key its member is in) */
static bool
read_merged(ScopeState *st, SiftF2Scope *sc, const int64 *keys, uint32 nkeys, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	return sift_f2_scope_read_merged(sc, st->spec, keys, nkeys, q, w, emit_bucket_cb, st,
									 &st->keys_read, &st->merged_keys, &st->inexact);
}

static void
kr_merge_emit(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *cube)
{
	sift_f2_scope_add_row((ScopeState *) arg, cube, key, month);
}

static bool
read_kr_groups(ScopeState *st, SiftF2Scope *sc, const int64 *keys, uint32 nkeys, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeKrGroup *groups = NULL;
	uint32		ngroups = 0;
	bool		ok = true;

	sift_f2_scope_group_kr(st->spec, keys, nkeys, st->kr_vals, st->kr_nulls, &groups, &ngroups);
	for (uint32 g = 0; g < ngroups && ok && !st->inexact; g++)
	{
		st->cur_kr_vals = st->dim_ext.cur_kr_vals = groups[g].vals;
		st->cur_kr_nulls = st->dim_ext.cur_kr_nulls = groups[g].nulls;
		if (!st->spec->by_month)
			ok = read_merged(st, sc, groups[g].keys, groups[g].nkeys, q, w);
		else if (st->spec->has_dim_usage)
		{
			SiftScopeMonthTable mt;

			sift_smonth_init(&mt);
			st->kr_mt = &mt;
			for (uint32 i = 0; i < groups[g].nkeys && ok; i++)
			{
				const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, groups[g].keys[i], &(SiftScopeL2Root) {0});

				ok = read_months(st, sc, root, groups[g].keys[i], *q, w);
			}
			st->kr_mt = NULL;
			if (ok && !st->inexact)
			{
				sift_smonth_sort(&mt);
				for (uint32 i = 0; i < mt.n && !st->inexact; i++)
					if (mt.e[i].cube.row_count > 0)
						sift_f2_scope_add_row(st, &mt.e[i].cube, 0, mt.e[i].month_id);
			}
			sift_smonth_free(&mt);
		}
		else
		{
			SiftScopeMerge *saved_merge = st->merge;
			SiftScopeMerge *km = sift_scope_merge_begin(st->spec);

			st->merge = km;
			for (uint32 i = 0; i < groups[g].nkeys && ok; i++)
			{
				const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, groups[g].keys[i], &(SiftScopeL2Root) {0});

				ok = read_months(st, sc, root, groups[g].keys[i], *q, w);
			}
			st->merge = saved_merge;
			if (ok && !st->inexact)
				sift_scope_merge_emit_counted(km, kr_merge_emit, st, &st->merged_keys);
		}
	}
	return ok && !st->inexact;
}

bool
sift_f2_scope_read_summary(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys)
{
	const SiftScopeQueryNeeds q = {
		.minmax = sift_f2_scope_has_agg_kind(st->spec, false),
		.distinct = sift_f2_scope_has_agg_kind(st->spec, true),
		.dim_bins = st->spec->has_dim_usage && sift_f2_scope_need(sc).dim_bins,
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc),
		.unfiltered_excl = st->spec->excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	const SiftScopeSpan span = sift_f2_scope_window_span(w);
	bool		ok = true;

	if (!w->empty && (!sift_agg_scope_keys_bound(st->spec) || nkeys > 0) && !sift_f2_scope_prepare_exclusions(sc, span))
	{
		st->fallback = "the exclusion overlay exceeds its row limit";
		return false;
	}
	if (st->spec->by_member || sift_agg_scope_has_member_lookup(st->spec))
	{
		if (st->spec->nlookups > 0)
			return sift_f2_scope_lookup_read_member(sc, st->spec, &st->dx, &st->dim_ext, st->time_grain, w,
													nkeys > 0 ? keys[0] : 0,
													st->emit_key && nkeys > 0 ? key_datum(st, keys[0]) : (Datum) 0,
													nkeys, sift_f2_scope_dim_push_row, st, &st->keys_read, &st->inexact, &st->fallback);
		else
		{
			SiftScopeCubeAcc rollup;
			bool		has_rollup = false;

			ok = nkeys == 0 ? true : sift_f2_scope_read_member(sc, st->spec, st->time_grain, w, keys[0], emit_bucket_cb, st,
															   st->spec->member_rollup ? &rollup : NULL,
															   st->spec->member_rollup ? &has_rollup : NULL,
															   &st->keys_read, &st->inexact, &st->fallback);
			if (ok && st->spec->member_rollup)
			{
				st->member_is_null = true;
				if (has_rollup)
				{
					sift_f2_scope_add_row(st, &rollup, 0, 0);
					sift_scube_free(&rollup);
				}
				else if (st->spec->nperiods == 0)
					sift_f2_scope_add_row(st, sift_scube_none(), 0, 0);
				st->member_is_null = false;
			}
			else if (has_rollup)
				sift_scube_free(&rollup);
			return ok && !st->inexact;
		}
	}
	if (st->spec->nkey_rel_groups > 0 && !st->spec->by_key)
		return read_kr_groups(st, sc, keys, nkeys, &q, w);
	if (!sift_agg_scope_keys_bound(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, NULL, sc->meta.hdr.nkeys, &q, w);
	if (sift_agg_scope_keys_listed(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, keys, nkeys, &q, w);
	if (sift_agg_scope_keys_bound(st->spec))
	{
		if (nkeys == 0)
		{
			if (sift_f2_scope_is_scalar(st->spec))
				sift_f2_scope_add_row(st, sift_scube_none(), 0, 0);
			return !st->inexact;
		}
		for (uint32 i = 0; i < nkeys; i++)
		{
			const int64 key = keys[i];
			const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0});

			if (st->kr_vals != NULL)
			{
				st->cur_kr_vals = st->dim_ext.cur_kr_vals = st->kr_vals[i];
				st->cur_kr_nulls = st->dim_ext.cur_kr_nulls = st->kr_nulls[i];
			}
			if (st->spec->by_month)
				ok = ok && read_months(st, sc, root, key, q, w);
			else
				read_key(st, sc, root, key, &q, w);
		}
		return ok && !st->inexact;
	}
	{
		int64	   *ak = NULL;
		const uint32 na = sift_f2_scope_added_keys(sc, &ak);

		for (uint32 i = 0, j = 0; i < sc->meta.hdr.nkeys || j < na;)
		{
			const SiftScopeL2Root *r = i < sc->meta.hdr.nkeys ? sift_scope_root_at(&sc->meta, i, &(SiftScopeL2Root) {0}) : NULL;
			const SiftScopeL2Root *root;
			int64		key;

			if (r != NULL && (j == na || r->scope_key <= ak[j]))
			{
				key = r->scope_key;
				root = r;
				i++;
				if (j < na && ak[j] == key)
					j++;
			}
			else
			{
				key = ak[j++];
				root = NULL;
			}
			if (st->spec->by_month)
				ok = ok && read_months(st, sc, root, key, q, w);
			else
				read_key(st, sc, root, key, &q, w);
		}
		if (ak != NULL)
			pfree(ak);
	}
	return ok && !st->inexact;
}
