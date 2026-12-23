/* check-memory: allow-allocs the arrays hold memberships of the edited scope members */
#include "core/host.h"
#include "core/cmp.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/l1_meas.h"
#include "core/bounds.h"

typedef struct Noted
{
	SiftScopeMemberKey *v;
	uint32		n;
	uint32		cap;
} Noted;

static void
note(Noted *c, int64 key, int64 member)
{
	if (c->n == c->cap)
	{
		const uint32 max_entries = MaxAllocSize / sizeof(SiftScopeMemberKey);
		const uint32 cap = Min(c->cap * 2, max_entries);

		if (c->n == max_entries)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("too many edited scope memberships"),
							errhint("Reduce the number of scope keys per member.")));
		c->v = repalloc(c->v, sizeof(SiftScopeMemberKey) * cap);
		c->cap = cap;
	}
	c->v[c->n++] = (SiftScopeMemberKey) {member, key};
}

static int
noted_order(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->member < y->member ? -1 : x->member > y->member;
}

static void
note_pair_changes(const SiftScopeMeta *old, const SiftScopePairMap *pm, int64 member, bool exact_mult, Noted *c)
{
	int64		local[16];
	int64	   *keys = local;
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		nold = sift_scope_member_keys(old, member, local, lengthof(local));
	uint32		ord;
	uint32		i = 0;
	bool		more = sift_spm_next(&it, &ord);

	if (nold > lengthof(local))
	{
		keys = palloc(nold * sizeof(int64));
		(void) sift_scope_member_keys(old, member, keys, nold);
	}
	while (i < nold || more)
	{
		int64		now = more ? sift_spm_key_of(pm, ord) : 0;

		if (i == nold || (more && now < keys[i]))
		{
			note(c, now, member);
			more = sift_spm_next(&it, &ord);
		}
		else if (!more || keys[i] < now)
			note(c, keys[i++], member);
		else
		{
			if (!exact_mult && (old->hdr.flags & SIFT_SMETA_MULTISET))
				note(c, now, member);
			i++;
			more = sift_spm_next(&it, &ord);
		}
	}
	if (keys != local)
		pfree(keys);
}

static void
note_owners(SiftScopePairMap *pm, int64 member, Noted *c)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		ord;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, note_owners_visits, count));
	while (sift_spm_next(&it, &ord))
		note(c, sift_spm_key_of(pm, ord), member);
}

static void
note_edited(const SiftScopeMeta *old, SiftScopePairMap *pm, int64 *sorted, uint32 nm, Noted *c)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, note_edited_visits, count));
	if (old->pair_ckpt_v2.len > 0 || old->member_keys.len > 0)
	{
		const bool	exact_mult = sift_scope_member_keys_exact(old);

		for (uint32 i = 0; i < nm; i++)
			note_pair_changes(old, pm, sorted[i], exact_mult, c);
	}
	else
	{
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope dirty fallback: reason=missing_pair_checkpoint nkeys=%u nm=%u", old->hdr.nkeys, nm);
#endif
		for (uint32 k = 0; k < old->hdr.nkeys; k++)
		{
			const SiftScopeL2Root *root = sift_scope_root_at(old, k, &(SiftScopeL2Root) {0});

			for (uint32 v = 0; v < root->l1_count; v++)
			{
				const SiftScopeL1Node *nd1 = sift_scope_node_at(old, root->l1_first + v, &(SiftScopeL1Node) {0});

				for (uint32 j = sift_i64_lower_bound(sorted, nm, nd1->member_lo); j < nm && sorted[j] <= nd1->member_hi; j++)
					if (sift_scope_node_has_member(old, nd1, sorted[j]))
						note(c, root->scope_key, sorted[j]);
			}
		}
		for (uint32 i = 0; i < nm; i++)
			note_owners(pm, sorted[i], c);
	}
}

int
sift_scope_row_hit_cmp(const void *a, const void *b)
{
	const SiftScopeRowHit *x = a,
			   *y = b;

	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->granule < y->granule ? -1 : x->granule > y->granule;
}

uint32
sift_scope_member_lower(const void *v, size_t size, uint32 n, int64 member)
{
	uint32		lo = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_member_lower_visits, count));
	while (lo < n)
	{
		uint32		mid = lo + (n - lo) / 2;

		if (*(const int64 *) ((const char *) v + (size_t) mid * size) < member)
			lo = mid + 1;
		else
			n = mid;
	}
	return lo;
}

uint32 *
sift_scope_held_granules(const SiftScopeRowHits *held, const SiftScopeDirty *dirty, uint32 n, uint32 **off)
{
	uint64	   *kg = NULL;
	uint32		nkg = 0,
				cap = 0,
				w = 0;
	uint32	   *out;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_held_granules_visits, count));
	for (uint32 k = 0; k < n; k++)
		for (uint32 i = 0; i < dirty[k].nheld; i++)
			for (uint32 j = sift_scope_member_lower(held->v, sizeof(*held->v), held->n, dirty[k].held[i]);
				 j < held->n && held->v[j].member == dirty[k].held[i]; j++)
			{
				if (nkg == cap)
				{
					cap = Max(cap * 2, 64U);
					kg = kg == NULL ? palloc_array(uint64, cap) : repalloc_array(kg, uint64, cap);
				}
				kg[nkg++] = (uint64) k << 32 | held->v[j].granule;
			}
	if (nkg > 1)
		qsort(kg, nkg, sizeof(uint64), sift_cmp_u64);
	out = palloc_array(uint32, Max(nkg, 1));
	*off = palloc0_array(uint32, n + 1);
	for (uint32 i = 0; i < nkg; i++)
		if (i == 0 || kg[i] != kg[i - 1])
		{
			out[w++] = (uint32) kg[i];
			(*off)[(kg[i] >> 32) + 1]++;
		}
	for (uint32 k = 0; k < n; k++)
		(*off)[k + 1] += (*off)[k];
	if (kg != NULL)
		pfree(kg);
	return out;
}

/* The distinct members of v from i on that note key, packed into out; returns how many and advances i */
static uint32
take_key(const Noted *v, uint32 *i, int64 key, int64 *out)
{
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, take_key_visits, count));
	for (; *i < v->n && v->v[*i].key == key; (*i)++)
		if (n == 0 || out[n - 1] != v->v[*i].member)
			out[n++] = v->v[*i].member;
	return n;
}

/* c: the first nedited entries noted for pair edits */
static uint32
noted_dirty(Noted c, uint32 nedited, Noted h, SiftScopeDirty **out)
{
	SiftScopeDirty *dd = palloc(Max(c.n + h.n, 1) * sizeof(SiftScopeDirty));
	int64	   *mem = palloc(Max(c.n + h.n, 1) * sizeof(int64));
	int64	   *edited = palloc(Max(nedited, 1) * sizeof(int64));
	uint32		nd = 0,
				i = 0,
				j = 0,
				u = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, noted_dirty_visits, count));
	for (uint32 e = 0; e < nedited; e++)
		edited[e] = c.v[e].key;
	qsort(edited, nedited, sizeof(int64), sift_cmp_i64);
	qsort(c.v, c.n, sizeof(SiftScopeMemberKey), noted_order);
	qsort(h.v, h.n, sizeof(SiftScopeMemberKey), noted_order);
	while (i < c.n || j < h.n)
	{
		const int64 key = j == h.n || (i < c.n && c.v[i].key < h.v[j].key) ? c.v[i].key : h.v[j].key;
		SiftScopeDirty *d = &dd[nd++];
		const uint32 at = sift_i64_lower_bound(edited, nedited, key);

		d->key = key;
		d->members = &mem[u];
		d->nmembers = take_key(&c, &i, key, &mem[u]);
		u += d->nmembers;
		d->held = &mem[u];
		d->nheld = take_key(&h, &j, key, &mem[u]);
		u += d->nheld;
		d->rows_only = at == nedited || edited[at] != key;
	}
	pfree(edited);
	pfree(c.v);
	pfree(h.v);
	*out = dd;
	return nd;
}

/*
 * The keys a change of the members repairs: those whose pairs changed, and every key that owns a member of held, whose rows changed in the
 * granules held lists (by member): held as such, or among the members, whose granules are all repaired, when whole
 */
uint32
sift_scope_dirty_rows(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm,
					  const SiftScopeRowHit *held, uint32 nh, bool whole, SiftScopeDirty **out)
{
	int64	   *sorted = palloc(sizeof(int64) * Max(nm, 1));
	Noted		c = {palloc(sizeof(SiftScopeMemberKey) * 64), 0, 64};
	Noted		h = {palloc(sizeof(SiftScopeMemberKey) * 16), 0, 16};
	uint32		nedited;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_dirty_rows_visits, count));
	memcpy(sorted, members, sizeof(int64) * nm);
	qsort(sorted, nm, sizeof(int64), sift_cmp_i64);
	note_edited(old, pm, sorted, nm, &c);
	pfree(sorted);
	nedited = c.n;
	for (uint32 i = 0; i < nh; i++)
		if (i == 0 || held[i - 1].member != held[i].member)
			note_owners(pm, held[i].member, &h);
	for (uint32 i = 0; whole && i < h.n; i++)
		note(&c, h.v[i].key, h.v[i].member);
	return noted_dirty(c, nedited, h, out);
}

uint32
sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out)
{
	return sift_scope_dirty_rows(old, pm, members, nm, NULL, 0, false, out);
}

static SiftScopeDim *
repair_dim(SiftScopeCubeAcc *cube, uint32 d)
{
	return d < cube->shape.ndims ? &cube->dim[d] : &cube->rollup[d - cube->shape.ndims];
}

void
sift_scope_fold_repair(SiftScopeCubeAcc *repair, SiftScopeCubeAcc *src, SiftScopeCubeAcc *all,
					   const SiftScopeSubLoss *loss, SiftMeasMask *seen)
{
	for (uint32 m = 0; m < all->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *leaf = &repair->leaf[m];

		if (sift_mm_test(loss->leaves, m) && src->row_count > src->leaf[m].nnull && !(src->leaf[m].zflags & SIFT_SLA_SKIP))
		{
			sift_ext_merge2(&all->shape, m, sift_mm_test(*seen, m), true,
							&leaf->min, &leaf->max, &leaf->min_cnt, &leaf->max_cnt,
							&leaf->min2_pack, &leaf->max2_pack,
							src->leaf[m].min, src->leaf[m].max, src->leaf[m].min_cnt, src->leaf[m].max_cnt,
							src->leaf[m].min2_pack, src->leaf[m].max2_pack);
			sift_mm_set(seen, m);
		}
		if (sift_mm_test(loss->float_leaves, m) && !(src->leaf[m].zflags & SIFT_SLA_SKIP))
			sift_scube_leaf_add_f(leaf, src->leaf[m].sum_f);
	}
	for (uint32 d = 0; sift_mm_any(sift_mm_or(loss->groups, loss->float_groups)) && d < (uint32) all->shape.ndims + all->shape.nrollups; d++)
	{
		const SiftScopeDim *sd = repair_dim(src, d);
		SiftScopeDim *dd = repair_dim(repair, d);

		if (repair_dim(all, d)->overflow)
			continue;
		for (uint32 j = 0; j < sd->ngroups; j++)
		{
			char	   *from = sift_dim_rec(&src->shape, sd, j);
			char	   *to = sift_sdim_group_for(&repair->shape, dd, sift_rec_key(from));
			const SiftScopeGroupM *sm = sift_rec_m(from, sd->nk);
			const SiftScopeGroupExt *se = sift_rec_ext(&src->shape, from, sd->nk);
			SiftScopeGroupM *dm = sift_rec_m(to, dd->nk);
			SiftScopeGroupExt *de = sift_rec_ext(&repair->shape, to, dd->nk);

			for (uint32 m = 0; m < all->shape.nmeas; m++)
			{
				if (sift_mm_test(loss->groups, m) && sm[m].nn > 0)
				{
					sift_ext_merge2(&all->shape, m, dm[m].nn > 0, true,
									&de[m].min, &de[m].max, &de[m].min_cnt, &de[m].max_cnt,
									&de[m].min2_pack, &de[m].max2_pack,
									se[m].min, se[m].max, se[m].min_cnt, se[m].max_cnt,
									se[m].min2_pack, se[m].max2_pack);
					dm[m].nn = 1;
				}
				if (sift_mm_test(loss->float_groups, m))
					dm[m].sum_f += sm[m].sum_f;
			}
		}
	}
	for (uint32 d = 0; d < all->shape.ndsets; d++)
		if ((loss->dsets >> d & 1) && src->dset[d] != NULL)
		{
			uint32		n;
			const int64 *ids = sift_scube_dset_ids(src, d, &n);

			if (src->dset[d]->overflow)
				sift_scube_dset_append(repair, d, NULL, 1);
			else
				sift_scube_dset_append(repair, d, ids, n);
		}
}

void
sift_scope_apply_repair(SiftScopeCubeAcc *all, SiftScopeCubeAcc *repair, const SiftScopeSubLoss *loss, SiftMeasMask seen)
{
	for (uint32 m = 0; m < all->shape.nmeas; m++)
	{
		if (sift_mm_test(loss->float_leaves, m))
		{
			all->leaf[m].sum_f = repair->leaf[m].sum_f;
			all->leaf[m].zflags |= repair->leaf[m].zflags & SIFT_SLA_SKIP;
		}
		if (sift_mm_test(seen, m))
		{
			all->leaf[m].min = repair->leaf[m].min;
			all->leaf[m].max = repair->leaf[m].max;
			all->leaf[m].min_cnt = repair->leaf[m].min_cnt;
			all->leaf[m].max_cnt = repair->leaf[m].max_cnt;
		}
	}
	for (uint32 d = 0; sift_mm_any(sift_mm_or(loss->groups, loss->float_groups)) && d < (uint32) all->shape.ndims + all->shape.nrollups; d++)
	{
		SiftScopeDim *sd = repair_dim(repair, d);
		SiftScopeDim *dd = repair_dim(all, d);

		if (dd->overflow)
			continue;
		sift_sdim_sort(&repair->shape, sd);
		for (uint32 j = 0; j < dd->ngroups; j++)
		{
			char	   *to = sift_dim_rec(&all->shape, dd, j);
			bool		found;
			const uint32 idx = sift_sdim_search(&repair->shape, sd, sift_rec_key(to), &found);
			SiftScopeGroupExt *de = sift_rec_ext(&all->shape, to, dd->nk);

			if (found)
			{
				char	   *from = sift_dim_rec(&repair->shape, sd, idx);
				const SiftScopeGroupExt *se = sift_rec_ext(&repair->shape, from, sd->nk);
				const SiftScopeGroupM *sm = sift_rec_m(from, sd->nk);
				SiftScopeGroupM *dm = sift_rec_m(to, dd->nk);

				for (uint32 m = 0; m < all->shape.nmeas; m++)
				{
					if (sift_mm_test(loss->groups, m))
						de[m] = se[m];
					if (sift_mm_test(loss->float_groups, m))
						dm[m].sum_f = sm[m].sum_f;
				}
			}
		}
	}
	for (uint32 d = 0; d < all->shape.ndsets; d++)
		if (loss->dsets >> d & 1)
		{
			SiftScopeDSet *original = all->dset[d];

			all->dset[d] = repair->dset[d];
			repair->dset[d] = original;
		}
}

void
sift_scope_sub_state_init(SiftKeySubState *st, SiftScopeShape shape, bool has_time, bool dual_excl, bool null_filt)
{
	memset(st, 0, sizeof(*st));
	st->shape = shape;
	st->l1_sh = sift_scope_meas_only_shape(shape);
	st->has_time = has_time;
	st->dual_excl = dual_excl;
	st->null_filt = null_filt;
	sift_scube_init(&st->all, shape);
	sift_smonth_init(&st->months);
	sift_sday_init(&st->days);
}

void
sift_scope_sub_state_free(SiftKeySubState *st)
{
	sift_scube_free(&st->all);
	sift_smonth_free(&st->months);
	sift_sday_free(&st->days);
	sift_key_excl_free(&st->excl);
}

void
sift_scope_sub_state_ensure_excl(SiftKeySubState *st)
{
	if (st->excl == NULL)
	{
		st->excl = palloc0(sizeof(SiftKeyExcl));
		sift_scube_init(&st->excl->all, st->shape);
		sift_smonth_init(&st->excl->months);
		sift_sday_init(&st->excl->days);
	}
}

static void
project_cube_to_shape(SiftScopeCubeAcc *c, SiftScopeShape want)
{
	SiftScopeCubeAcc proj;

	if (sift_scope_shape_equal(&c->shape, &want))
		return;
	sift_scube_init(&proj, want);
	sift_scube_merge_leaves(&proj, c);
	sift_scube_free(c);
	*c = proj;
}

static bool
load_node_months(const char *blk, uint32 cbase, uint32 dir_off, uint32 nmonths, SiftScopeShape l1_sh, SiftScopeMonthTable *months)
{
	const char *dir = blk + dir_off;
	bool		ok = true;

	for (uint32 j = 0; j < nmonths && ok; j++)
	{
		SiftScopeMonthCell cell;
		SiftScopeCubeAcc mc;

		memcpy(&cell, dir + (Size) j * sizeof(cell), sizeof(cell));
		ok = sift_scube_read(blk + (cell.cube_off - cbase), cell.cube_len, &mc);
		if (ok)
		{
			project_cube_to_shape(&mc, l1_sh);
			sift_smonth_merge_cube(months, l1_sh, cell.month_id, &mc, NULL);
			sift_scube_free(&mc);
		}
	}
	return ok;
}

bool
sift_scope_load_l1_node_state(const SiftScopeMeta *old, const SiftScopeL1Node *nd, SiftScopeShape l1_sh, bool dual_excl,
							  SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days, SiftKeySubState *excl)
{
	const uint32 base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
	const uint32 cbase = (nd->flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? 0 : base;
	const uint64 blk_off = sift_scope_l1_base(old, nd);
	const uint32 blen = (uint32) (sift_block_end(nd) - base);
	char	   *owned = NULL;
	const char *blk = sift_scope_bytes_view(&old->l1, blk_off, blen, &owned);
	bool		ok;

	sift_smonth_init(months);
	sift_sday_init(days);
	ok = sift_scube_read(blk + (nd->all_cube_off - base), nd->all_cube_len, all);
	if (ok)
		project_cube_to_shape(all, l1_sh);
	if (ok && nd->nmonths > 0)
		ok = load_node_months(blk, cbase, nd->month_dir_off - base, nd->nmonths, l1_sh, months);
	if (ok && nd->day_len > 0)
		ok = sift_l1_days_read(blk + (nd->day_off - base), nd->day_len, days);
	if (ok && (nd->flags & SIFT_L1_MONTHS_FROM_DAYS) && days->n > 0)
		sift_smonth_from_days(months, l1_sh, days);
	if (ok && dual_excl && nd->excl_len > 0)
	{
		sift_scope_sub_state_ensure_excl(excl);
		ok = sift_l1_excl_read(blk + (nd->excl_off - base), nd->excl_len,
							   &excl->excl->all, &excl->excl->months, &excl->excl->days);
		if (ok && !sift_scope_shape_equal(&excl->excl->all.shape, &l1_sh))
		{
			project_cube_to_shape(&excl->excl->all, l1_sh);
			for (uint32 j = 0; j < excl->excl->months.n; j++)
				project_cube_to_shape(&excl->excl->months.e[j].cube, l1_sh);
		}
	}
	if (owned != NULL)
		pfree(owned);
	return ok;
}

bool
sift_scope_load_l2_state(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 ord, SiftKeySubState *l2)
{
	SiftScopeCubeAcc all;

	if (!sift_scope_key_cube(old, r, SIFT_SCOPE_NO_MONTH, &all))
		return false;
	if ((r->flags & SIFT_L2_PART_LOCAL) != 0)
	{
		SiftScopeCubeAcc *ka = NULL;
		SiftScopeMonthTable *km = NULL;
		SiftScopeDayTable *kd = NULL;
		SiftKeyExcl *ke = NULL;

		if (!sift_v3_load_cold(old, r, ord, NULL, 0, all.shape, &ka, &km, &kd, &ke) || ka == NULL)
		{
			sift_scube_free(&all);
			return false;
		}
		sift_scope_sub_state_init(l2, all.shape, old->hdr.time_leaf >= 0,
								  (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
								  (old->hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0);
		sift_scube_free(&all);
		sift_scube_merge(&l2->all, ka, NULL);
		sift_scube_free(ka);
		pfree(ka);
		if (km != NULL)
		{
			sift_smonth_merge(&l2->months, l2->shape, km, NULL);
			sift_smonth_free(km);
			pfree(km);
		}
		if (kd != NULL)
		{
			sift_sday_merge(&l2->days, l2->shape, kd, NULL);
			sift_sday_free(kd);
			pfree(kd);
		}
		l2->excl = ke;
		return true;
	}
	sift_scope_sub_state_init(l2, all.shape, old->hdr.time_leaf >= 0,
							  (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
							  (old->hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0);
	sift_scube_free(&l2->all);
	l2->all = all;
	if (l2->has_time && r->nmonths > 0)
	{
		const uint64 cbase = (r->flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 ? sift_scope_l2_base(r) : 0;
		SiftScopeMonthCell *cells = palloc(sizeof(*cells) * r->nmonths);
		bool		ok = true;

		sift_scope_bytes_read(&old->l2, sift_scope_l2_month_dir_off(r), (uint64) r->nmonths * sizeof(*cells), cells);
		for (uint32 j = 0; j < r->nmonths && ok; j++)
		{
			SiftScopeCubeAcc mc;

			ok = sift_scope_bytes_fit(&old->l2, cbase + cells[j].cube_off, cells[j].cube_len) &&
				sift_scube_read_ext(old, &old->l2, cbase + cells[j].cube_off, cells[j].cube_len, SIFT_SCOPE_NEED_ALL, &mc);
			if (ok)
			{
				sift_smonth_merge_cube(&l2->months, l2->shape, cells[j].month_id, &mc, NULL);
				sift_scube_free(&mc);
			}
		}
		pfree(cells);
		if (!ok)
			return false;
	}
	if (l2->has_time && old->dayblocks.len > 0)
		sift_scope_dayblocks_unpack_key(old, ord, &l2->days);
	if (l2->dual_excl && old->excl.len > 0)
		sift_scope_excl_merge_key(old, ord, l2->shape, &l2->excl);
	return true;
}

void
sift_scube_set_time(SiftScopeCubeAcc *dst, int64 time_min, int64 time_max,
					uint64 time_nn, uint64 time_min_cnt, uint64 time_max_cnt)
{
	dst->has_time = true;
	dst->time_min = time_min;
	dst->time_max = time_max;
	dst->time_nn = time_nn;
	dst->time_min_cnt = time_min_cnt;
	dst->time_max_cnt = time_max_cnt;
}

static void
apply_cube_meas_repair(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, uint32 nmeas,
					   const SiftScopeSubLoss *loss, bool fix_time)
{
	for (uint32 m = 0; m < nmeas; m++)
	{
		if (sift_mm_test(loss->float_leaves, m))
			dst->leaf[m].sum_f = src->leaf[m].sum_f;
		if (sift_mm_test(loss->leaves, m) && src->row_count > src->leaf[m].nnull)
		{
			dst->leaf[m].min = src->leaf[m].min;
			dst->leaf[m].max = src->leaf[m].max;
			dst->leaf[m].min_cnt = src->leaf[m].min_cnt;
			dst->leaf[m].max_cnt = src->leaf[m].max_cnt;
		}
	}
	if (fix_time && src->has_time)
		sift_scube_set_time(dst, src->time_min, src->time_max, src->time_nn, src->time_min_cnt, src->time_max_cnt);
}

static void
apply_month_table_repair(SiftScopeMonthTable *dst, const SiftScopeMonthTable *src, uint32 nmeas,
						 const SiftScopeSubLoss *loss, bool fix_time)
{
	for (uint32 i = 0; i < dst->n; i++)
	{
		const SiftScopeCubeAcc *rm = sift_smonth_find(src, dst->e[i].month_id);

		if (rm != NULL)
			apply_cube_meas_repair(&dst->e[i].cube, rm, nmeas, loss, fix_time);
	}
}

static void
apply_day_table_repair(SiftScopeDayTable *dst, const SiftScopeDayTable *src, SiftScopeShape l1_sh,
					   const SiftScopeSubLoss *loss, bool fix_time)
{
	for (uint32 i = 0; i < dst->n; i++)
		for (uint32 j = 0; j < src->n; j++)
			if (src->e[j].day_id == dst->e[i].day_id)
			{
				SiftScopeLeafAgg *dl = dst->meas + (Size) dst->e[i].slot * dst->shape.nmeas;
				const SiftScopeLeafAgg *rl = src->meas + (Size) src->e[j].slot * l1_sh.nmeas;

				for (uint32 m = 0; m < dst->shape.nmeas; m++)
				{
					if (sift_mm_test(loss->float_leaves, m))
						dl[m].sum_f = rl[m].sum_f;
					if (sift_mm_test(loss->leaves, m) && src->e[j].row_count > rl[m].nnull)
					{
						dl[m].min = rl[m].min;
						dl[m].max = rl[m].max;
						dl[m].min_cnt = rl[m].min_cnt;
						dl[m].max_cnt = rl[m].max_cnt;
					}
				}
				if (fix_time && src->e[j].has_time)
				{
					dst->e[i].has_time = true;
					dst->e[i].time_min = src->e[j].time_min;
					dst->e[i].time_max = src->e[j].time_max;
					dst->e[i].time_nn = src->e[j].time_nn;
					dst->e[i].time_min_cnt = src->e[j].time_min_cnt;
					dst->e[i].time_max_cnt = src->e[j].time_max_cnt;
				}
				break;
			}
}

bool
sift_scope_repair_l2_from_l1(const SiftScopeMeta *old, const SiftKeyPlan *p, const SiftKeyNodeRec *patched,
							 SiftKeySubState *l2, const SiftScopeSubLoss *loss_all, bool time_all,
							 const SiftScopeSubLoss *loss_mo, bool time_mo,
							 const SiftScopeSubLoss *loss_day, bool time_day,
							 const SiftScopeSubLoss *loss_ex, bool time_ex)
{
	const SiftScopeSubLoss leaf_loss = {.leaves = loss_all->leaves, .float_leaves = loss_all->float_leaves};
	const bool	need_all = sift_sub_loss_any_leaf(&leaf_loss) || time_all;
	const bool	need_mo = sift_sub_loss_any_leaf(loss_mo) || time_mo;
	const bool	need_day = sift_sub_loss_any_leaf(loss_day) || time_day;
	const bool	need_ex = l2->excl != NULL && (sift_sub_loss_any_leaf(loss_ex) || time_ex);
	SiftScopeCubeAcc r_all;
	SiftScopeMonthTable r_mo;
	SiftScopeDayTable r_day;
	SiftKeySubState r_ex;
	SiftMeasMask seen_all = SIFT_MM_ZERO;
	bool		ok = true;

	if (!need_all && !need_mo && !need_day && !need_ex)
		return true;
	sift_scube_init(&r_all, l2->l1_sh);
	sift_smonth_init(&r_mo);
	sift_sday_init(&r_day);
	sift_scope_sub_state_init(&r_ex, l2->l1_sh, l2->has_time, l2->dual_excl, l2->null_filt);

	for (uint32 i = 0; i < p->old->l1_count && ok; i++)
	{
		SiftScopeCubeAcc n_all = {0};
		SiftScopeMonthTable n_mo = {0};
		SiftScopeDayTable n_day = {0};
		SiftKeySubState n_ex;

		if (p->dirty_node[i])
			continue;
		sift_scope_sub_state_init(&n_ex, l2->l1_sh, l2->has_time, l2->dual_excl, l2->null_filt);
		if (patched != NULL && patched[i].block != NULL)
		{
			const SiftScopeL1Node *nd = &patched[i].node;
			const char *blk = patched[i].block;

			ok = sift_scube_read(blk + nd->all_cube_off, nd->all_cube_len, &n_all);
			if (ok)
				project_cube_to_shape(&n_all, l2->l1_sh);
			if (ok && nd->nmonths > 0)
				ok = load_node_months(blk, 0, nd->month_dir_off, nd->nmonths, l2->l1_sh, &n_mo);
			if (ok && nd->day_len > 0)
				ok = sift_l1_days_read(blk + nd->day_off, nd->day_len, &n_day);
			if (ok && (nd->flags & SIFT_L1_MONTHS_FROM_DAYS) && n_day.n > 0)
				sift_smonth_from_days(&n_mo, l2->l1_sh, &n_day);
			if (ok && l2->dual_excl && nd->excl_len > 0)
			{
				sift_scope_sub_state_ensure_excl(&n_ex);
				ok = sift_l1_excl_read(blk + nd->excl_off, nd->excl_len,
									   &n_ex.excl->all, &n_ex.excl->months, &n_ex.excl->days);
				if (ok && !sift_scope_shape_equal(&n_ex.excl->all.shape, &l2->l1_sh))
				{
					project_cube_to_shape(&n_ex.excl->all, l2->l1_sh);
					for (uint32 j = 0; j < n_ex.excl->months.n; j++)
						project_cube_to_shape(&n_ex.excl->months.e[j].cube, l2->l1_sh);
				}
			}
		}
		else
		{
			const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});

			ok = sift_scope_load_l1_node_state(old, nd, l2->l1_sh, l2->dual_excl, &n_all, &n_mo, &n_day, &n_ex);
		}
		if (ok)
		{
			if (need_all)
			{
				sift_scope_fold_repair(&r_all, &n_all, &l2->all, &leaf_loss, &seen_all);
				if (time_all && n_all.has_time)
					sift_time_merge(&r_all.has_time, &r_all.time_min, &r_all.time_max,
									&r_all.time_nn, &r_all.time_min_cnt, &r_all.time_max_cnt,
									true, n_all.time_min, n_all.time_max,
									n_all.time_nn, n_all.time_min_cnt, n_all.time_max_cnt);
			}
			if (need_mo)
				sift_smonth_merge(&r_mo, l2->l1_sh, &n_mo, NULL);
			if (need_day)
				sift_sday_merge(&r_day, l2->l1_sh, &n_day, NULL);
			if (need_ex && n_ex.excl != NULL)
			{
				sift_scope_sub_state_ensure_excl(&r_ex);
				sift_scube_merge(&r_ex.excl->all, &n_ex.excl->all, NULL);
				sift_smonth_merge(&r_ex.excl->months, l2->l1_sh, &n_ex.excl->months, NULL);
				sift_sday_merge(&r_ex.excl->days, l2->l1_sh, &n_ex.excl->days, NULL);
			}
		}
		sift_scube_free(&n_all);
		sift_smonth_free(&n_mo);
		sift_sday_free(&n_day);
		sift_scope_sub_state_free(&n_ex);
	}
	if (ok)
	{
		if (need_all)
		{
			sift_scope_apply_repair(&l2->all, &r_all, &leaf_loss, seen_all);
			if (time_all)
			{
				l2->all.has_time = r_all.has_time;
				l2->all.time_min = r_all.time_min;
				l2->all.time_max = r_all.time_max;
				l2->all.time_nn = r_all.time_nn;
				l2->all.time_min_cnt = r_all.time_min_cnt;
				l2->all.time_max_cnt = r_all.time_max_cnt;
			}
		}
		if (need_mo)
			apply_month_table_repair(&l2->months, &r_mo, l2->shape.nmeas, loss_mo, time_mo);
		if (need_day)
			apply_day_table_repair(&l2->days, &r_day, l2->l1_sh, loss_day, time_day);
		if (need_ex && r_ex.excl != NULL)
		{
			apply_cube_meas_repair(&l2->excl->all, &r_ex.excl->all, l2->shape.nmeas, loss_ex, time_ex);
			apply_month_table_repair(&l2->excl->months, &r_ex.excl->months, l2->shape.nmeas, loss_ex, time_ex);
			apply_day_table_repair(&l2->excl->days, &r_ex.excl->days, l2->l1_sh, loss_ex, time_ex);
		}
	}
	sift_scube_free(&r_all);
	sift_smonth_free(&r_mo);
	sift_sday_free(&r_day);
	sift_scope_sub_state_free(&r_ex);
	return ok;
}

static void
cold_ensure_kept(SiftScopeShape shape, bool has_time,
				 SiftScopeCubeAcc **all, SiftScopeMonthTable **months, SiftScopeDayTable **days)
{
	if (*all != NULL)
		return;
	*all = palloc(sizeof(SiftScopeCubeAcc));
	sift_scube_init(*all, shape);
	if (has_time)
	{
		*months = palloc(sizeof(SiftScopeMonthTable));
		sift_smonth_init(*months);
		*days = palloc(sizeof(SiftScopeDayTable));
		sift_sday_init(*days);
	}
}

static void
cold_ensure_excl(SiftKeyExcl **ex, SiftScopeShape shape)
{
	if (*ex != NULL)
		return;
	*ex = palloc0(sizeof(SiftKeyExcl));
	sift_scube_init(&(*ex)->all, shape);
	sift_smonth_init(&(*ex)->months);
	sift_sday_init(&(*ex)->days);
}

bool
sift_scope_fold_node_days(const SiftScopeMeta *m, const SiftScopeL1Node *nd, bool excl, SiftScopeDayTable *days)
{
	const uint32 len = excl ? nd->excl_len : nd->day_len;
	const uint32 off = excl ? nd->excl_off : nd->day_off;
	const uint32 base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
	char	   *owned = NULL;
	const char *bytes;
	bool		ok;

	if (len == 0)
		return true;
	bytes = sift_scope_bytes_view(&m->l1, sift_scope_l1_base(m, nd) + (off - base), len, &owned);
	ok = excl ? sift_l1_excl_fold(bytes, len, NULL, NULL, days) : sift_l1_days_read(bytes, len, days);
	if (owned != NULL)
		pfree(owned);
	return ok;
}

/* Fold kept (cold) L1 nodes for partition-local refresh (full cubes when shape has no dims, else day cubes only). */
bool
sift_pcontrib_fold_cold_l1(const SiftScopeMeta *old, const SiftScopeL2Root *r,
						   const uint64 *dirty_parts, uint32 ndirty_parts,
						   SiftScopeShape shape, bool fold_cubes, bool fold_days, bool dual,
						   SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
						   SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl)
{
	const bool	has_time = old->hdr.time_leaf >= 0;

	for (uint32 i = 0; i < r->l1_count; i++)
	{
		SiftScopeL1Node nb;
		const SiftScopeL1Node *nd = sift_scope_node_at(old, r->l1_first + i, &nb);
		const uint64 pid = sift_scope_node_part_id(old, nd);

		if (pid == 0 || sift_u64_in_sorted(dirty_parts, ndirty_parts, pid))
			continue;
		cold_ensure_kept(shape, has_time, kept_all, kept_months, kept_days);
		if (fold_cubes)
		{
			SiftScopeCubeAcc na;
			SiftScopeMonthTable nm;
			SiftScopeDayTable ndays;
			SiftKeySubState nex = {.shape = shape};

			if (!sift_scope_load_l1_node_state(old, nd, shape, dual, &na, &nm, &ndays, &nex))
				return false;
			sift_scube_merge(*kept_all, &na, NULL);
			sift_scube_free(&na);
			if (*kept_months != NULL)
				sift_smonth_merge(*kept_months, shape, &nm, NULL);
			sift_smonth_free(&nm);
			if (*kept_days != NULL)
				sift_sday_merge(*kept_days, shape, &ndays, NULL);
			sift_sday_free(&ndays);
			if (dual && nex.excl != NULL)
			{
				cold_ensure_excl(kept_excl, shape);
				sift_scube_merge(&(*kept_excl)->all, &nex.excl->all, NULL);
				sift_smonth_merge(&(*kept_excl)->months, shape, &nex.excl->months, NULL);
				sift_sday_merge(&(*kept_excl)->days, shape, &nex.excl->days, NULL);
				sift_scope_sub_state_free(&nex);
			}
		}
		else if (fold_days)
		{
			if (*kept_days != NULL && !sift_scope_fold_node_days(old, nd, false, *kept_days))
				return false;
			if (dual && nd->excl_len > 0 && kept_excl != NULL)
			{
				cold_ensure_excl(kept_excl, shape);
				if (!sift_scope_fold_node_days(old, nd, true, &(*kept_excl)->days))
					return false;
			}
		}
	}
	return true;
}
