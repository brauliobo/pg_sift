/*
 * col/f2/agg/unnest/xtest.c - scope member row filter/sink and per-test dict-bitmask SIMD evaluator for
 * element row tests (single or multi-conjunct ANDs, single or multi-part) (col/f2/agg/unnest/int.h).
 */
/* check-memory: allow-allocs arrays follow the tests of one statement or the elements and dictionary of one granule */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/scope/scope.h"
#include "agg/unnest/unnest.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/int.h"
#include "core/hash.h"

/* ---- scope weights filter and pipe sink ---- */

static uint32
scope_weight_lookup(const SiftScopeWeights *w, Datum value)
{
	uint32		hash = w->hash == NULL ? (uint32) sift_fmix64(value) : DatumGetUInt32(FunctionCall1Coll(w->hash, C_COLLATION_OID, value));
	uint32		i = hash & w->mask;

	while (w->entries[i].count != 0 &&
		   (w->hash == NULL ? w->entries[i].member != value :
			DatumGetInt32(FunctionCall2Coll(w->cmp, C_COLLATION_OID, w->entries[i].member, value)) != 0))
		i = (i + 1) & w->mask;
	return w->entries[i].count;
}

static bool
scope_row_wanted(const SiftScopeWeights *w, const SiftVec *member, uint16 row)
{
	bool		isnull;
	const Datum value = sift_agg_vec_datum(member, row, w->col.typid, 0, &isnull);
	uint32		count;

	if (isnull)
		return false;
	count = scope_weight_lookup(w, value);
	if (!w->byval && member->type != SVEC_DATUM)
		pfree(DatumGetPointer(value));
	return count != 0;
}

bool
sift_f2_unnest_scope_filter(UnRun *u, const SiftF2ExtBatch *b)
{
	const SiftScopeWeights *w = u->spec->scope_weights;
	const SiftVec *member = &b->col[u->scope_col];
	const int	words = (b->n + 63) / 64;
	uint64		any = 0;

	for (int word = 0; word < words; word++)
	{
		uint64		kept = 0;

		for (uint64 bits = u->bs.mask[word]; bits != 0; bits &= bits - 1)
		{
			const uint16 row = (uint16) (word * 64 + __builtin_ctzll(bits));

			if (scope_row_wanted(w, member, row))
				kept |= UINT64CONST(1) << (row & 63);
		}
		u->bs.mask[word] = kept;
		any |= kept;
	}
	return any != 0;
}

void
sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	UnRun	   *u = arg;

	sift_agg_scope_fold(u->spec->scope_weights, u->em.out[u->scope_col], u->pipe->group, bs, keys, args);
}

/* ---- per-test dict-bitmask SIMD evaluator for element row tests ---- */

typedef struct UnXConj
{
	int			vcol;
	int			kcol;			/* kind column for JNULL match under != (-1: none) */
	SiftCmpOp	op;
	bool		is_text;
	bool		has_jnull;
	const char *str_val;
	uint32		str_len;
	int64		i64_val;
	/* per-granule dictionary match cache */
	uint64		dict_gen;
	uint32		nmatch;
	uint32		match_code;
	uint8	   *lut;
	uint32		lut_cap;
} UnXConj;

typedef struct UnXPart
{
	int			nconj;
	UnXConj	   *conj;
} UnXPart;

typedef struct UnXTestItem
{
	bool		active;
	int			stream;
	int			nparts;
	UnXPart		part[SIFT_AGG_XPARTS];
} UnXTestItem;

typedef struct UnXTest
{
	MemoryContext cx;
	int			ntests;
	int			nactive;
	int64		dict_grans;
	int64		str_grans;
	UnXTestItem item[SIFT_AGG_XTESTS];
	uint64	   *keep;
	uint32		cap;
} UnXTest;

static bool
int_cmp_op(Oid fid, SiftCmpOp *op)
{
	switch (fid)
	{
		case F_INT2EQ:
		case F_INT4EQ:
		case F_INT8EQ:
		case F_BOOLEQ:
			*op = SCMP_EQ;
			return true;
		case F_INT2NE:
		case F_INT4NE:
		case F_INT8NE:
		case F_BOOLNE:
			*op = SCMP_NE;
			return true;
		case F_INT2LT:
		case F_INT4LT:
		case F_INT8LT:
			*op = SCMP_LT;
			return true;
		case F_INT2LE:
		case F_INT4LE:
		case F_INT8LE:
			*op = SCMP_LE;
			return true;
		case F_INT2GT:
		case F_INT4GT:
		case F_INT8GT:
			*op = SCMP_GT;
			return true;
		case F_INT2GE:
		case F_INT4GE:
		case F_INT8GE:
			*op = SCMP_GE;
			return true;
		default:
			return false;
	}
}

static bool
parse_elem_cmp(const Node *q, const UnStream *st, MemoryContext cx, bool allow_kind, UnXConj *cj)
{
	const OpExpr *o;
	const Var  *v;
	const Const *c;
	Oid			fid;
	int			col;
	SiftCmpOp	op;

	if (!IsA(q, OpExpr))
		return false;
	o = (const OpExpr *) q;
	if (list_length(o->args) != 2)
		return false;
	v = linitial(o->args);
	c = lsecond(o->args);
	if (!IsA(v, Var) || v->varno != INDEX_VAR || !IsA(c, Const) || c->constisnull)
		return false;
	col = v->varattno - SIFT_AGG_ELEM_VATT;
	if (col < 0 || col >= st->el->ncols || (!allow_kind && st->el->col_kind[col]))
		return false;
	fid = get_opcode(o->opno);
	if (fid == F_TEXTEQ || fid == F_TEXTNE)
	{
		text	   *t;
		uint32		len;
		char	   *copy;

		if (v->vartype != TEXTOID || c->consttype != TEXTOID || !sift_text_bytes_equal(o->inputcollid) ||
			st->etype[col] != SVEC_STRVIEW)
			return false;
		t = DatumGetTextPP(c->constvalue);
		len = (uint32) VARSIZE_ANY_EXHDR(t);
		copy = MemoryContextAlloc(cx, len + 1);
		if (len > 0)
			memcpy(copy, VARDATA_ANY(t), len);
		copy[len] = '\0';
		cj->vcol = col;
		cj->op = fid == F_TEXTEQ ? SCMP_EQ : SCMP_NE;
		cj->is_text = true;
		cj->str_val = copy;
		cj->str_len = len;
		return true;
	}
	if (int_cmp_op(fid, &op))
	{
		if (st->etype[col] != SVEC_I64 || v->vartype != c->consttype)
			return false;
		cj->vcol = col;
		cj->op = op;
		cj->is_text = false;
		cj->i64_val = c->consttype == BOOLOID ? (DatumGetBool(c->constvalue) ? 1 : 0) :
			c->consttype == INT2OID ? DatumGetInt16(c->constvalue) :
			c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
		return true;
	}
	return false;
}

static bool
parse_jnull_kind(const Node *q, const UnStream *st, int *kcol)
{
	const OpExpr *o;
	const Var  *v;
	const Const *c;
	int			col;

	if (!IsA(q, OpExpr))
		return false;
	o = (const OpExpr *) q;
	if (list_length(o->args) != 2 || get_opcode(o->opno) != F_INT8EQ)
		return false;
	v = linitial(o->args);
	c = lsecond(o->args);
	if (!IsA(v, Var) || v->varno != INDEX_VAR || !IsA(c, Const) || c->constisnull || c->consttype != INT8OID)
		return false;
	col = v->varattno - SIFT_AGG_ELEM_VATT;
	if (col < 0 || col >= st->el->ncols || !st->el->col_kind[col] || st->etype[col] != SVEC_I64)
		return false;
	if (DatumGetInt64(c->constvalue) != SIFT_ELEM_KIND_JNULL)
		return false;
	*kcol = col;
	return true;
}

static bool
parse_conjunct(const Node *q, const UnStream *st, MemoryContext cx, UnXConj *cj)
{
	if (IsA(q, List))
		return false;
	*cj = (UnXConj) {.kcol = -1};
	if (parse_elem_cmp(q, st, cx, true, cj))
		return true;
	if (IsA(q, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) q;
		const Node *a;
		const Node *b;
		int			kcol = -1;

		if (be->boolop != OR_EXPR || list_length(be->args) != 2)
			return false;
		a = (const Node *) linitial(be->args);
		b = (const Node *) lsecond(be->args);
		if (parse_elem_cmp(a, st, cx, false, cj) && cj->op == SCMP_NE && parse_jnull_kind(b, st, &kcol))
		{
			cj->has_jnull = true;
			cj->kcol = kcol;
			return true;
		}
		if (parse_elem_cmp(b, st, cx, false, cj) && cj->op == SCMP_NE && parse_jnull_kind(a, st, &kcol))
		{
			cj->has_jnull = true;
			cj->kcol = kcol;
			return true;
		}
	}
	return false;
}

static bool
parse_test_item(const UnRun *u, int k, const List *tq, MemoryContext cx, UnXTestItem *it)
{
	const SiftAggXTest *xt = &u->x->test[k];
	const UnStream *st = &u->st[xt->stream];
	const List *parts = (const List *) linitial(tq);
	const List *ors = (const List *) lthird(tq);
	int			p = 0;

	if (xt->dim >= 0 || xt->ncmps != 0 || ors != NIL || parts == NIL || list_length(parts) > SIFT_AGG_XPARTS)
		return false;
	*it = (UnXTestItem) {.stream = xt->stream,.nparts = list_length(parts)};
	foreach_ptr(List, quals, parts)
	{
		UnXPart    *pt = &it->part[p++];
		int			j = 0;

		if (quals == NIL)
			return false;
		pt->nconj = list_length(quals);
		pt->conj = MemoryContextAllocZero(cx, pt->nconj * sizeof(UnXConj));
		foreach_ptr(Node, q, quals)
		{
			if (!parse_conjunct(q, st, cx, &pt->conj[j++]))
				return false;
		}
	}
	it->active = true;
	return true;
}

void
sift_f2_unnest_xtest_open(UnRun *u)
{
	MemoryContext cx;
	UnXTest	   *xt;
	bool		promoted[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS] = {{0}};
	int			k = 0;

	if (u->ntests == 0 || u->x->test_quals == NIL)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg unnest xtest");
	xt = MemoryContextAllocZero(cx, sizeof(UnXTest));
	xt->cx = cx;
	xt->ntests = u->ntests;
	foreach_ptr(List, tq, u->x->test_quals)
	{
		if (parse_test_item(u, k, tq, cx, &xt->item[k]))
			xt->nactive++;
		else
			xt->item[k].active = false;
		k++;
	}
	if (xt->nactive == 0)
	{
		MemoryContextDelete(cx);
		return;
	}
	/*
	 * Promote text leaves referenced by active tests to SVEC_DICT32 without pre-scanning
	 * parts on disk: ext_child.c decodes clean granules as SVEC_DICT32 and falls back
	 * per-granule to SVEC_STRVIEW on overflow or patched granules.
	 */
	for (int i = 0; i < xt->ntests; i++)
	{
		const UnXTestItem *it = &xt->item[i];
		UnStream   *st = &u->st[it->stream];

		if (!it->active || u->table || !(it->stream > 0 || u->x->row_tests) || st->el->image != 0)
			continue;
		for (int p = 0; p < it->nparts; p++)
		{
			const UnXPart *pt = &it->part[p];

			for (int j = 0; j < pt->nconj; j++)
			{
				const int	c = pt->conj[j].vcol;

				if (!pt->conj[j].is_text || promoted[it->stream][c])
					continue;
				promoted[it->stream][c] = true;
				for (int pc = 0; pc < st->nchild; pc++)
					if (st->child_slot[pc] == c && st->ctype[pc] == SVEC_STRVIEW && st->el->col_leaf[c] >= 0)
					{
						st->ctype[pc] = SVEC_DICT32;
						u->ps.group[it->stream].child[pc].type = SVEC_DICT32;
					}
			}
		}
	}
	u->xtest = xt;
}

void
sift_f2_unnest_xtest_close(UnRun *u)
{
	if (u->xtest != NULL)
	{
		elog(DEBUG1, "sift agg xtest: active=%d/%d dict_grans=" INT64_FORMAT " str_grans=" INT64_FORMAT,
			 u->xtest->nactive, u->xtest->ntests, u->xtest->dict_grans, u->xtest->str_grans);
		MemoryContextDelete(u->xtest->cx);
		u->xtest = NULL;
	}
}

void
sift_f2_unnest_xtest_materialize_rem(UnRun *u, const SiftF2ExtBatch *b, SiftVec ev[][SIFT_AGG_XELEM_COLS], uint32 rem)
{
	const uint32 pwords = (b->n + 63) / 64;

	for (int s = 0; s < u->nst; s++)
	{
		const SiftF2ElemStream *es = &b->elem[s];
		bool		need = false;
		bool		found = false;
		uint32		lo = 0,
					hi = 0;

		for (int k = 0; k < u->ntests; k++)
			if (((rem >> k) & 1) && u->x->test[k].stream == s)
				need = true;
		if (!need)
			continue;
		for (uint32 w = 0; w < pwords; w++)
		{
			const uint64 bits = u->held[w] & (es->doc_valid != NULL ? es->doc_valid[w] : ~UINT64CONST(0));

			if (bits == 0)
				continue;
			if (!found)
			{
				lo = es->layout.offsets[w * 64 + (uint32) __builtin_ctzll(bits)];
				found = true;
			}
			hi = es->layout.offsets[w * 64 + 63 - (uint32) __builtin_clzll(bits) + 1];
		}
		for (int pc = 0; found && lo < hi && pc < u->st[s].nchild; pc++)
		{
			const int	c = u->st[s].child_slot[pc];

			if (ev[s][c].type == SVEC_DICT32)
				sift_f2_unnest_materialize_dict(u, s, c, es, lo, hi, &ev[s][c]);
		}
	}
}

static void
xtest_reserve(UnXTest *xt, uint32 n)
{
	if (n <= xt->cap)
		return;
	xt->cap = Max(n, 2 * xt->cap);
	xt->keep = xt->keep == NULL
		? MemoryContextAllocZero(xt->cx, ((Size) xt->cap / 64 + 2) * sizeof(uint64))
		: repalloc(xt->keep, ((Size) xt->cap / 64 + 2) * sizeof(uint64));
}

static void
xtest_prepare_dict(UnXTest *xt, UnXConj *cj, const SiftGranuleDict *dict)
{
	uint32		nmatch = 0;
	uint32		match_code = 0;

	if (sift_dict_cache_valid(dict, cj->dict_gen))
		return;
	for (uint32 c = 0; c < dict->n; c++)
	{
		const uint32 clen = dict->off[c + 1] - dict->off[c];

		if (clen == cj->str_len && (clen == 0 || memcmp(dict->bytes + dict->off[c], cj->str_val, clen) == 0))
		{
			match_code = c;
			nmatch++;
		}
	}
	if (nmatch > 1 || (nmatch == 1 && dict->n > (uint32) PG_INT32_MAX))
	{
		const uint32 need = dict->n + SIFT_AK_LUT_PAD;

		if (need > cj->lut_cap)
		{
			cj->lut_cap = Max(need, 2 * cj->lut_cap);
			cj->lut = cj->lut == NULL ? MemoryContextAlloc(xt->cx, cj->lut_cap) : repalloc(cj->lut, cj->lut_cap);
		}
		for (uint32 c = 0; c < dict->n; c++)
		{
			const uint32 clen = dict->off[c + 1] - dict->off[c];
			const bool	eq = clen == cj->str_len && (clen == 0 || memcmp(dict->bytes + dict->off[c], cj->str_val, clen) == 0);

			cj->lut[c] = (uint8) (cj->op == SCMP_EQ ? eq : !eq);
		}
		memset(cj->lut + dict->n, 0, SIFT_AK_LUT_PAD);
	}
	cj->dict_gen = dict->gcx_gen;
	cj->nmatch = nmatch;
	cj->match_code = match_code;
}

static void
eval_conj_chunk(const UnXConj *cj, const SiftAggStreamIn *st, uint32 abs_at, uint32 cnt, uint32 nwords, uint64 *bits)
{
	const SiftVec *vvec = &st->ev[cj->vcol];
	const SiftVec *kvec = cj->has_jnull ? &st->ev[cj->kcol] : NULL;
	const SiftGranuleDict *dict = (const SiftGranuleDict *) vvec->dict;
	const bool	is_dict = cj->is_text && vvec->type == SVEC_DICT32 && dict != NULL;
	const uint64 *vvalid = (vvec->all_valid || vvec->valid == NULL) ? NULL : vvec->valid + abs_at / 64;

	if (is_dict)
	{
		const uint32 *codes = (const uint32 *) vvec->data + abs_at;

		if (cj->op == SCMP_NE && cj->nmatch == 0)
		{
			for (uint32 w = 0; w < nwords; w++)
				bits[w] = ~UINT64CONST(0);
		}
		else if (cj->nmatch == 1 && dict->n <= (uint32) PG_INT32_MAX)
			sift_aggk->cmp_i32(bits, (const int32 *) codes, (uint16) cnt, cj->op, (int32) cj->match_code);
		else
			sift_aggk->lut_u32(bits, codes, (uint16) cnt, 0, dict->n, cj->lut);
	}
	else if (cj->is_text)
	{
		const SiftStrView *sv = (const SiftStrView *) vvec->data + abs_at;
		const SiftStrView target = sift_vstr_make(cj->str_val, cj->str_len);

		sift_aggk->cmp_strview_eq(bits, sv, vvalid, (uint16) cnt, target);
		if (cj->op == SCMP_NE)
			for (uint32 w = 0; w < nwords; w++)
				bits[w] = ~bits[w];
	}
	else
	{
		const int64 *vals = (const int64 *) vvec->data + abs_at;

		sift_aggk->cmp_i64(bits, vals, (uint16) cnt, cj->op, cj->i64_val);
	}
	if (vvalid != NULL)
		for (uint32 w = 0; w < nwords; w++)
			bits[w] &= vvalid[w];
	if (kvec != NULL)
	{
		const int64 *kinds = (const int64 *) kvec->data + abs_at;
		const uint64 *kvalid = (kvec->all_valid || kvec->valid == NULL) ? NULL : kvec->valid + abs_at / 64;
		uint64		jbits[SIFT_VEC_WORDS];

		sift_aggk->cmp_i64(jbits, kinds, (uint16) cnt, SCMP_EQ, SIFT_ELEM_KIND_JNULL);
		for (uint32 w = 0; w < nwords; w++)
			bits[w] |= kvalid != NULL ? (jbits[w] & kvalid[w]) : jbits[w];
	}
}

static bool
prepare_part_dicts(UnXTest *xt, UnXPart *pt, const SiftAggStreamIn *st)
{
	for (int j = 0; j < pt->nconj; j++)
	{
		UnXConj    *cj = &pt->conj[j];
		const SiftVec *vvec = &st->ev[cj->vcol];
		const SiftGranuleDict *dict = (const SiftGranuleDict *) vvec->dict;

		if (!cj->is_text || vvec->type != SVEC_DICT32 || dict == NULL)
			continue;
		xtest_prepare_dict(xt, cj, dict);
		if (cj->op == SCMP_EQ && cj->nmatch == 0)
			return false;
	}
	return true;
}

static void
eval_part_span(UnRun *u, UnXTest *xt, const UnXPart *pt, const SiftAggStreamIn *st, uint32 base, uint32 span_lo, uint32 span_hi)
{
	for (uint32 at = span_lo; at < span_hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, span_hi - at);
		const uint32 nwords = (cnt + 63) / 64;
		const uint32 abs_at = base + at;
		uint64		acc[SIFT_VEC_WORDS];

		u->stats->xtest_elems_tested += cnt;
		eval_conj_chunk(&pt->conj[0], st, abs_at, cnt, nwords, acc);
		for (int j = 1; j < pt->nconj; j++)
		{
			uint64		any = 0;
			uint64		cbits[SIFT_VEC_WORDS];

			for (uint32 w = 0; w < nwords; w++)
				any |= acc[w];
			if (any == 0)
				break;
			eval_conj_chunk(&pt->conj[j], st, abs_at, cnt, nwords, cbits);
			for (uint32 w = 0; w < nwords; w++)
				acc[w] &= cbits[w];
		}
		memcpy(xt->keep + at / 64, acc, nwords * sizeof(uint64));
	}
}

static void
eval_item(UnRun *u, UnXTest *xt, int k, const SiftF2ExtBatch *b, const SiftAggStreamIn *st)
{
	UnXTestItem *it = &xt->item[k];
	const uint32 base = st->lay->offsets[0] & ~(uint32) 63;
	const uint32 pwords = (b->n + 63) / 64;
	uint32		offsets[SIFT_VEC_LEN + 1];
	SiftArrayLayout lay = *st->lay;
	uint64		prior[SIFT_VEC_WORDS];
	uint64		scratch[SIFT_VEC_WORDS];
	uint32		hi;

	for (uint32 p = 0; p <= lay.n_parents; p++)
		offsets[p] = lay.offsets[p] - base;
	lay.offsets = offsets;
	hi = offsets[lay.n_parents];
	xtest_reserve(xt, Max(hi, 1));
	for (int p = 0; p < it->nparts; p++)
	{
		UnXPart    *pt = &it->part[p];
		const uint64 *pmask = p == 0 ? u->held : prior;
		uint32		cur_lo = 0,
					cur_hi = 0;
		bool		have_span = false;

		if (!prepare_part_dicts(xt, pt, st))
		{
			memset(u->yes[k], 0, sizeof(u->yes[k]));
			if (p == 0)
				for (uint32 w = 0; w < pwords; w++)
					u->known[k][w] = u->held[w] & (st->doc_valid != NULL ? st->doc_valid[w] : ~UINT64CONST(0));
			return;
		}
		for (uint32 w = 0; w < pwords; w++)
		{
			uint64		bits = pmask[w] & (st->doc_valid != NULL ? st->doc_valid[w] : ~UINT64CONST(0));

			for (; bits != 0; bits &= bits - 1)
			{
				const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);
				const uint32 rlo = offsets[r];
				const uint32 rhi = offsets[r + 1];
				uint32		wlo,
							whi;

				if (rlo >= rhi)
					continue;
				wlo = rlo & ~(uint32) 63;
				whi = Min(hi, (rhi + 63) & ~(uint32) 63);
				if (!have_span)
				{
					cur_lo = wlo;
					cur_hi = whi;
					have_span = true;
				}
				else if (wlo <= cur_hi)
					cur_hi = Max(cur_hi, whi);
				else
				{
					eval_part_span(u, xt, pt, st, base, cur_lo, cur_hi);
					cur_lo = wlo;
					cur_hi = whi;
				}
			}
		}
		if (have_span)
			eval_part_span(u, xt, pt, st, base, cur_lo, cur_hi);
		sift_unnest_any(&lay, xt->keep, pmask, st->doc_valid, u->yes[k], p == 0 ? u->known[k] : scratch);
		if (p + 1 < it->nparts)
			memcpy(prior, u->yes[k], sizeof(prior));
	}
}

uint32
sift_f2_unnest_xtest_eval(UnRun *u, const SiftF2ExtBatch *b, const SiftAggStreamIn *in)
{
	UnXTest	   *xt = u->xtest;
	const SiftF2PullStats *ps;
	uint32		handled = 0;

	if (xt == NULL)
		return 0;
	ps = u->pull != NULL ? sift_f2_pull_stats(u->pull) : NULL;
	if (ps != NULL)
	{
		xt->dict_grans = ps->child_dict_granules;
		xt->str_grans = ps->child_str_granules;
	}
	for (int k = 0; k < xt->ntests; k++)
		if (xt->item[k].active)
		{
			eval_item(u, xt, k, b, &in[xt->item[k].stream]);
			handled |= UINT32_C(1) << k;
		}
	return handled;
}
