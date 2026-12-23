/*
 * agg/scope/spec.c - the spec of a scope plan as the list of integers, the measures, the dimensions and the period labels the plan carries (plan.c packs it, the executor of the format unpacks it).
 */
/* check-memory: allow-allocs the arrays of one spec */
#include "postgres.h"

#include "nodes/pg_list.h"

#include "agg/scope/scope.h"
#include "core/host.h"

static List *
extra_pack(const ScopeSpec *s)
{
	List	   *ints;
	List	   *quals = NIL;

	if (s->nkey_rel_groups == 0 && s->ntopk_dims == 0 && !s->month_shifted && !s->by_member && !s->map_each && !s->has_period_shift &&
		!s->has_member_cover && !s->has_member_rel && !s->has_member_subset && !s->has_cover_probe && !s->fallback_final && s->nlookups == 0 && s->nbin_bands == 0 && !s->list_cube)
		return NIL;
	ints = list_make3_int(s->nkey_rel_groups, s->nkey_rel_key_groups, s->ntopk_dims);
	for (int i = 0; i < s->nkey_rel_groups; i++)
		ints = list_concat(ints, list_make2_int((int) s->key_rel_groups[i].type, (int) s->key_rel_groups[i].coll));
	for (int k = 0; k < s->ntopk_dims; k++)
	{
		ints = list_concat(ints, list_make5_int(s->topk_dims[k].left, (int) s->topk_dims[k].pk_index, s->topk_dims[k].fk_col,
												(int) s->topk_dims[k].fk_att, (int) s->topk_dims[k].fk_type));
		quals = lappend(quals, s->topk_dims[k].quals);
	}
	if (s->month_shifted || s->by_member || s->map_each || s->has_period_shift || s->has_member_cover || s->has_member_rel ||
		s->has_member_subset || s->has_cover_probe || s->fallback_final || s->nlookups > 0 || s->nbin_bands > 0 || s->list_cube)
	{
		ints = list_concat(ints, list_make5_int(s->month_shifted, s->shift_months, s->shift_days,
												(int) (int32) ((uint64) s->shift_time >> 32),
												(int) (int32) (uint32) s->shift_time));
		ints = lappend_int(ints, (s->by_member ? 1 : 0) | (s->member_rollup ? 2 : 0));
	}
	if (s->map_each || s->has_period_shift || s->has_member_cover || s->has_member_rel ||
		s->has_member_subset || s->has_cover_probe || s->fallback_final || s->nlookups > 0 || s->nbin_bands > 0 || s->list_cube)
	{
		const int	nslots = s->map_each ? Max(s->nmap_active, 1) : 0;

		ints = list_concat(ints, list_make4_int((s->map_each ? 1 : 0) | (s->map_distinct_id ? 2 : 0),
												s->nmap_groups, s->nmap_active, (int) s->map_agg_mask));
		for (int i = 0; i < nslots; i++)
			ints = lappend_int(ints, s->map_slots[i]);
	}
	if (s->has_period_shift || s->has_member_cover || s->has_member_rel || s->has_cover_probe || s->fallback_final || s->nlookups > 0 || s->nbin_bands > 0 || s->list_cube)
	{
		const int	np = s->has_period_shift ? s->nperiods : 0;

		ints = lappend_int(ints, np);
		for (int i = 0; i < np; i++)
			ints = list_concat(ints, list_make4_int(s->period_shift[i].month, s->period_shift[i].day,
													(int) (int32) ((uint64) s->period_shift[i].time >> 32),
													(int) (int32) (uint32) s->period_shift[i].time));
		if (s->has_member_cover || s->has_member_rel || s->has_member_subset || s->has_cover_probe || s->fallback_final || s->nlookups > 0 || s->nbin_bands > 0 || s->list_cube)
			ints = list_concat(ints, list_make2_int(s->has_member_cover ? 1 : 0,
													(s->has_member_rel ? 1 : 0) | (s->has_member_subset ? 2 : 0) |
													(s->fallback_final ? 4 : 0) | (s->has_cover_probe ? 8 : 0)));
		if (s->nlookups > 0 || s->nbin_bands > 0 || s->list_cube || s->has_cover_probe)
		{
			ints = list_concat(ints, list_make3_int(s->nlookups, s->nlookup_groups, s->nlookup_key_groups));
			for (int k = 0; k < s->nlookups; k++)
			{
				const ScopeLookupJoin *lk = &s->lookups[k];

				ints = list_concat(ints, list_make3_int(lk->left ? 1 : 0, lk->nkeys, lk->nout));
				for (int j = 0; j < lk->nkeys; j++)
					ints = list_concat(ints, list_make4_int(lk->keys[j].kind, lk->keys[j].dim,
															(int) lk->keys[j].type, (int) lk->keys[j].coll));
			}
			for (int i = 0; i < s->nlookup_groups; i++)
			{
				const ScopeLookupGroup *g = &s->lookup_groups[i];

				ints = list_concat(ints, list_make5_int((int) g->type, (int) g->coll, g->lookup, g->attr,
														(g->is_key ? 1 : 0) | (g->has_map_key ? 2 : 0)));
			}
		}
		if (s->nbin_bands > 0 || s->list_cube || s->has_cover_probe)
		{
			ints = list_concat(ints, list_make2_int(s->nbin_bands, s->bin_band_meas));
			for (int i = 0; i < s->nbin_bands; i++)
				ints = lappend_int(ints, s->bin_band_masks[i]);
		}
		if (s->list_cube || s->has_cover_probe)
		{
			ints = list_concat(ints, list_make4_int(s->list_cube ? 1 : 0, s->lc_group_idx, s->lc_ngroup_strs, s->lc_nfilters));
			for (int i = 0; i < s->lc_ngroup_strs; i++)
				ints = lappend_int(ints, s->lc_group_str[i]);
			for (int i = 0; i < s->lc_nfilters; i++)
				ints = list_concat(ints, list_make4_int(s->lc_filters[i].str_idx, s->lc_filters[i].op,
														s->lc_filters[i].is_where, s->lc_filters[i].val_idx));
		}
		if (s->has_cover_probe)
			ints = list_concat(ints, list_make4_int((int) s->cover_scope_ix, s->cover_scope_ord,
													(int) (int32) ((uint64) s->cover_key >> 32),
													(int) (int32) (uint32) s->cover_key));
	}
	if (s->list_cube)
		return lappend(list_make5(ints, quals, s->topk_dim_exprs, s->map_slot_vals, s->bin_band_vals), s->lc_filter_vals);
	return s->nbin_bands > 0 ?
		list_make5(ints, quals, s->topk_dim_exprs, s->map_slot_vals, s->bin_band_vals) :
		list_make4(ints, quals, s->topk_dim_exprs, s->map_slot_vals);
}

static void
extra_unpack(const List *extra, ScopeSpec *s)
{
	const List *ints;
	const List *quals;
	int			at = 3;

	if (extra == NIL)
		return;
	ints = linitial(extra);
	quals = lsecond(extra);
	s->topk_dim_exprs = lthird(extra);
	if (list_length(extra) >= 4)
		s->map_slot_vals = list_nth(extra, 3);
	if (list_length(extra) >= 5)
		s->bin_band_vals = list_nth(extra, 4);
	if (list_length(extra) >= 6)
		s->lc_filter_vals = list_nth(extra, 5);
	s->nkey_rel_groups = list_nth_int(ints, 0);
	s->nkey_rel_key_groups = list_nth_int(ints, 1);
	s->ntopk_dims = list_nth_int(ints, 2);
	SIFT_INVARIANT(s->nkey_rel_groups >= 0 && s->ntopk_dims == list_length(quals) &&
				   at + (int64) s->nkey_rel_groups * 2 + (int64) s->ntopk_dims * 5 <= list_length(ints),
				   "corrupt packed scope spec extra");
	if (s->nkey_rel_groups > 0)
		s->key_rel_groups = palloc_array(ScopeKeyGroup, s->nkey_rel_groups);
	if (s->ntopk_dims > 0)
		s->topk_dims = palloc_array(ScopeTopkDim, s->ntopk_dims);
	for (int i = 0; i < s->nkey_rel_groups; i++, at += 2)
	{
		s->key_rel_groups[i].type = (Oid) list_nth_int(ints, at);
		s->key_rel_groups[i].coll = (Oid) list_nth_int(ints, at + 1);
	}
	for (int k = 0; k < s->ntopk_dims; k++, at += 5)
	{
		s->topk_dims[k].left = list_nth_int(ints, at) != 0;
		s->topk_dims[k].pk_index = (Oid) list_nth_int(ints, at + 1);
		s->topk_dims[k].fk_col = list_nth_int(ints, at + 2);
		s->topk_dims[k].fk_att = (AttrNumber) list_nth_int(ints, at + 3);
		s->topk_dims[k].fk_type = (Oid) list_nth_int(ints, at + 4);
		s->topk_dims[k].quals = list_nth(quals, k);
	}
	if (at + 6 <= list_length(ints))
	{
		const uint32 hi = (uint32) list_nth_int(ints, at + 3);
		const uint32 lo = (uint32) list_nth_int(ints, at + 4);

		s->month_shifted = list_nth_int(ints, at) != 0;
		s->shift_months = list_nth_int(ints, at + 1);
		s->shift_days = list_nth_int(ints, at + 2);
		s->shift_time = (int64) (((uint64) hi << 32) | lo);
		s->by_member = (list_nth_int(ints, at + 5) & 1) != 0;
		s->member_rollup = (list_nth_int(ints, at + 5) & 2) != 0;
		at += 6;
	}
	if (at + 4 <= list_length(ints))
	{
		const int	mf = list_nth_int(ints, at);
		int			nslots;

		s->map_each = (mf & 1) != 0;
		s->map_distinct_id = (mf & 2) != 0;
		s->nmap_groups = list_nth_int(ints, at + 1);
		s->nmap_active = list_nth_int(ints, at + 2);
		s->map_agg_mask = (uint32) list_nth_int(ints, at + 3);
		nslots = s->map_each ? Max(s->nmap_active, 1) : 0;
		at += 4;
		SIFT_INVARIANT(s->nmap_groups >= 0 &&
					   s->nmap_active >= 0 && s->nmap_active <= SIFT_SCOPE_LAYOUT_MEAS &&
					   at + nslots <= list_length(ints),
					   "corrupt packed scope spec map_each");
		for (int i = 0; i < nslots; i++)
			s->map_slots[i] = (uint8) list_nth_int(ints, at++);
	}
	if (at < list_length(ints))
	{
		const int	np = list_nth_int(ints, at++);

		SIFT_INVARIANT(np >= 0 && (np == 0 || np == s->nperiods) && at + (int64) np * 4 <= list_length(ints),
					   "corrupt packed scope spec period_shift");
		if (np > 0)
		{
			s->has_period_shift = true;
			s->period_shift = palloc_array(Interval, np);
			for (int i = 0; i < np; i++, at += 4)
			{
				const uint32 hi = (uint32) list_nth_int(ints, at + 2);
				const uint32 lo = (uint32) list_nth_int(ints, at + 3);

				s->period_shift[i].month = list_nth_int(ints, at);
				s->period_shift[i].day = list_nth_int(ints, at + 1);
				s->period_shift[i].time = (int64) (((uint64) hi << 32) | lo);
			}
		}
		if (at + 2 <= list_length(ints))
		{
			const int	mr = list_nth_int(ints, at + 1);

			s->has_member_cover = list_nth_int(ints, at) != 0;
			s->has_member_rel = (mr & 1) != 0;
			s->has_member_subset = (mr & 2) != 0;
			s->fallback_final = (mr & 4) != 0;
			s->has_cover_probe = (mr & 8) != 0;
			at += 2;
		}
		if (at + 3 <= list_length(ints))
		{
			s->nlookups = list_nth_int(ints, at++);
			s->nlookup_groups = list_nth_int(ints, at++);
			s->nlookup_key_groups = list_nth_int(ints, at++);
			SIFT_INVARIANT(s->nlookups >= 0 && s->nlookup_groups >= 0 &&
						   s->nlookup_key_groups >= 0 && s->nlookup_key_groups <= s->nlookup_groups,
						   "corrupt packed scope spec lookups");
			if (s->nlookups > 0)
				s->lookups = palloc0_array(ScopeLookupJoin, s->nlookups);
			for (int k = 0; k < s->nlookups; k++)
			{
				ScopeLookupJoin *lk = &s->lookups[k];

				SIFT_INVARIANT(at + 3 <= list_length(ints), "corrupt packed scope spec lookup");
				lk->left = list_nth_int(ints, at++) != 0;
				lk->nkeys = list_nth_int(ints, at++);
				lk->nout = list_nth_int(ints, at++);
				SIFT_INVARIANT(lk->nkeys >= 1 && lk->nkeys <= SCOPE_LOOKUP_MAX_KEYS && lk->nout >= 0 &&
							   at + (int64) lk->nkeys * 4 <= list_length(ints),
							   "corrupt packed scope spec lookup keys");
				for (int j = 0; j < lk->nkeys; j++, at += 4)
				{
					lk->keys[j].kind = (uint8) list_nth_int(ints, at);
					lk->keys[j].dim = list_nth_int(ints, at + 1);
					lk->keys[j].type = (Oid) list_nth_int(ints, at + 2);
					lk->keys[j].coll = (Oid) list_nth_int(ints, at + 3);
				}
			}
			SIFT_INVARIANT(at + (int64) s->nlookup_groups * 5 <= list_length(ints),
						   "corrupt packed scope spec lookup groups");
			if (s->nlookup_groups > 0)
				s->lookup_groups = palloc0_array(ScopeLookupGroup, s->nlookup_groups);
			for (int i = 0; i < s->nlookup_groups; i++, at += 5)
			{
				const int	flags = list_nth_int(ints, at + 4);

				s->lookup_groups[i] = (ScopeLookupGroup) {
					.type = (Oid) list_nth_int(ints, at),
					.coll = (Oid) list_nth_int(ints, at + 1),
					.lookup = list_nth_int(ints, at + 2),
					.attr = list_nth_int(ints, at + 3),
					.is_key = (flags & 1) != 0,
					.has_map_key = (flags & 2) != 0
				};
			}
		}
		if (at + 2 <= list_length(ints))
		{
			s->nbin_bands = list_nth_int(ints, at++);
			s->bin_band_meas = list_nth_int(ints, at++);
			SIFT_INVARIANT(s->nbin_bands >= 0 && s->nbin_bands <= SCOPE_MAX_BIN_BANDS &&
						   at + s->nbin_bands <= list_length(ints),
						   "corrupt packed scope spec bin_bands");
			for (int i = 0; i < s->nbin_bands; i++)
				s->bin_band_masks[i] = (uint8) list_nth_int(ints, at++);
		}
		if (at + 4 <= list_length(ints))
		{
			s->list_cube = list_nth_int(ints, at++) != 0;
			s->lc_group_idx = (uint8) list_nth_int(ints, at++);
			s->lc_ngroup_strs = (uint8) list_nth_int(ints, at++);
			s->lc_nfilters = (uint8) list_nth_int(ints, at++);
			SIFT_INVARIANT(s->lc_ngroup_strs <= SIFT_SCOPE_LAYOUT_LC_STR &&
						   s->lc_nfilters <= SCOPE_MAX_LC_FILTERS &&
						   at + s->lc_ngroup_strs + (int64) s->lc_nfilters * 4 <= list_length(ints),
						   "corrupt packed scope spec list_cube");
			for (int i = 0; i < s->lc_ngroup_strs; i++)
				s->lc_group_str[i] = (uint8) list_nth_int(ints, at++);
			for (int i = 0; i < s->lc_nfilters; i++, at += 4)
				s->lc_filters[i] = (ScopeListCubeFilter) {
					.str_idx = (uint8) list_nth_int(ints, at),
					.op = (uint8) list_nth_int(ints, at + 1),
					.is_where = (uint8) list_nth_int(ints, at + 2),
					.val_idx = (int16) list_nth_int(ints, at + 3)
				};
		}
		if (at + 4 <= list_length(ints))
		{
			const uint32 hi = (uint32) list_nth_int(ints, at + 2);
			const uint32 lo = (uint32) list_nth_int(ints, at + 3);

			s->cover_scope_ix = (Oid) list_nth_int(ints, at);
			s->cover_scope_ord = list_nth_int(ints, at + 1);
			s->cover_key = (int64) (((uint64) hi << 32) | lo);
			at += 4;
		}
	}
}

List *
sift_agg_scope_spec_pack(const ScopeSpec *s)
{
	List	   *ints = list_make5_int((int) s->relid, s->ord, s->by_key, (int) s->key_type, s->key_given);

	ints = list_concat(ints, list_make5_int(s->ranged, s->nlo, s->nhi, (int) s->time_type, s->grouped_const));
	ints = list_concat(ints, list_make5_int(s->by_month, (int) s->month_type, s->excl_col, s->ncols, s->naggs));
	ints = list_concat(ints, list_make3_int(s->is_table, s->scan, s->member_col));
	ints = list_concat(ints, list_make5_int(s->topk, s->ring_col, s->nulls_first, s->leaf_not_null, s->limit));
	ints = list_concat(ints, list_make5_int(s->key_array, s->tie_col, s->tie_desc, s->once, s->month_utc));
	ints = list_concat(ints, list_make2_int(s->month_zoned, s->key_rel));
	ints = list_concat(ints, list_make4_int(s->nperiods, s->nlabels, (int) s->fetch_index, s->fetch_col));
	ints = list_concat(ints, list_make4_int((int) s->summary_oid, (int) (s->summary_gen >> 32), (int) s->summary_gen, s->offset));
	for (int i = 0; i < s->ncols; i++)
		ints = lappend_int(ints, s->col != NULL ? s->col[i] : 0);
	for (int i = 0; i < s->nlo + s->nhi; i++)
		ints = lappend_int(ints, s->bound_strat[i]);
	for (int j = 0; j < s->naggs; j++)
	{
		ints = list_concat(ints, list_make5_int(s->agg[j].kind, s->agg[j].arg.attno, (int) s->agg[j].arg.typid, (int) s->agg[j].restype, s->agg[j].arg.scale));
		ints = lappend_int(ints, s->agg[j].fclause);
	}
	return list_make5(ints, s->map_meas, sift_agg_scope_dim_pack(s), s->period_labels, extra_pack(s));
}

ScopeSpec *
sift_agg_scope_spec_unpack(const List *packed)
{
	const List *ints = linitial(packed);
	ScopeSpec  *s = palloc0(sizeof(ScopeSpec));
	int			at = 38;

	SIFT_INVARIANT(list_length(ints) >= at, "corrupt packed scope spec header");
	s->map_meas = lsecond(packed);
	sift_agg_scope_dim_unpack(list_length(packed) >= 3 ? lthird(packed) : NIL, s);
	s->relid = (Oid) list_nth_int(ints, 0), s->ord = list_nth_int(ints, 1), s->by_key = list_nth_int(ints, 2), s->key_type = (Oid) list_nth_int(ints, 3), s->key_given = list_nth_int(ints, 4);
	s->ranged = list_nth_int(ints, 5), s->nlo = list_nth_int(ints, 6), s->nhi = list_nth_int(ints, 7), s->time_type = (Oid) list_nth_int(ints, 8), s->grouped_const = list_nth_int(ints, 9);
	s->by_month = list_nth_int(ints, 10), s->month_type = (Oid) list_nth_int(ints, 11), s->excl_col = list_nth_int(ints, 12), s->ncols = list_nth_int(ints, 13), s->naggs = list_nth_int(ints, 14);
	s->is_table = list_nth_int(ints, 15), s->scan = list_nth_int(ints, 16), s->member_col = list_nth_int(ints, 17), s->topk = list_nth_int(ints, 18), s->ring_col = list_nth_int(ints, 19);
	s->nulls_first = list_nth_int(ints, 20), s->leaf_not_null = list_nth_int(ints, 21), s->limit = list_nth_int(ints, 22), s->key_array = list_nth_int(ints, 23), s->tie_col = list_nth_int(ints, 24);
	s->tie_desc = list_nth_int(ints, 25), s->once = list_nth_int(ints, 26), s->month_utc = list_nth_int(ints, 27), s->month_zoned = list_nth_int(ints, 28);
	s->key_rel = list_nth_int(ints, 29), s->nperiods = list_nth_int(ints, 30), s->nlabels = list_nth_int(ints, 31), s->fetch_index = (Oid) list_nth_int(ints, 32);
	s->fetch_col = list_nth_int(ints, 33);
	s->summary_oid = (Oid) list_nth_int(ints, 34);
	s->summary_gen = ((uint64) (uint32) list_nth_int(ints, 35) << 32) | (uint32) list_nth_int(ints, 36);
	s->offset = list_nth_int(ints, 37);
	s->period_labels = lfourth(packed);
	if (list_length(packed) >= 5)
		extra_unpack(list_nth(packed, 4), s);
	SIFT_INVARIANT(s->ncols >= 0 && s->nlo >= 0 && s->nhi >= 0 && s->naggs >= 0 &&
				   (int64) at + s->ncols + s->nlo + s->nhi + (int64) s->naggs * 6 <= list_length(ints),
				   "corrupt packed scope spec");
	if (s->ncols > 0)
	{
		s->col = palloc((Size) s->ncols * sizeof(int));
		for (int i = 0; i < s->ncols; i++)
			s->col[i] = list_nth_int(ints, at++);
	}
	if (s->nlo + s->nhi > 0)
	{
		s->bound_strat = palloc((Size) (s->nlo + s->nhi) * sizeof(int));
		for (int i = 0; i < s->nlo + s->nhi; i++)
			s->bound_strat[i] = list_nth_int(ints, at++);
	}
	s->agg = palloc(Max(s->naggs, 1) * sizeof(SiftAggCall));
	for (int j = 0; j < s->naggs; j++, at += 6)
		s->agg[j] = (SiftAggCall) {.kind = list_nth_int(ints, at),.arg = {.attno = list_nth_int(ints, at + 1),.typid = (Oid) list_nth_int(ints, at + 2),.scale = list_nth_int(ints, at + 4)},
		.restype = (Oid) list_nth_int(ints, at + 3),.fclause = list_nth_int(ints, at + 5)};
	return s;
}
