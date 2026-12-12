/*
 * test/unit/col/f2/cube/bloat.c - regression tests for scope cube wire bloat,
 * sparse-measure encoding, legacy cubewire backward compatibility, multi-dim +
 * rollup build growth factors, spill amplification, and L1 fragmentation under
 * tight memory budgets.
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
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/wire.h"
#include "core/memtrack.h"
#include "storage/fd.h"

volatile sig_atomic_t InterruptPending = false;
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

static inline int64
f8_bits(double v)
{
	int64		b;

	memcpy(&b, &v, sizeof(b));
	return b;
}

/*
 * Emit a legacy (non-SIFT_SCUBE_SPARSE_DIM) cube wire blob to verify full
 * backward-compatible decoding of existing stored cubes.
 */
static void
write_legacy_cube(StringInfo out, const SiftScopeCubeAcc *a)
{
	SiftScopeShape s = a->shape;
	SiftScopeCubeHeader h = {0};
	StringInfoData raw;
	int64		tb[2] = {a->time_min, a->time_max};

	initStringInfo(&raw);
	wire_put_u8(&raw, a->has_time);
	appendBinaryStringInfo(&raw, (char *) tb, sizeof(tb));
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		const SiftScopeLeafAgg *l = &a->leaf[m];

		wire_put_u8(&raw, (uint8) l->zflags);
		wire_put_var(&raw, l->nnull);
		wire_put_var(&raw, wire_zig(l->min));
		wire_put_var(&raw, wire_zig(l->max));
		wire_put_var128(&raw, wire_zig128(l->sum));
		if (l->zflags & SIFT_SLA_FLOAT)
			appendBinaryStringInfo(&raw, (char *) &l->sum_f, sizeof(double));
		if (l->zflags & SIFT_SLA_BINS)
			for (int b = 0; b < 5; b++)
				wire_put_var(&raw, l->bin_n[b]);
	}
	for (uint32 i = 0; i < s.ndims + s.nrollups; i++)
	{
		const SiftScopeDim *d = i < s.ndims ? &a->dim[i] : &a->rollup[i - s.ndims];
		uint32		nk = d->nk;

		sift_sdim_sort(&s, (SiftScopeDim *) d);
		if (i >= s.ndims)
		{
			const SiftScopeRollupDef *def = &s.rollup[i - s.ndims];

			wire_put_u8(&raw, def->nd);
			appendBinaryStringInfo(&raw, (char *) def->dim, def->nd);
		}
		wire_put_var(&raw, d->ngroups);
		wire_put_u8(&raw, d->overflow);
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			const int64 *k = sift_rec_key(sift_dim_rec(&s, d, g));
			const int64 *p = g == 0 ? NULL : sift_rec_key(sift_dim_rec(&s, d, g - 1));

			for (uint32 j = 0; j < nk; j++)
				wire_put_var(&raw, nk == 1
							 ? (p == NULL ? wire_zig(k[j]) : (uint64) k[j] - (uint64) p[j])
							 : wire_zig((int64) ((uint64) k[j] - (p == NULL ? 0 : (uint64) p[j]))));
		}
		for (uint32 g = 0; g < d->ngroups; g++)
			wire_put_var(&raw, *sift_rec_cnt(sift_dim_rec(&s, d, g), nk));
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			char	   *rec = sift_dim_rec(&s, d, g);
			const SiftScopeGroupM *gm = sift_rec_m(rec, nk);
			const SiftScopeGroupExt *ge = s.minmax ? sift_rec_ext(&s, rec, nk) : NULL;

			for (uint32 m = 0; m < s.nmeas; m++)
			{
				const bool	fl = ((s.float_meas >> m) & 1) != 0;

				wire_put_var(&raw, gm[m].nn);
				wire_put_var128(&raw, wire_zig128(fl ? 0 : gm[m].sum));
				if (fl)
					appendBinaryStringInfo(&raw, (char *) &gm[m].sum_f, sizeof(double));
				if (ge != NULL)
				{
					wire_put_var(&raw, wire_zig(ge[m].min));
					wire_put_var(&raw, wire_zig(ge[m].max));
				}
			}
		}
	}
	h.flags = (s.minmax ? SIFT_SCUBE_MINMAX : 0) | (s.nrollups > 0 ? SIFT_SCUBE_HAS_ROLLUP : 0);
	h.nleaf_aggs = s.nmeas;
	h.ndims = s.ndims;
	h.nrollups = s.nrollups;
	h.raw_len = raw.len;
	h.comp_len = raw.len;
	h.row_count = a->row_count;
	appendBinaryStringInfo(out, (char *) &h, sizeof(h));
	appendBinaryStringInfo(out, raw.data, raw.len);
	pfree(raw.data);
}

/*
 * Test 1: Sparse-measure wire growth (cubewire) + legacy wire backward compat.
 * Identical dim+rollup cubes where each group has 2 non-NULL float8 measures
 * out of nmeas=2 vs nmeas=16.
 */
static void
test_sparse_measure_wire_growth(void)
{
	const uint32 nrows = 1024;
	SiftScopeShape sh2 = {.nmeas = 2, .ndims = 4, .float_meas = 0x3U, .nrollups = 2,
		.rollup = {{2, {0, 1}}, {2, {2, 3}}}};
	SiftScopeShape sh16 = {.nmeas = 16, .ndims = 4, .float_meas = 0xFFFFU, .nrollups = 2,
		.rollup = {{2, {0, 1}}, {2, {2, 3}}}};
	SiftScopeShape sh_mix = {.nmeas = 16, .ndims = 4, .float_meas = 0xAA55U, .nrollups = 2, .minmax = true,
		.rollup = {{2, {0, 1}}, {2, {2, 3}}}};
	int64	   *dim_v[4];
	int64	   *meas_v[16];
	uint8	   *meas_null[16];
	SiftScopeRows r2 = {0},
				r16 = {0},
				rmix = {0};
	SiftScopeCubeAcc c2,
				c16,
				cmix,
				got;
	StringInfoData w2,
				w16,
				wmix,
				wleg;
	double		ratio;

	for (uint32 d = 0; d < 4; d++)
		dim_v[d] = palloc(sizeof(int64) * nrows);
	for (uint32 m = 0; m < 16; m++)
	{
		meas_v[m] = palloc(sizeof(int64) * nrows);
		meas_null[m] = palloc(nrows);
	}
	for (uint32 i = 0; i < nrows; i++)
	{
		dim_v[0][i] = i % 8;
		dim_v[1][i] = (i / 8) % 8;
		dim_v[2][i] = (i / 16) % 8;
		dim_v[3][i] = (i / 64) % 8;
		for (uint32 m = 0; m < 16; m++)
		{
			meas_v[m][i] = f8_bits(((double) ((i + m * 13) % 97) + 1.0) * 0.25);
			meas_null[m][i] = (m >= 2) ? 1 : 0;
		}
	}
	r2.n = r16.n = rmix.n = nrows;
	for (uint32 d = 0; d < 4; d++)
		r2.dim[d] = r16.dim[d] = rmix.dim[d] = dim_v[d];
	for (uint32 m = 0; m < 2; m++)
	{
		r2.meas[m] = meas_v[m];
		r2.meas_null[m] = meas_null[m];
	}
	for (uint32 m = 0; m < 16; m++)
	{
		r16.meas[m] = meas_v[m];
		r16.meas_null[m] = meas_null[m];
	}

	sift_scube_init(&c2, sh2);
	sift_scube_init(&c16, sh16);
	sift_scube_add_rows(&c2, &r2, NULL, nrows, NULL, NULL);
	sift_scube_add_rows(&c16, &r16, NULL, nrows, NULL, NULL);

	initStringInfo(&w2);
	initStringInfo(&w16);
	sift_scube_write(&w2, &c2);
	sift_scube_write(&w16, &c16);
	ratio = (double) w16.len / (double) w2.len;
	printf("test_sparse_measure_wire_growth: wire_2=%d wire_16=%d ratio=%.2fx (limit<=2.00x)\n",
		   w2.len, w16.len, ratio);
	SIFT_CHECKF((double) w16.len <= 2.0 * (double) w2.len,
				"sparse-measure wire bloat: wire(16 meas, 2 active)=%d vs wire(2 meas, 2 active)=%d (%.2fx > 2.0x)",
				w16.len, w2.len, ratio);

	SIFT_CHECK(sift_scube_read(w2.data, (uint32) w2.len, &got) && sift_scube_equal(&got, &c2));
	sift_scube_free(&got);
	SIFT_CHECK(sift_scube_read(w16.data, (uint32) w16.len, &got) && sift_scube_equal(&got, &c16));
	sift_scube_free(&got);

	/* Mixed int + float + minmax=true with sparse groups (including all-NULL measure groups) */
	for (uint32 i = 0; i < nrows; i++)
		for (uint32 m = 0; m < 16; m++)
		{
			const bool	fl = ((sh_mix.float_meas >> m) & 1) != 0;
			const bool	active = ((dim_v[0][i] + m) % 7 == 0) && dim_v[0][i] != 0;

			meas_null[m][i] = active ? 0 : 1;
			meas_v[m][i] = fl ? f8_bits(((double) ((i % 41) - 20)) * 0.5) : (int64) ((int) (i % 101) - 50);
		}
	for (uint32 m = 0; m < 16; m++)
	{
		rmix.meas[m] = meas_v[m];
		rmix.meas_null[m] = meas_null[m];
	}
	sift_scube_init(&cmix, sh_mix);
	sift_scube_add_rows(&cmix, &rmix, NULL, nrows, NULL, NULL);
	initStringInfo(&wmix);
	sift_scube_write(&wmix, &cmix);
	SIFT_CHECKF(sift_scube_read(wmix.data, (uint32) wmix.len, &got) && sift_scube_equal(&got, &cmix),
				"mixed int+float minmax sparse cube round-trip failed");
	sift_scube_free(&got);

	/* Legacy wire backward compatibility: read non-SIFT_SCUBE_SPARSE_DIM blob */
	initStringInfo(&wleg);
	write_legacy_cube(&wleg, &cmix);
	SIFT_CHECKF(sift_scube_read(wleg.data, (uint32) wleg.len, &got) && sift_scube_equal(&got, &cmix),
				"legacy non-sparse cube wire backward-compat read failed");
	sift_scube_free(&got);

	pfree(w2.data);
	pfree(w16.data);
	pfree(wmix.data);
	pfree(wleg.data);
	sift_scube_free(&c2);
	sift_scube_free(&c16);
	sift_scube_free(&cmix);
	for (uint32 d = 0; d < 4; d++)
		pfree(dim_v[d]);
	for (uint32 m = 0; m < 16; m++)
	{
		pfree(meas_v[m]);
		pfree(meas_null[m]);
	}
}

/*
 * Test 2: Multi-dim + rollup build growth, spill amplification, and L1
 * fragmentation under tight mem_budget, plus exactness after unspilling and
 * parallel sift_scope_merge.
 */
#define B_NKEYS		128
#define B_NMEMBERS	1024
#define B_NMONTHS	48
#define B_NMEAS		16
#define B_NDIMS		8
#define B_NROLLUPS	4
#define B_NPARTS	4
#define B_PGRANS	64
#define B_NGRANS	(B_NPARTS * B_PGRANS)
#define B_GROWS		128
#define B_BUDGET	(4U << 20)
#define B_POOL_LIM	(256U << 10)

typedef struct BloatGran
{
	int64		member[B_GROWS];
	int64		time[B_GROWS];
	int64		dim[B_NDIMS][B_GROWS];
	int64		meas[B_NMEAS][B_GROWS];
	uint8		mnull[B_NMEAS][B_GROWS];
} BloatGran;

static BloatGran *b_grans;

static void
bloat_fill_world(void)
{
	static const uint32 cards[B_NDIMS] = {2, 3, 4, 4, 6, 8, 8, 12};
	const int32 base_mo = sift_scope_month_of(INT64CONST(631152000000000));	/* 2020-01 */

	b_grans = palloc0(sizeof(BloatGran) * B_NGRANS);
	for (uint32 g = 0; g < B_NGRANS; g++)
	{
		for (uint32 r = 0; r < B_GROWS; r++)
		{
			const uint32 seq = g * B_GROWS + r;
			const int64 mem = 1 + (int64) ((g * 31 + r * 9) % B_NMEMBERS);
			const int32 mo = base_mo + (int32) ((g * 5 + r * 3) % B_NMONTHS);
			const uint32 active0 = (uint32) ((mem % B_NKEYS) % (B_NMEAS / 2));
			const uint32 active1 = (B_NMEAS / 2) + (uint32) ((mem % 7) % (B_NMEAS / 2));

			b_grans[g].member[r] = mem;
			b_grans[g].time[r] = sift_scope_month_start(mo) + (int64) (r % 25) * INT64CONST(86400000000);
			for (uint32 d = 0; d < B_NDIMS; d++)
				b_grans[g].dim[d][r] = (int64) ((seq * (d + 3) + g + r) % cards[d]);
			for (uint32 m = 0; m < B_NMEAS; m++)
			{
				const bool	set = (m == active0 || m == active1);

				b_grans[g].mnull[m][r] = set ? 0 : 1;
				b_grans[g].meas[m][r] = set ? f8_bits((double) ((seq + m * 17) % 53 + 1) * 0.5) : 0;
			}
		}
	}
}

typedef struct BloatSrc
{
	uint32		ndims;
} BloatSrc;

static void
bloat_zone(SiftScopeZone *z, const int64 *v)
{
	*z = (SiftScopeZone) {.min = v[0], .max = v[0], .has_min_max = true};
	for (uint32 r = 1; r < B_GROWS; r++)
	{
		z->min = Min(z->min, v[r]);
		z->max = Max(z->max, v[r]);
	}
}

static void
bloat_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const BloatGran *g = &b_grans[gidx];

	(void) arg;
	h->nrows = B_GROWS;
	bloat_zone(&h->member, g->member);
	bloat_zone(&h->time, g->time);
}

static void
bloat_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const BloatSrc *bs = arg;
	const BloatGran *g = &b_grans[gidx];

	r->n = B_GROWS;
	r->member = g->member;
	r->time = g->time;
	for (uint32 m = 0; m < B_NMEAS; m++)
	{
		r->meas[m] = g->meas[m];
		r->meas_null[m] = g->mnull[m];
	}
	for (uint32 d = 0; d < bs->ndims; d++)
		r->dim[d] = g->dim[d];
	*map = NULL;
}

static SiftScopePairMap *
bloat_pairs(void)
{
	SiftScopeMemberKey *p = palloc(sizeof(SiftScopeMemberKey) * B_NMEMBERS);

	for (int64 m = 1; m <= B_NMEMBERS; m++)
		p[m - 1] = (SiftScopeMemberKey) {m, 1 + (m % B_NKEYS)};
	return sift_spm_build(p, B_NMEMBERS, false);
}

static SiftScopeBuildSpec
bloat_spec(bool with_dims)
{
	SiftScopeBuildSpec spec = {0};

	spec.shape.nmeas = B_NMEAS;
	spec.shape.float_meas = (1U << B_NMEAS) - 1U;
	if (with_dims)
	{
		spec.shape.ndims = B_NDIMS;
		spec.shape.nrollups = B_NROLLUPS;
		spec.shape.rollup[0] = (SiftScopeRollupDef) {2, {0, 1}};
		spec.shape.rollup[1] = (SiftScopeRollupDef) {2, {2, 3}};
		spec.shape.rollup[2] = (SiftScopeRollupDef) {2, {4, 5}};
		spec.shape.rollup[3] = (SiftScopeRollupDef) {2, {0, 2}};
	}
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.null_filter_leaf = -1;
	spec.schema_hash = 17;
	spec.meta_epoch = 1;
	spec.mem_budget = B_BUDGET;
	spec.pool_limit = B_POOL_LIM;
	spec.nrows = (uint64) B_NGRANS * B_GROWS;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));
	return spec;
}

static void
bloat_run_build(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, uint32 g0, uint32 g1,
				StringInfo out, SiftScopeBuildStats *stats)
{
	BloatSrc	bs = {.ndims = spec->shape.ndims};
	SiftScopeGranSource src = {&bs, bloat_head, NULL, NULL, bloat_rows, NULL, NULL};
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);

	for (uint32 p = 0; p < B_NPARTS; p++)
		(void) sift_scope_build_add_part(b, 100 + p, B_PGRANS);
	for (uint32 g = g0; g < g1; g++)
		sift_scope_build_on_granule(b, &src, g);
	initStringInfo(out);
	sift_scope_build_end(b, out, stats);
}

static void
test_multidim_build_growth_and_spill(void)
{
	SiftScopePairMap *pm = bloat_pairs();
	SiftScopeBuildSpec spec_a = bloat_spec(false);
	SiftScopeBuildSpec spec_b = bloat_spec(true);
	StringInfoData obj_a,
				obj_b,
				obj_p0,
				obj_p1,
				obj_m;
	SiftScopeBuildStats st_a = {0},
				st_b = {0};
	SiftScopeMeta m_b,
				m_p0,
				m_p1,
				m_m;
	SiftScopePartMapEntry parts[B_NPARTS];
	SiftScopeMergeSrc msrc[2];
	uint64		final_l2_b;
	size_t		temp_b;
	double		spill_amp,
				l1_ratio,
				obj_ratio,
				spill_per_row;
	const uint64 total_rows = (uint64) B_NGRANS * B_GROWS;

	bloat_run_build(&spec_a, pm, 0, B_NGRANS, &obj_a, &st_a);
	pgshim_buffile_reset_stats();
	bloat_run_build(&spec_b, pm, 0, B_NGRANS, &obj_b, &st_b);
	temp_b = pgshim_buffile_bytes_written();
	SIFT_CHECK(sift_scope_meta_open(&m_b, obj_b.data, (uint64) obj_b.len));
	final_l2_b = m_b.l2.len;

	spill_amp = obj_b.len > 0 ? (double) temp_b / (double) obj_b.len : 0.0;
	l1_ratio = st_a.l1_flushes > 0 ? (double) st_b.l1_flushes / (double) st_a.l1_flushes : 0.0;
	obj_ratio = obj_a.len > 0 ? (double) obj_b.len / (double) obj_a.len : 0.0;
	spill_per_row = (double) temp_b / (double) total_rows;

	printf("test_multidim_build_growth_and_spill:\n"
		   "  A (nodim): obj=%d l1_flushes=%llu evictions=%llu l2_spills=%llu l2_spill_bytes=%llu peak_live=%llu\n"
		   "  B (8d+4r): obj=%d l2_sec=%llu l1_flushes=%llu evictions=%llu l2_spills=%llu l2_spill_bytes=%llu peak_live=%llu\n"
		   "  ratios:    spill_amp=%.2fx (<=3.00x) spill_per_row=%.1f B (<=800 B) l1_ratio=%.2fx (<=2.50x) obj_ratio=%.2fx (<=8.00x)\n",
		   obj_a.len, (unsigned long long) st_a.l1_flushes, (unsigned long long) st_a.evictions,
		   (unsigned long long) st_a.l2_spills, (unsigned long long) st_a.l2_spill_bytes, (unsigned long long) st_a.peak_live,
		   obj_b.len, (unsigned long long) final_l2_b, (unsigned long long) st_b.l1_flushes, (unsigned long long) st_b.evictions,
		   (unsigned long long) st_b.l2_spills, (unsigned long long) st_b.l2_spill_bytes, (unsigned long long) st_b.peak_live,
		   spill_amp, spill_per_row, l1_ratio, obj_ratio);

	SIFT_CHECKF(st_b.l2_spills > 0, "expected tight mem_budget to drop L2 month cubes on multi-dim build");
	SIFT_CHECKF(spill_amp <= 3.0,
				"build temp amplification too high: temp_bytes=%zu vs object=%d (%.2fx > 3.0x)", temp_b, obj_b.len, spill_amp);
	SIFT_CHECKF(spill_per_row <= 800.0,
				"build temp bytes per row too high: %.1f B/row (> 800 B/row)", spill_per_row);
	SIFT_CHECKF(l1_ratio <= 2.5,
				"L1 flush fragmentation too high: B=%llu vs A=%llu (%.2fx > 2.5x)",
				(unsigned long long) st_b.l1_flushes, (unsigned long long) st_a.l1_flushes, l1_ratio);
	SIFT_CHECKF(obj_ratio <= 8.0,
				"Object size growth too high: B=%d vs A=%d (%.2fx > 8.0x)",
				obj_b.len, obj_a.len, obj_ratio);

	/* Ground-truth exactness check on all keys (all-time + sampled months) */
	{
		SiftScopeCubeAcc *truth_all = palloc0(sizeof(SiftScopeCubeAcc) * B_NKEYS);
		SiftScopeMonthTable *truth_mo = palloc0(sizeof(SiftScopeMonthTable) * B_NKEYS);

		for (uint32 k = 0; k < B_NKEYS; k++)
		{
			sift_scube_init(&truth_all[k], spec_b.shape);
			sift_smonth_init(&truth_mo[k]);
		}
		for (uint32 g = 0; g < B_NGRANS; g++)
		{
			SiftScopeRows r = {0};

			r.n = B_GROWS;
			r.member = b_grans[g].member;
			r.time = b_grans[g].time;
			for (uint32 m = 0; m < B_NMEAS; m++)
			{
				r.meas[m] = b_grans[g].meas[m];
				r.meas_null[m] = b_grans[g].mnull[m];
			}
			for (uint32 d = 0; d < B_NDIMS; d++)
				r.dim[d] = b_grans[g].dim[d];
			for (uint32 i = 0; i < B_GROWS; i++)
			{
				const uint32 kord = (uint32) (b_grans[g].member[i] % B_NKEYS);

				sift_scube_add_row(&truth_all[kord], &r, i, NULL, NULL);
				sift_smonth_add_rows(&truth_mo[kord], spec_b.shape, &r, &i, 1, NULL, NULL);
			}
		}
		for (uint32 k = 0; k < B_NKEYS; k++)
		{
			const int64 skey = 1 + (int64) k;
			SiftScopeL2Root rbuf = {0};
			const SiftScopeL2Root *rt = sift_scope_l2_find(&m_b, skey, &rbuf);
			SiftScopeCubeAcc got;

			SIFT_CHECKF(rt != NULL, "missing key %lld in multi-dim object", (long long) skey);
			if (rt == NULL)
				continue;
			SIFT_CHECKF(sift_scope_key_cube(&m_b, rt, SIFT_SCOPE_NO_MONTH, &got) &&
						sift_scube_equal(&got, &truth_all[k]),
						"key %lld all-time cube mismatch vs ground truth after unspilling", (long long) skey);
			sift_scube_free(&got);
			sift_smonth_sort(&truth_mo[k]);
			SIFT_CHECKF(rt->nmonths == truth_mo[k].n, "key %lld month count %u vs truth %u",
						(long long) skey, rt->nmonths, truth_mo[k].n);
			for (uint32 mi = 0; mi < truth_mo[k].n; mi += 7)
			{
				const int32 mo = truth_mo[k].e[mi].month_id;

				SIFT_CHECKF(sift_scope_key_cube(&m_b, rt, mo, &got) &&
							sift_scube_equal(&got, &truth_mo[k].e[mi].cube),
							"key %lld month %d cube mismatch vs ground truth", (long long) skey, mo);
				sift_scube_free(&got);
			}
		}
		for (uint32 k = 0; k < B_NKEYS; k++)
		{
			sift_scube_free(&truth_all[k]);
			sift_smonth_free(&truth_mo[k]);
		}
		pfree(truth_all);
		pfree(truth_mo);
	}

	/* Parallel 2-participant split + sift_scope_merge exact parity with serial B */
	for (uint32 p = 0; p < B_NPARTS; p++)
		parts[p] = (SiftScopePartMapEntry) {100 + p, p * B_PGRANS, B_PGRANS};
	bloat_run_build(&spec_b, pm, 0, B_NGRANS / 2, &obj_p0, NULL);
	bloat_run_build(&spec_b, pm, B_NGRANS / 2, B_NGRANS, &obj_p1, NULL);
	SIFT_CHECK(sift_scope_meta_open(&m_p0, obj_p0.data, (uint64) obj_p0.len));
	SIFT_CHECK(sift_scope_meta_open(&m_p1, obj_p1.data, (uint64) obj_p1.len));
	msrc[0] = (SiftScopeMergeSrc) {&m_p0, 0};
	msrc[1] = (SiftScopeMergeSrc) {&m_p1, 0};
	initStringInfo(&obj_m);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec_b, .pm = pm, .parts = parts, .nparts = B_NPARTS,
					 .src = msrc, .nsrc = 2}, &obj_m);
	SIFT_CHECK(sift_scope_meta_open(&m_m, obj_m.data, (uint64) obj_m.len));
	SIFT_CHECKF(m_m.hdr.nkeys == m_b.hdr.nkeys, "merged nkeys %u != serial %u", m_m.hdr.nkeys, m_b.hdr.nkeys);
	for (uint32 k = 0; k < m_b.hdr.nkeys; k++)
	{
		SiftScopeL2Root ra = {0},
					rb = {0};
		const SiftScopeL2Root *a = sift_scope_root_at(&m_b, k, &ra);
		const SiftScopeL2Root *b = sift_scope_root_at(&m_m, k, &rb);
		SiftScopeCubeAcc ca,
					cb;

		SIFT_CHECKF(a->scope_key == b->scope_key && a->row_count == b->row_count && a->nmonths == b->nmonths,
					"merged key %lld root differs", (long long) a->scope_key);
		SIFT_CHECKF(sift_scope_key_cube(&m_b, a, SIFT_SCOPE_NO_MONTH, &ca) &&
					sift_scope_key_cube(&m_m, b, SIFT_SCOPE_NO_MONTH, &cb) &&
					sift_scube_equal(&ca, &cb),
					"merged key %lld all-time cube differs from serial", (long long) a->scope_key);
		sift_scube_free(&ca);
		sift_scube_free(&cb);
	}

	sift_scope_meta_close(&m_m);
	sift_scope_meta_close(&m_p0);
	sift_scope_meta_close(&m_p1);
	sift_scope_meta_close(&m_b);
	pfree(obj_a.data);
	pfree(obj_b.data);
	pfree(obj_p0.data);
	pfree(obj_p1.data);
	pfree(obj_m.data);
	sift_spm_free(pm);
}

static void
bloat_strinfo_append(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo((StringInfo) arg, (const char *) bytes, (int) n);
}

/*
 * Test 3 (Addendum): Sparse entity-month early-drop test.
 * 200K distinct (entity_id, month_id) pairs over 640K rows -> max_entries=10K,
 * budget=2 MB. Must drop early (sift_em_finish == false) without spilling
 * hundreds of runs / tens of MB of temp files.
 */
#if defined(__SANITIZE_ADDRESS__) || defined(__SANITIZE_THREAD__)
#define EM_SCALE	2U
#else
#define EM_SCALE	1U
#endif

static void
test_em_sparse_early_drop(void)
{
	const uint32 nmeas = 8;
	const uint64 nrows = 640000 / EM_SCALE;
	const uint32 max_entries = (uint32) (nrows / SIFT_ENT_MONTH_MIN_ROWS);
	const uint32 nentities = 100000 / EM_SCALE;
	const uint32 nmonths = 2;	/* 200K (100K under sanitizer) distinct pairs */
	const Size	budget = (2U << 20) / EM_SCALE;
	const int32 base_mo = sift_scope_month_of(INT64CONST(631152000000000));
	SiftScopeShape shape = {.nmeas = nmeas, .float_meas = (1U << nmeas) - 1U};
	SiftEntityMonthAcc *em;
	StringInfoData out,
				sample;
	SiftScopeWrite wr;
	SiftScopeCubeAcc one;
	int64		ts[2];
	int64		mval[8];
	uint8		mnul[8];
	SiftScopeRows r = {0};
	uint64		early_drop_bytes;
	size_t		spilled_files,
				spilled_bytes;
	bool		ok;

	ts[0] = sift_scope_month_start(base_mo) + INT64CONST(86400000000);
	ts[1] = sift_scope_month_start(base_mo + 1) + INT64CONST(86400000000);
	r.n = 1;
	r.time = ts;
	for (uint32 m = 0; m < nmeas; m++)
	{
		mval[m] = f8_bits((double) (m + 1) * 1.25);
		mnul[m] = (m < 2) ? 0 : 1;
		r.meas[m] = &mval[m];
		r.meas_null[m] = &mnul[m];
	}
	sift_scube_init(&one, shape);
	sift_scube_add_row(&one, &r, 0, NULL, NULL);
	initStringInfo(&sample);
	sift_scube_write(&sample, &one);
	sift_scube_free(&one);
	early_drop_bytes = (uint64) max_entries * (16 + 4 + (uint64) sample.len);
	pfree(sample.data);

	pgshim_buffile_reset_stats();
	em = sift_em_begin(CurrentMemoryContext, shape, NULL, budget, nrows);
	for (uint64 i = 0; i < nrows; i++)
	{
		const int64 ent = 1 + (int64) (i % nentities);
		const uint32 mo_idx = (uint32) ((i / nentities) % nmonths);

		r.time = &ts[mo_idx];
		mval[0] = f8_bits((double) ((i % 97) + 1) * 0.5);
		mval[1] = f8_bits((double) ((i % 53) + 1) * 0.25);
		sift_em_add_row(em, ent, &r, 0, 0);
	}
	initStringInfo(&out);
	wr = (SiftScopeWrite) {.append = bloat_strinfo_append, .arg = &out};
	ok = sift_em_finish(em, &wr);
	spilled_files = pgshim_buffile_creates();
	spilled_bytes = pgshim_buffile_peak_bytes_live();

	printf("test_em_sparse_early_drop: ok=%d files=%zu (<=4 runs + %d partitions) spilled_bytes=%zu early_drop_bytes=%llu ratio=%.2fx (<=2.50x)\n",
		   ok ? 1 : 0, spilled_files, EM_PARTS_MAX, spilled_bytes, (unsigned long long) early_drop_bytes,
		   early_drop_bytes > 0 ? (double) spilled_bytes / (double) early_drop_bytes : 0.0);

	SIFT_CHECKF(!ok, "sparse entity_month (200K distinct > 10K max_entries) must be dropped");
	SIFT_CHECKF(spilled_files <= 4 + EM_PARTS_MAX,
				"sparse entity_month spilled too many files before early drop: %zu (> 4 runs + %d partitions)", spilled_files, EM_PARTS_MAX);
	SIFT_CHECKF((double) spilled_bytes <= 2.5 * (double) early_drop_bytes,
				"sparse entity_month spilled too many bytes before early drop: %zu vs 2.5*%llu",
				spilled_bytes, (unsigned long long) early_drop_bytes);
	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles after sparse drop: %zu", pgshim_buffile_live());

	pfree(out.data);
}

/*
 * Test 4 (Addendum): Repeated-key safety test (no false drops).
 * Same 6,000 distinct pairs (< max_entries=10,000) interleaved across 5 passes
 * forcing multiple spills. Must NOT drop and all merged cubes must match
 * bit-for-bit.
 */
static void
test_em_repeated_keys_no_false_drop(void)
{
	const uint32 nmeas = 16;
	const uint64 nrows = (EM_SCALE > 1) ? 512000 : 640000;
	const uint32 nentities = 3000;
	const uint32 nmonths = 2;	/* 6,000 distinct pairs < max_entries */
	const uint32 npasses = (EM_SCALE > 1) ? 3 : 5;
	const Size	budget = 2U << 20;
	const int32 base_mo = sift_scope_month_of(INT64CONST(631152000000000));
	SiftScopeShape shape = {.nmeas = nmeas, .float_meas = 0xAA55U};
	SiftEntityMonthAcc *em;
	SiftScopeCubeAcc *truth;
	StringInfoData out;
	SiftScopeWrite wr;
	SiftScopeMeta meta = {0};
	int64		ts[2];
	int64		mval[16];
	uint8		mnul[16];
	SiftScopeRows r = {0};
	size_t		spilled_runs;
	bool		ok;

	ts[0] = sift_scope_month_start(base_mo) + INT64CONST(86400000000);
	ts[1] = sift_scope_month_start(base_mo + 1) + INT64CONST(86400000000);
	r.n = 1;
	for (uint32 m = 0; m < nmeas; m++)
	{
		r.meas[m] = &mval[m];
		r.meas_null[m] = &mnul[m];
	}
	truth = palloc0(sizeof(SiftScopeCubeAcc) * (nentities * nmonths));
	for (uint32 i = 0; i < nentities * nmonths; i++)
		sift_scube_init(&truth[i], shape);

	pgshim_buffile_reset_stats();
	em = sift_em_begin(CurrentMemoryContext, shape, NULL, budget, nrows);
	for (uint32 pass = 0; pass < npasses; pass++)
	{
		for (uint32 e = 0; e < nentities; e++)
		{
			for (uint32 mo = 0; mo < nmonths; mo++)
			{
				const uint32 idx = e * nmonths + mo;
				const uint32 a0 = (e + pass) % nmeas;
				const uint32 a1 = (e * 3 + mo + 5) % nmeas;

				r.time = &ts[mo];
				for (uint32 m = 0; m < nmeas; m++)
				{
					const bool	fl = ((shape.float_meas >> m) & 1) != 0;
					const bool	set = (m == a0 || m == a1);

					mnul[m] = set ? 0 : 1;
					mval[m] = set ? (fl ? f8_bits((double) ((idx + pass + m) % 61 + 1) * 0.25)
									 : (int64) ((idx + pass * 17 + m) % 97) - 40) : 0;
				}
				sift_em_add_row(em, 1 + (int64) e, &r, 0, 0);
				sift_scube_add_row(&truth[idx], &r, 0, NULL, NULL);
			}
		}
	}
	initStringInfo(&out);
	wr = (SiftScopeWrite) {.append = bloat_strinfo_append, .arg = &out};
	ok = sift_em_finish(em, &wr);
	spilled_runs = pgshim_buffile_creates();

	printf("test_em_repeated_keys_no_false_drop: ok=%d runs=%zu (>=2) out_len=%d\n",
		   ok ? 1 : 0, spilled_runs, out.len);

	SIFT_CHECKF(spilled_runs >= 2, "expected repeated-key test to trigger >= 2 spills, got %zu", spilled_runs);
	SIFT_CHECKF(ok, "repeated-key entity_month (6000 distinct < 10000 max) was falsely dropped");
	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles after repeated-key merge: %zu", pgshim_buffile_live());

	if (ok)
	{
		meta.entity_month.p = out.data;
		meta.entity_month.len = (uint64) out.len;
		for (uint32 e = 0; e < nentities; e++)
		{
			for (uint32 mo = 0; mo < nmonths; mo++)
			{
				const uint32 idx = e * nmonths + mo;
				SiftScopeCubeAcc got;
				bool		found = sift_scope_entity_month_cube(&meta, 1 + (int64) e,
																 base_mo + (int32) mo, base_mo + (int32) mo,
																 true, false, shape, &got);

				SIFT_CHECKF(found && sift_scube_equal(&got, &truth[idx]),
							"repeated-key entity %u month %u merged cube mismatch", e + 1, mo);
				if (found)
					sift_scube_free(&got);
			}
		}
	}

	for (uint32 i = 0; i < nentities * nmonths; i++)
		sift_scube_free(&truth[i]);
	pfree(truth);
	pfree(out.data);
}

/*
 * Test 5 (Addendum): Dense entity-month LZ4 spill compression test.
 * 16 float8 measures with 2-3 active/row across multiple em_spill() runs.
 * Spilled bytes on disk must be <= 0.35x uncompressed raw cube bytes even when
 * ZSTD is built, and merged cubes must match ground truth bit-for-bit.
 */
static void
test_em_dense_lz4_spill_compression(void)
{
	const uint32 nmeas = 16;
	const uint32 nentities = 6000;
	const uint32 nmonths = 2;	/* 12,000 distinct pairs */
	const uint32 npasses = 2;
	const Size	budget = 2U << 20;
	const int32 base_mo = sift_scope_month_of(INT64CONST(631152000000000));
	SiftScopeShape shape = {.nmeas = nmeas, .float_meas = 0xFFFFU};
	SiftEntityMonthAcc *em;
	SiftScopeCubeAcc *truth;
	StringInfoData out,
				raw_cb;
	SiftScopeWrite wr;
	SiftScopeMeta meta = {0};
	int64		ts[2];
	int64		mval[16];
	uint8		mnul[16];
	SiftScopeRows r = {0};
	uint64		raw_cube_bytes = 0;
	size_t		spilled_runs,
				spilled_bytes;
	double		ratio;
	bool		ok;

	ts[0] = sift_scope_month_start(base_mo) + INT64CONST(86400000000);
	ts[1] = sift_scope_month_start(base_mo + 1) + INT64CONST(86400000000);
	r.n = 1;
	for (uint32 m = 0; m < nmeas; m++)
	{
		r.meas[m] = &mval[m];
		r.meas_null[m] = &mnul[m];
	}
	truth = palloc0(sizeof(SiftScopeCubeAcc) * (nentities * nmonths));
	for (uint32 i = 0; i < nentities * nmonths; i++)
		sift_scube_init(&truth[i], shape);

	pgshim_buffile_reset_stats();
	em = sift_em_begin(CurrentMemoryContext, shape, NULL, budget, 0);
	for (uint32 pass = 0; pass < npasses; pass++)
	{
		for (uint32 e = 0; e < nentities; e++)
		{
			for (uint32 mo = 0; mo < nmonths; mo++)
			{
				const uint32 idx = e * nmonths + mo;
				const uint32 a0 = e % 4;
				const uint32 a1 = 4 + (mo % 4);
				const uint32 a2 = 8 + ((e + pass) % 4);

				r.time = &ts[mo];
				for (uint32 m = 0; m < nmeas; m++)
				{
					const bool	set = (m == a0 || m == a1 || (pass == 0 && m == a2));

					mnul[m] = set ? 0 : 1;
					mval[m] = set ? f8_bits((double) ((idx + m * 7) % 41 + 1) * 0.5) : 0;
				}
				sift_em_add_row(em, 1 + (int64) e, &r, 0, 0);
				sift_scube_add_row(&truth[idx], &r, 0, NULL, NULL);
			}
		}
	}
	initStringInfo(&out);
	wr = (SiftScopeWrite) {.append = bloat_strinfo_append, .arg = &out};
	ok = sift_em_finish(em, &wr);
	spilled_runs = pgshim_buffile_creates();
	spilled_bytes = pgshim_buffile_peak_bytes_live();

	/* Compute uncompressed raw cube bytes for all pairs across passes */
	initStringInfo(&raw_cb);
	for (uint32 i = 0; i < nentities * nmonths; i++)
	{
		resetStringInfo(&raw_cb);
		sift_scube_write(&raw_cb, &truth[i]);
		raw_cube_bytes += (uint64) raw_cb.len;
	}
	pfree(raw_cb.data);
	/* The runs on disk at once (merged into one every few spills) against 1x merged raw_cube_bytes */
	ratio = raw_cube_bytes > 0 ? (double) spilled_bytes / (double) raw_cube_bytes : 0.0;

	printf("test_em_dense_lz4_spill_compression: ok=%d runs=%zu (>=2) peak_temp_bytes=%zu raw_cube_bytes=%llu ratio=%.2fx (<=0.35x)\n",
		   ok ? 1 : 0, spilled_runs, spilled_bytes, (unsigned long long) raw_cube_bytes, ratio);

	SIFT_CHECKF(ok, "dense entity_month finish failed");
	SIFT_CHECKF(spilled_runs >= 2, "expected dense entity_month to trigger >= 2 spills, got %zu", spilled_runs);
	SIFT_CHECKF(ratio <= 0.35,
				"dense entity_month peak temp bytes too high: %zu / %llu = %.2fx (> 0.35x)",
				spilled_bytes, (unsigned long long) raw_cube_bytes, ratio);
	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles after dense merge: %zu", pgshim_buffile_live());

	if (ok)
	{
		meta.entity_month.p = out.data;
		meta.entity_month.len = (uint64) out.len;
		for (uint32 e = 0; e < nentities; e += 13)
		{
			for (uint32 mo = 0; mo < nmonths; mo++)
			{
				const uint32 idx = e * nmonths + mo;
				SiftScopeCubeAcc got;
				bool		found = sift_scope_entity_month_cube(&meta, 1 + (int64) e,
																 base_mo + (int32) mo, base_mo + (int32) mo,
																 true, false, shape, &got);

				SIFT_CHECKF(found && sift_scube_equal(&got, &truth[idx]),
							"dense entity %u month %u merged cube mismatch", e + 1, mo);
				if (found)
					sift_scube_free(&got);
			}
		}
	}

	for (uint32 i = 0; i < nentities * nmonths; i++)
		sift_scube_free(&truth[i]);
	pfree(truth);
	pfree(out.data);
}

int
main(void)
{
	test_sparse_measure_wire_growth();
	bloat_fill_world();
	test_multidim_build_growth_and_spill();
	pfree(b_grans);
	test_em_sparse_early_drop();
	test_em_repeated_keys_no_false_drop();
	test_em_dense_lz4_spill_compression();
	return sift_check_summary();
}
