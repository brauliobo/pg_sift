/*
 * col/f2/agg/unnest/xtest.c - scope member row filter/sink and dict-bitmask SIMD evaluator for simple == / != element row tests
 * (col/f2/agg/unnest/int.h).
 */
/* check-memory: allow-allocs arrays follow the tests of one statement or the elements and dictionary of one granule */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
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
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scope/route.h"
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

	sift_agg_scope_fold(u->spec->scope_weights, u->out[u->scope_col], u->pipe->group, bs, keys, args);
}

/* ---- dict-bitmask SIMD evaluator for simple == / != element row tests ---- */

typedef struct UnXTestItem
{
	int			stream;
	int			vcol;
	int			kcol;			/* kind column for JNULL match under != (-1: none) */
	SiftCmpOp	op;				/* SCMP_EQ or SCMP_NE */
	bool		is_text;
	bool		has_jnull;
	const char *str_val;
	uint32		str_len;
	int64		i64_val;
	/* per-granule dictionary match cache */
	int64		dict_gran;
	const SiftGranuleDict *last_dict;
	uint32		nmatch;
	uint32		match_code;
	uint8	   *lut;
	uint32		lut_cap;
} UnXTestItem;

typedef struct UnXTest
{
	MemoryContext cx;
	int			ntests;
	UnXTestItem item[SIFT_AGG_XTESTS];
	uint64	   *keep;
	uint32		cap;
} UnXTest;

/*
 * Check whether an element leaf of a sift_col index has zero chunk-level overflow
 * across all parts/granules the scan can touch. SVEC_DICT32 decoding does not
 * inspect variant exception payloads, so any granule with SIFT_CHUNK_HAS_OVERFLOW
 * on the leaf stays on SVEC_STRVIEW so poison_parents routes overflow rows to PG.
 */
static bool
leaf_dict_safe(Relation host, bool table, const struct SiftScopeRouter *router, int leaf)
{
	const SiftPlanSnapshot *plan;
	MemoryContext cx;
	bool		safe = true;

	if (table || leaf < 0 || sift_stage_has_pending(host))
		return false;
	plan = sift_plan_cache_get(host, CurrentMemoryContext);
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift xtest dict check", ALLOCSET_SMALL_SIZES);
	for (int p = 0; safe && p < plan->npartitions; p++)
	{
		const SiftPartitionEntry *e = &plan->partitions[p];

		CHECK_FOR_INTERRUPTS();
		for (int j = 0; safe && j < plan->partlists[p].nparts; j++)
		{
			const SiftPartDesc *d = &plan->partlists[p].parts[j];
			MemoryContext old;
			SiftPart   *part;
			uint64		len = 0;
			const SiftVariantExcSummary *exc;

			if (router != NULL && !sift_scope_router_wants_part(router, d->part_gen))
				continue;
			if (BlockNumberIsValid(d->col_delta_blk))
			{
				safe = false;
				break;
			}
			old = MemoryContextSwitchTo(cx);
			part = sift_part_open_desc(host, d, (uint32) e->part_id);
			if (leaf >= part->hdr.ncols)
				safe = false;
			else if ((exc = sift_part_read_section(host, part, SEC_VARIANT_EXC, &len)) != NULL)
			{
				const SiftGranuleDesc *dir = NULL;
				const uint32 nexc = (uint32) (len / sizeof(*exc));

				for (uint32 i = 0; safe && i < nexc; i++)
				{
					SiftLazyGranule lg;
					SiftGranuleView v;

					if (exc[i].col != leaf)
						continue;
					if (router != NULL && !sift_scope_router_wants(router, d->part_gen, exc[i].granule))
						continue;
					if (dir == NULL)
						dir = sift_part_granule_dir(host, part);
					sift_lazy_granule_open_desc(host, part, exc[i].granule, &dir[exc[i].granule], &lg);
					v = sift_granule_open_part(host, part, lg.rec, lg.gd.data_len, &lg.gd);
					if (v.hdr->chunks[leaf + 1].flags & SIFT_CHUNK_HAS_OVERFLOW)
						safe = false;
					pfree(lg.rec);
				}
			}
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
	}
	MemoryContextDelete(cx);
	return safe;
}

static bool
parse_elem_cmp(const Node *q, const UnStream *st, MemoryContext cx, UnXTestItem *it)
{
	const OpExpr *o;
	const Var  *v;
	const Const *c;
	Oid			fid;
	int			col;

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
	if (col < 0 || col >= st->nchild || st->el->col_kind[col])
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
		it->vcol = col;
		it->op = fid == F_TEXTEQ ? SCMP_EQ : SCMP_NE;
		it->is_text = true;
		it->str_val = copy;
		it->str_len = len;
		return true;
	}
	if (fid == F_INT2EQ || fid == F_INT2NE || fid == F_INT4EQ || fid == F_INT4NE || fid == F_INT8EQ || fid == F_INT8NE)
	{
		if (st->etype[col] != SVEC_I64 || v->vartype != c->consttype)
			return false;
		it->vcol = col;
		it->op = (fid == F_INT2EQ || fid == F_INT4EQ || fid == F_INT8EQ) ? SCMP_EQ : SCMP_NE;
		it->is_text = false;
		it->i64_val = c->consttype == INT2OID ? DatumGetInt16(c->constvalue) :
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
	if (col < 0 || col >= st->nchild || !st->el->col_kind[col] || st->etype[col] != SVEC_I64)
		return false;
	if (DatumGetInt64(c->constvalue) != SIFT_ELEM_KIND_JNULL)
		return false;
	*kcol = col;
	return true;
}

static bool
parse_test_item(const UnRun *u, int k, const List *tq, MemoryContext cx, UnXTestItem *it)
{
	const SiftAggXTest *xt = &u->x->test[k];
	const UnStream *st = &u->st[xt->stream];
	const List *parts = (const List *) linitial(tq);
	const List *ors = (const List *) lthird(tq);
	const List *quals;
	const Node *q;

	if (xt->ncmps != 0 || ors != NIL || list_length(parts) != 1)
		return false;
	quals = (const List *) linitial(parts);
	if (list_length(quals) != 1)
		return false;
	q = (const Node *) linitial(quals);
	if (IsA(q, List))
		return false;
	*it = (UnXTestItem) {.stream = xt->stream,.kcol = -1,.dict_gran = -1};
	if (parse_elem_cmp(q, st, cx, it))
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
		if (parse_elem_cmp(a, st, cx, it) && it->op == SCMP_NE && parse_jnull_kind(b, st, &kcol))
		{
			it->has_jnull = true;
			it->kcol = kcol;
			return true;
		}
		if (parse_elem_cmp(b, st, cx, it) && it->op == SCMP_NE && parse_jnull_kind(a, st, &kcol))
		{
			it->has_jnull = true;
			it->kcol = kcol;
			return true;
		}
	}
	return false;
}

void
sift_f2_unnest_xtest_open(UnRun *u, const struct SiftScopeRouter *router)
{
	MemoryContext cx;
	UnXTest	   *xt;
	bool		checked[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS] = {{0}};
	int			k = 0;

	if (u->ntests == 0 || u->x->test_quals == NIL)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg unnest xtest");
	xt = MemoryContextAllocZero(cx, sizeof(UnXTest));
	xt->cx = cx;
	xt->ntests = u->ntests;
	foreach_ptr(List, tq, u->x->test_quals)
	{
		if (!parse_test_item(u, k, tq, cx, &xt->item[k]))
		{
			MemoryContextDelete(cx);
			return;
		}
		k++;
	}
	for (int i = 0; i < xt->ntests; i++)
	{
		const UnXTestItem *it = &xt->item[i];
		UnStream   *st = &u->st[it->stream];
		const int	c = it->vcol;

		if (!it->is_text || checked[it->stream][c])
			continue;
		checked[it->stream][c] = true;
		if ((it->stream > 0 || u->x->row_tests) && st->el->image == 0 && st->ctype[c] == SVEC_STRVIEW &&
			leaf_dict_safe(u->host, u->table, router, st->el->col_leaf[c]))
		{
			st->ctype[c] = SVEC_DICT32;
			u->ps.group[it->stream].child[c].type = SVEC_DICT32;
		}
	}
	u->xtest = xt;
}

void
sift_f2_unnest_xtest_close(UnRun *u)
{
	if (u->xtest != NULL)
	{
		MemoryContextDelete(u->xtest->cx);
		u->xtest = NULL;
	}
}

bool
sift_f2_unnest_xtest_active(const UnRun *u)
{
	return u->xtest != NULL;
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
xtest_prepare_dict(UnXTest *xt, UnXTestItem *it, const SiftGranuleDict *dict, int64 gran)
{
	uint32		nmatch = 0;
	uint32		match_code = 0;

	if (gran >= 0 && gran == it->dict_gran && dict == it->last_dict)
		return;
	for (uint32 c = 0; c < dict->n; c++)
	{
		const uint32 clen = dict->off[c + 1] - dict->off[c];

		if (clen == it->str_len && (clen == 0 || memcmp(dict->bytes + dict->off[c], it->str_val, clen) == 0))
		{
			match_code = c;
			nmatch++;
		}
	}
	if (nmatch > 1 || (nmatch == 1 && dict->n > (uint32) PG_INT32_MAX))
	{
		const uint32 need = dict->n + SIFT_AK_LUT_PAD;

		if (need > it->lut_cap)
		{
			it->lut_cap = Max(need, 2 * it->lut_cap);
			it->lut = it->lut == NULL ? MemoryContextAlloc(xt->cx, it->lut_cap) : repalloc(it->lut, it->lut_cap);
		}
		for (uint32 c = 0; c < dict->n; c++)
		{
			const uint32 clen = dict->off[c + 1] - dict->off[c];
			const bool	eq = clen == it->str_len && (clen == 0 || memcmp(dict->bytes + dict->off[c], it->str_val, clen) == 0);

			it->lut[c] = (uint8) (it->op == SCMP_EQ ? eq : !eq);
		}
		memset(it->lut + dict->n, 0, SIFT_AK_LUT_PAD);
	}
	it->dict_gran = gran;
	it->last_dict = dict;
	it->nmatch = nmatch;
	it->match_code = match_code;
}

static void
eval_item(UnRun *u, UnXTest *xt, int k, const SiftF2ExtBatch *b, const SiftAggStreamIn *st, int64 gran)
{
	UnXTestItem *it = &xt->item[k];
	const uint32 base = st->lay->offsets[0] & ~(uint32) 63;
	const uint32 pwords = (b->n + 63) / 64;
	uint32		offsets[SIFT_VEC_LEN + 1];
	SiftArrayLayout lay = *st->lay;
	const SiftVec *vvec = &st->ev[it->vcol];
	const SiftVec *kvec = it->has_jnull ? &st->ev[it->kcol] : NULL;
	const SiftGranuleDict *dict = (const SiftGranuleDict *) vvec->dict;
	const bool	is_dict = it->is_text && vvec->type == SVEC_DICT32 && dict != NULL;
	uint32		lo;
	uint32		hi;

	for (uint32 p = 0; p <= lay.n_parents; p++)
		offsets[p] = lay.offsets[p] - base;
	lay.offsets = offsets;
	lo = offsets[0];
	hi = offsets[lay.n_parents];
	if (is_dict)
	{
		xtest_prepare_dict(xt, it, dict, gran);
		if (it->op == SCMP_EQ && it->nmatch == 0)
		{
			memset(u->yes[k], 0, sizeof(u->yes[k]));
			for (uint32 w = 0; w < pwords; w++)
				u->known[k][w] = u->held[w] & (st->doc_valid != NULL ? st->doc_valid[w] : ~UINT64CONST(0));
			return;
		}
	}
	xtest_reserve(xt, hi);
	for (uint32 at = lo & ~(uint32) 63; at < hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, hi - at);
		const uint32 nwords = (cnt + 63) / 64;
		const uint32 abs_at = base + at;
		const uint64 *vvalid = (vvec->all_valid || vvec->valid == NULL) ? NULL : vvec->valid + abs_at / 64;
		uint64		bits[SIFT_VEC_WORDS];

		if (is_dict)
		{
			const uint32 *codes = (const uint32 *) vvec->data + abs_at;

			if (it->op == SCMP_NE && it->nmatch == 0)
			{
				for (uint32 w = 0; w < nwords; w++)
					bits[w] = ~UINT64CONST(0);
			}
			else if (it->nmatch == 1 && dict->n <= (uint32) PG_INT32_MAX)
				sift_aggk->cmp_i32(bits, (const int32 *) codes, (uint16) cnt, it->op, (int32) it->match_code);
			else
				sift_aggk->lut_u32(bits, codes, (uint16) cnt, 0, dict->n, it->lut);
		}
		else if (it->is_text)
		{
			const SiftStrView *sv = (const SiftStrView *) vvec->data + abs_at;
			const SiftStrView target = sift_vstr_make(it->str_val, it->str_len);

			sift_aggk->cmp_strview_eq(bits, sv, (uint16) cnt, target);
			if (it->op == SCMP_NE)
				for (uint32 w = 0; w < nwords; w++)
					bits[w] = ~bits[w];
		}
		else
		{
			const int64 *vals = (const int64 *) vvec->data + abs_at;

			sift_aggk->cmp_i64(bits, vals, (uint16) cnt, it->op, it->i64_val);
		}
		for (uint32 w = 0; w < nwords; w++)
			xt->keep[at / 64 + w] = vvalid != NULL ? (bits[w] & vvalid[w]) : bits[w];
		if (kvec != NULL)
		{
			const int64 *kinds = (const int64 *) kvec->data + abs_at;
			const uint64 *kvalid = (kvec->all_valid || kvec->valid == NULL) ? NULL : kvec->valid + abs_at / 64;
			uint64		jbits[SIFT_VEC_WORDS];

			sift_aggk->cmp_i64(jbits, kinds, (uint16) cnt, SCMP_EQ, SIFT_ELEM_KIND_JNULL);
			for (uint32 w = 0; w < nwords; w++)
				xt->keep[at / 64 + w] |= kvalid != NULL ? (jbits[w] & kvalid[w]) : jbits[w];
		}
	}
	sift_unnest_any(&lay, xt->keep, u->held, st->doc_valid, u->yes[k], u->known[k]);
}

bool
sift_f2_unnest_xtest_eval(UnRun *u, const SiftF2ExtBatch *b, const SiftAggStreamIn *in)
{
	UnXTest	   *xt = u->xtest;
	int64		gran;

	if (xt == NULL)
		return false;
	gran = u->pull != NULL ? sift_f2_pull_stats(u->pull)->granules_read : -1;
	for (int k = 0; k < xt->ntests; k++)
		eval_item(u, xt, k, b, &in[xt->item[k].stream], gran);
	return true;
}
