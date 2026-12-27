#include "postgres.h"

#include "agg/vexpr/vexpr.h"

typedef struct Parser
{
	const char *s;
	SiftVexprNode pool[160];
	int			n;
	struct ZoneOff *zone;
} Parser;

static SiftVexprNode *parse_expr(Parser *p);

static void
skip_ws(Parser *p)
{
	while (*p->s == ' ' || *p->s == '\n' || *p->s == '\t')
		p->s++;
}

static SiftVexprNode *
new_node(Parser *p, SiftVexprKind kind, SiftVecType type)
{
	SiftVexprNode *n;

	if (p->n >= lengthof(p->pool))
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("the program is too long")));
	n = &p->pool[p->n++];
	memset(n, 0, sizeof(*n));
	n->kind = kind;
	n->type = type;
	return n;
}

static bool
suffix(const char *a, const char *suf)
{
	const size_t la = strlen(a),
				ls = strlen(suf);

	return la > ls && !strcmp(a + la - ls, suf);
}

static SiftVexprNode *
parse_atom(Parser *p, const char *a)
{
	SiftVexprNode *n;
	char	   *num;

	static const char columns[] = "ijkxynwt";
	static const SiftVecType types[] = {
		SVEC_I64, SVEC_I64, SVEC_I32, SVEC_F64, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_I64
	};
	const char *col = a[0] && !a[1] ? strchr(columns, a[0]) : NULL;

	if (col)
	{
		int			index = col - columns;

		n = new_node(p, SVX_COL, types[index]);
		n->aux = index;
		if (n->type == SVEC_NUM64 || n->type == SVEC_NUM128)
		{
			n->scale = n->type == SVEC_NUM64 ? 2 : 3;
			n->prec = n->type == SVEC_NUM64 ? 15 : 30;
		}
		return n;
	}
	if (!strcmp(a, "dt"))
		n = new_node(p, SVX_COL, SVEC_I32), n->aux = 8;
	else if (!strcmp(a, "m"))
		n = new_node(p, SVX_MASK_IN, SVEC_BOOL), n->aux = 0;
	else if (!strcmp(a, "true") || !strcmp(a, "false"))
		n = new_node(p, SVX_BOOL_CONST, SVEC_BOOL), n->flag = a[0] == 't';
	else if (!strncmp(a, "null", 4))
		n = new_node(p, SVX_NULL, !strcmp(a + 4, "i8") ? SVEC_I64 : !strcmp(a + 4, "i4") ? SVEC_I32 : SVEC_F64);
	else if (strlen(a) > 2 && (a[strlen(a) - 2] == 'n' || a[strlen(a) - 2] == 'N') && a[strlen(a) - 1] >= '0' && a[strlen(a) - 1] <= '9')
	{
		num = pnstrdup(a, strlen(a) - 2);
		n = new_node(p, SVX_CONST, a[strlen(a) - 2] == 'n' ? SVEC_NUM64 : SVEC_NUM128);
		n->i64 = strtoll(num, NULL, 10);
		n->scale = (int16) (a[strlen(a) - 1] - '0');
	}
	else if (suffix(a, "i8") || suffix(a, "i4") || suffix(a, "f8"))
	{
		const SiftVecType type = suffix(a, "i8") ? SVEC_I64 : suffix(a, "i4") ? SVEC_I32 : SVEC_F64;

		num = pnstrdup(a, strlen(a) - 2);
		n = new_node(p, SVX_CONST, type);
		if (type == SVEC_F64)
			n->f64 = strtod(num, NULL);
		else
			n->i64 = strtoll(num, NULL, 10);
	}
	else
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("unknown atom \"%s\"", a)));
	return n;
}

static SiftVexprNode *
parse_list(Parser *p)
{
	char		op[24];
	int			len = 0;
	SiftVexprNode *n;
	static const struct
	{
		const char *name;
		SiftVexprKind kind;
		int			aux;
	}			ops[] = {
		{"add", SVX_ADD, 0}, {"sub", SVX_SUB, 0}, {"mul", SVX_MUL, 0}, {"div", SVX_DIV, 0}, {"mod", SVX_MOD, 0}, {"neg", SVX_NEG, 0}, {"abs", SVX_ABS, 0},
		{"eq", SVX_CMP, SCMP_EQ}, {"ne", SVX_CMP, SCMP_NE}, {"lt", SVX_CMP, SCMP_LT}, {"le", SVX_CMP, SCMP_LE}, {"gt", SVX_CMP, SCMP_GT},
		{"ge", SVX_CMP, SCMP_GE}, {"and", SVX_AND, 0}, {"or", SVX_OR, 0}, {"not", SVX_NOT, 0}, {"isnull", SVX_IS_NULL, 0},
		{"isnotnull", SVX_IS_NOT_NULL, 0}, {"coalesce", SVX_COALESCE, 0}, {"case", SVX_CASE, 0}, {"cast_i8", SVX_CAST, 0}, {"cast_f8", SVX_CAST, 1},
		{"has", SVX_MASK_IN, 0}, {"trunc", SVX_DATE_TRUNC, 0}, {"trunctz", SVX_DATE_TRUNC, 1}, {"extract", SVX_EXTRACT, 0}, {"extracttz", SVX_EXTRACT, 1}
	};
	static const char *const units[] = {"second", "minute", "hour", "day", "week", "month", "quarter", "year"};
	static const char *const fields[] = {"year", "quarter", "month", "day", "dow", "isodow", "doy", "hour", "minute", "epoch"};
	int			which = -1;

	skip_ws(p);
	while (*p->s && *p->s != ' ' && *p->s != ')' && len < 23)
		op[len++] = *p->s++;
	op[len] = 0;
	for (int i = 0; i < lengthof(ops); i++)
		if (!strcmp(op, ops[i].name))
			which = i;
	if (which == -1 && !strncmp(op, "cast_n", 6) && op[6] >= '0' && op[6] <= '9')
		which = -3;
	if (!strcmp(op, "when") || !strcmp(op, "else"))
		which = -2;
	if (which == -1)
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("unknown operator \"%s\"", op)));
	if (which == -2)
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("\"%s\" outside a case", op)));
	if (which == -3)
	{
		n = new_node(p, SVX_CAST, SVEC_NUM128);
		n->scale = (int16) (op[6] - '0');
		n->args[n->nargs++] = parse_expr(p);
		n->type = n->args[0]->type == SVEC_I32 || n->args[0]->type == SVEC_NUM64 ? SVEC_NUM64 : SVEC_NUM128;
		skip_ws(p);
		if (*p->s++ != ')')
			ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("a list is not closed")));
		return n;
	}
	n = new_node(p, ops[which].kind, SVEC_I64);
	n->aux = ops[which].aux;
	if (n->kind == SVX_DATE_TRUNC || n->kind == SVX_EXTRACT)
	{
		const int	tz = n->aux;
		const char *const *names = n->kind == SVX_DATE_TRUNC ? units : fields;
		const int	count = n->kind == SVX_DATE_TRUNC ? lengthof(units) : lengthof(fields);
		char		word[16];
		int			wl = 0,
					found = -1;

		skip_ws(p);
		while (*p->s && *p->s != ' ' && *p->s != ')' && wl < 15)
			word[wl++] = *p->s++;
		word[wl] = 0;
		for (int i = 0; i < count; i++)
			if (!strcmp(word, names[i]))
				found = i;
		if (found < 0)
			ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("unknown calendar name \"%s\"", word)));
		n->aux = found;
		n->zone = tz ? p->zone : NULL;
		n->args[n->nargs++] = parse_expr(p);
		skip_ws(p);
		if (*p->s++ != ')')
			ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("a list is not closed")));
		n->type = n->kind == SVX_DATE_TRUNC ? SVEC_I64 : SVEC_NUM64;
		return n;
	}
	if (n->kind == SVX_CASE)
		for (skip_ws(p); *p->s == '('; skip_ws(p))
		{
			const bool	is_else = !strncmp(p->s, "(else", 5);

			p->s += is_else ? 5 : 5;
			if (is_else)
			{
				n->args[n->nargs++] = parse_expr(p);
				n->flag = true;
			}
			else
			{
				n->args[n->nargs++] = parse_expr(p);
				n->args[n->nargs++] = parse_expr(p);
				n->aux++;
			}
			skip_ws(p);
			if (*p->s++ != ')')
				ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("a case branch is not closed")));
		}
	else if (n->kind == SVX_MASK_IN)
	{
		skip_ws(p);
		n->aux = *p->s == 'a' ? 1 : 2;
		p->s++;
	}
	else
		for (skip_ws(p); *p->s && *p->s != ')'; skip_ws(p))
		{
			if (n->nargs >= SIFT_VEXPR_MAX_ARGS)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many arguments"), errhint("Use fewer arguments.")));
			n->args[n->nargs++] = parse_expr(p);
		}
	skip_ws(p);
	if (*p->s++ != ')')
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("a list is not closed")));
	if (n->kind == SVX_CAST)
		n->type = n->aux ? SVEC_F64 : SVEC_I64;
	else if (n->kind == SVX_CASE)
		n->type = n->args[1]->type;
	else if (n->kind == SVX_CMP || n->kind == SVX_AND || n->kind == SVX_OR || n->kind == SVX_NOT || n->kind == SVX_IS_NULL || n->kind == SVX_IS_NOT_NULL ||
			 n->kind == SVX_MASK_IN)
		n->type = SVEC_BOOL;
	else if (n->nargs > 0)
		n->type = n->args[0]->type;
	return n;
}

static SiftVexprNode *
parse_expr(Parser *p)
{
	skip_ws(p);
	if (*p->s == '(')
	{
		p->s++;
		return parse_list(p);
	}
	{
		char		atom[40];
		int			len = 0;

		while (*p->s && *p->s != ' ' && *p->s != ')' && len < 39)
			atom[len++] = *p->s++;
		atom[len] = 0;
		return parse_atom(p, atom);
	}
}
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
