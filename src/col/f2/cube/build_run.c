/*
 * col/f2/cube/build_run.c - the keys of a run of a summary build (build_int.h) and its cut. When the keys still hold more than the run's room after eviction,
 * between two granules or two keys of one, each flushes its open node and writes a raw record to the run pool, in the order of the ordinals: its level-2
 * accumulators as they are, its spill and the level-1 nodes it flushed, the arrivals counted from the start of the run. The build starts again with no key; the
 * level-0 and level-1 pools, the slices, the homes and the entity months go on. The end merges the runs a record at a time, as many at once as the cache of the
 * pool holds, and folds the records of a key into one, which it lays out as it does a key of a build that cut no run (build_end.c).
 */
/* check-memory: allow-allocs the keys and the run offsets of one build, which the budget bounds */
#include "core/host.h"
#include "core/progress.h"
#include "core/bounds.h"
#include "storage/fd.h"

#include "core/granule_rows.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/kept.h"

#define RUN_POOL_BLK	(32 * 1024)

typedef struct RawHead
{
	uint32		ord;
	uint32		len;
} RawHead;

typedef struct RawKey
{
	uint64		member_total;
	SpillAt		spill;
	uint32		narrivals;
	uint32		spill_arrival;
	uint32		nnodes;
	bool		has_null_time;
	bool		l2_from_l1;
	bool		has_excl;
} RawKey;

/* The runs [first, first + n) of the pool, read at once: the head of the record of each, ord UINT32_MAX past its last */
typedef struct RawCursors
{
	SiftScopeSection sec;
	uint64	   *off;
	uint64	   *end;
	RawHead    *head;
	uint32		n;
} RawCursors;

struct SiftSbldRawIter
{
	RawCursors	c;
};

typedef struct RawRd
{
	const char *p;
	const char *end;
} RawRd;

static uint64
sbld_pool_limit(const SiftScopeBuild *b)
{
	const uint64 def = Max(temp_file_limit == 0 ? b->budget : b->room / 8, (uint64) BLCKSZ);

	if (temp_file_limit != 0 && b->spec.pool_limit > 0)
		return Max(Min(b->spec.pool_limit, def), (uint64) BLCKSZ);
	return def;
}

static uint64
sbld_merge_pool_limit(const SiftScopeBuild *b)
{
	return Max(sbld_pool_limit(b), b->budget);
}

/* The runs one merge reads: one block of the pool each, as many as the merge budget holds beside its write buffer, and at least two */
static uint32
merge_fan_in(const SiftScopeBuild *b)
{
	return Max(2, sift_scpool_read_slots(sbld_merge_pool_limit(b), RUN_POOL_BLK));
}

static void
raw_pool_init(SiftScopeBuild *b, SiftScopePool *p)
{
	const uint64 pool_limit = sbld_merge_pool_limit(b);

	sift_scpool_init_blk(p, b->run_cx, pool_limit, RUN_POOL_BLK, merge_fan_in(b));
	sift_scpool_attach_budget(p, b->pool_budget);
}

/* What the build keeps across runs, in run_cx: the pools of level 0 and 1 and the slices, the homes, which take an eighth of the room each, and the entity months, an eighth */
void
sift_sbld_state_begin(SiftScopeBuild *b)
{
	uint64		pool_limit;

	b->room = sift_sbld_room(b, sift_mem_used(&b->mem));
	pool_limit = sbld_pool_limit(b);
	b->local_pool_budget = (SiftScopePoolBudget) {.limit = b->room};
	b->pool_budget = b->spec.pool_budget != NULL ? b->spec.pool_budget : &b->local_pool_budget;
	if (b->pool_budget->live_cx == NULL)
		b->pool_budget->live_cx = b->mcxt;
	sift_scpool_init(&b->l0pool, b->run_cx, pool_limit);
	sift_scpool_init_entries(&b->entries_pool, b->run_cx);
	if (temp_file_limit == 0)
		b->entries_pool.limit = Max(b->budget, b->entries_pool.limit);
	sift_scpool_init_blk(&b->l1pool, b->run_cx, pool_limit, SIFT_SCOPE_SPILL_BLK, 1);
	sift_scpool_attach_budget(&b->l0pool, b->pool_budget);
	sift_scpool_attach_budget(&b->entries_pool, b->pool_budget);
	sift_scpool_attach_budget(&b->l1pool, b->pool_budget);
	if (b->spec.flags & SIFT_SMETA_CLUSTERED)
		sift_homes_init(&b->homes, b->run_cx, b->pool_budget);
	if (b->spec.key_shard_id == 0)
		sift_mpost_init(&b->mpost, b->run_cx, b->pool_budget);
	if (b->spec.flags & SIFT_SMETA_ENTITY_MONTH)
	{
		b->em = sift_em_begin(b->run_cx, b->spec.shape, b->spec.bin_cut, b->room / 8, b->spec.nrows);
		if (b->spec.em_dropped != NULL)
			sift_em_share(b->em, b->spec.em_dropped, b->spec.em_hll);
		if (b->spec.key_shard_n > 1)
			sift_em_set_shard(b->em, b->spec.key_shard_id, b->spec.key_shard_n);
	}
	raw_pool_init(b, &b->raw[0]);
	b->run_cb.func = sift_scope_build_run_reset_cb;
	b->run_cb.arg = b;
	MemoryContextRegisterResetCallback(b->run_cx, &b->run_cb);
	sift_sbld_run_begin(b);
}

bool
sift_scope_build_em_live(const SiftScopeBuild *b)
{
	return b != NULL && sift_em_live(b->em);
}

/* The state of a run, in acc_cx: the keys its granules touch and the nodes they flush */
void
sift_sbld_run_begin(SiftScopeBuild *b)
{
	MemoryContext old = MemoryContextSwitchTo(b->acc_cx);

	b->key_index = key_index_create(b->acc_cx, KEYS_INIT, NULL);
	b->excl_cx = SlabContextCreate(b->acc_cx, "scope summary build excluded rows", SIFT_MEM_EXACT_BLOCK, sizeof(KeyExclAcc));
	b->nactive = 0;
	b->capkeys = KEYS_INIT;
	b->keys = palloc(sizeof(KeyAcc *) * b->capkeys);
	b->open_size = palloc0(sizeof(Size) * b->capkeys);
	b->l2m_size = palloc0(sizeof(Size) * b->capkeys);
	sift_mheap_init(&b->open, b->capkeys, b->open_size);
	sift_mheap_init(&b->open_small, b->capkeys, b->open_size);
	sift_mheap_init(&b->l2m_heap, b->capkeys, b->l2m_size);
	b->live = b->open_live = b->l2m_live = 0;
	b->nodes = NULL;
	b->nnodes = b->capnodes = 0;
	b->run_granules = 0;
	MemoryContextSwitchTo(old);
}

/* Room for one more key in the arrays the run indexes by key */
static void
keys_grow(SiftScopeBuild *b)
{
	const uint32 cap = b->capkeys * 2;

	b->keys = repalloc(b->keys, sizeof(KeyAcc *) * cap);
	b->open_size = repalloc0(b->open_size, sizeof(Size) * b->capkeys, sizeof(Size) * cap);
	b->l2m_size = repalloc0(b->l2m_size, sizeof(Size) * b->capkeys, sizeof(Size) * cap);
	sift_mheap_grow(&b->open, cap, b->open_size);
	sift_mheap_grow(&b->open_small, cap, b->open_size);
	sift_mheap_grow(&b->l2m_heap, cap, b->l2m_size);
	b->capkeys = cap;
}

KeyAcc *
sift_sbld_key_new(const SiftScopeBuild *b, uint32 ord)
{
	KeyAcc	   *k = palloc0(sizeof(*k));

	/* MEM[MEM-SCOPE-09]: key ring heap headers only until a row arrives (nrings * 24 B; was 1,040 B) */
	k->ring = palloc0(sizeof(SiftTopKHeap) * b->nrings);
	for (uint32 q = 0; q < b->nrings; q++)
		k->ring[q] = (SiftTopKHeap) {.depth = b->depth[q],.order = b->ring_order};
	k->ord = ord;
	k->scope_key = sift_spm_key_of(b->pm, ord);
	k->spill.file = -1;
	sift_scube_init_group(&k->l1_all, sift_sbld_l1_shape(b));
	sift_scube_init_group(&k->l2_all, b->spec.shape);
	sift_smonth_init(&k->l1_months);
	sift_smonth_init(&k->l2_months);
	sift_sday_init(&k->l1_days);
	sift_sday_init(&k->l2_days);
	return k;
}

KeyAcc *
sift_sbld_key_acc(SiftScopeBuild *b, uint32 ord)
{
	bool		found;
	KeyIndexEntry *e = key_index_insert(b->key_index, ord, &found);

	if (found)
		return b->keys[e->idx];
	if (b->nactive == b->capkeys)
		keys_grow(b);
	e->idx = b->nactive++;
	b->keys[e->idx] = sift_sbld_key_new(b, ord);
	b->keys[e->idx]->idx = e->idx;
	if (b->nruns > 0 && !sift_sbld_l1_meas_only(b))
		b->keys[e->idx]->l2_from_l1 = true;
	return b->keys[e->idx];
}

#define RING_ADAPT_KEYS		16
#define RING_BIG_KEY_ROWS	2000
#define RING_DEPTH_EXTRA	12
#define SIFT_SCOPE_POOL_INLINE_MAX	(UINT64CONST(32) << 20)

/* STOR[STOR-SCOPE-02]: ring depth at keys >= 16: ring 0 32 or 16, extras 12 (12 B*depth*keys) */
uint32
sift_scope_ring_depth(const SiftScopeBuildSpec *spec, uint32 nkeys, uint32 ring)
{
	if (spec->topk != 0)
		return spec->topk;
	if (spec->nrows == 0 || nkeys < RING_ADAPT_KEYS)
		return SIFT_SCOPE_TOPK_CAP;
	if (ring > 0)
		return RING_DEPTH_EXTRA;
	return spec->nrows / nkeys >= RING_BIG_KEY_ROWS ? 32 : 16;
}

uint64
sift_scope_inline_pool_cap(uint64 maint_eighth)
{
	const uint64 max_cap = (uint64) SIFT_MEM_POOL_MAX_INLINE;
	const uint64 lim = (uint64) sift_limit(scope_pool_inline, SIFT_SCOPE_POOL_INLINE);
	const uint64 capped = temp_file_limit != 0 ? Min(maint_eighth, SIFT_SCOPE_POOL_INLINE_MAX) : maint_eighth;
	const uint64 floor = Min((uint64) SIFT_SCOPE_POOL_INLINE, Max(maint_eighth * 4, (uint64) BLCKSZ));
	const uint64 raw = lim != SIFT_SCOPE_POOL_INLINE ? lim : Max(floor, capped);

	return Min(raw, max_cap);
}

/* A key of one row: its accumulator, the leaves of its two cubes and, with a time leaf, a month cube and a day at each level */
Size
sift_scope_build_key_bytes(SiftScopeShape shape, bool timed)
{
	const Size	leaves = sizeof(SiftScopeLeafAgg) * shape.nmeas;

	return sizeof(KeyAcc) + 2 * leaves + (timed ? 2 * (sizeof(SiftScopeMonthEntry) + leaves + sizeof(SiftScopeDayEntry)) : 0);
}

bool
sift_scope_build_reports_granule(const SiftScopeBuild *b, uint32 gidx)
{
	return b->spec.key_shard_n <= 1 || (gidx % b->spec.key_shard_n) == b->spec.key_shard_id;
}

void
sift_sbld_cut_if_full(SiftScopeBuild *b)
{
	if (b->nactive == 0 || !sift_sbld_runs_allowed(b))
		return;
	b->stats.peak_live = Max(b->stats.peak_live, b->live);
	if (b->live < b->acc_room && !sift_sbld_over_budget(b))
		return;
	if (sift_sbld_evict_if_over(b) ||
		(MemoryContextMemAllocated(b->mcxt, true) > b->budget + b->budget / 4 &&
		 MemoryContextMemAllocated(b->acc_cx, true) >= Min(b->budget / 2, (Size) (512 * 1024))))
		sift_sbld_run_cut(b);
}

bool
sift_sbld_runs_allowed(const SiftScopeBuild *b)
{
	return b->mask == NULL && b->spec.slice_base == 0 && temp_file_limit != 0;
}

/* ---------------------------------------------------------------------------
 * 1. The record of a key
 * ------------------------------------------------------------------------- */

static uint32
len_open(StringInfo out)
{
	const uint32 at = out->len;

	appendBinaryStringInfo(out, &at, sizeof(uint32));
	return at;
}

static void
len_close(StringInfo out, uint32 at)
{
	const uint32 len = out->len - at - sizeof(uint32);

	memcpy(out->data + at, &len, sizeof(len));
}

static void
put_u32(StringInfo out, uint32 v)
{
	appendBinaryStringInfo(out, &v, sizeof(v));
}

static void
put_cube(StringInfo out, const SiftScopeCubeAcc *c)
{
	const uint32 at = len_open(out);

	sift_scube_dump(out, c);
	len_close(out, at);
}

void
sift_key_tables_put(StringInfo out, const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days)
{
	uint32		at;

	put_cube(out, all);
	put_u32(out, months->n);
	for (uint32 i = 0; i < months->n; i++)
	{
		put_u32(out, (uint32) months->e[i].month_id);
		put_cube(out, &months->e[i].cube);
	}
	at = len_open(out);
	sift_l1_days_write(days, out);
	len_close(out, at);
}

static void
put_rings(StringInfo out, const SiftTopKHeap *ring, uint32 nrings)
{
	for (uint32 q = 0; q < nrings; q++)
	{
		const uint8 dropped = ring[q].dropped;

		put_u32(out, ring[q].n);
		appendBinaryStringInfo(out, &dropped, sizeof(dropped));
		appendBinaryStringInfo(out, &ring[q].excl_bits, sizeof(ring[q].excl_bits));
		appendBinaryStringInfo(out, ring[q].e, sizeof(SiftScopeNewest) * ring[q].n);
	}
}

static void
put_mmap(StringInfo out, const SiftMonthMapAcc *m)
{
	put_u32(out, m->n);
	for (uint32 i = 0; i < m->n; i++)
	{
		put_u32(out, (uint32) m->e[i].month_id);
		put_u32(out, m->e[i].n);
		appendBinaryStringInfo(out, m->e[i].ord, sizeof(uint32) * m->e[i].n);
	}
}

/* The record of a key whose open node is flushed, and its nodes (plus optional final node) */
static void
put_key(const SiftScopeBuild *b, const KeyAcc *k, const NodeRec *nodes, uint32 nnodes, const NodeRec *extra, StringInfo out)
{
	const uint32 total_nodes = nnodes + (extra != NULL ? 1 : 0);
	const RawKey rk = {.member_total = k->member_total,.spill = k->spill,.narrivals = k->narrivals,.spill_arrival = k->spill_arrival,
		.nnodes = total_nodes,.has_null_time = k->has_null_time,.l2_from_l1 = k->l2_from_l1,.has_excl = k->excl != NULL};

	appendBinaryStringInfo(out, &rk, sizeof(rk));
	if (nnodes > 0)
		appendBinaryStringInfo(out, nodes, sizeof(NodeRec) * nnodes);
	if (extra != NULL)
		appendBinaryStringInfo(out, extra, sizeof(NodeRec));
	sift_key_tables_put(out, &k->l2_all, &k->l2_months, &k->l2_days);
	if (k->excl != NULL)
		sift_key_tables_put(out, &k->excl->all, &k->excl->months, &k->excl->days);
	put_rings(out, k->ring, b->nrings);
	put_mmap(out, &k->mmap);
}

static void
rd(RawRd *r, void *dst, Size n)
{
	SIFT_INVARIANT((Size) (r->end - r->p) >= n, "scope build: a damaged run record");
	memcpy(dst, r->p, n);
	r->p += n;
}

static uint32
rd_u32(RawRd *r)
{
	uint32		v;

	rd(r, &v, sizeof(v));
	return v;
}

static const char *
rd_blob(RawRd *r, uint32 *len)
{
	const char *p;

	*len = rd_u32(r);
	SIFT_INVARIANT((Size) (r->end - r->p) >= *len, "scope build: a damaged run record");
	p = r->p;
	r->p += *len;
	return p;
}

static void
fold_cube(RawRd *r, SiftScopeCubeAcc *dst)
{
	uint32		len;
	const char *p = rd_blob(r, &len);
	SiftScopeCubeAcc c;

	SIFT_INVARIANT(sift_scube_undump(p, len, &c), "scope build: a damaged cube in a run record");
	sift_scube_merge(dst, &c, NULL);
	sift_scube_free(&c);
}

static void
fold_tables(SiftScopeShape shape, RawRd *r, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days)
{
	uint32		nmonths,
				len;
	const char *p;

	fold_cube(r, all);
	nmonths = rd_u32(r);
	for (uint32 i = 0; i < nmonths; i++)
	{
		const int32 month_id = (int32) rd_u32(r);
		SiftScopeCubeAcc c;

		p = rd_blob(r, &len);
		SIFT_INVARIANT(sift_scube_undump(p, len, &c), "scope build: a damaged month cube in a run record");
		sift_smonth_merge_cube(months, shape, month_id, &c, NULL);
		sift_scube_free(&c);
	}
	p = rd_blob(r, &len);
	SIFT_INVARIANT(sift_l1_days_read(p, len, days), "scope build: damaged days in a run record");
}

const char *
sift_key_tables_fold(const char *p, const char *end, SiftScopeShape shape, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days)
{
	RawRd		r = {p, end};

	fold_tables(shape, &r, all, months, days);
	return r.p;
}

static void
fold_rings(const SiftScopeBuild *b, RawRd *r, KeyAcc *k)
{
	for (uint32 q = 0; q < b->nrings; q++)
	{
		const uint32 n = rd_u32(r);
		uint8		dropped;
		uint64		excl_bits;

		rd(r, &dropped, sizeof(dropped));
		rd(r, &excl_bits, sizeof(excl_bits));
		for (uint32 i = 0; i < n; i++)
		{
			SiftScopeNewest e;

			rd(r, &e, sizeof(e));
			sift_topk_offer_excl(&k->ring[q], e.time, e.gidx, e.row_ord, (excl_bits >> i) & 1);
		}
		k->ring[q].dropped |= dropped != 0;
	}
}

static void
fold_mmap(RawRd *r, KeyAcc *k, uint32 base)
{
	const uint32 n = rd_u32(r);

	for (uint32 i = 0; i < n; i++)
	{
		const int32 month_id = (int32) rd_u32(r);
		const uint32 nord = rd_u32(r);

		for (uint32 j = 0; j < nord; j++)
			sift_mmap_add(&k->mmap, month_id, base + rd_u32(r));
	}
}

/*
 * Folds the record of a run into k, its nodes appended to *nodes: the spilled months and those of a key that dropped them are read back from that run's nodes,
 * whose arrivals then follow those of the runs before
 */
static void
fold_key(SiftScopeBuild *b, KeyAcc *k, RawRd *r, const SiftScopeSection *l1_sec, SiftScopePool *nodes)
{
	RawKey		rk;
	SiftScopeSection run_nodes;

	sift_phase_visit(sift_resource_id(scope_build_windows, fold_key_visits, count));
	rd(r, &rk, sizeof(rk));
	run_nodes = (SiftScopeSection) {.p = r->p, .len = (uint64) rk.nnodes * sizeof(NodeRec)};
	SIFT_INVARIANT(run_nodes.len <= (uint64) (r->end - r->p), "scope build: damaged nodes in run");
	r->p += run_nodes.len;
	fold_tables(b->spec.shape, r, &k->l2_all, &k->l2_months, &k->l2_days);
	if (rk.has_excl)
	{
		sift_sbld_ensure_excl(b, k);
		fold_tables(b->spec.shape, r, &k->excl->all, &k->excl->months, &k->excl->days);
	}
	fold_rings(b, r, k);
	fold_mmap(r, k, k->narrivals);
	SIFT_INVARIANT(r->p == r->end, "scope build: a run record longer than its key");
	k->member_total += rk.member_total;
	k->has_null_time |= rk.has_null_time;
	if (rk.spill.file >= 0)
	{
		k->spill = rk.spill;
		k->spill_arrival = rk.spill_arrival;
		sift_sbld_unspill(b, k, l1_sec, &run_nodes, rk.nnodes);
	}
	if (rk.l2_from_l1)
		sift_sbld_l2_from_nodes(b, k, l1_sec, &run_nodes, rk.nnodes);
	for (uint32 j = 0; j < rk.nnodes; j++)
	{
		NodeRec		node = sift_sbld_node_at(&run_nodes, j);

		node.first_arrival += k->narrivals;
		sift_scpool_append(nodes, &node, sizeof(node));
	}
	k->narrivals += rk.narrivals;
}

/* ---------------------------------------------------------------------------
 * 2. The runs
 * ------------------------------------------------------------------------- */

static uint64
run_start(const SiftScopeBuild *b, uint32 i)
{
	return i == 0 ? 0 : b->run_end[i - 1];
}

/* Each key of the run writes its record, in the order of the ordinals, with its nodes (one key at a time in flush_cx) */
static void
run_write(SiftScopeBuild *b)
{
	MemoryContext old = MemoryContextSwitchTo(b->acc_cx);
	MemoryContext flush_cx = sift_mem_allocset_exact_create(b->acc_cx, "scope run write key");
	SiftScopePool *pool = &b->raw[b->raw_at];
	uint32		n = 0;

	qsort(b->keys, b->nactive, sizeof(KeyAcc *), sift_sbld_key_ord_cmp);
	if (b->nnodes > 1)
		qsort(b->nodes, b->nnodes, sizeof(NodeRec), sift_sbld_node_arrival_cmp);
	for (uint32 i = 0; i < b->nactive; i++)
	{
		KeyAcc	   *k = b->keys[i];
		const uint32 first = n;
		NodeRec		extra;
		bool		has_extra = false;
		StringInfoData rec;
		RawHead		h;

		while (n < b->nnodes && b->nodes[n].pm_ord == k->ord)
			n++;
		MemoryContextSwitchTo(flush_cx);
		if (k->nrefs > 0)
		{
			StringInfoData blk;

			b->evictions++;
			sift_sbld_encode_l1_node(b, k, &extra, &blk);
			extra.block_off = b->l1pool.len;
			sift_scpool_append(&b->l1pool, blk.data, blk.len);
			sift_sbld_fold_l1_to_l2(b, k);
			sift_sbld_release_open_l1(k);
			k->first_arrival = k->narrivals;
			has_extra = true;
		}
		if (sift_sbld_track_pcontrib(b) && k->open_part_id != 0)
			sift_sbld_pcontrib_flush_key(b, k);
		/* Drop/spill L2 months & days before serializing the run so days are rebuilt from L1 and months stay compressed. */
		if (k->l2_months.n > 0 || k->l2_days.n > 0 ||
			(k->excl != NULL && (k->excl->months.n > 0 || k->excl->days.n > 0)))
			sift_sbld_drop_l2_run(b, k);
		initStringInfo(&rec);
		put_key(b, k, b->nodes + first, n - first, has_extra ? &extra : NULL, &rec);
		h = (RawHead) {k->ord, rec.len};
		sift_scpool_append(pool, &h, sizeof(h));
		sift_scpool_append(pool, rec.data, rec.len);
		MemoryContextReset(flush_cx);
	}
	SIFT_INVARIANT(n == b->nnodes, "scope build: a run has nodes of no key");
	MemoryContextSwitchTo(b->acc_cx);
	MemoryContextDelete(flush_cx);
	if (b->nruns == b->capruns)
	{
		b->capruns = Max(b->capruns * 2, 8);
		b->run_end = b->run_end == NULL ? MemoryContextAlloc(b->run_cx, sizeof(uint64) * b->capruns) : repalloc(b->run_end, sizeof(uint64) * b->capruns);
	}
	b->run_end[b->nruns++] = pool->len;
	b->stats.runs++;
	MemoryContextSwitchTo(old);
}

void
sift_sbld_run_cut(SiftScopeBuild *b)
{
	b->stats.split_granules += b->in_granule;
	b->stats.between_granules += !b->in_granule;
	(void) sift_sbld_room(b, sift_mem_used(&b->mem));
	run_write(b);
	sift_mem_reset_release(b->acc_cx);
	sift_sbld_run_begin(b);
	sift_sbld_measure(b);
}

static void
cursor_head(RawCursors *c, uint32 i)
{
	if (c->off[i] < c->end[i])
		sift_scope_bytes_read(&c->sec, c->off[i], sizeof(RawHead), &c->head[i]);
	else
		c->head[i].ord = UINT32_MAX;
}

static void
cursors_open(const SiftScopeBuild *b, RawCursors *c, uint32 first, uint32 n)
{
	c->sec = sift_scpool_section(&b->raw[b->raw_at]);
	c->n = n;
	c->off = palloc(sizeof(uint64) * n);
	c->end = palloc(sizeof(uint64) * n);
	c->head = palloc(sizeof(RawHead) * n);
	for (uint32 i = 0; i < n; i++)
	{
		c->off[i] = run_start(b, first + i);
		c->end[i] = b->run_end[first + i];
		cursor_head(c, i);
	}
}

static void
cursors_close(RawCursors *c)
{
	pfree(c->off);
	pfree(c->end);
	pfree(c->head);
}

/* The run whose record is next: the least ordinal, of the earliest run; UINT32_MAX past the last */
static uint32
cursors_min(const RawCursors *c)
{
	uint32		at = UINT32_MAX,
				ord = UINT32_MAX;

	for (uint32 i = 0; i < c->n; i++)
		if (c->head[i].ord < ord)
		{
			ord = c->head[i].ord;
			at = i;
		}
	return at;
}

/* The record of run i and the head of the next */
static const char *
cursor_take(RawCursors *c, uint32 i, char **owned)
{
	const char *p = sift_scope_bytes_view(&c->sec, c->off[i] + sizeof(RawHead), c->head[i].len, owned);

	c->off[i] += sizeof(RawHead) + c->head[i].len;
	return p;
}

/* Fold a spill-free RawKey record into k during runs_merge_level without touching l1_sec */
static bool
fold_raw_for_merge(SiftScopeBuild *b, KeyAcc *k, RawRd *r, NodeRec **nodes, uint32 *nnodes, uint32 *capnodes)
{
	RawKey		rk;
	SiftScopeSection run_nodes;

	rd(r, &rk, sizeof(rk));
	if (rk.spill.file >= 0)
		return false;
	run_nodes = (SiftScopeSection) {.p = r->p, .len = (uint64) rk.nnodes * sizeof(NodeRec)};
	SIFT_INVARIANT(run_nodes.len <= (uint64) (r->end - r->p), "scope build: damaged nodes in run");
	r->p += run_nodes.len;
	fold_tables(b->spec.shape, r, &k->l2_all, &k->l2_months, &k->l2_days);
	if (rk.has_excl)
	{
		sift_sbld_ensure_excl(b, k);
		fold_tables(b->spec.shape, r, &k->excl->all, &k->excl->months, &k->excl->days);
	}
	fold_rings(b, r, k);
	fold_mmap(r, k, k->narrivals);
	SIFT_INVARIANT(r->p == r->end, "scope build: a run record longer than its key");
	k->member_total += rk.member_total;
	k->has_null_time |= rk.has_null_time;
	k->l2_from_l1 |= rk.l2_from_l1;
	if (rk.nnodes > 0)
	{
		if (*nnodes + rk.nnodes > *capnodes)
		{
			*capnodes = Max(*capnodes * 2, *nnodes + rk.nnodes);
			*nodes = *nodes == NULL ? palloc(sizeof(NodeRec) * (*capnodes)) : repalloc(*nodes, sizeof(NodeRec) * (*capnodes));
		}
		for (uint32 j = 0; j < rk.nnodes; j++)
		{
			NodeRec		node = sift_sbld_node_at(&run_nodes, j);

			node.first_arrival += k->narrivals;
			(*nodes)[(*nnodes)++] = node;
		}
	}
	k->narrivals += rk.narrivals;
	return true;
}

static void
emit_merged_key(const SiftScopeBuild *b, SiftScopePool *next, const KeyAcc *k, const NodeRec *nodes, uint32 nnodes)
{
	StringInfoData rec;
	RawHead		h;

	initStringInfo(&rec);
	put_key(b, k, nodes, nnodes, NULL, &rec);
	h = (RawHead) {k->ord, rec.len};
	sift_scpool_append(next, &h, sizeof(h));
	sift_scpool_append(next, rec.data, rec.len);
	pfree(rec.data);
}

/* Runs of fan at a time merged into one each, folding same-ordinal spill-free records */
static void
runs_merge_level(SiftScopeBuild *b, uint32 fan)
{
	SiftScopePool *next = &b->raw[1 - b->raw_at];
	MemoryContext merge_cx = sift_mem_allocset_exact_create(b->run_cx, "scope run merge key");
	uint32		nruns = 0;

	raw_pool_init(b, next);
	for (uint32 first = 0; first < b->nruns; first += fan)
	{
		RawCursors	c;
		uint32		i;

		cursors_open(b, &c, first, Min(fan, b->nruns - first));
		while ((i = cursors_min(&c)) != UINT32_MAX)
		{
			const uint32 ord = c.head[i].ord;
			uint32		cnt = 0;

			for (uint32 j = i; j < c.n; j++)
				if (c.head[j].ord == ord)
					cnt++;
			if (cnt == 1)
			{
				const RawHead h = c.head[i];

				CHECK_FOR_INTERRUPTS();
				sift_scpool_append_section(next, &c.sec, c.off[i], sizeof(h) + h.len);
				c.off[i] += sizeof(h) + h.len;
				cursor_head(&c, i);
			}
			else
			{
				MemoryContext old = MemoryContextSwitchTo(merge_cx);
				KeyAcc	   *k = NULL;
				NodeRec    *nodes = NULL;
				uint32		nnodes = 0,
							capnodes = 0;

				for (uint32 j = i; j < c.n; j++)
				{
					while (c.head[j].ord == ord)
					{
						const RawHead h = c.head[j];
						char	   *owned;
						const uint64 off = c.off[j];
						const char *p = cursor_take(&c, j, &owned);
						RawRd		r = {p, p + h.len};

						CHECK_FOR_INTERRUPTS();
						if (k == NULL)
							k = sift_sbld_key_new(b, ord);
						if (!fold_raw_for_merge(b, k, &r, &nodes, &nnodes, &capnodes))
						{
							if (k->narrivals > 0 || nnodes > 0)
							{
								emit_merged_key(b, next, k, nodes, nnodes);
								MemoryContextReset(merge_cx);
								k = NULL;
								nodes = NULL;
								nnodes = capnodes = 0;
							}
							sift_scpool_append_section(next, &c.sec, off, sizeof(h) + h.len);
						}
						if (owned != NULL)
							pfree(owned);
						cursor_head(&c, j);
					}
				}
				if (k != NULL && (k->narrivals > 0 || nnodes > 0))
					emit_merged_key(b, next, k, nodes, nnodes);
				MemoryContextSwitchTo(old);
				MemoryContextReset(merge_cx);
			}
		}
		cursors_close(&c);
		if (!b->spec.partial)
			sift_progress_build_count(Min(first + fan, b->nruns), b->nruns);
		b->run_end[nruns++] = next->len;
	}
	MemoryContextDelete(merge_cx);
	sift_scpool_close(&b->raw[b->raw_at]);
	b->raw_at = 1 - b->raw_at;
	b->nruns = nruns;
	sift_scpool_seal(next);
}

void
sift_sbld_runs_end(SiftScopeBuild *b, StringInfo out)
{
	const uint32 fan = merge_fan_in(b);

	if (b->nactive > 0)
		run_write(b);
	sift_mem_reset_release(b->acc_cx);
	sift_sbld_run_begin(b);
	sift_scpool_seal(&b->raw[b->raw_at]);
	const bool	skip_merge = b->nruns <= 128 && b->raw[b->raw_at].spill.disk_len <= b->budget;

	if (!b->spec.partial && !skip_merge && b->nruns > fan)
		sift_progress_build_phase("spill_merge", b->nruns);
	if (!skip_merge)
		while (b->nruns > fan)
			runs_merge_level(b, fan);
	b->raw[b->raw_at].spill.nslots = Max(b->raw[b->raw_at].spill.nslots, Min(b->nruns, fan));
	sift_sbld_emit(b, out, b->spec.output);
}

SiftSbldRawIter *
sift_sbld_raw_open(const SiftScopeBuild *b)
{
	SiftSbldRawIter *it = palloc(sizeof(*it));

	cursors_open(b, &it->c, 0, b->nruns);
	return it;
}

KeyAcc *
sift_sbld_raw_next(SiftScopeBuild *b, SiftSbldRawIter *it, const SiftScopeSection *l1_sec, SiftScopeSection *nodes, uint32 *nnodes)
{
	uint32		i = cursors_min(&it->c);
	uint32		ord;
	KeyAcc	   *k;
	SiftScopePool *pool = &b->end_work.nodes;

	*nnodes = 0;
	if (i == UINT32_MAX)
		return NULL;
	sift_scpool_init_entries(pool, CurrentMemoryContext);
	if (temp_file_limit == 0)
		pool->limit = b->budget;
	sift_scpool_attach_budget(pool, b->pool_budget);
	ord = it->c.head[i].ord;
	k = sift_sbld_key_new(b, ord);
	for (; i < it->c.n; i++)
		while (it->c.head[i].ord == ord)
		{
			char	   *owned;
			const uint32 len = it->c.head[i].len;
			const char *p = cursor_take(&it->c, i, &owned);
			RawRd		r = {p, p + len};

			fold_key(b, k, &r, l1_sec, pool);
			sift_sbld_time_cut(b, k, false);
			if (owned != NULL)
				pfree(owned);
			cursor_head(&it->c, i);
		}
	*nodes = sift_scpool_section(pool);
	*nnodes = pool->len / sizeof(NodeRec);
	return k;
}

void
sift_sbld_raw_close(SiftSbldRawIter *it)
{
	cursors_close(&it->c);
	pfree(it);
}
