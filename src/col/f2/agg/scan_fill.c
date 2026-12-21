/*
 * col/f2/agg/scan_fill.c - the decoded values of a batch of the scan of an index or sift_table of format major 2 as the vectors of the columns of the aggregate (col/f2/agg/scan.c).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/win/datebin_pg.h"
#include "agg/expr/str.h"
#include "agg/qual/bqual.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/late_stats.h"
#include "col/f2/agg/scan_int.h"
#include "col/dict_stats.h"
#include "col/shred/pg.h"
#include "table/f2/blob.h"

static bool
any_null(const bool *isnull, int n)
{
	uint64		any = 0;
	int			i = 0;

	for (; i + 8 <= n; i += 8)
	{
		uint64		w;

		memcpy(&w, isnull + i, sizeof(w));
		any |= w;
	}
	for (; i < n; i++)
		any |= isnull[i];
	return any != 0;
}

/* a sift_table keeps the bytes of a text in its cell, and the datum of a wide one (SIFT_COLTAG_WIDE_BLOB): its bytes are the ones after its header */
SiftStrView
sift_f2_agg_text_view(const ColView *cv, int row, bool table)
{
	const uint32 code = cv->dcode != NULL ? cv->dcode[row] : 0;

	if (cv->isnull[row])
		return (SiftStrView) {0};
	if (cv->dcode != NULL)
		return sift_vstr_make(cv->dict->bytes + cv->dict->off[code], cv->dict->off[code + 1] - cv->dict->off[code]);
	if (table && cv->tag != NULL && cv->tag[row] == SIFT_COLTAG_WIDE_BLOB)
		return sift_vstr_make(VARDATA_ANY(cv->s[row]), VARSIZE_ANY_EXHDR(cv->s[row]));
	return sift_vstr_make(cv->s[row], cv->slen[row]);
}

/* the `->>` text of the booleans of a bool leaf */
static void
bool_texts(SiftStrView *out, const ColView *cv, int off, int n)
{
	for (int i = 0; i < n; i++)
		out[i] = cv->i[off + i] ? sift_vstr_make("true", 4) : sift_vstr_make("false", 5);
}

/* The views of the strings of the rows of mask (all n rows when it is NULL): a batch that keeps few rows makes the views of those */
static void
text_views(SiftStrView *out, const ColView *cv, int off, int n, const uint64 *mask, bool table)
{
	if (mask == NULL)
		for (int i = 0; i < n; i++)
			out[i] = sift_f2_agg_text_view(cv, off + i, table);
	else
		for (int w = 0; w < (n + 63) / 64; w++)
			for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
				out[w * 64 + __builtin_ctzll(bits)] = sift_f2_agg_text_view(cv, off + w * 64 + __builtin_ctzll(bits), table);
}

static inline void *
col_buf(AggScan *s, AggCol *c)
{
	if (c->buf == NULL)
		c->buf = MemoryContextAllocAligned(s->cx, SIFT_VEC_LEN * (c->cls == SAGG_C_TEXT || c->cls == SAGG_C_DATUM || c->json ? sizeof(SiftStrView) : sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	return c->buf;
}

static inline void
vec_borrow_or_copy(AggScan *s, AggCol *c, SiftVec *v, const void *src, Size bytes, bool can_borrow)
{
	if (can_borrow)
		v->data = (void *) src;
	else
	{
		void	   *buf = col_buf(s, c);

		v->data = buf;
		memcpy(buf, src, bytes);
	}
}

static void
sift_f2_agg_fill_col(AggScan *s, AggCol *c, const ColView *cv, int off, int n, uint64 part_gen, const uint64 *mask, bool can_borrow)
{
	SiftVec    *v = &c->vec;
	bool		valid_bits = any_null(cv->isnull + off, n);
	const bool	numeric = c->typid == NUMERICOID && cv->tag != NULL;
	bool		nans = false;

	if (valid_bits)
	{
		memset(c->valid, 0, sizeof(c->valid));
		for (int i = 0; i < n; i++)
			c->valid[i >> 6] |= (uint64) !cv->isnull[off + i] << (i & 63);
	}
	if (valid_bits && numeric)
	{
		memset(c->nan, 0, sizeof(c->nan));
		for (int i = 0; i < n; i++)
		{
			const bool	nan = cv->isnull[off + i] && cv->tag[off + i] == SIFT_COLTAG_UNSURE;

			SIFT_INVARIANT(!cv->isnull[off + i] || cv->tag[off + i] != SIFT_COLTAG_NUMBER, "a numeric read as a scaled integer holds no number outside its typmod");
			c->nan[i >> 6] |= (uint64) nan << (i & 63);
			nans |= nan;
		}
	}
	v->dict = NULL;
	switch (c->cls)
	{
		case SAGG_C_F64:
			v->type = SVEC_F64;
			vec_borrow_or_copy(s, c, v, cv->f + off, n * sizeof(double), can_borrow);
			break;
		case SAGG_C_TEXT:
			if (cv->dcode != NULL)
			{
				const uint64 gen = cv->dict->part ? part_gen : 0;
				const uint8 share = c->dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER);

				v->type = SVEC_DICT32;
				c->kdict = (SiftKeyDict) {.d = *cv->dict,.gen = gen};
				v->dict = &c->kdict;
				if (c->dict_caps & AGG_DCAP_GROUP)
					SIFT_EXEC_DICT_STAT_INC(group_batches);
				if (c->dict_caps & AGG_DCAP_DIST)
					SIFT_EXEC_DICT_STAT_INC(dist_batches);
				if ((share & (share - 1)) != 0)
					SIFT_EXEC_DICT_STAT_INC(shared_batches);
				vec_borrow_or_copy(s, c, v, cv->dcode + off, n * sizeof(uint32), can_borrow);
				break;
			}
			v->type = SVEC_STRVIEW;
			v->data = col_buf(s, c);
			if (cv->kind == SIFT_CELL_INT)
				bool_texts(v->data, cv, off, n);
			else
			{
				text_views(v->data, cv, off, n, mask, c->is_table);
				if (mask != NULL)
				{
					for (int w = 0; w < SIFT_VEC_WORDS; w++)
						c->valid[w] = valid_bits ? (c->valid[w] & mask[w]) : mask[w];
					valid_bits = true;
				}
			}
			break;
		default:
			v->type = SVEC_I64;
			vec_borrow_or_copy(s, c, v, cv->i + off, n * sizeof(int64), can_borrow);
			break;
	}
	v->valid = valid_bits ? c->valid : NULL;
	v->nan = nans ? c->nan : NULL;
	v->all_valid = !valid_bits;
	v->len = n; v->dense = true; v->sel = NULL;
}

static void
refuse_nan(const AggCol *c, const SiftBatchSel *bs)
{
	if (!c->nan_ok)
		sift_agg_refuse_nan(&c->vec, bs);
}

static bool
is_exception(const ColView *cv, int r)
{
	return cv->isnull[r] && cv->tag[r] >= SIFT_COLTAG_STRING && cv->tag[r] <= SIFT_COLTAG_ARRAY;
}

/* the integer an integer leaf holds, of the numbers it kept aside for their text (3.0): a containment test compares the value */
static void
fill_held(AggScan *s, AggCol *c, const ColView *cv, int off, int n, const uint64 *mask)
{
	MemoryContext old = MemoryContextSwitchTo(s->batch_cx);

	for (int i = 0; i < n; i++)
	{
		if (!is_exception(cv, off + i) || !((mask[i >> 6] >> (i & 63)) & 1))
			continue;
		s->read_again[i >> 6] |= UINT64CONST(1) << (i & 63);
		if (sift_shred_held_int(cv->xpay[off + i], cv->xplen[off + i], &((int64 *) c->vec.data)[i]))
			c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
	}
	MemoryContextSwitchTo(old);
}

/*
 * A row of a leaf of a key of a document whose value the leaf could not hold has it in the payload of its exception: the rows the batch keeps are read from there, the others stay NULL. A value whose
 * cast raises stays NULL too: the rows of those are returned (NULL: none), for the scan to raise once it knows which rows its batch quals keep
 */
static uint64 *
sift_f2_agg_fill_exceptions(AggScan *s, AggCol *c, const ColView *cv, int off, int n, const uint64 *mask)
{
	SiftVec    *v = &c->vec;
	uint64	   *raises = NULL;

	if (cv->xpay == NULL)
		return NULL;
	if (c->cls == SAGG_C_I64 && !c->jint)
	{
		fill_held(s, c, cv, off, n, mask);
		return NULL;
	}
	for (int i = 0; i < n; i++)
	{
		const int	r = off + i;
		SiftAggJsonValue val;
		SiftAggJsonExc res;

		if (!is_exception(cv, r) || !((mask[i >> 6] >> (i & 63)) & 1))
			continue;
		SIFT_INVARIANT(c->typid != NUMERICOID, "a numeric path is exact before the vector scan starts");
		SIFT_INVARIANT(cv->xpay[r] != NULL, "a value a leaf of a JSON key could not hold has its payload");
		s->read_again[i >> 6] |= UINT64CONST(1) << (i & 63);
		res = sift_agg_json_exception_read(c->typid, c->jsonb_cast, cv->xpay[r], cv->xplen[r], s->batch_cx, &val);
		if (res == SAGG_JX_RAISES)
		{
			raises = raises != NULL ? raises : MemoryContextAllocZero(s->batch_cx, SIFT_VEC_WORDS * sizeof(uint64));
			raises[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		if (res != SAGG_JX_VALUE)
			continue;
		if (c->cls == SAGG_C_TEXT)
			((SiftStrView *) v->data)[i] = sift_vstr_make(val.text, val.tlen);
		else if (c->cls == SAGG_C_F64)
			((double *) v->data)[i] = sift_agg_json_float(c->typid, val.value);
		else
			((int64 *) v->data)[i] = sift_agg_json_int(c->typid, val.value);
		c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
	}
	return raises;
}

static bool
reads_attno(Node *n, void *attno)
{
	return n != NULL && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) attno) || expression_tree_walker(n, reads_attno, attno));
}

/* the batch quals read the column: PostgreSQL casts the value of each row the scan keys and the quals it tests first (the ones that convert no such value) keep */
static bool
quals_read(const AggScan *s, const AggCol *c)
{
	int			attno = c->jmember > 0 ? sift_agg_member_vatt(c->jmember, c->jsonb_cast) : sift_agg_jvatt_base(false, c->jint, c->typid) + c->leaf;

	return (c->jmember > 0 || !c->jsonb_cast) && reads_attno((Node *) s->spec->vqual, &attno);
}

/* PostgreSQL's error for the conversion of row r of the column */
void
sift_f2_agg_raise_row(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r)
{
	if (c->jmember > 0)
		sift_f2_agg_member_raise(s, c, views, tid, r);
	sift_agg_json_exception_raise(c->typid, c->jsonb_cast, views[c->leaf].xpay[r], views[c->leaf].xplen[r], s->batch_cx);
}

/* the rows PostgreSQL casts the column of: those the batch quals keep, or of a column they read themselves those the quals it tests first keep */
static const uint64 *
cast_rows(const AggScan *s, const AggCol *c, const AggRaises *r)
{
	return s->bq == NULL || quals_read(s, c) ? r->uncast.mask : r->kept.mask;
}

static bool
where_col(const AggScan *s, const AggCol *c)
{
	return s->bq != NULL && quals_read(s, c);
}

void
sift_f2_agg_raises(AggScan *s, uint64 *const *cols, int n, AggRaises *r)
{
	r->cols = cols;
	r->kept = r->uncast = s->bs;
	memset(r->rows, 0, sizeof(r->rows));
	memset(r->where, 0, sizeof(r->where));
	if (cols == NULL)
		return;
	if (s->bq != NULL)
		sift_agg_bq_filter(s->bq, &r->kept);
	if (s->bq_uncast != NULL)
		sift_agg_bq_filter(s->bq_uncast, &r->uncast);
	for (int k = 0; k < s->ncols; k++)
		for (int w = 0; cols[k] != NULL && w < (n + 63) / 64; w++)
		{
			const uint64 hit = cols[k][w] & cast_rows(s, &s->cols[k], r)[w];

			r->rows[w] |= hit;
			r->where[w] |= where_col(s, &s->cols[k]) ? hit : 0;
		}
}

/* the cast of column k raised in row i */
bool
sift_f2_agg_col_raises(const AggScan *s, const AggRaises *r, int k, int i)
{
	return r->cols[k] != NULL && ((r->cols[k][i >> 6] & cast_rows(s, &s->cols[k], r)[i >> 6]) >> (i & 63)) & 1;
}

/* PostgreSQL's first error in row i: the cast of the WHERE clause, which it tests first, else the first read of the row it keeps */
void
sift_f2_agg_raise_at(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int i)
{
	for (int where = 1; where >= 0; where--)
		for (int k = 0; k < s->ncols; k++)
		{
			const AggCol *c = &s->cols[k];

			if (where_col(s, c) == where && sift_f2_agg_col_raises(s, r, k, i))
				sift_f2_agg_raise_row(s, c, views, tid, off + i);
		}
}

/* a column that can raise and that only FILTER clauses or aggregates with a FILTER take */
static bool
only_gated(const AggCol *c)
{
	return (c->gates != 0 || c->fcol_used) && !c->ungated && (c->jmember > 0 || (c->json && !c->jtype));
}

bool *
sift_f2_agg_dict_leaves(const AggScan *s)
{
	bool	   *dict_leaf = palloc(Max(s->ncols, 1) * sizeof(bool));

	for (int i = 0; i < s->ncols; i++)
		dict_leaf[i] = col_dict_ok(&s->cols[i]) || s->cols[i].member_key;
	return dict_leaf;
}

static void
promote_vec_stage(AggScan *s, const SiftVec *v, uint8 stage)
{
	if (v == NULL)
		return;
	for (int k = 0; k < s->ncols; k++)
		if (&s->cols[k].vec == v)
		{
			if (stage < s->cols[k].stage)
				s->cols[k].stage = stage;
			return;
		}
	for (int k = 0; k < s->nderived; k++)
		if (&s->derived[k].out.vec == v)
		{
			const SiftAggDerived *dv = &s->derived[k];

			promote_vec_stage(s, dv->src, stage);
			if (dv->prefix != NULL)
				promote_vec_stage(s, &dv->prefix->out.vec, stage);
			for (int c = 0; c < dv->d->ncond; c++)
				promote_vec_stage(s, dv->cond[c], stage);
			for (int c = 0; dv->pg != NULL && c < dv->pg->nin; c++)
				promote_vec_stage(s, dv->pgin[c], stage);
			return;
		}
}

void
sift_f2_agg_cols_setup(AggScan *s)
{
	const SiftAggSpec *spec = s->spec;
	const int	fvec = sift_agg_spec_fvec(spec);
	bool		any_only = false;
	bool		any_gated = false;

	for (int i = 0; i < spec->nkeys; i++)
		promote_vec_stage(s, s->keyvec[i], SAGG_STAGE_GROUP_FILTER);
	for (int i = 0; i < spec->nfcols; i++)
		promote_vec_stage(s, s->argvec[fvec + i], SAGG_STAGE_GROUP_FILTER);
	promote_vec_stage(s, s->scope_member, SAGG_STAGE_GROUP_FILTER);
	for (int k = 0; k < s->ncols; k++)
	{
		AggCol	   *c = &s->cols[k];

		if (c->lane && k > 0)
			c->stage = s->cols[k - 1].stage;
		c->vec.type = c->cls == SAGG_C_F64 ? SVEC_F64 : c->cls == SAGG_C_TEXT ? SVEC_STRVIEW : c->cls == SAGG_C_DATUM ? SVEC_DATUM : SVEC_I64;
		c->vec.typid = c->cls == SAGG_C_DATUM ? c->typid : InvalidOid;
		c->vec.typlen = c->typlen;
		c->vec.typbyval = c->typbyval;
		any_only |= only_gated(c);
		any_gated |= !c->lane && c->stage == SAGG_STAGE_ARG && c->gates != 0 && !c->ungated;
	}
	if (!any_only && (!any_gated || spec->nfilters == 0))
		return;
	s->gate_clause = palloc(sizeof(SiftClause) * spec->nfilters);
	for (int f = 0; f < spec->nfilters; f++)
		if (!sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &s->gate_clause[f]))
		{
			if (any_only)
				SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
			s->gate_clause = NULL;
			return;
		}
	s->has_gated_args = any_gated;
}

/* union into out the rows of s->bs.mask where a FILTER clause prefix reaches column c */
static void
fcol_gate_rows(AggScan *s, const AggCol *c, uint64 *out)
{
	const SiftAggSpec *spec = s->spec;
	const int	fvec = sift_agg_spec_fvec(spec);
	uint64		bits[SIFT_VEC_WORDS];

	for (int f = 0; f < spec->nfilters; f++)
	{
		const SiftClause *cl = &s->gate_clause[f];
		int			first = -1;

		for (int p = 0; p < cl->npred; p++)
			if (cl->pred[p].vec >= 0 && cl->pred[p].vec < spec->nfcols && s->argvec[fvec + cl->pred[p].vec] == &c->vec)
			{
				first = p;
				break;
			}
		if (first < 0)
			continue;
		if (cl->pred[first].group != 0)
			while (first > 0 && cl->pred[first - 1].group == cl->pred[first].group)
				first--;
		if (first == 0)
		{
			memcpy(out, s->bs.mask, sizeof(uint64) * SIFT_VEC_WORDS);
			return;
		}
		else
		{
			SiftClause	prefix = *cl;

			prefix.npred = first;
			memset(bits, 0, sizeof(bits));
			sift_clause_eval(&prefix, s->argvec + fvec, s->bs.n_raw, NULL, bits);
			for (int w = 0; w < SIFT_VEC_WORDS; w++)
				out[w] |= bits[w] & s->bs.mask[w];
		}
	}
}

/*
 * PostgreSQL casts a column that only FILTER clauses or aggregates with a FILTER take for the rows where a FILTER prefix or full FILTER reaches it: those of the rows the quals keep are the rows
 * of the column that raise. The clauses read the derived columns of the rows the quals keep
 */
static void
gate_raises(AggScan *s, uint64 *const *raises)
{
	const SiftBatchSel all = s->bs;
	uint64		keep[SIFT_VEC_WORDS];

	if (s->bq != NULL)
		sift_agg_bq_filter(s->bq, &s->bs);
	sift_f2_agg_derive_columns(s);
	for (int k = 0; k < s->ncols; k++)
		if (raises[k] != NULL && only_gated(&s->cols[k]))
		{
			if (s->cols[k].gates != 0)
				sift_clause_union_rows(s->gate_clause, s->argvec + sift_agg_spec_fvec(s->spec),
									   s->bs.n_raw, s->bs.mask, s->cols[k].gates, s->batch_filter_all_true, keep);
			else
				memset(keep, 0, sizeof(keep));
			if (s->cols[k].fcol_used)
				fcol_gate_rows(s, &s->cols[k], keep);
			for (int w = 0; w < SIFT_VEC_WORDS; w++)
				raises[k][w] &= keep[w];
		}
	s->bs = all;
}

/*
 * PostgreSQL's error for the first row whose cast raises that PostgreSQL casts (one the batch quals keep, or any row of a column they read themselves): in the row, the error PostgreSQL meets first.
 * When sift_f2_agg_raise_kept returns, no row of the batch raises
 */
void
sift_f2_agg_raise_kept(AggScan *s, const ColView *views, const uint64 *tid, uint64 *const *raises, int off, int n)
{
	AggRaises	r;

	if (raises != NULL && s->gate_clause != NULL)
		gate_raises(s, raises);
	sift_f2_agg_raises(s, raises, n, &r);
	for (int w = 0; w < (n + 63) / 64; w++)
		if (r.rows[w] != 0)
			sift_f2_agg_raise_at(s, views, tid, &r, off, w * 64 + __builtin_ctzll(r.rows[w]));
}

/* the presence of the key on each row, from the tags of its leaf (SIFT_COLTAG_ROOTKEY: a document that is no object and holds the key as jsonb_exists finds it); a SQL NULL document has it not */
static void
fill_presence(AggCol *c, const ColView *cv, int off, int n)
{
	SiftVec    *v = &c->vec;

	for (int i = 0; i < n; i++)
		((int64 *) v->data)[i] = cv->keyp != NULL ? cv->keyp[off + i] : sift_key_row_present(cv->isnull[off + i], cv->tag != NULL ? cv->tag[off + i] : 0);
	v->type = SVEC_I64;
	v->valid = NULL;
	v->nan = NULL;
	v->all_valid = true;
	v->len = n;
	v->dense = true;
	v->sel = NULL;
}

static void
sift_f2_agg_fill_type(AggCol *c, const ColView *cv, int off, int n)
{
	static const char *const names[] = {NULL, "string", "number", "boolean", "object", "array", NULL, "null"};
	SiftVec    *v = &c->vec;
	SiftStrView *out = v->data;
	bool		all = true;

	if (c->cls == SAGG_C_BOOL)
	{
		fill_presence(c, cv, off, n);
		return;
	}
	memset(c->valid, 0, (n + 63) / 64 * sizeof(uint64));
	for (int i = 0; i < n; i++)
	{
		const uint8 tag = cv->tag != NULL ? cv->tag[off + i] : 0;
		const uint8 type = cv->isnull[off + i] ? tag : tag == SIFT_COLTAG_NUMBER || tag == SIFT_COLTAG_BOOLEAN ? tag : c->jbase;
		const char *name = type < lengthof(names) ? names[type] : NULL;

		out[i] = name != NULL ? sift_vstr_make(name, strlen(name)) : (SiftStrView) {0};
		c->valid[i >> 6] |= (uint64) (name != NULL) << (i & 63);
		all &= name != NULL;
	}
	v->type = SVEC_STRVIEW;
	v->valid = all ? NULL : c->valid;
	v->nan = NULL;
	v->all_valid = all;
	v->len = n;
	v->dense = true;
	v->sel = NULL;
}

/* The score of each row's hit, as the double PostgreSQL makes of a real for avg() and the like */
static void
sift_f2_agg_fill_score(AggCol *c, const float4 *score, int off, int n)
{
	SiftVec    *v = &c->vec;

	for (int i = 0; i < n; i++)
		((double *) v->data)[i] = score[off + i];
	v->type = SVEC_F64;
	v->valid = NULL;
	v->nan = NULL;
	v->all_valid = true;
	v->len = n;
	v->dense = true;
	v->sel = NULL;
}

/* the values of a leaf, with those of the exceptions of a leaf of a key of a document: the rows whose cast raises (NULL: none) */
static uint64 *
fill_value(AggScan *s, AggCol *c, const ColView *cv, uint64 part_gen, int off, int n, const uint64 *mask, int active)
{
	sift_f2_agg_fill_col(s, c, cv, off, n, sift_agg_dict_gen(s->host, part_gen), active * 2 < n ? mask : NULL, part_gen != 0 && cv->xpay == NULL);
	return c->json ? sift_f2_agg_fill_exceptions(s, c, cv, off, n, mask) : NULL;
}

static uint32
mask_count(const uint64 *mask, int n)
{
	uint32		cnt = 0;

	for (int w = 0; w < (n + 63) / 64; w++)
		cnt += (uint32) pg_popcount64(mask[w]);
	return cnt;
}

void
sift_f2_agg_ensure_col_leaves(AggScan *s, int i, const uint64 *mask, bool count_payload)
{
	const SiftF2Batch *b = s->cur_batch;
	const AggCol *c = &s->cols[i];
	int			leaves[SIFT_COL_MAX_LANES + 2];
	int			nl = 0;

	if (b == NULL || b->load_leaves == NULL || c->leaf < 0)
		return;
	if (c->jmember > 0 && c->member->group >= 0 && !c->member->length)
	{
		if (b->views[c->member->group].isnull == NULL)
			leaves[nl++] = c->member->group;
	}
	else
	{
		if ((b->views[c->leaf].isnull == NULL && b->views[c->leaf].keyp == NULL) ||
			(c->json && !c->jtype && b->views[c->leaf].xpay == NULL))
			leaves[nl++] = c->leaf;
		for (int j = i + 1; j < s->ncols && s->cols[j].lane; j++)
			if (s->cols[j].leaf >= 0 && b->views[s->cols[j].leaf].isnull == NULL)
				leaves[nl++] = s->cols[j].leaf;
	}
	if (nl == 0)
		return;
	b->load_leaves(b->load_ctx, leaves, nl, b->n <= SIFT_VEC_LEN ? mask : NULL, b->n);
	if (count_payload)
		SIFT_EL_ADD(SIFT_EL_PAYLOAD_GRANULE_DECODES, nl);
}

static void
ensure_stage_leaves(AggScan *s, uint8 stage, const uint64 *mask)
{
	const SiftF2Batch *b = s->cur_batch;

	if (b == NULL || b->load_leaves == NULL)
		return;
	for (int i = 0; i < s->ncols; i++)
		if (!s->cols[i].lane && s->cols[i].stage == stage && !sift_f2_agg_col_elided(s, &s->cols[i]))
			sift_f2_agg_ensure_col_leaves(s, i, mask, stage == SAGG_STAGE_ARG);
}

void
sift_f2_agg_fill_one_col(AggScan *s, int i, const ColView *views, const uint64 *tid, const float4 *score, uint64 part_gen, int off, int n, const uint64 *mask, int active, uint64 ***raises)
{
	AggCol	   *c = &s->cols[i];
	const ColView *cv = c->leaf >= 0 ? &views[c->leaf] : NULL;

	if (c->stage == SAGG_STAGE_ARG)
		SIFT_EL_ADD(SIFT_EL_PAYLOAD_COL_FILLS, 1);
	if (c->attno == SIFT_AGG_SCORE_ATTNO)
	{
		c->vec.data = col_buf(s, c);
		sift_f2_agg_fill_score(c, score, off, n);
	}
	else if (c->jtype)
	{
		c->vec.data = col_buf(s, c);
		sift_f2_agg_fill_type(c, cv, off, n);
	}
	else if (c->cls == SAGG_C_DATUM && c->jmember == 0)
	{
		c->vec.data = col_buf(s, c);
		sift_f2_agg_fill_datum(c, views, off, n, s->batch_cx, mask);
	}
	else
	{
		uint64	   *rows;

		if (c->jmember > 0)
			c->vec.data = col_buf(s, c);
		rows = c->jmember > 0 ? sift_f2_agg_fill_member(s, c, views, tid, off, n, mask) : fill_value(s, c, cv, part_gen, off, n, mask, active);

		if (rows != NULL)
		{
			*raises = *raises != NULL ? *raises : MemoryContextAllocZero(s->batch_cx, s->ncols * sizeof(uint64 *));
			(*raises)[i] = rows;
		}
	}
}

static void
fill_stage_cols(AggScan *s, uint8 stage, const ColView *views, const uint64 *tid, const float4 *score, uint64 part_gen, int off, int n, const uint64 *mask, int active, uint64 ***raises)
{
	ensure_stage_leaves(s, stage, mask);
	for (int i = 0; i < s->ncols; i++)
		if (!s->cols[i].lane && s->cols[i].stage == stage && !sift_f2_agg_col_elided(s, &s->cols[i]))
			sift_f2_agg_fill_one_col(s, i, views, tid, score, part_gen, off, n, mask, active, raises);
}

static void
reset_slice_state(AggScan *s)
{
	if (s->batch_cx != NULL)
		MemoryContextReset(s->batch_cx);
	memset(s->read_again, 0, sizeof(s->read_again));
	s->doc_cache = NULL;
	s->doc_cache_n = s->doc_cache_cap = 0;
	s->doc_cache_has_tid = false;
}

static void
count_rereads(AggScan *s, int n)
{
	for (int w = 0; w < (n + 63) / 64; w++)
		s->stats->heap_reread_rows += pg_popcount64(s->read_again[w]);
}

/* Qual-first staged materialization: uncast WHERE -> WHERE -> join -> group/FILTER -> surviving args (skipping empty FILTER gates), preserving PG error order. */
bool
sift_f2_agg_fold_prepare(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n)
{
	uint64	  **raises = NULL;
	SiftBatchSel uncast_bs = s->bs;
	bool		join_filled = false;

	reset_slice_state(s);
	if (s->bq_uncast != NULL)
	{
		fill_stage_cols(s, SAGG_STAGE_UNCAST_WHERE, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
		sift_agg_bq_filter(s->bq_uncast, &s->bs);
		uncast_bs = s->bs;
		if (s->bs.n_active == 0)
		{
			SIFT_EL_ADD(SIFT_EL_REJECTED_GRANULES_SKIPPED, 1);
			count_rereads(s, n);
			return false;
		}
	}
	if (s->bq != NULL && s->pipe != NULL && s->spec->ext != NULL && s->spec->ext->cut_equi_only)
	{
		if (s->bq_uncast == NULL)
			fill_stage_cols(s, SAGG_STAGE_UNCAST_WHERE, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
		fill_stage_cols(s, SAGG_STAGE_JOIN, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
		join_filled = true;
		if (!sift_f2_agg_cut_equi_filter(s, n))
		{
			SIFT_EL_ADD(SIFT_EL_REJECTED_GRANULES_SKIPPED, 1);
			count_rereads(s, n);
			return false;
		}
		uncast_bs = s->bs;
	}
	if (s->bq != NULL)
	{
		fill_stage_cols(s, SAGG_STAGE_WHERE, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
		sift_agg_bq_filter(s->bq, &s->bs);
		if (s->bs.n_active == 0)
		{
			if (raises != NULL)
			{
				AggRaises	r = {.cols = raises,.kept = s->bs,.uncast = uncast_bs};

				for (int k = 0; k < s->ncols; k++)
					for (int w = 0; raises[k] != NULL && w < (n + 63) / 64; w++)
						if (where_col(s, &s->cols[k]))
							r.rows[w] |= raises[k][w] & uncast_bs.mask[w];
				for (int w = 0; w < (n + 63) / 64; w++)
					if (r.rows[w] != 0)
						sift_f2_agg_raise_at(s, views, tid, &r, off, w * 64 + __builtin_ctzll(r.rows[w]));
			}
			SIFT_EL_ADD(SIFT_EL_REJECTED_GRANULES_SKIPPED, 1);
			count_rereads(s, n);
			return false;
		}
	}
	if (!join_filled)
		fill_stage_cols(s, SAGG_STAGE_JOIN, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
	fill_stage_cols(s, SAGG_STAGE_GROUP_FILTER, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
	if (s->has_gated_args && s->gate_clause != NULL)
	{
		for (int f = 0; f < s->spec->nfcols; f++)
			if (s->spec->fcol[f].derive > 0)
				sift_agg_derived_eval(&s->derived[s->spec->fcol[f].derive - 1], &s->bs);
		for (int i = 0; i < s->ncols; i++)
		{
			AggCol	   *c = &s->cols[i];
			uint64		gated[SIFT_VEC_WORDS];
			uint32		gcnt;

			if (c->lane || c->stage != SAGG_STAGE_ARG)
				continue;
			if (c->gates != 0 && !c->ungated)
			{
				sift_clause_union_rows(s->gate_clause, s->argvec + sift_agg_spec_fvec(s->spec),
									   s->bs.n_raw, s->bs.mask, c->gates, s->batch_filter_all_true, gated);
				if ((gcnt = mask_count(gated, n)) == 0)
				{
					SIFT_EL_ADD(SIFT_EL_FILTER_GATED_SKIPS, 1);
					memset(c->valid, 0, sizeof(c->valid));
					c->vec.data = c->buf; c->vec.valid = c->valid; c->vec.nan = NULL;
					c->vec.all_valid = false; c->vec.len = n; c->vec.dense = true; c->vec.sel = NULL;
					continue;
				}
				sift_f2_agg_ensure_col_leaves(s, i, gated, true);
				sift_f2_agg_fill_one_col(s, i, views, tid, score, part_gen, off, n, gated, (int) gcnt, &raises);
			}
			else
			{
				sift_f2_agg_ensure_col_leaves(s, i, s->bs.mask, true);
				sift_f2_agg_fill_one_col(s, i, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
			}
		}
	}
	else
		fill_stage_cols(s, SAGG_STAGE_ARG, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
	if (raises != NULL)
	{
		AggRaises	r;

		if ((s->pipe == NULL || s->emit != NULL) && s->gate_clause != NULL)
			gate_raises(s, raises);
		r = (AggRaises) {.cols = raises,.kept = s->bs,.uncast = uncast_bs};

		for (int k = 0; k < s->ncols; k++)
			for (int w = 0; raises[k] != NULL && w < (n + 63) / 64; w++)
			{
				const uint64 hit = raises[k][w] & cast_rows(s, &s->cols[k], &r)[w];

				r.rows[w] |= hit;
				r.where[w] |= where_col(s, &s->cols[k]) ? hit : 0;
			}
		if (s->pipe != NULL && s->emit == NULL)
		{
			if (s->rows != NULL)
			{
				memcpy(s->tidvec.data, tid + off, n * sizeof(uint64));
				s->tidvec.len = (uint16) n; s->tidvec.all_valid = s->tidvec.dense = true; s->tidvec.type = SVEC_I64;
			}
			sift_f2_agg_pipe_raises(s, views, tid, &r, off, n);
		}
		else
			for (int w = 0; w < (n + 63) / 64; w++)
				if (r.rows[w] != 0)
					sift_f2_agg_raise_at(s, views, tid, &r, off, w * 64 + __builtin_ctzll(r.rows[w]));
	}
	count_rereads(s, n);
	return s->bs.n_active > 0;
}

void
sift_f2_agg_pipe_raises(AggScan *s, const ColView *views, const uint64 *tid, const AggRaises *r, int off, int n)
{
	const SiftBatchSel all = s->bs;
	uint64		gone[SIFT_VEC_WORDS] = {0};
	uint32		left = 0;

	for (int w = 0; w < (n + 63) / 64; w++)
		for (uint64 bits = r->rows[w]; bits != 0; bits &= bits - 1)
		{
			const int	i = w * 64 + __builtin_ctzll(bits);

			if (sift_f2_agg_pipe_raise_row(s, views, tid, r, off, n, i))
				gone[w] |= UINT64CONST(1) << (i & 63);
		}
	s->bs = all;
	for (int w = 0; w < (n + 63) / 64; w++)
		left += (uint32) pg_popcount64(s->bs.mask[w] &= ~gone[w]);
	s->bs.n_active = (uint16) left;
	s->bs.all_active = left == (uint32) n;
}

/* The vectors of the columns of the n rows from off of a batch: the rows of the selection s->bs are the ones that matter. The rows whose cast raises, for sift_f2_agg_raise_kept once the rows
 * that reach the cast are known (NULL: none) */
uint64 **
sift_f2_agg_fill_cols(AggScan *s, const ColView *views, const uint64 *tid, const float4 *score, uint64 part_gen, int off, int n)
{
	uint64	  **raises = NULL;

	reset_slice_state(s);
	for (int i = 0; i < s->ncols; i++)
		if (!s->cols[i].lane)
		{
			sift_f2_agg_ensure_col_leaves(s, i, s->bs.mask, false);
			sift_f2_agg_fill_one_col(s, i, views, tid, score, part_gen, off, n, s->bs.mask, s->bs.n_active, &raises);
		}
	count_rereads(s, n);
	return raises;
}

/* The columns that hold a NaN no aggregate folds, for the rows the selection s->bs keeps */
void
sift_f2_agg_refuse_nans(const AggScan *s)
{
	for (int i = 0; i < s->ncols; i++)
		if (!s->cols[i].lane && s->cols[i].attno != SIFT_AGG_SCORE_ATTNO && !s->cols[i].jtype && s->cols[i].cls != SAGG_C_DATUM &&
			!sift_f2_agg_col_elided(s, &s->cols[i]))
			refuse_nan(&s->cols[i], &s->bs);
}
