/*
 * col/f2/cube/evict.c - keeps the accumulators of a summary build within its memory budget: drops the level-2 month/day accumulators, which the
 * level-1 nodes hold already, and flushes the largest open level-1 nodes with 3/4 hysteresis so small keys do not thrash.
 */
/* check-memory: allow-allocs the arrays follow the keys of the pair map and the month cubes of one build, which the budget bounds */
#include "core/host.h"

#include "col/f2/cube/build_int.h"

/* The rings and the month map of a key: what the allocator holds for them, grown with the key's rows */
static Size
ring_bytes(const SiftScopeBuild *b, const KeyAcc *k)
{
	Size		n = (Size) b->nrings * sizeof(SiftTopKHeap);

	for (uint32 q = 0; q < b->nrings; q++)
		n += (Size) k->ring[q].cap * sizeof(SiftScopeNewest);
	n += (Size) k->mmap.cap * sizeof(SiftMonthMapEntry) + (Size) k->mmap.ht_cap * sizeof(*k->mmap.ht);
	for (uint32 i = 0; i < k->mmap.n; i++)
		n += (Size) k->mmap.e[i].cap * sizeof(uint32);
	return n;
}

static Size
excl_base_bytes(const KeyExclAcc *e)
{
	if (e == NULL)
		return 0;
	return sizeof(*e) - sizeof(e->all) + sift_scube_bytes(&e->all);
}

static Size
excl_l2m_bytes(const KeyExclAcc *e)
{
	if (e == NULL)
		return 0;
	return sift_smonth_bytes(&e->months) + sift_sday_bytes(&e->days);
}

static Size
excl_acc_bytes(const KeyExclAcc *e)
{
	return excl_base_bytes(e) + excl_l2m_bytes(e);
}

/* Brings the bytes the build counts for a key, the heaps of open nodes and the list of keys with month cubes in memory up to what the key holds now */
void
sift_sbld_account(SiftScopeBuild *b, KeyAcc *k)
{
	Size		base = sizeof(*k) + ring_bytes(b, k) + sift_scube_bytes(&k->l2_all) - sizeof(k->l2_all) + excl_base_bytes(k->excl),
				open = (sift_scube_bytes(&k->l1_all) - sizeof(k->l1_all)) + sift_smonth_bytes(&k->l1_months) + sift_sday_bytes(&k->l1_days) +
					(Size) k->l1_rows.maxlen + (Size) k->capmembers * sizeof(int64) + excl_acc_bytes(k->l1_excl),
				l2m = sift_smonth_bytes(&k->l2_months) + sift_sday_bytes(&k->l2_days) + excl_l2m_bytes(k->excl);

	b->live = b->live + base + open + l2m - k->est_base - k->est_open - k->est_l2m;
	b->open_live = b->open_live + open - k->est_open;
	b->l2m_live = b->l2m_live + l2m - k->est_l2m;
	k->est_base = base;
	k->est_open = open;
	k->est_l2m = l2m;
	b->open_size[k->ord] = open;
	if (k->nrefs >= SIFT_SCOPE_L1_MIN)
	{
		sift_mheap_remove(&b->open_small, k->ord);
		sift_mheap_set(&b->open, k->ord);
	}
	else if (k->nrefs > 0)
	{
		sift_mheap_remove(&b->open, k->ord);
		sift_mheap_set(&b->open_small, k->ord);
	}
	else
	{
		sift_mheap_remove(&b->open, k->ord);
		sift_mheap_remove(&b->open_small, k->ord);
	}
	b->l2m_size[k->ord] = l2m;
	if (k->l2_months.n > 0 || k->l2_days.n > 0 ||
		(k->excl != NULL && (k->excl->months.n > 0 || k->excl->days.n > 0)))
		sift_mheap_set(&b->l2m_heap, k->ord);
	else
		sift_mheap_remove(&b->l2m_heap, k->ord);
}

/* ---------------------------------------------------------------------------
 * 1b. Eviction and level-2 drops
 * ------------------------------------------------------------------------- */

/* The month and day cubes of level 2 of a key leave memory: they are the sums of its level-1 nodes, which the end reads again (build_end.c) */
static void
drop_l2(SiftScopeBuild *b, KeyAcc *k)
{
	b->stats.l2_spills++;
	b->stats.l2_spill_bytes += k->est_l2m;
	k->l2_from_l1 = true;
	sift_smonth_free(&k->l2_months);
	sift_sday_free(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_free(&k->excl->months);
		sift_sday_free(&k->excl->days);
	}
	sift_sbld_account(b, k);
}

static void
drop_l2_down_to(SiftScopeBuild *b, Size target)
{
	while (b->l2m_live > target)
	{
		uint32		ord = sift_mheap_top(&b->l2m_heap);

		if (ord == UINT32_MAX)
			break;
		CHECK_FOR_INTERRUPTS();
		drop_l2(b, b->acc[ord]);
	}
}

/* What open nodes may hold: the budget less the state of the keys that stays, at most 3/4 and at least 1/4 of it */
static Size
evict_room(const SiftScopeBuild *b)
{
	const Size	base = b->live - b->open_live - b->l2m_live;

	return Min((b->budget * 3) / 4, Max(b->budget > base ? b->budget - base : 0, b->budget / 4));
}

/* The level-2 month/day tables keep what the open nodes leave of the room, down to 3/4 of it when they outgrow it */
static void
fit_l2(SiftScopeBuild *b, Size room)
{
	const Size	left = room > b->open_live ? room - b->open_live : 0;

	if (b->l2m_live > left)
		drop_l2_down_to(b, (left * 3) / 4);
}

/*
 * Keeps open L1 nodes and L2 month/day accumulators within the room the base state of the keys leaves. The open nodes come first: the L2 tables
 * are the sums of the nodes already written, so dropping them writes nothing; then the largest open nodes are flushed, immature open_small ones last.
 */
void
sift_sbld_evict_if_over(SiftScopeBuild *b)
{
	Size		room = evict_room(b);

	fit_l2(b, room);
	while (b->open_live > room)
	{
		uint32		ord = sift_mheap_top(&b->open);

		CHECK_FOR_INTERRUPTS();
		if (ord == UINT32_MAX)
			ord = sift_mheap_top(&b->open_small);
		if (ord == UINT32_MAX)
			break;
		sift_sbld_flush_l1(b, b->acc[ord], true);
		sift_sbld_account(b, b->acc[ord]);
		b->stats.evictions++;
		room = evict_room(b);
		fit_l2(b, room);
	}
	b->stats.peak_live = Max(b->stats.peak_live, b->live);
}

/* ---------------------------------------------------------------------------
 * 1c. Compact open-L1 row buffer (defers per-month/per-day struct blowup)
 * ------------------------------------------------------------------------- */

#define SIFT_L1_ROWBUF_FOLD			(256 * 1024)
#define SIFT_L1_ROWBUF_FOLD_SMALL	(512 * 1024)
#define SIFT_L1_ROWBUF_KEEP			(64 * 1024)

void
sift_sbld_l1_materialize(SiftScopeBuild *b, KeyAcc *k)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	const bool	rdm = ht && sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0;
	WireCur		c;
	int64		ts = 0;
	int64		dim_v[SIFT_SCOPE_DIMS_CAP];
	int64		meas_v[SIFT_SCOPE_MEAS_CAP];
	uint32		dset_v[SIFT_SCOPE_DSETS_CAP];
	int64		mem_ovf = (int64) UINT32_MAX + 1;
	int64		zero_v = 0;
	uint8		one_null = 1;

	if (k->l1_rows.len == 0)
		return;
	wire_cur(&c, k->l1_rows.data, (uint64) k->l1_rows.len);
	while (c.p < c.end && !c.bad)
	{
		uint32		hdr[3];
		uint16		dim_mask,
					hdr_flags;
		SiftScopeRows sr = {0};
		bool		has_t;

		wire_get_bytes(&c, hdr, sizeof(hdr));
		dim_mask = (uint16) (hdr[2] & 0xFFFFU);
		hdr_flags = (uint16) (hdr[2] >> 16);
		has_t = (hdr_flags & 1) != 0;
		if (has_t)
		{
			wire_get_bytes(&c, &ts, sizeof(ts));
			sr.time = &ts;
		}
		for (uint32 d = 0; d < sh.ndims; d++)
			if (dim_mask & (1U << d))
			{
				dim_v[d] = wire_unzig(wire_get_var(&c));
				sr.dim[d] = &dim_v[d];
			}
		for (uint32 m = 0; m < sh.nmeas; m++)
		{
			if (hdr[1] & (UINT32_C(1) << m))
				continue;
			if (hdr[0] & (UINT32_C(1) << m))
			{
				wire_get_bytes(&c, &meas_v[m], sizeof(int64));
				sr.meas[m] = &meas_v[m];
			}
			else
			{
				sr.meas[m] = &zero_v;
				sr.meas_null[m] = &one_null;
			}
		}
		sr.dset_ovf_mask = 0;
		for (uint32 d = 0; d < sh.ndsets; d++)
			if (hdr_flags & (1U << (1 + d)))
			{
				dset_v[d] = (uint32) wire_get_var(&c);
				sr.dset[d] = &dset_v[d];
			}
			else if (d == 0 && (hdr_flags & (1U << 5)))
				sr.member = &mem_ovf;
			else if (d > 0 && (hdr_flags & (1U << (5 + d))))
				sr.dset_ovf_mask |= (uint8) (1U << d);
		SIFT_INVARIANT(!c.bad, "scope build: truncated L1 row buffer");
		sr.n = 1;
		sift_scube_add_row(&k->l1_all, &sr, 0, NULL, b->spec.bin_cut);
		if (ht && has_t)
		{
			if (!rdm || !sift_day_time_ok(ts))
				sift_smonth_add_rows(&k->l1_months, sh, &sr, NULL, 1, NULL, b->spec.bin_cut);
			sift_sday_add_rows(&k->l1_days, sh, &sr, NULL, 1, NULL, b->spec.bin_cut);
		}
	}
	if (k->l1_rows.maxlen > SIFT_L1_ROWBUF_KEEP)
	{
		pfree(k->l1_rows.data);
		memset(&k->l1_rows, 0, sizeof(k->l1_rows));
	}
	else
		k->l1_rows.len = 0;
}

void
sift_sbld_l1_push_rows(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
					   const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	uint32		skip_mask = 0;
	uint16		dim_mask = 0;

	if (k->l1_rows.data == NULL)
		initStringInfo(&k->l1_rows);
	for (uint32 m = 0; m < sh.nmeas; m++)
	{
		if (rows->meas[m] == NULL)
			skip_mask |= UINT32_C(1) << m;
		else if (rows->meas_null[m] != NULL)
			for (uint32 ri = 0; ri < nsel; ri++)
				if (rows->meas_null[m][sel[ri]] == SIFT_MEAS_ASIDE)
				{
					skip_mask |= UINT32_C(1) << m;
					break;
				}
	}
	for (uint32 d = 0; d < sh.ndims; d++)
		if (rows->dim[d] != NULL)
			dim_mask |= (uint16) (1U << d);
	for (uint32 ri = 0; ri < nsel; ri++)
	{
		const uint32 r = sel[ri];
		const bool	has_t = rows->time != NULL && (rows->time_null == NULL || !rows->time_null[r]);
		uint32		valid_mask = 0;
		uint16		dset_flags = 0;
		uint32		dset_val[SIFT_SCOPE_DSETS_CAP];
		uint32		hdr[3];

		for (uint32 m = 0; m < sh.nmeas; m++)
			if (!(skip_mask & (UINT32_C(1) << m)) && rows->meas[m] != NULL && (rows->meas_null[m] == NULL || !rows->meas_null[m][r]))
				valid_mask |= UINT32_C(1) << m;
		for (uint32 d = 0; d < sh.ndsets; d++)
		{
			if (rows->dset[d] != NULL && (rows->dset_null[d] == NULL || !rows->dset_null[d][r]))
			{
				dset_flags |= (uint16) (1U << (1 + d));
				dset_val[d] = rows->dset[d][r];
			}
			else if (d == 0 && rows->dset[0] == NULL && rows->member != NULL && (rows->member_null == NULL || !rows->member_null[r]))
			{
				if ((uint64) rows->member[r] <= UINT32_MAX)
				{
					dset_flags |= (uint16) (1U << 1);
					dset_val[0] = (uint32) rows->member[r];
				}
				else
					dset_flags |= (uint16) (1U << 5);
			}
			else if (d == 1 && rows->dset[1] == NULL && rows->dset_filter_meas_p1 > 0 &&
					 rows->member != NULL && (rows->member_null == NULL || !rows->member_null[r]))
			{
				const uint32 fm = (uint32) (rows->dset_filter_meas_p1 - 1);

				if (fm < sh.nmeas && !(skip_mask & (UINT32_C(1) << fm)) && (valid_mask & (UINT32_C(1) << fm)))
				{
					if ((uint64) rows->member[r] <= UINT32_MAX)
					{
						dset_flags |= (uint16) (1U << 2);
						dset_val[1] = (uint32) rows->member[r];
					}
					else
						dset_flags |= (uint16) (1U << 6);
				}
			}
		}
		hdr[0] = valid_mask;
		hdr[1] = skip_mask;
		hdr[2] = (uint32) dim_mask | (((uint32) ((has_t ? 1U : 0U) | dset_flags)) << 16);
		appendBinaryStringInfo(&k->l1_rows, (const char *) hdr, sizeof(hdr));
		if (has_t)
		{
			int64		t = rows->time[r];

			appendBinaryStringInfo(&k->l1_rows, (const char *) &t, sizeof(t));
			if (ht)
				sift_mmap_add(&k->mmap, sift_scope_month_of(t), k->narrivals);
		}
		for (uint32 d = 0; d < sh.ndims; d++)
			if (dim_mask & (1U << d))
			{
				int64		v = rows->dim[d][r];

				if (map != NULL && map->map[d] != NULL && v >= 0)
				{
					SIFT_INVARIANT((uint64) v < map->nmap[d],
								   "scope cube: dictionary code %lld outside its part dictionary", (long long) v);
					v = map->map[d][v];
				}
				wire_put_var(&k->l1_rows, wire_zig(v));
			}
		for (uint32 m = 0; m < sh.nmeas; m++)
			if (valid_mask & (UINT32_C(1) << m))
				appendBinaryStringInfo(&k->l1_rows, (const char *) &rows->meas[m][r], sizeof(int64));
		for (uint32 d = 0; d < sh.ndsets; d++)
			if (dset_flags & (1U << (1 + d)))
				wire_put_var(&k->l1_rows, dset_val[d]);
	}
	if (k->l1_rows.len >= (k->nrefs + 1 < SIFT_SCOPE_L1_MIN ? SIFT_L1_ROWBUF_FOLD_SMALL : SIFT_L1_ROWBUF_FOLD))
		sift_sbld_l1_materialize(b, k);
}
