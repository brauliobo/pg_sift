/*
 * col/f2/preagg/cond_stream.c - Format 2.4 sparse conditional state streams
 * (SEC_PREAGG_COND_STREAMS) keyed by canonical predicate.
 */
#include "postgres.h"

#include <math.h>
#include <stdlib.h>

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/varlena.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "core/cpu.h"
#include "core/float4.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/simd_kern.h"
#include "core/steps.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

static int
cmp_cond_term(const void *a, const void *b)
{
	const SiftPreaggCondTerm *ta = (const SiftPreaggCondTerm *) a;
	const SiftPreaggCondTerm *tb = (const SiftPreaggCondTerm *) b;

	if (ta->leaf != tb->leaf)
		return (ta->leaf > tb->leaf) - (ta->leaf < tb->leaf);
	if (ta->op != tb->op)
		return (ta->op > tb->op) - (ta->op < tb->op);
	if (ta->val_kind != tb->val_kind)
		return (ta->val_kind > tb->val_kind) - (ta->val_kind < tb->val_kind);
	if (ta->val_kind == SIFT_PCOND_VAL_STR)
	{
		if (ta->str_len != tb->str_len)
			return (ta->str_len > tb->str_len) - (ta->str_len < tb->str_len);
		return memcmp(ta->str_val, tb->str_val, ta->str_len);
	}
	return (ta->val_i64 > tb->val_i64) - (ta->val_i64 < tb->val_i64);
}

void
sift_preagg_cond_canonicalize(SiftPreaggCondPred *pred)
{
	uint64		h;

	if (pred->nterms > 1)
		qsort(pred->terms, pred->nterms, sizeof(SiftPreaggCondTerm), cmp_cond_term);
	h = sift_fmix64((uint64) pred->nterms + 0xA24BAED4963EE407ULL);
	for (uint8 i = 0; i < pred->nterms; i++)
	{
		const SiftPreaggCondTerm *t = &pred->terms[i];

		h = sift_fold64(h, t->leaf);
		h = sift_fold64(h, t->op);
		h = sift_fold64(h, t->val_kind);
		if (t->val_kind == SIFT_PCOND_VAL_STR)
		{
			h = sift_fold64(h, t->str_len);
			for (uint32 k = 0; k < t->str_len; k++)
				h = sift_fold64(h, (uint8) t->str_val[k]);
		}
		else
			h = sift_fold64(h, (uint64) t->val_i64);
	}
	pred->pred_hash = sift_fmix64(h) | UINT64_C(1);
}

bool
sift_preagg_cond_pred_equal(const SiftPreaggCondPred *a, const SiftPreaggCondPred *b)
{
	if (a->pred_hash != b->pred_hash || a->nterms != b->nterms)
		return false;
	for (uint8 i = 0; i < a->nterms; i++)
		if (cmp_cond_term(&a->terms[i], &b->terms[i]) != 0)
			return false;
	return true;
}

static SiftPreaggCondOp
flip_op(SiftPreaggCondOp op)
{
	switch (op)
	{
		case SIFT_PCOND_LT: return SIFT_PCOND_GT;
		case SIFT_PCOND_LE: return SIFT_PCOND_GE;
		case SIFT_PCOND_GT: return SIFT_PCOND_LT;
		case SIFT_PCOND_GE: return SIFT_PCOND_LE;
		default: return op;
	}
}

static SiftPreaggCondOp
op_from_name(const char *name)
{
	if (name == NULL)
		return 0;
	if (strcmp(name, "=") == 0)
		return SIFT_PCOND_EQ;
	if (strcmp(name, "<>") == 0 || strcmp(name, "!=") == 0)
		return SIFT_PCOND_NE;
	if (strcmp(name, "<") == 0)
		return SIFT_PCOND_LT;
	if (strcmp(name, "<=") == 0)
		return SIFT_PCOND_LE;
	if (strcmp(name, ">") == 0)
		return SIFT_PCOND_GT;
	if (strcmp(name, ">=") == 0)
		return SIFT_PCOND_GE;
	return 0;
}

static const char *
raw_col_name(const Node *node)
{
	const ColumnRef *col = IsA(node, ColumnRef) ? (const ColumnRef *) node : NULL;

	return col != NULL && list_length(col->fields) == 1 && IsA(linitial(col->fields), String) ?
		strVal(linitial(col->fields)) : NULL;
}

static bool
raw_const_to_term(A_Const *c, const SiftColDef *col, SiftPreaggCondTerm *t)
{
	if (c == NULL || c->isnull)
		return false;
	if (col->store == SIFT_COLS_INT && col->type != SIFT_COLT_NUMERIC)
	{
		t->val_kind = SIFT_PCOND_VAL_I64;
		if (IsA(&c->val, Integer))
			t->val_i64 = intVal(&c->val);
		else if (IsA(&c->val, Boolean))
			t->val_i64 = boolVal(&c->val) ? 1 : 0;
		else if (IsA(&c->val, Float))
		{
			char	   *end = NULL;
			const char *fs = c->val.fval.fval;
			long long	v;

			errno = 0;
			v = strtoll(fs, &end, 10);
			if (errno != 0 || end == fs || *end != '\0')
				return false;
			t->val_i64 = (int64) v;
		}
		else
			return false;
		return true;
	}
	if (col->store == SIFT_COLS_F4 || col->store == SIFT_COLS_F8)
	{
		double		fv;

		if (IsA(&c->val, Integer))
			fv = (double) intVal(&c->val);
		else if (IsA(&c->val, Float))
			fv = floatVal(&c->val);
		else
			return false;
		if (isnan(fv))
			return false;
		t->val_kind = SIFT_PCOND_VAL_F64;
		memcpy(&t->val_i64, &fv, sizeof(fv));
		return true;
	}
	if (col->type == SIFT_COLT_TEXT && IsA(&c->val, String))
	{
		const char *s = strVal(&c->val);
		const size_t slen = strlen(s);

		if (slen > SIFT_PREAGG_COND_STR_MAX)
			return false;
		t->val_kind = SIFT_PCOND_VAL_STR;
		t->str_len = (uint32) slen;
		if (slen > 0)
			memcpy(t->str_val, s, slen);
		return true;
	}
	return false;
}

static int
var_to_phys_leaf(const Node *node, const SiftColSchema *schema,
				 const int *first, const int16 *phys_map,
				 int *raw_leaf_out)
{
	const Var  *v;
	int			fleaf;

	node = sift_strip_relabel_const(node);
	if (node == NULL || !IsA(node, Var))
		return -1;
	v = (const Var *) node;
	if (v->varattno <= 0)
		return -1;
	fleaf = first[v->varattno];
	if (fleaf < 0 || fleaf >= schema->ncols)
		return -1;
	*raw_leaf_out = fleaf;
	if (phys_map != NULL)
		return phys_map[fleaf] >= 0 ? (int) phys_map[fleaf] : -1;
	return fleaf;
}

static bool
expr_const_to_term(const Const *c, const SiftColDef *col, SiftPreaggCondTerm *t)
{
	if (c == NULL || c->constisnull)
		return false;
	if (col->store == SIFT_COLS_INT && col->type != SIFT_COLT_NUMERIC)
	{
		t->val_kind = SIFT_PCOND_VAL_I64;
		switch (c->consttype)
		{
			case BOOLOID:
				t->val_i64 = DatumGetBool(c->constvalue) ? 1 : 0;
				return true;
			case INT2OID:
				t->val_i64 = DatumGetInt16(c->constvalue);
				return true;
			case INT4OID:
			case DATEOID:
				t->val_i64 = DatumGetInt32(c->constvalue);
				return true;
			case INT8OID:
			case TIMESTAMPOID:
			case TIMESTAMPTZOID:
				t->val_i64 = DatumGetInt64(c->constvalue);
				return true;
			default:
				return false;
		}
	}
	if (col->store == SIFT_COLS_F4 || col->store == SIFT_COLS_F8)
	{
		double		fv;

		switch (c->consttype)
		{
			case FLOAT4OID:
				fv = sift_f4_datum_wide(c->constvalue);
				break;
			case FLOAT8OID:
				fv = DatumGetFloat8(c->constvalue);
				break;
			case INT2OID:
				fv = (double) DatumGetInt16(c->constvalue);
				break;
			case INT4OID:
				fv = (double) DatumGetInt32(c->constvalue);
				break;
			case INT8OID:
				fv = (double) DatumGetInt64(c->constvalue);
				break;
			default:
				return false;
		}
		if (isnan(fv))
			return false;
		t->val_kind = SIFT_PCOND_VAL_F64;
		memcpy(&t->val_i64, &fv, sizeof(fv));
		return true;
	}
	if (col->type == SIFT_COLT_TEXT &&
		(c->consttype == TEXTOID || c->consttype == VARCHAROID || c->consttype == BPCHAROID))
	{
		text	   *txt = DatumGetTextPP(c->constvalue);
		const int	slen = VARSIZE_ANY_EXHDR(txt);

		if (slen < 0 || slen > SIFT_PREAGG_COND_STR_MAX)
			return false;
		t->val_kind = SIFT_PCOND_VAL_STR;
		t->str_len = (uint32) slen;
		if (slen > 0)
			memcpy(t->str_val, VARDATA_ANY(txt), (Size) slen);
		return true;
	}
	return false;
}

typedef struct CondParseCtx
{
	bool		is_raw;
	Relation	heap;
	const int16 *att_leaf;
	const SiftColSchema *schema;
	const int  *first;
	const int16 *phys_map;
} CondParseCtx;

static int
resolve_cond_leaf(const Node *node, const CondParseCtx *ctx, int *schema_leaf_out)
{
	if (ctx->is_raw)
	{
		const char *name = raw_col_name(node);
		AttrNumber	att = name != NULL ? get_attnum(RelationGetRelid(ctx->heap), name) : InvalidAttrNumber;
		int			leaf = att > 0 ? ctx->att_leaf[att] : -1;

		if (leaf < 0 || leaf >= ctx->schema->ncols)
			return -1;
		*schema_leaf_out = leaf;
		return leaf;
	}
	return var_to_phys_leaf(node, ctx->schema, ctx->first, ctx->phys_map, schema_leaf_out);
}

static bool
parse_cond_binop(const Node *node, const CondParseCtx *ctx, SiftPreaggCondPred *out)
{
	SiftPreaggCondOp op;
	const Node *lhs;
	const Node *rhs;
	const Node *cnode;
	int			sleaf = -1;
	int			leaf;
	SiftPreaggCondTerm t = {0};

	if (ctx->is_raw)
	{
		const A_Expr *ae = (const A_Expr *) node;
		const char *opname = list_length(ae->name) == 1 && IsA(linitial(ae->name), String) ?
			strVal(linitial(ae->name)) : NULL;

		op = ae->kind == AEXPR_OP ? op_from_name(opname) : 0;
		lhs = ae->lexpr;
		rhs = ae->rexpr;
	}
	else
	{
		const OpExpr *oe = (const OpExpr *) node;
		char	   *opname;

		if (list_length(oe->args) != 2)
			return false;
		opname = get_opname(oe->opno);
		op = op_from_name(opname);
		if (opname != NULL)
			pfree(opname);
		lhs = linitial(oe->args);
		rhs = lsecond(oe->args);
	}
	if (op == 0 || lhs == NULL || rhs == NULL)
		return false;
	if ((leaf = resolve_cond_leaf(lhs, ctx, &sleaf)) >= 0)
		cnode = ctx->is_raw ? rhs : sift_strip_relabel_const(rhs);
	else if ((leaf = resolve_cond_leaf(rhs, ctx, &sleaf)) >= 0)
	{
		cnode = ctx->is_raw ? lhs : sift_strip_relabel_const(lhs);
		op = flip_op(op);
	}
	else
		return false;
	t.leaf = (uint16) leaf;
	t.op = (uint8) op;
	if (ctx->is_raw)
	{
		if (!IsA(cnode, A_Const) || !raw_const_to_term(unconstify(A_Const *, (const A_Const *) cnode), &ctx->schema->cols[sleaf], &t))
			return false;
	}
	else if (!IsA(cnode, Const) || !expr_const_to_term((const Const *) cnode, &ctx->schema->cols[sleaf], &t))
		return false;
	out->terms[out->nterms++] = t;
	return true;
}

static bool
parse_cond_node(const Node *node, const CondParseCtx *ctx, SiftPreaggCondPred *out)
{
	int			sleaf = -1;
	int			leaf;

	if (node == NULL)
		return false;
	if (IsA(node, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) node;

		if (be->boolop != AND_EXPR)
			return false;
		{
			SIFT_LINEAR_WALK(arg_w, (uint64) list_length(be->args));

			foreach_ptr(const Node, arg, be->args)
			{
				SIFT_WALK_STEP(arg_w);
				if (!parse_cond_node(arg, ctx, out))
					return false;
			}
		}
		return true;
	}
	if (out->nterms >= SIFT_PREAGG_COND_MAX_TERMS)
		return false;
	if ((leaf = resolve_cond_leaf(node, ctx, &sleaf)) >= 0)
	{
		if (ctx->schema->cols[sleaf].type != SIFT_COLT_BOOL)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf, .op = SIFT_PCOND_EQ,
			.val_kind = SIFT_PCOND_VAL_I64, .val_i64 = 1
		};
		return true;
	}
	if (IsA(node, NullTest))
	{
		const NullTest *nt = (const NullTest *) node;

		if (nt->argisrow || (leaf = resolve_cond_leaf((const Node *) nt->arg, ctx, &sleaf)) < 0)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf,
			.op = nt->nulltesttype == IS_NULL ? SIFT_PCOND_ISNULL : SIFT_PCOND_NOTNULL,
			.val_kind = SIFT_PCOND_VAL_NONE
		};
		return true;
	}
	if (IsA(node, BooleanTest))
	{
		const BooleanTest *bt = (const BooleanTest *) node;

		if ((bt->booltesttype != IS_TRUE && bt->booltesttype != IS_FALSE) ||
			(leaf = resolve_cond_leaf((const Node *) bt->arg, ctx, &sleaf)) < 0 ||
			ctx->schema->cols[sleaf].type != SIFT_COLT_BOOL)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf, .op = SIFT_PCOND_EQ,
			.val_kind = SIFT_PCOND_VAL_I64,
			.val_i64 = bt->booltesttype == IS_TRUE ? 1 : 0
		};
		return true;
	}
	if (ctx->is_raw ? IsA(node, A_Expr) : IsA(node, OpExpr))
		return parse_cond_binop(node, ctx, out);
	return false;
}

bool
sift_preagg_cond_parse_raw(const Node *raw_expr, Relation heap,
						   const int16 *att_leaf, const SiftColSchema *schema,
						   SiftPreaggCondPred *out)
{
	CondParseCtx ctx = {.is_raw = true, .heap = heap, .att_leaf = att_leaf, .schema = schema};

	memset(out, 0, sizeof(*out));
	if (!parse_cond_node(raw_expr, &ctx, out) || out->nterms == 0)
		return false;
	sift_preagg_cond_canonicalize(out);
	return true;
}

bool
sift_preagg_cond_parse_expr(const List *quals, const SiftColSchema *schema,
							const int *first, const int16 *phys_map,
							SiftPreaggCondPred *out)
{
	CondParseCtx ctx = {.is_raw = false, .schema = schema, .first = first, .phys_map = phys_map};

	memset(out, 0, sizeof(*out));
	if (quals == NIL)
		return false;
	{
		SIFT_LINEAR_WALK(qual_w, (uint64) list_length(quals));

		foreach_ptr(const Node, q, quals)
		{
			SIFT_WALK_STEP(qual_w);
			if (!parse_cond_node(q, &ctx, out))
				return false;
		}
	}
	if (out->nterms == 0)
		return false;
	sift_preagg_cond_canonicalize(out);
	return true;
}

static bool
cmp_i64(int64 a, SiftPreaggCondOp op, int64 b)
{
	switch (op)
	{
		case SIFT_PCOND_EQ: return a == b;
		case SIFT_PCOND_NE: return a != b;
		case SIFT_PCOND_LT: return a < b;
		case SIFT_PCOND_LE: return a <= b;
		case SIFT_PCOND_GT: return a > b;
		case SIFT_PCOND_GE: return a >= b;
		default: return false;
	}
}

static bool
cmp_f64(double a, SiftPreaggCondOp op, double b)
{
	if (isnan(a) || isnan(b))
		return op == SIFT_PCOND_NE;
	return cmp_i64((a > b) - (a < b), op, 0);
}

static bool
cmp_str(const char *a, uint32 alen, SiftPreaggCondOp op, const char *b, uint32 blen)
{
	const uint32 mlen = alen < blen ? alen : blen;
	int			c = mlen > 0 ? memcmp(a, b, mlen) : 0;

	if (c == 0)
		c = (alen > blen) - (alen < blen);
	return cmp_i64(c, op, 0);
}

static inline void
cmp_f64_tail(const double *a, uint32 i, uint32 n, SiftPreaggCondOp op, double rhs, uint64 *dst)
{
	for (; i < n; i++)
		if (cmp_f64(a[i], op, rhs))
			sift_col_bit_set(dst, i);
}

#define CMP_F64_SIMD_BODY(STEP, VTYPE, RTYPE, SET1, LOAD, EQ, NE, LT, LE, GT, GE, ZERO, TOMASK) \
	do { \
		const VTYPE vr = SET1(rhs); \
		uint32 i = 0; \
		for (; i + (STEP) <= n; i += (STEP)) \
		{ \
			const VTYPE vl = LOAD(a + i); \
			RTYPE res; \
			uint64 m; \
			switch (op) \
			{ \
				case SIFT_PCOND_EQ: res = EQ(vl, vr); break; \
				case SIFT_PCOND_NE: res = NE(vl, vr); break; \
				case SIFT_PCOND_LT: res = LT(vl, vr); break; \
				case SIFT_PCOND_LE: res = LE(vl, vr); break; \
				case SIFT_PCOND_GT: res = GT(vl, vr); break; \
				case SIFT_PCOND_GE: res = GE(vl, vr); break; \
				default: res = ZERO; break; \
			} \
			m = TOMASK(res); \
			if (m != 0) \
				dst[i >> 6] |= m << (i & 63u); \
		} \
		cmp_f64_tail(a, i, n, op, rhs, dst); \
	} while (0)

#if defined(__x86_64__)
static SIFT_TARGET_AVX2 uint32
bools_to_bits_avx2(const bool *flags, uint32 n, uint64 *dst)
{
	const __m256i zero = _mm256_setzero_si256();
	uint8	   *bytes = (uint8 *) dst;
	uint32		i = 0;

	for (; i + 32u <= n; i += 32u)
	{
		const uint32 m = ~(uint32) _mm256_movemask_epi8(
			_mm256_cmpeq_epi8(_mm256_loadu_si256((const __m256i *) (flags + i)), zero));

		memcpy(bytes + (i >> 3), &m, sizeof(m));
	}
	return i;
}

static SIFT_TARGET_AVX2 void
cmp_f64_batch_avx2(const double *a, uint32 n, SiftPreaggCondOp op, double rhs, uint64 *dst)
{
#define AVX2_CMP_EQ(x, y) _mm256_cmp_pd((x), (y), _CMP_EQ_OQ)
#define AVX2_CMP_NE(x, y) _mm256_cmp_pd((x), (y), _CMP_NEQ_UQ)
#define AVX2_CMP_LT(x, y) _mm256_cmp_pd((x), (y), _CMP_LT_OQ)
#define AVX2_CMP_LE(x, y) _mm256_cmp_pd((x), (y), _CMP_LE_OQ)
#define AVX2_CMP_GT(x, y) _mm256_cmp_pd((x), (y), _CMP_GT_OQ)
#define AVX2_CMP_GE(x, y) _mm256_cmp_pd((x), (y), _CMP_GE_OQ)
#define AVX2_TOMASK(r) ((uint64) (uint32) _mm256_movemask_pd(r))
	CMP_F64_SIMD_BODY(4u, __m256d, __m256d, _mm256_set1_pd, _mm256_loadu_pd,
					  AVX2_CMP_EQ, AVX2_CMP_NE, AVX2_CMP_LT, AVX2_CMP_LE, AVX2_CMP_GT, AVX2_CMP_GE,
					  _mm256_setzero_pd(), AVX2_TOMASK);
#undef AVX2_CMP_EQ
#undef AVX2_CMP_NE
#undef AVX2_CMP_LT
#undef AVX2_CMP_LE
#undef AVX2_CMP_GT
#undef AVX2_CMP_GE
#undef AVX2_TOMASK
}
#elif defined(SIFT_HAVE_NEON)
static uint32
bools_to_bits_neon(const bool *flags, uint32 n, uint64 *dst)
{
	static const uint8 w_arr[8] = {1, 2, 4, 8, 16, 32, 64, 128};
	const uint8x8_t w = vld1_u8(w_arr);
	uint8	   *bytes = (uint8 *) dst;
	uint32		i = 0;

	for (; i + 16u <= n; i += 16u)
	{
		const uint8x16_t v = vld1q_u8((const uint8 *) (flags + i));
		const uint8x16_t nz = vtstq_u8(v, v);

		bytes[i >> 3] = vaddv_u8(vand_u8(vget_low_u8(nz), w));
		bytes[(i >> 3) + 1u] = vaddv_u8(vand_u8(vget_high_u8(nz), w));
	}
	return i;
}

static void
cmp_f64_batch_neon(const double *a, uint32 n, SiftPreaggCondOp op, double rhs, uint64 *dst)
{
#define NEON_CMP_NE(x, y) vreinterpretq_u64_u32(vmvnq_u32(vreinterpretq_u32_u64(vceqq_f64((x), (y)))))
#define NEON_TOMASK(r) ((vgetq_lane_u64((r), 0) & 1u) | ((vgetq_lane_u64((r), 1) & 1u) << 1))
	CMP_F64_SIMD_BODY(2u, float64x2_t, uint64x2_t, vdupq_n_f64, vld1q_f64,
					  vceqq_f64, NEON_CMP_NE, vcltq_f64, vcleq_f64, vcgtq_f64, vcgeq_f64,
					  vdupq_n_u64(0), NEON_TOMASK);
#undef NEON_CMP_NE
#undef NEON_TOMASK
}
#endif

static void
bools_to_bits(const bool *flags, uint32 n, uint64 *dst, uint32 nwords)
{
	uint32		i = 0;

	memset(dst, 0, (Size) nwords * sizeof(uint64));
#if defined(__x86_64__)
	if (n >= 32u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		i = bools_to_bits_avx2(flags, n, dst);
#elif defined(SIFT_HAVE_NEON)
	if (n >= 16u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		i = bools_to_bits_neon(flags, n, dst);
#endif
	for (; i < n; i++)
		if (flags[i])
			sift_col_bit_set(dst, i);
}

static void
eval_term_i64(const int64 *vals, uint32 n, SiftPreaggCondOp op, int64 rhs,
			  uint64 *bits, uint64 *tmp, uint32 nwords)
{
	const uint64 u_min = (uint64) INT64_MIN;
	const uint64 u_max = (uint64) INT64_MAX;
	uint64		lo = 0,
				span = 0;
	bool		invert = false;
	const uint32 n_safe = n > 8u ? n - 8u : 0;

	switch (op)
	{
		case SIFT_PCOND_EQ:
			lo = (uint64) rhs;
			span = 0;
			break;
		case SIFT_PCOND_NE:
			lo = (uint64) rhs;
			span = 0;
			invert = true;
			break;
		case SIFT_PCOND_LT:
			if (rhs == INT64_MIN)
			{
				memset(bits, 0, (Size) nwords * sizeof(uint64));
				return;
			}
			lo = u_min;
			span = (uint64) (rhs - 1) - u_min;
			break;
		case SIFT_PCOND_LE:
			lo = u_min;
			span = (uint64) rhs - u_min;
			break;
		case SIFT_PCOND_GT:
			if (rhs == INT64_MAX)
			{
				memset(bits, 0, (Size) nwords * sizeof(uint64));
				return;
			}
			lo = (uint64) (rhs + 1);
			span = u_max - lo;
			break;
		case SIFT_PCOND_GE:
			lo = (uint64) rhs;
			span = u_max - lo;
			break;
		default:
			memset(bits, 0, (Size) nwords * sizeof(uint64));
			return;
	}
	if (n_safe > 0)
		sift_colk->range[SIFT_COLW_64](vals, n_safe, lo, span, tmp);
	else
		memset(tmp, 0, (Size) nwords * sizeof(uint64));
	for (uint32 r = n_safe; r < n; r++)
		if (((uint64) vals[r] - lo) <= span)
			sift_col_bit_set(tmp, r);
	if (invert)
		sift_colk->bits_andnot(bits, tmp, nwords);
	else
		sift_colk->bits_and(bits, tmp, nwords);
}

static void
eval_term_f64(const double *vals, uint32 n, SiftPreaggCondOp op, double rhs,
			  uint64 *bits, uint64 *tmp, uint32 nwords)
{
	memset(tmp, 0, (Size) nwords * sizeof(uint64));
#if defined(__x86_64__)
	if (n >= 4u && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		cmp_f64_batch_avx2(vals, n, op, rhs, tmp);
	else
#elif defined(SIFT_HAVE_NEON)
	if (n >= 2u && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		cmp_f64_batch_neon(vals, n, op, rhs, tmp);
	else
#endif
	{
		for (uint32 i = 0; i < n; i++)
			if (cmp_f64(vals[i], op, rhs))
				sift_col_bit_set(tmp, i);
	}
	sift_colk->bits_and(bits, tmp, nwords);
}

static void
eval_term_str(const SiftColIn *c, const SiftDictEnc *d, uint32 n,
			  const SiftPreaggCondTerm *t, uint64 *bits, uint64 *tmp, uint32 nwords)
{
	const SiftPreaggCondOp op = (SiftPreaggCondOp) t->op;

	if (c->kind == SIFT_CELL_STR && d != NULL && c->dcode != NULL)
	{
		const uint32 lw = (uint32) SIFT_COL_NWORDS(d->n);
		uint64		lut_stack[64];
		uint64	   *lutbits = lw <= lengthof(lut_stack) ? lut_stack : palloc_array(uint64, lw);
		uint32		nmatch = 0;

		memset(lutbits, 0, (Size) lw * sizeof(uint64));
		for (uint32 code = 0; code < d->n; code++)
			if (cmp_str(d->p[code], d->len[code], op, t->str_val, t->str_len))
			{
				sift_col_bit_set(lutbits, code);
				nmatch++;
			}
		if (nmatch == 0)
			memset(bits, 0, (Size) nwords * sizeof(uint64));
		else if (c->isnull == NULL)
		{
			const uint32 n_safe = n > 16u ? n - 16u : 0;

			if (n_safe > 0)
				sift_colk->lut[SIFT_COLW_32](c->dcode, n_safe, lutbits, tmp);
			else
				memset(tmp, 0, (Size) nwords * sizeof(uint64));
			for (uint32 r = n_safe; r < n; r++)
				if (c->dcode[r] < d->n && sift_col_bit_test(lutbits, c->dcode[r]))
					sift_col_bit_set(tmp, r);
			sift_colk->bits_and(bits, tmp, nwords);
		}
#define FILTER_ACTIVE_BITS(bits, n, pred_expr) \
	do { \
		const uint32 active_w = ((n) + 63u) >> 6; \
		for (uint32 wi = 0; wi < active_w; wi++) \
		{ \
			uint64 w = (bits)[wi]; \
			uint64 keep = 0; \
			while (w != 0) \
			{ \
				const uint32 b = (uint32) __builtin_ctzll(w); \
				const uint32 r = (wi << 6) + b; \
				w &= w - 1u; \
				if (pred_expr) \
					keep |= UINT64CONST(1) << b; \
			} \
			(bits)[wi] = keep; \
		} \
	} while (0)

		else
			FILTER_ACTIVE_BITS(bits, n, c->dcode[r] < d->n && sift_col_bit_test(lutbits, c->dcode[r]));
		if (lutbits != lut_stack)
			pfree(lutbits);
		return;
	}
	if (c->s != NULL && c->slen != NULL)
	{
		FILTER_ACTIVE_BITS(bits, n, cmp_str(c->s[r], c->slen[r], op, t->str_val, t->str_len));
		return;
	}
#undef FILTER_ACTIVE_BITS
	memset(bits, 0, (Size) nwords * sizeof(uint64));
}

void
sift_preagg_cond_eval_batch(const SiftPreaggCondPred *pred,
							const SiftColIn *cols, const SiftDictEnc *const *dicts,
							int nrows, const bool *selected, uint64 *bits)
{
	const uint32 n = nrows > 0 ? (uint32) nrows : 0;
	const uint32 nwords = (uint32) SIFT_COL_NWORDS(n);
	uint64		tmp_stack[256];
	uint64	   *tmp;

	if (n == 0)
		return;
	memset(bits, 0, (Size) nwords * sizeof(uint64));
	{
		const uint32 full = n >> 6;
		const uint32 rem = n & 63u;

		if (full > 0)
			memset(bits, 0xFF, (Size) full * sizeof(uint64));
		if (rem > 0)
			bits[full] = (UINT64CONST(1) << rem) - 1u;
	}
	tmp = nwords <= lengthof(tmp_stack) ? tmp_stack : palloc_array(uint64, nwords);
	if (selected != NULL)
	{
		bools_to_bits(selected, n, tmp, nwords);
		sift_colk->bits_and(bits, tmp, nwords);
	}
	for (uint8 i = 0; i < pred->nterms; i++)
	{
		const SiftPreaggCondTerm *t = &pred->terms[i];
		const SiftColIn *c = &cols[t->leaf];

		if (!sift_col_bits_any(bits, n))
			break;
		if (t->op == SIFT_PCOND_ISNULL)
		{
			if (c->isnull == NULL)
			{
				memset(bits, 0, (Size) nwords * sizeof(uint64));
				break;
			}
			bools_to_bits(c->isnull, n, tmp, nwords);
			sift_colk->bits_and(bits, tmp, nwords);
			continue;
		}
		if (t->op == SIFT_PCOND_NOTNULL)
		{
			if (c->isnull != NULL)
			{
				bools_to_bits(c->isnull, n, tmp, nwords);
				sift_colk->bits_andnot(bits, tmp, nwords);
			}
			continue;
		}
		if (c->isnull != NULL)
		{
			bools_to_bits(c->isnull, n, tmp, nwords);
			sift_colk->bits_andnot(bits, tmp, nwords);
			if (!sift_col_bits_any(bits, n))
				break;
		}
		if (t->val_kind == SIFT_PCOND_VAL_I64)
			eval_term_i64(c->i, n, (SiftPreaggCondOp) t->op, t->val_i64, bits, tmp, nwords);
		else if (t->val_kind == SIFT_PCOND_VAL_F64)
		{
			double		rhs;

			memcpy(&rhs, &t->val_i64, sizeof(rhs));
			eval_term_f64(c->f, n, (SiftPreaggCondOp) t->op, rhs, bits, tmp, nwords);
		}
		else if (t->val_kind == SIFT_PCOND_VAL_STR)
			eval_term_str(c, dicts != NULL ? dicts[t->leaf] : NULL, n, t, bits, tmp, nwords);
		else
		{
			memset(bits, 0, (Size) nwords * sizeof(uint64));
			break;
		}
	}
	if (tmp != tmp_stack)
		pfree(tmp);
}

