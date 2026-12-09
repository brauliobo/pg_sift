/* check-memory: allow-allocs the arrays hold memberships of the edited scope members */
#include "core/host.h"

#include "col/f2/cube/int.h"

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
note_pair_changes(const SiftScopeMeta *old, const SiftScopePairMap *pm, int64 member, Noted *c)
{
	int64		local[16];
	int64	   *keys = local;
	const uint32 *ords;
	uint32		nold = sift_scope_member_keys(old, member, local, lengthof(local));
	uint32		nnew = 0;
	uint32		i = 0, j = 0;

	if (nold > lengthof(local))
	{
		keys = palloc(nold * sizeof(int64));
		(void) sift_scope_member_keys(old, member, keys, nold);
	}
	(void) sift_spm_slice(pm, member, &ords, &nnew);
	while (i < nold || j < nnew)
	{
		int64		now = j < nnew ? sift_spm_key_of(pm, ords[j]) : 0;

		if (i == nold || (j < nnew && now < keys[i]))
		{
			note(c, now, member);
			j++;
		}
		else if (j == nnew || keys[i] < now)
			note(c, keys[i++], member);
		else
		{
			if (old->hdr.flags & SIFT_SMETA_MULTISET)
				note(c, now, member);
			i++;
			j++;
		}
	}
	if (keys != local)
		pfree(keys);
}

static uint32
first_member(const int64 *members, uint32 n, int64 member)
{
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (members[mid] < member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

uint32
sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out)
{
	int64	   *sorted = palloc(sizeof(int64) * Max(nm, 1));
	Noted		c = {palloc(sizeof(SiftScopeMemberKey) * 64), 0, 64};
	SiftScopeDirty *dd;
	int64	   *mem;
	uint32		nd = 0;

	memcpy(sorted, members, sizeof(int64) * nm);
	qsort(sorted, nm, sizeof(int64), sift_cmp_i64);
	if (old->member_keys.len > 0)
		for (uint32 i = 0; i < nm; i++)
			note_pair_changes(old, pm, sorted[i], &c);
	else
	{
		for (uint32 k = 0; k < old->hdr.nkeys; k++)
		{
			const SiftScopeL2Root *root = sift_scope_root_at(old, k, &(SiftScopeL2Root) {0});

			for (uint32 v = 0; v < root->l1_count; v++)
			{
				const SiftScopeL1Node *nd1 = sift_scope_node_at(old, root->l1_first + v, &(SiftScopeL1Node) {0});

				for (uint32 j = first_member(sorted, nm, nd1->member_lo); j < nm && sorted[j] <= nd1->member_hi; j++)
					if (sift_scope_node_has_member(old, nd1, sorted[j]))
						note(&c, root->scope_key, sorted[j]);
			}
		}
		for (uint32 i = 0; i < nm; i++)
		{
			const uint32 *ords;
			uint32		n;

			if (sift_spm_slice(pm, sorted[i], &ords, &n))
				for (uint32 q = 0; q < n; q++)
					note(&c, sift_spm_key_of(pm, ords[q]), sorted[i]);
		}
	}
	qsort(c.v, c.n, sizeof(SiftScopeMemberKey), noted_order);
	dd = palloc(Max(c.n, 1) * sizeof(SiftScopeDirty));
	mem = palloc(Max(c.n, 1) * sizeof(int64));
	for (uint32 i = 0, u = 0; i < c.n; i++)
	{
		if (i > 0 && noted_order(&c.v[i - 1], &c.v[i]) == 0)
			continue;
		mem[u] = c.v[i].member;
		if (nd == 0 || dd[nd - 1].key != c.v[i].key)
			dd[nd++] = (SiftScopeDirty) {.key = c.v[i].key,.members = &mem[u],.nmembers = 0};
		dd[nd - 1].nmembers++;
		u++;
	}
	pfree(c.v);
	pfree(sorted);
	*out = dd;
	return nd;
}

static void
merge_bounds(const SiftScopeCubeAcc *shape, uint32 m, int64 *lo, int64 *hi, int64 a, int64 b, bool have)
{
	if (!have || sift_scube_measure_cmp(shape, m, a, *lo) < 0)
		*lo = a;
	if (!have || sift_scube_measure_cmp(shape, m, b, *hi) > 0)
		*hi = b;
}

static SiftScopeDim *
repair_dim(SiftScopeCubeAcc *cube, uint32 d)
{
	return d < cube->shape.ndims ? &cube->dim[d] : &cube->rollup[d - cube->shape.ndims];
}

static void
fold_repair(SiftScopeCubeAcc *repair, SiftScopeCubeAcc *src, SiftScopeCubeAcc *all,
			const SiftScopeSubLoss *loss, uint32 *seen)
{
	for (uint32 m = 0; m < all->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *leaf = &repair->leaf[m];

		if ((loss->leaves >> m & 1) && src->row_count > src->leaf[m].nnull && !(src->leaf[m].zflags & SIFT_SLA_SKIP))
		{
			merge_bounds(all, m, &leaf->min, &leaf->max, src->leaf[m].min, src->leaf[m].max, *seen >> m & 1);
			*seen |= UINT32_C(1) << m;
		}
		if ((loss->float_leaves >> m & 1) && !(src->leaf[m].zflags & SIFT_SLA_SKIP))
			leaf->sum_f += src->leaf[m].sum_f;
	}
	for (uint32 d = 0; (loss->groups | loss->float_groups) != 0 && d < (uint32) all->shape.ndims + all->shape.nrollups; d++)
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
				if ((loss->groups >> m & 1) && sm[m].nn > 0)
				{
					merge_bounds(all, m, &de[m].min, &de[m].max, se[m].min, se[m].max, dm[m].nn > 0);
					dm[m].nn = 1;
				}
				if (loss->float_groups >> m & 1)
					dm[m].sum_f += sm[m].sum_f;
			}
		}
	}
	for (uint32 d = 0; d < all->shape.ndsets; d++)
		if ((loss->dsets >> d & 1) && src->dset[d] != NULL)
		{
			uint32		n;
			const uint32 *ids = sift_scube_dset_ids(src, d, &n);

			if (src->dset[d]->overflow)
				sift_scube_dset_append(repair, d, NULL, 1);
			else
				sift_scube_dset_append(repair, d, ids, n);
		}
}

static void
apply_repair(SiftScopeCubeAcc *all, SiftScopeCubeAcc *repair, const SiftScopeSubLoss *loss, uint32 seen)
{
	for (uint32 m = 0; m < all->shape.nmeas; m++)
	{
		if (loss->float_leaves >> m & 1)
			all->leaf[m].sum_f = repair->leaf[m].sum_f;
		if (seen >> m & 1)
		{
			all->leaf[m].min = repair->leaf[m].min;
			all->leaf[m].max = repair->leaf[m].max;
		}
	}
	for (uint32 d = 0; (loss->groups | loss->float_groups) != 0 && d < (uint32) all->shape.ndims + all->shape.nrollups; d++)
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
					if (loss->groups >> m & 1)
						de[m] = se[m];
					if (loss->float_groups >> m & 1)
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

static bool
repair_slices(const SiftScopeMeta *old, const SiftKeyPlan *p, SiftScopeCubeAcc *all, const SiftScopeSubLoss *loss)
{
	const bool	needs_slices = (loss->groups | loss->dsets | loss->float_groups) != 0;
	SiftScopeCubeAcc repair;
	uint32		seen = 0;
	bool		exact = true;

	sift_scube_init(&repair, all->shape);
	for (uint32 i = 0; i < p->old->l1_count && exact; i++)
	{
		const SiftScopeL1Node *node;
		SiftScopeCubeAcc cube;

		if (p->dirty_node[i])
			continue;
		node = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		if (!needs_slices)
		{
			exact = sift_scope_node_cube(old, node, SIFT_SCOPE_NO_MONTH, &cube);
			if (exact)
			{
				fold_repair(&repair, &cube, all, loss, &seen);
				sift_scube_free(&cube);
			}
		}
		else
		{
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			sift_scope_node_refs(old, node, refs);
			for (uint32 j = 0; j < node->nrefs && exact; j++)
			{
				exact = SIFT_SCOPE_REF_SLICED(refs[j].slice_id) && sift_scope_slice_cube(old, refs[j].slice_id, &cube);
				if (exact)
				{
					fold_repair(&repair, &cube, all, loss, &seen);
					sift_scube_free(&cube);
				}
			}
		}
	}
	if (exact)
		apply_repair(all, &repair, loss, seen);
	sift_scube_free(&repair);
	return exact;
}

bool
sift_scope_subtract_slices(const SiftScopeMeta *old, SiftKeyPlan *p)
{
	SiftScopeCubeAcc all;
	SiftScopeSubLoss loss = {0};
	bool		exact = old->hdr.time_leaf < 0 && !(old->hdr.flags & SIFT_SMETA_DUAL_EXCL);

	if (!exact || !sift_scope_key_cube(old, p->old, SIFT_SCOPE_NO_MONTH, &all))
		return false;
	for (uint32 i = 0; i < p->old->l1_count && exact; i++)
	{
		const SiftScopeL1Node *node;
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		if (!p->dirty_node[i])
			continue;
		node = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		sift_scope_node_refs(old, node, refs);
		for (uint32 j = 0; j < node->nrefs && exact; j++)
		{
			SiftScopeCubeAcc slice;

			exact = SIFT_SCOPE_REF_SLICED(refs[j].slice_id) && sift_scope_slice_cube(old, refs[j].slice_id, &slice);
			if (exact)
			{
				(void) sift_scube_sub_tracked(&all, &slice, UINT32_MAX, &loss);
				sift_scube_free(&slice);
			}
		}
	}
	if (exact && (loss.leaves | loss.groups | loss.dsets | loss.float_leaves | loss.float_groups) != 0)
		exact = repair_slices(old, p, &all, &loss);
	if (exact)
	{
		p->kept_cube = palloc(sizeof(*p->kept_cube));
		*p->kept_cube = all;
	}
	else
		sift_scube_free(&all);
	return exact;
}
