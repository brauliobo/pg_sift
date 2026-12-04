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

/*
 * A spill in the spill file: this head, then frames of whole cubes in the order months, days, excluded months, excluded days. A frame is a SpillFrame and its
 * body, raw or LZ4-compressed, of (month/day, length, cube) entries: a spill is written and read a frame at a time, so its memory is a frame and not the key.
 */
typedef struct SpillHead
{
	SpillAt		prev;			/* the spill of the key before this one */
	uint32		nmonths;
	uint32		ndays;
	uint32		nexcl_months;
	uint32		nexcl_days;
} SpillHead;

typedef struct SpillFrame
{
	uint32		raw_bytes;
	uint32		comp_bytes;		/* 0: the body is stored uncompressed (raw_bytes on disk) */
} SpillFrame;

typedef struct SpillEntry
{
	int32		id;				/* the month or the day of the cube */
	uint32		len;
} SpillEntry;

#define SPILL_FRAME_BYTES	(64 * 1024)

static void
unspill_cube(SiftScopeBuild *b, KeyAcc *k, const SpillHead *h, uint32 i, int32 id, const char *bytes, uint32 len)
{
	const uint32 days = h->nmonths,
				xmonths = days + h->ndays,
				xdays = xmonths + h->nexcl_months;
	SiftScopeCubeAcc cube;

	SIFT_INVARIANT(sift_scube_read(bytes, len, &cube), "scope summary: a damaged spilled cube");
	SIFT_INVARIANT(i < xmonths || k->excl != NULL, "scope summary: spilled excl cubes without KeyExclAcc");
	if (i < days)
		sift_smonth_merge_cube(&k->l2_months, b->spec.shape, id, &cube, NULL);
	else if (i < xmonths)
		sift_sday_merge_cube(&k->l2_days, b->spec.shape, id, &cube, NULL);
	else if (i < xdays)
		sift_smonth_merge_cube(&k->excl->months, b->spec.shape, id, &cube, NULL);
	else
		sift_sday_merge_cube(&k->excl->days, b->spec.shape, id, &cube, NULL);
	sift_scube_free(&cube);
}

/* The cubes of one frame merged back, from the cube ordinal i on: returns the ordinal after its last cube */
static uint32
unspill_frame(SiftScopeBuild *b, KeyAcc *k, const SpillHead *h, uint32 i, uint32 ntotal)
{
	SpillFrame	f;
	char	   *raw,
			   *at;

	BufFileReadExact(b->spills, &f, sizeof(f));
	SIFT_INVARIANT(f.raw_bytes > 0, "scope summary: an empty spill frame");
	raw = palloc(f.raw_bytes);
	if (f.comp_bytes > 0)
	{
		char	   *packed = palloc(f.comp_bytes);

		BufFileReadExact(b->spills, packed, f.comp_bytes);
		SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, f.comp_bytes, raw, f.raw_bytes),
					   "scope summary: damaged LZ4 spill frame");
		pfree(packed);
	}
	else
		BufFileReadExact(b->spills, raw, f.raw_bytes);
	for (at = raw; at < raw + f.raw_bytes; i++)
	{
		SpillEntry	e;

		SIFT_INVARIANT(i < ntotal && (Size) (raw + f.raw_bytes - at) >= sizeof(e), "scope summary: a damaged spill frame");
		memcpy(&e, at, sizeof(e));
		at += sizeof(e);
		SIFT_INVARIANT(e.len <= (Size) (raw + f.raw_bytes - at), "scope summary: a damaged spill frame");
		unspill_cube(b, k, h, i, e.id, at, e.len);
		at += e.len;
	}
	pfree(raw);
	return i;
}

/* The month and day cubes of level 2 of a key that went to the spill file come back into its tables, a spill at a time (they are merged, so the order does not matter) */
void
sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k)
{
	while (k->spill.file >= 0)
	{
		SpillHead	h;
		uint32		ntotal;

		SIFT_INVARIANT(BufFileSeek(b->spills, k->spill.file, k->spill.off, SEEK_SET) == 0, "scope summary: could not seek the spill file");
		BufFileReadExact(b->spills, &h, sizeof(h));
		ntotal = h.nmonths + h.ndays + h.nexcl_months + h.nexcl_days;
		for (uint32 i = 0; i < ntotal;)
			i = unspill_frame(b, k, &h, i, ntotal);
		k->spill = h.prev;
	}
}

/* The frame in raw written to the spill file, LZ4-compressed when that makes it smaller, and raw emptied */
static void
spill_frame_flush(SiftScopeBuild *b, StringInfo raw)
{
	SpillFrame	f = {.raw_bytes = (uint32) raw->len};
	const char *body = raw->data;
	char	   *packed = NULL;

	if (raw->len == 0)
		return;
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw->len);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw->data, raw->len, packed, cap);
		if (clen > 0 && clen < (Size) raw->len)
		{
			f.comp_bytes = (uint32) clen;
			body = packed;
		}
	}
	BufFileWrite(b->spills, &f, sizeof(f));
	BufFileWrite(b->spills, body, f.comp_bytes > 0 ? f.comp_bytes : f.raw_bytes);
	b->stats.l2_spill_bytes += sizeof(f) + (f.comp_bytes > 0 ? f.comp_bytes : f.raw_bytes);
	if (packed != NULL)
		pfree(packed);
	resetStringInfo(raw);
}

/* An entry begun in the frame: its id and a length that spill_entry_end fills in once the cube is written after it */
static int
spill_entry_begin(StringInfo raw, int32 id)
{
	SpillEntry	e = {.id = id};
	int			at = raw->len;

	appendBinaryStringInfo(raw, (const char *) &e, sizeof(e));
	return at;
}

static void
spill_entry_end(SiftScopeBuild *b, StringInfo raw, int at)
{
	uint32		len = (uint32) (raw->len - at - sizeof(SpillEntry));

	memcpy(raw->data + at + offsetof(SpillEntry, len), &len, sizeof(len));
	if (raw->len >= SPILL_FRAME_BYTES)
		spill_frame_flush(b, raw);
}

static void
spill_months(SiftScopeBuild *b, StringInfo raw, const SiftScopeMonthTable *t)
{
	for (uint32 i = 0; i < t->n; i++)
	{
		int			at = spill_entry_begin(raw, t->e[i].month_id);

		sift_scube_write(raw, &t->e[i].cube);
		spill_entry_end(b, raw, at);
	}
}

static void
spill_days(SiftScopeBuild *b, StringInfo raw, const SiftScopeDayTable *t)
{
	for (uint32 i = 0; i < t->n; i++)
	{
		int			at = spill_entry_begin(raw, t->e[i].day_id);

		sift_sday_write_cube(t, i, raw);
		spill_entry_end(b, raw, at);
	}
}

/* The month and day cubes of level 2 in memory written to the spill file a frame at a time (LZ4-compressed when available) */
static void
spill_l2(SiftScopeBuild *b, KeyAcc *k)
{
	StringInfoData raw;
	SpillHead	h = {
		.prev = k->spill,
		.nmonths = k->l2_months.n,
		.ndays = k->l2_days.n,
		.nexcl_months = k->excl != NULL ? k->excl->months.n : 0,
		.nexcl_days = k->excl != NULL ? k->excl->days.n : 0
	};

	if (temp_file_limit == 0)
		return;

	sift_smonth_sort(&k->l2_months);
	sift_sday_sort(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_sort(&k->excl->months);
		sift_sday_sort(&k->excl->days);
	}
	if (b->spills == NULL)
		b->spills = BufFileCreateTemp(false);
	BufFileTell(b->spills, &k->spill.file, &k->spill.off);
	BufFileWrite(b->spills, &h, sizeof(h));
	b->stats.l2_spills++;
	b->stats.l2_spill_bytes += sizeof(h);
	initStringInfo(&raw);
	spill_months(b, &raw, &k->l2_months);
	spill_days(b, &raw, &k->l2_days);
	if (k->excl != NULL)
	{
		spill_months(b, &raw, &k->excl->months);
		spill_days(b, &raw, &k->excl->days);
	}
	spill_frame_flush(b, &raw);
	pfree(raw.data);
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

/* What open nodes and level-2 month/day tables may hold: the budget less the state of the keys that stays, at most 3/4 and at least 1/4 of it */
static Size
evict_room(const SiftScopeBuild *b)
{
	const Size	base = b->live - b->open_live - b->l2m_live;

	return Min((b->budget * 3) / 4, Max(b->budget > base ? b->budget - base : 0, b->budget / 4));
}

static Size
evict_open_hi(const SiftScopeBuild *b, Size room)
{
	return b->l2m_live < room / 3 ? room - b->l2m_live : (room * 2) / 3;
}

/*
 * Keeps open L1 nodes and L2 month/day accumulators within the room the base state of the keys leaves (a third of it for L2) using 3/4 hysteresis and
 * largest-first victim selection, reclaiming L2 memory before breaking immature open_small L1 nodes.
 */
void
sift_sbld_evict_if_over(SiftScopeBuild *b)
{
	const bool	can_spill = temp_file_limit != 0;
	Size		room = evict_room(b);

	if (can_spill && b->l2m_live > room / 3)
		spill_l2_down_to(b, (room / 3 * 3) / 4);
	while (b->open_live > evict_open_hi(b, room))
	{
		uint32		ord = sift_mheap_top(&b->open);

		if (ord == UINT32_MAX && can_spill && b->l2m_live > 0)
		{
			Size		want_l2m = b->open_live < room ? room - b->open_live : 0;

			spill_l2_down_to(b, (want_l2m * 3) / 4);
			if (b->open_live <= evict_open_hi(b, room))
				break;
		}
		if (ord == UINT32_MAX)
			ord = sift_mheap_top(&b->open_small);
		if (ord == UINT32_MAX)
			break;
		sift_sbld_flush_l1(b, b->acc[ord], true);
		sift_sbld_account(b, b->acc[ord]);
		b->stats.evictions++;
		room = evict_room(b);
		if (can_spill && b->l2m_live > room / 3)
			spill_l2_down_to(b, (room / 3 * 3) / 4);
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
