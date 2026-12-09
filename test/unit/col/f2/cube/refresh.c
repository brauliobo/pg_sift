/*
 * test/unit/col/f2/cube/refresh_f2.c - Track F2 unit tests:
 *   1. 2-point scaling refresh peak RAM (50 vs 400 keys x 200 months + DUAL_EXCL <= 1.3x)
 *      + DUAL_EXCL L2 spill accounting & eviction under tight budget
 *   2. keys_touched exact members (granule {1, 1000} does not touch key owning 500)
 *   3. SIFT_SMETA_OFF64 > 4 GiB round-trip for L0_SLICE, L1, L2 (+ legacy 32-bit compat)
 *   4. Repeated retire/add compactions preserve SIFT_SMETA_ENTITY_MONTH
 *   5. route.c periodic dedup, low-RAM write_parts, delta_merge/union parity, n > UINT32_MAX guard
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/refresh_policy.h"
#include "core/memtrack.h"
#include "storage/fd.h"

#ifndef SIFT_SEC_FOOTER_OFF64
#define SIFT_SEC_FOOTER_OFF64 (UINT32_C(1) << 0)
#endif

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

static bool sampling_mem = false;
static size_t sample_peak = 0;
static uint32 sample_ticks = 0;

static inline void
sample_mem_now(void)
{
	if (sampling_mem)
	{
		size_t		cur = pgshim_live_bytes();

		if (cur > sample_peak)
			sample_peak = cur;
	}
}

void
ProcessInterrupts(void)
{
	sample_mem_now();
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	(void) context;
	(void) recurse;
	return pgshim_live_bytes();
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

/* External raw buffer outside pgshim accounting so blobs do not skew working RAM */
typedef struct RawBuf
{
	char	   *data;
	uint64		len;
	uint64		cap;
} RawBuf;

static void
rawbuf_free(RawBuf *b)
{
	free(b->data);
	memset(b, 0, sizeof(*b));
}

static void
rawbuf_append(void *arg, const void *bytes, uint64 len)
{
	RawBuf	   *b = arg;

	if ((++sample_ticks & 127U) == 0)
		sample_mem_now();
	if (len == 0)
		return;
	if (b->len + len > b->cap)
	{
		uint64		ncap = b->cap == 0 ? 65536 : b->cap;

		while (ncap < b->len + len)
			ncap *= 2;
		b->data = realloc(b->data, (size_t) ncap);
		SIFT_CHECK(b->data != NULL);
		b->cap = ncap;
	}
	memcpy(b->data + b->len, bytes, (size_t) len);
	b->len += len;
}

static void
rawbuf_read(void *arg, uint64 off, uint64 len, void *dst)
{
	const RawBuf *b = arg;

	SIFT_CHECK(off + len <= b->len);
	memcpy(dst, b->data + off, (size_t) len);
}

/* ---------------------------------------------------------------------------
 * Synthetic OLAP world (entities, entity_groups, facts, event_date, metrics, excl_col)
 * ------------------------------------------------------------------------- */
#define W_DAY_USEC	INT64CONST(86400000000)

typedef struct SimGran
{
	uint32		n;
	int64	   *entities;
	int64	   *event_dates;
	uint8	   *time_null;
	int64	   *metrics;
	uint8	   *excl;
} SimGran;

typedef struct SimWorld
{
	SiftScopeShape shape;
	SimGran    *grans;
	uint32		ngrans;
	uint32		cap_grans;
	bool		use_runs;
	uint32	   *gran_reads;
} SimWorld;

static void
sim_free(SimWorld *w)
{
	for (uint32 g = 0; g < w->ngrans; g++)
	{
		free(w->grans[g].entities);
		free(w->grans[g].event_dates);
		free(w->grans[g].time_null);
		free(w->grans[g].metrics);
		free(w->grans[g].excl);
	}
	free(w->grans);
	free(w->gran_reads);
	memset(w, 0, sizeof(*w));
}

static uint32
sim_add_gran(SimWorld *w, uint32 n)
{
	SimGran    *gr;

	if (w->ngrans == w->cap_grans)
	{
		uint32		old_cap = w->cap_grans;

		w->cap_grans = w->cap_grans == 0 ? 64 : w->cap_grans * 2;
		w->grans = realloc(w->grans, (size_t) w->cap_grans * sizeof(*w->grans));
		w->gran_reads = realloc(w->gran_reads, (size_t) w->cap_grans * sizeof(*w->gran_reads));
		SIFT_CHECK(w->grans != NULL && w->gran_reads != NULL);
		memset(w->gran_reads + old_cap, 0, (size_t) (w->cap_grans - old_cap) * sizeof(*w->gran_reads));
	}
	gr = &w->grans[w->ngrans];
	gr->n = n;
	gr->entities = calloc(Max(n, 1), sizeof(int64));
	gr->event_dates = calloc(Max(n, 1), sizeof(int64));
	gr->time_null = calloc(Max(n, 1), sizeof(uint8));
	gr->metrics = calloc(Max(n, 1), sizeof(int64));
	gr->excl = calloc(Max(n, 1), sizeof(uint8));
	SIFT_CHECK(gr->entities && gr->event_dates && gr->time_null && gr->metrics && gr->excl);
	return w->ngrans++;
}

static void
sim_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SimWorld   *w = arg;
	const SimGran *gr = &w->grans[gidx];

	if (w->gran_reads != NULL)
		w->gran_reads[gidx]++;
	memset(h, 0, sizeof(*h));
	h->nrows = gr->n;
	if (gr->n == 0)
		return;
	h->member.has_min_max = true;
	h->member.min = h->member.max = gr->entities[0];
	h->has_filter_zone = true;
	for (uint32 i = 0; i < gr->n; i++)
	{
		if (gr->entities[i] < h->member.min)
			h->member.min = gr->entities[i];
		if (gr->entities[i] > h->member.max)
			h->member.max = gr->entities[i];
		if (gr->time_null != NULL && gr->time_null[i])
			h->time.nnull++;
		else if (!h->time.has_min_max)
		{
			h->time.has_min_max = true;
			h->time.min = h->time.max = gr->event_dates[i];
		}
		else
		{
			if (gr->event_dates[i] < h->time.min)
				h->time.min = gr->event_dates[i];
			if (gr->event_dates[i] > h->time.max)
				h->time.max = gr->event_dates[i];
		}
		if (!gr->excl[i])
			h->filter.nnull++;
	}
}

static void
sim_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	SimWorld   *w = arg;
	const SimGran *gr = &w->grans[gidx];

	if (w->gran_reads != NULL)
		w->gran_reads[gidx]++;
	memset(r, 0, sizeof(*r));
	r->n = gr->n;
	r->member = gr->entities;
	r->time = gr->event_dates;
	r->time_null = gr->time_null;
	r->meas[0] = gr->metrics;
	if (w->shape.ndims > 0)
		r->dim[0] = gr->event_dates;
	r->excluded = gr->excl;
	*map = NULL;
}

static void
sim_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	const SimWorld *w = arg;
	SiftScopeRows r;
	const SiftScopeDictMap *map;
	SiftScopeCubeAcc *all = palloc0(sizeof(*all));
	SiftScopeMonthTable *months = palloc0(sizeof(*months));

	sim_rows(arg, gidx, &r, &map);
	sift_scube_init(all, w->shape);
	sift_smonth_init(months);
	for (uint32 i = 0; i < r.n; i++)
		if (!r.excluded[i])
		{
			sift_scube_add_row(all, &r, i, NULL, NULL);
			sift_smonth_add_rows(months, w->shape, &r, &i, 1, NULL, NULL);
		}
	c->all = all;
	c->months = months;
}

static uint32
sim_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	const SimWorld *w = arg;
	const SimGran *gr = &w->grans[gidx];
	uint32		n = 0;

	(void) ring;
	for (uint32 i = 0; i < gr->n && n < max; i++)
		out[n++] = (SiftScopeTail) {gr->event_dates[i], (uint16) i};
	return n;
}

static uint32
sim_runs(void *arg, uint32 gidx, SiftEntHome *out)
{
	const SimWorld *w = arg;
	const SimGran *gr = &w->grans[gidx];
	uint32		n = 0;

	for (uint32 i = 0; i < gr->n; i++)
	{
		bool		seen = false;

		for (uint32 j = 0; j < n; j++)
			if (out[j].entity_id == gr->entities[i])
			{
				seen = true;
				break;
			}
		if (!seen)
			out[n++] = (SiftEntHome) {gr->entities[i], gr->entities[i]};
	}
	return n;
}

static SiftScopeGranSource
sim_source(SimWorld *w)
{
	return (SiftScopeGranSource) {
		.arg = w,
		.head = sim_head,
		.cube = sim_cube,
		.tail_ring = sim_tail,
		.rows = sim_rows,
		.runs = w->use_runs ? sim_runs : NULL
	};
}

static SiftScopePairMap *
make_pm_1to1(uint32 nkeys, int64 base_key)
{
	SiftScopeMemberKey *pairs = palloc(sizeof(*pairs) * nkeys);
	SiftScopePairMap *pm;

	for (uint32 i = 0; i < nkeys; i++)
		pairs[i] = (SiftScopeMemberKey) {base_key + i, base_key + i};
	pm = sift_spm_build(pairs, nkeys, false);
	pfree(pairs);
	return pm;
}

/* ---------------------------------------------------------------------------
 * Test 1: 2-point scaling refresh peak RAM (50 vs 400 keys x 200 months + DUAL_EXCL)
 *         + DUAL_EXCL spill accounting & eviction under tight budget
 * ------------------------------------------------------------------------- */
static size_t
measure_refresh_peak(uint32 nkeys, uint32 nmonths, SiftScopeBuildStats *build_st_out)
{
	SimWorld	w = {.shape = {.nmeas = 1}, .use_runs = true};
	SiftScopePairMap *pm;
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src;
	RawBuf		base_buf = {0},
				ref_buf = {0};
	SiftScopeWrite out_w = {.append = rawbuf_append, .arg = &base_buf};
	SiftScopeMeta old_m,
				new_m;
	SiftScopeSection base_sec,
				ref_sec;
	SiftScopeBuild *b;
	SiftScopeBuildStats build_st = {0};
	size_t		peak_delta = 0;

	/* 20 granules spanning nmonths (10 months/granule), each key gets 1 live + 1 excl row per month */
	const uint32 ngrans = 20;
	const uint32 m_per_g = nmonths / ngrans;

	for (uint32 g = 0; g < ngrans; g++)
	{
		uint32		rows_per_g = nkeys * m_per_g * 2;
		uint32		gi = sim_add_gran(&w, rows_per_g);
		SimGran    *gr = &w.grans[gi];
		uint32		at = 0;

		for (uint32 m = 0; m < m_per_g; m++)
		{
			int32		mo = (int32) (g * m_per_g + m);
			int64		ts = sift_scope_month_start(2000 * 12 + mo) + W_DAY_USEC * (1 + (mo % 20));

			for (uint32 k = 0; k < nkeys; k++)
			{
				gr->entities[at] = (int64) (k + 1);
				gr->event_dates[at] = ts;
				gr->metrics[at] = (int64) (k + 10);
				gr->excl[at] = 0;
				at++;
				gr->entities[at] = (int64) (k + 1);
				gr->event_dates[at] = ts + W_DAY_USEC;
				gr->metrics[at] = (int64) (k + 100);
				gr->excl[at] = 1;
				at++;
			}
		}
	}

	pm = make_pm_1to1(nkeys, 1);
	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.null_filter_leaf = 2;
	spec.flags = SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_ENTITY_MONTH;
	spec.ntopk_rings = 1;
	spec.meta_epoch = 1;
	spec.mem_budget = 256U * 1024U;
	spec.pool_limit = 64U * 1024U;
	spec.output = &out_w;
	src = sim_source(&w);

	b = sift_scope_build_begin(&spec, pm);
	sift_scope_build_add_part(b, 1, ngrans);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, NULL, &build_st);
	if (build_st_out != NULL)
		*build_st_out = build_st;

	base_sec = (SiftScopeSection) {.len = base_buf.len, .read = rawbuf_read, .arg = &base_buf};
	SIFT_CHECK(sift_scope_meta_open_range(&old_m, &base_sec, 0));

	/* Dirty-refresh 1 key (key 1) and measure peak working RAM delta during refresh */
	{
		int64		m1 = 1;
		SiftScopeDirty dirty = {.key = 1, .members = &m1, .nmembers = 1};
		SiftScopeWrite ref_w = {.append = rawbuf_append, .arg = &ref_buf};
		SiftScopeBuildSpec rspec = spec;
		size_t		baseline;

		rspec.meta_epoch = 2;
		rspec.output = &ref_w;
		baseline = pgshim_live_bytes();
		sample_peak = baseline;
		sample_ticks = 0;
		sampling_mem = true;
		sift_scope_refresh_dirty(&old_m, &rspec, pm, &dirty, 1, &src, NULL, NULL);
		sample_mem_now();
		sampling_mem = false;
		peak_delta = sample_peak > baseline ? sample_peak - baseline : 0;
	}

	ref_sec = (SiftScopeSection) {.len = ref_buf.len, .read = rawbuf_read, .arg = &ref_buf};
	SIFT_CHECK(sift_scope_meta_open_range(&new_m, &ref_sec, 0));
	SIFT_CHECK(new_m.hdr.nkeys == nkeys);
	/* Verify live + excluded parity on refreshed key 1 and untouched last key */
	for (uint32 ki = 0; ki < 2; ki++)
	{
		uint32		k = ki == 0 ? 0 : nkeys - 1;
		SiftScopeL2Root r;
		SiftScopeCubeAcc live_c,
					excl_c;

		SIFT_CHECK(sift_scope_l2_find(&new_m, (int64) (k + 1), &r) != NULL);
		SIFT_CHECK(sift_scope_key_cube(&new_m, &r, SIFT_SCOPE_NO_MONTH, &live_c));
		SIFT_CHECKF(live_c.row_count == nmonths, "key %u live rows %llu != %u",
					k + 1, (unsigned long long) live_c.row_count, nmonths);
		SIFT_CHECK(live_c.leaf[0].sum == (SiftCI128) nmonths * (k + 10));
		sift_scube_free(&live_c);

		SIFT_CHECK(sift_scope_excl_cube(&new_m, k, SIFT_SCOPE_NO_MONTH, &excl_c));
		SIFT_CHECKF(excl_c.row_count == nmonths, "key %u excl rows %llu != %u",
					k + 1, (unsigned long long) excl_c.row_count, nmonths);
		SIFT_CHECK(excl_c.leaf[0].sum == (SiftCI128) nmonths * (k + 100));
		sift_scube_free(&excl_c);
	}

	sift_scope_meta_close(&new_m);
	sift_scope_meta_close(&old_m);
	sift_spm_free(pm);
	rawbuf_free(&ref_buf);
	rawbuf_free(&base_buf);
	sim_free(&w);
	return peak_delta;
}

static void
test_scaling_refresh_and_excl_spill(void)
{
	SiftScopeBuildStats st400 = {0},
				st512 = {0},
				st4096 = {0};
	size_t		peak400 = measure_refresh_peak(400, 200, &st400);
	size_t		peak512 = measure_refresh_peak(512, 20, &st512);
	size_t		peak4096 = measure_refresh_peak(4096, 20, &st4096);
	double		ratio = peak512 > 0 ? (double) peak4096 / (double) peak512 : 1.0;

	fprintf(stderr, "refresh_f2: scaling peak512=%zu peak4096=%zu ratio=%.2fx peak400x200=%zu spills400=%llu peak_live400=%llu\n",
			peak512, peak4096, ratio, peak400, (unsigned long long) st400.l2_spills, (unsigned long long) st400.peak_live);
	SIFT_CHECKF(st400.l2_spills > 0, "400x200 DUAL_EXCL build under 256 KiB budget must spill L2+excl");
	/* Unspilled DUAL_EXCL excl->months/days blew peak_live to ~270 MiB; spilling caps peak_live to un-evictable base (~9 MiB) */
	SIFT_CHECKF(st400.peak_live <= 16U * 1024U * 1024U,
				"DUAL_EXCL peak_live=%llu blew past budget (excl months/days not spilled)",
				(unsigned long long) st400.peak_live);
	SIFT_CHECKF(ratio <= 1.3,
				"8x key scaling refresh peak RAM ratio %.2fx exceeds 1.3x (512 keys=%zu, 4096 keys=%zu)",
				ratio, peak512, peak4096);
}

/* ---------------------------------------------------------------------------
 * Test 2: keys_touched uses exact members (not coarse granule [min, max])
 * ------------------------------------------------------------------------- */
static void
test_keys_touched_exact_members(void)
{
	SimWorld	w = {.shape = {.nmeas = 1}, .use_runs = true};
	SiftScopeMemberKey pairs[3] = {{1, 1}, {500, 2}, {1000, 3}};
	SiftScopePairMap *pm = sift_spm_build(pairs, 3, false);
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src;
	StringInfoData base_out,
				ref_out;
	SiftScopeMeta old_m,
				new_m;
	SiftScopeBuild *b;
	uint32		g0,
				g1;
	int64		t0 = sift_scope_month_start(2025 * 12);

	/* Part 1 (granule 0): members 1, 500, 1000 */
	g0 = sim_add_gran(&w, 3);
	w.grans[g0].entities[0] = 1;
	w.grans[g0].entities[1] = 500;
	w.grans[g0].entities[2] = 1000;
	for (uint32 i = 0; i < 3; i++)
	{
		w.grans[g0].event_dates[i] = t0 + i * W_DAY_USEC;
		w.grans[g0].metrics[i] = 10;
	}

	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.meta_epoch = 1;
	src = sim_source(&w);

	initStringInfo(&base_out);
	b = sift_scope_build_begin(&spec, pm);
	sift_scope_build_add_part(b, 1, 1);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, &base_out, NULL);
	SIFT_CHECK(sift_scope_meta_open(&old_m, base_out.data, base_out.len));

	/* Part 2 (granule 1): ONLY members {1, 1000} -> zone [1, 1000] covers 500, but 500 is absent! */
	g1 = sim_add_gran(&w, 2);
	w.grans[g1].entities[0] = 1;
	w.grans[g1].entities[1] = 1000;
	w.grans[g1].event_dates[0] = t0 + 10 * W_DAY_USEC;
	w.grans[g1].event_dates[1] = t0 + 11 * W_DAY_USEC;
	w.grans[g1].metrics[0] = 20;
	w.grans[g1].metrics[1] = 30;

	{
		SiftScopeNewPart added = {.part_gen = 2, .ngranules = 1};
		SiftScopePartSwap swap = {.added = &added, .nadded = 1};
		SiftScopeL2Root b1,
					b2,
					b3;
		const SiftScopeL2Root *r1,
				   *r2,
				   *r3;

		spec.meta_epoch = 2;
		initStringInfo(&ref_out);
		sift_scope_refresh_parts(&old_m, &spec, pm, &swap, &src, &ref_out, NULL);
		SIFT_CHECK(sift_scope_meta_open(&new_m, ref_out.data, ref_out.len));
		r1 = sift_scope_l2_find(&new_m, 1, &b1);
		r2 = sift_scope_l2_find(&new_m, 2, &b2);
		r3 = sift_scope_l2_find(&new_m, 3, &b3);
		SIFT_CHECK(r1 != NULL && r2 != NULL && r3 != NULL);
		SIFT_CHECKF(r1->key_epoch == 2 && r3->key_epoch == 2, "touched keys 1 & 3 must move to epoch 2");
		SIFT_CHECKF(r2->key_epoch == 1,
					"untouched key 2 (member 500 absent from {1, 1000}) was falsely touched (key_epoch=%llu)",
					(unsigned long long) r2->key_epoch);
		sift_scope_meta_close(&new_m);
		pfree(ref_out.data);
	}

	sift_scope_meta_close(&old_m);
	pfree(base_out.data);
	sift_spm_free(pm);
	sim_free(&w);
}


static void
test_measure_only_slice_repair(bool float_measure)
{
	SimWorld	w = {.shape = {.nmeas = 1,.ndims = 1,.ndsets = 1,.float_meas = float_measure,.minmax = true}};
	SiftScopeMemberKey pairs[] = {{1, 1}, {2, 1}};
	SiftScopePairMap *pm = sift_spm_build(pairs, lengthof(pairs), false);
	const SiftScopeBuildSpec spec = {.shape = w.shape,.member_leaf = 0,.time_leaf = -1,
		.null_filter_leaf = -1,.flags = SIFT_SMETA_L1_MEAS_ONLY,.ntopk_rings = 1,.meta_epoch = 1};
	SiftScopeGranSource src = sim_source(&w);
	SiftScopeBuild *build;
	SiftScopeMeta meta;
	SiftScopeL2Root root;
	SiftKeyPlan plan = {.old = &root,.dirty_node = (bool[]) {true, false}};
	StringInfoData out;
	SiftScopeCubeAcc expected;

	for (uint32 g = 0; g <= SIFT_SCOPE_L1_CAP; g++)
	{
		const uint32 idx = sim_add_gran(&w, 48);
		SimGran    *gr = &w.grans[idx];

		for (uint32 row = 0; row < gr->n; row++)
		{
			gr->entities[row] = row < 40 ? (g == SIFT_SCOPE_L1_CAP ? 2 : 1) : 3;
			gr->metrics[row] = g + row;
			if (float_measure)
			{
				double		amount = g == SIFT_SCOPE_L1_CAP ? g + row : 1e20;

				memcpy(&gr->metrics[row], &amount, sizeof(amount));
			}
			gr->time_null[row] = 1;
		}
	}
	initStringInfo(&out);
	build = sift_scope_build_begin(&spec, pm);
	sift_scope_build_add_part(build, 1, w.ngrans);
	sift_scope_build_pass2(build, &src);
	sift_scope_build_end(build, &out, NULL);
	SIFT_CHECK(sift_scope_meta_open(&meta, out.data, out.len));
	root = *sift_scope_root_at(&meta, 0, &root);
	SIFT_CHECK(root.l1_count == 2);
	SIFT_CHECK(meta.hdr.nl0_slices == w.ngrans);
	sift_plan_drops(&meta, &plan);
	SIFT_CHECK(plan.ndrop == SIFT_SCOPE_L1_CAP);
	SIFT_CHECK(!plan.dirty_node[1] && plan.kept_cube != NULL);
	SIFT_CHECK(sift_scope_slice_cube(&meta, w.ngrans - 1, &expected));
	SIFT_CHECK(sift_scube_equal(plan.kept_cube, &expected));

	sift_scube_free(&expected);
	sift_scube_free(plan.kept_cube);
	pfree(plan.kept_cube);
	pfree(plan.drop);
	pfree(plan.dead_slices);
	sift_scope_meta_close(&meta);
	pfree(out.data);
	sift_spm_free(pm);
	sim_free(&w);
}

#include "refresh_off64.h"

int
main(void)
{
	test_scaling_refresh_and_excl_spill();
	test_keys_touched_exact_members();
	test_measure_only_slice_repair(false);
	test_measure_only_slice_repair(true);
	test_off64_roundtrip();
	test_tombstone_compaction_and_entity_month();
	test_em_incremental_and_null_time();
	test_route_dedup_and_guard();
	return sift_check_summary();
}
