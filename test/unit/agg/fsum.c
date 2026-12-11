/*
 * test/unit/agg/fsum.c - the sign of a float sum of zeros (agg/fsum.h, the AGGA_SUM_F64_ROW combine of agg/acc.h): numbers that are all -0.0 sum to -0.0 as PostgreSQL's float8pl from the first
 * row gives, a +0.0 or numbers that cancel give +0.0, and a state of no number changes neither. The NaN of a sum is its last NaN with its sign and payload, quiet as float8pl leaves it unless
 * it is the only number, as PostgreSQL's sum then adds nothing (a combine takes the right one), and the sum of both infinities is the NaN the CPU makes of them, as PostgreSQL gives.
 */
#include "postgres.h"

#include "test/common/check.h"

#include "agg/acc.h"

static AggAcc
bins_of(const double *x, int n)
{
	AggAcc		a = {0};

	for (int i = 0; i < n; i++)
	{
		fsum_add(&a, x[i]);
		a.n++;
	}
	return a;
}

static AggAcc
row_of(double x)
{
	AggAcc		a = {.n = 1};

	acc_set_f64(&a, x);
	return a;
}

static double
f8_of_bits(uint64 bits)
{
	double		f;

	memcpy(&f, &bits, sizeof(f));
	return f;
}

static bool
same_bits(double a, double b)
{
	return memcmp(&a, &b, sizeof(a)) == 0;
}

static void
check_bins(const double *x, int n, double want, const char *what)
{
	AggAcc		all = bins_of(x, n),
				left = bins_of(x, n / 2),
				right = bins_of(x + n / 2, n - n / 2),
				none = {0},
				empty_part = fsum_of_double(0.0, 0);

	SIFT_CHECKF(same_bits(fsum_value(&all), want), "%s: %g", what, fsum_value(&all));
	fsum_combine(&left, &right);
	fsum_combine(&left, &none);
	fsum_combine(&left, &empty_part);
	SIFT_CHECKF(same_bits(fsum_value(&left), want), "%s, combined: %g", what, fsum_value(&left));
}

static void
check_rows(double a, double b, double want, const char *what)
{
	AggAcc		d = {0},
				s = row_of(a),
				t = row_of(b),
				none = {0};

	sift_agg_acc_combine(AGGA_SUM_F64_ROW, &d, &s);
	sift_agg_acc_combine(AGGA_SUM_F64_ROW, &d, &none);
	sift_agg_acc_combine(AGGA_SUM_F64_ROW, &d, &t);
	SIFT_CHECKF(same_bits(acc_f64(&d), want), "%s: %g", what, acc_f64(&d));
}

int
main(void)
{
	const double neg[] = {-0.0, -0.0, -0.0},
				mixed[] = {-0.0, 0.0, -0.0},
				cancel[] = {-0.0, 1.5, -1.5, -0.0},
				nan[] = {1.0, NAN, 2.0},
				neg_nan[] = {1.0, -NAN, 2.0},
				both_nan[] = {NAN, 1.0, NAN, -NAN, 2.0},
				payload[] = {NAN, 1.0, f8_of_bits(UINT64CONST(0xfff8000000000456)), 2.0},
				signaling[] = {1.0, f8_of_bits(UINT64CONST(0x7ff0000000000001))},
				lone_signaling[] = {f8_of_bits(UINT64CONST(0x7ff0000000000001))},
				infs[] = {INFINITY, 1.0, -INFINITY};
	const double inf = INFINITY;

	check_bins(neg, lengthof(neg), -0.0, "all -0.0");
	check_bins(mixed, lengthof(mixed), 0.0, "-0.0 and +0.0");
	check_bins(cancel, lengthof(cancel), 0.0, "-0.0 and numbers that cancel");
	check_bins(nan, lengthof(nan), NAN, "a NaN");
	check_bins(neg_nan, lengthof(neg_nan), -NAN, "a negative NaN");
	check_bins(both_nan, lengthof(both_nan), -NAN, "NaNs of both signs");
	check_bins(payload, lengthof(payload), payload[2], "a NaN with a payload");
	check_bins(signaling, lengthof(signaling), f8_of_bits(UINT64CONST(0x7ff8000000000001)), "a signaling NaN");
	check_bins(lone_signaling, lengthof(lone_signaling), lone_signaling[0], "a lone signaling NaN");
	check_bins(infs, lengthof(infs), inf - inf, "both infinities");
	check_rows(-0.0, -0.0, -0.0, "rows: all -0.0");
	check_rows(-0.0, 0.0, 0.0, "rows: -0.0 and +0.0");
	check_rows(1.5, -1.5, 0.0, "rows: numbers that cancel");
	return sift_check_summary();
}
