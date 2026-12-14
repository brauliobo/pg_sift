/*
 * test/unit/col/f2/cube/merge_perf.c - LZ4 decompression amplification, single-pass
 * L1 node decode parity (L0/L1/L2/Year/Day/Excl/MonthMap/TopK), and SiftScopePool
 * multi-region LRU cache regression tests.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <time.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/lz4file.h"
#include "col/f2/scope/scope.h"
#include "core/memtrack.h"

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

void
sift_f2_scope_file_seek(BufFile *file, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);

	if (BufFileSeekBlock(file, blk) != 0 ||
		(rem != 0 && BufFileSeek(file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
}

#define MP_NSRC			16
#define MP_PART_GRANS	2
#define MP_NGRAN		(MP_NSRC * MP_PART_GRANS)
#define MP_NKEYS		128
#define MP_NMEMBERS		256
#define MP_NMONTHS		60
#define MP_BASE_MONTH	(20 * 12)	/* 2020-01 */
#define MP_NMEAS		16
#define MP_NDIMS		8
#define MP_GROWS		1024
#define MP_DAY_USEC		INT64CONST(86400000000)

typedef struct MpGran
{
	int64		member[MP_GROWS];
	int64		time[MP_GROWS];
	int64		dim[MP_NDIMS][MP_GROWS];
	int64		meas[MP_NMEAS][MP_GROWS];
	uint8		excl[MP_GROWS];
} MpGran;

static MpGran *mp_grans;

typedef struct MpSrc
{
	uint32		shift;
} MpSrc;

static inline int64
f8_bits(double v)
{
	int64		b;

	memcpy(&b, &v, sizeof(b));
	return b;
}

static double
now_ms(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double) ts.tv_sec * 1000.0 + (double) ts.tv_nsec / 1e6;
}

static void
fill_world(void)
{
	mp_grans = palloc0(sizeof(MpGran) * MP_NGRAN);
	for (uint32 g = 0; g < MP_NGRAN; g++)
	{
		for (uint32 r = 0; r < MP_GROWS; r++)
		{
			/*
			 * Spread all 128 keys across all 60 months daily; each source has
			 * 16 distinct months per key (all 60 months across the 16 sources).
			 */
			uint32		key_slot = r % MP_NKEYS;
			uint32		row_in_key = r / MP_NKEYS;	/* 0..7 per granule */
			uint32		part_idx = g / MP_PART_GRANS;
			uint32		part_g = g % MP_PART_GRANS;	/* 0..1 within source */
			uint32		mo_idx = (part_idx * 4 + part_g * 8 + row_in_key) % MP_NMONTHS;
			int32		mo_id = MP_BASE_MONTH + (int32) mo_idx;
			int64		mo_start = sift_scope_month_start(mo_id);
			uint32		day_in_mo = (g * 3 + row_in_key * 5 + key_slot) % 27;
			int64		mem = 1 + (int64) key_slot + (int64) (((g + row_in_key) & 1) ? MP_NKEYS : 0);

			mp_grans[g].member[r] = mem;
			mp_grans[g].time[r] = mo_start + (int64) day_in_mo * MP_DAY_USEC +
				(int64) ((g * 19 + r * 7) % 86400) * INT64CONST(1000000);
			mp_grans[g].excl[r] = ((g * 13 + r * 7 + key_slot) % 10 == 0) ? 1 : 0;

			for (uint32 d = 0; d < MP_NDIMS; d++)
				mp_grans[g].dim[d][r] = (int64) ((g + r + d * 3 + key_slot) % 2);

			/* Exact dyadic float8 values guarantee associative sums across merge boundaries */
			for (uint32 m = 0; m < MP_NMEAS; m++)
			{
				double		v = (double) (((g * 31 + r * 17 + m * 13) % 512) - 128) * 0.25;

				mp_grans[g].meas[m][r] = f8_bits(v);
			}
		}
	}
}

static void
zone_of(SiftScopeZone *z, const int64 *v)
{
	*z = (SiftScopeZone) {.min = v[0], .max = v[0], .has_min_max = true};
	for (uint32 r = 1; r < MP_GROWS; r++)
	{
		z->min = Min(z->min, v[r]);
		z->max = Max(z->max, v[r]);
	}
}

static void
mp_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const MpGran *g = &mp_grans[gidx + ((MpSrc *) arg)->shift];
	uint32		nlive = 0;

	for (uint32 r = 0; r < MP_GROWS; r++)
		nlive += g->excl[r] == 0;
	h->nrows = MP_GROWS;
	zone_of(&h->member, g->member);
	zone_of(&h->time, g->time);
	h->has_filter_zone = true;
	h->filter.nnull = nlive;
}

static void
mp_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const MpGran *g = &mp_grans[gidx + ((MpSrc *) arg)->shift];

	r->n = MP_GROWS;
	r->member = g->member;
	r->time = g->time;
	for (uint32 d = 0; d < MP_NDIMS; d++)
		r->dim[d] = g->dim[d];
	for (uint32 m = 0; m < MP_NMEAS; m++)
		r->meas[m] = g->meas[m];
	if (r->want_filter)
		r->excluded = g->excl;
	*map = NULL;
}

static SiftScopePairMap *
make_pairs(void)
{
	SiftScopeMemberKey *p = palloc(sizeof(SiftScopeMemberKey) * (MP_NMEMBERS * 2));
	uint64		n = 0;

	for (int64 m = 1; m <= MP_NMEMBERS; m++)
	{
		int64		k0 = 1000 + ((m - 1) % MP_NKEYS);

		p[n++] = (SiftScopeMemberKey) {m, k0};
		if (m % 8 == 0)
			p[n++] = (SiftScopeMemberKey) {m, 1000 + ((m + 5) % MP_NKEYS)};
	}
	return sift_spm_build(p, n, false);
}

static void
make_spec(SiftScopeBuildSpec *spec)
{
	memset(spec, 0, sizeof(*spec));
	spec->shape.nmeas = MP_NMEAS;
	spec->shape.ndims = MP_NDIMS;
	spec->shape.float_meas = (1U << MP_NMEAS) - 1U;
	spec->shape.nrollups = 2;
	spec->shape.rollup[0] = (SiftScopeRollupDef) {.nd = 2, .dim = {0, 1}};
	spec->shape.rollup[1] = (SiftScopeRollupDef) {.nd = 2, .dim = {2, 3}};
	spec->flags = SIFT_SMETA_DUAL_EXCL;
	spec->member_leaf = 0;
	spec->time_leaf = 1;
	spec->null_filter_leaf = 2;
	spec->ntopk_rings = 1;
	spec->nrows = (uint64) MP_NGRAN * MP_GROWS;
	spec->schema_hash = 42;
	spec->meta_epoch = 1;
	spec->mem_budget = 256 << 20;
	spec->pool_limit = 4 << 20;
	memset(spec->extra_leaf, 0xFF, sizeof(spec->extra_leaf));
	for (uint32 d = 0; d < MP_NDIMS; d++)
		spec->dim_desc[d] = (SiftScopeDimDesc) {.leaf = (int16) (10 + d), .kind = SIFT_SDIM_INT};
}

static void
build_serial(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, StringInfo out)
{
	MpSrc		s = {0};
	SiftScopeGranSource src = {&s, mp_head, NULL, NULL, mp_rows, NULL, NULL};
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);

	for (uint32 p = 0; p < MP_NSRC; p++)
		(void) sift_scope_build_add_part(b, 100 + p, MP_PART_GRANS);
	for (uint32 g = 0; g < MP_NGRAN; g++)
		sift_scope_build_on_granule(b, &src, g);
	initStringInfo(out);
	sift_scope_build_end(b, out, NULL);
}

static uint64
build_part_lz4(const SiftScopeBuildSpec *base_spec, SiftScopePairMap *pm, uint32 part_idx, BufFile *f)
{
	SiftScopeBuildSpec spec = *base_spec;
	SiftLz4Writer lz4w;
	SiftScopeWrite out = {.append = sift_lz4w_write, .arg = &lz4w};
	MpSrc		s = {part_idx * MP_PART_GRANS};
	SiftScopeGranSource src = {&s, mp_head, NULL, NULL, mp_rows, NULL, NULL};
	SiftScopeBuild *b;

	sift_lz4w_init(&lz4w, f, CurrentMemoryContext);
	spec.output = &out;
	b = sift_scope_build_begin(&spec, pm);
	(void) sift_scope_build_add_part(b, 100 + part_idx, MP_PART_GRANS);
	for (uint32 g = 0; g < MP_PART_GRANS; g++)
		sift_scope_build_on_granule(b, &src, g);
	sift_scope_build_end(b, NULL, NULL);
	return sift_lz4w_finish(&lz4w);
}

static void
check_slices_parity(const SiftScopeMeta *ref, const SiftScopeMeta *got)
{
	uint8	   *named = palloc0(Max(got->hdr.nl0_slices, 1));

	SIFT_CHECKF(ref->hdr.nl0_slices == got->hdr.nl0_slices,
				"L0 slice count mismatch: ref=%u got=%u", ref->hdr.nl0_slices, got->hdr.nl0_slices);
	for (uint32 k = 0; k < got->hdr.nl1_nodes; k++)
	{
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		const SiftScopeL1Node *nd = sift_scope_node_at(got, k, &(SiftScopeL1Node) {0});
		uint32		n = sift_scope_node_refs(got, nd, refs);

		for (uint32 i = 0; i < n; i++)
		{
			SIFT_CHECKF(refs[i].global_granule_idx < MP_NGRAN,
						"node %u granule %u out of range", k, refs[i].global_granule_idx);
			SIFT_CHECKF(i == 0 || refs[i - 1].global_granule_idx < refs[i].global_granule_idx,
						"node %u refs not ascending", k);
			if (SIFT_SCOPE_REF_SLICED(refs[i].slice_id))
			{
				const SiftScopeL0SliceEntry *se;

				SIFT_CHECKF(refs[i].slice_id < got->hdr.nl0_slices,
							"node %u slice %u out of range", k, refs[i].slice_id);
				named[refs[i].slice_id]++;
				se = sift_scope_slice_at(got, refs[i].slice_id, &(SiftScopeL0SliceEntry) {0});
				SIFT_CHECKF(se->global_granule_idx == refs[i].global_granule_idx,
							"slice %u granule mismatch", refs[i].slice_id);
			}
		}
	}
	for (uint32 i = 0; i < got->hdr.nl0_slices; i++)
	{
		SIFT_CHECKF(named[i] == 1, "slice %u named %u times", i, named[i]);
		if (i < ref->hdr.nl0_slices)
		{
			SiftScopeCubeAcc cr,
						cg;

			SIFT_CHECKF(sift_scope_slice_cube(ref, i, &cr) && sift_scope_slice_cube(got, i, &cg) &&
						sift_scube_equal(&cr, &cg), "L0 slice %u cube mismatch", i);
			sift_scube_free(&cr);
			sift_scube_free(&cg);
		}
	}
	pfree(named);
}

static void
check_monthmap_parity(const SiftScopeMeta *ref, const SiftScopeL2Root *a,
					  const SiftScopeMeta *got, const SiftScopeL2Root *b)
{
	uint32		ngr = sift_scope_monthmap_ngranules(ref, a),
				ngg = sift_scope_monthmap_ngranules(got, b),
				nmr = sift_scope_monthmap_nmonths(ref, a),
				nmg = sift_scope_monthmap_nmonths(got, b);
	SiftScopeMonthBucket *br,
			   *bg;
	uint32	   *or_buf,
			   *og_buf;

	SIFT_CHECKF(ngr == ngg && nmr == nmg,
				"key %lld monthmap header mismatch (%u/%u, %u/%u)",
				(long long) a->scope_key, ngr, ngg, nmr, nmg);
	if (nmr == 0 || nmr != nmg)
		return;
	br = palloc(sizeof(*br) * nmr);
	bg = palloc(sizeof(*bg) * nmg);
	or_buf = palloc(sizeof(uint32) * Max(ngr, 1));
	og_buf = palloc(sizeof(uint32) * Max(ngg, 1));
	SIFT_CHECK(sift_scope_monthmap_buckets(ref, a, br, nmr) == nmr);
	SIFT_CHECK(sift_scope_monthmap_buckets(got, b, bg, nmg) == nmg);
	for (uint32 i = 0; i < nmr; i++)
	{
		uint32		cr = sift_scope_monthmap_bucket_granules(ref, a, &br[i], or_buf, ngr);
		uint32		cg = sift_scope_monthmap_bucket_granules(got, b, &bg[i], og_buf, ngg);

		SIFT_CHECKF(br[i].month_id == bg[i].month_id && cr == cg &&
					memcmp(or_buf, og_buf, sizeof(uint32) * cr) == 0,
					"key %lld monthmap bucket %u mismatch", (long long) a->scope_key, i);
	}
	pfree(br);
	pfree(bg);
	pfree(or_buf);
	pfree(og_buf);
}

static void
check_full_parity(const SiftScopeMeta *ref, const SiftScopeMeta *got, bool check_l1_exact)
{
	SIFT_CHECKF(ref->hdr.nkeys == got->hdr.nkeys &&
				ref->hdr.total_granules == got->hdr.total_granules &&
				ref->hdr.nparts == got->hdr.nparts,
				"header mismatch: keys %u/%u grans %llu/%llu parts %u/%u",
				ref->hdr.nkeys, got->hdr.nkeys,
				(unsigned long long) ref->hdr.total_granules,
				(unsigned long long) got->hdr.total_granules,
				ref->hdr.nparts, got->hdr.nparts);

	check_slices_parity(ref, got);

	for (uint32 k = 0; k < Min(ref->hdr.nkeys, got->hdr.nkeys); k++)
	{
		const SiftScopeL2Root *a = sift_scope_root_at(ref, k, &(SiftScopeL2Root) {0});
		const SiftScopeL2Root *b = sift_scope_root_at(got, k, &(SiftScopeL2Root) {0});
		SiftScopeCubeAcc ca,
					cb;
		SiftScopeNewest ea[SIFT_SCOPE_TOPK_CAP],
					eb[SIFT_SCOPE_TOPK_CAP];
		uint32		na = sift_scope_topk_get_ring(ref, a, 0, ea),
					nb = sift_scope_topk_get_ring(got, b, 0, eb);
		int32	   *em_a = NULL,
				   *em_b = NULL;
		uint32		nem_a,
					nem_b;

		/* L2 root & all-time cube */
		SIFT_CHECKF(a->scope_key == b->scope_key && a->row_count == b->row_count &&
					a->time_min == b->time_min && a->time_max == b->time_max &&
					a->nmonths == b->nmonths,
					"key %lld L2 root differs", (long long) a->scope_key);
		SIFT_CHECKF(sift_scope_key_cube(ref, a, SIFT_SCOPE_NO_MONTH, &ca) &&
					sift_scope_key_cube(got, b, SIFT_SCOPE_NO_MONTH, &cb) &&
					sift_scube_equal(&ca, &cb),
					"key %lld L2 all-time cube differs", (long long) a->scope_key);
		sift_scube_free(&ca);
		sift_scube_free(&cb);

		/* L2 month cubes (all 60 months) */
		for (uint32 m = 0; m < MP_NMONTHS; m++)
		{
			int32		mo = MP_BASE_MONTH + (int32) m;
			bool		ha = sift_scope_key_cube(ref, a, mo, &ca);
			bool		hb = sift_scope_key_cube(got, b, mo, &cb);

			SIFT_CHECKF(ha == hb, "key %lld month %d presence mismatch", (long long) a->scope_key, mo);
			if (ha && hb)
				SIFT_CHECKF(sift_scube_equal(&ca, &cb), "key %lld month %d L2 cube differs",
							(long long) a->scope_key, mo);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}

		/* L1 nodes */
		if (check_l1_exact)
		{
			SIFT_CHECKF(a->l1_count == b->l1_count, "key %lld L1 count %u vs %u",
						(long long) a->scope_key, a->l1_count, b->l1_count);
			for (uint32 ni = 0; ni < Min(a->l1_count, b->l1_count); ni++)
			{
				const SiftScopeL1Node *na_nd = sift_scope_node_at(ref, a->l1_first + ni, &(SiftScopeL1Node) {0});
				const SiftScopeL1Node *nb_nd = sift_scope_node_at(got, b->l1_first + ni, &(SiftScopeL1Node) {0});
				SiftScopeGranRef ra[SIFT_SCOPE_L1_CAP],
							rb[SIFT_SCOPE_L1_CAP];
				uint32		nra = sift_scope_node_refs(ref, na_nd, ra),
							nrb = sift_scope_node_refs(got, nb_nd, rb);

				SIFT_CHECKF(na_nd->row_count == nb_nd->row_count && na_nd->nmonths == nb_nd->nmonths &&
							na_nd->nrefs == nb_nd->nrefs && nra == nrb &&
							memcmp(ra, rb, sizeof(SiftScopeGranRef) * nra) == 0,
							"key %lld L1 node %u header/refs mismatch", (long long) a->scope_key, ni);
				SIFT_CHECKF(sift_scope_node_cube(ref, na_nd, SIFT_SCOPE_NO_MONTH, &ca) &&
							sift_scope_node_cube(got, nb_nd, SIFT_SCOPE_NO_MONTH, &cb) &&
							sift_scube_equal(&ca, &cb),
							"key %lld L1 node %u all cube differs", (long long) a->scope_key, ni);
				sift_scube_free(&ca);
				sift_scube_free(&cb);
				/* Spot-check first, middle, last L1 month cubes */
				for (uint32 step = 0; step < 3; step++)
				{
					int32		mo = MP_BASE_MONTH + (int32) (step == 0 ? 0 : step == 1 ? 29 : 59);
					bool		ha = sift_scope_node_cube(ref, na_nd, mo, &ca);
					bool		hb = sift_scope_node_cube(got, nb_nd, mo, &cb);

					SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
								"key %lld L1 node %u month %d differs", (long long) a->scope_key, ni, mo);
					if (ha)
						sift_scube_free(&ca);
					if (hb)
						sift_scube_free(&cb);
				}
			}
		}

		/* Year cubes (2020..2024) */
		for (int32 yr = 2020; yr <= 2024; yr++)
		{
			bool		ha = sift_scope_key_year_cube(ref, k, yr, true, &ca);
			bool		hb = sift_scope_key_year_cube(got, k, yr, true, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld year %d cube differs", (long long) a->scope_key, yr);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}

		/* Day cubes across sample month spans */
		for (uint32 m = 0; m < MP_NMONTHS; m += 15)
		{
			int32		mo = MP_BASE_MONTH + (int32) m;
			int32		d0 = sift_scope_day_of(sift_scope_month_start(mo));
			int32		d1 = d0 + 27;
			bool		ha = sift_scope_key_dayrange_cube(ref, k, d0, d1, &ca);
			bool		hb = sift_scope_key_dayrange_cube(got, k, d0, d1, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld dayrange [%d,%d] differs", (long long) a->scope_key, d0, d1);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}

		/* Excl: all-time, months, years, dayrange, ring mask */
		{
			bool		ha = sift_scope_excl_cube(ref, k, SIFT_SCOPE_NO_MONTH, true, &ca);
			bool		hb = sift_scope_excl_cube(got, k, SIFT_SCOPE_NO_MONTH, true, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld excl all-time differs", (long long) a->scope_key);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
		nem_a = sift_scope_excl_months(ref, k, &em_a);
		nem_b = sift_scope_excl_months(got, k, &em_b);
		SIFT_CHECKF(nem_a == nem_b && (nem_a == 0 || memcmp(em_a, em_b, nem_a * sizeof(int32)) == 0),
					"key %lld excl months list differs (%u/%u)", (long long) a->scope_key, nem_a, nem_b);
		for (uint32 i = 0; i < Min(nem_a, nem_b); i++)
		{
			bool		ha = sift_scope_excl_cube(ref, k, em_a[i], true, &ca);
			bool		hb = sift_scope_excl_cube(got, k, em_b[i], true, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld excl month %d differs", (long long) a->scope_key, em_a[i]);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
		if (em_a != NULL)
			pfree(em_a);
		if (em_b != NULL)
			pfree(em_b);
		for (int32 yr = 2020; yr <= 2024; yr++)
		{
			bool		ha = sift_scope_excl_year_cube(ref, k, yr, true, &ca);
			bool		hb = sift_scope_excl_year_cube(got, k, yr, true, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld excl year %d differs", (long long) a->scope_key, yr);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
		{
			int32		d0 = sift_scope_day_of(sift_scope_month_start(MP_BASE_MONTH));
			int32		d1 = sift_scope_day_of(sift_scope_month_start(MP_BASE_MONTH + 2));
			bool		ha = sift_scope_excl_dayrange_cube(ref, k, d0, d1, &ca);
			bool		hb = sift_scope_excl_dayrange_cube(got, k, d0, d1, &cb);

			SIFT_CHECKF(ha == hb && (!ha || sift_scube_equal(&ca, &cb)),
						"key %lld excl dayrange differs", (long long) a->scope_key);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
		SIFT_CHECKF(sift_scope_ring_excl_mask(ref, a, 0) == sift_scope_ring_excl_mask(got, b, 0),
					"key %lld ring excl mask differs", (long long) a->scope_key);

		/* TopK ring */
		SIFT_CHECKF(na == nb && memcmp(ea, eb, sizeof(*ea) * na) == 0 &&
					sift_scope_ring_partial(a, 0) == sift_scope_ring_partial(b, 0),
					"key %lld TopK ring differs (%u/%u)", (long long) a->scope_key, na, nb);

		/* MonthMap */
		check_monthmap_parity(ref, a, got, b);
	}
}

static void
test_lz4_merge_perf(void)
{
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	StringInfoData ref_out,
				merged_out;
	SiftScopeMeta ref_meta,
				merged_meta;
	BufFile    *files[MP_NSRC];
	uint64		disk_lens[MP_NSRC];
	SiftLz4Reader readers[MP_NSRC];
	SiftScopeMeta metas[MP_NSRC];
	SiftScopeMergeSrc src[MP_NSRC];
	SiftScopePartMapEntry parts[MP_NSRC];
	uint64		total_input_raw = 0,
				total_blks_decomp = 0,
				total_bytes_decomp = 0;
	double		t0,
				elapsed_ms,
				amp;

	fill_world();
	pm = make_pairs();
	make_spec(&spec);

	/* Single-source reference build */
	build_serial(&spec, pm, &ref_out);
	SIFT_CHECK(sift_scope_meta_open(&ref_meta, ref_out.data, ref_out.len));

	/* 16 LZ4-backed SiftLz4Reader sources */
	for (uint32 i = 0; i < MP_NSRC; i++)
	{
		SiftScopeSection sec;

		files[i] = BufFileCreateTemp(false);
		disk_lens[i] = build_part_lz4(&spec, pm, i, files[i]);
		sift_lz4r_open(&readers[i], files[i], disk_lens[i]);
		total_input_raw += readers[i].raw_len;
		sec = (SiftScopeSection) {.len = readers[i].raw_len, .read = sift_lz4r_read, .arg = &readers[i]};
		SIFT_CHECKF(sift_scope_meta_open_range(&metas[i], &sec, 0), "LZ4 source %u failed to open", i);
		src[i] = (SiftScopeMergeSrc) {&metas[i], i * MP_PART_GRANS};
		parts[i] = (SiftScopePartMapEntry) {100 + i, i * MP_PART_GRANS, MP_PART_GRANS};
	}

	initStringInfo(&merged_out);
	t0 = now_ms();
	sift_scope_merge(&(SiftScopeMergeJob) {
		.spec = &spec,
		.pm = pm,
		.parts = parts,
		.nparts = MP_NSRC,
		.src = src,
		.nsrc = MP_NSRC
	}, &merged_out);
	elapsed_ms = now_ms() - t0;

	for (uint32 i = 0; i < MP_NSRC; i++)
	{
		total_blks_decomp += readers[i].blks_decompressed;
		total_bytes_decomp += readers[i].bytes_decompressed;
	}
	amp = total_input_raw > 0 ? (double) total_bytes_decomp / (double) total_input_raw : 0.0;
	fprintf(stderr, "merge_perf: nsrc=%u keys=%u months=%u raw=%llu decomp=%llu (%.2fx) blks=%llu elapsed=%.1fms\n",
			MP_NSRC, MP_NKEYS, MP_NMONTHS,
			(unsigned long long) total_input_raw,
			(unsigned long long) total_bytes_decomp,
			amp,
			(unsigned long long) total_blks_decomp,
			elapsed_ms);

	SIFT_CHECKF(total_bytes_decomp * 2 <= total_input_raw * 5,
				"LZ4 decompress amplification %.2fx exceeds 2.50x (decomp=%llu raw=%llu blks=%llu)",
				amp, (unsigned long long) total_bytes_decomp,
				(unsigned long long) total_input_raw, (unsigned long long) total_blks_decomp);

	SIFT_CHECK(sift_scope_meta_open(&merged_meta, merged_out.data, merged_out.len));
	check_full_parity(&ref_meta, &merged_meta, true);

	/* Also verify uncoalesced singleton path (coalesce_nodes = false) on key 0 with gidx_shift, streamed as the one key of a summary on the merged L0 */
	{
		SiftJoinSrc js[MP_NSRC];
		SiftScopeL2Root rbuf[MP_NSRC];
		const SiftScopeL2Root *ref_root = sift_scope_root_at(&ref_meta, 0, &(SiftScopeL2Root) {0});
		const SiftScopeL2Root *one_root;
		uint32		depth[1] = {sift_scope_ring_depth(&spec, pm->nkeys, 0)};
		SiftEmit	em = {.hdr = merged_meta.hdr,.parts = merged_meta.parts,.l0 = merged_meta.l0,.l0_entries = merged_meta.slices,
		.l0_nentries = merged_meta.hdr.nl0_slices,.dict = merged_meta.dict,.dim_desc = merged_meta.dim_desc,
		.ndims_meta = merged_meta.ndims_meta,.rollup_def = merged_meta.rollup_def,.nrollups_meta = merged_meta.nrollups_meta};
		StringInfoData one_out;
		SiftScopeMeta one_meta;
		SiftScopeCubeAcc ex;
		SiftEmitStream *st;

		for (uint32 i = 0; i < MP_NSRC; i++)
		{
			js[i] = (SiftJoinSrc) {
				.meta = &metas[i],
				.root = sift_scope_root_at(&metas[i], 0, &rbuf[i]),
				.gidx_shift = i * MP_PART_GRANS,
				.slice_base = i * 10
			};
		}
		initStringInfo(&one_out);
		st = sift_emit_stream_begin(&one_out, NULL, &em, 1024 * 1024, CurrentMemoryContext);
		SIFT_CHECK(sift_join_key_stream(st, &spec, ref_root->scope_key, js, MP_NSRC, depth, 1, false, false, NULL, NULL));
		sift_emit_stream_finish(st, &em);
		SIFT_CHECK(sift_scope_meta_open(&one_meta, one_out.data, one_out.len));
		one_root = sift_scope_root_at(&one_meta, 0, &(SiftScopeL2Root) {0});
		SIFT_CHECKF(one_meta.hdr.nkeys == 1 && one_root->l1_count == MP_NSRC, "uncoalesced join expected %u nodes, got %u", MP_NSRC, one_root->l1_count);
		SIFT_CHECKF(one_root->row_count == ref_root->row_count && one_root->nmonths == ref_root->nmonths, "uncoalesced join root mismatch");
		SIFT_CHECKF(sift_scope_excl_cube(&one_meta, 0, SIFT_SCOPE_NO_MONTH, true, &ex) && ex.row_count > 0, "uncoalesced join excl missing");
		sift_scope_meta_close(&one_meta);
		pfree(one_out.data);
	}

	sift_scope_meta_close(&merged_meta);
	sift_scope_meta_close(&ref_meta);
	for (uint32 i = 0; i < MP_NSRC; i++)
	{
		sift_scope_meta_close(&metas[i]);
		sift_lz4r_close(&readers[i]);
		BufFileClose(files[i]);
	}
}

static void
test_scpool_lru_cache(void)
{
	const uint32 nblks = 16;
	const uint32 total_bytes = nblks * SIFT_SCOPE_POOL_BLK;
	char	   *pattern = palloc(SIFT_SCOPE_POOL_BLK);
	char		got[256];
	SiftScopePool pool;
	uint32		hot_blks[4] = {1, 5, 9, 13};
	uint64		blks_after_hot;

	/* Spill to LZ4-compressed BufFile after 1 block */
	sift_scpool_init(&pool, CurrentMemoryContext, SIFT_SCOPE_POOL_BLK);
	for (uint32 b = 0; b < nblks; b++)
	{
		/* Compressible block with unique per-block & per-256B-stripe signature */
		for (uint32 off = 0; off < SIFT_SCOPE_POOL_BLK; off += 8)
		{
			uint64		sig = ((uint64) b << 32) | (off & ~UINT32_C(0xFF));

			memcpy(pattern + off, &sig, sizeof(sig));
		}
		sift_scpool_append(&pool, pattern, SIFT_SCOPE_POOL_BLK);
	}
	SIFT_CHECK(pool.spill.file != NULL && pool.len == total_bytes);

	/* Alternate 100 rounds across 4 blocks (400 reads total); LRU must decompress each only once */
	for (uint32 iter = 0; iter < 100; iter++)
	{
		for (uint32 j = 0; j < 4; j++)
		{
			uint32		b = hot_blks[j];
			uint32		boff = (iter * 256) % (SIFT_SCOPE_POOL_BLK - 256);
			uint64		want = ((uint64) b << 32) | (boff & ~UINT32_C(0xFF));
			uint64		actual;

			sift_scpool_read(&pool, (uint64) b * SIFT_SCOPE_POOL_BLK + boff, sizeof(got), got);
			memcpy(&actual, got, sizeof(actual));
			SIFT_CHECKF(actual == want, "pool hot read mismatch blk=%u off=%u", b, boff);
		}
	}
	blks_after_hot = pool.spill.blks_decompressed;
	fprintf(stderr, "pool_lru: 400 alternating 4-region reads -> blks_decompressed=%llu bytes=%llu\n",
			(unsigned long long) blks_after_hot, (unsigned long long) pool.spill.bytes_decompressed);
	SIFT_CHECKF(blks_after_hot <= 8,
				"SiftScopePool thrashed on 4-region random reads: blks_decompressed=%llu (want <= 8)",
				(unsigned long long) blks_after_hot);

	/* Exercise LRU eviction across 12 distinct blocks and verify exact bytes */
	for (uint32 b = 0; b < 12; b++)
	{
		uint64		want = ((uint64) b << 32) | 512;
		uint64		actual;

		sift_scpool_read(&pool, (uint64) b * SIFT_SCOPE_POOL_BLK + 512, sizeof(actual), &actual);
		SIFT_CHECKF(actual == want, "pool eviction read mismatch blk=%u", b);
	}
	sift_scpool_close(&pool);
	pfree(pattern);
}

int
main(void)
{
	test_lz4_merge_perf();
	test_scpool_lru_cache();
	return sift_check_summary();
}
