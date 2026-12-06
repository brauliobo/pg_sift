/*
 * agg/vexpr/ext_exec.c - vectorized runtime for TEXT ops, JSONB ->>, LIKE/ILIKE, regex, and unconstrained NUMERIC arithmetic.
 */
#include "postgres.h"

#include "fmgr.h"
#include "miscadmin.h"
#include "mb/pg_wchar.h"
#include "port/pg_bitutils.h"
#include "regex/regex.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/formatting.h"
#include "utils/numeric.h"
#include "utils/varlena.h"

#include "agg/ht/ht.h"
#include "agg/kern/int.h"
#include "agg/vexpr.h"
#include "agg/vexpr/ext.h"
#include "agg/vexpr/str.h"
#include "col/api/rel.h"
#include "core/compat.h"

static inline uint64
ext_ones(int w, int nw, uint64 tail)
{
	return w == nw - 1 ? tail : ~UINT64CONST(0);
}

static inline uint64
ext_vword(const SiftVec *v, int w, int nw, uint64 tail)
{
	return v->all_valid ? ext_ones(w, nw, tail) : (v->valid[w] & ext_ones(w, nw, tail));
}

bool
vx_ext_collation_ascii_lower(Oid collid)
{
	static Oid	cached_collid = InvalidOid;
	static bool cached_ok = false;

	if (collid == InvalidOid)
		return false;
	if (sift_ctype_is_c(collid))
		return true;
	if (collid == cached_collid)
		return cached_ok;
	if (GetDatabaseEncoding() != PG_UTF8 || !sift_collation_deterministic(collid))
	{
		cached_collid = collid;
		cached_ok = false;
		return false;
	}
	{
		char	   *low = str_tolower("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 26, collid);
		bool		ok = strcmp(low, "abcdefghijklmnopqrstuvwxyz") == 0;

		pfree(low);
		cached_collid = collid;
		cached_ok = ok;
		return ok;
	}
}

void
vx_ext_load_str_col(SiftVec *d, const SiftVec *src, uint16 n)
{
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	SiftStrView *out = d->data;

	d->all_valid = src->all_valid;
	if (src->all_valid)
		d->valid = NULL;
	else
		for (int w = 0; w < nw; w++)
			d->valid[w] = src->valid[w] & ext_ones(w, nw, tail);
	if (src->type == SVEC_DICT32 || src->dict != NULL)
	{
		const SiftGranuleDict *dict = src->dict;
		const uint32 *codes = src->data;

		for (int w = 0; w < nw; w++)
			for (uint64 m = ext_vword(src, w, nw, tail); m != 0; m &= m - 1)
			{
				const int	row = 64 * w + pg_rightmost_one_pos64(m);
				const uint32 c = codes[row];

				out[row] = sift_vstr_make(dict->bytes + dict->off[c], dict->off[c + 1] - dict->off[c]);
			}
	}
	else
		memcpy(out, src->data, (size_t) n * sizeof(SiftStrView));
}

void
vx_ext_load_str_const(SiftVec *d, const SiftStrView *sv, uint16 n)
{
	SiftStrView *out = d->data;

	d->all_valid = true;
	d->valid = NULL;
	for (uint16 i = 0; i < n; i++)
		out[i] = *sv;
}

void
vx_ext_arith_i16(int32 *o, const int32 *x, const int32 *y, int32 c, bool bk, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f)
{
	switch (code)
	{
		case VOP_ADD: vx_add_i16(o, x, y, c, bk, chk, n, f); break;
		case VOP_SUB: vx_sub_i16(o, x, y, c, bk, chk, n, f); break;
		case VOP_MUL: vx_mul_i16(o, x, y, c, bk, chk, n, f); break;
		case VOP_DIV: vx_div_i16(o, x, y, c, bk, chk, n, f); break;
		case VOP_MOD: vx_mod_i16(o, x, y, c, bk, chk, n, f); break;
		case VOP_NEG: vx_neg_i16(o, x, chk, n, f); break;
		default: vx_abs_i16(o, x, chk, n, f); break;
	}
}

void
vx_ext_arith_f32(double *o, const double *x, const double *y, double c, bool bk, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f)
{
	switch (code)
	{
		case VOP_ADD: vx_add_f32(o, x, y, c, bk, chk, n, f); break;
		case VOP_SUB: vx_sub_f32(o, x, y, c, bk, chk, n, f); break;
		case VOP_MUL: vx_mul_f32(o, x, y, c, bk, chk, n, f); break;
		default: vx_div_f32(o, x, y, c, bk, chk, n, f); break;
	}
}

/* The rows of mask m below the first one an earlier operation failed on (kern.h): an error a function of PostgreSQL raises at once for a later row must not come before the one PostgreSQL raises first */
static const uint64 *
before_fail(uint64 *out, const uint64 *m, const Fail *f, int nw)
{
	if (f->row == INT32_MAX)
		return m;
	for (int w = 0; w < nw; w++)
		out[w] = m[w] & fail_live(f, w);
	return out;
}

/* The rows of register d an operation skipped for an earlier row that failed (before_fail) hold no value: the operations after it read them as NULL; buf is the validity of the register */
static void
vx_ext_drop_dead(SiftVec *d, uint64 *buf, const Fail *f, uint16 n)
{
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);

	if (f->row == INT32_MAX)
		return;
	for (int w = 0; w < nw; w++)
		buf[w] = ext_vword(d, w, nw, tail) & fail_live(f, w);
	d->valid = buf;
	d->all_valid = false;
}

/* In the PG_CATCH of an operation that calls functions of PostgreSQL: a data exception is the error of row f->at, raised at the end of the batch unless an earlier row fails first, as
 * PostgreSQL evaluates the rows in order; errfinish() zeroed the interrupt holdoffs, given back here (holdoff, cancel_holdoff). Any other error is raised at once. */
static void
host_fail(MemoryContext bcx, MemoryContext cx, uint32 holdoff, uint32 cancel_holdoff, Fail *f)
{
	if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
		PG_RE_THROW();
	InterruptHoldoffCount = holdoff;
	QueryCancelHoldoffCount = cancel_holdoff;
	MemoryContextSwitchTo(bcx);
	f->host = CopyErrorData();
	MemoryContextSwitchTo(cx);
	FlushErrorState();
	Assert(f->at < f->row);
	f->row = f->at;
	f->kind = E_HOST;
}

static void
num_arith_rows(SiftVec *d, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f)
{
	const Datum *x = a->data;
	const Datum *y = b->data;
	Datum	   *o = d->data;
	const int	nw = AK_NW(n);

	for (int w = 0; w < nw; w++)
		for (uint64 m = chk[w]; m != 0; m &= m - 1)
		{
			const int	row = f->at = 64 * w + pg_rightmost_one_pos64(m);

			switch (code)
			{
				case VOP_ADD:
					o[row] = DirectFunctionCall2(numeric_add, x[row], y[row]);
					break;
				case VOP_SUB:
					o[row] = DirectFunctionCall2(numeric_sub, x[row], y[row]);
					break;
				case VOP_MUL:
					o[row] = DirectFunctionCall2(numeric_mul, x[row], y[row]);
					break;
				case VOP_NEG:
					o[row] = DirectFunctionCall1(numeric_uminus, x[row]);
					break;
				default:
					o[row] = DirectFunctionCall1(numeric_abs, x[row]);
					break;
			}
		}
}

void
vx_ext_num_arith(MemoryContext bcx, SiftVec *d, uint64 *buf, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f)
{
	uint64		live[SIFT_VEC_WORDS];
	const uint32 holdoff = InterruptHoldoffCount,
				cancel_holdoff = QueryCancelHoldoffCount;
	MemoryContext cx = MemoryContextSwitchTo(bcx);

	chk = before_fail(live, chk, f, AK_NW(n));
	PG_TRY();
	{
		num_arith_rows(d, a, b, code, chk, n, f);
	}
	PG_CATCH();
	{
		host_fail(bcx, cx, holdoff, cancel_holdoff, f);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(cx);
	vx_ext_drop_dead(d, buf, f, n);
}

void
vx_ext_cast_to_datum(MemoryContext bcx, SiftVec *d, const SiftVec *a, SiftVecType from, int scale_from, const uint64 *chk, uint16 n)
{
	Datum	   *o = d->data;
	const int	nw = AK_NW(n);
	MemoryContext old = MemoryContextSwitchTo(bcx);
	Datum		nan_datum = (Datum) 0;
	bool		have_nan = false;

	for (int w = 0; w < nw; w++)
	{
		const uint64 nbits = a->nan != NULL ? a->nan[w] : 0;

		for (uint64 m = chk[w]; m != 0; m &= m - 1)
		{
			const int	bit = pg_rightmost_one_pos64(m);
			const int	row = 64 * w + bit;

			if ((nbits >> bit) & 1)
			{
				if (!have_nan)
				{
					nan_datum = sift_col_nan_numeric();
					have_nan = true;
				}
				o[row] = nan_datum;
			}
			else if (from == SVEC_I32)
				o[row] = DirectFunctionCall1(int4_numeric, Int32GetDatum(((const int32 *) a->data)[row]));
			else if (from == SVEC_I64)
				o[row] = DirectFunctionCall1(int8_numeric, Int64GetDatum(((const int64 *) a->data)[row]));
			else if (from == SVEC_NUM64)
			{
				int64		v = ((const int64 *) a->data)[row];
				SiftI128	w128 = {.lo = (uint64) v,.hi = v < 0 ? -1 : 0};

				o[row] = sift_agg_numeric_from_i128(w128, scale_from);
			}
			else
				o[row] = sift_agg_numeric_from_i128(((const SiftI128 *) a->data)[row], scale_from);
		}
	}
	MemoryContextSwitchTo(old);
}

static inline int
str_cmp_bytes(const char *a, uint32 alen, const char *b, uint32 blen)
{
	int			c = memcmp(a, b, Min(alen, blen));

	return c != 0 ? c : (alen < blen ? -1 : alen > blen);
}

void
vx_ext_cmp_numeric(const SiftVec *a, const SiftVec *b, SiftCmpOp cmp, const uint64 *act, uint16 n, uint64 *true_out)
{
	const Datum *left = a->data,
			   *right = b->data;
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);

	for (int w = 0; w < nw; w++)
	{
		true_out[w] = 0;
		for (uint64 rows = act[w] & ext_vword(a, w, nw, tail) & ext_vword(b, w, nw, tail); rows != 0; rows &= rows - 1)
		{
			const int	bit = pg_rightmost_one_pos64(rows);
			const int	row = 64 * w + bit,
						c = DatumGetInt32(DirectFunctionCall2(numeric_cmp, left[row], right[row]));
			const bool	hit = cmp == SCMP_EQ ? c == 0 : cmp == SCMP_NE ? c != 0 :
				cmp == SCMP_LT ? c < 0 : cmp == SCMP_LE ? c <= 0 : cmp == SCMP_GT ? c > 0 : c >= 0;

			true_out[w] |= (uint64) hit << bit;
		}
	}
}

static SiftVec *
ext_own_reg(SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, size_t reg_bytes, int reg, uint16 n)
{
	SiftVec    *d = &regs[reg];

	d->data = bufs + (size_t) reg * reg_bytes;
	d->valid = valid[reg];
	d->sel = NULL;
	d->len = n;
	d->all_valid = false;
	d->dense = true;
	d->type = SVEC_STRVIEW;
	d->scale = 0;
	d->dict = NULL;
	d->nan = NULL;
	own[reg] = true;
	return d;
}

static void vx_ext_str_unary(MemoryContext bcx, SiftVec *d, const SiftVec *a, bool upper, Oid collid, const uint64 *chk, uint16 n, Fail *f);
static void vx_ext_str_substr(SiftVec *d, const SiftVec *a, const SiftVec *start, const SiftVec *cnt, bool has_cnt, const uint64 *chk, uint16 n, Fail *f);
static void vx_ext_str_concat(MemoryContext bcx, SiftVec *d, const SiftVec *a, const SiftVec *b, bool strict, const uint64 *act, uint16 n, Fail *f);
static void vx_ext_jsonb_text(MemoryContext bcx, SiftVec *d, const SiftVec *doc, const SiftVec *key, const uint64 *act, uint16 n, Fail *f);
static void vx_ext_str_match(MemoryContext bcx, const SiftVec *a, const SiftVexprPat *pat, uint16 flags, const uint64 *act, uint16 n, uint64 *true_out, uint64 *known_out, Fail *f);

static void
ext_op(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f)
{
	const SiftVec a = regs[op->a];
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	uint64		chk[SIFT_VEC_WORDS];

	if (op->op == VOP_STR_MATCH)
	{
		vx_ext_str_match(bcx, &a, op->ext, op->flags, act, n, m_v, m_k, f);
		return;
	}
	if (op->op == VOP_STR_CONCAT)
	{
		const SiftVec b = regs[op->b];

		vx_ext_str_concat(bcx, ext_own_reg(regs, own, valid, bufs, reg_bytes, op->dst, n), &a, &b, (op->flags & VOP_FLAG_STRICT) != 0, act, n, f);
		return;
	}
	if (op->op == VOP_JSONB_TEXT)
	{
		const SiftVec b = regs[op->b];
		SiftVec    *d = ext_own_reg(regs, own, valid, bufs, reg_bytes, op->dst, n);
		SiftVec		doc = a;

		doc.data = (void *) vx_source_of(scratch, a.data, d->data, n, sizeof(Datum), sizeof(SiftStrView));
		vx_ext_jsonb_text(bcx, d, &doc, &b, act, n, f);
		return;
	}
	{
		SiftVec    *d = ext_own_reg(regs, own, valid, bufs, reg_bytes, op->dst, n);

		if (op->op == VOP_STR_UNARY)
		{
			d->all_valid = a.all_valid;
			if (a.all_valid)
				d->valid = NULL;
			for (int w = 0; w < nw; w++)
			{
				uint64		vw = ext_vword(&a, w, nw, tail);

				if (!a.all_valid)
					d->valid[w] = vw;
				chk[w] = act[w] & vw;
			}
			vx_ext_str_unary(bcx, d, &a, op->aux != 0, op->collid, chk, n, f);
		}
		else
		{
			const SiftVec st = regs[op->b];
			const SiftVec ln = op->aux ? regs[op->c] : st;

			d->all_valid = a.all_valid && st.all_valid && (!op->aux || ln.all_valid);
			if (d->all_valid)
				d->valid = NULL;
			for (int w = 0; w < nw; w++)
			{
				uint64		vw = ext_vword(&a, w, nw, tail) & ext_vword(&st, w, nw, tail) & (op->aux ? ext_vword(&ln, w, nw, tail) : ~UINT64CONST(0));

				if (!d->all_valid)
					d->valid[w] = vw;
				chk[w] = act[w] & vw;
			}
			vx_ext_str_substr(d, &a, &st, &ln, op->aux != 0, chk, n, f);
		}
	}
}

void
vx_ext_op_run(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f)
{
	uint64		live[SIFT_VEC_WORDS];
	const uint32 holdoff = InterruptHoldoffCount,
				cancel_holdoff = QueryCancelHoldoffCount;
	MemoryContext cx = CurrentMemoryContext;

	act = before_fail(live, act, f, AK_NW(n));
	PG_TRY();
	{
		ext_op(bcx, regs, own, valid, bufs, scratch, reg_bytes, op, act, n, m_v, m_k, f);
	}
	PG_CATCH();
	{
		host_fail(bcx, cx, holdoff, cancel_holdoff, f);
	}
	PG_END_TRY();
	if (op->op != VOP_STR_MATCH)
		vx_ext_drop_dead(&regs[op->dst], valid[op->dst], f, n);
}

Datum
vx_ext_numeric_from_i128(SiftI128 v, int scale)
{
	char		digits[48];
	char		text[64];
	bool		neg = v.hi < 0;
	uint64		hi = (uint64) v.hi,
				lo = v.lo;
	int			n = 0;

	if (neg)
	{
		lo = ~lo + 1;
		hi = ~hi + (lo == 0);
	}
	while (hi != 0 || lo != 0)
	{
		const unsigned __int128 cur = ((unsigned __int128) hi << 64) | lo;

		digits[n++] = (char) ('0' + (int) (cur % 10));
		hi = (uint64) ((cur / 10) >> 64);
		lo = (uint64) (cur / 10);
	}
	while (n <= scale)
		digits[n++] = '0';
	{
		int			o = 0;

		if (neg)
			text[o++] = '-';
		for (int i = n - 1; i >= 0; i--)
		{
			text[o++] = digits[i];
			if (i == scale && scale > 0)
				text[o++] = '.';
		}
		text[o] = '\0';
	}
	return DirectFunctionCall3(numeric_in, CStringGetDatum(text), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

void
vx_ext_cmp_str(const SiftVec *a, const SiftVec *b, const SiftStrView *bc, bool bk, SiftCmpOp cmp, Oid collid, const uint64 *act, uint16 n, uint64 *true_out)
{
	const SiftStrView *av = a->data;
	const SiftStrView *bv = bk ? NULL : b->data;
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	const bool	byte_cmp = collid == InvalidOid || sift_collate_is_c(collid) ||
		((cmp == SCMP_EQ || cmp == SCMP_NE) && sift_collation_deterministic(collid));
	const char *bcs = bk ? sift_vstr_bytes(bc) : NULL;
	const uint32 bcl = bk ? bc->len : 0;

	for (int w = 0; w < nw; w++)
	{
		uint64		rows = act[w] & ext_vword(a, w, nw, tail) & (bk ? ~UINT64CONST(0) : ext_vword(b, w, nw, tail));
		uint64		res = 0;

		for (; rows != 0; rows &= rows - 1)
		{
			const int	bit = pg_rightmost_one_pos64(rows);
			const int	row = 64 * w + bit;
			const char *as = sift_vstr_bytes(&av[row]);
			const uint32 al = av[row].len;
			const char *bs = bk ? bcs : sift_vstr_bytes(&bv[row]);
			const uint32 bl = bk ? bcl : bv[row].len;
			int			c;
			bool		hit;

			if (byte_cmp)
				c = str_cmp_bytes(as, al, bs, bl);
			else
				c = varstr_cmp(as, (int) al, bs, (int) bl, collid);
			switch (cmp)
			{
				case SCMP_EQ: hit = c == 0; break;
				case SCMP_NE: hit = c != 0; break;
				case SCMP_LT: hit = c < 0; break;
				case SCMP_LE: hit = c <= 0; break;
				case SCMP_GT: hit = c > 0; break;
				default: hit = c >= 0; break;
			}
			res |= (uint64) hit << bit;
		}
		true_out[w] = res;
	}
}

static void
vx_ext_str_unary(MemoryContext bcx, SiftVec *d, const SiftVec *a, bool upper, Oid collid, const uint64 *chk, uint16 n, Fail *f)
{
	const SiftStrView *in = a->data;
	SiftStrView *out = d->data;
	const int	nw = AK_NW(n);
	const bool	c_ctype = collid == InvalidOid || sift_ctype_is_c(collid);
	const bool	ascii_ok = c_ctype || vx_ext_collation_ascii_lower(collid);
	MemoryContext old = MemoryContextSwitchTo(bcx);

	for (int w = 0; w < nw; w++)
		for (uint64 m = chk[w]; m != 0; m &= m - 1)
		{
			const int	row = f->at = 64 * w + pg_rightmost_one_pos64(m);
			const char *s = sift_vstr_bytes(&in[row]);
			const uint32 len = in[row].len;

			if (len == 0)
			{
				out[row] = sift_vstr_make("", 0);
				continue;
			}
			if (ascii_ok && (c_ctype || !sift_like_has_high((const uint8 *) s, len)))
			{
				char		ibuf[16];
				char	   *dst = len <= 12 ? ibuf : palloc(len);

				if (!upper)
					sift_like_fold_ascii((const uint8 *) s, (uint8 *) dst, len);
				else
					for (uint32 i = 0; i < len; i++)
					{
						unsigned char ch = (unsigned char) s[i];

						dst[i] = (ch >= 'a' && ch <= 'z') ? (char) (ch - 32) : (char) ch;
					}
				out[row] = sift_vstr_make(dst, len);
			}
			else
			{
				char	   *conv = upper ? str_toupper(s, len, collid) : str_tolower(s, len, collid);

				out[row] = sift_vstr_make(conv, (uint32) strlen(conv));
			}
		}
	MemoryContextSwitchTo(old);
}

/* The bytes of the character at s[pos] of a string of len bytes that has no terminator: a character cut by the end of the string ends with it */
static inline uint32
mb_step(const char *s, uint32 pos, uint32 len)
{
	return Min((uint32) pg_mblen(s + pos), len - pos);
}

static void
vx_ext_str_substr(SiftVec *d, const SiftVec *a, const SiftVec *start, const SiftVec *cnt, bool has_cnt, const uint64 *chk, uint16 n, Fail *f)
{
	const SiftStrView *in = a->data;
	const int32 *st = start->data;
	const int32 *ln = has_cnt ? cnt->data : NULL;
	SiftStrView *out = d->data;
	const int	nw = AK_NW(n);

	for (int w = 0; w < nw; w++)
		for (uint64 m = chk[w]; m != 0; m &= m - 1)
		{
			const int	row = f->at = 64 * w + pg_rightmost_one_pos64(m);
			const char *s = sift_vstr_bytes(&in[row]);
			const uint32 slen = in[row].len;
			int64		S = st[row];
			int64		L = has_cnt ? ln[row] : 0;
			int64		S1,
						take = 0;

			if (has_cnt && L < 0)
			{
				note(f, row, E_SUBSTR);
				out[row] = sift_vstr_make("", 0);
				continue;
			}
			if (has_cnt)
			{
				int64		E = S + L;

				if (E < 1)
				{
					out[row] = sift_vstr_make("", 0);
					continue;
				}
				S1 = S < 1 ? 1 : S;
				take = E - S1;
				if (take <= 0)
				{
					out[row] = sift_vstr_make("", 0);
					continue;
				}
			}
			else
				S1 = S < 1 ? 1 : S;
			if (!sift_like_has_high((const uint8 *) s, slen))
			{
				uint32		bstart = S1 - 1 >= (int64) slen ? slen : (uint32) (S1 - 1);
				uint32		rem = slen - bstart;
				uint32		blen = has_cnt ? (take >= (int64) rem ? rem : (uint32) take) : rem;

				out[row] = sift_vstr_make(s + bstart, blen);
			}
			else
			{
				uint32		pos = 0;
				int64		skip = S1 - 1;

				while (skip > 0 && pos < slen)
				{
					pos += mb_step(s, pos, slen);
					skip--;
				}
				if (pos >= slen)
				{
					out[row] = sift_vstr_make("", 0);
					continue;
				}
				if (!has_cnt)
					out[row] = sift_vstr_make(s + pos, slen - pos);
				else
				{
					uint32		end = pos;
					int64		left = take;

					while (left > 0 && end < slen)
					{
						end += mb_step(s, end, slen);
						left--;
					}
					out[row] = sift_vstr_make(s + pos, end - pos);
				}
			}
		}
}

static void
vx_ext_str_concat(MemoryContext bcx, SiftVec *d, const SiftVec *a, const SiftVec *b, bool strict, const uint64 *act, uint16 n, Fail *f)
{
	const SiftStrView *av = a->data;
	const SiftStrView *bv = b->data;
	SiftStrView *out = d->data;
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	MemoryContext old = MemoryContextSwitchTo(bcx);

	if (strict)
	{
		d->all_valid = a->all_valid && b->all_valid;
		if (d->all_valid)
			d->valid = NULL;
		else
			for (int w = 0; w < nw; w++)
				d->valid[w] = ext_vword(a, w, nw, tail) & ext_vword(b, w, nw, tail);
	}
	else
	{
		d->all_valid = true;
		d->valid = NULL;
	}
	for (int w = 0; w < nw; w++)
	{
		const uint64 va = ext_vword(a, w, nw, tail);
		const uint64 vb = ext_vword(b, w, nw, tail);
		uint64		rows = strict ? (act[w] & va & vb) : act[w];

		for (; rows != 0; rows &= rows - 1)
		{
			const int	bit = pg_rightmost_one_pos64(rows);
			const int	row = f->at = 64 * w + bit;
			const bool	ha = strict || ((va >> bit) & 1) != 0;
			const bool	hb = strict || ((vb >> bit) & 1) != 0;
			const char *as = ha ? sift_vstr_bytes(&av[row]) : "";
			const uint32 al = ha ? av[row].len : 0;
			const char *bs = hb ? sift_vstr_bytes(&bv[row]) : "";
			const uint32 bl = hb ? bv[row].len : 0;
			const uint32 tot = al + bl;

			if (tot == 0)
				out[row] = sift_vstr_make("", 0);
			else if (bl == 0)
				out[row] = av[row];
			else if (al == 0)
				out[row] = bv[row];
			else
			{
				char		ibuf[16];
				char	   *dst = tot <= 12 ? ibuf : palloc(tot);

				memcpy(dst, as, al);
				memcpy(dst + al, bs, bl);
				out[row] = sift_vstr_make(dst, tot);
			}
		}
	}
	MemoryContextSwitchTo(old);
}

static void
vx_ext_jsonb_text(MemoryContext bcx, SiftVec *d, const SiftVec *doc, const SiftVec *key, const uint64 *act, uint16 n, Fail *f)
{
	const Datum *docs = doc->data;
	const SiftStrView *keys = key->data;
	SiftStrView *out = d->data;
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	MemoryContext old = MemoryContextSwitchTo(bcx);
	FmgrInfo	flinfo;

	fmgr_info(F_JSONB_OBJECT_FIELD_TEXT, &flinfo);
	d->all_valid = false;
	for (int w = 0; w < nw; w++)
	{
		uint64		rows = act[w] & ext_vword(doc, w, nw, tail) & ext_vword(key, w, nw, tail);

		d->valid[w] = 0;
		for (; rows != 0; rows &= rows - 1)
		{
			const int	bit = pg_rightmost_one_pos64(rows);
			const int	row = f->at = 64 * w + bit;
			const char *ks = sift_vstr_bytes(&keys[row]);
			const uint32 kl = keys[row].len;
			char		kbuf[128];
			Datum		kdatum;
			LOCAL_FCINFO(fcinfo, 2);
			Datum		res;

			if (kl <= 126)
			{
				SET_VARSIZE_SHORT(kbuf, kl + VARHDRSZ_SHORT);
				memcpy(kbuf + VARHDRSZ_SHORT, ks, kl);
				kdatum = PointerGetDatum(kbuf);
			}
			else
				kdatum = PointerGetDatum(cstring_to_text_with_len(ks, (int) kl));
			InitFunctionCallInfoData(*fcinfo, &flinfo, 2, InvalidOid, NULL, NULL);
			fcinfo->args[0].value = docs[row];
			fcinfo->args[0].isnull = false;
			fcinfo->args[1].value = kdatum;
			fcinfo->args[1].isnull = false;
			res = jsonb_object_field_text(fcinfo);
			if (kl > 126)
				pfree(DatumGetPointer(kdatum));
			if (!fcinfo->isnull)
			{
				text	   *t = DatumGetTextPP(res);
				const uint32 tl = VARSIZE_ANY_EXHDR(t);

				out[row] = sift_vstr_make(VARDATA_ANY(t), tl);
				if (tl <= 12)
					pfree(t);
				d->valid[w] |= UINT64CONST(1) << bit;
			}
		}
	}
	MemoryContextSwitchTo(old);
}

static bool
like_pg_fallback(const SiftVexprPat *pat, const char *s, uint32 len)
{
	char		sbuf[128];
	text	   *t;
	Datum		res;

	if (len <= 126)
	{
		t = (text *) sbuf;
		SET_VARSIZE_SHORT(sbuf, len + VARHDRSZ_SHORT);
		memcpy(sbuf + VARHDRSZ_SHORT, s, len);
	}
	else
		t = cstring_to_text_with_len(s, (int) len);
	res = DirectFunctionCall2Coll(pat->icase ? texticlike : textlike, pat->collid, PointerGetDatum(t), PointerGetDatum(pat->pat_text));
	if (t != (text *) sbuf)
		pfree(t);
	return DatumGetBool(res);
}

static bool
like_ascii_suffix_ic(const SiftVexprPat *pat, const char *s, uint32 len)
{
	const uint32 nl = pat->nd.len;

	if (len < nl)
		return false;
	if (!pat->c_ctype && pat->nd.has_ik && sift_like_has_high((const uint8 *) s, len))
		return like_pg_fallback(pat, s, len);
	{
		const uint8 *tail = (const uint8 *) s + (len - nl);

		for (uint32 i = 0; i < nl; i++)
		{
			uint8		ch = tail[i];

			if (ch >= 'A' && ch <= 'Z')
				ch += 32;
			if (ch != pat->nd.bytes[i])
				return false;
		}
		return true;
	}
}

static bool
like_ascii_prefix_or_eq_ic(const SiftVexprPat *pat, const char *s, uint32 len, bool exact)
{
	const uint32 nl = pat->nd.len;

	if (!pat->c_ctype && pat->nd.has_ik && sift_like_has_high((const uint8 *) s, len))
		return like_pg_fallback(pat, s, len);
	if (exact ? len != nl : len < nl)
		return false;
	for (uint32 i = 0; i < nl; i++)
	{
		uint8		ch = (uint8) s[i];

		if (ch >= 'A' && ch <= 'Z')
			ch += 32;
		if (ch != pat->nd.bytes[i])
			return false;
	}
	return true;
}

static bool
like_match_row(const SiftVexprPat *pat, const char *s, uint32 len)
{
	if (!pat->ascii_fast || pat->shape == SIFT_LIKE_OTHER)
		return like_pg_fallback(pat, s, len);
	if (!pat->icase)
		return sift_like_shape_holds(pat->shape, &pat->nd, (const uint8 *) s, len);
	switch (pat->shape)
	{
		case SIFT_LIKE_CONTAINS:
			{
				SiftLikeVerdict lv = sift_like_test(&pat->nd, (const uint8 *) s, len);

				if (lv != SIFT_LIKE_MAYBE)
					return lv == SIFT_LIKE_YES;
				if (pat->c_ctype)
					return false;
				return like_pg_fallback(pat, s, len);
			}
		case SIFT_LIKE_PREFIX:
			return like_ascii_prefix_or_eq_ic(pat, s, len, false);
		case SIFT_LIKE_EQUAL:
			return like_ascii_prefix_or_eq_ic(pat, s, len, true);
		case SIFT_LIKE_SUFFIX:
			return like_ascii_suffix_ic(pat, s, len);
		default:
			return like_pg_fallback(pat, s, len);
	}
}

static void
vx_ext_str_match(MemoryContext bcx, const SiftVec *a, const SiftVexprPat *pat, uint16 flags, const uint64 *act, uint16 n, uint64 *true_out, uint64 *known_out, Fail *f)
{
	const SiftStrView *av = a->data;
	const int	nw = AK_NW(n);
	const uint64 tail = AK_TAIL(n);
	const bool	neg = (flags & VOP_FLAG_NEGATE) != 0;
	regex_t    *re = NULL;
	MemoryContext old = MemoryContextSwitchTo(bcx);

	/* a row that raises leaves the words after its own unwritten: they are known to be no row's */
	memset(true_out, 0, nw * sizeof(uint64));
	memset(known_out, 0, nw * sizeof(uint64));
	for (int w = 0; w < nw; w++)
	{
		const uint64 valid = ext_vword(a, w, nw, tail);
		uint64		rows = act[w] & valid;

		known_out[w] = valid;
		for (; rows != 0; rows &= rows - 1)
		{
			const int	bit = pg_rightmost_one_pos64(rows);
			const int	row = f->at = 64 * w + bit;
			const char *s = sift_vstr_bytes(&av[row]);
			const uint32 slen = av[row].len;
			bool		hit;

			if (pat->is_regex)
			{
				pg_wchar	wstack[512];
				pg_wchar   *wbuf;
				int			wlen;
				int			rc;

				if (re == NULL)
					re = RE_compile_and_cache(pat->pat_text, pat->cflags, pat->collid);
				wbuf = slen < 512 ? wstack : palloc((size_t) (slen + 1) * sizeof(pg_wchar));
				wlen = pg_mb2wchar_with_len(s, wbuf, (int) slen);
				rc = pg_regexec(re, wbuf, (size_t) wlen, 0, NULL, 0, NULL, 0);

				if (wbuf != wstack)
					pfree(wbuf);
				if (rc != REG_OKAY && rc != REG_NOMATCH)
				{
					char		errbuf[100];

					pg_regerror(rc, re, errbuf, sizeof(errbuf));
					ereport(ERROR, (errcode(ERRCODE_INVALID_REGULAR_EXPRESSION), errmsg("regular expression failed: %s", errbuf)));
				}
				hit = (rc == REG_OKAY);
			}
			else
				hit = like_match_row(pat, s, slen);
			true_out[w] |= (uint64) (hit != neg) << bit;
		}
	}
	MemoryContextSwitchTo(old);
}
