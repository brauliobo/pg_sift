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
spill_head_write(SiftScopePool *pool, const SpillHead *h)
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
	sift_scpool_append(pool, buf, (uint64) (p - buf));
	return p - buf;
}

static uint64
spill_head_read(SiftScopePool *pool, uint64 pos, SpillHead *h)
{
	uint8		len;
	char		buf[SPILL_HEAD_BYTES];
	WireCur		c;

	sift_scpool_read(pool, pos, 1, &len);
	SIFT_INVARIANT(len <= sizeof(buf), "scope summary: invalid spill header length");
	sift_scpool_read(pool, pos + 1, len, buf);
	wire_cur(&c, buf, len);
	h->prev.file = (int64) wire_get_var(&c) - 1;
	h->prev.off = wire_get_var(&c);
	h->nmonths = wire_get_var(&c);
	h->nexcl_months = wire_get_var(&c);
	h->raw_bytes = wire_get_var(&c);
	h->comp_bytes = wire_get_var(&c);
	SIFT_INVARIANT(!c.bad && c.p == c.end, "scope summary: damaged spill header");
	return pos + 1 + len;
}

static void
unspill_months(SiftScopeBuild *b, KeyAcc *k)
{
	SpillHead	h;
	uint32	   *dir;
	char	   *cubes,
			   *cube_at;
	uint32		ntotal;
	uint64		pos;

	SIFT_INVARIANT(b->spills_open && k->spill.file >= 0, "scope summary: could not seek the spill pool");
	pos = spill_head_read(&b->spills, (uint64) k->spill.off, &h);
	SIFT_INVARIANT(h.nexcl_months == 0 || k->excl != NULL, "scope summary: spilled excl cubes without KeyExclAcc");
	ntotal = h.nmonths + h.nexcl_months;
	dir = palloc(sizeof(uint32) * 2 * ntotal);
	cubes = cube_at = palloc(h.raw_bytes);
	sift_scpool_read(&b->spills, pos, sizeof(uint32) * 2 * ntotal, dir);
	pos += sizeof(uint32) * 2 * ntotal;
	if (h.comp_bytes > 0)
	{
		char	   *packed = palloc(h.comp_bytes);

		sift_scpool_read(&b->spills, pos, h.comp_bytes, packed);
		SIFT_INVARIANT(sift_colz_decompress(spill_codec(), packed, h.comp_bytes, cubes, h.raw_bytes),
					   "scope summary: damaged spill frame");
		pfree(packed);
	}
	else
		sift_scpool_read(&b->spills, pos, h.raw_bytes, cubes);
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
	if (!b->spills_open)
	{
		const uint64 lim = Max(b->l1pool.limit, (uint64) SIFT_SCOPE_SPILL_BLK * 2);

		sift_scpool_init_blk(&b->spills, b->run_cx, lim, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS);
		b->spills_open = true;
	}
	k->spill.file = 0;
	k->spill.off = (off_t) b->spills.len;
	head_len = spill_head_write(&b->spills, &h);
	sift_scpool_append(&b->spills, dir, sizeof(uint32) * 2 * ntotal);
	sift_scpool_append(&b->spills, body, body_len);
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
	const bool	spill = sift_sbld_l1_meas_only(b) || sift_sbld_track_pcontrib(b);

	if (sift_sbld_track_pcontrib(b) && k->open_part_id != 0)
		sift_sbld_pcontrib_flush_key(b, k);
	b->stats.l2_spills++;
	b->stats.l2_spill_bytes += spill ? spill_l2_months(b, k) : k->est_l2m;
	k->l2_from_l1 = !spill;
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
	const bool	spill = sift_sbld_track_pcontrib(b) ||
		(sift_sbld_l1_meas_only(b) &&
		 (sift_shape_needs_pcontrib(b->spec.shape) || k->spill.file >= 0));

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
	return !(temp_file_limit == 0 && (sift_sbld_l1_meas_only(b) || sift_sbld_track_pcontrib(b)));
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
	return limit / 4;
}

/* The most the keys may be admitted to so that what eviction adds past it stays within room */
static inline Size
evict_admit(Size room)
{
	return room / 5 * 4;
}

static inline Size
acc_limit_floor(const SiftScopeBuild *b)
{
	return Min(b->env_cap / 2, (Size) (512 * 1024));
}

/*
 * What the envelope of the build leaves the builder beside what the owner holds there (the pairs, the scan, the output): of its soft limit, where the
 * build spills, or of its whole budget with temp_file_limit = 0, where nothing spills and the pools fail past their budget
 */
static Size
envelope_room(const SiftScopeBuild *b, Size used)
{
	SiftMemTracker *env = b->spec.envelope;
	Size		limit,
				outside;

	if (env == NULL)
		return SIZE_MAX;
	limit = temp_file_limit == 0 ? env->budget : env->soft_limit;
	outside = sift_mem_used(env);
	outside = outside > used ? outside - used : 0;
	return limit > outside ? limit - outside : 0;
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

	b->env_cap = Min(b->budget, room);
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

	return acc >= b->acc_limit || (total >= sift_sbld_hard_cap(b) && acc >= acc_limit_floor(b));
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

static bool
sbld_cut_needed(const SiftScopeBuild *b, bool can_cut, Size cut_cap)
{
	return can_cut && acc_cx_allocated(b) > cut_cap && MemoryContextMemAllocated(b->mcxt, true) > sift_sbld_hard_cap(b);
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

		if (fit_l2(b, room))
		{
			evicted = true;
			room = evict_room(b);
		}
		while ((b->open_live > room || (!can_drop_l2 && b->open_live + b->l2m_live > room)) && flush_largest_open(b))
		{
			evicted = true;
			if (fit_l2(b, evict_room(b)))
				room = evict_room(b);
			/* Materializing compact l1_rows into L2 cubes can inflate acc_cx past acc_limit; drop L2 or bail to run_cut (O(1 key) peak). */
			if (sbld_cut_needed(b, can_cut, cut_cap))
			{
				b->stats.peak_live = Max(b->stats.peak_live, b->live);
				return true;
			}
			room = evict_room(b);
		}
		if (!fit_l2(b, room) && !evicted)
			break;
	}
	if ((b->live > b->acc_room || sift_sbld_over_budget(b)) && !cut_frees(b))
		while (b->live > (b->acc_room * 3) / 4 && (flush_largest_open(b) || (can_drop_l2 && drop_largest_l2(b))))
			if (sbld_cut_needed(b, can_cut, cut_cap))
				break;
	b->stats.peak_live = Max(b->stats.peak_live, b->live);
	return b->live > b->acc_room || sbld_cut_needed(b, can_cut, cut_cap);
}

/* ---------------------------------------------------------------------------
 * 1c. Compact open-L1 row buffer (defers per-month/per-day struct blowup)
 * ------------------------------------------------------------------------- */

/* When a key's raw row buffer reaches the fold limit, materialize it into its level-1 node */

void
sift_sbld_ensure_excl(const SiftScopeBuild *b, KeyAcc *k)
{
	if (k->excl == NULL)
	{
		MemoryContext cx = CurrentMemoryContext == b->acc_cx ? b->excl_cx : CurrentMemoryContext;

		k->excl = MemoryContextAllocZero(cx, sizeof(KeyExclAcc));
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
sift_sbld_fold_members(SiftScopeBuild *b, const SiftScopeRows *rows, const SiftScopeDictMap *map,
					   const SiftMemberRun *runs, uint32 nruns, uint32 nuniq)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	const bool	l1_meas = sift_sbld_l1_meas_only(b);
	const bool	rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
	MemoryContext old;
	SiftMemberFold *folds;

	if (b->fold_cx == NULL)
		b->fold_cx = sift_mem_allocset_create(b->mcxt, "scope member folds");
	else
		MemoryContextReset(b->fold_cx);
	old = MemoryContextSwitchTo(b->fold_cx);
	folds = MemoryContextAllocZero(b->fold_cx, sizeof(*folds) * nuniq);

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
sift_sbld_free_member_folds(SiftScopeBuild *b)
{
	if (b->fold_cx != NULL)
		MemoryContextReset(b->fold_cx);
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
		SiftMeasMask valid_mask,
					skip_mask;
		uint32		hdr_word;
		uint16		dim_mask,
					hdr_flags;
		SiftScopeRows sr = {0};
		bool		has_t;

		wire_get_bytes(&c, &valid_mask, sizeof(valid_mask));
		wire_get_bytes(&c, &skip_mask, sizeof(skip_mask));
		wire_get_bytes(&c, &hdr_word, sizeof(hdr_word));
		dim_mask = (uint16) (hdr_word & 0xFFFFU);
		hdr_flags = (uint16) (hdr_word >> 16);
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
			if (sift_mm_test(skip_mask, m))
				continue;
			if (sift_mm_test(valid_mask, m))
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
