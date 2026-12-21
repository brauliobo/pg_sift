/*
 * col/f2/agg/unnest/run.c - the aggregate scan of a LATERAL unnest of an array column (col/f2/agg/unnest/run.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"

#include "agg/pg_exec.h"
#include "agg/qual/qual.h"
#include "agg/scope/scope.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/store/store.h"

static SiftVecType
vec_type(SiftAggClass cls)
{
	return cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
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
		ps.col[i] = (SiftF2PullCol) {.leaf = u->cols[i].leaf,.type = !u->cols[i].member ? vec_type(u->cols[i].cls) : u->cols[i].map > 0 || u->cols[i].length || u->cols[i].ileaf ? SVEC_I64 : SVEC_F64,
		.jtype = u->cols[i].jtype,.jbase = u->cols[i].jbase,.nan = sift_f2_unnest_nan_col(&u->cols[i])};
		if (u->cols[i].mask > 0)
			ps.mask[u->cols[i].mask - 1].leaf = u->cols[i].leaf;
	}
	for (int s = 0; s < ps.ngroups; s++)
	{
		const UnStream *st = &u->st[s];

		ps.group[s] = (SiftF2PullGroup) {.leaf = st->el->group_leaf,.image = st->el->image,.absent_empty = st->el->fn != SAGG_E_PATH,.nchild = st->nchild};
		for (int pc = 0; pc < st->nchild; pc++)
		{
			const int	c = st->child_slot[pc];

			ps.group[s].child[pc] = (SiftF2PullCol) {.leaf = st->el->col_leaf[c],.type = st->ctype[pc],.kind = st->el->col_kind[c],
				.int_bits = (uint8) sift_agg_elem_int_bits(st->el, c),.null_raises = sift_agg_elem_null_cast_raises(st->el, c)};
		}
	}
	for (int m = 0; m < u->nmaps; m++)
		ps.group[ps.ngroups++] = (SiftF2PullGroup) {.leaf = u->map[m].group,.nchild = 2,.child = {{.leaf = u->map[m].key,.type = SVEC_DICT32}, {.leaf = u->map[m].value,.type = SVEC_F64}}};
	SIFT_INVARIANT(u->nmaps == 0 || nst > 0, "the maps of the rows of an unnest follow the arrays of its streams");
	return ps;
}

typedef struct UnFacts
{
	UnRun	   *run;
	const UnLeaves *leaves;
} UnFacts;

static int
fact_index(void *arg, const SiftAggCol *col, bool month)
{
	const UnFacts *facts = arg;

	return sift_f2_unnest_col_index(facts->run, facts->leaves, col, month);
}

static void
setup_pipe(UnRun *u, const UnLeaves *r, SiftAggGroup *g, const SiftAggStarRun *star)
{
	SiftUnColumn *cols = palloc(u->ncols * sizeof(SiftUnColumn));
	const SiftUnLayout layout = {.cols = cols,.etype = u->st[0].etype,
		.ndims = u->x->elem.semi ? u->x->ndims : u->x->nmain,.index = fact_index,.arg = &(UnFacts) {u, r}};

	for (int i = 0; i < u->ncols; i++)
		cols[i] = (SiftUnColumn) {.type = u->cols[i].mask > 0 ? SVEC_I64 : vec_type(u->cols[i].cls),
			.month = u->cols[i].month,.nan_refused = u->cols[i].nan_refused};
	u->em = (SiftUnEmit) {.spec = u->spec,.rows = u->rows,.obs = &u->obs,.ncols = u->ncols,.eused = u->eused,.flag_used = u->flag_used,
		.flagv = u->flagv,.tidv = &u->tidv,.pidx = u->pidx,.eidx = u->eidx,.probe = u->probe,.econtext = u->econtext};
	sift_un_setup(&u->em, &layout, g, star);
	u->pipe = u->em.pipe;
	u->row_slot = u->em.row_slot;
	if (u->spec->scope_weights != NULL)
	{
		u->pipe->sink = sift_f2_unnest_scope_sink;
		u->pipe->sink_arg = u;
	}
	pfree(cols);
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
	u->doc_cache = NULL;
	u->doc_cache_n = u->doc_cache_cap = 0;
	u->doc_cache_has_tid = false;
	for (int i = 0; i < u->ncols; i++)
	{
		u->fv[i] = b->col[i];
		if (u->cols[i].mask > 0)
			presence_column(u, i, b);
		else if (u->cols[i].member)
			sift_f2_unnest_member_column(u, i, b, bs);
		else if (u->cols[i].json && u->cols[i].read)
			sift_f2_unnest_json_column(u, i, b, bs);
		if (u->cols[i].month)
			u->fv[i] = sift_un_month_column(&u->em, i, &b->col[i], b->n, bs->mask, u->bcx);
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
		u->bs.mask[w] &= keep[w] | (u->where_flags ? ~u->held[w] : 0);
}

/* the element columns of stream s of the batch */
static void
elem_vecs(const UnRun *u, int s, const SiftF2ElemStream *es, SiftVec *ev)
{
	const int	ord_slot = sift_agg_elem_ord_slot(u->st[s].el);

	for (int pc = 0; pc < u->st[s].nchild; pc++)
	{
		const int	c = u->st[s].child_slot[pc];

		if (es->child_type[pc] == SVEC_DICT32 && es->child_dict[pc] != NULL)
		{
			SiftKeyDict *kd = unconstify(SiftKeyDict *, &u->elem_kdict[s][c]);

			*kd = (SiftKeyDict) {.d = *es->child_dict[pc],.gen = 0};
			ev[c] = (SiftVec) {.type = SVEC_DICT32,.data = unconstify(void *, es->child_data[pc]),
				.valid = unconstify(uint64 *, es->child_valid[pc]),.len = (uint16) Min(es->n_elems, UINT16_MAX),
				.all_valid = false,.dict = &kd->d};
		}
		else
			ev[c] = sift_agg_elem_col_vec(u->st[s].el, c, u->st[s].etype[c], es->child_data[pc], es->child_valid[pc], es->n_elems, u->bcx);
	}
	if (ord_slot >= 0)
	{
		int64	   *ord = MemoryContextAllocAligned(u->bcx, Max((Size) es->n_elems, 1) * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		uint64	   *valid = MemoryContextAllocZero(u->bcx, ((es->n_elems + 63) / 64 + 1) * sizeof(uint64));
		const SiftArrayLayout *lay = &es->layout;

		for (uint32 p = 0; p < lay->n_parents; p++)
			for (uint32 e = lay->offsets[p]; e < lay->offsets[p + 1]; e++)
			{
				ord[e] = (int64) (e - lay->offsets[p] + 1);
				valid[e >> 6] |= UINT64CONST(1) << (e & 63);
			}
		ev[ord_slot] = (SiftVec) {.type = SVEC_I64,.data = ord,.valid = valid,.len = (uint16) Min(es->n_elems, UINT16_MAX),.all_valid = false,.dense = true};
	}
}

void
sift_f2_unnest_materialize_dict(UnRun *u, int s, int c, const SiftF2ElemStream *es, uint32 lo, uint32 hi, SiftVec *v)
{
	UnElemMat  *m;

	if (v->type != SVEC_DICT32 || v->dict == NULL)
		return;
	if (hi > es->n_elems)
		hi = es->n_elems;
	if (lo > hi)
		lo = hi;
	if (u->mat_cx == NULL)
		u->mat_cx = sift_mem_allocset_create(u->bcx->parent, "sift f2 unnest dict mat");
	if (u->mat_gen != es->gcx_gen)
	{
		MemoryContextReset(u->mat_cx);
		sift_agg_budget_release(u->budget, SIFT_AMEM_DECODE, u->mat_reserved);
		u->mat_reserved = 0;
		memset(u->mat, 0, sizeof(u->mat));
		u->mat_gen = es->gcx_gen;
	}
	m = &u->mat[s][c];
	if (m->dict_sv == NULL || m->out == NULL)
	{
		const uint64 need = (m->dict_sv == NULL ? (uint64) Max(((const SiftGranuleDict *) v->dict)->n, 1) * sizeof(SiftStrView) : 0) +
			(m->out == NULL ? Max((Size) es->n_elems * sizeof(SiftStrView), 1) + SIFT_VEC_PAD : 0);

		if (!sift_agg_budget_try_reserve(u->budget, SIFT_AMEM_DECODE, need))
		{
			if (u->mat_reserved > 0)
			{
				MemoryContextReset(u->mat_cx);
				sift_agg_budget_release(u->budget, SIFT_AMEM_DECODE, u->mat_reserved);
				u->mat_reserved = 0;
				memset(u->mat, 0, sizeof(u->mat));
			}
			sift_agg_budget_reserve_force(u->budget, SIFT_AMEM_DECODE, need);
		}
		u->mat_reserved += need;
	}
	if (m->dict_sv == NULL)
		m->dict_sv = sift_granule_dict_views(v->dict, u->mat_cx);
	if (m->out == NULL)
		m->out = MemoryContextAllocAligned(u->mat_cx, Max((Size) es->n_elems * sizeof(SiftStrView), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	if (!m->has_range)
	{
		u->stats->dict_mat_elems += sift_granule_dict_materialize_range(v, lo, hi, es->n_elems, m->dict_sv, m->out);
		m->lo = lo;
		m->hi = hi;
		m->has_range = true;
	}
	else if (lo >= m->lo && hi <= m->hi)
	{
		v->type = SVEC_STRVIEW;
		v->data = m->out;
		v->dict = NULL;
	}
	else if (lo >= m->hi)
	{
		u->stats->dict_mat_elems += sift_granule_dict_materialize_range(v, lo, hi, es->n_elems, m->dict_sv, m->out);
		m->lo = lo;
		m->hi = hi;
	}
	else
	{
		uint32		n_mat = 0;

		if (lo < m->lo)
		{
			SiftVec		tmp = *v;

			n_mat += sift_granule_dict_materialize_range(&tmp, lo, Min(hi, m->lo), es->n_elems, m->dict_sv, m->out);
			m->lo = lo;
		}
		if (hi > m->hi)
		{
			SiftVec		tmp = *v;

			n_mat += sift_granule_dict_materialize_range(&tmp, Max(lo, m->hi), hi, es->n_elems, m->dict_sv, m->out);
			m->hi = hi;
		}
		u->stats->dict_mat_elems += n_mat;
		v->type = SVEC_STRVIEW;
		v->data = m->out;
		v->dict = NULL;
	}
}

static bool
active_elem_span(const SiftArrayLayout *lay, const uint64 *mask, const uint64 *doc_valid, uint32 *lo_out, uint32 *hi_out)
{
	const uint32 words = (lay->n_parents + 63) / 64;
	bool		found = false;
	uint32		lo = 0;
	uint32		hi = 0;

	for (uint32 w = 0; w < words; w++)
	{
		uint64		bits = mask[w] & (doc_valid != NULL ? doc_valid[w] : ~UINT64CONST(0));

		if (bits == 0)
			continue;
		if (!found)
		{
			lo = lay->offsets[w * 64 + (uint32) __builtin_ctzll(bits)];
			found = true;
		}
		hi = lay->offsets[w * 64 + 63 - (uint32) __builtin_clzll(bits) + 1];
	}
	*lo_out = lo;
	*hi_out = hi;
	return found && lo < hi;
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
	uint64		any_held = 0;
	uint32		handled;
	uint32		rem;

	MemoryContextReset(u->bcx);
	memset(u->held, 0, sizeof(u->held));
	memset(u->failed, 0, sizeof(u->failed));
	for (uint32 w = 0; w < words; w++)
	{
		u->held[w] = u->bs.mask[w] & ~b->elem->poison[w];
		any_held |= u->held[w];
	}
	if (any_held == 0)
		return;
	for (int s = 0; s < u->nst; s++)
	{
		elem_vecs(u, s, &b->elem[s], ev[s]);
		in[s] = (SiftAggStreamIn) {.lay = &b->elem[s].layout,.doc_valid = b->elem[s].doc_valid,.ev = ev[s]};
	}
	sift_f2_unnest_path_recheck(u, b);
	handled = sift_f2_unnest_xtest_eval(u, b, in);
	rem = ((UINT32_C(1) << u->ntests) - 1) & ~handled;
	if (rem != 0)
	{
		sift_f2_unnest_xtest_materialize_rem(u, b, ev, rem);
		sift_agg_row_tests_eval_mask(u->tests, in, u->fv, u->outer_slot, u->held, rem, u->yes, u->known);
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
			if (m == SIFT_UN_BATCH)
			{
				sift_f2_unnest_emit_pairs(u, u->fv, NULL, m);
				m = 0;
			}
		}
	}
	if (m > 0)
		sift_f2_unnest_emit_pairs(u, u->fv, NULL, m);
}

static bool
test_col_ready(const UnCol *c)
{
	return c->mask > 0 || (!c->member && !c->month && !(c->json && c->read && (c->jint || c->cls != SAGG_C_I64)));
}

static void
prep_test_cols(UnRun *u, const SiftF2ExtBatch *b)
{
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].mask > 0)
			presence_column(u, i, b);
		else if (test_col_ready(&u->cols[i]))
			u->fv[i] = b->col[i];
		else
			u->fv[i] = (SiftVec) {0};
}

typedef struct HeapFallbackRow
{
	uint64		tid;
	uint32		row;
} HeapFallbackRow;

static int
heap_fallback_cmp(const void *a, const void *b)
{
	const HeapFallbackRow *x = a,
			   *y = b;

	return (x->tid > y->tid) - (x->tid < y->tid);
}

static void
fold_heap_fallback(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *cols, const uint64 *mask, int words, bool check_pulled, bool allow_tests)
{
	HeapFallbackRow rows[SIFT_VEC_LEN];
	int			nrows = 0;

	for (int w = 0; w < words; w++)
		for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 row = w * 64 + __builtin_ctzll(bits);

			rows[nrows++] = (HeapFallbackRow) {.tid = b->tid[row],.row = row};
		}
	if (nrows > 1)
		qsort(rows, nrows, sizeof(rows[0]), heap_fallback_cmp);
	for (int i = 0; i < nrows; i++)
	{
		if (check_pulled && u->pulled <= u->seen)
			break;
		if (allow_tests && u->ntests > 0)
			sift_f2_unnest_emit_test_heap_row(u, rows[i].tid, rows[i].row);
		else
			sift_f2_unnest_emit_heap_row(u, cols, rows[i].tid, rows[i].row);
		if (!check_pulled && u->stream_rejected != NULL && *u->stream_rejected)
			return;
	}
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
	if (u->rows != NULL)
		u->tidv = (SiftVec) {.data = unconstify(uint64 *, b->tid),.len = b->n,.all_valid = true,.dense = true,.type = SVEC_I64};
	if (u->row_slot >= 0)
		sift_agg_pipe_semi_reset(u->pipe);
	memset(bs->mask, 0, sizeof(bs->mask));
	memcpy(bs->mask, b->live, words * sizeof(uint64));
	if (n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
	if (!sift_f2_unnest_apply_two_cov_mask(u, b, words))
		return;
	if (u->scope_col >= 0 && !sift_f2_unnest_scope_filter(u, b))
		return;
	if (u->pre_vet.npred > 0 && !sift_f2_unnest_restrict_pre_vet(u, b))
		return;
	if (!u->where_flags && u->has_where)
		restrict_where(u, b);
	if (!sift_f2_unnest_star_filter(u, b))
		return;
	if (!u->where_flags && sift_f2_unnest_vet_rows(u, b) == 0)
		return;
	if (u->ntests > 0)
	{
		prep_test_cols(u, b);
		decide_tests(u, b);
		fill_flags(u, b->n);
	}
	if (u->where_flags)
	{
		if (u->has_where)
			restrict_where(u, b);
		if (sift_f2_unnest_vet_rows(u, b) == 0)
			return;
	}
	MemoryContextReset(u->bcx);
	compute_columns(u, b, bs);
	if (u->bq != NULL && sift_f2_unnest_restrict_quals(u, b) == 0)
		return;
	if (u->ntests > 0 && !sift_f2_unnest_drop_failed(u, n))
		return;
	u->stats->rows += bs->n_active;
	sift_f2_unnest_star_parent_left(u, b);
	elem_vecs(u, 0, es, ev);
	sift_f2_unnest_dict_begin_batch(u, b, ev);
	if (u->x->row_tests)
		emit_tested(u, b, fallback);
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
				uint64		amask[SIFT_VEC_WORDS];
				uint32		lo = 0,
							hi = 0;

				for (int w = 0; w < words; w++)
					amask[w] = bs->mask[w] & ~u->heap[w];
				if (active_elem_span(&es->layout, amask, es->doc_valid, &lo, &hi))
				{
					memcpy(ev_eval, ev, sizeof(ev_eval));
					for (int c = 0; c < u->nel; c++)
						if (ev_eval[c].type == SVEC_DICT32)
							sift_f2_unnest_materialize_dict(u, 0, c, es, lo, hi, &ev_eval[c]);
					sift_agg_elem_eval(u->eev, ev_eval, lo, hi, &in, wkeep);
				}
				keep = wkeep;
			}
			in.elem_mask = keep;
		}
		while (!sift_unnest_done(&in, &cur))
		{
			const uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_UN_BATCH, fallback);

			CHECK_FOR_INTERRUPTS();
			if (m > 0)
				sift_f2_unnest_emit_pairs(u, u->fv, ev, m);
			if (u->stream_rejected != NULL && *u->stream_rejected)
				return;
		}
	}
	u->parent_match_mask = 0;
	{
		uint64		heap_mask[SIFT_VEC_WORDS];

		for (int w = 0; w < words; w++)
			heap_mask[w] = fallback[w] & bs->mask[w];
		fold_heap_fallback(u, b, u->fv, heap_mask, words, false, true);
		if (u->stream_rejected != NULL && *u->stream_rejected)
			return;
	}
	sift_f2_unnest_heap_flush(u, u->fv);
}

/* a statement of plain columns of the table and of the element, the pairs of which the compute threads can fold as the serial run does (no qual of the element PostgreSQL evaluates, no numeric
 * column, whose NaN the words of the threads cannot hold); the months and key presences the leader computes (par_columns) */
static bool
par_plain(const UnRun *u)
{
	const SiftAggElemFn fn = u->x->elem.fn;

	if ((fn != SAGG_E_UNNEST && fn != SAGG_E_RECORDSET && fn != SAGG_E_EACH && fn != SAGG_E_EACH_TEXT &&
		 fn != SAGG_E_OBJECT_KEYS && fn != SAGG_E_MEMBERS) ||
		(fn == SAGG_E_MEMBERS && u->x->elem.group_leaf < 0) ||
		sift_agg_elem_ord_slot(&u->x->elem) >= 0 ||
		u->ntests > 0 || u->bq != NULL || u->row_slot >= 0 || u->spec->scope_weights != NULL ||
		(u->eev != NULL && sift_agg_elem_eval_pg(u->eev)))
		return false;
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].json || u->cols[i].jtype || sift_f2_unnest_nan_col(&u->cols[i]))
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
	if (u->pre_vet.npred > 0 && !sift_f2_unnest_restrict_pre_vet(u, b))
		return false;
	if (u->has_where)
		restrict_where(u, b);
	if (!sift_f2_unnest_star_filter(u, b) || sift_f2_unnest_vet_rows(u, b) == 0)
		return false;
	memcpy(mask, bs->mask, words * sizeof(uint64));
	return true;
}

/* The rows whose array the index cannot hold leave mask and are folded from the heap with the columns of the batch (not again by a rerun) */
static void
par_fold_heap_rows(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *cols, uint64 *mask)
{
	const SiftF2ElemStream *es = b->elem;
	const int	words = (b->n + 63) / 64;

	{
		uint64		heap_mask[SIFT_VEC_WORDS];

		for (int w = 0; w < words; w++)
		{
			heap_mask[w] = mask[w] & es->poison[w];
			mask[w] &= ~heap_mask[w];
		}
		if (u->pulled > u->seen)
		{
			fold_heap_fallback(u, b, cols, heap_mask, words, true, false);
			sift_f2_unnest_heap_flush(u, cols);
		}
	}
}

/* The columns of the batch the threads read: those the leader computes (months, through the zone of the session, and key presences) for the rows of mask, the others as the pull decoded them */
static const SiftVec *
par_columns(UnRun *u, const SiftF2ExtBatch *b, const uint64 *mask)
{
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].mask > 0)
			presence_column(u, i, b);
		else if (u->cols[i].month)
			u->fv[i] = sift_un_month_column(&u->em, i, &b->col[i], b->n, mask, u->bcx);
		else
			u->fv[i] = b->col[i];
	return u->fv;
}

static bool
par_next_batch(void *arg, const SiftF2ExtBatch **bp, const SiftVec **cols, uint64 *mask)
{
	UnRun	   *u = arg;

	while ((*bp = sift_f2_pull_next(u->pull)) != NULL)
	{
		uint64		any = 0;

		CHECK_FOR_INTERRUPTS();
		u->pulled++;
		u->stats->batches += u->pulled > u->seen;
		if (!par_select_rows(u, *bp, mask))
			continue;
		u->stats->rows += u->pulled > u->seen ? u->bs.n_active : 0;
		MemoryContextReset(u->bcx);
		*cols = par_columns(u, *bp, mask);
		par_fold_heap_rows(u, *bp, *cols, mask);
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
	}
	if (u->eev != NULL)
		for (int c = 0; c < u->nel; c++)
			if (ev[c].type == SVEC_DICT32)
				sift_f2_unnest_materialize_dict(u, 0, c, b->elem, b->elem->elem_lo, b->elem->elem_hi, &ev[c]);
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

	u->parent_match_mask = 0;
	while (!sift_unnest_done(&in, &cur))
	{
		const uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_UN_BATCH, none);

		CHECK_FOR_INTERRUPTS();
		if (m > 0)
			sift_f2_unnest_emit_pairs(u, sl->base.col, sl->base.elem, m);
	}
}

static void
par_redo(void *arg)
{
	UnRun	   *u = arg;

	sift_f2_pull_end(u->pull);
	sift_f2_unnest_dict_reset(u);
	u->mat_gen = 0;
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

			u->wcol[i] = spec->fcol[i].src == SAGG_SRC_ATTR && spec->fcol[i].derive == 0 && !flag ? sift_f2_unnest_col_index(u, r, &spec->fcol[i], false) : -1;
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

static bool
elem_col_in_distinct(const SiftAggSpec *spec, int c)
{
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (sift_agg_kind_distinct(a->kind) && a->arg.src == SAGG_SRC_ELEM && a->arg.slot == c)
			return true;
		for (int x = 0; x < a->nxcols; x++)
			if (a->xcol[x].src == SAGG_SRC_ELEM && a->xcol[x].slot == c)
				return true;
	}
	return false;
}

/* stream s: the columns of its elements, and how a row read from the heap gives them */
static void
stream_init(UnRun *u, int s, AttrNumber heap_att)
{
	UnStream   *st = &u->st[s];
	const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);

	st->el = el;
	st->nchild = 0;
	for (int c = 0; c < el->ncols; c++)
	{
		const Oid	rtype = sift_agg_elem_read_type(el, c);
		const bool	dict32 = s == 0 &&
			((c == 0 && (el->fn == SAGG_E_EACH || el->fn == SAGG_E_EACH_TEXT || el->fn == SAGG_E_OBJECT_KEYS)) ||
			 (el->fn == SAGG_E_MEMBERS && el->col_leaf[c] >= 0 && !OidIsValid(el->col_valid_type[c]) &&
			  sift_agg_class(rtype) == SAGG_C_TEXT && !elem_col_in_distinct(u->spec, c)));

		st->etype[c] = c == sift_agg_elem_ord_slot(el) ? SVEC_I64 :
			el->col_type[c] == NUMERICOID ? SVEC_DATUM : vec_type(sift_agg_class(el->col_type[c]));
		if (el->col_leaf[c] == SIFT_AGG_ORD_LEAF)
			continue;
		st->child_slot[st->nchild] = c;
		st->ctype[st->nchild] = dict32 ? SVEC_DICT32 : vec_type(sift_agg_class(rtype));
		st->nchild++;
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
		if (u->st[0].rec != NULL)
			u->st[0].rec->need_val = u->x->late_where != NIL;
		u->probe = u->st[0].rec != NULL ? sift_agg_late_probe_open(u->x->late_probe, u->x->late_where, u->estate, u->st[0].rec) : NULL;
		u->econtext = sift_agg_exec_context(spec);
		MemoryContextSwitchTo(old);
	}
	u->pidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	u->eidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
}

static void
unrun_buffers(UnRun *u)
{
	const int	nc = Max(u->ncols, 1);

	u->fv = palloc0(nc * sizeof(SiftVec));
	u->jdata = palloc0(nc * sizeof(void *));
	u->jvalid = palloc0(nc * sizeof(uint64 *));
	u->pcol = palloc0(nc * sizeof(int));
	for (int i = 0; i < u->ncols; i++)
	{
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
	u->stats->grans_pruned_router += (uint64) (now->granules_router_skipped - since->granules_router_skipped);
	u->stats->grans_pruned_dict += (uint64) (now->granules_elem_dict_skipped - since->granules_elem_dict_skipped);
	u->stats->dirty_rows += (uint64) (now->dirty_rows - since->dirty_rows);
	u->stats->aio_batches += (uint64) (now->aio_batches - since->aio_batches);
	u->stats->aio_blocks += (uint64) (now->aio_blocks - since->aio_blocks);
	u->stats->sparse_decodes += (uint64) (now->child_dict_sparse - since->child_dict_sparse);
	for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++)
	{
		u->stats->cache.hits[i] += now->cache.hits[i] - since->cache.hits[i];
		u->stats->cache.misses[i] += now->cache.misses[i] - since->cache.misses[i];
	}
}

void
sift_f2_unnest_close(UnRun *u)
{
	sift_f2_unnest_xtest_close(u);
	sift_f2_unnest_dict_close(u);
	if (u->pipe != NULL)
		u->stats->dim_probes += u->pipe->dim_probes;
	if (u->star != NULL)
		sift_agg_star_scan_end(u->star, u->pipe);
	else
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
	sift_un_pair_buf_free(&u->hb);
	if (u->mat_cx != NULL)
	{
		sift_agg_budget_release(u->budget, SIFT_AMEM_DECODE, u->mat_reserved);
		u->mat_reserved = 0;
		MemoryContextDelete(u->mat_cx);
	}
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
sift_f2_unnest_open_run(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats,
						SiftAggStarRun *star)
{
	UnLeaves	r;

	*u = (UnRun) {.host = index != NULL ? index : heap,.table = index == NULL,.snap = snap,.star = star,.rows = rows,.budget = sift_agg_group_exec_budget(g),.cov_date_col = -1};
	r = host_leaves(u->host, u->table);
	unrun_init(u, spec, heap, stats);
	sift_f2_unnest_setup_cols(u, &r); setup_clauses(u, &r); sift_f2_unnest_setup_bq(u, &r);
	setup_pipe(u, &r, g, star); sift_f2_unnest_dict_open(u); unrun_buffers(u);
	sift_agg_vet_begin(&u->vet, heap, snap, stats); sift_agg_vis_open(&u->vis, &u->vet, index);
	u->ps = pull_spec(u);
	for (int i = 0; i < u->ncols; i++) u->pcol[i] = i;
	if (!u->table)
	{
		const SiftUnnestQualsState qs = sift_f2_unnest_where_preds(u, &r, keys, nkeys, &u->ps);

		u->where_preds = qs == SIFT_UNNEST_QUALS_EXACT; u->where_empty = qs == SIFT_UNNEST_QUALS_EMPTY;
	}
	if (!u->where_empty)
	{
		int			nzones = 0;
		const SiftColPrune *zones = sift_f2_agg_zone_tests(u->spec, u->host, u->star, &nzones, u->stats);

		if (nzones > 0)
		{
			u->ps.zones = zones;
			u->ps.nzones = nzones;
		}
	}
	sift_f2_unnest_elem_preds(u, &r, star, &u->ps);
}

void sift_f2_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats, SiftAggStarRun *star)
{ sift_f2_unnest_open_run(u, spec, g, NULL, heap, index, keys, nkeys, snap, stats, star); }

void sift_f2_unnest_pull_begin(UnRun *u, SiftAggMapPreagg *map, Snapshot snap)
{
	if (map != NULL) u->ps.plan = sift_agg_map_preagg_cover(map, snap, &u->ps.skip_gens, &u->ps.nskip_gens);
	u->ps.gran_sink = map != NULL ? sift_agg_map_preagg_try_granule : NULL;
	u->ps.gran_arg = map;
	u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
}

void sift_f2_unnest_pull_end(UnRun *u) { sift_f2_unnest_count_grans(u, &(SiftF2PullStats) {0}); sift_f2_pull_end(u->pull); }

void
sift_agg_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
					SiftAggScanStats *stats, SiftAggStarRun *star)
{
	UnRun		run, *u = &run;
	SiftAggMapPreagg *map;
	const SiftF2ExtBatch *b;

	sift_f2_unnest_open(u, spec, g, heap, index, keys, nkeys, snap, stats, star);
	if (!u->where_empty && (star == NULL || !sift_agg_star_joins_none(star)))
	{
		u->ps.router = router; sift_f2_unnest_xtest_open(u);
		map = sift_agg_map_preagg_begin(u);
		sift_f2_unnest_pull_begin(u, map, snap);
		if (map == NULL && star != NULL) { sift_agg_star_open_raw(star); sift_agg_star_attach(star, u->pipe); }
		if (map != NULL || !unnest_par(u, g))
			while ((b = sift_f2_pull_next(u->pull)) != NULL)
			{
				CHECK_FOR_INTERRUPTS();
				if (star != NULL) { sift_agg_star_open_raw(star); sift_agg_star_attach(star, u->pipe); }
				sift_f2_unnest_batch(u, b);
			}
		sift_f2_unnest_pull_end(u);
		if (map != NULL) sift_agg_map_preagg_end(map);
	}
	sift_f2_unnest_close(u);
}
