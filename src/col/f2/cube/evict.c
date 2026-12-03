/*
 * col/f2/cube/evict.c - keeps the accumulators of a summary build within its memory budget: flushes the largest open level-1 nodes and spills
 * the largest level-2 month/day accumulators (unconditionally LZ4-compressed) with 3/4 hysteresis so small keys do not thrash.
 */
/* check-memory: allow-allocs the arrays follow the keys of the pair map and the month cubes of one build, which the budget bounds */
#include "core/host.h"
#include "storage/fd.h"

#include "col/compress.h"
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
 * 1b. Eviction and spill
 * ------------------------------------------------------------------------- */

/* A spill in the spill file: this head, (month/day, length) for each cube, then raw or LZ4-compressed cubes */
typedef struct SpillHead
{
	SpillAt		prev;			/* the spill of the key before this one */
	uint32		nmonths;
	uint32		ndays;
	uint32		nexcl_months;
	uint32		nexcl_days;
	uint32		raw_bytes;
	uint32		comp_bytes;		/* 0: cubes stored uncompressed (raw_bytes on disk) */
} SpillHead;

/* The month and day cubes of level 2 of a key that went to the spill file come back into its tables, a spill at a time (they are merged, so the order does not matter) */
void
sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k)
{
	while (k->spill.file >= 0)
	{
		SpillHead	h;
		uint32	   *dir;
		char	   *cubes,
				   *cube_at;
		uint32		ntotal;

		SIFT_INVARIANT(BufFileSeek(b->spills, k->spill.file, k->spill.off, SEEK_SET) == 0, "scope summary: could not seek the spill file");
		BufFileReadExact(b->spills, &h, sizeof(h));
		ntotal = h.nmonths + h.ndays + h.nexcl_months + h.nexcl_days;
		dir = palloc(sizeof(uint32) * 2 * Max(ntotal, 1));
		cubes = cube_at = palloc(Max(h.raw_bytes, 1));
		BufFileReadExact(b->spills, dir, sizeof(uint32) * 2 * ntotal);
		if (h.comp_bytes > 0)
		{
			char	   *packed = palloc(h.comp_bytes);

			BufFileReadExact(b->spills, packed, h.comp_bytes);
			SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, h.comp_bytes, cubes, h.raw_bytes),
						   "scope summary: damaged LZ4 spill frame");
			pfree(packed);
		}
		else
			BufFileReadExact(b->spills, cubes, h.raw_bytes);
		for (uint32 i = 0; i < h.nmonths; i++)
		{
			SiftScopeCubeAcc cube;

			SIFT_INVARIANT(sift_scube_read(cube_at, dir[2 * i + 1], &cube), "scope summary: a damaged spilled month cube");
			sift_smonth_merge_cube(&k->l2_months, b->spec.shape, (int32) dir[2 * i], &cube, NULL);
			sift_scube_free(&cube);
			cube_at += dir[2 * i + 1];
		}
		for (uint32 i = 0; i < h.ndays; i++)
		{
			SiftScopeCubeAcc cube;
			uint32		idx = h.nmonths + i;

			SIFT_INVARIANT(sift_scube_read(cube_at, dir[2 * idx + 1], &cube), "scope summary: a damaged spilled day cube");
			sift_sday_merge_cube(&k->l2_days, b->spec.shape, (int32) dir[2 * idx], &cube, NULL);
			sift_scube_free(&cube);
			cube_at += dir[2 * idx + 1];
		}
		if (h.nexcl_months > 0 || h.nexcl_days > 0)
		{
			uint32		base_m = h.nmonths + h.ndays;
			uint32		base_d = base_m + h.nexcl_months;

			SIFT_INVARIANT(k->excl != NULL, "scope summary: spilled excl cubes without KeyExclAcc");
			for (uint32 i = 0; i < h.nexcl_months; i++)
			{
				SiftScopeCubeAcc cube;
				uint32		idx = base_m + i;

				SIFT_INVARIANT(sift_scube_read(cube_at, dir[2 * idx + 1], &cube), "scope summary: a damaged spilled excl month cube");
				sift_smonth_merge_cube(&k->excl->months, b->spec.shape, (int32) dir[2 * idx], &cube, NULL);
				sift_scube_free(&cube);
				cube_at += dir[2 * idx + 1];
			}
			for (uint32 i = 0; i < h.nexcl_days; i++)
			{
				SiftScopeCubeAcc cube;
				uint32		idx = base_d + i;

				SIFT_INVARIANT(sift_scube_read(cube_at, dir[2 * idx + 1], &cube), "scope summary: a damaged spilled excl day cube");
				sift_sday_merge_cube(&k->excl->days, b->spec.shape, (int32) dir[2 * idx], &cube, NULL);
				sift_scube_free(&cube);
				cube_at += dir[2 * idx + 1];
			}
		}
		k->spill = h.prev;
		pfree(dir);
		pfree(cubes);
	}
}

/* The month and day cubes of level 2 in memory written to the spill file (unconditionally LZ4-compressed when available) */
static void
spill_l2(SiftScopeBuild *b, KeyAcc *k)
{
	StringInfoData cubes;
	SpillHead	h = {
		.prev = k->spill,
		.nmonths = k->l2_months.n,
		.ndays = k->l2_days.n,
		.nexcl_months = k->excl != NULL ? k->excl->months.n : 0,
		.nexcl_days = k->excl != NULL ? k->excl->days.n : 0
	};
	uint32		ntotal = h.nmonths + h.ndays + h.nexcl_months + h.nexcl_days;
	uint32	   *dir;
	char	   *packed = NULL;
	const char *body;
	uint32		body_len;

	if (temp_file_limit == 0)
		return;

	sift_smonth_sort(&k->l2_months);
	sift_sday_sort(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_sort(&k->excl->months);
		sift_sday_sort(&k->excl->days);
	}
	initStringInfo(&cubes);
	dir = palloc(sizeof(uint32) * 2 * Max(ntotal, 1));
	for (uint32 i = 0; i < h.nmonths; i++)
	{
		uint32		from = cubes.len;

		sift_scube_write(&cubes, &k->l2_months.e[i].cube);
		dir[2 * i] = (uint32) k->l2_months.e[i].month_id;
		dir[2 * i + 1] = cubes.len - from;
	}
	for (uint32 i = 0; i < h.ndays; i++)
	{
		uint32		from = cubes.len;
		uint32		idx = h.nmonths + i;

		sift_sday_write_cube(&k->l2_days, i, &cubes);
		dir[2 * idx] = (uint32) k->l2_days.e[i].day_id;
		dir[2 * idx + 1] = cubes.len - from;
	}
	for (uint32 i = 0; i < h.nexcl_months; i++)
	{
		uint32		from = cubes.len;
		uint32		idx = h.nmonths + h.ndays + i;

		sift_scube_write(&cubes, &k->excl->months.e[i].cube);
		dir[2 * idx] = (uint32) k->excl->months.e[i].month_id;
		dir[2 * idx + 1] = cubes.len - from;
	}
	for (uint32 i = 0; i < h.nexcl_days; i++)
	{
		uint32		from = cubes.len;
		uint32		idx = h.nmonths + h.ndays + h.nexcl_months + i;

		sift_sday_write_cube(&k->excl->days, i, &cubes);
		dir[2 * idx] = (uint32) k->excl->days.e[i].day_id;
		dir[2 * idx + 1] = cubes.len - from;
	}
	h.raw_bytes = cubes.len;
	body = cubes.data;
	body_len = (uint32) cubes.len;
	if (cubes.len > 0 && sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, cubes.len);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, cubes.data, cubes.len, packed, cap);
		if (clen > 0 && clen < (Size) cubes.len)
		{
			h.comp_bytes = (uint32) clen;
			body = packed;
			body_len = (uint32) clen;
		}
	}
	if (b->spills == NULL)
		b->spills = BufFileCreateTemp(false);
	BufFileTell(b->spills, &k->spill.file, &k->spill.off);
	BufFileWrite(b->spills, &h, sizeof(h));
	BufFileWrite(b->spills, dir, sizeof(uint32) * 2 * ntotal);
	BufFileWrite(b->spills, body, body_len);
	b->stats.l2_spills++;
	b->stats.l2_spill_bytes += sizeof(h) + sizeof(uint32) * 2 * ntotal + body_len;
	if (packed != NULL)
		pfree(packed);
	pfree(dir);
	pfree(cubes.data);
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
spill_l2_down_to(SiftScopeBuild *b, Size target)
{
	while (b->l2m_live > target)
	{
		uint32		ord = sift_mheap_top(&b->l2m_heap);

		if (ord == UINT32_MAX)
			break;
		spill_l2(b, b->acc[ord]);
	}
}

/*
 * Keeps open L1 nodes and L2 month/day accumulators within 3/4 of budget (leaving 1/4 for
 * un-evictable base state) using 3/4 hysteresis and largest-first victim selection, reclaiming
 * L2 memory before breaking immature open_small L1 nodes.
 */
void
sift_sbld_evict_if_over(SiftScopeBuild *b)
{
	const bool	can_spill = temp_file_limit != 0;
	const Size	l2m_hi = b->budget / 4;
	const Size	l2m_lo = (l2m_hi * 3) / 4;
	Size		open_hi;

	if (can_spill && b->l2m_live > l2m_hi)
		spill_l2_down_to(b, l2m_lo);
	open_hi = b->l2m_live < l2m_hi ? (b->budget * 3) / 4 - b->l2m_live : b->budget / 2;
	while (b->open_live > open_hi)
	{
		uint32		ord = sift_mheap_top(&b->open);

		if (ord == UINT32_MAX && can_spill && b->l2m_live > 0)
		{
			Size		want_l2m = b->open_live < (b->budget * 3) / 4 ? (b->budget * 3) / 4 - b->open_live : 0;

			spill_l2_down_to(b, (want_l2m * 3) / 4);
			open_hi = b->l2m_live < l2m_hi ? (b->budget * 3) / 4 - b->l2m_live : b->budget / 2;
			if (b->open_live <= open_hi)
				break;
		}
		if (ord == UINT32_MAX)
			ord = sift_mheap_top(&b->open_small);
		if (ord == UINT32_MAX)
			break;
		sift_sbld_flush_l1(b, b->acc[ord], true);
		sift_sbld_account(b, b->acc[ord]);
		b->stats.evictions++;
		if (can_spill && b->l2m_live > l2m_hi)
			spill_l2_down_to(b, l2m_lo);
		open_hi = b->l2m_live < l2m_hi ? (b->budget * 3) / 4 - b->l2m_live : b->budget / 2;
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
sift_sbld_ensure_excl(const SiftScopeBuild *b, KeyAcc *k)
{
	if (k->excl == NULL)
	{
		k->excl = palloc0(sizeof(KeyExclAcc));
		sift_scube_init(&k->excl->all, b->spec.shape);
		sift_smonth_init(&k->excl->months);
		sift_sday_init(&k->excl->days);
	}
}

static void
fold_months_leaves(SiftScopeMonthTable *dst, SiftScopeShape l1_sh, const SiftScopeMonthTable *src, bool only_oob)
{
	for (uint32 mi = 0; mi < src->n; mi++)
	{
		int32		mo = src->e[mi].month_id;
		int64		ms = mo <= sift_scope_month_of(PG_INT64_MIN) ? PG_INT64_MIN : sift_scope_month_start(mo);

		if (!only_oob || !sift_day_time_ok(ms))
			sift_scube_merge_leaves(sift_smonth_get(dst, mo, l1_sh), &src->e[mi].cube);
	}
}

void
sift_sbld_fold_gran_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeGranCube *gc, bool all_excl)
{
	const SiftScopeShape sh = b->spec.shape;
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);
	const bool	ht = b->spec.time_leaf >= 0;
	SiftScopeCubeAcc *l1_all;
	SiftScopeMonthTable *l1_mo;
	SiftScopeDayTable *l1_dy;
	SiftScopeCubeAcc *l2_all;
	SiftScopeMonthTable *l2_mo;

	if (all_excl)
	{
		sift_sbld_ensure_excl(b, k);
		l1_all = &k->l1_excl->all;
		l1_mo = &k->l1_excl->months;
		l1_dy = &k->l1_excl->days;
		l2_all = &k->excl->all;
		l2_mo = &k->excl->months;
	}
	else
	{
		l1_all = &k->l1_all;
		l1_mo = &k->l1_months;
		l1_dy = &k->l1_days;
		l2_all = &k->l2_all;
		l2_mo = &k->l2_months;
	}
	sift_scube_merge(l2_all, gc->all, gc->map);
	sift_scube_merge_leaves(l1_all, gc->all);
	if (ht && gc->days != NULL)
		sift_sday_merge(l1_dy, l1_sh, gc->days, gc->map);
	if (ht && gc->months != NULL)
	{
		sift_smonth_merge(l2_mo, sh, gc->months, gc->map);
		if (gc->days == NULL)
			fold_months_leaves(l1_mo, l1_sh, gc->months, false);
		else if (gc->all != NULL && gc->all->has_time &&
				 (!sift_day_time_ok(gc->all->time_min) || !sift_day_time_ok(gc->all->time_max)))
			fold_months_leaves(l1_mo, l1_sh, gc->months, true);
	}
}

void
sift_sbld_cut_excl_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
						   const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map)
{
	const SiftScopeShape sh = b->spec.shape;
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);

	sift_sbld_ensure_excl(b, k);
	sift_scube_add_rows(&k->excl->all, rows, sel, nsel, map);
	sift_scube_add_rows(&k->l1_excl->all, rows, sel, nsel, NULL);
	if (b->spec.time_leaf >= 0)
	{
		sift_smonth_add_rows(&k->excl->months, sh, rows, sel, nsel, map);
		sift_sday_add_rows(&k->l1_excl->days, l1_sh, rows, sel, nsel, NULL);
		if (rows->time != NULL)
			for (uint32 i = 0; i < nsel; i++)
			{
				uint32		er = sel[i];

				if ((rows->time_null == NULL || !rows->time_null[er]) && !sift_day_time_ok(rows->time[er]))
					sift_smonth_add_rows(&k->l1_excl->months, l1_sh, rows, &er, 1, NULL);
			}
	}
}

void
sift_sbld_cut_dset_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
						   const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const SiftScopeCubeAcc *thin)
{
	const SiftScopeShape sh = b->spec.shape;
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);

	sift_scube_merge(&k->l2_all, thin, NULL);
	sift_scube_merge_leaves(&k->l1_all, thin);
	if (b->spec.time_leaf >= 0)
	{
		sift_smonth_add_rows(&k->l2_months, sh, rows, sel, nsel, map);
		sift_sday_add_rows(&k->l1_days, l1_sh, rows, sel, nsel, NULL);
		if (rows->time != NULL)
			for (uint32 i = 0; i < nsel; i++)
			{
				uint32		row = sel[i];

				if (rows->time_null == NULL || !rows->time_null[row])
				{
					if (!sift_day_time_ok(rows->time[row]))
						sift_smonth_add_rows(&k->l1_months, l1_sh, rows, &row, 1, NULL);
					sift_mmap_add(&k->mmap, sift_scope_month_of(rows->time[row]), k->narrivals);
				}
			}
	}
}

void
sift_sbld_l1_materialize(SiftScopeBuild *b, KeyAcc *k)
{
	const SiftScopeShape sh = b->spec.shape;
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);
	const bool	l1_meas = sift_sbld_l1_meas_only(b);
	const bool	ht = b->spec.time_leaf >= 0;
	const bool	rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
	WireCur		c;
	int64		ts = 0;
	int64		dim_v[SIFT_SCOPE_DIMS_CAP];
	int64		meas_v[SIFT_SCOPE_MEAS_CAP];
	int64		zero_v = 0;
	uint8		one_null = 1;

	if (k->l1_rows.len == 0)
		return;
	wire_cur(&c, k->l1_rows.data, (uint64) k->l1_rows.len);
	while (c.p < c.end && !c.bad)
	{
		uint16		hdr[4];
		SiftScopeRows sr = {0};
		bool		has_t;

		wire_get_bytes(&c, hdr, sizeof(hdr));
		has_t = (hdr[3] & 1) != 0;
		if (has_t)
		{
			wire_get_bytes(&c, &ts, sizeof(ts));
			sr.time = &ts;
		}
		for (uint32 d = 0; d < sh.ndims; d++)
			if (hdr[2] & (1U << d))
			{
				dim_v[d] = wire_unzig(wire_get_var(&c));
				sr.dim[d] = &dim_v[d];
			}
		for (uint32 m = 0; m < sh.nmeas; m++)
		{
			if (hdr[1] & (1U << m))
				continue;
			if (hdr[0] & (1U << m))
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
		SIFT_INVARIANT(!c.bad, "scope build: truncated L1 row buffer");
		sr.n = 1;
		sift_scube_add_row(&k->l1_all, &sr, 0, NULL);
		if (l1_meas)
			sift_scube_add_row(&k->l2_all, &sr, 0, NULL);
		if (ht && has_t)
		{
			if (l1_meas)
				sift_smonth_add_rows(&k->l2_months, sh, &sr, NULL, 1, NULL);
			if (!rdm || !sift_day_time_ok(ts))
				sift_smonth_add_rows(&k->l1_months, l1_sh, &sr, NULL, 1, NULL);
			sift_sday_add_rows(&k->l1_days, l1_sh, &sr, NULL, 1, NULL);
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
	uint16		skip_mask = 0;
	uint16		dim_mask = 0;

	if (k->l1_rows.data == NULL)
		initStringInfo(&k->l1_rows);
	for (uint32 m = 0; m < sh.nmeas; m++)
		if (rows->meas[m] == NULL)
			skip_mask |= (uint16) (1U << m);
	for (uint32 d = 0; d < sh.ndims; d++)
		if (rows->dim[d] != NULL)
			dim_mask |= (uint16) (1U << d);
	for (uint32 ri = 0; ri < nsel; ri++)
	{
		const uint32 r = sel[ri];
		const bool	has_t = rows->time != NULL && (rows->time_null == NULL || !rows->time_null[r]);
		uint16		valid_mask = 0;
		uint16		hdr[4];

		for (uint32 m = 0; m < sh.nmeas; m++)
			if (rows->meas[m] != NULL && (rows->meas_null[m] == NULL || !rows->meas_null[m][r]))
				valid_mask |= (uint16) (1U << m);
		hdr[0] = valid_mask;
		hdr[1] = skip_mask;
		hdr[2] = dim_mask;
		hdr[3] = has_t ? 1 : 0;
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
			if (valid_mask & (1U << m))
				appendBinaryStringInfo(&k->l1_rows, (const char *) &rows->meas[m][r], sizeof(int64));
	}
	if (k->l1_rows.len >= (k->nrefs + 1 < SIFT_SCOPE_L1_MIN ? SIFT_L1_ROWBUF_FOLD_SMALL : SIFT_L1_ROWBUF_FOLD))
		sift_sbld_l1_materialize(b, k);
}
