/*
 * subchunk_cache.c - unit tests for Track D:
 *   1. Single-key query over multi-MB Layer B decompresses <= 512 KiB
 *   2. Zero-cost sift_scope_ctree_open (<= 256 KiB, lazy L0/L1/L2/route/TOPK)
 *   3. Per-sub-chunk hot_cache sustains > 95% hit rate across 50+ keys under 4 MB budget
 *      with zero eviction deadlock and zero OOM slot leak
 *   4. Single-pass CRC in sift_scope_ctree_pack when old_ctree == NULL
 *   5. Lazy SIFT_SEC_TOPK_BLOCKS (nkeys > 256)
 */
#define SIFT_TESTING 1

#include "postgres.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/hot_cache.h"
#include "core/cachebudget.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

/* Real compress/decompress declarations before overriding inside chunk_tree.c */
static uint64 g_decomp_bytes;
static uint64 g_decomp_calls;
static uint64 g_lz4_decomp_bytes;
static uint64 g_zstd_decomp_bytes;
static uint64 g_disk_read_bytes;

static bool
counted_colz_decompress(int alg, const void *src, Size src_len, void *dst, Size dst_len)
{
	g_decomp_calls++;
	g_decomp_bytes += (uint64) dst_len;
	if (alg == SIFT_CC_ALG_LZ4)
		g_lz4_decomp_bytes += (uint64) dst_len;
	else if (alg == SIFT_CC_ALG_ZSTD)
		g_zstd_decomp_bytes += (uint64) dst_len;
	return sift_colz_decompress(alg, src, src_len, dst, dst_len);
}

static bool g_fail_next_cache_alloc;
static void fake_cx_charge(MemoryContext cx, Size sz);

static void *
maybe_oom_alloc(MemoryContext cx, Size sz)
{
	if (g_fail_next_cache_alloc)
	{
		g_fail_next_cache_alloc = false;
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("injected OOM in hot_cache")));
	}
	fake_cx_charge(cx, sz);
	return MemoryContextAlloc(cx, sz);
}

static void *
maybe_oom_alloc0(MemoryContext cx, Size sz)
{
	if (g_fail_next_cache_alloc)
	{
		g_fail_next_cache_alloc = false;
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("injected OOM in hot_cache")));
	}
	fake_cx_charge(cx, sz);
	return MemoryContextAllocZero(cx, sz);
}

static void fake_cache_delete_context(MemoryContext cx);

/* Include hot_cache.c and chunk_tree.c directly with instrumented decompress + OOM hook */
#define MemoryContextAlloc		maybe_oom_alloc
#define MemoryContextAllocZero	maybe_oom_alloc0
#define sift_cache_delete_context fake_cache_delete_context
#include "core/cache_slot.c"
#include "col/f2/scope/hot_cache.c"
#undef sift_cache_delete_context
#undef MemoryContextAlloc
#undef MemoryContextAllocZero

#define sift_colz_decompress	counted_colz_decompress
#include "col/f2/scope/chunk_tree.c"
#undef sift_colz_decompress

volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
int			max_parallel_maintenance_workers = 0;
int			temp_file_limit = -1;


/* ---------------------------------------------------------------------------
 * Minimal deterministic cachebudget simulator for unit testing hot_cache
 * ------------------------------------------------------------------------- */
typedef struct FakeCacheCx
{
	MemoryContext cx;
	Size		bytes;
	bool		adopted;
} FakeCacheCx;

#define MAX_FAKE_CX 4096
static FakeCacheCx g_fake_cx[MAX_FAKE_CX];
static int	g_fake_ncx;
static const SiftCacheKind *g_cache_kinds[SIFT_CACHE_MAX_KINDS];
static int	g_ncache_kinds;
static uint64 g_cache_clock;
static Size g_cache_limit_bytes = 4 * 1024 * 1024;
static Size g_cache_total_bytes;
static uint64 g_evict_calls;
static uint64 g_evict_deadlocks;
static bool g_cache_enabled = true;
static uintptr_t g_next_cx_id = 100;

int			sift_backend_cache_kb = 4096;

static void
fake_cache_reset(Size limit_bytes)
{
	for (int i = 0; i < g_ncache_kinds; i++)
		sift_cache_kind_evict_all(g_cache_kinds[i]);
	g_cache_limit_bytes = limit_bytes;
	sift_backend_cache_kb = (int) (limit_bytes / 1024);
	g_cache_enabled = limit_bytes > 0;
	g_cache_total_bytes = 0;
	g_fake_ncx = 0;
	g_evict_calls = 0;
	g_evict_deadlocks = 0;
}

static FakeCacheCx *
fake_cx_find(MemoryContext cx)
{
	for (int i = 0; i < g_fake_ncx; i++)
		if (g_fake_cx[i].cx == cx)
			return &g_fake_cx[i];
	return NULL;
}

static void
fake_cx_charge(MemoryContext cx, Size sz)
{
	FakeCacheCx *fc = fake_cx_find(cx);

	if (fc != NULL)
	{
		fc->bytes += sz;
		if (fc->adopted)
			g_cache_total_bytes += sz;
	}
}

void
sift_cache_register(const SiftCacheKind *kind)
{
	for (int i = 0; i < g_ncache_kinds; i++)
		if (g_cache_kinds[i] == kind)
			return;
	g_cache_kinds[g_ncache_kinds++] = kind;
}

void
sift_f2_invalidator_register(void (*fn) (uint32))
{
	(void) fn;
}

bool
sift_f2_inval_hits(uint32 relhash, uint32 hashvalue)
{
	return hashvalue == 0 || relhash == hashvalue;
}

uint64
sift_cache_tick(void)
{
	return ++g_cache_clock;
}

MemoryContext
sift_cache_create_context_in(MemoryContext parent, const char *name)
{
	MemoryContext cx = (MemoryContext) (++g_next_cx_id);

	(void) parent;
	(void) name;
	if (g_fake_ncx < MAX_FAKE_CX)
		g_fake_cx[g_fake_ncx++] = (FakeCacheCx) {.cx = cx, .bytes = 1024, .adopted = false};
	return cx;
}

void
sift_cache_adopt(MemoryContext cx)
{
	FakeCacheCx *fc = fake_cx_find(cx);

	if (fc != NULL && !fc->adopted)
	{
		fc->adopted = true;
		g_cache_total_bytes += fc->bytes;
	}
}

static void
fake_cache_delete_context(MemoryContext cx)
{
	for (int i = 0; i < g_fake_ncx; i++)
	{
		if (g_fake_cx[i].cx == cx)
		{
			if (g_fake_cx[i].adopted)
				g_cache_total_bytes -= Min(g_cache_total_bytes, g_fake_cx[i].bytes);
			g_fake_cx[i] = g_fake_cx[--g_fake_ncx];
			break;
		}
	}
	MemoryContextDelete(cx);
}

static bool
fake_evict_to(Size limit)
{
	while (g_cache_total_bytes > limit)
	{
		int			best = -1;
		uint64		oldest = UINT64_MAX;

		for (int i = 0; i < g_ncache_kinds; i++)
		{
			uint64		t = g_cache_kinds[i]->oldest(g_cache_kinds[i]->ctx);

			if (t < oldest)
			{
				oldest = t;
				best = i;
			}
		}
		if (best < 0 || !g_cache_kinds[best]->evict_one(g_cache_kinds[best]->ctx))
		{
			g_evict_deadlocks++;
			return false;
		}
		g_evict_calls++;
	}
	return true;
}

bool
sift_cache_room(Size need)
{
	if (!g_cache_enabled || need > g_cache_limit_bytes)
		return false;
	return fake_evict_to(g_cache_limit_bytes - need);
}

bool
sift_cache_commit(void)
{
	if (!g_cache_enabled)
		return false;
	return fake_evict_to(g_cache_limit_bytes);
}

/* ---------------------------------------------------------------------------
 * Part / CRC / parallel stubs
 * ------------------------------------------------------------------------- */
static SiftSecDirEntry g_mock_sec;
static const char *g_mock_sec_data;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	return tag == SEC_SCOPE_HDR ? &g_mock_sec : NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 uint64 off, uint64 len, void *out)
{
	g_disk_read_bytes += len;
	memcpy(out, g_mock_sec_data + off, len);
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	pgshim_unreached("sift_part_read_section");
}

uint32
sift_f2_rel_hash(Relation rel)
{
	return (uint32) rel->rd_locator.relNumber;
}


bool
sift_par_pool_usable(void)
{
	return false;
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

uint64
sift_scope_inline_pool_cap(uint64 maint_eighth)
{
	const uint64 cap = UINT64CONST(32) << 20;

	return maint_eighth > 0 && maint_eighth < cap ? maint_eighth : cap;
}

/* ---------------------------------------------------------------------------
 * Synthetic multi-MB Layer B scope summary builder (generic OLAP naming)
 * ------------------------------------------------------------------------- */
typedef struct RawReadTracker
{
	const char *data;
	uint64		len;
	uint64		bytes_read;
} RawReadTracker;

static void
tracked_raw_read(void *arg, uint64 off, uint64 len, void *dst)
{
	RawReadTracker *rt = arg;

	rt->bytes_read += len;
	memcpy(dst, rt->data + off, len);
}

static void
flat_append(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
}

static void
flat_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	StringInfo	si = arg;

	memcpy(si->data + off, bytes, n);
}

/* Build a multi-MB flat summary with nkeys (>256 for TOPK blocks), multi-MB L2/L1/dict/EM/route */
static void
build_large_summary(uint32 nkeys, uint32 nentities, StringInfo raw_out)
{
	SiftScopeShape shape = {.nmeas = 2, .ndims = 1, .minmax = true};
	SiftScopeMemberKey *pairs;
	SiftScopePairMap *pm;
	SiftScopeDict dict;
	SiftEmit	em = {0};
	SiftKeyRec *recs;
	SiftEntRoutePartRec *homes;
	SiftEntityMonthAcc *ema;
	StringInfoData em_buf;
	SiftScopeWrite em_wr;
	uint32		n_homes = 0;

	/* 1. Pair map: nentities assigned across nkeys */
	pairs = palloc((Size) nentities * 2 * sizeof(*pairs));
	uint64		npairs = 0;

	for (uint32 e = 0; e < nentities; e++)
	{
		int64		ent = (int64) (e + 1);
		int64		k1 = (int64) (1 + (e % nkeys));

		pairs[npairs++] = (SiftScopeMemberKey) {ent, k1};
		if (e % 7 == 0)
		{
			int64		k2 = (int64) (1 + ((e + 13) % nkeys));

			if (k2 != k1)
				pairs[npairs++] = (SiftScopeMemberKey) {ent, k2};
		}
	}
	pm = sift_spm_build(pairs, npairs, false);
	pfree(pairs);

	/* 2. Canonical dict (~1.5 MB) */
	sift_sdict_init(&dict, CurrentMemoryContext);
	for (uint32 i = 0; i < 16000; i++)
	{
		char		buf[96];
		int			n = snprintf(buf, sizeof(buf), "dim_value_%06u_generic_olap_payload_%08x", i, i * 2654435761U);

		(void) sift_sdict_intern(&dict, buf, (uint32) n);
	}

	/* 3. Per-key L2/L1/TOPK/monthmap records (~6 MB total) */
	recs = palloc0((Size) nkeys * sizeof(*recs));
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftScopeCubeAcc all;
		SiftScopeMonthTable months;
		StringInfoData l2b;
		StringInfoData topkb;
		SiftTopKHeap ring = {0};

		sift_scube_init(&all, shape);
		sift_smonth_init(&months);

		/* Populate 18 months x 16 dim groups per key so L2 + L1 exceed several MB */
		for (int32 m = 0; m < 18; m++)
		{
			int32		mid = 2025 * 12 + m;
			SiftScopeCubeAcc *mc = sift_smonth_get(&months, mid, shape);

			for (uint32 g = 0; g < 16; g++)
			{
				int64		mem = (int64) (k * 16 + g + 1);
				int64		ts = sift_scope_month_start(mid) + (int64) g * 3600 * USECS_PER_SEC;
				int64		dim0 = (int64) ((k * 31 + m * 7 + g) % 1024);
				int64		m0 = (int64) (100 + k + m + g);
				int64		m1 = (int64) (500 + (k * 3) + g);
				uint8		z = 0;
				SiftScopeRows r = {
					.n = 1,
					.member = &mem,
					.time = &ts,
					.time_null = &z,
					.dim = {&dim0},
					.meas = {&m0, &m1},
					.meas_null = {&z, &z}
				};

				sift_scube_add_row(mc, &r, 0, NULL, NULL);
				sift_scube_add_row(&all, &r, 0, NULL, NULL);
				if (m >= 14)
					sift_topk_offer(&ring, ts, k * 2 + (g & 1), g);
			}
		}

		recs[k].root.scope_key = (int64) (k + 1);
		recs[k].root.row_count = all.row_count;
		recs[k].root.member_count = 16;
		recs[k].root.time_min = all.time_min;
		recs[k].root.time_max = all.time_max;

		/* One L1 node per key */
		{
			SiftKeyNodeRec *nr = palloc0(sizeof(*nr));
			StringInfoData l1b;
			SiftScopeDayTable days = {0};
			SiftScopeGranRef refs[2] = {{k * 2, SIFT_SCOPE_PURE_GRANULE}, {k * 2 + 1, SIFT_SCOPE_PURE_GRANULE}};

			initStringInfo(&l1b);
			sift_l1_encode(&l1b, &nr->node, refs, 2, NULL, 0, &all, &months, &days, NULL, NULL, NULL);
			nr->block = l1b.data;
			nr->block_len = (uint32) l1b.len;
			recs[k].nodes = nr;
			recs[k].nnodes = 1;
		}

		/* L2 block */
		initStringInfo(&l2b);
		sift_l2_block(&l2b, &recs[k].root, &all, &months);
		recs[k].l2block = l2b.data;
		recs[k].l2block_len = (uint32) l2b.len;
		recs[k].l2block_off = 0;

		/* TopK ring */
		initStringInfo(&topkb);
		sift_rings_write(&ring, 1, 0, false, &topkb, &recs[k].root);
		recs[k].topk = topkb.data;
		recs[k].topk_wide = false;
		sift_topk_release(&ring);

		sift_smonth_free(&months);
		sift_scube_free(&all);
	}

	/* 4. Entity-month section (~2 MB) */
	ema = sift_em_begin(CurrentMemoryContext, shape, NULL, (Size) 32 << 20, 0);
	for (uint32 e = 0; e < 2500; e++)
	{
		for (int32 m = 0; m < 6; m++)
		{
			int32		mid = 2025 * 12 + m;
			int64		mem = (int64) (e + 1);
			int64		ts = sift_scope_month_start(mid);
			int64		dim0 = (int64) (e % 64);
			int64		m0 = (int64) (e + m + 1);
			int64		m1 = (int64) (e * 2 + m);
			uint8		z = 0;
			SiftScopeRows r = {
				.n = 1,
				.member = &mem,
				.time = &ts,
				.time_null = &z,
				.dim = {&dim0},
				.meas = {&m0, &m1},
				.meas_null = {&z, &z}
			};

			sift_em_add_row(ema, mem, &r, 0, 0);
		}
	}
	initStringInfo(&em_buf);
	em_wr = (SiftScopeWrite) {.append = flat_append, .arg = &em_buf};
	(void) sift_em_finish(ema, &em_wr);

	/* 5. Entity route homes */
	homes = palloc((Size) nentities * sizeof(*homes));
	for (uint32 e = 0; e < nentities; e++)
		homes[n_homes++] = (SiftEntRoutePartRec) {(int64) (e + 1), (int64) (1 + (e % nkeys)), 1};

	/* 6. Emit flat v2 object */
	SiftScopePartMapEntry pme = {.part_gen = 1, .base_granule_idx = 0, .ngranules = nkeys * 2};

	em.hdr.nkeys = nkeys;
	em.hdr.nparts = 1;
	em.hdr.total_granules = nkeys * 2;
	em.hdr.max_part_gen = 1;
	em.hdr.member_leaf = 0;
	em.hdr.time_leaf = 1;
	em.hdr.flags = SIFT_SMETA_CLUSTERED_PP | SIFT_SMETA_ENTITY_MONTH;
	em.parts = &pme;
	em.dict_src = &dict;
	em.entity_month = (SiftScopeSection) {.p = em_buf.data, .len = (uint64) em_buf.len};
	em.route_parts = (SiftScopeSection) {.p = (const char *) homes, .len = (uint64) n_homes * sizeof(*homes)};
	em.pairs = pm;

	initStringInfo(raw_out);
	sift_emit_object(raw_out, NULL, &em, recs, nkeys);

	pfree(homes);
	pfree(em_buf.data);
	sift_spm_free(pm);
}

static void
reset_io_counters(void)
{
	g_decomp_bytes = 0;
	g_decomp_calls = 0;
	g_lz4_decomp_bytes = 0;
	g_zstd_decomp_bytes = 0;
	g_disk_read_bytes = 0;
}

static void
run_oom_put(void *arg)
{
	SiftScopeMeta *m = arg;
	SiftScopeL2Root root;

	g_fail_next_cache_alloc = true;
	(void) sift_scope_l2_find(m, 1, &root);
}

static void
check_subchunk_and_cache(void)
{
	const uint32 nkeys = 320;	/* > 256 so SEC_SCOPE_TOPK uses SIFT_SEC_TOPK_BLOCKS */
	const uint32 nentities = 32000;
	StringInfoData raw,
				packed;
	RawReadTracker rt;
	SiftScopeSection raw_sec;
	SiftScopeWrite pack_wr;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	SiftScopeMeta ref_meta = {0};
	SiftScopeMeta m = {0};
	uint64		open_decomp,
				onekey_decomp;

	build_large_summary(nkeys, nentities, &raw);
	SIFT_CHECKF(raw.len > 2 * 1024 * 1024,
				"expected multi-MB summary, got %d bytes", raw.len);

	/* Reference flat open for bit-for-bit parity */
	SIFT_CHECK(sift_scope_meta_open(&ref_meta, raw.data, (uint64) raw.len));

	/* 1. Pack with old_ctree == NULL and check single-pass raw read */
	rt = (RawReadTracker) {.data = raw.data, .len = (uint64) raw.len, .bytes_read = 0};
	raw_sec = (SiftScopeSection) {.len = (uint64) raw.len, .read = tracked_raw_read, .arg = &rt};
	initStringInfo(&packed);
	pack_wr = (SiftScopeWrite) {.append = flat_append, .arg = &packed, .write_at = flat_write_at};
	sift_scope_ctree_pack(&raw_sec, &pack_wr, NULL, NULL);

	printf("METRIC raw_bytes=%d packed_bytes=%d pack_raw_read_bytes=%llu (ratio=%.2fx)\n",
		   raw.len, packed.len, (unsigned long long) rt.bytes_read,
		   (double) rt.bytes_read / (double) raw.len);
	SIFT_CHECKF(rt.bytes_read <= (uint64) raw.len + (uint64) raw.len / 4,
				"P1 single-pass pack CRC: read %llu bytes for %d raw bytes (double read!)",
				(unsigned long long) rt.bytes_read, raw.len);

	dummy_rel.rd_locator.relNumber = 4242;
	dummy_part.hdr.part_gen = 7;
	g_mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed.len};
	g_mock_sec_data = packed.data;

	/* 2. Zero-cost open + 1-key query <= 512 KiB (cold cache) */
	fake_cache_reset(4 * 1024 * 1024);
	reset_io_counters();
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m, SIFT_SMETA_OPEN_LAZY_TOPK));
	open_decomp = g_decomp_bytes;

	{
		SiftScopeL2Root root;
		const SiftScopeL2Root *r = sift_scope_l2_find(&m, 17, &root);
		SiftScopeCubeAcc got,
					want;
		SiftScopeL2Root ref_root;
		const SiftScopeL2Root *rr = sift_scope_l2_find(&ref_meta, 17, &ref_root);

		SIFT_CHECK(r != NULL && rr != NULL);
		SIFT_CHECK(sift_scope_key_cube(&m, r, SIFT_SCOPE_NO_MONTH, &got));
		SIFT_CHECK(sift_scope_key_cube(&ref_meta, rr, SIFT_SCOPE_NO_MONTH, &want));
		SIFT_CHECK(sift_scube_equal(&got, &want));
		sift_scube_free(&got);
		sift_scube_free(&want);
	}
	onekey_decomp = g_decomp_bytes;
	printf("METRIC open_decomp_bytes=%llu onekey_decomp_bytes=%llu\n",
		   (unsigned long long) open_decomp, (unsigned long long) onekey_decomp);
	SIFT_CHECKF(open_decomp <= 256 * 1024,
				"P0 zero-cost open: decompressed %llu bytes (limit 262144)",
				(unsigned long long) open_decomp);
	SIFT_CHECKF(onekey_decomp <= 512 * 1024,
				"P0 1-key query: decompressed %llu bytes (limit 524288)",
				(unsigned long long) onekey_decomp);

	/* 3. Lazy TOPK blocks (nkeys > 256): ensure_topk loads rings on demand with exact parity */
	{
		SiftScopeL2Root root,
					ref_root;
		const SiftScopeL2Root *r = sift_scope_l2_find(&m, 275, &root);
		const SiftScopeL2Root *rr = sift_scope_l2_find(&ref_meta, 275, &ref_root);
		SiftScopeNewest got[SIFT_SCOPE_TOPK_CAP],
					want[SIFT_SCOPE_TOPK_CAP];
		uint32		ng,
					nw;

		SIFT_CHECK(r != NULL && rr != NULL);
		SIFT_CHECK(sift_scope_meta_ensure_topk(&m));
		ng = sift_scope_topk_get(&m, r, got);
		nw = sift_scope_topk_get(&ref_meta, rr, want);
		SIFT_CHECK(ng == nw && ng > 0);
		SIFT_CHECK(memcmp(got, want, ng * sizeof(*got)) == 0);
	}
	sift_scope_meta_close(&m);

	/* 3b. Direct lazy TOPK read before ensure_topk() must populate topk_cx and full topk.len without leaking */
	{
		SiftScopeMeta qm = {0};
		SiftScopeL2Root root,
					ref_root;
		const SiftScopeL2Root *r,
				   *rr;
		SiftScopeNewest got[SIFT_SCOPE_TOPK_CAP],
					want[SIFT_SCOPE_TOPK_CAP];
		char		first_entry[sizeof(SiftScopeTopKEntryWide)] = {0};
		uint32		ng,
					nw;

		SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
		SIFT_CHECK(qm.topk_packed && qm.topk_cx == NULL && qm.topk.read == sift_scope_topk_read_blocks);
		/* Read directly through topk.read before calling sift_scope_meta_ensure_topk() */
		qm.topk.read(qm.topk.arg, 0, sizeof(SiftScopeTopKEntry), first_entry);
		SIFT_CHECKF(qm.topk_cx != NULL && !qm.topk_packed && qm.topk.len == ref_meta.topk.len,
					"lazy TOPK direct read: cx=%p packed=%d len=%llu want=%llu",
					(void *) qm.topk_cx, (int) qm.topk_packed,
					(unsigned long long) qm.topk.len, (unsigned long long) ref_meta.topk.len);
		SIFT_CHECK(sift_scope_meta_ensure_topk(&qm) && qm.topk.len == ref_meta.topk.len);
		r = sift_scope_l2_find(&qm, 275, &root);
		rr = sift_scope_l2_find(&ref_meta, 275, &ref_root);
		SIFT_CHECK(r != NULL && rr != NULL);
		ng = sift_scope_topk_get(&qm, r, got);
		nw = sift_scope_topk_get(&ref_meta, rr, want);
		SIFT_CHECK(ng == nw && ng > 0 && memcmp(got, want, ng * sizeof(*got)) == 0);
		sift_scope_meta_close(&qm);
		SIFT_CHECK(qm.topk_cx == NULL && qm.topk.arg == NULL);
	}

	/* 4. hot_cache sustained >95% hit rate across 60 keys under 4 MB budget, zero deadlock */
	fake_cache_reset(4 * 1024 * 1024);
	{
		uint64		warm_lookups = 0;
		uint64		warm_decomps = 0;

		/* Warm pass across 60 keys (separate opens to simulate cross-query caching) */
		for (uint32 k = 1; k <= 60; k++)
		{
			SiftScopeMeta qm = {0};
			SiftScopeL2Root root;
			SiftScopeCubeAcc acc;

			SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
			const SiftScopeL2Root *r = sift_scope_l2_find(&qm, (int64) k, &root);

			SIFT_CHECK(r != NULL && sift_scope_key_cube(&qm, r, SIFT_SCOPE_NO_MONTH, &acc));
			sift_scube_free(&acc);
			sift_scope_meta_close(&qm);
		}
		/* Measured pass: 5 rounds x 60 keys = 300 queries */
		reset_io_counters();
		for (int round = 0; round < 5; round++)
		{
			for (uint32 k = 1; k <= 60; k++)
			{
				SiftScopeMeta qm = {0};
				SiftScopeL2Root root;
				SiftScopeCubeAcc acc;
				uint64		before = g_decomp_calls;

				SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
				const SiftScopeL2Root *r = sift_scope_l2_find(&qm, (int64) k, &root);

				SIFT_CHECK(r != NULL && sift_scope_key_cube(&qm, r, SIFT_SCOPE_NO_MONTH, &acc));
				sift_scube_free(&acc);
				sift_scope_meta_close(&qm);
				warm_lookups++;
				if (g_decomp_calls > before)
					warm_decomps++;
			}
		}
		double		hit_pct = 100.0 * (double) (warm_lookups - warm_decomps) / (double) warm_lookups;

		printf("METRIC hot_cache_hit_pct=%.2f%% warm_lookups=%llu warm_misses=%llu evicts=%llu deadlocks=%llu\n",
			   hit_pct, (unsigned long long) warm_lookups, (unsigned long long) warm_decomps,
			   (unsigned long long) g_evict_calls, (unsigned long long) g_evict_deadlocks);
		SIFT_CHECKF(hit_pct > 95.0,
					"P0 hot_cache hit rate %.2f%% <= 95%% (misses=%llu/%llu)",
					hit_pct, (unsigned long long) warm_decomps, (unsigned long long) warm_lookups);
		SIFT_CHECKF(g_evict_deadlocks == 0,
					"P0 hot_cache eviction deadlocks=%llu (expected 0)",
					(unsigned long long) g_evict_deadlocks);
	}

	/* 5. Eviction pressure across L2 + dict + EM + route under tiny 512 KiB budget: active evictions, zero deadlocks! */
	fake_cache_reset(512 * 1024);
	{
		SiftScopeMeta qm = {0};

		SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
		for (uint32 k = 1; k <= nkeys; k++)
		{
			SiftScopeL2Root root;
			SiftScopeCubeAcc acc;
			const SiftScopeL2Root *r = sift_scope_l2_find(&qm, (int64) k, &root);

			SIFT_CHECK(r != NULL && sift_scope_key_cube(&qm, r, SIFT_SCOPE_NO_MONTH, &acc));
			sift_scube_free(&acc);
		}
		for (uint32 idx = 0; idx < 16000; idx += 257)
		{
			char	   *owned = NULL;
			uint32		dlen = 0;
			const char *s = sift_scope_dict_get(&qm, idx, &dlen, &owned);

			SIFT_CHECK(s != NULL && dlen > 0);
			if (owned)
				pfree(owned);
		}
		for (int64 e = 1; e <= 2500; e += 43)
		{
			SiftScopeCubeAcc acc;

			SIFT_CHECK(sift_scope_entity_month_cube(&qm, e, 2025 * 12, 2025 * 12 + 5, true, false,
													(SiftScopeShape) {.nmeas = 2, .ndims = 1, .minmax = true}, &acc));
			sift_scube_free(&acc);
		}
		printf("METRIC stress_512k_evicts=%llu deadlocks=%llu cache_bytes=%zu ncx=%d\n",
			   (unsigned long long) g_evict_calls, (unsigned long long) g_evict_deadlocks,
			   (size_t) g_cache_total_bytes, g_fake_ncx);
		SIFT_CHECKF(g_evict_calls > 0, "expected active evictions under 512 KiB pressure");
		SIFT_CHECKF(g_evict_deadlocks == 0,
					"P0 hot_cache 512 KiB pressure had %llu eviction deadlocks",
					(unsigned long long) g_evict_deadlocks);
		sift_scope_meta_close(&qm);
	}

	/* 5b. Single-entity EM + route lookup over multi-MB streams decompresses <= 512 KiB */
	fake_cache_reset(4 * 1024 * 1024);
	reset_io_counters();
	{
		SiftScopeMeta qm = {0};
		SiftScopeCubeAcc acc;
		int64		homes[8];
		uint32		nh = 0;

		SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
		SIFT_CHECK(sift_scope_entity_month_cube(&qm, 1234, 2025 * 12, 2025 * 12 + 5, true, false,
												(SiftScopeShape) {.nmeas = 2, .ndims = 1, .minmax = true}, &acc));
		sift_scube_free(&acc);
		SIFT_CHECK(sift_scope_ent_route(&qm, 15000, homes, 8, &nh) != SIFT_ROUTE_NONE && nh >= 1);
		printf("METRIC oneent_em_route_decomp_bytes=%llu\n", (unsigned long long) g_decomp_bytes);
		SIFT_CHECKF(g_decomp_bytes <= 512 * 1024,
					"P0 1-entity EM+route lookup decompressed %llu bytes (limit 524288)",
					(unsigned long long) g_decomp_bytes);
		sift_scope_meta_close(&qm);
	}

	/* 6. OOM injection during hot_cache put: zero slot leak, subsequent queries succeed */
	fake_cache_reset(4 * 1024 * 1024);
	{
		SiftScopeMeta qm = {0};
		SiftScopeL2Root root;
		SiftScopeCubeAcc acc;

		SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
		for (int i = 0; i < 64; i++)
			(void) pgshim_try(run_oom_put, &qm);
		g_fail_next_cache_alloc = false;
		/* After 64 injected OOMs, cache must still work cleanly with no leaked/dangling slots */
		const SiftScopeL2Root *r = sift_scope_l2_find(&qm, 42, &root);

		SIFT_CHECK(r != NULL && sift_scope_key_cube(&qm, r, SIFT_SCOPE_NO_MONTH, &acc));
		sift_scube_free(&acc);
		sift_scope_meta_close(&qm);
		fake_cache_reset(0);
	}

	/* 7. Full parity across dict, entity_month, ent_route, member_keys with cache disabled (per-reader LRU) */
	fake_cache_reset(0);
	{
		SiftScopeMeta qm = {0};

		SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &qm, SIFT_SMETA_OPEN_LAZY_TOPK));
		for (uint32 idx = 0; idx < 16000; idx += 797)
		{
			char	   *o1 = NULL,
					   *o2 = NULL;
			uint32		l1 = 0,
						l2 = 0;
			const char *s1 = sift_scope_dict_get(&qm, idx, &l1, &o1);
			const char *s2 = sift_scope_dict_get(&ref_meta, idx, &l2, &o2);

			SIFT_CHECK(s1 != NULL && s2 != NULL && l1 == l2 && memcmp(s1, s2, l1) == 0);
			if (o1)
				pfree(o1);
			if (o2)
				pfree(o2);
		}
		for (int64 e = 1; e <= (int64) nentities; e += 997)
		{
			int64		h1[8],
						h2[8];
			uint32		n1 = 0,
						n2 = 0;

			SIFT_CHECK(sift_scope_ent_route(&qm, e, h1, 8, &n1) == sift_scope_ent_route(&ref_meta, e, h2, 8, &n2));
			SIFT_CHECK(n1 == n2 && memcmp(h1, h2, n1 * sizeof(int64)) == 0);
			n1 = sift_scope_member_keys(&qm, e, h1, 8);
			n2 = sift_scope_member_keys(&ref_meta, e, h2, 8);
			SIFT_CHECK(n1 == n2 && memcmp(h1, h2, n1 * sizeof(int64)) == 0);
		}
		for (int64 e = 1; e <= 2500; e += 131)
		{
			SiftScopeCubeAcc c1,
						c2;
			bool		b1 = sift_scope_entity_month_cube(&qm, e, 2025 * 12, 2025 * 12 + 5, true, false,
														  (SiftScopeShape) {.nmeas = 2, .ndims = 1, .minmax = true}, &c1);
			bool		b2 = sift_scope_entity_month_cube(&ref_meta, e, 2025 * 12, 2025 * 12 + 5, true, false,
														  (SiftScopeShape) {.nmeas = 2, .ndims = 1, .minmax = true}, &c2);

			SIFT_CHECK(b1 == b2 && b1 && sift_scube_equal(&c1, &c2));
			sift_scube_free(&c1);
			sift_scube_free(&c2);
		}
		sift_scope_meta_close(&qm);
	}

	sift_scope_meta_close(&ref_meta);
	pfree(raw.data);
	pfree(packed.data);
}

int
main(void)
{
	check_subchunk_and_cache();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_par_pool_busy(void) { pgshim_unreached("sift_par_pool_busy"); }
void sift_par_pool_drain(void) { pgshim_unreached("sift_par_pool_drain"); }
void sift_par_pool_start(void) { pgshim_unreached("sift_par_pool_start"); }
SiftPart * sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id) { pgshim_unreached("sift_part_open"); }
bool sift_worker_paced(void) { pgshim_unreached("sift_worker_paced"); }

Size sift_cache_cx_bytes(MemoryContext cx) { pgshim_unreached("sift_cache_cx_bytes"); }
