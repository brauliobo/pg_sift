/*
 * col/f2/agg/unnest/run.c - the aggregate scan of a LATERAL unnest of an array column (col/f2/agg/unnest/run.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"

#include "agg/pg_exec.h"
#include "agg/qual/qual.h"
#include "agg/scope/scope.h"
#include "col/am/preds.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/store/store.h"

static SiftVecType
vec_type(SiftAggClass cls)
{
	return cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
}

/* the "<doc>#present" leaf of a shredded document, whose NULL slots are the SQL NULL documents an IS [NOT] NULL of the document tests (agg/plan/qual.c checks it exists); -1: a document stored whole */
static int
present_leaf(const UnLeaves *r, int attno)
{
	for (int i = r->first[attno]; i < r->schema->ncols && r->schema->cols[i].attno == attno; i++)
		if (sift_col_def_is_present(&r->schema->cols[i]))
			return i;
	return -1;
}

/* the leaf a column of the scan is: the one of a key of a jsonb document a qual or an expression names, the one jleaf names, the presence of a document read whole, or the first one of the attribute */
static int
leaf_of(const UnLeaves *r, const SiftAggCol *c)
{
	int			present;

	if (sift_agg_vatt_is_json(c->attno))
		return sift_agg_vatt_leaf(c->attno);
	if (c->jleaf > 0)
		return c->jleaf - 1;
	present = c->typid == JSONBOID ? present_leaf(r, c->attno) : -1;
	return present >= 0 ? present : r->first[c->attno];
}

/* the column of the batch that is leaf `leaf`, which the statement may not read itself: the source of the value of a member that is a column of the index, or the presence of a document */
static int
source_col(UnRun *u, const UnLeaves *r, int leaf, Oid typid)
{
	const SiftAggCol c = {.attno = 1,.typid = typid,.jleaf = leaf + 1};
	const int	before = u->ncols;
	const int	i = sift_f2_unnest_col_index(u, r, &c, false);

	if (u->ncols > before)
		u->cols[i].read = false;
	return i;
}

/* the vector a leaf of the given store decodes to */
static SiftAggClass
leaf_class(const SiftColDef *d)
{
	return d->store == SIFT_COLS_STR ? SAGG_C_TEXT : d->store == SIFT_COLS_F8 ? SAGG_C_F64 : SAGG_C_I64;
}

/* the column of the batch that is whether the document has the key of a leaf (jsonb_exists): a key-presence mask of the pull, beside which the pull decodes the leaf as it stores it */
static int
presence_col(UnRun *u, const UnLeaves *r, int leaf)
{
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].mask > 0 && u->cols[i].leaf == leaf)
			return i;
	sift_f2_unnest_grow_cols(u);
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = leaf_class(&r->schema->cols[leaf]),.typid = BOOLOID,.read = true,.mask = ++u->nmasks};
	return u->ncols++;
}

int
sift_f2_unnest_col_index(UnRun *u, const UnLeaves *r, const SiftAggCol *c, bool month)
{
	const int	leaf = leaf_of(r, c);
	const char *key;
	int			keylen;

	if (c->jmember > 0)
		return sift_f2_unnest_member_col(u, r, c);
	if (sift_agg_vatt_is_member(c->attno))
	{
		const SiftAggCol m = sift_agg_member_col(u->spec, c->attno);

		return sift_f2_unnest_member_col(u, r, &m);
	}
	if (sift_agg_vatt_is_presence(c->attno) || (c->jtype && c->typid == BOOLOID))
		return presence_col(u, r, leaf);
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].leaf == leaf && !u->cols[i].member && u->cols[i].mask == 0 && u->cols[i].month == month && u->cols[i].jint == c->jint)
			return i;
	sift_f2_unnest_grow_cols(u);
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = sift_agg_unnest_class(c->typid),.month = month,.json = (c->jleaf > 0 || sift_agg_vatt_is_json(c->attno)) && !sift_col_def_arrlen_lane(&r->schema->cols[leaf]),.typid = c->typid,
		.jint = c->jint || sift_agg_vatt_is_int_cast(c->attno),.read = true};
	if (r->key_leaf[leaf] && sift_f2_def_top_key(&r->schema->cols[leaf], &key, &keylen))
	{
		u->cols[u->ncols].json = true;
		u->cols[u->ncols].key = key;
		u->cols[u->ncols].keylen = keylen;
		u->cols[u->ncols].heap_att = heap_attno(u, r->schema->cols[leaf].attno);
	}
	return u->ncols++;
}

/* the vector of the pipe a column of the statement is read from: a column of the table, the column of the element, or what the pairs compute from them */
static int
slot_of(UnRun *u, const UnLeaves *r, const SiftAggCol *c, bool month)
{
	if (sift_agg_col_is_flag(c))
	{
		u->flag_used[c->attno - SIFT_AGG_XFLAG_VATT] = true;
		return flag_slot(u, c->attno - SIFT_AGG_XFLAG_VATT);
	}
	if (c->derive > 0)
		return u->ncols + u->nel + c->derive - 1;
	if (c->src == SAGG_SRC_ELEM)
	{
		u->eused[c->slot] = true;
		return u->ncols + c->slot;
	}
	if (c->src == SAGG_SRC_DIM)
		return sift_agg_pipe_dim_slot(u->pipe, c->dim, c->slot);
	return sift_f2_unnest_col_index(u, r, c, month);
}

/* Each column of the table the pairs of spec read (a key with month: its month is the key) */
typedef void (*UnColFn) (void *arg, const SiftAggCol *c, bool month);

static void
attr_cols(const SiftAggSpec *spec, UnColFn fn, void *arg)
{
	const SiftAggExt *x = spec->ext;

	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src == SAGG_SRC_ATTR && spec->key[i].derive == 0)
			fn(arg, &spec->key[i], sift_agg_key_bin(spec, i) != NULL);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		if (sift_agg_vec_col(spec, v) != NULL && sift_agg_vec_col(spec, v)->src == SAGG_SRC_ATTR && sift_agg_vec_col(spec, v)->derive == 0 && !sift_agg_col_is_flag(sift_agg_vec_col(spec, v)))
			fn(arg, sift_agg_vec_col(spec, v), false);
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

				fn(arg, &key, false);
			}
	for (int i = 0; i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0 && !sift_agg_col_is_flag(&x->rcol[i]))
			fn(arg, &x->rcol[i], false);
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(&it.col[c]))
					fn(arg, &it.col[c], false);
			continue;
		}
		for (int c = 0; c <= d->ncond; c++)
			if ((c == 0 ? d->src : d->cond[c - 1]).src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(c == 0 ? &d->src : &d->cond[c - 1]))
				fn(arg, c == 0 ? &d->src : &d->cond[c - 1], false);
	}
	for (int i = 0; x->where != NIL && i < spec->nfcols; i++)
		if (spec->fcol[i].src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(&spec->fcol[i]))
			fn(arg, &spec->fcol[i], false);
}

typedef struct ColsOf
{
	UnRun	   *u;
	const UnLeaves *r;
} ColsOf;

static void
add_col(void *arg, const SiftAggCol *c, bool month)
{
	const ColsOf *co = arg;

	sift_f2_unnest_col_index(co->u, co->r, c, month);
}

static void
setup_cols(UnRun *u, const UnLeaves *r)
{
	attr_cols(u->spec, add_col, &(ColsOf) {u, r});
	u->scope_col = u->spec->scope_weights != NULL ? sift_f2_unnest_col_index(u, r, &u->spec->scope_weights->col, false) : -1;
	for (int k = 0; k < u->ntests; k++)
	{
		for (int c = 0; c < u->x->test[k].ncmps; c++)
		{
			const SiftAggXCmp *cmp = &u->x->test[k].cmp[c];
			const SiftAggCol outer = {.attno = cmp->outer,.typid = cmp->outer_type};

			u->outer_slot[k * SIFT_AGG_XCMPS + c] = sift_f2_unnest_col_index(u, r, &outer, false);
		}
		u->doc_slot[k] = u->x->test[k].doc_leaf >= 0 ? source_col(u, r, u->x->test[k].doc_leaf, BOOLOID) : -1;
	}
}

/* the leaves the pull reads: the columns, of each stream the lengths of its array and its element columns, and of each map the statement reads members of its lengths, keys and values */
static SiftF2PullSpec
pull_spec(const UnRun *u)
{
	SiftF2PullSpec ps = {.ncols = u->ncols,.nmasks = u->nmasks,.ngroups = u->nst};
	const int	nst = ps.ngroups;

	ps.col = u->ncols > 0 ? palloc0(u->ncols * sizeof(SiftF2PullCol)) : NULL;
	ps.mask = u->nmasks > 0 ? palloc0(u->nmasks * sizeof(SiftF2PullMask)) : NULL;
	ps.group = (u->nst + u->nmaps) > 0 ? palloc0((u->nst + u->nmaps) * sizeof(SiftF2PullGroup)) : NULL;
	for (int i = 0; i < u->ncols; i++)
	{
		ps.col[i] = (SiftF2PullCol) {.leaf = u->cols[i].leaf,.type = !u->cols[i].member ? vec_type(u->cols[i].cls) : u->cols[i].map > 0 || u->cols[i].length || u->cols[i].ileaf ? SVEC_I64 : SVEC_F64};
		if (u->cols[i].mask > 0)
			ps.mask[u->cols[i].mask - 1].leaf = u->cols[i].leaf;
	}
	for (int s = 0; s < ps.ngroups; s++)
	{
		const UnStream *st = &u->st[s];

		ps.group[s] = (SiftF2PullGroup) {.leaf = st->el->group_leaf,.image = st->el->image,.absent_empty = st->el->fn != SAGG_E_PATH,.nchild = st->nchild};
		for (int c = 0; c < st->nchild; c++)
			ps.group[s].child[c] = (SiftF2PullCol) {.leaf = st->el->col_leaf[c],.type = st->ctype[c],.kind = st->el->col_kind[c],.int_bits = (uint8) sift_agg_elem_int_bits(st->el, c),.null_raises = sift_agg_elem_null_cast_raises(st->el, c)};
	}
	for (int m = 0; m < u->nmaps; m++)
		ps.group[ps.ngroups++] = (SiftF2PullGroup) {.leaf = u->map[m].group,.nchild = 2,.child = {{.leaf = u->map[m].key,.type = SVEC_STRVIEW}, {.leaf = u->map[m].value,.type = SVEC_F64}}};
	SIFT_INVARIANT(u->nmaps == 0 || nst > 0, "the maps of the rows of an unnest follow the arrays of its streams");
	return ps;
}

/* the evaluator of the derivation k, over the vectors of the pairs of its inputs */
static void
bind_pg(UnRun *u, const UnLeaves *r, int k)
{
	SiftAggPgItem it;
	SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];

	sift_agg_pgexpr_item(u->spec, &u->spec->derive[k], &it);
	for (int c = 0; c < it.nin; c++)
	{
		u->pgslot[k][c] = slot_of(u, r, &it.col[c], false);
		pin[c] = (SiftAggPgIn) {.typid = it.col[c].typid,.scale = it.col[c].scale};
	}
	u->pg[k] = sift_agg_pgexpr_of(CurrentMemoryContext, u->spec, &u->spec->derive[k], &it, pin);
	sift_vx_out_init(&u->pgout[k], CurrentMemoryContext);
}

static void
setup_pipe(UnRun *u, const UnLeaves *r, SiftAggGroup *g, const SiftAggStarRun *star)
{
	const SiftAggSpec *spec = u->spec;
	const int	nslots = u->ncols + u->nel + spec->nderive + u->ntests + (u->x->elem.semi ? 1 : 0);
	SiftVecType *type = palloc(Max(nslots, 1) * sizeof(SiftVecType));

	u->nslots = nslots;
	u->out = palloc0(Max(nslots, 1) * sizeof(SiftVec *));
	u->out_valid = palloc0(Max(nslots, 1) * sizeof(uint64 *));
	u->out_data = palloc0(Max(nslots, 1) * sizeof(void *));
	u->outv = palloc0(Max(nslots, 1) * sizeof(SiftVec));

	for (int i = 0; i < u->ncols; i++)
		type[i] = u->cols[i].mask > 0 ? SVEC_I64 : vec_type(u->cols[i].cls);
	for (int c = 0; c < u->nel; c++)
		type[u->ncols + c] = u->st[0].etype[c];
	for (int k = 0; k < spec->nderive; k++)
		type[u->ncols + u->nel + k] = spec->derive[k].kind == SVD_PG_EXPR ? sift_agg_pgexpr_vec_type(spec, &spec->derive[k]) : SVEC_F64;
	for (int k = 0; k < u->ntests; k++)
		type[flag_slot(u, k)] = SVEC_I64;
	if (u->x->elem.semi)
		type[u->row_slot = nslots - 1] = SVEC_I64;
	u->pipe = sift_agg_pipe_new(CurrentMemoryContext, spec, g, NULL, nslots, type);
	if (spec->scope_weights != NULL)
	{
		u->pipe->sink = sift_f2_unnest_scope_sink;
		u->pipe->sink_arg = u;
	}
	if (u->row_slot >= 0)
		sift_agg_pipe_semi(u->pipe, u->row_slot);
	if (star != NULL)
		sift_agg_star_attach(star, u->pipe);
	for (int d = 0; d < u->x->ndims; d++)
		for (int k = 0; k < u->x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&u->x->dim[d], k))
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], k);

				u->pipe->fslot[d][k] = slot_of(u, r, &key, false);
			}
	for (int i = 0; i < u->x->nrcol; i++)
		u->pipe->rslot[i] = slot_of(u, r, &u->x->rcol[i], false);
	for (int i = 0; i < spec->nkeys; i++)
		u->pipe->key_slot[i] = slot_of(u, r, &spec->key[i], sift_agg_key_bin(spec, i) != NULL);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
	{
		const SiftAggCol *c = sift_agg_vec_col(spec, v);

		u->pipe->arg_slot[v] = c == NULL ? -1 : slot_of(u, r, c, false);
	}
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];
		UnArith    *ar = &u->arith[k];

		if (d->kind == SVD_PG_EXPR)
		{
			bind_pg(u, r, k);
			continue;
		}
		ar->nin = d->ncond + 1;
		for (int c = 0; c < ar->nin; c++)
		{
			const SiftAggCol *col = c == 0 ? &d->src : &d->cond[c - 1];

			ar->in[c] = slot_of(u, r, col, false);
			ar->f64[c] = col->typid == FLOAT8OID;
		}
	}
	for (int s = 0; s < nslots; s++)
	{
		u->out_data[s] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		u->out_valid[s] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		u->out[s] = &u->outv[s];
	}
	pfree(type);
}

/* the month of a date the way PostgreSQL finds it: date_trunc('month', date)::date, asked in the batch context and kept in the slot of the date (a zeroed slot holds day 0, which
 * is its own month) */
static int32
month_of(UnRun *u, int32 day)
{
	const uint32 at = ((uint32) day * 2654435761u) >> (32 - MONTH_BITS);

	if (u->month_key[at] != day)
	{
		MemoryContext old = MemoryContextSwitchTo(u->bcx);
		const Datum ts = DirectFunctionCall1(date_timestamptz, DateADTGetDatum(day));

		u->month_val[at] = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, u->month_unit, ts)));
		u->month_key[at] = day;
		MemoryContextSwitchTo(old);
	}
	return u->month_val[at];
}

/* whether the document of each row of the batch has the key: the mask of the pull, as the 1 or 0 of a column */
static void
presence_column(UnRun *u, int i, const SiftF2ExtBatch *b)
{
	const uint64 *bits = b->masks[u->cols[i].mask - 1].bits;

	for (int r = 0; r < b->n; r++)
		((int64 *) u->jdata[i])[r] = (bits[r >> 6] >> (r & 63)) & 1;
	u->fv[i] = (SiftVec) {.data = u->jdata[i],.len = b->n,.all_valid = true,.dense = true,.type = SVEC_I64};
}

/*
 * the columns of the rows of the batch the statement computes from them, for the rows it keeps; a row whose cast raises is read from the heap (UnRun.heap) with the rows whose array the index
 * cannot hold, and the quals of the statement decide there whether PostgreSQL reaches the cast
 */
static void
compute_columns(UnRun *u, const SiftF2ExtBatch *b, const SiftBatchSel *bs)
{
	memset(u->raised, 0, sizeof(u->raised));
	for (int i = 0; i < u->ncols; i++)
	{
		const SiftVec *src = &b->col[i];

		u->fv[i] = *src;
		if (u->cols[i].mask > 0)
			presence_column(u, i, b);
		else if (u->cols[i].member)
			sift_f2_unnest_member_column(u, i, b, bs);
		else if (u->cols[i].json && u->cols[i].read)
			sift_f2_unnest_json_column(u, i, b, bs);
		if (!u->cols[i].month)
			continue;
		memset(u->mvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		for (uint32 w = 0; w < (uint32) ((b->n + 63) / 64); w++)
			for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
			{
				const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

				if (src->all_valid || (src->valid[r >> 6] >> (r & 63)) & 1)
				{
					u->mdata[i][r] = month_of(u, (int32) ((const int64 *) src->data)[r]);
					u->mvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
				}
			}
		u->fv[i] = (SiftVec) {.data = u->mdata[i],.valid = u->mvalid[i],.len = b->n,.all_valid = false,.dense = true,.type = SVEC_I64};
	}
	for (int w = 0; w < (b->n + 63) / 64; w++)
		u->heap[w] = b->elem->poison[w] | u->raised[w];
}

static void
restrict_where(UnRun *u, const SiftF2ExtBatch *b)
{
	uint64		keep[SIFT_VEC_WORDS];

	for (int i = 0; i < u->spec->nfcols; i++)
		if (u->wcol[i] >= 0)
			u->wvecs[i] = (SiftVec *) &b->col[u->wcol[i]];
	sift_clause_eval(&u->where, u->wvecs, b->n, NULL, keep);
	for (int w = 0; w < (b->n + 63) / 64; w++)
		u->bs.mask[w] &= keep[w] | (u->where_flags ? b->elem->poison[w] : 0);
}

/* the element columns of stream s of the batch */
static void
elem_vecs(const UnRun *u, int s, const SiftF2ElemStream *es, SiftVec *ev)
{
	for (int c = 0; c < u->st[s].nchild; c++)
		if (es->child_type[c] == SVEC_DICT32 && es->child_dict[c] != NULL)
			ev[c] = (SiftVec) {.type = SVEC_DICT32,.data = unconstify(void *, es->child_data[c]),
				.valid = unconstify(uint64 *, es->child_valid[c]),.len = (uint16) Min(es->n_elems, UINT16_MAX),
				.all_valid = false,.dict = es->child_dict[c]};
		else
			ev[c] = sift_agg_elem_col_vec(u->st[s].el, c, u->st[s].etype[c], es->child_data[c], es->child_valid[c], es->n_elems, u->bcx);
}

/*
 * the tests of the rows of the batch the layouts hold, and in UnRun.failed the rows of those that fail one the statement keeps its rows by: they leave the batch once its columns are computed (a row
 * whose cast raises is decided from the heap, as PostgreSQL tests the elements after the casts); the others are the heap's
 */
static void
decide_tests(UnRun *u, const SiftF2ExtBatch *b)
{
	const uint32 words = (b->n + 63) / 64;
	SiftVec		ev[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS];
	SiftAggStreamIn in[SIFT_AGG_XSTREAMS];
	uint32		handled;
	uint32		rem;

	MemoryContextReset(u->bcx);
	memset(u->held, 0, sizeof(u->held));
	memset(u->failed, 0, sizeof(u->failed));
	for (int s = 0; s < u->nst; s++)
	{
		if (b->elem[s].layout.n_parents < (uint32) b->n)
			return;
		elem_vecs(u, s, &b->elem[s], ev[s]);
		in[s] = (SiftAggStreamIn) {.lay = &b->elem[s].layout,.doc_valid = b->elem[s].doc_valid,.ev = ev[s]};
	}
	for (uint32 w = 0; w < words; w++)
		u->held[w] = u->bs.mask[w] & ~b->elem->poison[w];
	sift_f2_unnest_path_recheck(u, b);
	handled = sift_f2_unnest_xtest_eval(u, b, in);
	rem = ((UINT32_C(1) << u->ntests) - 1) & ~handled;
	if (rem != 0)
	{
		sift_f2_unnest_xtest_materialize_rem(u, b, ev, rem);
		sift_agg_row_tests_eval_mask(u->tests, in, b->col, u->outer_slot, u->held, rem, u->yes, u->known);
	}
	for (int k = 0; k < u->ntests; k++)
	{
		const SiftAggXTest *xt = &u->x->test[k];
		const SiftVec *doc = u->doc_slot[k] >= 0 ? &b->col[u->doc_slot[k]] : NULL;

		for (uint32 w = 0; doc != NULL && w < words; w++)
			u->known[k][w] = u->held[w] & (doc->all_valid ? ~UINT64CONST(0) : doc->valid[w]);
		for (uint32 w = 0; w < words; w++)
		{
			const uint64 pass = xt->need == 0 ? ~UINT64CONST(0) : xt->need == 1 ? u->yes[k][w] : xt->nullable ? u->known[k][w] & ~u->yes[k][w] : ~u->yes[k][w];

			u->failed[w] |= u->held[w] & ~pass;
		}
	}
}


/* the flag of each row of the batch the statement's FILTERs read, for the rows the layout holds */
static void
fill_flags(UnRun *u, uint32 n)
{
	const uint32 words = (n + 63) / 64;

	for (int k = 0; k < u->ntests; k++)
	{
		if (!u->flag_used[k])
			continue;
		for (uint32 r = 0; r < n; r++)
			u->flag_data[k][r] = (u->yes[k][r >> 6] >> (r & 63)) & 1;
		for (uint32 w = 0; w < words; w++)
			u->flag_valid[k][w] = u->held[w] & (u->x->test[k].nullable ? u->known[k][w] : ~UINT64CONST(0));
		u->flagv[k] = (SiftVec) {.data = u->flag_data[k],.valid = u->flag_valid[k],.len = (uint16) n,.all_valid = false,.dense = true,.type = SVEC_I64};
	}
}

/* the rows of the batch the tests keep: one pair each, whose columns are those of the table and the flags; the rows the index cannot hold are the caller's, from the heap */
static void
emit_tested(UnRun *u, const SiftF2ExtBatch *b, uint64 *fallback)
{
	const uint32 words = (b->n + 63) / 64;
	uint32		m = 0;

	for (uint32 w = 0; w < words; w++)
	{
		fallback[w] = u->bs.mask[w] & ~u->held[w];
		for (uint64 bits = u->bs.mask[w] & u->held[w]; bits != 0; bits &= bits - 1)
		{
			u->pidx[m] = w * 64 + (uint32) __builtin_ctzll(bits);
			u->eidx[m++] = SIFT_GATHER_NONE;
			if (m == SIFT_VEC_LEN)
			{
				sift_f2_unnest_emit_pairs(u, u->fv, NULL, m);
				m = 0;
			}
		}
	}
	if (m > 0)
		sift_f2_unnest_emit_pairs(u, u->fv, NULL, m);
}

void
sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b)
{
	SiftBatchSel *bs = &u->bs;
	const int	n = b->n;
	const int	words = (n + 63) / 64;
	const SiftF2ElemStream *es = b->elem;
	uint64		fallback[SIFT_VEC_WORDS] = {0};
	SiftVec		ev[SIFT_AGG_XELEM_COLS];

	u->stats->batches++;
	if (u->row_slot >= 0)
		sift_agg_pipe_semi_reset(u->pipe);
	memset(bs->mask, 0, sizeof(bs->mask));
	memcpy(bs->mask, b->live, words * sizeof(uint64));
	if (n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
	if ((u->scope_col >= 0 && !sift_f2_unnest_scope_filter(u, b)) || !sift_f2_unnest_star_filter(u, b))
		return;
	if (u->ntests > 0)
	{
		decide_tests(u, b);
		fill_flags(u, b->n);
	}
	if (u->has_where)
		restrict_where(u, b);
	if (sift_f2_unnest_vet_rows(u, b) == 0)
		return;
	MemoryContextReset(u->bcx);
	compute_columns(u, b, bs);
	if (u->ntests > 0 && !sift_f2_unnest_drop_failed(u, n))
		return;
	if (u->bq != NULL && sift_f2_unnest_restrict_quals(u, b) == 0)
		return;
	u->stats->rows += bs->n_active;
	elem_vecs(u, 0, es, ev);
	sift_f2_unnest_dict_begin_batch(u, b, ev);
	if (u->x->row_tests)
		emit_tested(u, b, fallback);
	else if (es->layout.n_parents < (uint32) n)
		memcpy(fallback, bs->mask, words * sizeof(uint64));
	else
	{
		const uint64 *keep = NULL;
		SiftUnnestIn in = {.lay = &es->layout,.parent_mask = bs->mask,.poison = u->heap,.doc_valid = es->doc_valid,.left = u->x->elem.left};
		SiftUnnestCursor cur = {0};

		if (u->eev != NULL)
		{
			keep = sift_f2_unnest_dict_elem_keep(u, b, ev);
			if (keep == NULL)
			{
				SiftVec		ev_eval[SIFT_AGG_XELEM_COLS];
				uint64	   *wkeep = MemoryContextAllocZero(u->bcx, ((es->n_elems + 63) / 64 + 1) * sizeof(uint64));

				memcpy(ev_eval, ev, sizeof(ev_eval));
				if (ev_eval[0].type == SVEC_DICT32)
					sift_f2_unnest_dict_materialize_str(es, &ev_eval[0], u->bcx);
				sift_agg_elem_eval(u->eev, ev_eval, 0, es->n_elems, &in, wkeep);
				keep = wkeep;
			}
			in.elem_mask = keep;
		}
		while (!sift_unnest_done(&in, &cur))
		{
			const uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_VEC_LEN, fallback);

			if (m > 0)
				sift_f2_unnest_emit_pairs(u, u->fv, ev, m);
		}
	}
	for (int w = 0; w < words; w++)
		for (uint64 bits = fallback[w] & bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 row = w * 64 + __builtin_ctzll(bits);

			if (u->ntests > 0)
				sift_f2_unnest_emit_test_heap_row(u, b->tid[row], row);
			else
				sift_f2_unnest_emit_heap_row(u, u->fv, b->tid[row], row);
		}
}

/* a statement of plain columns of the table and of the element, the pairs of which the compute threads can fold as the serial run does (no qual of the element PostgreSQL evaluates) */
static bool
par_plain(const UnRun *u)
{
	const SiftAggElemFn fn = u->x->elem.fn;

	if ((fn != SAGG_E_UNNEST && fn != SAGG_E_RECORDSET && fn != SAGG_E_EACH && fn != SAGG_E_EACH_TEXT) ||
		u->ntests > 0 || u->bq != NULL || u->row_slot >= 0 || u->spec->scope_weights != NULL ||
		(u->eev != NULL && sift_agg_elem_eval_pg(u->eev)))
		return false;
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].month || u->cols[i].json || u->cols[i].mask > 0)
			return false;
	return sift_f2_unnest_par_ok(u);
}

/* The rows of the batch that take part: the deletion vector, the WHERE clause, the visibility of the heap row; false when none is left */
static bool
par_select_rows(UnRun *u, const SiftF2ExtBatch *b, uint64 *mask)
{
	SiftBatchSel *bs = &u->bs;
	const int	words = (b->n + 63) / 64;

	memset(bs->mask, 0, sizeof(bs->mask));
	memcpy(bs->mask, b->live, words * sizeof(uint64));
	if (b->n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (b->n & 63)) - 1;
	if (u->has_where)
		restrict_where(u, b);
	if (!sift_f2_unnest_star_filter(u, b) || sift_f2_unnest_vet_rows(u, b) == 0)
		return false;
	memcpy(mask, bs->mask, words * sizeof(uint64));
	return true;
}

/* The rows whose array the index cannot hold leave mask and are folded from the heap (not again by a rerun) */
static void
par_fold_heap_rows(UnRun *u, const SiftF2ExtBatch *b, uint64 *mask)
{
	const SiftF2ElemStream *es = b->elem;
	const int	words = (b->n + 63) / 64;

	MemoryContextReset(u->bcx);
	for (int w = 0; w < words; w++)
	{
		const uint64 heap = es->layout.n_parents < (uint32) b->n ? mask[w] : mask[w] & es->poison[w];

		mask[w] &= ~heap;
		for (uint64 bits = heap; u->pulled > u->seen && bits != 0; bits &= bits - 1)
			sift_f2_unnest_emit_heap_row(u, b->col, b->tid[w * 64 + __builtin_ctzll(bits)], w * 64 + __builtin_ctzll(bits));
	}
}

static bool
par_next_batch(void *arg, const SiftF2ExtBatch **bp, uint64 *mask)
{
	UnRun	   *u = arg;

	while ((*bp = sift_f2_pull_next(u->pull)) != NULL)
	{
		uint64		any = 0;

		u->pulled++;
		u->stats->batches += u->pulled > u->seen;
		if (!par_select_rows(u, *bp, mask))
			continue;
		u->stats->rows += u->pulled > u->seen ? u->bs.n_active : 0;
		par_fold_heap_rows(u, *bp, mask);
		for (int w = 0; w < SIFT_VEC_WORDS; w++)
			any |= mask[w];
		if (any != 0)
			return true;
	}
	return false;
}

/* The quals of the element on the elements of the batch, bit e of the elements of its layout (es->n_elems of them) */
static const uint64 *
batch_keep(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *ev)
{
	const SiftF2ElemStream *es = b->elem;
	uint64	   *keep;

	if (u->eev == NULL)
		return NULL;
	keep = MemoryContextAllocZero(u->bcx, ((es->n_elems + 63) / 64 + 1) * sizeof(uint64));
	sift_agg_elem_eval(u->eev, ev, es->layout.offsets[0], es->layout.offsets[b->n], NULL, keep);
	return keep;
}

static const uint64 *
par_elem_keep(void *arg, const SiftF2ExtBatch *b)
{
	UnRun	   *u = arg;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	const uint64 *dk;

	elem_vecs(u, 0, b->elem, ev);
	if (u->eev != NULL && ev[0].type == SVEC_DICT32)
	{
		dk = sift_f2_unnest_dict_elem_keep(u, b, ev);
		if (dk != NULL)
			return dk;
		sift_f2_unnest_dict_materialize_str(b->elem, &ev[0], u->bcx);
	}
	return batch_keep(u, b, ev);
}

static void
par_fold_slot(void *arg, const UnParSlot *sl)
{
	UnRun	   *u = arg;
	const SiftArrayLayout lay = {.n_parents = sl->base.n,.n_elems = sl->base.nelems,
		.block_elem_off = sl->base.block_off,.lengths = sl->base.lengths,.offsets = sl->base.offsets};
	const SiftUnnestIn in = {.lay = &lay,.parent_mask = sl->base.mask,.elem_mask = sl->base.emask,
		.doc_valid = sl->base.doc_valid,.left = u->x->elem.left};
	SiftUnnestCursor cur = {0};
	uint64		none[SIFT_VEC_WORDS];

	while (!sift_unnest_done(&in, &cur))
	{
		const uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_VEC_LEN, none);

		if (m > 0)
			sift_f2_unnest_emit_pairs(u, sl->base.col, sl->base.elem, m);
	}
}

static void
par_redo(void *arg)
{
	UnRun	   *u = arg;

	sift_f2_pull_end(u->pull);
	u->pull = sift_f2_pull_begin(u->host, u->snap, &u->ps);
	u->seen = u->pulled;
	u->pulled = 0;
}

/* true: every row is in the groups of g */
static bool
unnest_par(UnRun *u, SiftAggGroup *g)
{
	SiftAggUnnestSrc src;
	uint32		eused = 0;

	if (!par_plain(u))
		return false;
	for (int c = 0; c < u->nel; c++)
		eused |= (uint32) u->eused[c] << c;
	u->pairs = sift_un_pairs_new(CurrentMemoryContext, u->pipe, u->ncols, u->nel, eused);
	src = (SiftAggUnnestSrc) {.next = par_next_batch,.redo = par_redo,.elem_keep = par_elem_keep,.fold_slot = par_fold_slot,
		.pairs = u->pairs,.pipe = u->pipe,.ncols = u->ncols,.nel = u->nel,.eused = eused,.left = u->x->elem.left,.run = u,.arg = u};
	return sift_agg_unnest_par(u->spec, g, u->host, &src);
}

static void
setup_clauses(UnRun *u, const UnLeaves *r)
{
	const SiftAggSpec *spec = u->spec;
	int			k = 0;

	if (u->x->where != NIL)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, u->x->where, spec, &u->where);

		u->has_where = true;
		SIFT_INVARIANT(bound, "the WHERE clause of the aggregate scan of an unnest compiled when it was planned");
		u->wvecs = palloc0(Max(spec->nfcols, 1) * sizeof(SiftVec *));
		u->wcol = palloc(Max(spec->nfcols, 1) * sizeof(int));
		for (int i = 0; i < spec->nfcols; i++)
		{
			const bool	flag = sift_agg_col_is_flag(&spec->fcol[i]);

			u->wcol[i] = spec->fcol[i].src == SAGG_SRC_ATTR && !flag ? sift_f2_unnest_col_index(u, r, &spec->fcol[i], false) : -1;
			u->where_flags |= flag && sift_clause_reads(&u->where, i);
			if (flag)
			{
				u->flag_used[spec->fcol[i].attno - SIFT_AGG_XFLAG_VATT] = true;
				u->wvecs[i] = &u->flagv[spec->fcol[i].attno - SIFT_AGG_XFLAG_VATT];
			}
		}
	}
	if (u->x->elem_where != NIL)
		u->eev = sift_agg_elem_eval_open(CurrentMemoryContext, u->x->elem_where);
	if (u->ntests == 0)
		return;
	u->tests = sift_agg_row_tests_open(CurrentMemoryContext, u->x);
	u->path_bounds = sift_f2_unnest_path_bounds(u->x);
	foreach_ptr(List, tq, u->x->test_quals)
	{
		for (int c = 0; c < u->x->test[k].ncmps; c++)
			u->outer_att[k * SIFT_AGG_XCMPS + c] = heap_attno(u, u->x->test[k].cmp[c].outer);
		if (lsecond(tq) != NIL)
			u->heap_test[k] = ExecPrepareExpr(linitial(lsecond(tq)), u->estate);
		u->flag_data[k] = palloc0(SIFT_VEC_LEN * sizeof(int64));
		u->flag_valid[k] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		k++;
	}
}

/* stream s: the columns of its elements, and how a row read from the heap gives them */
static void
stream_init(UnRun *u, int s, AttrNumber heap_att)
{
	UnStream   *st = &u->st[s];
	const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);

	st->el = el;
	st->nchild = el->ncols;
	for (int c = 0; c < el->ncols; c++)
	{
		st->ctype[c] = (s == 0 && c == 0 && (el->fn == SAGG_E_EACH || el->fn == SAGG_E_EACH_TEXT))
			? SVEC_DICT32 : vec_type(sift_agg_class(sift_agg_elem_read_type(el, c)));
		st->etype[c] = el->col_type[c] == NUMERICOID ? SVEC_DATUM : vec_type(sift_agg_class(el->col_type[c]));
	}
	st->heap_att = heap_att;
	if (el->fn == SAGG_E_UNNEST)
		get_typlenbyvalalign(el->type, &st->typlen, &st->typbyval, &st->typalign);
	else if (!sift_agg_elem_fn_tests_only(el->fn))
		st->rec = sift_agg_recfn_new(CurrentMemoryContext, el, sift_agg_ext_stream_names(u->x, s));
}

static void
unrun_init(UnRun *u, const SiftAggSpec *spec, Relation heap, SiftAggScanStats *stats)
{
	u->spec = spec;
	u->row_slot = -1;
	u->x = spec->ext;
	u->stats = stats;
	u->nel = u->x->elem.ncols;
	u->ntests = u->x->ntests;
	u->nst = 1 + u->x->nstreams;
	for (int s = 0; s < u->nst; s++)
		stream_init(u, s, s == 0 ? heap_attno(u, u->x->elem.attno) : 0);
	u->bcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg unnest batch");
	sift_mem_init(&u->rmt, "agg_unnest_heap_row", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
	u->ccx = sift_mem_allocset_create(u->rmt.root_cx, "sift agg unnest heap chunk");
	if (u->x->heap_where != NIL || u->x->elem_array != NIL || u->ntests > 0 || u->st[0].rec != NULL)
	{
		MemoryContext old = CurrentMemoryContext;

		u->estate = CreateExecutorState();
		MemoryContextSwitchTo(u->estate->es_query_cxt);
		u->hqual = spec->exec->heap_qual;
		u->hrow = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
		for (int s = 0; s < u->nst; s++)
			u->st[s].arr = sift_agg_ext_stream_array(u->x, s) != NULL ? ExecPrepareExpr(unconstify(Expr *, sift_agg_ext_stream_array(u->x, s)), u->estate) : NULL;
		u->probe = u->st[0].rec != NULL ? sift_agg_late_probe_open(u->x->late_probe, u->x->late_where, u->estate, u->st[0].rec) : NULL;
		u->econtext = sift_agg_exec_context(spec);
		MemoryContextSwitchTo(old);
	}
	u->pidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	u->eidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	u->month_key = palloc0((1 << MONTH_BITS) * sizeof(int32));
	u->month_val = palloc0((1 << MONTH_BITS) * sizeof(int32));
	u->month_unit = CStringGetTextDatum("month");
}

static void
unrun_buffers(UnRun *u)
{
	const int	nc = Max(u->ncols, 1);

	u->fv = palloc0(nc * sizeof(SiftVec));
	u->mdata = palloc0(nc * sizeof(int64 *));
	u->mvalid = palloc0(nc * sizeof(uint64 *));
	u->jdata = palloc0(nc * sizeof(void *));
	u->jvalid = palloc0(nc * sizeof(uint64 *));
	u->pcol = palloc0(nc * sizeof(int));
	for (int i = 0; i < u->ncols; i++)
	{
		if (u->cols[i].month)
		{
			u->mdata[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
			u->mvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		}
		if (u->cols[i].json || u->cols[i].mask > 0)
		{
			u->jdata[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
			u->jvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		}
	}
}

static int64
pruned_grans(const SiftF2PullStats *st)
{
	return st->granules_key_skipped + st->granules_zone_skipped + st->granules_elem_skipped;
}

void
sift_f2_unnest_count_grans(const UnRun *u, const SiftF2PullStats *since)
{
	const SiftF2PullStats *now = sift_f2_pull_stats(u->pull);

	u->stats->grans += (uint64) (now->granules_read - since->granules_read);
	u->stats->grans_pruned_zone += (uint64) (pruned_grans(now) - pruned_grans(since));
	u->stats->grans_pruned_dict += (uint64) (now->granules_elem_dict_skipped - since->granules_elem_dict_skipped);
	u->stats->dirty_rows += (uint64) (now->dirty_rows - since->dirty_rows);
}

void
sift_f2_unnest_close(UnRun *u)
{
	sift_f2_unnest_xtest_close(u);
	sift_f2_unnest_dict_close(u);
	sift_agg_pipe_finish(u->pipe);
	sift_agg_vet_end(&u->vet);
	sift_agg_vis_free(&u->vis);
	if (u->estate != NULL)
	{
		ExecDropSingleTupleTableSlot(u->hrow);
		FreeExprContext(u->econtext, true);
		FreeExecutorState(u->estate);
	}
	for (int s = 0; s < u->nst; s++)
		if (u->st[s].rec != NULL)
			sift_agg_recfn_free(u->st[s].rec);
	MemoryContextDelete(u->bcx);
	sift_mem_end(&u->rmt);
}

/* the leaves of an index, from its own state, or of the store of a sift_table */
static UnLeaves
host_leaves(Relation host, bool table)
{
	const SiftColRel *r = table ? NULL : sift_col_rel_private(host, CurrentMemoryContext);
	const SiftF2Store *st = table ? sift_f2_store_open(host) : NULL;

	if (table)
		return (UnLeaves) {.schema = st->schema,.first = st->att_first,.key_leaf = sift_f2_path_key_leaves(st)};
	return (UnLeaves) {.schema = r->schema,.first = r->first,.key_leaf = sift_f2_rel(host)->key_leaf};
}

void
sift_f2_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats,
					SiftAggStarRun *star)
{
	UnLeaves	r;

	*u = (UnRun) {.host = index != NULL ? index : heap,.table = index == NULL,.snap = snap};
	r = host_leaves(u->host, u->table);
	unrun_init(u, spec, heap, stats);
	setup_cols(u, &r);
	setup_clauses(u, &r);
	sift_f2_unnest_setup_bq(u, &r);
	setup_pipe(u, &r, g, star);
	sift_f2_unnest_dict_open(u);
	unrun_buffers(u);
	sift_agg_vet_begin(&u->vet, heap, snap, stats);
	sift_agg_vis_open(&u->vis, &u->vet, index);
	u->ps = pull_spec(u);
	for (int i = 0; i < u->ncols; i++)
		u->pcol[i] = i;
	u->where_preds = !u->table && sift_f2_unnest_where_preds(u, &r, keys, nkeys, &u->ps);
	sift_f2_unnest_elem_preds(u, &r, star, &u->ps);
}

void
sift_f2_unnest_pull_end(UnRun *u)
{
	sift_f2_unnest_count_grans(u, &(SiftF2PullStats) {0});
	sift_f2_pull_end(u->pull);
}

void
sift_agg_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
					SiftAggScanStats *stats, SiftAggStarRun *star)
{
	UnRun		run;
	UnRun	   *u = &run;
	SiftAggMapPreagg *map;
	const SiftF2ExtBatch *b;

	sift_f2_unnest_open(u, spec, g, heap, index, keys, nkeys, snap, stats, star);
	u->ps.router = router;
	sift_f2_unnest_xtest_open(u);
	map = spec->scope_weights == NULL ? sift_agg_map_preagg_begin(u) : NULL;
	u->ps.gran_sink = map != NULL ? sift_agg_map_preagg_try_granule : NULL;
	u->ps.gran_arg = map;
	u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
	if (map != NULL || !unnest_par(u, g))
		while ((b = sift_f2_pull_next(u->pull)) != NULL)
			sift_f2_unnest_batch(u, b);
	sift_f2_unnest_pull_end(u);
	if (map != NULL)
		sift_agg_map_preagg_end(map);
	sift_f2_unnest_close(u);
}
