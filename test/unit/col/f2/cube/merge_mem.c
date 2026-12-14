/*
 * test/unit/col/f2/cube/merge_mem.c - O(1 key) peak memory regression tests for
 * sift_scope_merge() and sift_scope_build_end() across 4x key scaling (32 vs 128 keys,
 * 60 months daily, 16 measures, dims + rollups + dict, DUAL_EXCL, multi-ring TopK),
 * plus full decoded parity checks across every summary section and query path.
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

/* External raw buffer outside pgshim accounting so input/output blobs do not skew working RAM */
typedef struct RawBuf
{
	char	   *data;
	uint64		len;
	uint64		cap;
} RawBuf;

static void
rawbuf_init(RawBuf *b)
{
	memset(b, 0, sizeof(*b));
}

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

static inline int64
f8_bits(double v)
{
	int64		b;

	memcpy(&b, &v, sizeof(b));
	return b;
}

/* Both participants contribute a live day to every month of every key and an excluded day to each quarter. */
#define M_NPARTS		2U
#define M_NMONTHS		60U
#define M_MONTHS_PER_GRAN	3U
#define M_PGRANS		(M_NMONTHS / M_MONTHS_PER_GRAN)
#define M_NGRANS		(M_NPARTS * M_PGRANS)
#define M_ROWS_PER_KEY	(M_MONTHS_PER_GRAN + 1)
#define M_NMEAS			16U
#define M_NDIMS			4U
#define M_NROLLUPS		2U
#define M_DICT_CARD		16U
#define M_DAY_USEC		INT64CONST(86400000000)
#define M_BUDGET		(1U << 20)

typedef struct MemWorld
{
	uint32		nkeys;
	uint32		grows;
	int32		base_mo;
	int64	   *member;
	int64	   *time;
	int64	   *extra;
	uint8	   *excl_null;
	int64	   *dim[M_NDIMS];
	int64	   *meas[M_NMEAS];
	uint8	   *mnull[M_NMEAS];
	SiftScopeDictMap dmap;
	uint32		dict_codes[M_DICT_CARD];
} MemWorld;

static MemWorld *
world_create(uint32 nkeys)
{
	MemWorld   *w = calloc(1, sizeof(*w));
	const uint32 grows = nkeys * M_ROWS_PER_KEY;
	const size_t total = (size_t) M_NGRANS * grows;

	SIFT_CHECK(w != NULL);
	w->nkeys = nkeys;
	w->grows = grows;
	w->base_mo = sift_scope_month_of(INT64CONST(631152000000000));	/* 2020-01 */
	w->member = malloc(total * sizeof(int64));
	w->time = malloc(total * sizeof(int64));
	w->extra = malloc(total * sizeof(int64));
	w->excl_null = malloc(total);
	SIFT_CHECK(w->member && w->time && w->extra && w->excl_null);
	for (uint32 d = 0; d < M_NDIMS; d++)
	{
		w->dim[d] = malloc(total * sizeof(int64));
		SIFT_CHECK(w->dim[d] != NULL);
	}
	for (uint32 m = 0; m < M_NMEAS; m++)
	{
		w->meas[m] = malloc(total * sizeof(int64));
		w->mnull[m] = malloc(total);
		SIFT_CHECK(w->meas[m] && w->mnull[m]);
	}
	for (uint32 g = 0; g < M_NGRANS; g++)
	{
		const uint32 part = g / M_PGRANS;
		const uint32 quarter = g % M_PGRANS;
		const size_t base = (size_t) g * grows;

		for (uint32 k = 0; k < nkeys; k++)
		{
			for (uint32 j = 0; j < M_ROWS_PER_KEY; j++)
			{
				const size_t idx = base + (size_t) k * M_ROWS_PER_KEY + j;
				const int32 mo = w->base_mo + (int32) (quarter * M_MONTHS_PER_GRAN + j % M_MONTHS_PER_GRAN);
				const int64 day_off = (int64) (part * 10 + j * 3 + (k % 3));
				const int64 ts = sift_scope_month_start(mo) + day_off * M_DAY_USEC + (int64) (k * 1000 + j * 17);
				const uint32 seq = (uint32) (g * 97 + k * 13 + j * 7);

				/* 2 members per key so keys have multiple distinct members */
				w->member[idx] = 1 + (int64) k * 2 + (int64) ((part + j) & 1);
				w->time[idx] = ts;
				w->extra[idx] = (int64) ((seq * 29) % 100000) + (int64) g * 1000;
				w->excl_null[idx] = j == M_MONTHS_PER_GRAN;
				w->dim[0][idx] = (int64) ((seq + k) % M_DICT_CARD);
				w->dim[1][idx] = (int64) ((seq / 3 + j) % 6);
				w->dim[2][idx] = (int64) ((seq / 5 + part) % 4);
				w->dim[3][idx] = (int64) ((seq / 7 + k) % 4);
				for (uint32 m = 0; m < M_NMEAS; m++)
				{
					const bool	is_fl = ((0xAA55U >> m) & 1) != 0;
					const bool	active = (m < 4) || (((k + m + j) % 4) == 0);

					w->mnull[m][idx] = active ? 0 : 1;
					if (!active)
						w->meas[m][idx] = 0;
					else if (is_fl)
						w->meas[m][idx] = f8_bits(((double) ((seq + m * 11) % 89 + 1)) * 0.25);
					else
						w->meas[m][idx] = (int64) ((seq + m * 19) % 500) - 100;
				}
			}
		}
	}
	return w;
}

static void
world_free(MemWorld *w)
{
	free(w->member);
	free(w->time);
	free(w->extra);
	free(w->excl_null);
	for (uint32 d = 0; d < M_NDIMS; d++)
		free(w->dim[d]);
	for (uint32 m = 0; m < M_NMEAS; m++)
	{
		free(w->meas[m]);
		free(w->mnull[m]);
	}
	free(w);
}

static void
zone_of(SiftScopeZone *z, const int64 *v, uint32 n)
{
	*z = (SiftScopeZone) {.min = v[0], .max = v[0], .has_min_max = true};
	for (uint32 i = 1; i < n; i++)
	{
		z->min = Min(z->min, v[i]);
		z->max = Max(z->max, v[i]);
	}
}

static void
world_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const MemWorld *w = arg;
	const size_t base = (size_t) gidx * w->grows;
	uint32		nnull = 0;

	h->nrows = w->grows;
	zone_of(&h->member, w->member + base, w->grows);
	zone_of(&h->time, w->time + base, w->grows);
	zone_of(&h->extra_topk[0], w->extra + base, w->grows);
	for (uint32 i = 0; i < w->grows; i++)
		nnull += (w->excl_null[base + i] == 0);
	h->has_filter_zone = true;
	h->filter = (SiftScopeZone) {.nnull = nnull, .has_min_max = false};
}

static void
world_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const MemWorld *w = arg;
	const size_t base = (size_t) gidx * w->grows;

	r->n = w->grows;
	r->member = w->member + base;
	r->time = w->time + base;
	r->excluded = w->excl_null + base;
	r->extra[0] = w->extra + base;
	for (uint32 d = 0; d < M_NDIMS; d++)
		r->dim[d] = w->dim[d] + base;
	for (uint32 m = 0; m < M_NMEAS; m++)
	{
		r->meas[m] = w->meas[m] + base;
		r->meas_null[m] = w->mnull[m] + base;
	}
	*map = &w->dmap;
}

static SiftScopePairMap *
world_pairs(uint32 nkeys)
{
	const uint64 n = (uint64) nkeys * 2;
	SiftScopeMemberKey *p = palloc(sizeof(*p) * n);

	for (uint32 k = 0; k < nkeys; k++)
	{
		p[2 * k] = (SiftScopeMemberKey) {1 + (int64) k * 2, 1000 + (int64) k};
		p[2 * k + 1] = (SiftScopeMemberKey) {2 + (int64) k * 2, 1000 + (int64) k};
	}
	return sift_spm_build(p, n, false);
}

static SiftScopeBuildSpec
world_spec(const MemWorld *w, SiftScopeWrite *out_wr)
{
	SiftScopeBuildSpec spec = {0};

	spec.dim_desc[0] = (SiftScopeDimDesc) {.leaf = 4, .kind = SIFT_SDIM_DICT};
	spec.dim_desc[1] = (SiftScopeDimDesc) {.leaf = 5, .kind = SIFT_SDIM_INT};
	spec.dim_desc[2] = (SiftScopeDimDesc) {.leaf = 6, .kind = SIFT_SDIM_INT};
	spec.dim_desc[3] = (SiftScopeDimDesc) {.leaf = 7, .kind = SIFT_SDIM_INT};

	spec.shape.nmeas = M_NMEAS;
	spec.shape.ndims = M_NDIMS;
	spec.shape.float_meas = 0xAA55U;
	spec.shape.nrollups = M_NROLLUPS;
	spec.shape.rollup[0] = (SiftScopeRollupDef) {2, {0, 1}};
	spec.shape.rollup[1] = (SiftScopeRollupDef) {2, {2, 3}};
	spec.flags = SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_ENTITY_MONTH;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.null_filter_leaf = 2;
	spec.ntopk_rings = 2;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));
	spec.extra_leaf[0] = 3;
	spec.schema_hash = 42;
	spec.meta_epoch = 1;
	spec.mem_budget = M_BUDGET;
	spec.pool_limit = 256U << 10;
	spec.nrows = (uint64) M_NGRANS * w->grows;
	spec.output = out_wr;
	return spec;
}

static void
seed_world_dict(SiftScopeBuild *b, MemWorld *w)
{
	static const char *const strs[M_DICT_CARD] = {
		"alpha_00", "beta_01", "gamma_02", "delta_03",
		"eps_04", "zeta_05", "eta_06", "theta_07",
		"iota_08", "kappa_09", "lambda_10", "mu_11",
		"nu_12", "xi_13", "omicron_14", "pi_15"
	};
	const uint32 *codes = sift_scope_dict_map(b, M_DICT_CARD, strs);

	memcpy(w->dict_codes, codes, sizeof(w->dict_codes));
	memset(&w->dmap, 0, sizeof(w->dmap));
	w->dmap.map[0] = w->dict_codes;
	w->dmap.nmap[0] = M_DICT_CARD;
}

static size_t
finish_measurement(void)
{
	const size_t peak = pgshim_peak_bytes();

	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles: %zu", pgshim_buffile_live());
	pgshim_reset();
	return peak;
}

/* Builds granules [g0, g1) within budget and measures peak RAM specifically during sift_scope_build_end() */
static size_t
run_build_measured(MemWorld *w, uint32 g0, uint32 g1, uint32 flags, uint64 budget,
				   RawBuf *out, SiftScopeBuildStats *stats)
{
	SiftScopeWrite wr = {.append = rawbuf_append, .arg = out};
	SiftScopeBuildSpec spec = world_spec(w, &wr);
	SiftScopeGranSource src = {w, world_head, NULL, NULL, world_rows, NULL, NULL};
	SiftScopeBuild *b;

	rawbuf_init(out);
	spec.flags |= flags;
	spec.mem_budget = budget;
	b = sift_scope_build_begin(&spec, world_pairs(w->nkeys));
	seed_world_dict(b, w);
	for (uint32 p = 0; p < M_NPARTS; p++)
		(void) sift_scope_build_add_part(b, 100 + p, M_PGRANS);
	for (uint32 g = g0; g < g1; g++)
		sift_scope_build_on_granule(b, &src, g);

	pgshim_reset_peak_bytes();
	sift_scope_build_end(b, NULL, stats);
	return finish_measurement();
}

/* Runs 2-participant sift_scope_merge() and measures peak working RAM */
static size_t
run_merge_measured(MemWorld *w, const RawBuf *p0, const RawBuf *p1, RawBuf *out)
{
	SiftScopeWrite wr = {.append = rawbuf_append, .arg = out};
	SiftScopeBuildSpec spec = world_spec(w, &wr);
	SiftScopeSection s0 = {.len = p0->len, .read = rawbuf_read, .arg = (void *) p0};
	SiftScopeSection s1 = {.len = p1->len, .read = rawbuf_read, .arg = (void *) p1};
	SiftScopeMeta m0 = {0},
				m1 = {0};
	SiftScopePairMap *pm = world_pairs(w->nkeys);
	SiftScopeMergeSrc msrc[2];
	SiftScopePartMapEntry parts[M_NPARTS];

	rawbuf_init(out);
	SIFT_CHECK(sift_scope_meta_open_range(&m0, &s0, 0));
	SIFT_CHECK(sift_scope_meta_open_range(&m1, &s1, 0));
	for (uint32 p = 0; p < M_NPARTS; p++)
		parts[p] = (SiftScopePartMapEntry) {100 + p, p * M_PGRANS, M_PGRANS};
	msrc[0] = (SiftScopeMergeSrc) {&m0, 0};
	msrc[1] = (SiftScopeMergeSrc) {&m1, 0};

	pgshim_reset_peak_bytes();
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec, .pm = pm, .parts = parts, .nparts = M_NPARTS, .src = msrc, .nsrc = 2}, NULL);

	sift_scope_meta_close(&m0);
	sift_scope_meta_close(&m1);
	return finish_measurement();
}

/* Verifies full decoded parity across every section: L1, L2, Year, DayBlock, Excl, MonthMap, TopK, Dict, EntityMonth */
/* The days of [lo_day, hi_day] read at once (each block of a month decompressed once) are the days read one at a time, the excluded rows' too */
static void
verify_days_at_once(const SiftScopeMeta *m, uint32 k, int32 lo_day, int32 hi_day, bool excl, const char *label)
{
	const uint32 nd = (uint32) (hi_day - lo_day + 1);
	SiftScopeCubeAcc *day = palloc(nd * sizeof(SiftScopeCubeAcc));
	bool	   *has = palloc0(nd * sizeof(bool));
	uint32		ndays = 0;

	SIFT_CHECKF(excl ? sift_scope_excl_days_cubes(m, k, lo_day, hi_day, day, has) : sift_scope_key_days_cubes(m, k, lo_day, hi_day, day, has),
				"%s: key %u days read at once", label, k);
	for (int32 d = lo_day; d <= hi_day; d++)
	{
		SiftScopeCubeAcc one;
		const bool	got = excl ? sift_scope_excl_dayrange_cube(m, k, d, d, &one) : sift_scope_key_dayrange_cube(m, k, d, d, &one);

		SIFT_CHECKF(got == has[d - lo_day] && (!got || sift_scube_equal(&one, &day[d - lo_day])), "%s: key %u day %d read at once differs", label, k, d);
		ndays += got;
		if (got)
			sift_scube_free(&one);
		if (has[d - lo_day])
			sift_scube_free(&day[d - lo_day]);
	}
	SIFT_CHECKF(ndays > 0, "%s: key %u has days in the range", label, k);
	pfree(day);
	pfree(has);
}

/* A day block or excluded section too short for its footer, or whose footer counts records past it, is damaged (false: the caller reads the rows), where an empty one has no days */
static void
verify_damaged_days(void)
{
	static const char zeros[32];
	static const uint32 past[4] = {UINT32_MAX, 0, 0, 0};
	SiftScopeMeta m = {0};
	SiftScopeCubeAcc day[1];
	bool		has[1] = {false};

	SIFT_CHECKF(sift_scope_key_days_cubes(&m, 0, 10, 10, day, has) && sift_scope_excl_days_cubes(&m, 0, 10, 10, day, has) && !has[0], "empty sections have no days");
	m.dayblocks = (SiftScopeSection) {.p = zeros,.len = 8};
	SIFT_CHECKF(!sift_scope_key_days_cubes(&m, 0, 10, 10, day, has), "a day block section shorter than its footer is damaged");
	m.dayblocks = (SiftScopeSection) {.p = (const char *) past,.len = sizeof(past)};
	SIFT_CHECKF(!sift_scope_key_days_cubes(&m, 0, 10, 10, day, has), "a day block footer that counts past its section is damaged");
	m.excl = (SiftScopeSection) {.p = zeros,.len = 4};
	SIFT_CHECKF(!sift_scope_excl_days_cubes(&m, 0, 10, 10, day, has), "an excluded section shorter than its footer is damaged");
}

static void
verify_full_parity(const RawBuf *serial_buf, const RawBuf *merged_buf, int32 base_mo, const char *label)
{
	SiftScopeMeta a = {0},
				b = {0};
	const int32 base_yr = sift_scope_year_of(base_mo);

	SIFT_CHECKF(sift_scope_meta_open(&a, serial_buf->data, serial_buf->len), "%s: serial does not open", label);
	SIFT_CHECKF(sift_scope_meta_open(&b, merged_buf->data, merged_buf->len), "%s: merged does not open", label);
	SIFT_CHECKF(a.hdr.nkeys == b.hdr.nkeys && a.hdr.total_granules == b.hdr.total_granules &&
				a.hdr.nparts == b.hdr.nparts && a.ntopk_rings == b.ntopk_rings &&
				a.ndims_meta == b.ndims_meta && a.nrollups_meta == b.nrollups_meta,
				"%s: header mismatch (nkeys %u vs %u)", label, a.hdr.nkeys, b.hdr.nkeys);
	SIFT_CHECKF(sift_scope_dict_count(&a) == sift_scope_dict_count(&b) && sift_scope_dict_count(&a) == M_DICT_CARD,
				"%s: dict count mismatch (%u vs %u)", label, sift_scope_dict_count(&a), sift_scope_dict_count(&b));
	for (uint32 c = 0; c < sift_scope_dict_count(&a); c++)
	{
		uint32		la = 0,
					lb = 0;
		char	   *oa = NULL,
				   *ob = NULL;
		const char *sa = sift_scope_dict_get(&a, c, &la, &oa);
		const char *sb = sift_scope_dict_get(&b, c, &lb, &ob);

		SIFT_CHECKF(la == lb && memcmp(sa, sb, la) == 0, "%s: dict code %u differs", label, c);
		if (oa != NULL)
			pfree(oa);
		if (ob != NULL)
			pfree(ob);
	}
	for (uint32 k = 0; k < Min(a.hdr.nkeys, b.hdr.nkeys); k++)
	{
		SiftScopeL2Root ra = {0},
					rb = {0};
		const SiftScopeL2Root *r1 = sift_scope_root_at(&a, k, &ra);
		const SiftScopeL2Root *r2 = sift_scope_root_at(&b, k, &rb);
		SiftScopeCubeAcc c1,
					c2;

		SIFT_CHECKF(r1->scope_key == r2->scope_key && r1->row_count == r2->row_count &&
					r1->time_min == r2->time_min && r1->time_max == r2->time_max &&
					r1->nmonths == M_NMONTHS && r1->nmonths == r2->nmonths,
					"%s: key %u root mismatch", label, k);
		/* L2 all-time */
		SIFT_CHECKF(sift_scope_key_cube(&a, r1, SIFT_SCOPE_NO_MONTH, &c1) &&
					sift_scope_key_cube(&b, r2, SIFT_SCOPE_NO_MONTH, &c2) &&
					sift_scube_equal(&c1, &c2),
					"%s: key %u all-time cube mismatch", label, k);
		sift_scube_free(&c1);
		sift_scube_free(&c2);
		/* L2 sampled months */
		for (uint32 mi = 0; mi < M_NMONTHS; mi += 11)
		{
			SIFT_CHECKF(sift_scope_key_cube(&a, r1, base_mo + (int32) mi, &c1) &&
						sift_scope_key_cube(&b, r2, base_mo + (int32) mi, &c2) &&
						sift_scube_equal(&c1, &c2),
						"%s: key %u month %u cube mismatch", label, k, mi);
			sift_scube_free(&c1);
			sift_scube_free(&c2);
		}
		/* Yearly cubes */
		for (int32 yr = base_yr; yr < base_yr + 5; yr++)
		{
			SIFT_CHECKF(sift_scope_key_year_cube(&a, k, yr, true, &c1) &&
						sift_scope_key_year_cube(&b, k, yr, true, &c2) &&
						sift_scube_equal(&c1, &c2),
						"%s: key %u year %d cube mismatch", label, k, yr);
			sift_scube_free(&c1);
			sift_scube_free(&c2);
		}
		/* DayBlock range query */
		{
			const int32 lo_day = sift_scope_day_of(sift_scope_month_start(base_mo + 7)) + 1;
			const int32 hi_day = lo_day + 20;

			SIFT_CHECKF(sift_scope_key_dayrange_cube(&a, k, lo_day, hi_day, &c1) &&
						sift_scope_key_dayrange_cube(&b, k, lo_day, hi_day, &c2) &&
						sift_scube_equal(&c1, &c2),
						"%s: key %u dayrange cube mismatch", label, k);
			sift_scube_free(&c1);
			sift_scube_free(&c2);
			verify_days_at_once(&b, k, lo_day, lo_day + 45, false, label);
		}
		/* DUAL_EXCL: all-time, year, month, dayrange, ring_excl_mask */
		SIFT_CHECKF(sift_scope_excl_cube(&a, k, SIFT_SCOPE_NO_MONTH, true, &c1) &&
					sift_scope_excl_cube(&b, k, SIFT_SCOPE_NO_MONTH, true, &c2) &&
					sift_scube_equal(&c1, &c2),
					"%s: key %u excl all-time mismatch", label, k);
		sift_scube_free(&c1);
		sift_scube_free(&c2);
		SIFT_CHECKF(sift_scope_excl_year_cube(&a, k, base_yr + 2, true, &c1) &&
					sift_scope_excl_year_cube(&b, k, base_yr + 2, true, &c2) &&
					sift_scube_equal(&c1, &c2),
					"%s: key %u excl year mismatch", label, k);
		sift_scube_free(&c1);
		sift_scube_free(&c2);
		SIFT_CHECKF(sift_scope_excl_cube(&a, k, base_mo + 15, true, &c1) &&
					sift_scope_excl_cube(&b, k, base_mo + 15, true, &c2) &&
					sift_scube_equal(&c1, &c2),
					"%s: key %u excl month mismatch", label, k);
		sift_scube_free(&c1);
		sift_scube_free(&c2);
		{
			const int32 lo_day = sift_scope_day_of(sift_scope_month_start(base_mo + 15));
			const int32 hi_day = lo_day + 25;

			SIFT_CHECKF(sift_scope_excl_dayrange_cube(&a, k, lo_day, hi_day, &c1) &&
						sift_scope_excl_dayrange_cube(&b, k, lo_day, hi_day, &c2) &&
						sift_scube_equal(&c1, &c2),
						"%s: key %u excl dayrange mismatch", label, k);
			sift_scube_free(&c1);
			sift_scube_free(&c2);
			verify_days_at_once(&b, k, lo_day, lo_day + 45, true, label);
		}
		/* TopK rings 0 & 1 + ring_excl_mask */
		for (uint32 ring = 0; ring < a.ntopk_rings; ring++)
		{
			SiftScopeNewest e1[SIFT_SCOPE_TOPK_CAP],
						e2[SIFT_SCOPE_TOPK_CAP];
			uint32		n1 = sift_scope_topk_get_ring(&a, r1, ring, e1),
						n2 = sift_scope_topk_get_ring(&b, r2, ring, e2);

			SIFT_CHECKF(n1 == n2 && memcmp(e1, e2, sizeof(*e1) * n1) == 0 &&
						sift_scope_ring_excl_mask(&a, r1, ring) == sift_scope_ring_excl_mask(&b, r2, ring),
						"%s: key %u ring %u mismatch (%u vs %u)", label, k, ring, n1, n2);
		}
		/* MonthMap */
		SIFT_CHECKF(sift_scope_monthmap_nmonths(&a, r1) == sift_scope_monthmap_nmonths(&b, r2) &&
					sift_scope_monthmap_ngranules(&a, r1) == sift_scope_monthmap_ngranules(&b, r2),
					"%s: key %u monthmap header mismatch", label, k);
	}
	sift_scope_meta_close(&a);
	sift_scope_meta_close(&b);
}

static void
verify_float_spill_order(void)
{
	const double values[] = {0x1p54, -0x1p54, 1.0};
	const struct
	{
		uint32		flags;
		uint32		first_batch;
		uint32		spills;
		double		sum;
	} cases[] = {
		{0, 1, 3, 1.0},
		{SIFT_SMETA_L1_MEAS_ONLY, 1, 3, 1.0},
		{SIFT_SMETA_L1_MEAS_ONLY, 2, 2, 1.0}
	};
	MemWorld   *w = world_create(1);
	SiftScopePairMap *pm = world_pairs(1);
	const int64 time = w->time[0];
	const int32 day = sift_scope_day_of(time);

	for (uint32 g = 0; g < lengthof(values); g++)
		for (uint32 j = 0; j < w->grows; j++)
		{
			const uint32 row = g * w->grows + j;

			w->time[row] = time;
			w->meas[0][row] = f8_bits(values[g]);
			w->mnull[0][row] = j != 0 && !w->excl_null[row];
		}

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		RawBuf out = {0};
		SiftScopeWrite wr = {.append = rawbuf_append, .arg = &out};
		SiftScopeBuildSpec spec = world_spec(w, &wr);
		SiftScopeGranSource src = {w, world_head, NULL, NULL, world_rows, NULL, NULL};
		SiftScopeBuildStats stats;
		SiftScopeMeta meta = {0};
		const uint32 first_batch = cases[i].first_batch;
		const int	minor = cases[i].flags != 0;
		const double expected = cases[i].sum;
		SiftScopeBuild *b;

		spec.flags |= cases[i].flags;
		spec.mem_budget = first_batch == 1 ? 1 : M_BUDGET;
		spec.pool_limit = 1;
		spec.nrows = lengthof(values) * w->grows;
		b = sift_scope_build_begin(&spec, pm);
		seed_world_dict(b, w);
		(void) sift_scope_build_add_part(b, 100, lengthof(values));
		for (uint32 g = 0; g < lengthof(values); g++)
		{
			sift_scope_build_on_granule(b, &src, g);
			if (g + 2 == first_batch)
			{
				MemoryContext old = MemoryContextSwitchTo(b->run_cx);
				KeyAcc	   *k = b->keys[key_index_lookup(b->key_index, 0)->idx];

				sift_sbld_flush_l1(b, k, true);
				sift_sbld_account(b, k);
				MemoryContextSwitchTo(old);
				b->budget = 1;
			}
		}
		sift_scope_build_end(b, NULL, &stats);

		SIFT_CHECKF(stats.l1_flushes == lengthof(values) && stats.l2_spills == cases[i].spills,
					"Format 2.%d: L1 flushes=%llu, L2 spills=%llu", minor,
					(unsigned long long) stats.l1_flushes, (unsigned long long) stats.l2_spills);
		SIFT_CHECK(sift_scope_meta_open(&meta, out.data, out.len));
		for (uint32 excl = 0; excl < 2; excl++)
		{
			SiftScopeCubeAcc cube = {0};
			const bool found = excl ? sift_scope_excl_dayrange_cube(&meta, 0, day, day, &cube) :
				sift_scope_key_dayrange_cube(&meta, 0, day, day, &cube);
			const uint64 count = cube.row_count - cube.leaf[0].nnull;
			const double sum = cube.leaf[0].sum_f;
			const double avg = count > 0 ? sum / (double) count : 0;

			SIFT_CHECKF(found && count == 3 && f8_bits(sum) == f8_bits(expected) && f8_bits(avg) == f8_bits(expected / 3.0),
						"Format 2.%d first batch=%u excl=%u: daily float8 SUM=%g AVG=%.17g, expected SUM=%g AVG=%.17g",
						minor, first_batch, excl, sum, avg, expected, expected / 3.0);
			sift_scube_free(&cube);
		}
		printf("Format 2.%d float8 spills=%u first batch=%u: expected daily SUM=%g AVG=%.17g, live and excluded\n",
			   minor, cases[i].spills, first_batch, expected, expected / 3.0);
		sift_scope_meta_close(&meta);
		rawbuf_free(&out);
	}
	sift_spm_free(pm);
	world_free(w);
}

typedef struct ScaleMetrics
{
	size_t		build_end_peak;
	size_t		tight_end_peak[2];
	size_t		merge_peak;
} ScaleMetrics;

/*
 * Verifies exact byte-for-byte identity between SiftEmitStream and legacy
 * sift_emit_object() for both single-block TopK (nkeys <= SIFT_SCOPE_KEY_BLOCK)
 * and multi-block TopK (nkeys > SIFT_SCOPE_KEY_BLOCK), plus verifies
 * sift_emit_stream_abort() leaks 0 BufFiles.
 */
static void
discard_append(void *arg, const void *bytes, uint64 len)
{
	(void) arg;
	(void) bytes;
	(void) len;
}

/* the record of key ord of m as sift_emit_object() and sift_emit_stream_key() take it: its level-1 nodes and level-2 block, read in place */
static void
rec_of(const SiftScopeMeta *m, uint32 ord, const SiftScopeL2Root *root, SiftKeyRec *rec)
{
	const uint32 l2_base = (root->flags & SIFT_L2_REL_OFF) != 0 ? 0 : root->all_cube_off;
	const uint64 l2_end = root->nmonths > 0 ?
		(uint64) root->month_dir_off + (uint64) root->nmonths * sizeof(SiftScopeMonthCell) :
		(uint64) l2_base + root->all_cube_len;

	*rec = (SiftKeyRec) {.root = *root,.from_ord = ord,.from = m,.nnodes = root->l1_count};
	rec->nodes = palloc0(sizeof(SiftKeyNodeRec) * Max(root->l1_count, 1));
	for (uint32 i = 0; i < root->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(m, root->l1_first + i, &(SiftScopeL1Node) {0});
		const uint32 old_base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;

		rec->nodes[i] = (SiftKeyNodeRec) {.node = *nd,.block_len = (uint32) (sift_block_end(nd) - old_base),
		.block_off = sift_scope_l1_base(m, nd),.from = m};
	}
	rec->topk_wide = (m->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	rec->l2block_len = (uint32) (l2_end - l2_base);
	rec->l2block_off = root->all_cube_off;
}

static void
test_byte_parity_and_abort(const RawBuf *src_buf)
{
	static const uint32 counts[2] = {32, 264};
	SiftScopeMeta src_meta = {0};

	SIFT_CHECK(sift_scope_meta_open(&src_meta, src_buf->data, src_buf->len));

	for (uint32 ci = 0; ci < 2; ci++)
	{
		const uint32 n = counts[ci];
		SiftKeyRec *recs_leg = palloc0(sizeof(SiftKeyRec) * n);
		SiftKeyRec *recs_mem = palloc0(sizeof(SiftKeyRec) * n);
		SiftKeyRec *recs_str = palloc0(sizeof(SiftKeyRec) * n);
		SiftEmit	em_leg = {0},
					em_mem = {0},
					em_str = {0};
		RawBuf		out_leg,
					out_mem,
					out_str;
		SiftScopeWrite wr_leg = {.append = rawbuf_append, .arg = &out_leg};
		SiftScopeWrite wr_mem = {.append = rawbuf_append, .arg = &out_mem};
		SiftScopeWrite wr_str = {.append = rawbuf_append, .arg = &out_str};
		SiftEmitStream *st;
		SiftScopeMeta m_leg = {0},
					m_str = {0};

		rawbuf_init(&out_leg);
		rawbuf_init(&out_mem);
		rawbuf_init(&out_str);
		for (uint32 i = 0; i < n; i++)
		{
			const uint32 src_ord = i % src_meta.hdr.nkeys;
			SiftScopeL2Root rbuf = {0};
			const SiftScopeL2Root *rt = sift_scope_root_at(&src_meta, src_ord, &rbuf);

			rec_of(&src_meta, src_ord, rt, &recs_leg[i]);
			recs_leg[i].root.scope_key = 10000 + (int64) i;
			rec_of(&src_meta, src_ord, rt, &recs_mem[i]);
			recs_mem[i].root.scope_key = 10000 + (int64) i;
			rec_of(&src_meta, src_ord, rt, &recs_str[i]);
			recs_str[i].root.scope_key = 10000 + (int64) i;
		}
		em_leg.hdr = src_meta.hdr;
		em_leg.parts = src_meta.parts;
		em_leg.l0 = src_meta.l0;
		em_leg.l0_entries = src_meta.slices;
		em_leg.l0_nentries = src_meta.hdr.nl0_slices;
		em_leg.dict = src_meta.dict;
		em_leg.dim_desc = src_meta.dim_desc;
		em_leg.ndims_meta = src_meta.ndims_meta;
		em_leg.rollup_def = src_meta.rollup_def;
		em_leg.nrollups_meta = src_meta.nrollups_meta;
		em_leg.entity_month = src_meta.entity_month;
		em_mem = em_str = em_leg;

		sift_emit_object(NULL, &wr_leg, &em_leg, recs_leg, n);

		/* Large pool (in-memory) vs tiny 16 KiB limit (BufFile spills) must match byte-for-byte */
		st = sift_emit_stream_begin(NULL, &wr_mem, &em_mem, 256U * 1024U * 1024U, CurrentMemoryContext);
		for (uint32 i = 0; i < n; i++)
			sift_emit_stream_key(st, &recs_mem[i]);
		sift_emit_stream_finish(st, &em_mem);

		/* Force pool spills with tiny 16 KiB limit to cover BufFile paths */
		st = sift_emit_stream_begin(NULL, &wr_str, &em_str, 16U * 1024U, CurrentMemoryContext);
		for (uint32 i = 0; i < n; i++)
			sift_emit_stream_key(st, &recs_str[i]);
		sift_emit_stream_finish(st, &em_str);

		SIFT_CHECKF(out_mem.len == out_str.len &&
					memcmp(out_mem.data, out_str.data, (size_t) out_mem.len) == 0,
					"byte-for-byte mismatch between in-memory and spilled SiftEmitStream at nkeys=%u (mem=%llu spill=%llu)",
					n, (unsigned long long) out_mem.len, (unsigned long long) out_str.len);

		/* Format 2.3 externalized stream must also match legacy inline sift_emit_object() on every key */
		SIFT_CHECK(sift_scope_meta_open(&m_leg, out_leg.data, out_leg.len));
		SIFT_CHECK(sift_scope_meta_open(&m_str, out_str.data, out_str.len));
		SIFT_CHECK(m_leg.hdr.nkeys == n && m_str.hdr.nkeys == n);
		for (uint32 i = 0; i < n; i++)
		{
			SiftScopeL2Root rl = {0},
							rs = {0};
			const SiftScopeL2Root *pl = sift_scope_root_at(&m_leg, i, &rl);
			const SiftScopeL2Root *ps = sift_scope_root_at(&m_str, i, &rs);
			SiftScopeCubeAcc cl,
							cs;

			SIFT_CHECK(pl->scope_key == ps->scope_key && pl->nmonths == ps->nmonths);
			SIFT_CHECK(sift_scope_key_cube(&m_leg, pl, SIFT_SCOPE_NO_MONTH, &cl));
			SIFT_CHECK(sift_scope_key_cube(&m_str, ps, SIFT_SCOPE_NO_MONTH, &cs));
			SIFT_CHECK(sift_scube_same(&cl, &cs, 0));
			sift_scube_free(&cl);
			sift_scube_free(&cs);
		}

		for (uint32 i = 0; i < n; i++)
		{
			sift_key_rec_free(&recs_leg[i], true);
			sift_key_rec_free(&recs_mem[i], true);
			sift_key_rec_free(&recs_str[i], true);
		}
		pfree(recs_leg);
		pfree(recs_mem);
		pfree(recs_str);
		rawbuf_free(&out_leg);
		rawbuf_free(&out_mem);
		rawbuf_free(&out_str);
	}

	/* Abort path: spill pools mid-stream then abort; verify 0 leaked BufFiles */
	{
		SiftScopeWrite discard_wr = {.append = discard_append};
		SiftEmit	em_ab = {0};
		SiftEmitStream *st;

		em_ab.hdr = src_meta.hdr;
		st = sift_emit_stream_begin(NULL, &discard_wr, &em_ab, 4096U, CurrentMemoryContext);
		for (uint32 i = 0; i < 64; i++)
		{
			const uint32 src_ord = i % src_meta.hdr.nkeys;
			SiftScopeL2Root rbuf = {0};
			const SiftScopeL2Root *rt = sift_scope_root_at(&src_meta, src_ord, &rbuf);
			SiftKeyRec	rec = {0};

			rec_of(&src_meta, src_ord, rt, &rec);
			rec.root.scope_key = 20000 + (int64) i;
			sift_emit_stream_key(st, &rec);
			sift_key_rec_free(&rec, true);
		}
		SIFT_CHECKF(pgshim_buffile_live() > 0, "expected abort test to spill at least one section pool");
		sift_emit_stream_abort(st);
		SIFT_CHECKF(pgshim_buffile_live() == 0, "sift_emit_stream_abort leaked %zu BufFiles", pgshim_buffile_live());
	}

	sift_scope_meta_close(&src_meta);
}

static ScaleMetrics
run_scale(uint32 nkeys, bool run_byte_parity)
{
	MemWorld   *w = world_create(nkeys);
	RawBuf		serial_buf,
				p0_buf,
				p1_buf,
				merged_buf;
	const uint32 formats[] = {0, SIFT_SMETA_L1_MEAS_ONLY};
	ScaleMetrics m = {0};
	char		label[64];

	m.build_end_peak = run_build_measured(w, 0, M_NGRANS, 0, M_BUDGET, &serial_buf, NULL);
	(void) run_build_measured(w, 0, M_NGRANS / 2, 0, M_BUDGET, &p0_buf, NULL);
	(void) run_build_measured(w, M_NGRANS / 2, M_NGRANS, 0, M_BUDGET, &p1_buf, NULL);
	m.merge_peak = run_merge_measured(w, &p0_buf, &p1_buf, &merged_buf);
	rawbuf_free(&p0_buf);
	rawbuf_free(&p1_buf);

	snprintf(label, sizeof(label), "nkeys=%u", nkeys);
	verify_full_parity(&serial_buf, &merged_buf, w->base_mo, label);
	rawbuf_free(&merged_buf);

	for (size_t i = 0; i < lengthof(formats); i++)
	{
		RawBuf tight_buf;
		SiftScopeBuildStats tight = {0};

		m.tight_end_peak[i] = run_build_measured(w, 0, M_NGRANS, formats[i], 64U << 10, &tight_buf, &tight);
		snprintf(label, sizeof(label), "nkeys=%u measure-only L1=%d", nkeys, formats[i] != 0);
		SIFT_CHECKF(tight.runs > 2, "%s: a 64 KiB budget needs a multi-pass merge", label);
		SIFT_CHECKF(tight.l2_spills > 0 && tight.l2_spill_bytes > 0 && tight.evictions > 0,
					"%s: a 64 KiB budget evicts level-2 cubes and open nodes", label);
		verify_full_parity(&serial_buf, &tight_buf, w->base_mo, label);
		rawbuf_free(&tight_buf);
	}
	if (run_byte_parity)
		test_byte_parity_and_abort(&serial_buf);

	rawbuf_free(&serial_buf);
	pgshim_reset();
	world_free(w);
	return m;
}

int
main(void)
{
	ScaleMetrics m32,
				m128;
	double		merge_ratio,
				build_ratio;

	verify_damaged_days();
	verify_float_spill_order();
	pgshim_reset();
	m32 = run_scale(32, true);
	m128 = run_scale(128, false);

	merge_ratio = m32.merge_peak > 0 ? (double) m128.merge_peak / (double) m32.merge_peak : 0.0;
	build_ratio = m32.build_end_peak > 0 ? (double) m128.build_end_peak / (double) m32.build_end_peak : 0.0;

	printf("merge_mem:\n"
		   "  sift_scope_merge:     peak(32)=%zu (%.2f MB)  peak(128)=%zu (%.2f MB)  ratio=%.2fx (limit<=1.50x, abs<32 MB)\n"
		   "  sift_scope_build_end: peak(32)=%zu (%.2f MB)  peak(128)=%zu (%.2f MB)  ratio=%.2fx (limit<=1.50x, abs<32 MB)\n",
		   m32.merge_peak, (double) m32.merge_peak / (1024.0 * 1024.0),
		   m128.merge_peak, (double) m128.merge_peak / (1024.0 * 1024.0), merge_ratio,
		   m32.build_end_peak, (double) m32.build_end_peak / (1024.0 * 1024.0),
		   m128.build_end_peak, (double) m128.build_end_peak / (1024.0 * 1024.0), build_ratio);

	SIFT_CHECKF(m32.merge_peak > 0 && m128.merge_peak <= (size_t) (1.5 * (double) m32.merge_peak),
				"sift_scope_merge peak RAM grew %.2fx across 4x keys (32: %zu B, 128: %zu B, limit <= 1.50x)",
				merge_ratio, m32.merge_peak, m128.merge_peak);
	SIFT_CHECKF(m128.merge_peak < (32U << 20),
				"sift_scope_merge peak RAM at 128 keys = %zu B (>= 32 MB)", m128.merge_peak);

	SIFT_CHECKF(m32.build_end_peak > 0 && m128.build_end_peak <= (size_t) (1.5 * (double) m32.build_end_peak),
				"sift_scope_build_end peak RAM grew %.2fx across 4x keys (32: %zu B, 128: %zu B, limit <= 1.50x)",
				build_ratio, m32.build_end_peak, m128.build_end_peak);
	SIFT_CHECKF(m128.build_end_peak < (32U << 20),
				"sift_scope_build_end peak RAM at 128 keys = %zu B (>= 32 MB)", m128.build_end_peak);

	for (size_t i = 0; i < lengthof(m32.tight_end_peak); i++)
	{
		const size_t small = m32.tight_end_peak[i];
		const size_t large = m128.tight_end_peak[i];
		const double ratio = small > 0 ? (double) large / (double) small : 0.0;

		printf("  Format 2.%zu (64 KiB): peak(32)=%zu B peak(128)=%zu B ratio=%.2fx (limit<=1.50x, abs<32 MiB)\n",
			   i, small, large, ratio);
		SIFT_CHECKF(small > 0 && large > 0 && ratio <= 1.50 && large < (32U << 20),
					"Format 2.%zu: tight build-end peaks %zu and %zu B (%.2fx) exceed the memory limit",
					i, small, large, ratio);
	}

	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles: %zu", pgshim_buffile_live());
	return sift_check_summary();
}
