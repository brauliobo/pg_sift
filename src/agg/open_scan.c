/*
 * agg/open_scan.c - the groups of a statement from the batches of SiftStoreOps.open (agg/open_scan.h). The columns the keys, aggregates and batch quals read are opened as the wide
 * vectors the operators fold (an integer, a date or a timestamp as int64, a float as double, a text as a view, a numeric as its scaled integer); the batch quals run over them as they do for
 * the scan of a zone-pruned format, and the rows left go through the pipe of the groups.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the relation */
#include "postgres.h"

#include "optimizer/optimizer.h"

#include "core/popcount.h"

#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/qual/bqual.h"
#include "agg/open_scan.h"
#include "agg/pipe.h"

typedef struct OpenScan
{
	const SiftAggSpec *spec;
	SiftAggInput in;
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	SiftVec    *fact[SIFT_AGG_MAX_COLS];
} OpenScan;

static bool
class_ok(const SiftAggCol *c)
{
	const SiftAggClass cls = sift_agg_class(c->typid);

	return c->attno > 0 && c->src == SAGG_SRC_ATTR && c->jleaf == 0 && c->derive == 0 && c->typid != NUMERICOID && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64 || cls == SAGG_C_TEXT);
}

static bool
agg_ok(const SiftAggCall *a)
{
	if (a->kind == SAGG_GEN_PG || a->kind == SAGG_OSA || a->kind == SAGG_PCT_CONT || a->kind == SAGG_STRING_AGG || a->fclause != 0)
		return false;
	return (!sift_agg_kind_reads_column(a->kind) || class_ok(&a->arg)) && (a->arg2.attno == 0 || class_ok(&a->arg2)) && a->nxcols == 0;
}

/* The columns a batch holds for a statement, each attribute once for every class it is read as (as a fold of a batch source asks for them); the count stops past cap */
typedef struct BatchCols
{
	int			cap;
	int			n;
	struct
	{
		int			attno;
		int			jmember;
		SiftAggClass cls;
	}			id[SIFT_AGG_MAX_COLS + 1];
} BatchCols;

static void
batch_col(BatchCols *bc, const SiftAggSpec *s, SiftAggCol c)
{
	int			attno;
	SiftAggClass cls;

	if (c.src == SAGG_SRC_DIM || bc->n > bc->cap)
		return;
	if (c.derive > 0)
	{
		if (sift_agg_pgexpr_sourceless(s, &s->derive[c.derive - 1]))
			return;
		c = s->derive[c.derive - 1].src;
	}
	attno = sift_agg_col_batch_attno(&c);
	cls = sift_agg_col_class(&c);
	for (int i = 0; i < bc->n; i++)
		if (bc->id[i].attno == attno && bc->id[i].jmember == c.jmember && bc->id[i].cls == cls)
			return;
	bc->id[bc->n].attno = attno;
	bc->id[bc->n].jmember = c.jmember;
	bc->id[bc->n++].cls = cls;
}

static void
derive_cols(BatchCols *bc, const SiftAggSpec *s, const SiftAggDerive *d)
{
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
	{
		batch_col(bc, s, d->src);
		for (int i = 0; i < d->ncond; i++)
			batch_col(bc, s, d->cond[i]);
		return;
	}
	sift_agg_pgexpr_item(s, d, &it);
	for (int i = 0; i < it.nin; i++)
		batch_col(bc, s, it.col[i]);
}

/* The attributes the quals read: a qual the source decides holds a column of the input of its own */
static int
qual_cols(const SiftAggSpec *s)
{
	List	   *vars = pull_var_clause((Node *) list_concat_copy(s->indexqual, s->vqual), PVC_RECURSE_PLACEHOLDERS);
	Bitmapset  *atts = NULL;

	foreach_node(Var, v, vars)
		atts = bms_add_member(atts, v->varattno - FirstLowInvalidHeapAttributeNumber);
	return bms_num_members(atts);
}

bool
sift_agg_spec_batch_fits(const SiftAggSpec *s, int cap)
{
	BatchCols	bc = {.cap = Min(cap, SIFT_AGG_MAX_COLS)};
	const SiftAggExt *x = s->ext;

	for (int i = 0; i < s->nkeys; i++)
		batch_col(&bc, s, s->key[i]);
	for (int v = 0; v < sift_agg_spec_nvec(s); v++)
		if (sift_agg_vec_col(s, v) != NULL)
			batch_col(&bc, s, *sift_agg_vec_col(s, v));
	for (int d = 0; x != NULL && d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
				batch_col(&bc, s, sift_agg_xdim_key_col(&x->dim[d], k));
	for (int i = 0; x != NULL && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR)
			batch_col(&bc, s, x->rcol[i]);
	for (int k = 0; k < s->nderive; k++)
		derive_cols(&bc, s, &s->derive[k]);
	return bc.n + qual_cols(s) <= bc.cap;
}

bool
sift_agg_open_scan_ok(const SiftAggSpec *s)
{
	if (s->rows || s->nparts != 0 || s->ext != NULL || s->indexqual != NIL || s->jsonqual != NIL || OidIsValid(s->text_indexoid) || s->par_strategy != 0 || s->nderive != 0 || s->nbins != 0 ||
		s->nfilters != 0 || s->nfcols != 0 || s->affine || s->genref != NIL)
		return false;
	for (int i = 0; i < s->nkeys; i++)
		if (!class_ok(&s->key[i]))
			return false;
	for (int j = 0; j < s->naggs; j++)
		if (!agg_ok(&s->agg[j]))
			return false;
	return sift_agg_spec_batch_fits(s, SIFT_AGG_MAX_COLS);
}

static SiftAggInCol
wide_col(const SiftAggInCol *c)
{
	SiftAggInCol w = *c;

	switch (sift_agg_class(c->typid))
	{
		case SAGG_C_F64:
			w.type = SVEC_F64;
			break;
		case SAGG_C_TEXT:
			w.type = SVEC_STRVIEW;
			break;
		default:
			w.type = c->typid == NUMERICOID ? SVEC_NUM64 : SVEC_I64;
	}
	return w;
}

/* the slot of the column of the input that holds attribute attno, added when it is not one yet */
static int
slot_of(OpenScan *os, const SiftAggInCol *c)
{
	for (int k = 0; k < os->in.ncols; k++)
		if (os->in.col[k].attno == c->attno)
			return k;
	SIFT_INVARIANT(os->in.ncols < SIFT_AGG_MAX_COLS, "the aggregate scan of relation %u reads more columns than a batch holds", os->in.indexoid);
	os->in.col[os->in.ncols] = wide_col(c);
	return os->in.ncols++;
}

static int
col_slot(OpenScan *os, const SiftAggCol *c)
{
	return slot_of(os, &(SiftAggInCol) {.attno = c->attno,.typid = c->typid,.scale = c->scale});
}

static const SiftVec *
bq_col(void *arg, const SiftAggInCol *c)
{
	OpenScan   *os = arg;

	return &os->vec[slot_of(os, c)];
}

/* the slots of the columns the keys and aggregates read, so that the batch quals add theirs after them */
static void
spec_slots(OpenScan *os)
{
	for (int i = 0; i < os->spec->nkeys; i++)
		col_slot(os, &os->spec->key[i]);
	for (int v = 0; v < sift_agg_spec_nvec(os->spec); v++)
		if (sift_agg_vec_col(os->spec, v) != NULL)
			col_slot(os, sift_agg_vec_col(os->spec, v));
}

static SiftAggPipe *
pipe_new(OpenScan *os, SiftAggGroup *group)
{
	const SiftAggSpec *spec = os->spec;
	SiftVecType type[SIFT_AGG_MAX_COLS];
	SiftAggPipe *pipe;

	for (int i = 0; i < os->in.ncols; i++)
		type[i] = os->in.col[i].type;
	pipe = sift_agg_pipe_new(CurrentMemoryContext, spec, group, NULL, os->in.ncols, type);
	for (int i = 0; i < spec->nkeys; i++)
		pipe->key_slot[i] = col_slot(os, &spec->key[i]);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		pipe->arg_slot[v] = sift_agg_vec_col(spec, v) == NULL ? -1 : col_slot(os, sift_agg_vec_col(spec, v));
	return pipe;
}

static void
sel_of(SiftBatchSel *bs, const SiftAggBatch *b)
{
	const int	nw = (b->n + 63) / 64;
	uint16		n = 0;

	memset(bs->mask, 0, sizeof(bs->mask));
	for (int w = 0; w < nw; w++)
	{
		bs->mask[w] = b->mask != NULL ? b->mask[w] : ~UINT64CONST(0);
		if (w == nw - 1 && (b->n & 63) != 0)
			bs->mask[w] &= (UINT64CONST(1) << (b->n & 63)) - 1;
		n += (uint16) sift_pc64(bs->mask[w]);
	}
	bs->n_raw = b->n;
	bs->n_active = n;
	bs->all_active = n == b->n;
	bs->has_sel = false;
}

void
sift_agg_open_scan_run(const SiftAggSpec *spec, SiftAggGroup *group, const SiftStoreOps *ops, EState *estate, Relation heap, Relation index, SiftAggScanStats *stats)
{
	OpenScan   *os = palloc0(sizeof(OpenScan));
	SiftAggBq   *bq = NULL;
	SiftAggPipe *pipe;
	SiftAggSource *src;
	SiftAggBatch b;
	SiftBatchSel bs;

	os->spec = spec;
	if (index != NULL)
		sift_agg_input_init_rel(&os->in, index);
	else
		sift_agg_input_init_table(&os->in, heap);
	sift_agg_input_bind(&os->in, estate);
	spec_slots(os);
	if (spec->vqual != NIL)
	{
		SiftAggInput probe = os->in;

		probe.ncols = 0;
		bq = sift_agg_bq_open(CurrentMemoryContext, spec->vqual, &probe, bq_col, os, spec->exec);
	}
	pipe = pipe_new(os, group);
	for (int i = 0; i < os->in.ncols; i++)
		os->fact[i] = &os->vec[i];
	src = ops->open(estate, &os->in, NULL, false);
	while (src->next(src, &b))
	{
		for (int i = 0; i < os->in.ncols; i++)
			os->vec[i] = b.col[i];
		sel_of(&bs, &b);
		if (bq != NULL)
			sift_agg_bq_filter(bq, &bs);
		stats->batches++;
		stats->rows += bs.n_active;
		sift_agg_pipe_run(pipe, os->fact, &bs);
	}
	src->close(src);
}
