/*
 * col/f1_engine/store_ops_unnest.c - the aggregate scan of a LATERAL unnest over Format 1 (col/f2/agg/unnest/run.h). The columns of the table the statement reads come from the batches of the
 * Format 1 source, which hands over only the rows the tombstones and the snapshot leave. When the index keeps the array shredded (an SCL_ARRAY leaf of the lengths and a child leaf for each column of the
 * element, or an SCL_OBJECT leaf of the keys and values of a map), the elements of the rows that pass the quals of the table are those of the leaves (f1_store_ops_elem.c); the rows the leaves cannot hold
 * (a NULL array or a document that is no array, an array cut by the shredder, an element that holds a value its column cannot or may be no object) have their array read from the heap row and taken apart as
 * PostgreSQL does, with the errors it raises. Without the leaves every array is read from its heap row. The pairs of (row, element) go through the pipe of the engine into the groups.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "nodes/nodeFuncs.h"

#include "col/source_fold.h"
#include "col/f1_engine/store_ops_unnest.h"
#include "core/popcount.h"
#include "agg/pg_exec.h"
#include "agg/unnest/array_len.h"

/* the vector a column of the table is read as: a numeric as the scaled integers its leaf holds, or as datums when the plan reads it so (a PostgreSQL qual of the batches) */
static SiftVecType
col_vec_type(const UnCol *c)
{
	if (c->scale == SIFT_AGG_SCALE_DATUM)
		return SVEC_DATUM;
	return c->typid == NUMERICOID ? SVEC_NUM64 : un_vec_type(c->cls);
}

/* the column of the table the statement names, when it is one the batches hold (not one the pipe computes, whose attno is that of its first input) */
static bool
reads_batch(const SiftAggCol *c)
{
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && !sift_agg_col_is_flag(c);
}

/* the column of the batches a column of the statement is read from */
static int
sift_f1_unnest_col_index(UnRun *u, const SiftAggCol *col, bool month)
{
	const SiftAggCol *c = col;
	SiftAggCol	json;
	SiftAggClass cls;
	bool		presence;
	int			attno;

	if (sift_agg_vatt_is_json(c->attno))
	{
		json = sift_agg_vatt_col(c->attno, c->attno, c->typid, c->scale);
		c = &json;
	}
	cls = sift_agg_class(c->typid);
	presence = c->jtype && c->typid == BOOLOID;
	attno = presence ? sift_agg_col_input_attno(c) : c->jleaf > 0 ? SIFT_AGG_JLEAF_VATT + c->jleaf - 1 : c->attno;
	if ((c->jtype && !presence) || (c->attno >= SIFT_AGG_JLEAF_VATT && c->jleaf == 0) || cls == SAGG_C_DATUM || cls == SAGG_C_NONE)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the aggregate scan of an unnest over Format 1 reads no column of type %u", c->typid),
						errhint("Group by and aggregate integer, numeric, date, timestamp, float8 or text columns of the table that is unnested.")));
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].attno == attno && u->cols[i].month == month && u->cols[i].scale == c->scale)
			return i;
	if (u->ncols == SIFT_AGG_MAX_COLS)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the aggregate scan of an unnest reads at most %d columns of the table", SIFT_AGG_MAX_COLS),
						errhint("Aggregate fewer columns of the table that is unnested.")));
	u->cols[u->ncols] = (UnCol) {.attno = attno,.typid = c->typid,.scale = c->scale,.cls = cls,.month = month};
	return u->ncols++;
}

/* the vector of the pipe a column of the statement is read from: a column of the table, the column of the element, or what the pairs compute from them */
static int
slot_of(UnRun *u, const SiftAggCol *c, bool month)
{
	if (sift_agg_col_is_flag(c))
	{
		u->flag_used[c->attno - SIFT_AGG_XFLAG_VATT] = true;
		return flag_slot(u, c->attno - SIFT_AGG_XFLAG_VATT);
	}
	if (c->derive > 0)
		return u->ncols + u->nel + c->derive - 1;
	if (c->src == SAGG_SRC_DIM)
		return sift_agg_pipe_dim_slot(u->pipe, c->dim, c->slot);
	if (c->src == SAGG_SRC_ELEM)
	{
		u->eused[c->slot] = true;
		return u->ncols + c->slot;
	}
	return sift_f1_unnest_col_index(u, c, month);
}

/* the column of the batches of c, whose NaN is refused unless this use folds it (takes_nan) */
static void
add_col(UnRun *u, const SiftAggCol *c, bool month, bool takes_nan)
{
	const int	i = sift_f1_unnest_col_index(u, c, month);

	u->cols[i].nan_refused |= !takes_nan;
}

static int
test_col(void *arg, const SiftAggCol *col)
{
	UnRun	   *u = arg;
	const int	i = sift_f1_unnest_col_index(u, col, false);

	u->cols[i].nan_refused = true;
	return i;
}

static void
setup_cols(UnRun *u)
{
	const SiftAggSpec *spec = u->spec;

	for (int i = 0; i < spec->nkeys; i++)
		if (reads_batch(&spec->key[i]))
			add_col(u, &spec->key[i], sift_agg_key_bin(spec, i) != NULL, sift_agg_key_takes_nan(spec, i));
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		if (sift_agg_vec_col(spec, v) != NULL && reads_batch(sift_agg_vec_col(spec, v)))
			add_col(u, sift_agg_vec_col(spec, v), false, sift_agg_vec_takes_nan(spec, v));
	for (int d = 0; d < u->x->ndims; d++)
		for (int k = 0; k < u->x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&u->x->dim[d], k) && u->x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], k);

				add_col(u, &key, false, false);
			}
	for (int i = 0; i < u->x->nrcol; i++)
		if (reads_batch(&u->x->rcol[i]))
			add_col(u, &u->x->rcol[i], false, false);
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin; c++)
				if (reads_batch(&it.col[c]))
					add_col(u, &it.col[c], false, true);
			continue;
		}
		for (int c = 0; c <= d->ncond; c++)
			if (reads_batch(c == 0 ? &d->src : &d->cond[c - 1]))
				add_col(u, c == 0 ? &d->src : &d->cond[c - 1], false, false);
	}
	for (int i = 0; u->x->where != NIL && i < spec->nfcols; i++)
		if (reads_batch(&spec->fcol[i]))
			add_col(u, &spec->fcol[i], false, true);
	for (int k = 0; k < u->ntests; k++)
		for (int c = 0; c < u->x->test[k].ncmps; c++)
		{
			const SiftAggXCmp *cmp = &u->x->test[k].cmp[c];
			const SiftAggCol outer = {.attno = cmp->outer,.typid = cmp->outer_type};

			u->outer_slot[k * SIFT_AGG_XCMPS + c] = sift_f1_unnest_col_index(u, &outer, false);
		}
}

static SiftVecType
pg_vec_type(const SiftAggSpec *spec, const SiftAggDerive *d)
{
	SiftAggPgItem it;

	sift_agg_pgexpr_item(spec, d, &it);
	return sift_agg_result_vec_type(it.restype);
}

/* the evaluator of the derivation k, over the vectors of the pairs of its inputs */
static void
bind_pg(UnRun *u, int k)
{
	SiftAggPgItem it;
	SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];

	sift_agg_pgexpr_item(u->spec, &u->spec->derive[k], &it);
	for (int c = 0; c < it.nin; c++)
	{
		u->pgslot[k][c] = slot_of(u, &it.col[c], false);
		pin[c] = (SiftAggPgIn) {.typid = it.col[c].typid,.scale = it.col[c].scale};
	}
	u->pg[k] = sift_agg_pgexpr_of(CurrentMemoryContext, u->spec, &u->spec->derive[k], &it, pin);
	sift_vx_out_init(&u->pgout[k], CurrentMemoryContext);
}

static void
setup_pipe(UnRun *u, SiftAggGroup *g, const SiftAggStarRun *star)
{
	const SiftAggSpec *spec = u->spec;
	SiftVecType type[OUT_SLOTS];
	const int	nslots = u->ncols + u->nel + spec->nderive + u->ntests + (u->x->elem.semi ? 1 : 0);

	for (int i = 0; i < u->ncols; i++)
		type[i] = col_vec_type(&u->cols[i]);
	for (int c = 0; c < u->nel; c++)
		type[u->ncols + c] = u->st[0].etype[c];
	for (int k = 0; k < spec->nderive; k++)
		type[u->ncols + u->nel + k] = spec->derive[k].kind == SVD_PG_EXPR ? pg_vec_type(spec, &spec->derive[k]) : SVEC_F64;
	for (int k = 0; k < u->ntests; k++)
		type[flag_slot(u, k)] = SVEC_I64;
	if (u->x->elem.semi)
		type[u->row_slot = nslots - 1] = SVEC_I64;
	u->pipe = sift_agg_pipe_new(CurrentMemoryContext, spec, g, NULL, nslots, type);
	if (u->row_slot >= 0)
		sift_agg_pipe_semi(u->pipe, u->row_slot);
	if (star != NULL)
		sift_agg_star_attach(star, u->pipe);
	for (int d = 0; d < u->x->ndims; d++)
		for (int k = 0; k < u->x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&u->x->dim[d], k))
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], k);

				u->pipe->fslot[d][k] = slot_of(u, &key, false);
			}
	for (int i = 0; i < u->x->nrcol; i++)
		u->pipe->rslot[i] = slot_of(u, &u->x->rcol[i], false);
	for (int i = 0; i < spec->nkeys; i++)
		u->pipe->key_slot[i] = slot_of(u, &spec->key[i], sift_agg_key_bin(spec, i) != NULL);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
	{
		const SiftAggCol *c = sift_agg_vec_col(spec, v);

		u->pipe->arg_slot[v] = c == NULL ? -1 : slot_of(u, c, false);
	}
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];
		SiftUnArith *ar = &u->arith[k];

		if (d->kind == SVD_PG_EXPR)
		{
			bind_pg(u, k);
			continue;
		}
		ar->nin = d->ncond + 1;
		for (int c = 0; c < ar->nin; c++)
		{
			const SiftAggCol *col = c == 0 ? &d->src : &d->cond[c - 1];

			ar->in[c] = slot_of(u, col, false);
			ar->f64[c] = col->typid == FLOAT8OID;
		}
	}
	for (int s = 0; s < nslots; s++)
	{
		u->out_data[s] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		u->out_valid[s] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		u->out[s] = &u->outv[s];
	}
	for (int i = 0; i < u->ncols; i++)
		u->out_nan[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
	u->em = (SiftUnEmit) {
		.spec = spec,.x = u->x,.pipe = u->pipe,.obs = &u->obs,.ncols = u->ncols,.nel = u->nel,
		.row_slot = u->row_slot,.ntests = u->ntests,.eused = u->eused,.flag_used = u->flag_used,.flagv = u->flagv,
		.nan_refused = palloc(Max(u->ncols, 1) * sizeof(bool)),.arith = u->arith,.pg = u->pg,.pgslot = u->pgslot,
		.pgout = u->pgout,.out = u->out,.out_valid = u->out_valid,.out_nan = u->out_nan,.out_data = u->out_data,
		.outv = u->outv,.pidx = u->pidx,.eidx = u->eidx,.probe = u->probe,.econtext = u->econtext
	};
	for (int i = 0; i < u->ncols; i++)
		u->em.nan_refused[i] = u->cols[i].nan_refused;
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

/* the columns of the rows of the batch the statement computes from them, for the rows it keeps */
static void
compute_columns(UnRun *u, const SiftAggBatch *b, const SiftBatchSel *bs)
{
	for (int i = 0; i < u->ncols; i++)
	{
		const SiftVec *src = &b->col[i];

		u->fv[i] = *src;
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
}

/* the rows of the batch the WHERE keeps; a row whose array the leaves cannot hold has no flags of the tests, and is the heap's, whose row the whole WHERE decides */
static void
restrict_where(UnRun *u, const SiftAggBatch *b)
{
	SiftBatchSel *bs = &u->bs;
	uint64		keep[SIFT_VEC_WORDS];

	for (int i = 0; i < u->spec->nfcols; i++)
		if (u->wcol[i] >= 0)
			u->wvecs[i] = (SiftVec *) &b->col[u->wcol[i]];
	sift_clause_eval(&u->where, u->wvecs, b->n, NULL, keep);
	for (int w = 0; w < (b->n + 63) / 64; w++)
		bs->mask[w] &= keep[w] | (u->where_flags ? ~u->held[w] : 0);
}

/* the rows of the batch the quals no scan key says keep, decided on the columns as the statement reads them; a row whose arrays the leaves cannot hold is the heap's, which tests it */
static void
restrict_quals(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *eb)
{
	SiftBatchSel *bs = &u->bs;
	const int	words = (b->n + 63) / 64;
	uint64		heap[SIFT_VEC_WORDS];
	int64		cardinality[SIFT_VEC_LEN + SIFT_VEC_PAD / sizeof(int64)] pg_attribute_aligned(SIFT_VEC_ALIGN);

	bs->n_raw = b->n;
	bs->n_active = 0;
	for (int w = 0; w < words; w++)
	{
		heap[w] = bs->mask[w] & u->poison[w];
		bs->mask[w] &= ~heap[w];
		bs->n_active += sift_pc64(bs->mask[w]);
	}
	bs->all_active = bs->n_active == bs->n_raw;
	bs->has_sel = false;
	for (int i = 0; i < u->nbq; i++)
		u->bqv[i] = u->bqcol[i] < 0 ? sift_agg_unnest_cardinality(&eb->layout, eb->doc_valid, cardinality) : u->fv[u->bqcol[i]];
	sift_agg_bq_filter(u->bq, bs);
	for (int w = 0; w < words; w++)
		bs->mask[w] |= heap[w];
}

/* a row the leaves cannot hold: its pairs from the heap row, and its tests */
static void
heap_row(UnRun *u, const SiftAggBatch *b, uint32 row)
{
	if (u->ntests > 0)
		sift_f1_unnest_tests_from_heap(u, b->tag[row], row);
	else
		sift_f1_unnest_emit_heap_row(u, b, row);
}

/* the pairs of the rows of the batch whose elements the leaves hold; the rows they cannot hold (poison) are read from their heap row */
static void
emit_elems(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *eb)
{
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	SiftUnnestIn in = {.lay = &eb->layout,.parent_mask = u->bs.mask,.poison = u->poison,.doc_valid = eb->doc_valid,.left = u->x->elem.left};
	SiftUnnestCursor cur = {0};
	uint64		fallback[SIFT_VEC_WORDS] = {0};

	MemoryContextReset(u->bcx);
	for (int c = 0; c < u->nel; c++)
		ev[c] = sift_agg_elem_col_vec(&u->x->elem, c, u->st[0].etype[c], eb->child_data[c], eb->child_valid[c], eb->layout.n_elems, u->bcx);
	if (u->eev != NULL)
	{
		uint64	   *keep = MemoryContextAllocZero(u->bcx, ((eb->layout.n_elems + 63) / 64 + 1) * sizeof(uint64));

		sift_agg_elem_eval(u->eev, ev, 0, eb->layout.n_elems, &in, keep);
		in.elem_mask = keep;
	}
	while (!sift_unnest_done(&in, &cur))
	{
		const uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_VEC_LEN, fallback);

		if (m > 0)
			sift_f1_unnest_emit_pairs(u, u->fv, ev, m);
	}
	for (int w = 0; w < (b->n + 63) / 64; w++)
		for (uint64 bits = fallback[w]; bits != 0; bits &= bits - 1)
			heap_row(u, b, w * 64 + (uint32) __builtin_ctzll(bits));
}

void
sift_f1_unnest_batch(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *const *eb)
{
	SiftBatchSel *bs = &u->bs;
	const int	words = (b->n + 63) / 64;

	u->stats->batches++;
	if (u->row_slot >= 0)
		sift_agg_pipe_semi_reset(u->pipe);
	memset(bs->mask, 0, sizeof(bs->mask));
	bs->n_raw = b->n;
	for (int w = 0; w < words; w++)
		bs->mask[w] = b->mask != NULL ? b->mask[w] : ~UINT64CONST(0);
	if (b->n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (b->n & 63)) - 1;
	for (int w = 0; eb != NULL && w < words; w++)
	{
		u->poison[w] = 0;
		for (int s = 0; s < u->nst; s++)
			u->poison[w] |= eb[s]->poison[w];
		for (int c = 0; b->raises != NULL && c < u->nbq; c++)
			if (u->bqcol[c] >= 0 && b->raises[u->bqcol[c]] != NULL)
				u->poison[w] |= b->raises[u->bqcol[c]][w];
	}
	if (u->ntests > 0)
		sift_f1_unnest_decide_tests(u, b, eb);
	if (u->has_where)
		restrict_where(u, b);
	compute_columns(u, b, bs);
	if (u->bq != NULL && eb != NULL)
		restrict_quals(u, b, eb[0]);
	for (int w = 0; w < words; w++)
		u->stats->rows += sift_pc64(bs->mask[w]);
	if (u->x->row_tests)
		sift_f1_unnest_emit_tested(u, b);
	else if (eb != NULL)
		emit_elems(u, b, eb[0]);
	else
		for (int w = 0; w < words; w++)
			for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
				heap_row(u, b, w * 64 + (uint32) __builtin_ctzll(bits));
}

static const SiftVec *
bq_col(void *arg, const SiftAggInCol *c)
{
	UnRun	   *u = arg;
	const SiftAggCol col = sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(u->spec, c->attno, c->typid, c->scale) : (SiftAggCol) {.attno = c->attno,.typid = c->typid,.scale = c->scale};

	u->bqcol[u->nbq] = sift_agg_unnest_cardinality_input(&u->x->elem, c) ? -1 : sift_f1_unnest_col_index(u, &col, false);
	return &u->bqv[u->nbq++];
}

/* the quals of the table no scan key says, over the columns of the batch the source decodes */
static void
setup_bq(UnRun *u, Relation host)
{
	SiftAggInput in;

	if (u->spec->vqual == NIL)
		return;
	if (u->spec->is_table)
		sift_agg_input_init_table(&in, host);
	else
		sift_agg_input_init_rel(&in, host);
	u->bq = sift_agg_bq_open(CurrentMemoryContext, u->spec->vqual, &in, bq_col, u, u->spec->exec, u->spec->vqual_ordered);
}

static void
setup_clauses(UnRun *u, Relation host)
{
	const SiftAggSpec *spec = u->spec;
	bool		bound;

	if (u->x->where != NIL)
	{
		u->has_where = true;
		bound = sift_agg_clause_bind(CurrentMemoryContext, u->x->where, spec, &u->where);
		SIFT_INVARIANT(bound, "the WHERE clause of the aggregate scan of an unnest compiled when it was planned");
		u->wvecs = palloc0(Max(spec->nfcols, 1) * sizeof(SiftVec *));
		u->wcol = palloc(Max(spec->nfcols, 1) * sizeof(int));
		for (int i = 0; i < spec->nfcols; i++)
		{
			u->wcol[i] = reads_batch(&spec->fcol[i]) ? sift_f1_unnest_col_index(u, &spec->fcol[i], false) : -1;
			u->wvecs[i] = NULL;
			if (sift_agg_col_is_flag(&spec->fcol[i]))
			{
				const int k = spec->fcol[i].attno - SIFT_AGG_XFLAG_VATT;

				u->flag_where[k] = u->where_flags = true;
				u->wvecs[i]    = &u->flagv[k];
			}
		}
	}
	if (u->x->elem_where != NIL)
		u->eev = sift_agg_elem_eval_open(CurrentMemoryContext, u->x->elem_where);
	setup_bq(u, host);
	sift_f1_unnest_setup_tests(u);
	if (u->tests != NULL)
		sift_agg_row_tests_bind_dims(u->tests, u->star, test_col, u);
}

/* the expression reads a virtual attribute of the scan (a leaf of a key of a document), which no column of the heap row is */
static bool
reads_virtual(Node *node, void *host)
{
	if (node == NULL)
		return false;
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR && ((Var *) node)->varattno > RelationGetNumberOfAttributes((Relation) host))
		return true;
	return expression_tree_walker(node, reads_virtual, host);
}

/*
 * the quals of the table over its stored columns, and the keys of the dimensions of a star join on columns of the index (keys), as the source decides them, so that it reads no unit their bounds
 * leave out (the batches are filtered by all the quals, and the pairs by the join, again)
 */
static SiftAggVexpr *
source_quals(const UnRun *u, Relation host, ScanKey keys, int nkeys, SiftAggInput *in)
{
	SiftAggInput probe = *in;
	SiftAggVexpr *vx = palloc0(sizeof(SiftAggVexpr));
	EState	   *estate = u->spec->exec != NULL && u->spec->exec->ps != NULL ? u->spec->exec->ps->state : NULL;
	List	   *stored = NIL;

	if (estate != NULL)
		sift_agg_input_bind(&probe, estate);
	foreach_ptr(Node, q, u->x->where)
		if (!reads_virtual(q, host))
			stored = lappend(stored, q);
	stored = list_concat(sift_srcfold_heap_quals(host, stored), sift_srcfold_scankey_quals(host, keys, nkeys));
	if (stored == NIL || !sift_agg_vexpr_quals(CurrentMemoryContext, stored, 1, estate != NULL ? estate->es_param_list_info : NULL, &probe, vx))
		return NULL;
	*in = probe;
	return vx;
}

/* the columns the source of the run gives (u->in) and the elements of each array it reads with them (u->espec when u->has_elems) */
static void
source_input(UnRun *u, Relation heap, Relation index)
{
	const SiftSrcLayout *lay = sift_f1_reader_of(u->spec->is_table)->layout(u->spec->is_table ? heap : index);
	SiftVecType type[SIFT_AGG_XELEM_COLS];
	int			leaf[SIFT_AGG_XELEM_COLS];

	if (u->spec->is_table)
		sift_agg_input_init_table(&u->in, heap);
	else
		sift_agg_input_init_rel(&u->in, index);
	for (int i = 0; i < u->ncols; i++)
		u->in.col[i] = (SiftAggInCol) {.attno = u->cols[i].attno,.typid = u->cols[i].typid,.scale = u->cols[i].scale,.type = col_vec_type(&u->cols[i])};
	u->in.ncols = u->ncols;
	u->has_elems = true;
	for (int s = 0; s < u->nst; s++)
	{
		const SiftAggXElem *el = u->st[s].el;

		for (int c = 0; c < el->ncols; c++)
			type[c] = un_vec_type(sift_agg_class(sift_agg_elem_read_type(el, c)));
		memcpy(leaf, el->col_leaf, sizeof(leaf));
		u->has_elems &= el->image != 0 ? sift_f1_image_spec(lay, el->group_leaf, el->image, type[0], &u->espec[s]) :
			sift_f1_elem_spec(lay, el->group_leaf, el->ncols, leaf, type, el->col_kind, &u->espec[s]);
		u->espec[s].objects = el->fn == SAGG_E_RECORDSET || el->fn == SAGG_E_PATH;
		u->espec[s].null_arrays = el->fn == SAGG_E_UNNEST;
		u->espec[s].none_is_null = el->fn != SAGG_E_PATH;
		for (int c = 0; c < el->ncols; c++)
		{
			u->espec[s].child_int_bits[c] = (uint8) sift_agg_elem_int_bits(el, c);
			u->espec[s].child_null_raises[c] = sift_agg_elem_null_cast_raises(el, c);
		}
	}
}

/* array s of the run: its columns, and how a row read from the heap gives it */
static void
stream_open(UnRun *u, int s)
{
	UnStream   *st = &u->st[s];
	const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);
	const Expr *arr = sift_agg_ext_stream_array(u->x, s);

	st->el = el;
	for (int c = 0; c < el->ncols; c++)
		st->etype[c] = un_vec_type(sift_agg_class(el->col_type[c]));
	if (el->fn == SAGG_E_UNNEST)
		get_typlenbyvalalign(el->type, &st->typlen, &st->typbyval, &st->typalign);
	else if (!sift_agg_elem_fn_tests_only(el->fn))
		st->rec = sift_agg_recfn_new(CurrentMemoryContext, el, sift_agg_ext_stream_names(u->x, s));
	if (arr != NULL)
		st->arr = sift_f1_unnest_heap_expr(u, unconstify(Expr *, arr));
	else
		sift_f1_unnest_heap_att(u, st->heap_att = un_heap_column(u, el->attno));
}

/*
 * the units of the index none of whose elements passes an equality every row the statement keeps needs (sift_agg_ext_required_elems), but those with a row whose list the leaves cannot hold (an
 * overflow of the lengths, which a list cut by the shredder is) and, for an EXISTS, those with a NULL lengths value, which a JSON null its function raises for is; NULL: no such equality
 */
static SiftColPrune *
elem_zone(const UnRun *u)
{
	bool		calls = false;
	const List *eqs = u->has_elems && !u->spec->is_table ? sift_agg_ext_required_elems(u->x, 0, &calls) : NIL;
	const SiftAggXElem *el = &u->x->elem;
	SiftColPred *preds = palloc(Max(list_length(eqs), 1) * sizeof(SiftColPred));
	SiftColValue *vals = palloc0((list_length(eqs) + 1) * sizeof(SiftColValue));
	SiftColPred *held = palloc(2 * sizeof(SiftColPred));
	SiftColPrune *kids = palloc(3 * sizeof(SiftColPrune));
	SiftColPrune *z = palloc(sizeof(SiftColPrune));
	int			n = 0;

	foreach_node(OpExpr, o, eqs)
		n += sift_agg_elem_leaf_pred(el, o, &preds[n], &vals[n]);
	if (n == 0)
		return NULL;
	held[0] = (SiftColPred) {.col = el->group_leaf,.op = SIFT_COLOP_LT,.nvals = 1,.vals = &vals[n]};
	held[1] = (SiftColPred) {.col = el->group_leaf,.op = SIFT_COLOP_ISNULL};
	kids[0] = (SiftColPrune) {.preds = preds,.npreds = n};
	kids[1] = (SiftColPrune) {.preds = &held[0],.npreds = 1};
	kids[2] = (SiftColPrune) {.preds = &held[1],.npreds = 1};
	*z = (SiftColPrune) {.any = true,.nkids = calls ? 3 : 2,.kids = kids};
	return z;
}

void
sift_f1_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, SiftAggScanStats *stats, SiftAggStarRun *star)
{
	*u = (UnRun) {.spec = spec,.star = star};
	u->row_slot = -1;
	u->x = spec->ext;
	u->index = index;
	u->stats = stats;
	u->nel = u->x->elem.ncols;
	u->ntests = u->x->ntests;
	u->nst = 1 + u->x->nstreams;
	u->bcx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 unnest heap rows");
	u->pidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	u->eidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	u->month_key = palloc0((1 << MONTH_BITS) * sizeof(int32));
	u->month_val = palloc0((1 << MONTH_BITS) * sizeof(int32));
	u->month_unit = CStringGetTextDatum("month");
	sift_f1_unnest_heap_open(u, heap);
	u->hqual = sift_f1_unnest_heap_qual(u);
	for (int s = 0; s < u->nst; s++)
		stream_open(u, s);
	if (u->st[0].rec != NULL)
		u->st[0].rec->need_val = u->x->late_where != NIL;
	u->probe = u->st[0].rec != NULL ? sift_agg_late_probe_open(u->x->late_probe, u->x->late_where, u->estate, u->st[0].rec) : NULL;
	foreach_ptr(Var, v, pull_var_clause((Node *) u->x->late_probe, 0))
		if (v->varno != INNER_VAR)
			sift_f1_unnest_heap_att(u, v->varattno);
	setup_cols(u);
	setup_clauses(u, spec->is_table ? heap : index);
	setup_pipe(u, g, star);
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].month)
		{
			u->mdata[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
			u->mvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		}
	source_input(u, heap, index);
	u->cube = sift_f1_unnest_cube_begin(u, spec->is_table ? heap : index);
	u->elems = elem_zone(u);
}

/* the units the source read, and those its zones and skipping indexes ruled out unread; those the rollups answered are the cube's */
static void
count_units(const UnRun *u)
{
	SiftAggGranCounts grans = {0};

	u->src->granules(u->src, &grans);
	u->stats->grans += grans.read;
	u->stats->grans_pruned_zone += grans.pruned_zone;
	u->stats->grans_pruned_skip += grans.pruned_skip;
}

void
sift_f1_unnest_read(UnRun *u, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const SiftF1Range *range)
{
	SiftAggBatch b;
	SiftF1Scan	scan = un_scan(u, range);

	scan.cube = u->cube;
	scan.elems = u->elems;
	scan = sift_f1_spec_scan(&scan, u->spec);
	u->src = sift_f1_source_open(CurrentMemoryContext, snap, &u->in, source_quals(u, u->spec->is_table ? heap : index, keys, nkeys, &u->in), &scan);
	while (u->src->next(u->src, &b))
		sift_f1_unnest_batch(u, &b, u->has_elems ? sift_f1_source_elems(u->src) : NULL);
	count_units(u);
	u->src->close(u->src);
	u->src = NULL;
}

void
sift_f1_unnest_close(UnRun *u)
{
	if (u->star != NULL)
		sift_agg_star_scan_end(u->star, u->pipe);
	else
		sift_agg_pipe_finish(u->pipe);
	sift_f1_unnest_heap_close(u);
	MemoryContextDelete(u->bcx);
}

void
sift_f1_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
				   SiftAggScanStats *stats, SiftAggStarRun *star)
{
	UnRun		run;

	sift_f1_unnest_open(&run, spec, g, heap, index, stats, star);
	if (star == NULL || !sift_agg_star_joins_none(star))
	{
		run.cube = sift_f1_unnest_count_begin(&run, run.cube);
		sift_f1_unnest_read(&run, heap, index, keys, nkeys, snap, NULL);
	}
	sift_f1_unnest_close(&run);
}
