#include "postgres.h"

#include "agg/vexpr/test_parse.h"
#include "core/zoneoff.h"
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
	static const struct {const char *expr; bool want;} cases[] = {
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
	return sift_check_summary();
}
