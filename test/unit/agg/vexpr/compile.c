#include "postgres.h"

#include "agg/vexpr/vexpr.h"
#include "agg/vexpr/test_parse.h"
#include "core/ffi.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static bool
compiles(const char *text)
{
	static struct ZoneOff zone;
	Parser	   *p = palloc0(sizeof(*p));
	SiftVexprProg program;
	bool		ok;

	p->s = text;
	p->zone = &zone;
	ok = sift_vexpr_compile(parse_expr(p), &program);
	pgshim_reset();
	return ok;
}

static bool
deep_compiles(int depth)
{
	char		buf[1024];
	char	   *next = buf;

	for (int i = 0; i < depth; i++)
	{
		memcpy(next, "(add ", 5);
		next += 5;
	}
	*next++ = 'i';
	for (int i = 0; i < depth; i++)
	{
		memcpy(next, " 1i8)", 5);
		next += 5;
	}
	*next = '\0';
	return compiles(buf);
}

int
main(void)
{
	static const struct
	{
		const char *expr;
		bool want;
	} cases[] = {
		{"(add i j)", true},
		{"(add i k)", true},
		{"(add i)", false},
		{"(add x i)", true},
		{"(case (when m i) (else j))", true},
		{"(case (when m m) (else m))", true},
		{"(coalesce m m)", true},
		{"(coalesce m)", false},
		{"(coalesce)", false},
		{"(eq i k)", true},
		{"(eq i)", false},
		{"(isnull m)", true},
		{"(isnull)", false},
		{"(neg i i)", false},
		{"(neg)", false},
		{"(add (extract year dt) 1n0)", false},
		{"(add n m)", false},
		{"(add n w)", true},
		{"(case (when i m))", false},
		{"(case (when m n) (else w))", false},
		{"(cast_f8 w)", false},
		{"(cast_n2 x)", false},
		{"(coalesce k n)", false},
		{"(coalesce m i)", false},
		{"(coalesce n 0n2)", true},
		{"(coalesce n k)", false},
		{"(div n n)", false},
		{"(extract epoch dt)", false},
		{"(extract hour dt)", false},
		{"(extract year t)", false},
		{"(gt (extract year t) 1n2)", false},
		{"(isnull (coalesce m m))", true},
		{"(mul w 3i4)", false},
		{"(mul w n)", false},
		{"(mul w w)", false},
		{"(trunc day dt)", true},
		{"(trunctz day t)", true},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
		SIFT_CHECKF(compiles(cases[i].expr) == cases[i].want, "%s", cases[i].expr);
	SIFT_CHECK(deep_compiles(40));
	SIFT_CHECK(!deep_compiles(70));
	/* Verify INT2 and FLOAT4 kernels never touch inactive lanes (no signed/float-cast UB) */
	{
		const int32 ai[4] = {10, INT32_MIN, -20, INT32_MAX};
		const int32 bi[4] = {3, INT32_MAX, 5, INT32_MIN};
		int32		di[4] = {0, 0, 0, 0};
		const double af[4] = {1.5, 1e300, -2.5, -1e300};
		const double bf[4] = {0.5, 1e300, 2.0, 0.0};
		double		df[4] = {0, 0, 0, 0};
		const uint64 chk[1] = {UINT64CONST(0x5)};	/* lanes 0 and 2 active; lanes 1 and 3 inactive */
		Fail		f = {INT32_MAX, 0};

		vx_add_i16(di, ai, bi, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && di[0] == 13 && di[2] == -15);
		vx_sub_i16(di, ai, bi, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && di[0] == 7 && di[2] == -25);
		vx_mul_i16(di, ai, bi, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && di[0] == 30 && di[2] == -100);
		vx_neg_i16(di, ai, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && di[0] == -10 && di[2] == 20);
		vx_abs_i16(di, ai, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && di[0] == 10 && di[2] == 20);
		vx_add_f32(df, af, bf, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && df[0] == 2.0 && df[2] == -0.5);
		vx_sub_f32(df, af, bf, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && df[0] == 1.0 && df[2] == -4.5);
		vx_mul_f32(df, af, bf, 0, false, chk, 4, &f);
		SIFT_CHECK(f.row == INT32_MAX && df[0] == 0.75 && df[2] == -5.0);
	}
	return sift_check_summary();
}
