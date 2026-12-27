/*
 * col/f2/preagg_buckets.c - col/f2/preagg/decl.c and v2.h: the option buckets and the five bins of an element cube. The parser takes 'leaf: [c0, c1]; ...' and refuses what is not that,
 * the bins are disjoint and cover every value (a NaN above c1), and a comparison of PostgreSQL with a cut takes the value that stands for a bin (sift_pag_bin_rep_*) as it takes every
 * value of the bin, which is what lets a cell answer count(*) FILTER (WHERE value >= c1) one bin at a time.
 */
#include "postgres.h"

#include <math.h>

#include "col/col.h"
#include "col/f2/preagg/v2.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

static inline int
sift_pag_bin_f8(const double *cut, double v)
{
	if (isnan(v) || v > cut[1])
		return 4;
	if (v == cut[1])
		return 3;
	if (v > cut[0])
		return 2;
	if (v == cut[0])
		return 1;
	return 0;
}

static inline int
sift_pag_bin_i64(const double *cut, int64 v)
{
	const int64 c0 = (int64) cut[0],
				c1 = (int64) cut[1];

	if (v > c1)
		return 4;
	if (v == c1)
		return 3;
	if (v > c0)
		return 2;
	if (v == c0)
		return 1;
	return 0;
}

static inline double
sift_pag_bin_rep_f8(const double *cut, int b)
{
	if (b == 0)
		return -INFINITY;
	if (b == 1)
		return cut[0];
	if (b == 2)
		return sift_pag_bin_mid(cut);
	if (b == 3)
		return cut[1];
	return INFINITY;
}

static inline int64
sift_pag_bin_rep_i64(const double *cut, int b)
{
	const int64 c0 = (int64) cut[0],
				c1 = (int64) cut[1];

	if (b == 0)
		return c0 - 1;
	if (b == 1)
		return c0;
	if (b == 2)
		return c0 + 1;
	if (b == 3)
		return c1;
	return c1 + 1;
}


static const SiftColDef defs[] = {
	{.id = 0,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.path = "",.name = "id"},
	{.id = 1,.parent = -1,.kind = SIFT_COLK_GROUP,.store = SIFT_COLS_INT,.path = "metrics.*"},
	{.id = 2,.parent = 1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_STR,.path = "metrics.*#key"},
	{.id = 3,.parent = 1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_F8,.path = "metrics.*"},
	{.id = 4,.parent = -1,.kind = SIFT_COLK_GROUP,.store = SIFT_COLS_INT,.path = "items[]"},
	{.id = 5,.parent = 4,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.path = "items[].qty"},
	{.id = 6,.parent = 4,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_STR,.path = "items[].kind"},
	{.id = 7,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.scale = 2,.path = "",.name = "price"},
};
static const SiftColSchema schema = {.ncols = lengthof(defs),.cols = (SiftColDef *) defs};

static const char *
parse(const char *opt, bool strict, SiftPreaggDecl *decl)
{
	*decl = (SiftPreaggDecl) {0};
	return sift_preagg_buckets_parse(opt, &schema, strict, decl);
}

static bool
err_has(const char *err, const char *sub)
{
	return err != NULL && strstr(err, sub) != NULL;
}

static void
test_parse(void)
{
	SiftPreaggDecl d;

	SIFT_CHECK(parse("", true, &d) == NULL && d.nbuckets == 0 && !sift_preagg_decl_any(&d));
	SIFT_CHECK(parse(" metrics.* : [ 6.0 , 8 ] ; items[].qty: [-2, 5];", true, &d) == NULL);
	SIFT_CHECK(d.nbuckets == 2 && d.bleaf[0] == 3 && d.bcut[0][0] == 6.0 && d.bcut[0][1] == 8.0 && sift_preagg_decl_any(&d));
	SIFT_CHECK(d.bleaf[1] == 5 && d.bcut[1][0] == -2 && d.bcut[1][1] == 5);
	SIFT_CHECK(parse("\"metrics.*\": [1e-3, 2.5e2]", true, &d) == NULL && d.nbuckets == 1 && d.bcut[0][0] == 1e-3);
	SIFT_CHECK(parse("id: [1, 2]", true, &d) == NULL && d.nbuckets == 1 && d.bleaf[0] == 0 && d.bcut[0][0] == 1 && d.bcut[0][1] == 2);
	SIFT_CHECK(parse("nothing.*: [1, 2]", false, &d) == NULL && d.nbuckets == 0);
	SIFT_CHECK(sift_preagg_buckets_parse("anything[].x: [1, 2]", NULL, true, &d) == NULL);
	SIFT_CHECK(err_has(parse("nothing.*: [1, 2]", true, &d), "is not a leaf"));
	SIFT_CHECK(err_has(parse("items[]: [1, 2]", true, &d), "is not a leaf"));
	SIFT_CHECK(err_has(parse("items[].kind: [1, 2]", true, &d), "is not a number"));
	SIFT_CHECK(err_has(parse("price: [1, 2]", true, &d), "scaled numeric"));
	SIFT_CHECK(err_has(parse("items[].qty: [1.5, 2]", true, &d), "must be integers"));
	SIFT_CHECK(err_has(parse("metrics.*: [8, 6]", true, &d), "below the second"));
	SIFT_CHECK(err_has(parse("metrics.*: [6, 6]", true, &d), "below the second"));
	SIFT_CHECK(err_has(parse("metrics.*: [6, inf]", true, &d), "finite numbers"));
	SIFT_CHECK(err_has(parse("metrics.*: [nan, 8]", true, &d), "finite numbers"));
	SIFT_CHECK(err_has(parse("metrics.*: [6, 8", true, &d), "finite numbers"));
	SIFT_CHECK(err_has(parse("metrics.* [6, 8]", true, &d), "expected :"));
	SIFT_CHECK(err_has(parse(": [6, 8]", true, &d), "name is missing"));
	SIFT_CHECK(err_has(parse("metrics.*: [6, 8] items[].qty: [1, 2]", true, &d), "expected ;"));
	SIFT_CHECK(err_has(parse("metrics.*: [6, 8]; metrics.*: [1, 2]", true, &d), "named twice"));
	{
		SiftPreaggCubeDesc cd = {.bin_meas = 1};

		d = (SiftPreaggDecl) {0};
		SIFT_CHECK(!sift_preagg_cube_declared(&d, &cd));
		d.nbuckets = 1;
		SIFT_CHECK(sift_preagg_cube_declared(&d, &cd));
	}
}

/* The comparison of PostgreSQL's float8: a NaN above every number and equal to a NaN */
static int
pg_cmp(double a, double b)
{
	if (isnan(a))
		return isnan(b) ? 0 : 1;
	if (isnan(b))
		return -1;
	return a < b ? -1 : a > b;
}

/* op 0..5: <, <=, =, <>, >, >= */
static bool
pred(int op, int cmp)
{
	return op == 0	 ? cmp < 0
		   : op == 1 ? cmp <= 0
		   : op == 2 ? cmp == 0
		   : op == 3 ? cmp != 0
		   : op == 4 ? cmp > 0
					 : cmp >= 0;
}

/* Every comparison with a cut takes v as the value of its bin */
static void
check_f8(const double *cut, double v)
{
	const int	b = sift_pag_bin_f8(cut, v);
	const double rep = sift_pag_bin_rep_f8(cut, b);

	SIFT_CHECKF(sift_pag_bin_f8(cut, rep) == b, "the value of bin %d is in bin %d", b, sift_pag_bin_f8(cut, rep));
	for (int k = 0; k < 2; k++)
		for (int op = 0; op < 6; op++)
			SIFT_CHECKF(pred(op, pg_cmp(v, cut[k])) == pred(op, pg_cmp(rep, cut[k])), "value %g bin %d op %d cut %g", v, b, op, cut[k]);
}

static void
check_i64(const double *cut, int64 v)
{
	const int	b = sift_pag_bin_i64(cut, v);
	const int64 rep = sift_pag_bin_rep_i64(cut, b);

	for (int k = 0; k < 2; k++)
	{
		const int64 c = (int64) cut[k];

		for (int op = 0; op < 6; op++)
			SIFT_CHECKF(pred(op, (v > c) - (v < c)) == pred(op, (rep > c) - (rep < c)), "value " INT64_FORMAT " bin %d op %d", v, b, op);
	}
}

static void
test_bins(void)
{
	const double cut[2] = {6.0, 8.0};
	const double zero[2] = {-0.5, 0.0};
	const double edges[] = {-INFINITY, -1e308, 5.999999999, 6.0, 6.000000001, 7.0, 7.999999, 8.0, 8.0000001, 1e308, INFINITY, NAN, -0.0, 0.0};
	const double icut[2] = {2, 5};
	uint64		state = 0x9E3779B97F4A7C15;

	SIFT_CHECK(sift_pag_bin_f8(cut, 5.0) == 0 && sift_pag_bin_f8(cut, 6.0) == 1 && sift_pag_bin_f8(cut, 7.0) == 2);
	SIFT_CHECK(sift_pag_bin_f8(cut, 8.0) == 3 && sift_pag_bin_f8(cut, 9.0) == 4 && sift_pag_bin_f8(cut, NAN) == 4 && sift_pag_bin_f8(cut, INFINITY) == 4);
	SIFT_CHECK(sift_pag_bin_f8(cut, -INFINITY) == 0 && sift_pag_bin_f8(zero, -0.0) == 3 && sift_pag_bin_f8(zero, 0.0) == 3);
	SIFT_CHECK(sift_pag_bin_i64(icut, 1) == 0 && sift_pag_bin_i64(icut, 2) == 1 && sift_pag_bin_i64(icut, 3) == 2 && sift_pag_bin_i64(icut, 5) == 3 && sift_pag_bin_i64(icut, 6) == 4);
	for (int i = 0; i < lengthof(edges); i++)
	{
		check_f8(cut, edges[i]);
		check_f8(zero, edges[i]);
	}
	for (int i = 0; i < 200000; i++)
	{
		state = state * 6364136223846793005ULL + 1442695040888963407ULL;
		check_f8(cut, (double) (int64) (state >> 40) / 65536.0);
		check_i64(icut, (int64) (state >> 59) - 8);
	}
}

static void
test_cell_layout(void)
{
	uint8		buf[4096];

	for (int nm = 0; nm <= 3; nm++)
		for (int bm = 0; bm <= nm; bm++)
			for (int pf = 0; pf <= 1; pf++)
				for (int nd = 0; nd <= 2; nd++)
				{
					SiftPreaggCubeDesc cd = {0};
					SiftPreaggGroupHdr *g = (SiftPreaggGroupHdr *) buf;
					size_t		csz,
								end_prev;

					cd.nmeasures = (uint8) nm;
					cd.bin_meas = (uint8) bm;
					cd.ndistinct = (uint8) nd;
					cd.flags = pf ? (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT) : SIFT_PCUBE_ELEMENTS;
					csz = sift_pag_cell_size(&cd);
					SIFT_CHECK(csz % 8 == 0 && csz <= sizeof(buf));
					SIFT_CHECK(sift_pag_cell_ndist(&cd) == (uint32) nd * (bm != 0 ? (SIFT_PAG_NBINS + 1) : 1));
					memset(buf, 0, csz);
					end_prev = sizeof(SiftPreaggGroupHdr) + (size_t) nm * sizeof(SiftPreaggMeasure);
					if (bm != 0)
					{
						SIFT_CHECK((size_t) ((uint8 *) sift_pag_bins(&cd, g) - buf) == end_prev);
						end_prev += sizeof(SiftPreaggBins);
					}
					if (pf)
					{
						SIFT_CHECK((size_t) ((uint8 *) sift_pag_fact_count(&cd, g) - buf) == end_prev);
						SIFT_CHECK(sift_pag_fact_size(&cd) == sizeof(uint64) + (size_t) nm * sizeof(SiftPreaggMeasure) + (bm != 0 ? sizeof(SiftPreaggBins) : 0));
						if (nm > 0)
							SIFT_CHECK((size_t) ((uint8 *) sift_pag_fact_meas(&cd, g, 0) - buf) == end_prev + sizeof(uint64));
						if (bm != 0)
							SIFT_CHECK((size_t) ((uint8 *) sift_pag_fact_bins(&cd, g) - buf) == end_prev + sizeof(uint64) + (size_t) nm * sizeof(SiftPreaggMeasure));
						end_prev += sift_pag_fact_size(&cd);
					}
					if (nd > 0)
					{
						SIFT_CHECK((size_t) ((uint8 *) sift_pag_dist(&cd, g, 0) - buf) == end_prev);
						if (bm != 0)
							SIFT_CHECK((size_t) ((uint8 *) sift_pag_bin_dist(&cd, g, nd - 1, SIFT_PAG_NBINS) - buf) + sizeof(SiftPreaggDistRef) == csz);
						else
							SIFT_CHECK((size_t) ((uint8 *) sift_pag_dist(&cd, g, nd - 1) - buf) + sizeof(SiftPreaggDistRef) == csz);
					}
					else
						SIFT_CHECK(end_prev == csz);
				}
}

int
main(void)
{
	pgshim_keep();
	test_parse();
	test_bins();
	test_cell_layout();
	puts("test_preagg_buckets: ok");
	return 0;
}
