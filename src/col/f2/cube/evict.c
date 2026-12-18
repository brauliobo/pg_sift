/*
 * col/f2/cube/evict.c - keeps the accumulators of a summary build within its memory budget: flushes open level-1 nodes and evicts level-2
 * month/day accumulators with 3/4 hysteresis.
 */
/* check-memory: allow-allocs the month cubes of the keys of a run, which the budget bounds */
#include "core/host.h"
#include "core/bounds.h"
#include "core/granule_rows.h"
#include "core/progress.h"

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
	b->open_size[k->idx] = open;
	if (k->nrefs >= SIFT_SCOPE_L1_MIN)
	{
		sift_mheap_remove(&b->open_small, k->idx);
		sift_mheap_set(&b->open, k->idx);
	}
	else if (k->nrefs > 0)
	{
		sift_mheap_remove(&b->open, k->idx);
		sift_mheap_set(&b->open_small, k->idx);
	}
	else
	{
		sift_mheap_remove(&b->open, k->idx);
		sift_mheap_remove(&b->open_small, k->idx);
	}
	b->l2m_size[k->idx] = l2m;
	if (k->l2_months.n > 0 || k->l2_days.n > 0 ||
		(k->excl != NULL && (k->excl->months.n > 0 || k->excl->days.n > 0)))
		sift_mheap_set(&b->l2m_heap, k->idx);
	else
		sift_mheap_remove(&b->l2m_heap, k->idx);
}

/* ---------------------------------------------------------------------------
 * 1b. Eviction and level-2 drops
 * ------------------------------------------------------------------------- */

static int
spill_codec(void)
{
	return sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
}

typedef struct SpillHead
{
	SpillAt		prev;			/* the spill of the key before this one */
	uint32		nmonths;
	uint32		nexcl_months;
	uint32		raw_bytes;
	uint32		comp_bytes;		/* 0: cubes stored uncompressed (raw_bytes on disk) */
} SpillHead;

/* A length byte, five 32-bit fields and the file offset, all unsigned varints. File zero means no predecessor. */
#define SPILL_HEAD_BYTES (5 * 5 + 10)

static Size
spill_head_write(BufFile *f, const SpillHead *h)
{
	uint8		buf[1 + SPILL_HEAD_BYTES];
	uint8	   *p = buf + 1;

	p = sift_put_varint(p, (uint32) h->prev.file + 1);
	p = sift_put_varint(p, h->prev.off);
	p = sift_put_varint(p, h->nmonths);
	p = sift_put_varint(p, h->nexcl_months);
	p = sift_put_varint(p, h->raw_bytes);
	p = sift_put_varint(p, h->comp_bytes);
	buf[0] = p - buf - 1;
	BufFileWrite(f, buf, p - buf);
	return p - buf;
}

static void
spill_head_read(BufFile *f, SpillHead *h)
{
	uint8		len;
	char		buf[SPILL_HEAD_BYTES];
	WireCur		c;

	BufFileReadExact(f, &len, 1);
	SIFT_INVARIANT(len <= sizeof(buf), "scope summary: invalid spill header length");
	BufFileReadExact(f, buf, len);
	wire_cur(&c, buf, len);
	h->prev.file = (int64) wire_get_var(&c) - 1;
	h->prev.off = wire_get_var(&c);
	h->nmonths = wire_get_var(&c);
	h->nexcl_months = wire_get_var(&c);
	h->raw_bytes = wire_get_var(&c);
	h->comp_bytes = wire_get_var(&c);
	SIFT_INVARIANT(!c.bad && c.p == c.end, "scope summary: damaged spill header");
}

static void
unspill_months(SiftScopeBuild *b, KeyAcc *k)
{
	SpillHead	h;
	uint32	   *dir;
	char	   *cubes,
			   *cube_at;
	uint32		ntotal;

	SIFT_INVARIANT(BufFileSeek(b->spills, k->spill.file, k->spill.off, SEEK_SET) == 0, "scope summary: could not seek the spill file");
	spill_head_read(b->spills, &h);
	SIFT_INVARIANT(h.nexcl_months == 0 || k->excl != NULL, "scope summary: spilled excl cubes without KeyExclAcc");
	ntotal = h.nmonths + h.nexcl_months;
	dir = palloc(sizeof(uint32) * 2 * ntotal);
	cubes = cube_at = palloc(h.raw_bytes);
	BufFileReadExact(b->spills, dir, sizeof(uint32) * 2 * ntotal);
	if (h.comp_bytes > 0)
	{
		char	   *packed = palloc(h.comp_bytes);

		BufFileReadExact(b->spills, packed, h.comp_bytes);
		SIFT_INVARIANT(sift_colz_decompress(spill_codec(), packed, h.comp_bytes, cubes, h.raw_bytes),
					   "scope summary: damaged spill frame");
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
	for (uint32 i = h.nmonths; i < ntotal; i++)
	{
		SiftScopeCubeAcc cube;

		SIFT_INVARIANT(sift_scube_read(cube_at, dir[2 * i + 1], &cube), "scope summary: a damaged spilled excl month cube");
		sift_smonth_merge_cube(&k->excl->months, b->spec.shape, (int32) dir[2 * i], &cube, NULL);
		sift_scube_free(&cube);
		cube_at += dir[2 * i + 1];
	}
	k->spill = h.prev;
	pfree(dir);
	pfree(cubes);
}

static void
read_spill_node_days(const SiftScopeSection *sec, const NodeRec *nd, SiftScopeDayTable *days, SiftScopeDayTable *excl_days)
{
	const SiftScopeL1Node *d = &nd->d;
	char	   *owned;
	const char *bytes;

	if (d->day_len > 0)
	{
		bytes = sift_scope_bytes_view(sec, nd->block_off + d->day_off, d->day_len, &owned);
		SIFT_INVARIANT(sift_l1_days_read(bytes, d->day_len, days), "scope build: damaged spilled L1 day block");
		if (owned != NULL)
			pfree(owned);
	}
	if (d->excl_len > 0)
	{
		bytes = sift_scope_bytes_view(sec, nd->block_off + d->excl_off, d->excl_len, &owned);
		SIFT_INVARIANT(sift_l1_excl_fold(bytes, d->excl_len, NULL, NULL, excl_days), "scope build: damaged spilled L1 excl block");
		if (owned != NULL)
			pfree(owned);
	}
}

void
sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k, const SiftScopeSection *sec,
				  const SiftScopeSection *nodes, uint32 nnodes)
{
	sift_phase_visit(sift_resource_id(scope_build_windows, sbld_unspill_visits, count));
	while (k->spill.file >= 0)
	{
		CHECK_FOR_INTERRUPTS();
		unspill_months(b, k);
		sift_sbld_time_cut(b, k, false);
	}
	for (uint32 j = 0; j < nnodes; j++)
	{
		NodeRec		node = sift_sbld_node_at(nodes, j);

		if (node.first_arrival >= k->spill_arrival)
			continue;
		CHECK_FOR_INTERRUPTS();
		read_spill_node_days(sec, &node, &k->l2_days, k->excl != NULL ? &k->excl->days : NULL);
		sift_sbld_time_cut(b, k, false);
	}
}

/* Day cubes are stored in L1 even when L1 omits dimensions. */
static Size
spill_l2_months(SiftScopeBuild *b, KeyAcc *k)
{
	StringInfoData cubes;
	SpillHead	h = {
		.prev = k->spill,
		.nmonths = k->l2_months.n,
		.nexcl_months = k->excl != NULL ? k->excl->months.n : 0
	};
	const uint32 ntotal = h.nmonths + h.nexcl_months;
	uint32	   *dir;
	char	   *packed = NULL;
	const char *body;
	uint32		body_len;
	Size		head_len;

	sift_smonth_sort(&k->l2_months);
	if (h.nexcl_months > 0)
		sift_smonth_sort(&k->excl->months);
	initStringInfo(&cubes);
	dir = palloc(sizeof(uint32) * 2 * ntotal);
	for (uint32 i = 0; i < h.nmonths; i++)
	{
		uint32		from = cubes.len;

		sift_scube_write(&cubes, &k->l2_months.e[i].cube);
		dir[2 * i] = (uint32) k->l2_months.e[i].month_id;
		dir[2 * i + 1] = cubes.len - from;
	}
	for (uint32 i = 0; i < h.nexcl_months; i++)
	{
		uint32		from = cubes.len;
		uint32		idx = h.nmonths + i;

		sift_scube_write(&cubes, &k->excl->months.e[i].cube);
		dir[2 * idx] = (uint32) k->excl->months.e[i].month_id;
		dir[2 * idx + 1] = cubes.len - from;
	}
	h.raw_bytes = cubes.len;
	body = cubes.data;
	body_len = (uint32) cubes.len;
	const int	codec = spill_codec();

	if (cubes.len > 0 && sift_colz_available(codec))
	{
		Size		cap = sift_colz_bound(codec, cubes.len);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(codec, 1, cubes.data, cubes.len, packed, cap);
		if (clen > 0 && clen < (Size) cubes.len)
		{
			h.comp_bytes = (uint32) clen;
			body = packed;
			body_len = (uint32) clen;
		}
	}
	if (b->spills == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(b->run_cx);

		b->spills = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	BufFileTell(b->spills, &k->spill.file, &k->spill.off);
	head_len = spill_head_write(b->spills, &h);
	BufFileWrite(b->spills, dir, sizeof(uint32) * 2 * ntotal);
	BufFileWrite(b->spills, body, body_len);
	k->spill_arrival = k->first_arrival;
	if (packed != NULL)
		pfree(packed);
	pfree(dir);
	pfree(cubes.data);
	return head_len + sizeof(uint32) * 2 * ntotal + body_len;
}

static void
drop_l2(SiftScopeBuild *b, KeyAcc *k)
{
	if (sift_sbld_track_pcontrib(b) && k->open_part_id != 0)
		sift_sbld_pcontrib_flush_key(b, k);
	b->stats.l2_spills++;
	b->stats.l2_spill_bytes += sift_sbld_l1_meas_only(b) ? spill_l2_months(b, k) : k->est_l2m;
	k->l2_from_l1 = !sift_sbld_l1_meas_only(b);
	sift_smonth_free(&k->l2_months);
	sift_sday_free(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_free(&k->excl->months);
		sift_sday_free(&k->excl->days);
	}
	sift_sbld_account(b, k);
}

/* Drop or compress L2 month/day tables right before run_write serializes a finished run key. */
void
sift_sbld_drop_l2_run(SiftScopeBuild *b, KeyAcc *k)
{
	const bool	spill = sift_sbld_l1_meas_only(b) &&
		(sift_shape_needs_pcontrib(b->spec.shape) || k->spill.file >= 0);

	if (spill)
		(void) spill_l2_months(b, k);
	else
		k->l2_from_l1 = true;
	sift_smonth_free(&k->l2_months);
	sift_sday_free(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_free(&k->excl->months);
		sift_sday_free(&k->excl->days);
	}
}

static bool
drop_largest_l2(SiftScopeBuild *b)
{
	uint32		idx = sift_mheap_top(&b->l2m_heap);

	if (idx == UINT32_MAX)
		return false;
	CHECK_FOR_INTERRUPTS();
	drop_l2(b, b->keys[idx]);
	return true;
}

static bool
flush_largest_open(SiftScopeBuild *b)
{
	uint32		idx = sift_mheap_top(&b->open);

	if (idx == UINT32_MAX)
		idx = sift_mheap_top(&b->open_small);
	if (idx == UINT32_MAX)
		return false;
	CHECK_FOR_INTERRUPTS();
	sift_sbld_flush_l1(b, b->keys[idx], true);
	sift_sbld_account(b, b->keys[idx]);
	b->stats.evictions++;
	b->evictions++;
	return true;
}

/* What open nodes may hold: the room of the accumulators less the state of the keys that stays, at most 3/4 and at least 1/4 of it */
static Size
evict_room(const SiftScopeBuild *b)
{
	const Size	acc = b->acc_room;
	const Size	base = b->live - b->open_live - b->l2m_live;

	return Min((acc * 3) / 4, Max(acc > base ? acc - base : 0, acc / 4));
}

static inline bool
l2_can_drop(const SiftScopeBuild *b)
{
	return !(temp_file_limit == 0 && sift_sbld_l1_meas_only(b));
}

/* The level-2 month/day tables keep what the open nodes leave of the room, down to 3/4 of it when they outgrow it; true when it dropped any */
static bool
fit_l2(SiftScopeBuild *b, Size room)
{
	const Size	left = room > b->open_live ? room - b->open_live : 0;
	bool		dropped = false;

	if (!l2_can_drop(b) || b->l2m_live <= left)
		return false;
	while (b->l2m_live > (left * 3) / 4 && drop_largest_l2(b))
		dropped = true;
	return dropped;
}

/* What flushing open nodes may add to the keys past acc_limit, as it materializes their level-2 cubes, before a run is cut (sift_sbld_evict_if_over) */
static inline Size
evict_slack(Size limit)
{
	return Max(limit / 4, (Size) (256 * 1024));
}

/* The most the keys may be admitted to so that what eviction adds past it stays within room */
static inline Size
evict_admit(Size room)
{
	return Min(room / 5 * 4, room > evict_slack(0) ? room - evict_slack(0) : 0);
}

static inline Size
acc_limit_floor(const SiftScopeBuild *b)
{
	return Min(b->budget / 8, (Size) (256 * 1024));
}

/* What the envelope of the build leaves the builder of its soft limit beside what the owner holds there (the pairs, the scan, the output) */
static Size
envelope_room(const SiftScopeBuild *b, Size used)
{
	SiftMemTracker *env = b->spec.envelope;
	Size		outside;

	if (env == NULL)
		return SIZE_MAX;
	outside = sift_mem_used(env);
	outside = outside > used ? outside - used : 0;
	return env->soft_limit > outside ? env->soft_limit - outside : 0;
}

Size
sift_sbld_room(SiftScopeBuild *b, Size used)
{
	return Min(b->budget, envelope_room(b, used));
}

void
sift_sbld_measure(SiftScopeBuild *b)
{
	const Size	used = sift_mem_used(&b->mem);
	const Size	acc = MemoryContextMemAllocated(b->acc_cx, true);
	const Size	gran = MemoryContextMemAllocated(b->gran_cx, true);
	const Size	held = used - acc - gran + (b->gran_peak = Max(b->gran_peak, gran));
	const Size	room = envelope_room(b, used);
	const Size	share = Min(b->budget > held ? b->budget - held : 0, evict_admit(room > held ? room - held : 0));
	const Size	eff = sift_mem_shared_pressure(&b->mem) == SIFT_MEM_OK ? share : share / 2;

	b->acc_limit = Max(eff, acc_limit_floor(b));
	b->acc_room = b->live > 0 && acc > b->live && acc >= acc_limit_floor(b)
		? Max((Size) ((double) b->acc_limit * b->live / acc), acc_limit_floor(b))
		: b->acc_limit;
	sift_progress_build_mem((uint64) used, (uint64) b->budget, b->stats.runs + b->stats.l2_spills);
}

bool
sift_sbld_over_budget(const SiftScopeBuild *b)
{
	const Size	acc = MemoryContextMemAllocated(b->acc_cx, true);
	const Size	total = MemoryContextMemAllocated(b->mcxt, true);

	return acc >= b->acc_limit || (total >= b->budget && acc >= acc_limit_floor(b));
}

void
sift_sbld_enforce_budget(SiftScopeBuild *b)
{
	sift_sbld_measure(b);
	if (sift_sbld_runs_allowed(b))
		sift_sbld_cut_if_full(b);
	else
		(void) sift_sbld_evict_if_over(b);
}

/* Whether a run cut is what frees the keys: the state of the keys that stays (no open node, no month cube) holds the room of the accumulators */
static bool
cut_frees(const SiftScopeBuild *b)
{
	return sift_sbld_runs_allowed(b) && b->live - b->open_live - b->l2m_live >= b->acc_room;
}

/*
 * Keeps open L1 nodes and L2 month/day accumulators within the room the base state of the keys leaves, in the bytes the accounting counts. The open
 * nodes come first: the L2 tables are rebuilt from L1 except for full month cubes when L1 is measure-only. The largest open nodes are flushed first.
 * When the keys pass acc_limit and their base state alone holds its room and a run may be cut, the cut frees them and writes the open nodes and month cubes too,
 * so they stay. Otherwise the open nodes and month cubes go, largest first, down to 3/4 of the room. True when the keys still hold more than acc_room.
 */
static Size
acc_cx_allocated(const SiftScopeBuild *b)
{
	return (Size) MemoryContextMemAllocated(b->acc_cx, false) +
		(b->excl_cx != NULL ? (Size) MemoryContextMemAllocated(b->excl_cx, false) : 0);
}

bool
sift_sbld_evict_if_over(SiftScopeBuild *b)
{
#ifdef SIFT_TESTING
	b->stats.before_evict = Max(b->stats.before_evict, b->live);
#endif
	const bool	can_drop_l2 = l2_can_drop(b);
	const bool	can_cut = sift_sbld_runs_allowed(b);
	const Size	cut_cap = b->acc_limit + evict_slack(b->acc_limit);

	for (uint32 iter = 0; iter < b->nactive * 2 + 1; iter++)
	{
		Size		room = evict_room(b);
		bool		evicted = false;

		while ((b->open_live > room || (!can_drop_l2 && b->open_live + b->l2m_live > room)) && flush_largest_open(b))
		{
			evicted = true;
			/* Materializing compact l1_rows into L2 cubes can inflate acc_cx past acc_limit; drop L2 or bail to run_cut (O(1 key) peak). */
			if (can_cut && acc_cx_allocated(b) > cut_cap)
			{
				b->stats.peak_live = Max(b->stats.peak_live, b->live);
				return true;
			}
			room = evict_room(b);
		}
		if (!fit_l2(b, room) && !evicted)
			break;
	}
	if (b->live > b->acc_room && !cut_frees(b))
		while (b->live > (b->acc_room * 3) / 4 && (flush_largest_open(b) || (can_drop_l2 && drop_largest_l2(b))))
			if (can_cut && acc_cx_allocated(b) > cut_cap)
				break;
	b->stats.peak_live = Max(b->stats.peak_live, b->live);
	return b->live > b->acc_room || (can_cut && acc_cx_allocated(b) > cut_cap);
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
		k->excl = MemoryContextAllocZero(b->excl_cx, sizeof(KeyExclAcc));
		sift_scube_init_group(&k->excl->all, b->spec.shape);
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
sift_sbld_fold_gran_cube(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeGranCube *gc, bool all_excl)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	const bool	l1_meas = sift_sbld_l1_meas_only(b);
	const bool	rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));

	if (l1_meas)
	{
		if (all_excl && k->l1_excl == NULL)
		{
			k->l1_excl = MemoryContextAllocZero(b->excl_cx, sizeof(KeyExclAcc));
			sift_scube_init_group(&k->l1_excl->all, sift_sbld_l1_shape(b));
			sift_smonth_init(&k->l1_excl->months);
			sift_sday_init(&k->l1_excl->days);
		}
		sift_sbld_fold_gran_l1_meas(b, k, gc, all_excl);
	}
	else if (all_excl)
	{
		if (k->l1_excl == NULL)
		{
			k->l1_excl = MemoryContextAllocZero(b->excl_cx, sizeof(KeyExclAcc));
			sift_scube_init_group(&k->l1_excl->all, sift_sbld_l1_shape(b));
			sift_smonth_init(&k->l1_excl->months);
			sift_sday_init(&k->l1_excl->days);
		}
		sift_scube_merge(&k->l1_excl->all, gc->all, gc->map);
		if (ht && gc->months != NULL)
			sift_smonth_merge(&k->l1_excl->months, sh, gc->months, gc->map);
		if (ht && gc->days != NULL)
			sift_sday_merge(&k->l1_excl->days, sh, gc->days, gc->map);
	}
	else
	{
		sift_scube_merge(&k->l1_all, gc->all, gc->map);
		if (ht && gc->days != NULL)
			sift_sday_merge(&k->l1_days, sh, gc->days, gc->map);
		if (ht && gc->months != NULL)
		{
			if (!rdm)
				sift_smonth_merge(&k->l1_months, sh, gc->months, gc->map);
			else if (gc->all != NULL && gc->all->has_time &&
					 (!sift_day_time_ok(gc->all->time_min) || !sift_day_time_ok(gc->all->time_max)))
			{
				for (uint32 mi = 0; mi < gc->months->n; mi++)
				{
					int32		mo = gc->months->e[mi].month_id;
					int64		ms = mo <= sift_scope_month_of(PG_INT64_MIN) ? PG_INT64_MIN : sift_scope_month_start(mo);

					if (!sift_day_time_ok(ms))
						sift_smonth_merge_cube(&k->l1_months, sh, mo, &gc->months->e[mi].cube, gc->map);
				}
			}
		}
	}
	if (ht && gc->months != NULL)
		for (uint32 i = 0; i < gc->months->n; i++)
			sift_mmap_add(&k->mmap, gc->months->e[i].month_id, k->narrivals);
	else if (ht && gc->days != NULL)
		for (uint32 i = 0; i < gc->days->n; i++)
			sift_mmap_add(&k->mmap, sift_scope_month_of(sift_scope_day_start(gc->days->e[i].day_id)), k->narrivals);
}

SiftMemberFold *
sift_sbld_fold_members(const SiftScopeBuild *b, const SiftScopeRows *rows, const SiftScopeDictMap *map,
					   const SiftMemberRun *runs, uint32 nruns, uint32 nuniq)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	const bool	l1_meas = sift_sbld_l1_meas_only(b);
	const bool	rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
	MemoryContext fcx = sift_mem_allocset_exact_create(b->mcxt, "scope member folds");
	MemoryContext old = MemoryContextSwitchTo(fcx);
	SiftMemberFold *folds = MemoryContextAllocZero(fcx, sizeof(*folds) * nuniq);

	for (uint32 ri = 0; ri < nruns; ri++)
	{
		const SiftMemberRun *rn = &runs[ri];
		SiftMemberFold *mf = &folds[rn->uid];
		SiftScopeCubeAcc *all = rn->excl ? &mf->excl_all : &mf->all;
		SiftScopeMonthTable *mo = rn->excl ? &mf->excl_months : &mf->months;
		SiftScopeDayTable *dy = rn->excl ? &mf->excl_days : &mf->days;

		mf->member = rows->member[rn->start];
		if (rn->excl)
		{
			if (!mf->has_excl)
			{
				sift_scube_init(all, sh);
				sift_smonth_init(mo);
				sift_sday_init(dy);
				mf->has_excl = true;
			}
			mf->nexcl += rn->len;
		}
		else
		{
			if (!mf->has_inc)
			{
				sift_scube_init(all, sh);
				sift_smonth_init(mo);
				sift_sday_init(dy);
				mf->has_inc = true;
			}
			mf->ninc += rn->len;
		}
		for (uint32 r = rn->start; r < (uint32) rn->start + rn->len; r++)
		{
			sift_scube_add_row(all, rows, r, map, b->spec.bin_cut);
			if (ht && rows->time != NULL && (rows->time_null == NULL || !rows->time_null[r]))
			{
				if (rn->excl || l1_meas || !rdm || !sift_day_time_ok(rows->time[r]))
					sift_smonth_add_rows(mo, sh, rows, &r, 1, map, b->spec.bin_cut);
				sift_sday_add_rows(dy, sh, rows, &r, 1, map, b->spec.bin_cut);
			}
		}
	}
#ifdef SIFT_TESTING
	for (uint32 u = 0; u < nuniq; u++)
		sift_f2_scope_opt_stats.fanout_folds += (folds[u].has_inc ? 1 : 0) + (folds[u].has_excl ? 1 : 0);
#endif
	MemoryContextSwitchTo(old);
	return folds;
}

void
sift_sbld_free_member_folds(SiftMemberFold *folds, uint32 nuniq)
{
	(void) nuniq;
	if (folds == NULL)
		return;
	MemoryContextDelete(GetMemoryChunkContext(folds));
}

void
sift_sbld_cut_excl_rows(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
						const SiftScopeDictMap *map, uint32 start, uint32 len)
{
	uint32		rids[SIFT_GRANULE_ROWS];

	for (uint32 j = 0; j < len; j++)
		rids[j] = start + j;
	if (sift_sbld_l1_meas_only(b))
		sift_sbld_cut_excl_l1_meas(b, k, rows, rids, len, map);
	else
	{
		sift_scube_add_rows(&k->l1_excl->all, rows, rids, len, map, b->spec.bin_cut);
		if (b->spec.time_leaf >= 0)
		{
			sift_smonth_add_rows(&k->l1_excl->months, b->spec.shape, rows, rids, len, map, b->spec.bin_cut);
			sift_sday_add_rows(&k->l1_excl->days, b->spec.shape, rows, rids, len, map, b->spec.bin_cut);
		}
	}
	if (b->spec.time_leaf >= 0 && rows->time != NULL)
		for (uint32 j = 0; j < len; j++)
			if (rows->time_null == NULL || !rows->time_null[rids[j]])
				sift_mmap_add(&k->mmap, sift_scope_month_of(rows->time[rids[j]]), k->narrivals);
}

void
sift_sbld_cut_excl_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
						   const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map)
{
	const SiftScopeShape sh = b->spec.shape;
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);

	sift_sbld_ensure_excl(b, k);
	sift_scube_add_rows(&k->excl->all, rows, sel, nsel, map, b->spec.bin_cut);
	sift_scube_add_rows(&k->l1_excl->all, rows, sel, nsel, NULL, b->spec.bin_cut);
	if (b->spec.time_leaf >= 0)
	{
		sift_smonth_add_rows(&k->excl->months, sh, rows, sel, nsel, map, b->spec.bin_cut);
		sift_sday_add_rows(&k->l1_excl->days, l1_sh, rows, sel, nsel, NULL, b->spec.bin_cut);
		if (rows->time != NULL)
			for (uint32 i = 0; i < nsel; i++)
			{
				uint32		er = sel[i];

				if ((rows->time_null == NULL || !rows->time_null[er]) && !sift_day_time_ok(rows->time[er]))
					sift_smonth_add_rows(&k->l1_excl->months, l1_sh, rows, &er, 1, NULL, b->spec.bin_cut);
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
	int64		dset_v[SIFT_SCOPE_DSETS_CAP];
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
				dset_v[d] = wire_unzig(wire_get_var(&c));
				sr.dset[d] = &dset_v[d];
			}
			else if (hdr_flags & (1U << (5 + d)))
				sr.dset_ovf_mask |= (uint8) (1U << d);
		SIFT_INVARIANT(!c.bad, "scope build: truncated L1 row buffer");
		sr.n = 1;
		sift_scube_add_row(&k->l1_all, &sr, 0, NULL, b->spec.bin_cut);
		if (l1_meas)
			sift_scube_add_row(&k->l2_all, &sr, 0, NULL, b->spec.bin_cut);
		if (ht && has_t)
		{
			if (l1_meas)
				sift_smonth_add_rows(&k->l2_months, sh, &sr, NULL, 1, NULL, b->spec.bin_cut);
			if (!rdm || !sift_day_time_ok(ts))
				sift_smonth_add_rows(&k->l1_months, l1_sh, &sr, NULL, 1, NULL, b->spec.bin_cut);
			sift_sday_add_rows(&k->l1_days, l1_sh, &sr, NULL, 1, NULL, b->spec.bin_cut);
		}
	}
	if ((Size) k->l1_rows.maxlen > (b->budget < 2 * SIFT_L1_ROWBUF_FOLD_SMALL ? Max((Size) BLCKSZ, b->budget / 16) : (Size) SIFT_L1_ROWBUF_KEEP))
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
		int64		dset_val[SIFT_SCOPE_DSETS_CAP];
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
				dset_flags |= (uint16) (1U << 1);
				dset_val[0] = rows->member[r];
			}
			else if (d == 1 && rows->dset[1] == NULL && rows->dset_filter_meas_p1 > 0 &&
					 rows->member != NULL && (rows->member_null == NULL || !rows->member_null[r]))
			{
				const uint32 fm = (uint32) (rows->dset_filter_meas_p1 - 1);

				if (fm < sh.nmeas && !(skip_mask & (UINT32_C(1) << fm)) && (valid_mask & (UINT32_C(1) << fm)))
				{
					dset_flags |= (uint16) (1U << 2);
					dset_val[1] = rows->member[r];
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
				wire_put_var(&k->l1_rows, wire_zig(dset_val[d]));
	}
	{
		const Size	def_fold = k->nrefs + 1 < SIFT_SCOPE_L1_MIN ? SIFT_L1_ROWBUF_FOLD_SMALL : SIFT_L1_ROWBUF_FOLD;
		const Size	per_key = b->budget / (Size) Max(b->nactive, 1U);
		const Size	fold_at = (b->budget < 2 * SIFT_L1_ROWBUF_FOLD_SMALL && per_key >= SIFT_L1_ROWBUF_KEEP)
			? Min(def_fold, Max((Size) BLCKSZ, per_key / 8))
			: def_fold;

		if ((Size) k->l1_rows.len >= fold_at)
			sift_sbld_l1_materialize(b, k);
	}
}
