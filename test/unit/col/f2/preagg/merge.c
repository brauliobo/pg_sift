#include "postgres.h"

#include <float.h>

#include "col/f2/part/format.h"
#include "col/f2/preagg/ffi.h"
#include "col/hll.h"
#include "col/col.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "host_pg/ffi_pg.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static inline void
sift_preagg_extend_f8(SiftPreaggMeasure *a, double min, double max, uint32 nmin, uint32 nmax)
{
	const bool first = !(a->flags & SIFT_PM_HAS_NONNAN),
				nan = (a->flags & SIFT_PM_HAS_NAN) != 0,
				same_min = sift_preagg_f8_same(min, a->u.f.min_f),
				same_max = sift_preagg_f8_same(max, a->u.f.max_f),
				new_min = first || (!same_min && sift_f8_takes(min, a->u.f.min_f, true)),
				new_max = first || (!same_max && sift_f8_takes(max, a->u.f.max_f, false));

	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, nmin, new_min, same_min);
	if (!nan)
		sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, nmax, new_max, same_max);
	if (new_min)
		a->u.f.min_f = min;
	if (new_max && !nan)
		a->u.f.max_f = max;
	a->flags |= SIFT_PM_HAS_NONNAN;
}

static inline void
sift_preagg_merge_sum_f8(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
{
	if (src->flags & SIFT_PM_HAS_NAN)
	{
		const bool	nan = (dst->flags & SIFT_PM_HAS_NAN) != 0;

		dst->u.f.sum_lo = nan ? sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(dst), sift_pm_nan_sum(src)) : sift_pm_nan_sum(src);
		dst->u.f.max_f = nan ? sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(dst), sift_pm_nan_avg(src)) : sift_pm_nan_avg(src);
		dst->u.f.sum_hi = sift_pm_nan(src);
		dst->flags |= SIFT_PM_HAS_NAN;
	}
	else if (dst->flags & SIFT_PM_HAS_NAN)
		return;
	else if (src->flags & SIFT_PM_SUM_OVERFLOW)
	{
		if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
		{
			dst->u.f.sum_hi = src->u.f.sum_hi;
			dst->u.f.sum_lo = src->u.f.sum_lo;
		}
		else if (signbit(dst->u.f.sum_hi) != signbit(src->u.f.sum_hi))
			dst->u.f.sum_lo = NAN;
	}
	else if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
	{
		sift_preagg_add_finite(dst, src->u.f.sum_hi);
		sift_preagg_add_finite(dst, src->u.f.sum_lo);
	}
}

static inline bool
sift_calendar_date_timestamp(int64 day, int64 *ts)
{
	if (day == INT32_MIN || day == INT32_MAX)
		*ts = day == INT32_MIN ? INT64_MIN : INT64_MAX;
	else if (day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY)
		return false;
	else
		*ts = day * SIFT_DATEBIN_DAY;
	return true;
}

static inline bool
sift_calendar_trunc(int64 ts, int64 stride, int64 *out)
{
	if (!sift_ts_finite(ts))
		*out = ts;
	else if (stride > 0)
		*out = sift_pag_floor_div(ts, stride) * stride;
	else
	{
		const int64 day = sift_pag_floor_div(ts, SIFT_DATEBIN_DAY);
		int64 first;

		if (stride == SIFT_DATEBIN_WEEK)
			first = sift_pag_floor_div(day + 5, 7) * 7 - 5;
		else
		{
			const int months = stride == SIFT_DATEBIN_YEAR ? 12 : stride == SIFT_DATEBIN_QUARTER ? 3 : 1;
			const int month = sift_pag_floor_div(sift_pag_date_month((int32) day), months) * months;

			first = sift_pag_month_first_day(month);
		}
		*out = first * SIFT_DATEBIN_DAY;
	}
	return !sift_ts_finite(*out) || (*out >= SIFT_TS_MIN_VALID && *out < SIFT_TS_END_VALID);
}


static inline void
sift_preagg_add_f8(SiftPreaggMeasure *a, double v, bool sum, bool float4)
{
	const bool	neg_zero = v == 0 && signbit(v) && (a->count_nonnull == 0 || (a->flags & SIFT_PM_SUM_NEG_ZERO));

	if (isnan(v) && (a->flags & SIFT_PM_HAS_NAN))
	{
		a->u.f.sum_lo = sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(a), v);
		a->u.f.max_f = sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(a), v);
	}
	else if (isnan(v))
		a->u.f.sum_lo = a->u.f.max_f = v;
	a->flags = neg_zero ? a->flags | SIFT_PM_SUM_NEG_ZERO : a->flags & ~SIFT_PM_SUM_NEG_ZERO;
	a->count_nonnull++;
	a->flags |= SIFT_PM_IS_FLOAT;
	if (!isfinite(v) || (v == 0 && signbit(v)))
		a->special++;
	if (isnan(v))
	{
		a->u.f.sum_hi = v;
		a->flags |= SIFT_PM_HAS_NAN;
		return;
	}
	if (isinf(v))
		a->flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
	else if (sum)
		sift_preagg_add_finite(a, v);
	sift_preagg_extend_f8(a, v, v, 1, 1);
}

static inline bool
sift_preagg_measure_merge(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
{
	if (dst->count_nonnull == 0)
	{
		*dst = *src;
		return true;
	}
	if (src->count_nonnull == 0)
		return true;
	if ((dst->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) != (src->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) ||
		((dst->flags & SIFT_PM_IS_NUM64) && dst->scale != src->scale) ||
		PG_UINT64_MAX - dst->count_nonnull < src->count_nonnull)
		return false;
	if (dst->flags & SIFT_PM_IS_FLOAT)
	{
		if (PG_UINT32_MAX - dst->special < src->special)
			return false;
		dst->special += src->special;
		sift_preagg_merge_sum_f8(dst, src, float4);
		if (src->flags & SIFT_PM_HAS_NONNAN)
			sift_preagg_extend_f8(dst, src->u.f.min_f, src->u.f.max_f,
								 sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN), sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX));
	}
	else
	{
		const uint64 lo = (uint64) dst->u.i.sum_lo + (uint64) src->u.i.sum_lo;
		const int64 hi = (int64) ((uint64) dst->u.i.sum_hi + (uint64) src->u.i.sum_hi + (lo < (uint64) dst->u.i.sum_lo));

		if ((dst->u.i.sum_hi < 0) == (src->u.i.sum_hi < 0) && (hi < 0) != (dst->u.i.sum_hi < 0))
			return false;
		dst->u.i.sum_hi = hi;
		dst->u.i.sum_lo = (int64) lo;
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MIN, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN),
									   src->u.i.min_i < dst->u.i.min_i, src->u.i.min_i == dst->u.i.min_i);
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MAX, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX),
									   src->u.i.max_i > dst->u.i.max_i, src->u.i.max_i == dst->u.i.max_i);
		dst->u.i.min_i = Min(dst->u.i.min_i, src->u.i.min_i);
		dst->u.i.max_i = Max(dst->u.i.max_i, src->u.i.max_i);
	}
	dst->count_nonnull += src->count_nonnull;
	dst->flags = ((dst->flags | (src->flags & ~SIFT_PM_EXTREMA_MASK)) & ~SIFT_PM_SUM_NEG_ZERO) | (dst->flags & src->flags & SIFT_PM_SUM_NEG_ZERO);
	return true;
}

static inline bool
sift_preagg_trunc_value(SiftPreaggDimKind kind, int64 raw, int64 *out)
{
	return (kind < SIFT_PDIM_DATE_DAY || sift_calendar_date_timestamp(raw, &raw)) &&
		sift_calendar_trunc(raw, sift_preagg_trunc_stride(kind), out);
}


typedef struct MergeIoCtx
{
	Relation	rel;
	const SiftPreaggGran *gran;
} MergeIoCtx;

extern SiftStatus sift_rs_preagg_merge_groups_new(const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches,
												  bool has_lookup, void **out, SiftErrBuf *err);
extern void sift_rs_preagg_merge_groups_free(void *groups);
extern SiftStatus sift_rs_preagg_merge_granule(void *groups, const uint8 *cells, uint32 ncells,
											   const void *md, const void *remap, const void *remap_arg,
											   SiftStatus (*sketch_read) (void *, uint32, uint32, const uint8 **, SiftErrBuf *),
											   SiftStatus (*dist_read) (void *, const SiftPreaggDistRef *, const uint8 **, bool *, SiftErrBuf *),
											   void (*free_cb) (void *), void *io_ctx,
											   uint32 *ngroups_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_host_preagg_sketch_read_try(void *ctx, uint32 off, uint32 len, const uint8 **out, SiftErrBuf *err);
extern SiftStatus sift_preagg_dist_read_try(void *ctx, const SiftPreaggDistRef *dref, const uint8 **out, bool *need_free, SiftErrBuf *err);
extern void sift_preagg_pfree_cb(void *p);

#define merge_sketch_read_try sift_host_preagg_sketch_read_try

static uint32 section_reads;

typedef struct FixturePart
{
	SiftPart part;
	SiftSecDirEntry section;
	const char *bytes;
} FixturePart;

static void
fixture_bind(FixturePart *fp, const char *bytes, uint64 len)
{
	fp->bytes = bytes;
	fp->section = (SiftSecDirEntry) {
		.tag = SEC_PREAGG,
		.flags = SIFT_SEC_FLAG_INLINE | SIFT_SEC_FLAG_NO_CRC,
		.off = 0,
		.len = len,
	};
	fp->part.hdr.nsec = 1;
	fp->part.secdir = &fp->section;
	fp->part.inline_payload = (char *) bytes;
	fp->part.inline_len = len;
}

static void
fixture_bind_out(FixturePart *fp, const char *bytes, const uint64 *len)
{
	fixture_bind(fp, bytes, *len);
}

static void
make_part(FixturePart *part, bool reverse)
{
	SiftPreaggPlan plan = {.ncols = 4,.ncubes = 1};
	SiftDictEnc dict = {.n = 2};
	const SiftDictEnc *dicts[] = {&dict, NULL, NULL, NULL};
	const uint32 dim[] = {reverse, reverse, !reverse, reverse};
	const int64 integers[] = {4, -3, 7, 2};
	const int64 distinct[] = {1, 1, 2, 3};
	const double values[] = {1.0e16, 1.0, 100.0, -1.0e16};
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_STR,.dcode = dim},
		{.kind = SIFT_CELL_INT,.i = integers},
		{.kind = SIFT_CELL_F8,.f = values},
		{.kind = SIFT_CELL_INT,.i = distinct}
	};
	SiftPreaggBuild *b;
	uint64 len;

	plan.cube[0] = (SiftPreaggCubeDesc) {
		.ndims = 1,.nmeasures = 2,.ndistinct = 1,.max_groups_per_gran = 2,
		.dim_kind = {SIFT_PDIM_DICT32},.meas_kind = {SIFT_PMEAS_INT64, SIFT_PMEAS_F8},
		.meas_leaf = {1, 2},.dist_leaf = {3},.bin_meas = 2,.bin_cut = {0.5, 2.0}
	};
	b = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols, 4, dicts, 16384));
	fixture_bind_out(part, sift_preagg_v2_finish(b, &len), &len);
	part->part.hdr.ngranules = 1;
	part->part.hdr.ncols = 4;
}

static uint32
remap(const void *arg, uint16 leaf, uint32 code)
{
	SIFT_CHECK(leaf == 0 && code < 2);
	return 1 - code;
}

static const SiftPreaggGroupHdr *
find_group(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, int64 key)
{
	for (uint32 i = 0; i < gran->ncells; i++)
	{
		const SiftPreaggGroupHdr *g = sift_pag_group(cd, gran->cells, i);

		if (g->keys[0] == key)
			return g;
	}
	pgshim_unreached("find_group");
}

static void
check_gran(const SiftPreaggPart *pp, uint32 g, uint32 copies)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[0];
	SiftPreaggGran gran;
	const SiftPreaggGroupHdr *group;
	const SiftPreaggMeasure *i, *f;
	const SiftPreaggBins *bins;
	const SiftPreaggDistRef *ref;
	uint8 *bytes;
	int64 decoded[2];
	uint32 mult[2];

	sift_preagg_gran_read(NULL, pp, 0, g, &gran);
	SIFT_CHECK(gran.ncells == 2);
	group = find_group(cd, &gran, 0);
	i = sift_pag_measure(cd, group, 0);
	f = sift_pag_measure(cd, group, 1);
	bins = sift_pag_bins(cd, group);
	SIFT_CHECK(group->row_count == copies * 3);
	SIFT_CHECK(i->u.i.sum_lo == copies * 3 && i->u.i.min_i == -3 && i->u.i.max_i == 4);
	SIFT_CHECK(f->u.f.sum_hi + f->u.f.sum_lo == copies && f->count_nonnull == copies * 3);
	SIFT_CHECK(bins->n[0] == copies && bins->n[2] == copies && bins->n[4] == copies);
	ref = sift_pag_bin_dist(cd, group, 0, 2);
	bytes = sift_preagg_gran_dist_read(NULL, &gran, ref);
	SIFT_CHECK(sift_preagg_distinct_unpack(ref, bytes, decoded, mult, lengthof(decoded)) == 1 &&
			   decoded[0] == 1 && mult[0] == copies);
	SIFT_CHECK(find_group(cd, &gran, 1)->row_count == copies);
}

static void
check_fact_rollup(void)
{
	const uint32 offsets[] = {0, 2, 5};
	const int64 lengths[] = {2, 3},
				keys[] = {0, 0, 0, 1, 1};
	const double scores[] = {3, 5, 8, 10, 12};
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_LIST,.eoff = offsets,.i = lengths},
		{.kind = SIFT_CELL_INT,.group1 = 1,.i = keys},
		{.kind = SIFT_CELL_F8,.group1 = 1,.f = scores}
	};
	SiftPreaggPlan plan = {.ncols = 3,.ncubes = 1};
	FixturePart src = {.part.hdr = {.ncols = 3,.ngranules = 1}},
				dst = {.part.hdr = {.ncols = 3,.ngranules = 1}};
	SiftPreaggBuild *build;
	SiftPreaggPart *pp;
	SiftPreaggMergePart parts[2];
	SiftPreaggGran gran;
	const SiftPreaggGroupHdr *g;
	const SiftPreaggMeasure *m;
	const SiftPreaggBins *bins;
	uint64 len;

	plan.cube[0] = (SiftPreaggCubeDesc) {
		.ndims = 1,.dim_leaf = {1},.dim_kind = {SIFT_PDIM_INT64},
		.nmeasures = 1,.meas_leaf = {2},.meas_kind = {SIFT_PMEAS_F8},
		.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
		.max_groups_per_gran = 2,.bin_meas = 1,.bin_cut = {5, 10}
	};
	build = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(build, 0, cols, 2, NULL, 4096));
	fixture_bind_out(&src, sift_preagg_v2_finish(build, &len), &len);
	parts[0] = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &src.part)};
	parts[1] = parts[0];
	fixture_bind_out(&dst, sift_preagg_merge_parts(parts, 2, SIFT_PREAGG_GLOBAL, NULL, &len), &len);
	SIFT_CHECK(dst.bytes != NULL);
	pp = sift_preagg_part_open(NULL, &dst.part);
	sift_preagg_gran_read(NULL, pp, 0, 0, &gran);
	g = find_group(&pp->cube[0], &gran, 0);
	SIFT_CHECK(g->row_count == 6 && *sift_pag_fact_count(&pp->cube[0], g) == 4);
	m = sift_pag_fact_meas(&pp->cube[0], g, 0);
	SIFT_CHECK(m->count_nonnull == 4 && m->u.f.sum_hi + m->u.f.sum_lo == 24);
	bins = sift_pag_fact_bins(&pp->cube[0], g);
	SIFT_CHECK(bins->n[0] == 2 && bins->n[2] == 2);
}

static void
check_overflow(void)
{
	SiftPreaggMeasure finite = {.flags = SIFT_PM_IS_FLOAT};
	SiftPreaggMeasure overflow = {.flags = SIFT_PM_IS_FLOAT};
	SiftPreaggMeasure positive = {.count_nonnull = 1,.u.i = {.sum_hi = PG_INT64_MAX,.sum_lo = -1}};
	SiftPreaggMeasure negative = {.count_nonnull = 1,.u.i = {.sum_hi = PG_INT64_MIN}};
	const SiftPreaggMeasure one = {.count_nonnull = 1,.u.i = {.sum_lo = 1}};
	const SiftPreaggMeasure neg_one = {.count_nonnull = 1,.u.i = {.sum_hi = -1,.sum_lo = -1}};
	const SiftPreaggMeasure neg_over = {.count_nonnull = 2,.flags = SIFT_PM_IS_FLOAT | SIFT_PM_SUM_OVERFLOW,.u.f.sum_hi = -DBL_MAX};

	SIFT_CHECK(!sift_preagg_measure_merge(&positive, &one, false));
	SIFT_CHECK(!sift_preagg_measure_merge(&negative, &neg_one, false));
	SIFT_CHECK(sift_preagg_measure_merge(&positive, &neg_one, false) && positive.u.i.sum_hi == PG_INT64_MAX && positive.u.i.sum_lo == -2);
	SIFT_CHECK(sift_preagg_measure_merge(&negative, &one, false) && negative.u.i.sum_hi == PG_INT64_MIN && negative.u.i.sum_lo == 1);
	sift_preagg_add_f8(&finite, 15, true, false);
	sift_preagg_add_f8(&overflow, DBL_MAX, true, false);
	sift_preagg_add_f8(&overflow, DBL_MAX, true, false);
	SIFT_CHECK(sift_preagg_measure_merge(&finite, &overflow, false));
	SIFT_CHECK(finite.count_nonnull == 3 && (finite.flags & SIFT_PM_SUM_OVERFLOW) != 0);
	SIFT_CHECK(!isfinite(finite.u.f.sum_hi) || !isfinite(finite.u.f.sum_lo));
	SIFT_CHECK(finite.u.f.min_f == 15 && finite.u.f.max_f == DBL_MAX);
	SIFT_CHECK(sift_preagg_measure_merge(&overflow, &neg_over, false));
	SIFT_CHECK(overflow.u.f.sum_hi > 0 && isnan(overflow.u.f.sum_lo));
}

static void
check_sketch_rollups(void)
{
	enum { NROWS = 1024, NPARTS = 2 };
	const SiftPreaggGranularity modes[] = {SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_GLOBAL};
	SiftPreaggPlan plan = {.ncols = 3,.ncubes = 1};
	FixturePart src[NPARTS] = {0};
	SiftPreaggMergePart parts[NPARTS];
	int64		keys[NROWS], values[NROWS];
	double		scores[NROWS];
	bool		isnull[NROWS];
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_INT,.i = keys},
		{.kind = SIFT_CELL_INT,.i = values,.isnull = isnull},
		{.kind = SIFT_CELL_F8,.f = scores,.isnull = isnull}
	};

	plan.cube[0] = (SiftPreaggCubeDesc) {.ndims = 1,.dim_kind = {SIFT_PDIM_INT64},.nsketches = 2,.max_groups_per_gran = 3};
	plan.sketches[0][0] = (SiftPreaggSketchSpec) {.leaf = 1,.kind = SIFT_PSK_HLL64};
	plan.sketches[0][1] = (SiftPreaggSketchSpec) {.leaf = 2,.kind = SIFT_PSK_KLL,.k = 200};
	for (int p = 0; p < NPARTS; p++)
	{
		SiftPreaggBuild *b = sift_preagg_v2_begin(&plan, 1, NULL);

		for (int r = 0; r < NROWS; r++)
		{
			keys[r] = r < 2 ? 2 : r % 2;
			values[r] = r / 2 + p * 256 + keys[r] * 10000;
			scores[r] = r / 2 + p * 512 + keys[r] * 10000;
			isnull[r] = keys[r] == 2;
		}
		uint64		slen = 0;

		SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols, NROWS, NULL, 262144));
		fixture_bind_out(&src[p], sift_preagg_v2_finish(b, &slen), &slen);
		src[p].part.hdr.ncols = 3;
		src[p].part.hdr.ngranules = 1;
		parts[p] = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &src[p].part)};
		SIFT_CHECK(parts[p].part->hdr.version == SIFT_PREAGG_SKETCH_VERSION);
	}
	for (int m = 0; m < lengthof(modes); m++)
	{
		const uint32 ng = modes[m] == SIFT_PREAGG_GRANULE ? NPARTS : 1;
		FixturePart dst = {.part.hdr = {.ncols = 3,.ngranules = ng}};
		SiftPreaggPart *pp;
		uint64		dlen = 0;

		fixture_bind_out(&dst, sift_preagg_merge_parts(parts, NPARTS, modes[m], NULL, &dlen), &dlen);
		SIFT_CHECK(dst.bytes != NULL);
		pp = sift_preagg_part_open(NULL, &dst.part);
		SIFT_CHECK(pp->cube[0].nsketches == 2 && pp->sketches[0][1].k == 200);
		for (uint32 g = 0; g < ng; g++)
		{
			SiftPreaggGran gran;

			sift_preagg_gran_read(NULL, pp, 0, g, &gran);
			SIFT_CHECK(gran.ncells == 3);
			for (int group = 0; group < 3; group++)
			{
				const SiftPreaggGroupHdr *cell = sift_pag_group(&pp->cube[0], gran.cells, group);
				const SiftPreaggSketchRef *href = sift_pag_sketch(&pp->cube[0], cell, 0);
				const SiftPreaggSketchRef *kref = sift_pag_sketch(&pp->cube[0], cell, 1);
				const uint8 *hblob = sift_preagg_dist_span_read(NULL, pp, href->off, href->len);
				const uint8 *kblob = sift_preagg_dist_span_read(NULL, pp, kref->off, kref->len);
				const int	n = (NROWS / 2 - 1) * NPARTS / ng;
				const double lo = 1 + g * 512 + group * 10000;
				const double hi = lo + n - 1 + (ng == 1);
				const double q[] = {0.0, 0.25, 0.5, 0.9, 1.0};
				SiftHll		direct;
				SiftKll		merged;
				StringInfoData canonical;
				double		ranks[lengthof(q)];

				SIFT_CHECK(cell->keys[0] == group);
				if (group == 2)
				{
					SIFT_CHECK(href->len == 0 && kref->len == 0);
					continue;
				}
				initStringInfo(&canonical);
				sift_hll_init(&direct, CurrentMemoryContext);
				for (uint32 p = g; p < g + NPARTS / ng; p++)
					for (int r = 1; r < NROWS / 2; r++)
						sift_hll_add(&direct, sift_hll_hash_i64(r + p * 256 + group * 10000));
				SIFT_CHECK(sift_hll_encode(&direct, &canonical));
				SIFT_CHECK(href->len == canonical.len && memcmp(hblob, canonical.data, href->len) == 0);
				SIFT_CHECK(sift_kll_decode(&merged, kblob, kref->len, CurrentMemoryContext));
				SIFT_CHECK(sift_kll_weight(&merged) == n && merged.n == n);
				SIFT_CHECK(sift_kll_quantiles(&merged, q, lengthof(q), ranks));
				SIFT_CHECK(ranks[0] == lo && ranks[4] == hi);
				for (int i = 1; i < 4; i++)
					SIFT_CHECK(fabs((ranks[i] - lo) / n - q[i]) <= 0.02);
				sift_kll_free(&merged);
			}
		}
	}
}

static void
check_distinct_overflow(void)
{
	SiftPreaggPlan plan = {.ncols = 4,.ncubes = 1};
	FixturePart src = {.part.hdr = {.ncols = 4,.ngranules = 3}};
	SiftPreaggBuild *b;
	SiftPreaggMergePart part;
	int64		values[66], exact[66], keys[66];
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_INT,.i = keys},
		{.kind = SIFT_CELL_INT,.i = values},
		{.kind = SIFT_CELL_INT,.i = exact},
		{.kind = SIFT_CELL_INT,.i = exact}
	};
	FixturePart dst = {.part.hdr = {.ncols = 4,.ngranules = 1}};
	SiftPreaggPart *pp;
	SiftPreaggGran gran;

	plan.cube[0] = (SiftPreaggCubeDesc) {
		.ndims = 1,.dim_kind = {SIFT_PDIM_INT64},.ndistinct = 2,.dist_leaf = {1, 2},
		.nmeasures = 1,.meas_leaf = {3},.meas_kind = {SIFT_PMEAS_INT64},.bin_meas = 1,.bin_cut = {1, 2},
		.max_groups_per_gran = 2
	};
	b = sift_preagg_v2_begin(&plan, 3, NULL);
	for (int g = 0; g < 3; g++)
	{
		for (int r = 0; r < 66; r++)
		{
			keys[r] = g == 0 ? 0 : 1;
			values[r] = r + 33 * (g == 2);
			exact[r] = g != 0;
		}
		SIFT_CHECK(sift_preagg_v2_add_granule(b, g, cols, g == 0 ? 66 : 33, NULL, 65536));
	}
	{
		uint64		slen = 0,
					dlen = 0;

		fixture_bind_out(&src, sift_preagg_v2_finish(b, &slen), &slen);
		part = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &src.part)};
		fixture_bind_out(&dst, sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GLOBAL, NULL, &dlen), &dlen);
		SIFT_CHECK(dst.bytes != NULL);
	}
	pp = sift_preagg_part_open(NULL, &dst.part);
	sift_preagg_gran_read(NULL, pp, 0, 0, &gran);
	for (int i = 0; i < 2; i++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[0];
		const SiftPreaggGroupHdr *row = sift_pag_group(cd, gran.cells, i);
		const SiftPreaggMeasure *m = sift_pag_measure(cd, row, 0);

		SIFT_CHECK(row->keys[0] == i && row->row_count == 66 && row->flags & SIFT_PGRP_DIST_OVERFLOW);
		SIFT_CHECK(m->count_nonnull == 66 && m->u.i.sum_lo == 66 * i);
		SIFT_CHECK(sift_pag_bins(cd, row)->n[i] == 66);
		SIFT_CHECK(sift_pag_bin_dist(cd, row, 0, i)->mode == SIFT_PDIST_OVERFLOW);
		SIFT_CHECK(sift_pag_bin_dist(cd, row, 1, i)->mode == SIFT_PDIST_INLINE_I64 ||
				   sift_pag_bin_dist(cd, row, 1, i)->mode == SIFT_PDIST_I64_DELTA_C ||
				   sift_pag_bin_dist(cd, row, 1, i)->mode == SIFT_PDIST_I64_COUNTED);
	}
}

static void
check_merge_shape(void)
{
	const SiftPreaggGranularity rollups[] = {SIFT_PREAGG_GLOBAL, SIFT_PREAGG_PART};
	SiftPreaggCubeDesc cube = {.ndims = 1,.dim_kind = {SIFT_PDIM_DICT32},.dim_leaf = {SIFT_DERIVED_LEAF(0)}};
	SiftPreaggGroupHdr rows[] = {
		{.row_count = 3,.dim_null_mask = 1,.keys = {8}},
		{.row_count = 2,.keys = {1}},
		{.row_count = 7,.keys = {0}},
		{.row_count = 5,.dim_null_mask = 1,.keys = {9}}
	};
	uint32		dir[] = {0, 2, 2, 4}, *first[] = {dir};
	SiftPartBuf cells = {.data = (char *) rows,.len = sizeof(rows)}, data = {0};
	FixturePart src = {.part.hdr = {.ncols = 1,.ngranules = 3}};
	FixturePart dst = {.part.hdr = {.ncols = 1,.ngranules = 3}};
	SiftDictEnc dict = {.n = 2};
	const SiftDictEnc *d[] = {&dict};
	const SiftPreaggMergeDicts dicts = {.base = d,.ncols = 1,.derived = d,.nderived = 1};
	SiftPreaggMergePart part;
	SiftPreaggPart *pp;
	SiftPreaggGran gran;
	uint64		len;

	{
		uint64		slen = 0,
					dlen = 0;

		fixture_bind_out(&src, sift_preagg_v2_assemble(1, &cube, NULL, 3, 0, first, &cells, &data, &slen), &slen);
		part = (SiftPreaggMergePart) {.part = sift_preagg_part_open_embedded(NULL, &src.part, SEC_PREAGG, 0, src.section.len, 1)};
		SIFT_CHECK(sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GRANULE, &(SiftPreaggMergeDicts) {.base = d,.ncols = 1}, &len) == NULL);
		fixture_bind_out(&dst, sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GRANULE, &dicts, &dlen), &dlen);
		SIFT_CHECK(dst.bytes != NULL);
	}
	pp = sift_preagg_part_open_embedded(NULL, &dst.part, SEC_PREAGG, 0, dst.section.len, 1);
	for (uint32 g = 0; g < 3; g++)
	{
		sift_preagg_gran_read(NULL, pp, 0, g, &gran);
		SIFT_CHECK(gran.ncells == (g == 1 ? 0 : 2));
		if (g != 1)
		{
			const SiftPreaggGroupHdr *row = sift_pag_group(&pp->cube[0], gran.cells, 0);
			const SiftPreaggGroupHdr *nullrow = sift_pag_group(&pp->cube[0], gran.cells, 1);

			SIFT_CHECK(row->dim_null_mask == 0 && row->keys[0] == (g == 0 ? 1 : 0));
			SIFT_CHECK(nullrow->dim_null_mask == 1 && nullrow->keys[0] == 0);
		}
	}
	part.cube = 1;
	SIFT_CHECK(sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GRANULE, &dicts, &len) == NULL);
	part.cube = -1;
	SIFT_CHECK(sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GRANULE, &dicts, &len) == NULL);
	part.cube = 0;
	dst.part.hdr.ngranules = 1;
	for (int i = 0; i < lengthof(rollups); i++)
	{
		uint64		dlen = 0;

		fixture_bind_out(&dst, sift_preagg_merge_parts(&part, 1, rollups[i], &dicts, &dlen), &dlen);
		SIFT_CHECK(dst.bytes != NULL);
		pp = sift_preagg_part_open_embedded(NULL, &dst.part, SEC_PREAGG, 0, dst.section.len, 1);
		sift_preagg_gran_read(NULL, pp, 0, 0, &gran);
		SIFT_CHECK(gran.ncells == 0);
	}
	{
		uint32		dir_full[] = {0, 2, 4}, *first_full[] = {dir_full};
		FixturePart src_full = {.part.hdr = {.ncols = 1,.ngranules = 2}};
		uint64		slen = 0;

		fixture_bind_out(&src_full, sift_preagg_v2_assemble(1, &cube, NULL, 2, 0, first_full, &cells, &data, &slen), &slen);
		part = (SiftPreaggMergePart) {.part = sift_preagg_part_open_embedded(NULL, &src_full.part, SEC_PREAGG, 0, src_full.section.len, 1)};
		for (int i = 0; i < lengthof(rollups); i++)
		{
			uint64		dlen = 0;

			fixture_bind_out(&dst, sift_preagg_merge_parts(&part, 1, rollups[i], &dicts, &dlen), &dlen);
			SIFT_CHECK(dst.bytes != NULL);
			pp = sift_preagg_part_open_embedded(NULL, &dst.part, SEC_PREAGG, 0, dst.section.len, 1);
			sift_preagg_gran_read(NULL, pp, 0, 0, &gran);
			SIFT_CHECK(gran.ncells == 3);
			SIFT_CHECK(sift_pag_group(&pp->cube[0], gran.cells, 0)->keys[0] == 0);
			SIFT_CHECK(sift_pag_group(&pp->cube[0], gran.cells, 1)->keys[0] == 1);
			SIFT_CHECK(sift_pag_group(&pp->cube[0], gran.cells, 2)->row_count == 8);
		}
	}
}

static void
check_bad_distinct_length(void)
{
	const SiftPreaggCubeDesc cube = {.ndistinct = 1};
	struct
	{
		SiftPreaggGroupHdr head;
		SiftPreaggDistRef ref;
	} row = {.head = {.row_count = 1},.ref = {.mode = SIFT_PDIST_U32_LIST,.len = 3}};
	const uint8 bytes[] = {0, 0, 0, 0};
	uint32		dir[] = {0, 1}, *first[] = {dir};
	const SiftPartBuf cells = {.data = (char *) &row,.len = sizeof(row)},
				data = {.data = (char *) bytes,.len = sizeof(bytes)};
	FixturePart src = {.part.hdr = {.ncols = 1,.ngranules = 1}};
	SiftPreaggMergePart part;
	FixturePart dst = {.part.hdr = {.ncols = 1,.ngranules = 1}};
	SiftDictEnc dict = {.n = 1};
	const SiftDictEnc *d[] = {&dict};
	const SiftPreaggMergeDicts dicts = {.base = d,.ncols = 1};
	SiftPreaggGran gran;
	uint64		len;

	{
		uint64		slen = 0,
					dlen = 0;

		fixture_bind_out(&src, sift_preagg_v2_assemble(1, &cube, NULL, 1, 0, first, &cells, &data, &slen), &slen);
		part = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &src.part)};
		SIFT_CHECK(sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GLOBAL, &dicts, &len) == NULL);
		row.ref.len = sizeof(bytes);
		dict.n = SIFT_PAG_DIST_BM_BITS + 1;
		fixture_bind_out(&src, sift_preagg_v2_assemble(1, &cube, NULL, 1, 0, first, &cells, &data, &slen), &slen);
		part.part = sift_preagg_part_open(NULL, &src.part);
		fixture_bind_out(&dst, sift_preagg_merge_parts(&part, 1, SIFT_PREAGG_GLOBAL, &dicts, &dlen), &dlen);
		SIFT_CHECK(dst.bytes != NULL);
	}
	sift_preagg_gran_read(NULL, sift_preagg_part_open(NULL, &dst.part), 0, 0, &gran);
	SIFT_CHECK(sift_pag_group(&cube, gran.cells, 0)->row_count == 1);
	SIFT_CHECK(sift_pag_dist(&cube, sift_pag_group(&cube, gran.cells, 0), 0)->mode == SIFT_PDIST_OVERFLOW);
}

static void
check_merge_memory(void)
{
	const SiftDictEnc dict = {.n = SIFT_PAG_DIST_BM_BITS};
	const SiftDictEnc *dicts[] = {&dict};
	const SiftPreaggMergeDicts md = {.base = dicts,.ncols = 1};
	const SiftPreaggSketchSpec spec = {.kind = SIFT_PSK_HLL64};

	for (int sketch = 0; sketch <= 1; sketch++)
	{
		const SiftPreaggCubeDesc cube = {.ndistinct = 1 - sketch,.nsketches = sketch};
		char		bytes[1 + SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8 + 1] = {0};
		FixturePart src = {0};
		const SiftPreaggPart pp = {.part = &src.part,.hdr.dist_off = 1,.sec_tag = SEC_PREAGG,.sec_len = sizeof(bytes)};

		fixture_bind(&src, bytes, sizeof(bytes));
		union
		{
			SiftPreaggSketchRef sketch;
			SiftPreaggDistRef dist;
		} ref = {0};
		struct
		{
			SiftPreaggGroupHdr hdr;
			uint8		ref[sizeof(ref)];
		} row = {.hdr.row_count = 1};
		SiftPreaggGran gran = {.ncells = 1,.cells = &row,.pp = &pp};
		MergeIoCtx	io = {.rel = NULL,.gran = &gran};
		void	   *groups = NULL;
		uint32		ngroups = 0;
		bool		ok = false;

		SIFT_RS_CALL(NULL, sift_rs_preagg_merge_groups_new(&cube, &spec, false, &groups, &_sift_eb));
		SIFT_RS_CALL(NULL, sift_rs_preagg_merge_granule(groups, (const uint8 *) gran.cells, gran.ncells,
														&md, NULL, NULL, merge_sketch_read_try, sift_preagg_dist_read_try,
														sift_preagg_pfree_cb, &io, &ngroups, &ok, &_sift_eb));
		SIFT_CHECK(ok);
		if (sketch)
		{
			SiftHll hll;
			StringInfoData wire;

			sift_hll_init(&hll, CurrentMemoryContext);
			initStringInfo(&wire);
			sift_hll_add(&hll, sift_hll_hash_i64(1));
			SIFT_CHECK(sift_hll_encode(&hll, &wire));
			memcpy(bytes + 1, wire.data, wire.len);
			ref.sketch.len = sizeof(bytes) - 1;
			memcpy(row.ref, &ref.sketch, sizeof(ref.sketch));
			section_reads = 0;
			SIFT_RS_CALL(NULL, sift_rs_preagg_merge_granule(groups, (const uint8 *) gran.cells, gran.ncells,
															&md, NULL, NULL, merge_sketch_read_try, sift_preagg_dist_read_try,
															sift_preagg_pfree_cb, &io, &ngroups, &ok, &_sift_eb));
			SIFT_CHECK(!ok);
			SIFT_CHECKF(section_reads == 0, "oversized HLL is refused before reading its bytes");
			ref.sketch.len = wire.len;
			memcpy(row.ref, &ref.sketch, sizeof(ref.sketch));
		}
		else
		{
			ref.dist = (SiftPreaggDistRef) {.mode = SIFT_PDIST_U32_LIST,.len = sizeof(uint32)};
			memcpy(row.ref, &ref.dist, sizeof(ref.dist));
		}

		SIFT_RS_CALL(NULL, sift_rs_preagg_merge_granule(groups, (const uint8 *) gran.cells, gran.ncells,
														&md, NULL, NULL, merge_sketch_read_try, sift_preagg_dist_read_try,
														sift_preagg_pfree_cb, &io, &ngroups, &ok, &_sift_eb));
		SIFT_CHECK(ok);
		sift_rs_preagg_merge_groups_free(groups);
		pgshim_reset();
	}
}

static void
check_selected_month(void)
{
	const int64 times[] = {-SIFT_PAG_DAY_US, -1, 0, SIFT_PAG_DAY_US};
	const int64 amounts[] = {40, 3, 2, 80};
	const bool  selected[] = {false, true, true, false};
	const SiftColIn cols[] = {{.kind = SIFT_CELL_INT,.i = times}, {.kind = SIFT_CELL_INT,.i = amounts}};
	const SiftPreaggPlan plan = {.ncols = 2,.ncubes = 1,
		.cube = {{.ndims = 1,.nmeasures = 1,.dim_kind = {SIFT_PDIM_TS_MONTH},
			.meas_leaf = {1},.meas_kind = {SIFT_PMEAS_INT64},.max_groups_per_gran = 2}}};
	FixturePart part = {.part.hdr = {.ncols = 2,.ngranules = 1}};
	SiftPreaggBuild *build = sift_preagg_v2_begin(&plan, 1, NULL);
	SiftPreaggPart *stored;
	SiftPreaggGran gran;
	const SiftPreaggGroupHdr *december;
	const SiftPreaggGroupHdr *january;

	{
		uint64		slen = 0;

		SIFT_CHECK(sift_preagg_v2_add_selected(build, 0, cols, lengthof(times), NULL, selected, 16384));
		fixture_bind_out(&part, sift_preagg_v2_finish(build, &slen), &slen);
	}
	stored = sift_preagg_part_open(NULL, &part.part);
	sift_preagg_gran_read(NULL, stored, 0, 0, &gran);
	SIFT_CHECK(gran.ncells == 2);
	december = find_group(&stored->cube[0], &gran, -31 * SIFT_PAG_DAY_US);
	january = find_group(&stored->cube[0], &gran, 0);
	SIFT_CHECK(december->row_count == 1 && sift_pag_measure(&stored->cube[0], december, 0)->u.i.sum_lo == 3);
	SIFT_CHECK(january->row_count == 1 && sift_pag_measure(&stored->cube[0], january, 0)->u.i.sum_lo == 2);
	pgshim_reset();
}

static void
check_dictionary_union(void)
{
	char first[] = "ab";
	char second[] = "bcdd";
	uint32 first_offsets[] = {0, 0, 1, 2};
	uint32 second_offsets[] = {0, 1, 2, 4};
	const SiftPartDict a = {.n = 3,.bytes = first,.off = first_offsets};
	const SiftPartDict b = {.n = 3,.bytes = second,.off = second_offsets};
	const SiftPartDict empty = {0};
	const SiftPartDict *sources[] = {&b, &empty, &a};
	const uint32 codes[] = {2, 3, 4, 0, 1, 2};
	const char *strings[] = {"", "a", "b", "c", "dd"};
	SiftDictEnc *dict;

	SIFT_CHECK(sift_preagg_merge_dictionary(sources + 1, 1, &dict) && dict == NULL);
	SIFT_CHECK(sift_preagg_merge_dictionary(sources, lengthof(sources), &dict));
	SIFT_CHECK(dict != NULL && dict->n == lengthof(strings) && dict->nrows == lengthof(codes));
	for (int i = 0; i < lengthof(strings); i++)
		SIFT_CHECK(dict->len[i] == strlen(strings[i]) && memcmp(dict->p[i], strings[i], dict->len[i]) == 0);
	SIFT_CHECK(memcmp(dict->row_codes, codes, sizeof(codes)) == 0);
	pgshim_reset();
}

static void
check_truncation(void)
{
	const int64 day = SIFT_PAG_DAY_US;
	const struct
	{
		SiftPreaggDimKind kind;
		int64 raw;
		int64 want;
	} cases[] = {
		{SIFT_PDIM_TS_MINUTE, -1, -SIFT_DATEBIN_MINUTE},
		{SIFT_PDIM_TS_HOUR, -1, -SIFT_DATEBIN_HOUR},
		{SIFT_PDIM_TS_DAY, -1, -day},
		{SIFT_PDIM_TS_WEEK, 0, -5 * day},
		{SIFT_PDIM_TS_WEEK, 2 * day, 2 * day},
		{SIFT_PDIM_TS_MONTH, -1, -31 * day},
		{SIFT_PDIM_TS_QUARTER, -1, -92 * day},
		{SIFT_PDIM_TS_YEAR, -1, -365 * day},
		{SIFT_PDIM_DATE_HOUR, -1, -day},
		{SIFT_PDIM_DATE_MONTH, -1, -31 * day},
		{SIFT_PDIM_DATE_YEAR, PG_INT32_MAX, PG_INT64_MAX},
		{SIFT_PDIM_DATE_WEEK, PG_INT32_MIN, PG_INT64_MIN}
	};
	int64 out;

	for (int i = 0; i < lengthof(cases); i++)
		SIFT_CHECK(sift_preagg_trunc_value(cases[i].kind, cases[i].raw, &out) && out == cases[i].want);
	SIFT_CHECK(!sift_preagg_trunc_value(SIFT_PDIM_DATE_MONTH, PG_INT32_MAX - 1, &out));
}

static void
check_append_rollup(const SiftPreaggMergePart *parts, const SiftPreaggMergeDicts *dicts)
{
	FixturePart prior = {.part.hdr = {.ncols = 4,.ngranules = 1}};
	FixturePart merged = {.part.hdr = {.ncols = 4,.ngranules = 1}};
	SiftPreaggMergePart inputs[2];

	{
		uint64		plen = 0,
					mlen = 0;

		fixture_bind_out(&prior, sift_preagg_merge_parts(parts, 2, SIFT_PREAGG_GLOBAL, dicts, &plen), &plen);
		SIFT_CHECK(prior.bytes != NULL);
		inputs[0] = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &prior.part)};
		inputs[1] = parts[1];
		fixture_bind_out(&merged, sift_preagg_merge_parts(inputs, 2, SIFT_PREAGG_GLOBAL, dicts, &mlen), &mlen);
		SIFT_CHECK(merged.bytes != NULL);
		check_gran(sift_preagg_part_open(NULL, &merged.part), 0, 3);
	}
}

int
main(void)
{
	FixturePart src[2] = {0};
	SiftDictEnc dict = {.n = 2};
	const SiftDictEnc *dicts[] = {&dict, NULL, NULL, NULL};
	SiftPreaggMergePart input[2] = {0};
	const SiftPreaggGranularity modes[] = {SIFT_PREAGG_PART, SIFT_PREAGG_GRANULE, SIFT_PREAGG_GLOBAL};

	pgshim_keep();
	check_dictionary_union();
	check_merge_memory();
	check_overflow();
	check_fact_rollup();
	check_sketch_rollups();
	check_truncation();
	check_distinct_overflow();
	check_merge_shape();
	check_bad_distinct_length();
	check_selected_month();
	for (int i = 0; i < 2; i++)
	{
		make_part(&src[i], i == 1);
		input[i].part = sift_preagg_part_open(NULL, &src[i].part);
	}
	input[1].remap = remap;
	check_append_rollup(input, &(SiftPreaggMergeDicts) {.base = dicts,.ncols = lengthof(dicts)});
	for (int i = 0; i < lengthof(modes); i++)
	{
		const uint32 ng = modes[i] == SIFT_PREAGG_GRANULE ? 2 : 1;
		FixturePart dst = {.part.hdr = {.ncols = 4,.ngranules = ng}};
		uint64 len;

		section_reads = 0;
		for (int p = 0; p < 2; p++)
			input[p].part = sift_preagg_part_open(NULL, &src[p].part);
		fixture_bind_out(&dst, sift_preagg_merge_parts(input, 2, modes[i], &(SiftPreaggMergeDicts) {.base = dicts,.ncols = lengthof(dicts)}, &len), &len);
		SIFT_CHECK(dst.bytes != NULL && len > 0);
		for (uint32 g = 0; g < ng; g++)
			check_gran(sift_preagg_part_open(NULL, &dst.part), g, 2 / ng);
	}
	pgshim_reset();
	return sift_check_summary();
}
