/*
 * test/unit/agg/fsum.c - the sign of a float sum of zeros (agg/accumulator.h, the AGGA_SUM_F64_ROW combine of agg/accumulator.h): numbers that are all -0.0 sum to -0.0 as PostgreSQL's float8pl from the first
 * row gives, a +0.0 or numbers that cancel give +0.0, and a state of no number changes neither. The NaN of a sum is the one the server's float8pl leaves of the rows in order, quiet unless
 * it is the only number, as PostgreSQL's sum then adds nothing, for each server: an x86-64 or arm64 CPU (which keeps the first of two NaNs, or a signaling one first) with either operand of
 * float8pl first. The sum of both infinities is the NaN the CPU makes of them, as PostgreSQL gives.
 */
#include "postgres.h"

#include "test/common/check.h"

#include "agg/accumulator.h"

static inline AggAcc
fsum_of_double(double sum, int64 count)
{
	AggAcc		a = {.n = count};

	if (count > 0)
		fsum_put(&a, sum);
	return a;
}


static AggAcc
bins_of(const double *x, int n, SiftNanOp op)
{
	AggAcc		a = {0};

	for (int i = 0; i < n; i++)
	{
		fsum_add(&a, x[i], op);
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

static uint64
bits_of(double f)
{
	uint64		bits;

	memcpy(&bits, &f, sizeof(bits));
	return bits;
}

static bool
same_bits(double a, double b)
{
	return memcmp(&a, &b, sizeof(a)) == 0;
}

/* the sum of x by op, as is for sum and quiet for the running sum of avg, which starts from +0.0 */
static double
sum_by(const AggAcc *a, SiftNanOp op)
{
	return op == SIFT_NAN_PL8 ? fsum_value(a) : sift_f8_quiet(fsum_value(a));
}

static void
check_bins_by(const double *x, int n, SiftNanOp op, double want, const char *what)
{
	AggAcc		all = bins_of(x, n, op),
				left = bins_of(x, n / 2, op),
				right = bins_of(x + n / 2, n - n / 2, op),
				none = {0},
				empty_part = fsum_of_double(0.0, 0);

	SIFT_CHECKF(same_bits(sum_by(&all, op), want), "%s: %g", what, sum_by(&all, op));
	fsum_combine(&left, &right, op);
	fsum_combine(&left, &none, op);
	fsum_combine(&left, &empty_part, op);
	SIFT_CHECKF(same_bits(sum_by(&left, op), want), "%s, combined: %g", what, sum_by(&left, op));
}

static void
check_bins(const double *x, int n, double want, const char *what)
{
	check_bins_by(x, n, SIFT_NAN_PL8, want, what);
}

static void
check_rows(double a, double b, double want, const char *what)
{
	AggAcc		d = {0},
				s = row_of(a),
				t = row_of(b),
				none = {0};

	sift_agg_acc_combine(AGGA_SUM_F64_ROW, SIFT_NAN_PL8, &d, &s);
	sift_agg_acc_combine(AGGA_SUM_F64_ROW, SIFT_NAN_PL8, &d, &none);
	sift_agg_acc_combine(AGGA_SUM_F64_ROW, SIFT_NAN_PL8, &d, &t);
	SIFT_CHECKF(same_bits(acc_f64(&d), want), "%s: %g", what, acc_f64(&d));
}

/* A server's float8pl: an arm64 CPU keeps a signaling NaN before a quiet one, then (as x86-64 always does) its first operand, which the server's compiler took from prev or next */
typedef struct Server
{
	bool		arm;
	bool		next_first;
	const char *name;
} Server;

static double
quiet(double x)
{
	return isnan(x) ? f8_of_bits(bits_of(x) | UINT64CONST(0x0008000000000000)) : x;
}

static double
server_pl(const Server *sv, double prev, double next)
{
	const double a = sv->next_first ? next : prev,
				b = sv->next_first ? prev : next;
	const bool	a_sig = isnan(a) && !(bits_of(a) & UINT64CONST(0x0008000000000000)),
				b_sig = isnan(b) && !(bits_of(b) & UINT64CONST(0x0008000000000000));

	if (!isnan(a) && !isnan(b))
		return a + b;
	return quiet(!isnan(a) ? b : !isnan(b) ? a : sv->arm && !a_sig && b_sig ? b : a);
}

/* what sift_nan_init reads of float8pl from such a server */
static uint8
server_rule(const Server *sv)
{
	uint8		rule = 0;

	for (int k = 0; k < 4; k++)
	{
		const double prev = f8_of_bits(k & 2 ? UINT64CONST(0x7ff0000000000001) : UINT64CONST(0x7ff8000000000001)),
					next = f8_of_bits(k & 1 ? UINT64CONST(0x7ff0000000000002) : UINT64CONST(0x7ff8000000000002));

		if (same_bits(server_pl(sv, prev, next), quiet(next)))
			rule |= 1 << k;
	}
	return rule;
}

/* ... and of float8_accum, whose running sum is never a signaling NaN: the rule of a quiet prev */
static uint8
server_accum_rule(const Server *sv)
{
	const uint8 rule = server_rule(sv) & 3;

	return rule | rule << 2;
}

/* PostgreSQL's sum on that server: the first row, then float8pl of the sum and each row */
static double
server_sum(const Server *sv, const double *x, int n)
{
	double		sum = x[0];

	for (int i = 1; i < n; i++)
		sum = server_pl(sv, sum, x[i]);
	return sum;
}

/* the running sum of avg on that server: float8_accum adds each row to +0.0 */
static double
server_avg_sum(const Server *sv, const double *x, int n)
{
	double		sum = 0.0;

	for (int i = 0; i < n; i++)
		sum = server_pl(sv, sum, x[i]);
	return sum;
}

static void
check_nans(const Server *sv, const double *x, int n, const char *what)
{
	char		name[128];

	sift_nan_next[SIFT_NAN_PL8] = server_rule(sv);
	sift_nan_next[SIFT_NAN_ACC8] = server_accum_rule(sv);
	snprintf(name, sizeof(name), "%s (%s)", what, sv->name);
	check_bins(x, n, server_sum(sv, x, n), name);
	snprintf(name, sizeof(name), "%s, avg (%s)", what, sv->name);
	check_bins_by(x, n, SIFT_NAN_ACC8, server_avg_sum(sv, x, n), name);
}

int
main(void)
{
	const double neg[] = {-0.0, -0.0, -0.0},
				mixed[] = {-0.0, 0.0, -0.0},
				cancel[] = {-0.0, 1.5, -1.5, -0.0},
				snan = f8_of_bits(UINT64CONST(0x7ff0000000000001)),
				nsnan = f8_of_bits(UINT64CONST(0xfff0000000000007)),
				payload = f8_of_bits(UINT64CONST(0xfff8000000000456)),
				nan[] = {1.0, NAN, 2.0},
				neg_nan[] = {1.0, -NAN, 2.0},
				both_nan[] = {NAN, 1.0, NAN, -NAN, 2.0},
				payloads[] = {NAN, 1.0, payload, 2.0},
				signaling[] = {1.0, snan},
				lone_signaling[] = {snan},
				quiet_then_signaling[] = {NAN, nsnan},
				signaling_then_quiet[] = {snan, -NAN},
				two_signaling[] = {snan, nsnan},
				infs[] = {INFINITY, 1.0, -INFINITY};
	const Server servers[] = {{false, true, "x86-64, next first"}, {false, false, "x86-64, prev first"}, {true, false, "arm64, prev first"}, {true, true, "arm64, next first"}};
	const double inf = INFINITY;

	check_bins(neg, lengthof(neg), -0.0, "all -0.0");
	check_bins(mixed, lengthof(mixed), 0.0, "-0.0 and +0.0");
	check_bins(cancel, lengthof(cancel), 0.0, "-0.0 and numbers that cancel");
	for (int s = 0; s < lengthof(servers); s++)
	{
		check_nans(&servers[s], nan, lengthof(nan), "a NaN");
		check_nans(&servers[s], neg_nan, lengthof(neg_nan), "a negative NaN");
		check_nans(&servers[s], both_nan, lengthof(both_nan), "NaNs of both signs");
		check_nans(&servers[s], payloads, lengthof(payloads), "a NaN with a payload");
		check_nans(&servers[s], signaling, lengthof(signaling), "a signaling NaN");
		check_nans(&servers[s], lone_signaling, lengthof(lone_signaling), "a lone signaling NaN");
		check_nans(&servers[s], quiet_then_signaling, lengthof(quiet_then_signaling), "a quiet NaN, then a signaling one");
		check_nans(&servers[s], signaling_then_quiet, lengthof(signaling_then_quiet), "a signaling NaN, then a quiet one");
		check_nans(&servers[s], two_signaling, lengthof(two_signaling), "two signaling NaNs");
	}
	check_bins(infs, lengthof(infs), inf - inf, "both infinities");
	check_rows(-0.0, -0.0, -0.0, "rows: all -0.0");
	check_rows(-0.0, 0.0, 0.0, "rows: -0.0 and +0.0");
	check_rows(1.5, -1.5, 0.0, "rows: numbers that cancel");
	return sift_check_summary();
}
