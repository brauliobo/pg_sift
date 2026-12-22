/*
 * col/f2/agg/unnest/cols.c - the columns of the table the aggregate scan of an unnest reads (col/f2/agg/unnest/int.h): the leaf each is decoded from, and whether every use of a numeric
 * column folds its NaN.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"

#include "agg/scope/scope.h"
#include "col/am/preds.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/store/store.h"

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

static uint8
jbase_of(const SiftColDef *d)
{
	return d->type == SIFT_COLT_BOOL ? SIFT_COLTAG_BOOLEAN : d->type == SIFT_COLT_TEXT ? SIFT_COLTAG_STRING : SIFT_COLTAG_NUMBER;
}

int
sift_f2_unnest_col_index(UnRun *u, const UnLeaves *r, const SiftAggCol *c, bool month)
{
	const int	leaf = leaf_of(r, c);
	const bool	jtype = c->jtype || sift_agg_vatt_is_type(c->attno);
	const bool	jint = c->jint || sift_agg_vatt_is_int_cast(c->attno);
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
		if (u->cols[i].leaf == leaf && !u->cols[i].member && u->cols[i].mask == 0 && u->cols[i].month == month &&
			u->cols[i].jint == jint && u->cols[i].jtype == jtype)
			return i;
	sift_f2_unnest_grow_cols(u);
	if (jtype)
	{
		u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = SAGG_C_TEXT,.jtype = true,.jbase = jbase_of(&r->schema->cols[leaf]),.typid = TEXTOID,.read = true};
		return u->ncols++;
	}
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = sift_agg_unnest_class(c->typid),.month = month,.json = (c->jleaf > 0 || sift_agg_vatt_is_json(c->attno)) && !sift_col_def_arrlen_lane(&r->schema->cols[leaf]),.typid = c->typid,
		.jint = jint,.read = true};
	if (r->key_leaf[leaf] && sift_f2_def_top_key(&r->schema->cols[leaf], &key, &keylen))
	{
		u->cols[u->ncols].json = true;
		u->cols[u->ncols].key = key;
		u->cols[u->ncols].keylen = keylen;
		u->cols[u->ncols].heap_att = heap_attno(u, r->schema->cols[leaf].attno);
	}
	return u->ncols++;
}

/* Each column of the table the pairs of spec read (a key with month: its month is the key), and whether that use folds a NaN of a numeric column */
typedef void (*UnColFn) (void *arg, const SiftAggCol *c, bool month, bool takes_nan);

static void
attr_cols(const SiftAggSpec *spec, UnColFn fn, void *arg)
{
	const SiftAggExt *x = spec->ext;

	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src == SAGG_SRC_ATTR && spec->key[i].derive == 0)
			fn(arg, &spec->key[i], sift_agg_key_bin(spec, i) != NULL, sift_agg_key_takes_nan(spec, i));
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		if (sift_agg_vec_col(spec, v) != NULL && sift_agg_vec_col(spec, v)->src == SAGG_SRC_ATTR && sift_agg_vec_col(spec, v)->derive == 0 && !sift_agg_col_is_flag(sift_agg_vec_col(spec, v)))
			fn(arg, sift_agg_vec_col(spec, v), false, sift_agg_vec_takes_nan(spec, v));
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

				fn(arg, &key, false, false);
			}
	for (int i = 0; i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0 && !sift_agg_col_is_flag(&x->rcol[i]))
			fn(arg, &x->rcol[i], false, false);
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(&it.col[c]))
					fn(arg, &it.col[c], false, true);
			continue;
		}
		for (int c = 0; c <= d->ncond; c++)
			if ((c == 0 ? d->src : d->cond[c - 1]).src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(c == 0 ? &d->src : &d->cond[c - 1]))
				fn(arg, c == 0 ? &d->src : &d->cond[c - 1], false, false);
	}
	for (int i = 0; x->where != NIL && i < spec->nfcols; i++)
		if (spec->fcol[i].src == SAGG_SRC_ATTR && spec->fcol[i].derive == 0 && !sift_agg_col_is_flag(&spec->fcol[i]))
			fn(arg, &spec->fcol[i], false, true);
}

typedef struct ColsOf
{
	UnRun	   *u;
	const UnLeaves *r;
} ColsOf;

static void
add_col(void *arg, const SiftAggCol *c, bool month, bool takes_nan)
{
	const ColsOf *co = arg;
	const int	i = sift_f2_unnest_col_index(co->u, co->r, c, month);

	co->u->cols[i].nan_refused |= !takes_nan;
}

static int
test_col(void *arg, const SiftAggCol *c)
{
	const ColsOf *co = arg;
	const int	i = sift_f2_unnest_col_index(co->u, co->r, c, false);

	co->u->cols[i].nan_refused = true;
	return i;
}

void
sift_f2_unnest_setup_cols(UnRun *u, const UnLeaves *r)
{
	attr_cols(u->spec, add_col, &(ColsOf) {u, r});
	if (u->ntests > 0)
	{
		u->tests = sift_agg_row_tests_open_exec(CurrentMemoryContext, u->spec);
		sift_agg_row_tests_bind_dims(u->tests, u->star, test_col, &(ColsOf) {u, r});
	}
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

bool
sift_f2_unnest_nan_col(const UnCol *c)
{
	return c->typid == NUMERICOID && !c->json && !c->member && c->mask == 0 && !c->month;
}

/* the leaves of an index, from its own state, or of the store of a sift_table */
UnLeaves
sift_f2_unnest_host_leaves(Relation host, bool table)
{
	const SiftColRel *r = table ? NULL : sift_col_rel_private(host, CurrentMemoryContext);
	const SiftF2Store *st = table ? sift_f2_store_open(host) : NULL;

	if (table)
		return (UnLeaves) {.schema = st->schema,.first = st->att_first,.key_leaf = sift_f2_path_key_leaves(st)};
	return (UnLeaves) {.schema = r->schema,.first = r->first,.key_leaf = sift_f2_rel(host)->key_leaf};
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
	u->stats->grans_pruned_bloom += (uint64) (now->granules_bloom_skipped - since->granules_bloom_skipped);
	u->stats->grans_pruned_skip += (uint64) (now->granules_skip_skipped - since->granules_skip_skipped);
	u->stats->grans_pruned_router += (uint64) (now->granules_router_skipped - since->granules_router_skipped);
	u->stats->grans_pruned_dict += (uint64) ((now->granules_dict_skipped - since->granules_dict_skipped) +
											 (now->granules_elem_dict_skipped - since->granules_elem_dict_skipped));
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
