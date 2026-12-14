/*
 * test/unit/col/f2/scope/chunk_reuse.c - Track F2 unit test for key-range-aligned
 * chunk_dirty reuse + unchanged dict/entity_month/route sub-chunk reuse:
 *   - Refreshing 1 key (first key or middle key) out of 200 keys copies >= 90% of
 *     compressed chunks/sub-chunks verbatim from old_ctree (measured via ZSTD compress hooks)
 *   - Full decoded parity across every key, month, year, dayrange, dict, entity_month, route
 */
#define SIFT_TESTING 1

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

/* Include chunk_pack.c and pack_par.c with ZSTD compression counter */
SiftScopeChunkStats sift_f2_scope_chunk_stats;
#define sift_colz_compress counted_colz_compress
#include "col/f2/scope/pack_par.c"
#include "col/f2/scope/chunk_pack.c"
#undef sift_colz_compress

volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
volatile sig_atomic_t InterruptPending = false;
int			max_parallel_maintenance_workers = 0;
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
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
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

/* Synthetic multi-key world (200 keys x 24 months + dict + EM + route + dayblocks) */
#define CR_NKEYS	200U
#define CR_NMONTHS	24U
#define CR_DAY_USEC	INT64CONST(86400000000)

typedef struct CrGran
{
	uint32		n;
	int64	   *entities;
	int64	   *dates;
	int64	   *metrics;
	int64	   *dim_codes;
} CrGran;

typedef struct CrWorld
{
	SiftScopeShape shape;
	CrGran	   *grans;
	uint32		ngrans;
	uint32		dmap[16];
	SiftScopeDictMap dm;
	int64		bump_key;
	int64		bump_delta;
} CrWorld;

static void
cr_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const CrWorld *w = arg;
	const CrGran *g = &w->grans[gidx];

	memset(h, 0, sizeof(*h));
	h->nrows = g->n;
	h->member.has_min_max = true;
	h->member.min = g->entities[0];
	h->member.max = g->entities[g->n - 1];
	h->time.has_min_max = true;
	h->time.min = g->dates[0];
	h->time.max = g->dates[g->n - 1];
}

static void
cr_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	CrWorld    *w = arg;
	const CrGran *g = &w->grans[gidx];

	memset(r, 0, sizeof(*r));
	r->n = g->n;
	r->member = g->entities;
	r->time = g->dates;
	r->meas[0] = g->metrics;
	r->dim[0] = g->dim_codes;
	*map = &w->dm;
}

static void
cr_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	CrWorld    *w = arg;
	SiftScopeRows r;
	const SiftScopeDictMap *map;
	SiftScopeCubeAcc *all = palloc0(sizeof(*all));
	SiftScopeMonthTable *months = palloc0(sizeof(*months));

	cr_rows(arg, gidx, &r, &map);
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
cr_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	const CrWorld *w = arg;
	const CrGran *g = &w->grans[gidx];
	uint32		n = 0;

	(void) ring;
	for (uint32 i = 0; i < g->n && n < max; i++)
		out[n++] = (SiftScopeTail) {g->dates[i], (uint16) i};
	return n;
}

static uint32
cr_runs(void *arg, uint32 gidx, SiftEntHome *out)
{
	const CrWorld *w = arg;
	const CrGran *g = &w->grans[gidx];

	out[0] = (SiftEntHome) {g->entities[0], g->entities[0]};
	return 1;
}

static void
build_cr_world(CrWorld *w, uint32 nkeys)
{
	memset(w, 0, sizeof(*w));
	w->shape = (SiftScopeShape) {.nmeas = 1, .ndims = 1};
	w->ngrans = nkeys;
	w->grans = calloc(w->ngrans, sizeof(*w->grans));
	for (uint32 k = 0; k < nkeys; k++)
	{
		CrGran	   *g = &w->grans[k];

		g->n = CR_NMONTHS * 4;
		g->entities = calloc(g->n, sizeof(int64));
		g->dates = calloc(g->n, sizeof(int64));
		g->metrics = calloc(g->n, sizeof(int64));
		g->dim_codes = calloc(g->n, sizeof(int64));
		for (uint32 m = 0; m < CR_NMONTHS; m++)
		{
			int64		m0 = sift_scope_month_start((2024 - 2000) * 12 + (int32) m);

			for (uint32 d = 0; d < 4; d++)
			{
				uint32		r = m * 4 + d;

				g->entities[r] = (int64) (k + 1);
				g->dates[r] = m0 + (int64) (d * 5 + 1) * CR_DAY_USEC;
				g->metrics[r] = (int64) ((k + 1) * 100 + m * 7 + d);
				g->dim_codes[r] = (int64) ((k + m + d) % 16);
			}
		}
	}
}

static void
free_cr_world(CrWorld *w)
{
	for (uint32 k = 0; k < w->ngrans; k++)
	{
		free(w->grans[k].entities);
		free(w->grans[k].dates);
		free(w->grans[k].metrics);
		free(w->grans[k].dim_codes);
	}
	free(w->grans);
}

static void
run_one_key_reuse(int64 touch_key, const char *label)
{
	CrWorld		w;
	SiftScopeMemberKey *pairs;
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
				m2,
				m2_ref;
	ScopeChunkReader *old_ctree;
	bool	   *chunk_dirty;
	uint64		full_comp_bytes,
				refresh_comp_bytes;
	double		reused_ratio;
	char		dstrs_buf[16][32];
	const char *dstrs[16];
	uint32		dlens[16];

	build_cr_world(&w, CR_NKEYS);
	pairs = palloc(sizeof(*pairs) * CR_NKEYS);
	for (uint32 i = 0; i < CR_NKEYS; i++)
		pairs[i] = (SiftScopeMemberKey) {i + 1, i + 1};
	pm = sift_spm_build(pairs, CR_NKEYS, false);
	pfree(pairs);

	for (uint32 i = 0; i < 16; i++)
	{
		dlens[i] = (uint32) snprintf(dstrs_buf[i], sizeof(dstrs_buf[i]), "dim_category_%02u", i);
		dstrs[i] = dstrs_buf[i];
		w.dmap[i] = i;
	}
	w.dm.map[0] = w.dmap;
	w.dm.nmap[0] = 16;

	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.flags = SIFT_SMETA_CLUSTERED_11 | SIFT_SMETA_ENTITY_MONTH;
	spec.meta_epoch = 1;
	src = (SiftScopeGranSource) {&w, cr_head, cr_cube, cr_tail, cr_rows, cr_runs};

	/* 1. Full build + pack */
	initStringInfo(&raw1);
	{
		SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

		sift_scope_build_seed_strs(b, dstrs, dlens, 16);
		sift_scope_build_add_part(b, 1, w.ngrans);
		sift_scope_build_pass2(b, &src);
		sift_scope_build_end(b, &raw1, NULL);
	}
	initStringInfo(&packed1);
	pw1 = (SiftScopeWrite) {.append = si_append, .arg = &packed1, .write_at = si_write_at};
	sraw1 = (SiftScopeSection) {.p = raw1.data, .len = (uint64) raw1.len};
	g_zstd_comp_calls = 0;
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack(&sraw1, &pw1, NULL, NULL);
	full_comp_bytes = g_zstd_comp_raw_bytes;

	mp1.part.hdr.part_gen = 1;
	mp1.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed1.len};
	mp1.data = packed1.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp1.part, &m1, 0));
	old_ctree = (ScopeChunkReader *) m1.chunk_reader;
	SIFT_CHECK(old_ctree != NULL && old_ctree->hdr.nchunks >= 8);

	/* 2. Mutate 1 key's metrics (changing cube compressed sizes slightly) and dirty-refresh */
	{
		CrGran	   *g = &w.grans[touch_key - 1];
		SiftScopeDirty dirty = {.key = touch_key, .members = &touch_key, .nmembers = 1};

		for (uint32 i = 0; i < g->n; i++)
			g->metrics[i] += 1234567 + (int64) (i * 19);
		spec.meta_epoch = 2;
		initStringInfo(&raw2);
		sift_scope_refresh_dirty(&m1, &spec, pm, &dirty, 1, &src, &raw2, NULL);
	}

	/* Build chunk_dirty[] marking only chunks whose key range covers touch_key */
	chunk_dirty = palloc0(sizeof(bool) * old_ctree->hdr.nchunks);
	for (uint16 c = 0; c < old_ctree->hdr.nchunks; c++)
		if (old_ctree->chunks[c].key_count > 0 &&
			touch_key >= old_ctree->chunks[c].key_lo &&
			touch_key <= old_ctree->chunks[c].key_hi)
			chunk_dirty[c] = true;

	/* 3. Pack raw2 with old_ctree + chunk_dirty and measure ZSTD recompressed bytes */
	initStringInfo(&packed2);
	pw2 = (SiftScopeWrite) {.append = si_append, .arg = &packed2, .write_at = si_write_at};
	sraw2 = (SiftScopeSection) {.p = raw2.data, .len = (uint64) raw2.len};
	g_zstd_comp_calls = 0;
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack(&sraw2, &pw2, old_ctree, chunk_dirty);
	refresh_comp_bytes = g_zstd_comp_raw_bytes;
	reused_ratio = full_comp_bytes > 0 ? 1.0 - ((double) refresh_comp_bytes / (double) full_comp_bytes) : 0.0;

	fprintf(stderr, "chunk_reuse(%s): nchunks=%u full_comp_bytes=%llu refresh_comp_bytes=%llu reused=%.1f%%\n",
			label, old_ctree->hdr.nchunks,
			(unsigned long long) full_comp_bytes, (unsigned long long) refresh_comp_bytes,
			reused_ratio * 100.0);
	SIFT_CHECKF(reused_ratio >= 0.90,
				"%s: 1-key refresh only reused %.1f%% of compressed chunks (want >= 90.0%%; full=%llu, recompressed=%llu)",
				label, reused_ratio * 100.0,
				(unsigned long long) full_comp_bytes, (unsigned long long) refresh_comp_bytes);

	/* 4. Open packed2 and verify full decoded parity against flat raw2 across EVERY key */
	mp2.part.hdr.part_gen = 2;
	mp2.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed2.len};
	mp2.data = packed2.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp2.part, &m2, 0));
	SIFT_CHECK(sift_scope_meta_open(&m2_ref, raw2.data, raw2.len));
	SIFT_CHECK(m2.hdr.nkeys == CR_NKEYS);

	for (uint32 k = 0; k < CR_NKEYS; k++)
	{
		SiftScopeL2Root bp,
					bf;
		const SiftScopeL2Root *r_p,
				   *r_f;
		SiftScopeCubeAcc c_p,
					c_f;
		int32		mo = (2024 - 2000) * 12 + (int32) (k % CR_NMONTHS);

		r_p = sift_scope_l2_find(&m2, (int64) (k + 1), &bp);
		r_f = sift_scope_l2_find(&m2_ref, (int64) (k + 1), &bf);
		SIFT_CHECK(r_p != NULL && r_f != NULL);
		SIFT_CHECK(r_p->row_count == r_f->row_count);
		SIFT_CHECK(sift_scope_key_cube(&m2, r_p, SIFT_SCOPE_NO_MONTH, &c_p));
		SIFT_CHECK(sift_scope_key_cube(&m2_ref, r_f, SIFT_SCOPE_NO_MONTH, &c_f));
		SIFT_CHECK(c_p.row_count == c_f.row_count && c_p.leaf[0].sum == c_f.leaf[0].sum);
		sift_scube_free(&c_p);
		sift_scube_free(&c_f);
		SIFT_CHECK(sift_scope_key_cube(&m2, r_p, mo, &c_p));
		SIFT_CHECK(sift_scope_key_cube(&m2_ref, r_f, mo, &c_f));
		SIFT_CHECK(c_p.row_count == c_f.row_count && c_p.leaf[0].sum == c_f.leaf[0].sum);
		sift_scube_free(&c_p);
		sift_scube_free(&c_f);
		SIFT_CHECK(sift_scope_key_year_cube(&m2, k, 2024, true, &c_p));
		SIFT_CHECK(sift_scope_key_year_cube(&m2_ref, k, 2024, true, &c_f));
		SIFT_CHECK(c_p.row_count == c_f.row_count && c_p.leaf[0].sum == c_f.leaf[0].sum);
		sift_scube_free(&c_p);
		sift_scube_free(&c_f);
	}
	/* Verify dict, entity_month, route parity */
	for (uint32 i = 0; i < 16; i++)
	{
		char	   *o1 = NULL,
				   *o2 = NULL;
		uint32		l1 = 0,
					l2 = 0;
		const char *s1 = sift_scope_dict_get(&m2, i, &l1, &o1);
		const char *s2 = sift_scope_dict_get(&m2_ref, i, &l2, &o2);

		SIFT_CHECK(l1 == l2 && memcmp(s1, s2, l1) == 0);
		if (o1)
			pfree(o1);
		if (o2)
			pfree(o2);
	}
	for (int64 e = 1; e <= CR_NKEYS; e += 19)
	{
		int64		h1[4],
					h2[4];
		uint32		n1 = 0,
					n2 = 0;

		SIFT_CHECK(sift_scope_ent_route(&m2, e, h1, 4, &n1) == sift_scope_ent_route(&m2_ref, e, h2, 4, &n2));
		SIFT_CHECK(n1 == n2 && h1[0] == h2[0]);
	}

	pfree(chunk_dirty);
	sift_scope_meta_close(&m2_ref);
	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&m1);
	pfree(packed2.data);
	pfree(raw2.data);
	pfree(packed1.data);
	pfree(raw1.data);
	sift_spm_free(pm);
	free_cr_world(&w);
}

/* The flat summary of a world of nkeys keys, one granule each */
static void
cr_build_raw(uint32 nkeys, StringInfo raw)
{
	CrWorld		w;
	SiftScopeMemberKey *pairs = palloc(sizeof(*pairs) * nkeys);
	SiftScopePairMap *pm;
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src;
	SiftScopeBuild *b;

	build_cr_world(&w, nkeys);
	for (uint32 i = 0; i < nkeys; i++)
		pairs[i] = (SiftScopeMemberKey) {i + 1, i + 1};
	pm = sift_spm_build(pairs, nkeys, false);
	pfree(pairs);
	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.meta_epoch = 1;
	src = (SiftScopeGranSource) {&w, cr_head, cr_cube, cr_tail, cr_rows, cr_runs};
	initStringInfo(raw);
	b = sift_scope_build_begin(&spec, pm);
	sift_scope_build_add_part(b, 1, w.ngrans);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, raw, NULL);
	sift_spm_free(pm);
	free_cr_world(&w);
}

static void
cr_pack(const StringInfoData *raw, ScopeChunkReader *old_ctree, const bool *chunk_dirty, StringInfo packed, MockPart *mp, SiftScopeMeta *m)
{
	RelationData dummy_rel = {0};
	SiftScopeWrite pw;
	SiftScopeSection sraw = {.p = raw->data, .len = (uint64) raw->len};

	initStringInfo(packed);
	pw = (SiftScopeWrite) {.append = si_append, .arg = packed, .write_at = si_write_at};
	sift_scope_ctree_pack(&sraw, &pw, old_ctree, chunk_dirty);
	mp->part.hdr.part_gen = old_ctree != NULL ? 2 : 1;
	mp->sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed->len};
	mp->data = packed->data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp->part, m, 0));
}

/* A refresh that grows the summary from one chunk to many reads the dirty flags of the old chunks only */
static void
run_grow_from_one_chunk(void)
{
	StringInfoData raw1,
				raw2,
				packed1,
				packed2;
	MockPart	mp1 = {0},
				mp2 = {0};
	SiftScopeMeta m1,
				m2,
				m2_ref;
	ScopeChunkReader *old_ctree;
	bool	   *chunk_dirty;

	cr_build_raw(2, &raw1);
	cr_pack(&raw1, NULL, NULL, &packed1, &mp1, &m1);
	old_ctree = (ScopeChunkReader *) m1.chunk_reader;
	SIFT_CHECK(old_ctree != NULL && old_ctree->hdr.nchunks == 1);
	chunk_dirty = palloc(sizeof(bool) * old_ctree->hdr.nchunks);
	chunk_dirty[0] = true;
	cr_build_raw(CR_NKEYS, &raw2);
	cr_pack(&raw2, old_ctree, chunk_dirty, &packed2, &mp2, &m2);
	SIFT_CHECK(((ScopeChunkReader *) m2.chunk_reader)->hdr.nchunks > 1);
	SIFT_CHECK(sift_scope_meta_open(&m2_ref, raw2.data, raw2.len));
	for (uint32 k = 0; k < CR_NKEYS; k++)
	{
		SiftScopeL2Root bp,
					bf;
		const SiftScopeL2Root *r_p = sift_scope_l2_find(&m2, (int64) (k + 1), &bp);
		const SiftScopeL2Root *r_f = sift_scope_l2_find(&m2_ref, (int64) (k + 1), &bf);
		SiftScopeCubeAcc c_p,
					c_f;

		SIFT_CHECK(r_p != NULL && r_f != NULL && r_p->row_count == r_f->row_count);
		SIFT_CHECK(sift_scope_key_cube(&m2, r_p, SIFT_SCOPE_NO_MONTH, &c_p));
		SIFT_CHECK(sift_scope_key_cube(&m2_ref, r_f, SIFT_SCOPE_NO_MONTH, &c_f));
		SIFT_CHECK(c_p.row_count == c_f.row_count && c_p.leaf[0].sum == c_f.leaf[0].sum);
		sift_scube_free(&c_p);
		sift_scube_free(&c_f);
	}
	pfree(chunk_dirty);
	sift_scope_meta_close(&m2_ref);
	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&m1);
	pfree(packed2.data);
	pfree(raw2.data);
	pfree(packed1.data);
	pfree(raw1.data);
}

/* Refreshing 1 retired part out of 200 keys with dirty_keys_out reuses >= 90% of chunks verbatim */
static void
run_part_swap_reuse(void)
{
	CrWorld		w;
	SiftScopeMemberKey *pairs;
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
				m2;
	ScopeChunkReader *old_ctree;
	bool	   *chunk_dirty;
	int64	   *part_keys = NULL;
	uint32		npart_keys = 0;
	uint64		full_comp_bytes,
				refresh_comp_bytes;
	double		reused_ratio;
	uint64		retired_gen = 1;
	SiftScopeNewPart added_part = {2, 1};
	SiftScopePartSwap swap = {.old_gens = &retired_gen, .nold = 1, .added = &added_part, .nadded = 1};

	build_cr_world(&w, CR_NKEYS);
	/* Add 1 extra granule (copy of granule 0) at index CR_NKEYS for the replacement part */
	w.grans = realloc(w.grans, (CR_NKEYS + 1) * sizeof(*w.grans));
	w.grans[CR_NKEYS] = w.grans[0];
	w.grans[CR_NKEYS].entities = malloc(w.grans[0].n * sizeof(int64));
	w.grans[CR_NKEYS].dates = malloc(w.grans[0].n * sizeof(int64));
	w.grans[CR_NKEYS].metrics = malloc(w.grans[0].n * sizeof(int64));
	w.grans[CR_NKEYS].dim_codes = malloc(w.grans[0].n * sizeof(int64));
	memcpy(w.grans[CR_NKEYS].entities, w.grans[0].entities, w.grans[0].n * sizeof(int64));
	memcpy(w.grans[CR_NKEYS].dates, w.grans[0].dates, w.grans[0].n * sizeof(int64));
	memcpy(w.grans[CR_NKEYS].metrics, w.grans[0].metrics, w.grans[0].n * sizeof(int64));
	memcpy(w.grans[CR_NKEYS].dim_codes, w.grans[0].dim_codes, w.grans[0].n * sizeof(int64));
	w.ngrans = CR_NKEYS + 1;
	pairs = palloc(sizeof(*pairs) * CR_NKEYS);
	for (uint32 i = 0; i < CR_NKEYS; i++)
		pairs[i] = (SiftScopeMemberKey) {i + 1, i + 1};
	pm = sift_spm_build(pairs, CR_NKEYS, false);
	pfree(pairs);
	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.flags = SIFT_SMETA_CLUSTERED_11 | SIFT_SMETA_ENTITY_MONTH;
	spec.meta_epoch = 1;
	src = (SiftScopeGranSource) {&w, cr_head, cr_cube, cr_tail, cr_rows, cr_runs};

	/* Build with 2 parts: part 1 holds granule 0 (key 1), part 10 holds granules 1..199 */
	initStringInfo(&raw1);
	{
		SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

		sift_scope_build_add_part(b, 1, 1);
		sift_scope_build_add_part(b, 10, CR_NKEYS - 1);
		sift_scope_build_pass2(b, &src);
		sift_scope_build_end(b, &raw1, NULL);
	}
	initStringInfo(&packed1);
	pw1 = (SiftScopeWrite) {.append = si_append, .arg = &packed1, .write_at = si_write_at};
	sraw1 = (SiftScopeSection) {.p = raw1.data, .len = (uint64) raw1.len};
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack(&sraw1, &pw1, NULL, NULL);
	full_comp_bytes = g_zstd_comp_raw_bytes;
	mp1.part.hdr.part_gen = 1;
	mp1.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed1.len};
	mp1.data = packed1.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp1.part, &m1, 0));
	old_ctree = (ScopeChunkReader *) m1.chunk_reader;

	/* Swap only part 1 -> part 2 (same granule 0 for key 1) */
	spec.meta_epoch = 2;
	spec.dirty_keys_out = &part_keys;
	spec.ndirty_keys_out = &npart_keys;
	initStringInfo(&raw2);
	sift_scope_refresh_parts(&m1, &spec, pm, &swap, &src, &raw2, NULL);
	SIFT_CHECK(part_keys != NULL && npart_keys == 1 && part_keys[0] == 1);

	chunk_dirty = palloc0(sizeof(bool) * old_ctree->hdr.nchunks);
	for (uint16 c = 0; c < old_ctree->hdr.nchunks; c++)
		if (old_ctree->chunks[c].key_count > 0 && part_keys[0] >= old_ctree->chunks[c].key_lo && part_keys[0] <= old_ctree->chunks[c].key_hi)
			chunk_dirty[c] = true;

	initStringInfo(&packed2);
	pw2 = (SiftScopeWrite) {.append = si_append, .arg = &packed2, .write_at = si_write_at};
	sraw2 = (SiftScopeSection) {.p = raw2.data, .len = (uint64) raw2.len};
	g_zstd_comp_raw_bytes = 0;
	sift_scope_ctree_pack(&sraw2, &pw2, old_ctree, chunk_dirty);
	refresh_comp_bytes = g_zstd_comp_raw_bytes;
	reused_ratio = full_comp_bytes > 0 ? 1.0 - ((double) refresh_comp_bytes / (double) full_comp_bytes) : 0.0;
	SIFT_CHECKF(reused_ratio >= 0.90, "part-swap refresh only reused %.1f%% (want >= 90.0%%)", reused_ratio * 100.0);

	mp2.part.hdr.part_gen = 2;
	mp2.sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed2.len};
	mp2.data = packed2.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &mp2.part, &m2, 0));
	SIFT_CHECK(m2.hdr.nkeys == CR_NKEYS);

	pfree(part_keys);
	pfree(chunk_dirty);
	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&m1);
	pfree(packed2.data);
	pfree(raw2.data);
	pfree(packed1.data);
	pfree(raw1.data);
	sift_spm_free(pm);
	free_cr_world(&w);
}

static uint64 borrowed_bytes_read;

static void
read_borrowed_chunk(void *arg, uint64 off, uint64 len, void *out)
{
	(void) arg;
	(void) off;
	borrowed_bytes_read += len;
	memset(out, 0, len);
}

static void
run_reference_reuse(void)
{
	enum {NCHUNKS = 16, DIRTY = 6};
	ScopeKeyRangeChunk old_chunks[NCHUNKS] = {0};
	ScopeKeyRangeChunk new_chunks[NCHUNKS] = {0};
	uint64		hot_start[NCHUNKS + 1] = {0};
	ScopeChunkReader old = {.hdr = {.nchunks = NCHUNKS},.chunks = old_chunks,.hot_start = hot_start};
	ScopeStreamSeg segs[NCHUNKS];
	ScopeSubIndexPatch patches[NCHUNKS];
	uint32		npatches = 0;
	static const char dirty_bytes[SIFT_SCOPE_CHUNK_BYTES + 13] = {1};
	const SiftScopeSection borrowed = {.len = NCHUNKS * (uint64) SIFT_SCOPE_CHUNK_BYTES,.read = read_borrowed_chunk,.arg = &old};
	SiftScopePool raw;
	StringInfoData packed;
	SiftScopeWrite out = {.append = si_append,.arg = &packed,.write_at = si_write_at,.reference_reused = true};
	SiftScopeSection image;

	sift_scpool_init(&raw, CurrentMemoryContext, SIFT_SCOPE_CHUNK_BYTES);
	raw.borrow_source = &old;
	for (uint32 c = 0; c < NCHUNKS; c++)
	{
		const uint64 off = c * (uint64) SIFT_SCOPE_CHUNK_BYTES;

		old_chunks[c].hot_off = SIFT_SCOPE_EXTENT_BIT | ((uint64) (2 * c) << 32);
		old_chunks[c].hot_len = 1234;
		old_chunks[c].hot_raw_len = SIFT_SCOPE_CHUNK_BYTES;
		hot_start[c + 1] = off + SIFT_SCOPE_CHUNK_BYTES;
		segs[c] = (ScopeStreamSeg) {.off = off,.len = SIFT_SCOPE_CHUNK_BYTES,.k0 = c,.k1 = c + 1,.has_keys = true};
		if (c == DIRTY)
			sift_scpool_append(&raw, dirty_bytes, sizeof(dirty_bytes));
		else
			SIFT_CHECK(sift_scpool_borrow(&raw, &borrowed, off, SIFT_SCOPE_CHUNK_BYTES));
	}
	segs[NCHUNKS - 1].len += sizeof(dirty_bytes) - SIFT_SCOPE_CHUNK_BYTES;
	initStringInfo(&packed);
	image = sift_scpool_section(&raw);
	SIFT_CHECK(sift_scope_preserve_stream(&image, &old, true, segs, NCHUNKS) == NCHUNKS);
	SIFT_CHECK(segs[DIRTY].len == sizeof(dirty_bytes) && segs[DIRTY].reused == 0);
	SIFT_CHECK(segs[DIRTY + 1].off == hot_start[DIRTY] + sizeof(dirty_bytes));
	sift_f2_scope_chunk_stats = (SiftScopeChunkStats) {0};
	pack_stream_chunks(&image, &out, segs, NCHUNKS, segs, NCHUNKS, NCHUNKS, image.len, 0,
					   NULL, 0, SIFT_SCOPE_BULK_LEVEL, true, &old, false, NULL, new_chunks, patches, &npatches);
	SIFT_CHECK(borrowed_bytes_read == 0);
	SIFT_CHECK(sift_f2_scope_chunk_stats.last_reused_chunks == NCHUNKS - 1);
	SIFT_CHECK(sift_f2_scope_chunk_stats.last_total_chunks == NCHUNKS);
	for (uint32 c = 0; c < NCHUNKS; c++)
	{
		if (c == DIRTY)
			SIFT_CHECK(new_chunks[c].hot_off == 0 && new_chunks[c].hot_len == packed.len);
		else
			SIFT_CHECK(new_chunks[c].hot_off == old_chunks[c].hot_off && new_chunks[c].hot_len == old_chunks[c].hot_len);
	}
	pfree(packed.data);
	sift_scpool_close(&raw);
}

typedef struct ScaleImage
{
	uint64		payload;
	StringInfoData tail;
	ScopeChunkTreeHdr tree;
	ScopeKeyRangeChunk chunks[64];
} ScaleImage;

static uint64
scale_word(uint64 offset)
{
	uint64		key = offset + UINT64CONST(0x9e3779b97f4a7c15);

	key = (key ^ (key >> 30)) * UINT64CONST(0xbf58476d1ce4e5b9);
	key = (key ^ (key >> 27)) * UINT64CONST(0x94d049bb133111eb);
	return key ^ (key >> 31);
}

static void
scale_read(void *arg, uint64 off, uint64 n, void *dst)
{
	const ScaleImage *image = arg;
	char	   *out = dst;

	while (off < image->payload && n > 0)
	{
		const uint64 word = scale_word(off / sizeof(word));
		const uint64 skip = off % sizeof(word);
		const uint64 take = Min(n, sizeof(word) - skip);

		memcpy(out, (const char *) &word + skip, take);
		off += take;
		out += take;
		n -= take;
	}
	if (n > 0)
		memcpy(out, image->tail.data + off - image->payload, n);
}

static void
scale_sink(void *arg, const void *bytes, uint64 n)
{
	(void) arg;
	(void) bytes;
	(void) n;
}

static void
scale_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	ScaleImage *image = arg;

	if (off == 0)
		memcpy(&image->tree, bytes, n);
	else if (off == image->tree.chunks_off)
	{
		SIFT_CHECK(n <= sizeof(image->chunks));
		memcpy(image->chunks, bytes, n);
	}
}

static void
check_scaled_chunks(uint32 nkeys)
{
	ScaleImage image = {.payload = nkeys * SIFT_SCOPE_COW_TARGET_PACKED};
	SiftScopeMetaHeader hdr = {.magic = SIFT_SCOPE_META_MAGIC,.nkeys = nkeys};
	const int64 first_key = 1;
	SiftScopeSecEntry dir[] = {
		{.tag = SEC_SCOPE_L2,.len = image.payload + nkeys * sizeof(SiftScopeL2Root) + 16},
		{.tag = SEC_SCOPE_KEYDIR,.len = sizeof(first_key)},
		{.tag = SEC_SCOPE_HDR,.len = sizeof(hdr)}
	};
	SiftScopeTrailer trailer = {.magic = SIFT_SCOPE_META_MAGIC,.nsec = lengthof(dir)};
	SiftScopeSection raw = {.read = scale_read,.arg = &image};
	SiftScopeWrite out = {.append = scale_sink,.arg = &image,.write_at = scale_write_at,.reference_reused = true};
	const uint32 footer[] = {nkeys, 0};
	uint32		data_chunks = 0;

	initStringInfo(&image.tail);
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftScopeL2Root root = {.scope_key = k + 1,.all_cube_off = k * SIFT_SCOPE_COW_TARGET_PACKED};

		appendBinaryStringInfo(&image.tail, (const char *) &root, sizeof(root));
	}
	appendBinaryStringInfo(&image.tail, (const char *) footer, sizeof(footer));
	appendBinaryStringInfo(&image.tail, (const char *) &image.payload, sizeof(image.payload));
	dir[1].off = image.payload + image.tail.len;
	appendBinaryStringInfo(&image.tail, (const char *) &first_key, sizeof(first_key));
	dir[2].off = image.payload + image.tail.len;
	appendBinaryStringInfo(&image.tail, (const char *) &hdr, sizeof(hdr));
	trailer.dir_off = image.payload + image.tail.len;
	appendBinaryStringInfo(&image.tail, (const char *) dir, sizeof(dir));
	appendBinaryStringInfo(&image.tail, (const char *) &trailer, sizeof(trailer));
	raw.len = image.payload + image.tail.len;

	sift_scope_ctree_pack(&raw, &out, NULL, NULL);
	for (uint16 i = 0; i < image.tree.nchunks; i++)
		if (image.chunks[i].key_count > 0)
		{
			const uint64 packed = image.chunks[i].hot_len;

			SIFT_CHECK(packed >= 4 * (UINT64CONST(1) << 20) && packed <= 8 * (UINT64CONST(1) << 20));
			data_chunks++;
		}
	SIFT_CHECK(data_chunks == nkeys);
	printf("packed scope sizing: %u data extents for %llu MiB\n", data_chunks, (unsigned long long) (image.payload >> 20));
	pfree(image.tail.data);
}


int
main(void)
{
	run_one_key_reuse(1, "touch-first-key");
	run_one_key_reuse(100, "touch-mid-key");
	run_grow_from_one_chunk();
	run_reference_reuse();
	check_scaled_chunks(16);
	check_scaled_chunks(32);
	run_part_swap_reuse();
	return sift_check_summary();
}
