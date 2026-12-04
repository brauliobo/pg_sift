/*
 * tests/parity.c - T16: the expression machine of the device against the answers PostgreSQL gives, not against the oracle (which mirrors the shader): a numeric of scale s
 * cast to float8, EXTRACT and date_trunc of BC and infinite dates, a float8 divided by an infinity, and -0.0 tying +0.0 in a top N. A top N whose LIMIT is every row
 * reads back the value each row computes, as its sort key.
 */
#include <math.h>

#include "agg_case.h"

enum
{
	ROWS = 8
};

static const ChunkSpec int_spec = {.policy = "for", .enc = SIFT_VK_ENC_INT_FOR, .nulls = NULLS_AUTO};
static const ChunkSpec num_spec = {.policy = "for", .enc = SIFT_VK_ENC_NUM64, .nulls = NULLS_AUTO};
static const ChunkSpec dbl_spec = {.policy = "auto", .enc = SIFT_VK_ENC_FLOAT_RAW, .nulls = NULLS_AUTO};

/* one granule of one column holding vals */
static void
one_column(TData *d, const int64_t *vals, uint32_t n, const ChunkSpec *sp)
{
	td_init(d, 1, 1, n);
	for (uint32_t r = 0; r < n; r++)
	{
		d->g[0].col[0].v[r] = vals[r];
		d->g[0].col[0].ok[r] = 1;
	}
	CHECK(build_chunk(&d->g[0], 0, sp, 1), "T16 chunk: %s", sp->why ? sp->why : "");
	td_publish(d);
}

/* the program (its result in register 1) over every row, as a top N of all of them: the key and validity of each row; the status of the run */
static SiftVkStatus
row_values(SiftVk *vk, const TData *d, Case *c, bool is_float, int64_t *key, bool *valid, SiftVkResult *res)
{
	SiftVkStatus st;

	c->j.mode = SIFT_VK_TOPN;
	c->j.sort_reg = 1;
	c->j.sort_float = is_float;
	c->j.topn_nulls = true;
	c->j.topn_k = d->g[0].nrows;
	c->j.ops = c->p.w;
	c->j.nops = c->p.n;
	st = sift_vk_run(vk, &c->j, NULL, res);
	for (uint32_t i = 0; st == SIFT_VK_OK && i < res->ncand; i++)
	{
		uint32_t	row = (uint32_t) res->cand[2 * i + 1];

		key[row] = res->cand[2 * i];
		valid[row] = !((res->cand[2 * i + 1] >> 62) & 1);
	}
	return st;
}

static void
expect_rows(const char *what, SiftVk *vk, const TData *d, Case *c, bool is_float, const int64_t *want, const bool *want_valid)
{
	int64_t		key[ROWS] = {0};
	bool		valid[ROWS] = {0};
	SiftVkResult res;
	SiftVkStatus st = row_values(vk, d, c, is_float, key, valid, &res);
	int			before = failures;

	CHECK(st == SIFT_VK_OK, "T16 %s: status %d (%s), error %u", what, st, sift_vk_error(vk), res.has_err ? res.err_code : 0);
	for (uint32_t r = 0; st == SIFT_VK_OK && r < d->g[0].nrows; r++)
		CHECK(valid[r] == want_valid[r] && (!valid[r] || key[r] == want[r]), "T16 %s: row %u gives %lld (valid %d), PostgreSQL %lld (valid %d)", what, r,
			  (long long) key[r], valid[r], (long long) want[r], want_valid[r]);
	printf("   %-48s %s\n", what, failures == before ? "ok" : "DIFFERS");
}

/* the program fails on row with the error PostgreSQL raises */
static void
expect_error(const char *what, SiftVk *vk, const TData *d, Case *c, bool is_float, uint32_t code, uint32_t row)
{
	int64_t		key[ROWS];
	bool		valid[ROWS];
	SiftVkResult res;
	SiftVkStatus st = row_values(vk, d, c, is_float, key, valid, &res);
	bool		ok = st == SIFT_VK_PROG_ERROR && res.has_err && res.err_code == code && res.err_row == row;

	CHECK(ok, "T16 %s: status %d, error %u row %u, PostgreSQL: error %u on row %u", what, st, res.has_err ? res.err_code : 0, res.err_row, code, row);
	printf("   %-48s %s\n", what, ok ? "ok" : "DIFFERS");
}

static void
numeric_to_float(SiftVk *vk)
{
	static const int64_t vals[] = {1234, -5, 0, 999999, 1};
	static const struct
	{
		const char *what;
		int32_t		scale;
		double		pg[5];
	}			cases[] = {
		{"numeric(10,2)::float8", 2, {12.34, -0.05, 0, 9999.99, 0.01}},
		{"numeric(38,20)::float8", 20, {1.234e-17, -5e-20, 0, 9.99999e-15, 1e-20}},
	};
	static const bool all[] = {1, 1, 1, 1, 1};
	TData		d;

	one_column(&d, vals, 5, &num_spec);
	for (size_t k = 0; k < sizeof(cases) / sizeof(cases[0]); k++)
	{
		int64_t		want[5];
		Case		c;

		for (int i = 0; i < 5; i++)
			want[i] = f8_sort_key(cases[k].pg[i]);
		case_init(&c, &d, SIFT_VK_TOPN);
		P_COL(&c.p, 0, 0, SIFT_VK_T_NUM);
		p_op(&c.p, SIFT_VK_OP_CAST, SIFT_VK_T_NUM, SIFT_VK_T_F64, 0, 1, 0, 0, 0, 0, 0, cases[k].scale, 0);
		expect_rows(cases[k].what, vk, &d, &c, true, want, all);
	}
	td_free(&d);
}

static void
calendar(SiftVk *vk)
{
	/* 0001-01-01 BC, 0002-12-31 BC, 0001-01-01 AD, 2000-01-01, infinity, -infinity */
	static const int64_t days[] = {-730485, -730486, -730119, 0, INT32_MAX, INT32_MIN};
	static const struct
	{
		const char *what;
		uint32_t	op;
		int32_t		aux;
		int64_t		pg[6];
		bool		valid[6];
	}			cases[] = {
		{"EXTRACT(year FROM date)", SIFT_VK_OP_EXTRACT, 0, {-1, -2, 1, 2000, INT64_MAX, INT64_MIN}, {1, 1, 1, 1, 1, 1}},
		{"EXTRACT(month FROM date)", SIFT_VK_OP_EXTRACT, 2, {1, 12, 1, 1, 0, 0}, {1, 1, 1, 1, 0, 0}},
		{"EXTRACT(epoch FROM date)", SIFT_VK_OP_EXTRACT, 9, {-62167219200, -62167305600, -62135596800, 946684800, INT64_MAX, INT64_MIN}, {1, 1, 1, 1, 1, 1}},
		{"date_trunc('year', date)", SIFT_VK_OP_DATE_TRUNC, 7, {-730485 * 86400000000LL, -730850 * 86400000000LL, -730119 * 86400000000LL, 0, INT64_MAX, INT64_MIN},
		 {1, 1, 1, 1, 1, 1}},
		{"date_trunc('day', date)", SIFT_VK_OP_DATE_TRUNC, 3, {-730485 * 86400000000LL, -730486 * 86400000000LL, -730119 * 86400000000LL, 0, INT64_MAX, INT64_MIN},
		 {1, 1, 1, 1, 1, 1}},
		{"date_trunc('hour', date)", SIFT_VK_OP_DATE_TRUNC, 2, {-730485 * 86400000000LL, -730486 * 86400000000LL, -730119 * 86400000000LL, 0, INT64_MAX, INT64_MIN},
		 {1, 1, 1, 1, 1, 1}},
	};
	TData		d;

	one_column(&d, days, 6, &int_spec);
	for (size_t k = 0; k < sizeof(cases) / sizeof(cases[0]); k++)
	{
		Case		c;

		case_init(&c, &d, SIFT_VK_TOPN);
		P_COL(&c.p, 0, 0, SIFT_VK_T_I32);
		p_op(&c.p, cases[k].op, SIFT_VK_T_I32, 0, 0, 1, 0, 0, 0, 0, 0, cases[k].aux, 0);
		expect_rows(cases[k].what, vk, &d, &c, false, cases[k].pg, cases[k].valid);
	}
	td_free(&d);
}

/* date_trunc of a date past the timestamps (300000 AD) and of the first timestamp to its month (4714-11-01 BC, before 4714-11-24 BC) */
static void
calendar_range(SiftVk *vk)
{
	static const int64_t far_date[] = {0, 110000000},
				first_ts[] = {0, -211813488000000000LL};
	TData		d;
	Case		c;

	one_column(&d, far_date, 2, &int_spec);
	case_init(&c, &d, SIFT_VK_TOPN);
	P_COL(&c.p, 0, 0, SIFT_VK_T_I32);
	p_op(&c.p, SIFT_VK_OP_DATE_TRUNC, SIFT_VK_T_I32, 0, 0, 1, 0, 0, 0, 0, 0, 3, 0);
	expect_error("date_trunc('day', '300000-01-01'::date)", vk, &d, &c, false, SIFT_VK_PE_DATE, 1);
	td_free(&d);
	one_column(&d, first_ts, 2, &int_spec);
	case_init(&c, &d, SIFT_VK_TOPN);
	P_COL(&c.p, 0, 0, SIFT_VK_T_I64);
	p_op(&c.p, SIFT_VK_OP_DATE_TRUNC, SIFT_VK_T_I64, 0, 0, 1, 0, 0, 0, 0, 0, 5, 0);
	expect_error("date_trunc('month', '4714-11-24 BC'::timestamp)", vk, &d, &c, false, SIFT_VK_PE_TIME, 1);
	td_free(&d);
}

static void
float_division(SiftVk *vk)
{
	static const double x[] = {1.0, -3.5, 1e-300, 0.0};
	static const bool all[] = {1, 1, 1, 1};
	int64_t		vals[4],
				zero[4],
				nan[2] = {f8_key(NAN), f8_key(-NAN)},
				nan_key[2] = {f8_sort_key(NAN), f8_sort_key(NAN)};
	TData		d;
	Case		c;

	for (int i = 0; i < 4; i++)
	{
		vals[i] = f8_key(x[i]);
		zero[i] = f8_sort_key(0.0);
	}
	one_column(&d, vals, 4, &dbl_spec);
	for (int sign = 1; sign >= -1; sign -= 2)
	{
		case_init(&c, &d, SIFT_VK_TOPN);
		P_COL(&c.p, 0, 0, SIFT_VK_T_F64);
		P_BINC(&c.p, SIFT_VK_OP_DIV, SIFT_VK_T_F64, 1, 0, dbits(sign * INFINITY), 0);
		expect_rows(sign > 0 ? "float8 / 'Infinity'" : "float8 / '-Infinity'", vk, &d, &c, true, zero, all);
	}
	case_init(&c, &d, SIFT_VK_TOPN);
	P_COL(&c.p, 0, 0, SIFT_VK_T_F64);
	P_BINC(&c.p, SIFT_VK_OP_DIV, SIFT_VK_T_F64, 1, 0, dbits(1e300), 0);
	expect_error("1e-300 / 1e300 (underflow)", vk, &d, &c, true, SIFT_VK_PE_FLOAT_UNF, 2);
	td_free(&d);
	one_column(&d, nan, 2, &dbl_spec);
	for (int sign = 1; sign >= -1; sign -= 2)
	{
		case_init(&c, &d, SIFT_VK_TOPN);
		P_COL(&c.p, 0, 0, SIFT_VK_T_F64);
		P_BINC(&c.p, SIFT_VK_OP_DIV, SIFT_VK_T_F64, 1, 0, dbits(sign * 0.0), 0);
		expect_rows(sign > 0 ? "'NaN' / 0.0" : "'NaN' / -0.0", vk, &d, &c, true, nan_key, all);
	}
	td_free(&d);
}

/* -0.0 ties +0.0: the sampled granules (the even ones of 16) put +0.0 at the threshold, and the -0.0 of granule 1 ties it and wins on its granule */
static void
signed_zero_topn(SiftVk *vk)
{
	enum { NGRAN = 16 };
	TData		d;
	Case		c;
	SiftVkResult res;
	SiftVkStatus st;
	int			before = failures;

	td_init(&d, NGRAN, 1, 1);
	for (uint32_t g = 0; g < NGRAN; g++)
	{
		double		v = g == 0 ? 5.0 : g == 1 ? -0.0 : g == 2 ? 0.0 : g % 2 ? -2.0 : -1.0;

		d.g[g].col[0].v[0] = f8_key(v);
		d.g[g].col[0].ok[0] = 1;
		CHECK(build_chunk(&d.g[g], 0, &dbl_spec, 1), "T16 chunk");
	}
	td_publish(&d);
	case_init(&c, &d, SIFT_VK_TOPN);
	P_COL(&c.p, 0, 0, SIFT_VK_T_F64);
	c.j.ops = c.p.w;
	c.j.nops = c.p.n;
	c.j.sort_float = true;
	c.j.topn_desc = true;
	c.j.topn_k = 2;
	st = sift_vk_run(vk, &c.j, NULL, &res);
	CHECK(st == SIFT_VK_OK && res.ncand == 2, "T16 -0.0 top N: status %d (%s), %u candidates", st, sift_vk_error(vk), res.ncand);
	if (st == SIFT_VK_OK && res.ncand == 2)
		CHECK(res.cand[2] == f8_sort_key(0.0) && (uint32_t) (res.cand[3] >> 32) == d.vg[1].id,
			  "T16 -0.0 top N: second is key %lld of granule %u, PostgreSQL ties -0.0 (granule 1) with +0.0 (granule 2)", (long long) res.cand[2],
			  (uint32_t) (res.cand[3] >> 32));
	printf("   %-48s %s\n", "ORDER BY float8 DESC LIMIT 2 (-0.0 = +0.0)", failures == before ? "ok" : "DIFFERS");
	td_free(&d);
}

void
test_parity(SiftVk *vk)
{
	printf("T16 the expression machine against PostgreSQL's answers\n");
	numeric_to_float(vk);
	calendar(vk);
	calendar_range(vk);
	float_division(vk);
	signed_zero_topn(vk);
}
