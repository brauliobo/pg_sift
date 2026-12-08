/*
 * test/unit/col/f2/scope/chunk_part_4gb.c - Regression tests for 4 GiB chunk-partitioning cliffs,
 * byte-weighted key-range splits, single-key > max_raw subdivision, non-key-split sections
 * (SEC_SCOPE_L0_SLICE, blocked SEC_SCOPE_TOPK, large footers), incremental chunk_dirty refresh,
 * and bounded parallel-pack window sizing.
 */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/hot_cache.h"
#include "port/pg_crc32c.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static uint64 g_zstd_comp_calls;
static uint64 g_zstd_comp_raw_bytes;
static Size g_mock_maint_budget = (Size) (64 << 20);

static Size
counted_colz_compress(int alg, int level, const void *src, Size src_len, void *dst, Size dst_cap)
{
	if (alg == SIFT_CC_ALG_ZSTD)
	{
		g_zstd_comp_calls++;
		g_zstd_comp_raw_bytes += (uint64) src_len;
	}
	return sift_colz_compress(alg, level, src, src_len, dst, dst_cap);
}

#define sift_colz_compress counted_colz_compress
#include "col/f2/scope/pack_par.c"
#include "col/f2/scope/chunk_pack.c"
#undef sift_colz_compress

volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
volatile sig_atomic_t InterruptPending = false;
int			max_parallel_maintenance_workers = 4;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return g_mock_maint_budget / Max(nparticipants * noperators, 1);
}

bool
sift_par_pool_usable(void)
{
	return false;
}

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

uint32
sift_f2_rel_hash(Relation rel)
{
	(void) rel;
	return 1;
}

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	(void) key;
	(void) len;
	return NULL;
}

bool
sift_scope_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst)
{
	(void) key;
	(void) off;
	(void) len;
	(void) expect_total;
	(void) dst;
	return false;
}

bool
sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len)
{
	(void) key;
	(void) relhash;
	(void) bytes;
	(void) len;
	return false;
}

typedef struct MockPart
{
	SiftPart	part;
	SiftSecDirEntry sec;
	const char *data;
} MockPart;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	const MockPart *mp = (const MockPart *) part;

	return tag == SEC_SCOPE_HDR ? &mp->sec : NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 uint64 off, uint64 len, void *out)
{
	const MockPart *mp = (const MockPart *) part;

	(void) rel;
	(void) sec;
	SIFT_CHECK(off + len <= mp->sec.len);
	memcpy(out, mp->data + off, (size_t) len);
}

static void
si_append(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo((StringInfo) arg, bytes, (int) n);
}

static void
si_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	StringInfo	si = arg;

	memcpy(si->data + off, bytes, (size_t) n);
}

/* ---------------------------------------------------------------------------
 * 1. Synthetic > 4 GiB sparse ScopeStreamLayout tests (no multi-GiB RAM)
 * ------------------------------------------------------------------------- */

typedef struct SparseRegion
{
	uint64		off;
	const char *data;
	uint64		len;
} SparseRegion;

typedef struct SparseObj
{
	SparseRegion regs[16];
	uint32		nregs;
} SparseObj;

static void
sparse_read(void *arg, uint64 off, uint64 len, void *dst)
{
	const SparseObj *o = arg;
	char	   *out = dst;

	memset(out, 0, (size_t) len);
	for (uint32 i = 0; i < o->nregs; i++)
	{
		const SparseRegion *r = &o->regs[i];
		uint64		r_end = r->off + r->len;
		uint64		lo = Max(off, r->off);
		uint64		hi = Min(off + len, r_end);

		if (lo < hi)
			memcpy(out + (lo - off), r->data + (lo - r->off), (size_t) (hi - lo));
	}
}

static void
verify_stream_segs(const ScopeStreamSeg *segs, uint16 nsegs, uint64 start, uint64 end,
				   uint64 max_raw, const char *label)
{
	uint64		pos = start;
	uint64		sum = 0;

	SIFT_CHECKF(nsegs >= 1 && nsegs <= SIFT_SCOPE_CTREE_MAX_CHUNKS,
				"%s: nsegs=%u out of [1..%u]", label, nsegs, SIFT_SCOPE_CTREE_MAX_CHUNKS);
	for (uint16 c = 0; c < nsegs; c++)
	{
		SIFT_CHECKF(segs[c].off == pos,
					"%s: seg %u off=%llu expected %llu",
					label, c, (unsigned long long) segs[c].off, (unsigned long long) pos);
		SIFT_CHECKF(segs[c].len > 0 && segs[c].len <= max_raw,
					"%s: seg %u len=%llu exceeds max_raw=%llu",
					label, c, (unsigned long long) segs[c].len, (unsigned long long) max_raw);
		pos += segs[c].len;
		sum += segs[c].len;
	}
	SIFT_CHECKF(pos == end && sum == end - start,
				"%s: end=%llu sum=%llu expected len=%llu",
				label, (unsigned long long) pos, (unsigned long long) sum, (unsigned long long) (end - start));
}

static void
check_synthetic_over_4gb(void)
{
	const uint64 GiB = UINT64CONST(1) << 30;
	const uint64 MiB = UINT64CONST(1) << 20;
	const uint32 nkeys = 1000;
	const uint64 l0_off = 0;
	const uint64 l0_len = 5 * GiB;
	const uint64 l1_off = l0_off + l0_len;
	const uint64 l1_key0_len = 5 * GiB;
	const uint64 l1_rest_len = 100 * MiB;
	const uint64 l1_payload = l1_key0_len + l1_rest_len;
	const uint64 l1_footer_span = 3 * GiB;
	const uint64 l1_len = l1_payload + l1_footer_span;
	const uint64 topk_off = l1_off + l1_len;
	const uint64 topk_len = 5 * GiB;
	const uint64 cold_end = topk_off + topk_len;
	const uint64 l2_off = cold_end;
	const uint64 l2_payload = l1_key0_len + l1_rest_len;
	const uint64 l2_footer_span = 3 * GiB;
	const uint64 l2_len = l2_payload + l2_footer_span;
	const uint64 hot_end = l2_off + l2_len;

	SiftScopeL1Node *l1_nodes = palloc0(nkeys * sizeof(*l1_nodes));
	uint32	   *l1_hi = palloc0(nkeys * sizeof(*l1_hi));
	char		l1_ft[16];
	SiftScopeL2Root *l2_roots = palloc0(nkeys * sizeof(*l2_roots));
	char		l2_ft[16];
	SparseObj	so = {0};
	SiftScopeSection obj;
	ScopeKeyLayout kl = {0};
	SiftScopeSecEntry dir[4];
	ScopeStreamSeg cold_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	ScopeStreamSeg hot_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	uint64		l1_descs_off,
				l1_hi_off,
				l2_roots_off;
	uint32		f32[2];
	uint64		pool64;
	uint16		ncold,
				nhot;

	/* L1: key 0 is 5 GiB, keys 1..999 total 100 MiB (~100 KiB each), footer is 3 GiB */
	for (uint32 k = 0; k < nkeys; k++)
	{
		uint64		koff = (k == 0) ? 0 : l1_key0_len + (l1_rest_len * (uint64) (k - 1)) / (nkeys - 1);

		l1_nodes[k].node_id = k;
		l1_nodes[k].key_ordinal = k;
		l1_nodes[k].flags = SIFT_L1_REL_OFF;
		l1_nodes[k].ref_off = (uint32) koff;
		l1_hi[k] = (uint32) (koff >> 32);

		l2_roots[k].scope_key = (int64) (k + 1);
		l2_roots[k].l1_first = k;
		l2_roots[k].l1_count = 1;
		l2_roots[k].flags = SIFT_L2_REL_OFF;
		l2_roots[k].all_cube_off = (uint32) koff;
		l2_roots[k].reserved1[1] = (koff >> 32) << 32;
	}

	l1_descs_off = l1_off + l1_len - 16 - (uint64) nkeys * sizeof(uint32) - (uint64) nkeys * sizeof(SiftScopeL1Node);
	l1_hi_off = l1_descs_off + (uint64) nkeys * sizeof(SiftScopeL1Node);
	f32[0] = nkeys;
	f32[1] = SIFT_SEC_FOOTER_OFF64;
	pool64 = l1_payload;
	memcpy(l1_ft, f32, 8);
	memcpy(l1_ft + 8, &pool64, 8);

	l2_roots_off = l2_off + l2_len - 16 - (uint64) nkeys * sizeof(SiftScopeL2Root);
	f32[0] = nkeys;
	f32[1] = 0;
	pool64 = l2_payload;
	memcpy(l2_ft, f32, 8);
	memcpy(l2_ft + 8, &pool64, 8);

	so.regs[so.nregs++] = (SparseRegion) {l1_descs_off, (const char *) l1_nodes, (uint64) nkeys * sizeof(*l1_nodes)};
	so.regs[so.nregs++] = (SparseRegion) {l1_hi_off, (const char *) l1_hi, (uint64) nkeys * sizeof(*l1_hi)};
	so.regs[so.nregs++] = (SparseRegion) {l1_off + l1_len - 16, l1_ft, 16};
	so.regs[so.nregs++] = (SparseRegion) {l2_roots_off, (const char *) l2_roots, (uint64) nkeys * sizeof(*l2_roots)};
	so.regs[so.nregs++] = (SparseRegion) {l2_off + l2_len - 16, l2_ft, 16};

	obj = (SiftScopeSection) {.len = hot_end, .read = sparse_read, .arg = &so};
	kl = (ScopeKeyLayout) {
		.obj = &obj,
		.nkeys = nkeys,
		.l2_roots_base = l2_roots_off,
		.l1_descs_base = l1_descs_off,
		.l1_hi_base = l1_hi_off,
		.l1_nnodes = nkeys,
		.l1_off64 = true
	};
	dir[0] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_L0_SLICE, .flags = 0, .off = l0_off, .len = l0_len};
	dir[1] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_L1, .flags = 0, .off = l1_off, .len = l1_len};
	dir[2] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_TOPK, .flags = SIFT_SEC_TOPK_BLOCKS64, .off = topk_off, .len = topk_len};
	dir[3] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_L2, .flags = 0, .off = l2_off, .len = l2_len};

	/* Test both target=128 and target=1 (byte-cap must override target=1) */
	for (int t = 0; t < 2; t++)
	{
		uint16		target = t == 0 ? 128 : 1;
		uint32		l0_chunks = 0,
					topk_chunks = 0,
					l1_key0_chunks = 0,
					l1_footer_chunks = 0,
					l2_key0_chunks = 0,
					l2_footer_chunks = 0;
		uint32		prev_k0 = 0,
					prev_k1 = 0;
		bool		seen_l1_keys = false,
					seen_l2_keys = false;

		ncold = sift_scope_partition_stream(&kl, dir, 4, 0, cold_end, target, cold_segs);
		nhot = sift_scope_partition_stream(&kl, dir, 4, cold_end, hot_end, target, hot_segs);
		verify_stream_segs(cold_segs, ncold, 0, cold_end, SIFT_SCOPE_CHUNK_MAX_RAW, "cold-4gb");
		verify_stream_segs(hot_segs, nhot, cold_end, hot_end, SIFT_SCOPE_CHUNK_MAX_RAW, "hot-4gb");

		for (uint16 c = 0; c < ncold; c++)
		{
			const ScopeStreamSeg *s = &cold_segs[c];

			if (s->off < l1_off)
			{
				SIFT_CHECK(!s->has_keys);
				l0_chunks++;
			}
			else if (s->off < l1_off + l1_payload)
			{
				SIFT_CHECK(s->has_keys);
				if (seen_l1_keys)
				{
					SIFT_CHECK(s->k0 >= prev_k0 && s->k1 >= prev_k1);
				}
				prev_k0 = s->k0;
				prev_k1 = s->k1;
				seen_l1_keys = true;
				if (s->off < l1_off + l1_key0_len)
				{
					SIFT_CHECKF(s->k0 == 0 && s->k1 == 1,
								"L1 skewed key 0 sub-chunk must have k0=0 k1=1, got [%u,%u)", s->k0, s->k1);
					l1_key0_chunks++;
				}
			}
			else if (s->off < topk_off)
			{
				SIFT_CHECK(!s->has_keys);
				l1_footer_chunks++;
			}
			else
			{
				SIFT_CHECK(!s->has_keys);
				topk_chunks++;
			}
		}
		SIFT_CHECKF(l0_chunks >= 3, "5 GiB L0_SLICE must split into >= 3 chunks, got %u", l0_chunks);
		SIFT_CHECKF(l1_key0_chunks >= 3, "5 GiB skewed L1 key 0 must split into >= 3 sub-chunks, got %u", l1_key0_chunks);
		SIFT_CHECKF(l1_footer_chunks >= 2, "3 GiB L1 footer must split into >= 2 chunks, got %u", l1_footer_chunks);
		SIFT_CHECKF(topk_chunks >= 3, "5 GiB blocked TOPK must split into >= 3 chunks, got %u", topk_chunks);

		prev_k0 = prev_k1 = 0;
		for (uint16 c = 0; c < nhot; c++)
		{
			const ScopeStreamSeg *s = &hot_segs[c];

			if (s->off < l2_off + l2_payload)
			{
				SIFT_CHECK(s->has_keys);
				if (seen_l2_keys)
				{
					SIFT_CHECK(s->k0 >= prev_k0 && s->k1 >= prev_k1);
				}
				prev_k0 = s->k0;
				prev_k1 = s->k1;
				seen_l2_keys = true;
				if (s->off < l2_off + l1_key0_len)
				{
					SIFT_CHECK(s->k0 == 0 && s->k1 == 1);
					l2_key0_chunks++;
				}
			}
			else
			{
				SIFT_CHECK(!s->has_keys);
				l2_footer_chunks++;
			}
		}
		SIFT_CHECK(l2_key0_chunks >= 3 && l2_footer_chunks >= 2);
	}

	/* Edge case: 3 keys x 1.2 GiB = 3.6 GiB with target=2 and 2 GiB cap must emit 3 key-aligned chunks */
	{
		const uint32 k3 = 3;
		const uint64 k_sz = (UINT64CONST(12) << 30) / 10;	/* 1.2 GiB */
		const uint64 tot = k3 * k_sz;
		SiftScopeL2Root r3[3] = {0};
		char		ft3[16];
		uint64		r3_off = tot;
		uint64		s_len = tot + sizeof(r3) + 16;
		SparseObj	so3 = {0};
		SiftScopeSection obj3;
		ScopeKeyLayout kl3 = {0};
		SiftScopeSecEntry d3 = {.tag = SEC_SCOPE_L2, .off = 0, .len = s_len};
		ScopeStreamSeg segs3[SIFT_SCOPE_CTREE_MAX_CHUNKS];
		uint16		n3;

		for (uint32 k = 0; k < k3; k++)
		{
			uint64		off = k * k_sz;

			r3[k].scope_key = (int64) (k + 1);
			r3[k].flags = SIFT_L2_REL_OFF;
			r3[k].all_cube_off = (uint32) off;
			r3[k].reserved1[1] = (off >> 32) << 32;
		}
		f32[0] = k3;
		f32[1] = 0;
		pool64 = tot;
		memcpy(ft3, f32, 8);
		memcpy(ft3 + 8, &pool64, 8);
		so3.regs[so3.nregs++] = (SparseRegion) {r3_off, (const char *) r3, sizeof(r3)};
		so3.regs[so3.nregs++] = (SparseRegion) {s_len - 16, ft3, 16};
		obj3 = (SiftScopeSection) {.len = s_len, .read = sparse_read, .arg = &so3};
		kl3 = (ScopeKeyLayout) {.obj = &obj3, .nkeys = k3, .l2_roots_base = r3_off};
		n3 = sift_scope_partition_stream(&kl3, &d3, 1, 0, s_len, 2, segs3);
		verify_stream_segs(segs3, n3, 0, s_len, SIFT_SCOPE_CHUNK_MAX_RAW, "3x1.2GiB");
		SIFT_CHECKF(n3 == 4, "3 x 1.2 GiB + footer must take 4 chunks, got %u", n3);
	}

	/* Edge case: single-key (nkeys=1) 5 GiB stream still splits <= 2 GiB */
	{
		SparseObj	so1 = {0};
		SiftScopeSection obj1 = {.len = 5 * GiB, .read = sparse_read, .arg = &so1};
		ScopeKeyLayout kl1 = {.obj = &obj1, .nkeys = 1};
		SiftScopeSecEntry d1 = {.tag = SEC_SCOPE_L0_SLICE, .off = 0, .len = 5 * GiB};
		ScopeStreamSeg segs1[SIFT_SCOPE_CTREE_MAX_CHUNKS];
		uint16		n1 = sift_scope_partition_stream(&kl1, &d1, 1, 0, 5 * GiB, 1, segs1);

		verify_stream_segs(segs1, n1, 0, 5 * GiB, SIFT_SCOPE_CHUNK_MAX_RAW, "single-key-5GiB");
		SIFT_CHECK(n1 >= 3);
	}

	pfree(l1_nodes);
	pfree(l1_hi);
	pfree(l2_roots);
}

/* ---------------------------------------------------------------------------
 * 2. Real packed round-trip + incremental refresh chunk_dirty with small cap
 * ------------------------------------------------------------------------- */

#define RT_NKEYS		300U	/* > 256 so SEC_SCOPE_TOPK uses SIFT_SEC_TOPK_BLOCKS */
#define RT_SKEW_GRANS	160U	/* impure granules giving key 0 > 64 KiB L1, L0_SLICE, and L2 */
#define RT_NMONTHS		144U
#define RT_NDIMS		256U
#define RT_DAY_USEC		INT64CONST(86400000000)

typedef struct RtGran
{
	uint32		n;
	int64	   *entities;
	int64	   *dates;
	int64	   *metrics;
	int64	   *dim_codes;
} RtGran;

typedef struct RtWorld
{
	SiftScopeShape shape;
	RtGran	   *grans;
	uint32		ngrans;
	uint32		dmap[RT_NDIMS];
	SiftScopeDictMap dm;
} RtWorld;

static void
rt_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const RtWorld *w = arg;
	const RtGran *g = &w->grans[gidx];
	int64		mlo = g->entities[0],
				mhi = g->entities[0],
				tlo = g->dates[0],
				thi = g->dates[0];

	memset(h, 0, sizeof(*h));
	for (uint32 i = 1; i < g->n; i++)
	{
		if (g->entities[i] < mlo)
			mlo = g->entities[i];
		if (g->entities[i] > mhi)
			mhi = g->entities[i];
		if (g->dates[i] < tlo)
			tlo = g->dates[i];
		if (g->dates[i] > thi)
			thi = g->dates[i];
	}
	h->nrows = g->n;
	h->member.has_min_max = true;
	h->member.min = mlo;
	h->member.max = mhi;
	h->time.has_min_max = true;
	h->time.min = tlo;
	h->time.max = thi;
}

static void
rt_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	RtWorld    *w = arg;
	const RtGran *g = &w->grans[gidx];

	memset(r, 0, sizeof(*r));
	r->n = g->n;
	r->member = g->entities;
	r->time = g->dates;
	r->meas[0] = g->metrics;
	r->dim[0] = g->dim_codes;
	*map = &w->dm;
}

static void
rt_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	RtWorld    *w = arg;
	SiftScopeRows r;
	const SiftScopeDictMap *map;
	SiftScopeCubeAcc *all = palloc0(sizeof(*all));
	SiftScopeMonthTable *months = palloc0(sizeof(*months));

	rt_rows(arg, gidx, &r, &map);
	sift_scube_init(all, w->shape);
	sift_smonth_init(months);
	for (uint32 i = 0; i < r.n; i++)
	{
		sift_scube_add_row(all, &r, i, map, NULL);
		sift_smonth_add_rows(months, w->shape, &r, &i, 1, map, NULL);
	}
	c->all = all;
	c->months = months;
}

static uint32
rt_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	const RtWorld *w = arg;
	const RtGran *g = &w->grans[gidx];
	uint32		n = 0;

	(void) ring;
	for (uint32 i = 0; i < g->n && n < max; i++)
		out[n++] = (SiftScopeTail) {g->dates[i], (uint16) i};
	return n;
}

static void
build_rt_world(RtWorld *w)
{
	memset(w, 0, sizeof(*w));
	w->shape = (SiftScopeShape) {.nmeas = 1, .ndims = 1};
	w->ngrans = RT_SKEW_GRANS + (RT_NKEYS - 1);
	w->grans = calloc(w->ngrans, sizeof(*w->grans));

	/* First RT_SKEW_GRANS granules are impure: key 1 (entities 1..16) + key 2 (entity 1002) */
	for (uint32 gi = 0; gi < RT_SKEW_GRANS; gi++)
	{
		RtGran	   *g = &w->grans[gi];
		uint32		rows_key0 = 512;	/* spread across 144 months & 256 dim groups -> >64 KiB L0_SLICE, L1, L2 */
		uint32		rows_other = 64;

		g->n = rows_key0 + rows_other;
		g->entities = calloc(g->n, sizeof(int64));
		g->dates = calloc(g->n, sizeof(int64));
		g->metrics = calloc(g->n, sizeof(int64));
		g->dim_codes = calloc(g->n, sizeof(int64));
		for (uint32 r = 0; r < rows_key0; r++)
		{
			uint32		mo = (gi * 3 + r) % RT_NMONTHS;
			int64		m0 = sift_scope_month_start((2013 - 2000) * 12 + (int32) mo);

			g->entities[r] = (int64) (1 + (r % 16));
			g->dates[r] = m0 + (int64) ((gi + r) % 27 + 1) * RT_DAY_USEC;
			g->metrics[r] = (int64) (1000 + gi * 31 + r * 7);
			g->dim_codes[r] = (int64) ((gi * 13 + r * 5) % RT_NDIMS);
		}
		for (uint32 r = 0; r < rows_other; r++)
		{
			uint32		idx = rows_key0 + r;
			uint32		mo = r % 12;
			int64		m0 = sift_scope_month_start((2024 - 2000) * 12 + (int32) mo);

			g->entities[idx] = 1002;
			g->dates[idx] = m0 + (int64) ((r % 25) + 1) * RT_DAY_USEC;
			g->metrics[idx] = (int64) (500 + r * 3);
			g->dim_codes[idx] = (int64) (r % 8);
		}
	}
	/* Remaining RT_NKEYS - 1 pure granules: one per key 2..RT_NKEYS */
	for (uint32 k = 1; k < RT_NKEYS; k++)
	{
		RtGran	   *g = &w->grans[RT_SKEW_GRANS + (k - 1)];

		g->n = 64;
		g->entities = calloc(g->n, sizeof(int64));
		g->dates = calloc(g->n, sizeof(int64));
		g->metrics = calloc(g->n, sizeof(int64));
		g->dim_codes = calloc(g->n, sizeof(int64));
		for (uint32 r = 0; r < g->n; r++)
		{
			uint32		mo = r % 6;
			int64		m0 = sift_scope_month_start((2024 - 2000) * 12 + (int32) mo);

			g->entities[r] = (int64) (1000 + k + 1);
			g->dates[r] = m0 + (int64) ((r % 25) + 1) * RT_DAY_USEC;
			g->metrics[r] = (int64) ((k + 1) * 10 + r);
			g->dim_codes[r] = (int64) ((k + r) % RT_NDIMS);
		}
	}
}

static void
free_rt_world(RtWorld *w)
{
	for (uint32 g = 0; g < w->ngrans; g++)
	{
		free(w->grans[g].entities);
		free(w->grans[g].dates);
		free(w->grans[g].metrics);
		free(w->grans[g].dim_codes);
	}
	free(w->grans);
}

static void
verify_meta_parity(const SiftScopeMeta *m, const SiftScopeMeta *ref, const char *raw_bytes, uint64 raw_len)
{
	ScopeChunkReader *r = (ScopeChunkReader *) m->chunk_reader;
	char	   *got = palloc(SIFT_SCOPE_CHUNK_BYTES);

	/* Read EVERY byte across the entire chunk_tree and assert byte-for-byte equality */
	for (uint64 off = 0; off < raw_len; off += SIFT_SCOPE_CHUNK_BYTES)
	{
		uint64		take = Min((uint64) SIFT_SCOPE_CHUNK_BYTES, raw_len - off);
		SiftScopeSection full = {.len = raw_len, .read = m->l2.read, .arg = r};

		sift_scope_bytes_read(&full, off, take, got);
		SIFT_CHECKF(memcmp(got, raw_bytes + off, (size_t) take) == 0,
					"byte mismatch at offset %llu (len=%llu)",
					(unsigned long long) off, (unsigned long long) take);
	}
	pfree(got);

	SIFT_CHECK(m->hdr.nkeys == ref->hdr.nkeys);
	for (uint32 k = 0; k < m->hdr.nkeys; k++)
	{
		SiftScopeL2Root bp,
					bf;
		const SiftScopeL2Root *r_p = sift_scope_l2_find(m, (int64) (k + 1), &bp);
		const SiftScopeL2Root *r_f = sift_scope_l2_find(ref, (int64) (k + 1), &bf);
		SiftScopeCubeAcc c_p,
					c_f;
		SiftScopeNewest tp[SIFT_SCOPE_TOPK_CAP],
					tf[SIFT_SCOPE_TOPK_CAP];
		uint32		np,
					nf;

		SIFT_CHECK(r_p != NULL && r_f != NULL);
		SIFT_CHECK(r_p->row_count == r_f->row_count);
		SIFT_CHECK(sift_scope_key_cube(m, r_p, SIFT_SCOPE_NO_MONTH, &c_p));
		SIFT_CHECK(sift_scope_key_cube(ref, r_f, SIFT_SCOPE_NO_MONTH, &c_f));
		SIFT_CHECK(c_p.row_count == c_f.row_count && c_p.leaf[0].sum == c_f.leaf[0].sum);
		sift_scube_free(&c_p);
		sift_scube_free(&c_f);

		np = sift_scope_topk_get_ring(m, r_p, 0, tp);
		nf = sift_scope_topk_get_ring(ref, r_f, 0, tf);
		SIFT_CHECK(np == nf && (np == 0 || memcmp(tp, tf, np * sizeof(*tp)) == 0));
	}
}

static void
check_real_packed_roundtrip_and_refresh(void)
{
	const uint64 test_cap = SIFT_SCOPE_CHUNK_BYTES;	/* 64 KiB cap forces splits on small real object */
	RtWorld		w;
	SiftScopeMemberKey *pairs;
	uint32		npairs = 16 + (RT_NKEYS - 1);
	SiftScopePairMap *pm;
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src;
	StringInfoData raw1,
				raw2,
				packed1,
				packed2;
	SiftScopeWrite pw1,
				pw2;
	SiftScopeSection sraw1,
				sraw2;
	MockPart	mp1 = {0},
				mp2 = {0};
	RelationData dummy_rel = {0};
	SiftScopeMeta m1,
				m1_ref,
				m2,
				m2_ref;
	ScopeChunkReader *ocr;
	bool	   *chunk_dirty;
	uint32		key0_subchunks = 0,
				dirty_key0_chunks = 0,
				clean_chunks = 0;
	uint64		full_comp_bytes,
				refresh_comp_bytes;
	char		dstrs_buf[RT_NDIMS][32];
	const char *dstrs[RT_NDIMS];
	uint32		dlens[RT_NDIMS];

	build_rt_world(&w);
	pairs = palloc(npairs * sizeof(*pairs));
	for (uint32 i = 0; i < 16; i++)
		pairs[i] = (SiftScopeMemberKey) {.member = (int64) (i + 1), .key = 1};
	for (uint32 k = 1; k < RT_NKEYS; k++)
		pairs[16 + (k - 1)] = (SiftScopeMemberKey) {.member = (int64) (1000 + k + 1), .key = (int64) (k + 1)};
	pm = sift_spm_build(pairs, npairs, false);
	pfree(pairs);

	for (uint32 i = 0; i < RT_NDIMS; i++)
	{
		dlens[i] = (uint32) snprintf(dstrs_buf[i], sizeof(dstrs_buf[i]), "dim_val_%02u", i);
		dstrs[i] = dstrs_buf[i];
		w.dmap[i] = i;
	}
	w.dm.map[0] = w.dmap;
	w.dm.nmap[0] = RT_NDIMS;

	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.meta_epoch = 1;
	src = (SiftScopeGranSource) {&w, rt_head, rt_cube, rt_tail, rt_rows, NULL};

	initStringInfo(&raw1);
	{
		SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

		sift_scope_build_seed_strs(b, dstrs, dlens, RT_NDIMS);
		sift_scope_build_add_part(b, 1, w.ngrans);
		sift_scope_build_pass2(b, &src);
		sift_scope_build_end(b, &raw1, NULL);
	}
	SIFT_CHECK(sift_scope_meta_open(&m1_ref, raw1.data, (uint64) raw1.len));
	/* Verify our real object actually has >64 KiB L0_SLICE, >64 KiB blocked TOPK, and >64 KiB L1 */
	SIFT_CHECKF(m1_ref.l0.len > test_cap, "expected L0_SLICE > 64 KiB, got %llu", (unsigned long long) m1_ref.l0.len);
	SIFT_CHECKF(m1_ref.topk.len > test_cap, "expected blocked TOPK > 64 KiB, got %llu", (unsigned long long) m1_ref.topk.len);
	SIFT_CHECKF(m1_ref.l1.len > test_cap, "expected L1 > 64 KiB, got %llu", (unsigned long long) m1_ref.l1.len);

	initStringInfo(&packed1);
	pw1 = (SiftScopeWrite) {.append = si_append, .arg = &packed1, .write_at = si_write_at};
	sraw1 = (SiftScopeSection) {.p = raw1.data, .len = (uint64) raw1.len};
	g_zstd_comp_calls = 0;
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack_ex(&sraw1, &pw1, NULL, NULL, test_cap);
	full_comp_bytes = g_zstd_comp_raw_bytes;

	mp1.part.hdr.part_gen = 1;
	mp1.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed1.len};
	mp1.data = packed1.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp1.part, &m1, 0));
	ocr = (ScopeChunkReader *) m1.chunk_reader;
	SIFT_CHECK(ocr != NULL && ocr->hdr.nchunks >= 8 && ocr->hdr.nchunks <= SIFT_SCOPE_CTREE_MAX_CHUNKS);
	for (uint16 c = 0; c < ocr->hdr.nchunks; c++)
	{
		SIFT_CHECKF(ocr->chunks[c].hot_raw_len <= test_cap,
					"chunk %u hot_raw_len=%u > cap=%llu", c, ocr->chunks[c].hot_raw_len, (unsigned long long) test_cap);
		SIFT_CHECKF(ocr->chunks[c].cold_raw_len <= test_cap,
					"chunk %u cold_raw_len=%u > cap=%llu", c, ocr->chunks[c].cold_raw_len, (unsigned long long) test_cap);
		if (ocr->chunks[c].key_count == 1 && ocr->chunks[c].key_lo == 1 && ocr->chunks[c].key_hi == 1)
			key0_subchunks++;
	}
	SIFT_CHECKF(key0_subchunks >= 2,
				"skewed key 0 must subdivide into >= 2 sub-chunks under 64 KiB cap, got %u", key0_subchunks);
	verify_meta_parity(&m1, &m1_ref, raw1.data, (uint64) raw1.len);

	/* Mutate skewed key 1 (key_ord=0) and run incremental dirty refresh */
	{
		int64		dirty_mems[16];
		SiftScopeDirty dirty;

		for (uint32 i = 0; i < 16; i++)
			dirty_mems[i] = (int64) (i + 1);
		for (uint32 gi = 0; gi < RT_SKEW_GRANS; gi++)
			for (uint32 r = 0; r < 512; r++)
				w.grans[gi].metrics[r] += 555;
		dirty = (SiftScopeDirty) {.key = 1, .members = dirty_mems, .nmembers = 16};
		spec.meta_epoch = 2;
		initStringInfo(&raw2);
		sift_scope_refresh_dirty(&m1, &spec, pm, &dirty, 1, &src, &raw2, NULL);
	}

	/* Compute chunk_dirty[] identically to refresh.c:198-221 */
	chunk_dirty = palloc0(sizeof(bool) * ocr->hdr.nchunks);
	for (uint16 c = 0; c < ocr->hdr.nchunks; c++)
	{
		const ScopeKeyRangeChunk *ch = &ocr->chunks[c];
		int64		dirty_key = 1;

		if (ch->key_count == 0)
			continue;
		if (dirty_key >= ch->key_lo && dirty_key <= ch->key_hi)
			chunk_dirty[c] = true;
	}
	for (uint16 c = 0; c < ocr->hdr.nchunks; c++)
	{
		if (ocr->chunks[c].key_count == 1 && ocr->chunks[c].key_lo == 1 && ocr->chunks[c].key_hi == 1)
		{
			SIFT_CHECK(chunk_dirty[c]);
			dirty_key0_chunks++;
		}
		else if (ocr->chunks[c].key_count > 0 && ocr->chunks[c].key_lo > 1)
		{
			SIFT_CHECK(!chunk_dirty[c]);
			clean_chunks++;
		}
	}
	SIFT_CHECK(dirty_key0_chunks == key0_subchunks && clean_chunks > 0);

	initStringInfo(&packed2);
	pw2 = (SiftScopeWrite) {.append = si_append, .arg = &packed2, .write_at = si_write_at};
	sraw2 = (SiftScopeSection) {.p = raw2.data, .len = (uint64) raw2.len};
	g_zstd_comp_calls = 0;
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack_ex(&sraw2, &pw2, ocr, chunk_dirty, test_cap);
	refresh_comp_bytes = g_zstd_comp_raw_bytes;
	SIFT_CHECKF(refresh_comp_bytes < full_comp_bytes,
				"refresh with chunk_dirty must reuse clean chunks (refresh=%llu full=%llu)",
				(unsigned long long) refresh_comp_bytes, (unsigned long long) full_comp_bytes);

	mp2.part.hdr.part_gen = 2;
	mp2.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed2.len};
	mp2.data = packed2.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp2.part, &m2, 0));
	SIFT_CHECK(sift_scope_meta_open(&m2_ref, raw2.data, (uint64) raw2.len));
	verify_meta_parity(&m2, &m2_ref, raw2.data, (uint64) raw2.len);

	fprintf(stderr, "chunk_part_4gb(roundtrip): nchunks=%u key0_sub=%u clean=%u full_comp=%llu refresh_comp=%llu\n",
			ocr->hdr.nchunks, key0_subchunks, clean_chunks,
			(unsigned long long) full_comp_bytes, (unsigned long long) refresh_comp_bytes);

	pfree(chunk_dirty);
	sift_scope_meta_close(&m2_ref);
	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&m1_ref);
	sift_scope_meta_close(&m1);
	pfree(packed2.data);
	pfree(raw2.data);
	pfree(packed1.data);
	pfree(raw1.data);
	sift_spm_free(pm);
	free_rt_world(&w);
}

/* ---------------------------------------------------------------------------
 * 3. Verify pack_par.c window cap <= 64 MiB at maintenance_work_mem = 4 GiB
 * ------------------------------------------------------------------------- */

typedef struct WindowProbe
{
	uint64		max_read_len;
	uint32		reads;
} WindowProbe;

static void
zero_probe_read(void *arg, uint64 off, uint64 len, void *dst)
{
	WindowProbe *wp = arg;

	(void) off;
	if (len > wp->max_read_len)
		wp->max_read_len = len;
	wp->reads++;
	memset(dst, 0, (size_t) len);
}

static void
check_pack_par_window_cap(void)
{
	const uint64 stream_len = UINT64CONST(70) << 20;	/* 70 MiB of zeros */
	WindowProbe wp = {0};
	SiftScopeSection raw = {.len = stream_len, .read = zero_probe_read, .arg = &wp};
	StringInfoData out;
	Size		saved_budget = g_mock_maint_budget;

	/* Simulate maintenance_work_mem = 4 GiB (maint_eighth = 512 MiB) */
	g_mock_maint_budget = (Size) (UINT64CONST(4) << 30);
	sift_scope_pack_subs(&raw, 0, stream_len, NULL, 0, SIFT_SCOPE_BULK_LEVEL, &out, NULL);
	g_mock_maint_budget = saved_budget;

	/* Window raw + slots must stay <= 64 MiB (raw <= 32 MiB, >= 3 windows for 70 MiB) */
	SIFT_CHECKF(wp.max_read_len <= (UINT64CONST(32) << 20) && wp.reads >= 3,
				"pack_par window exceeded 64 MiB cap: max_read=%llu reads=%u",
				(unsigned long long) wp.max_read_len, wp.reads);
	pfree(out.data);
}

int
main(void)
{
	check_synthetic_over_4gb();
	check_real_packed_roundtrip_and_refresh();
	check_pack_par_window_cap();
	return sift_check_summary();
}
