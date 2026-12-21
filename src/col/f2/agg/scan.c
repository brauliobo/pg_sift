/*
 * Scans an index or sift_table in batches of vectors and folds the visible rows into aggregate groups.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "access/xlog.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/ht/ht.h"
#include "agg/engine.h"
#include "agg/group/int.h"
#include "agg/filter/eval.h"
#include "agg/group/fast.h"
#include "agg/fuse/fuse.h"
#include "agg/win/datebin_pg.h"
#include "col/f2/agg/colstat.h"
#include "agg/dictseen.h"
#include "agg/ext.h"
#include "agg/pipe.h"
#include "agg/test_gucs.h"
#include "agg/cube.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/unnest/run.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/vet.h"
#include "agg/qual/bqual.h"
#include "agg/expr/num.h"
#include "agg/expr/str.h"
#include "agg/topn/rows.h"
#include "agg/par/pinrun.h"
#include "agg/par/run.h"
#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/pin_win.h"
#include "col/f2/sink/sink.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scope/route.h"
#include "col/f2/store/scan.h"
#include "col/f2/store/schema.h"
#include "core/f2/manifest/tail.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "col/f2/agg/scan_int.h"

/* The JSON type a row holds when the leaf holds its value: a boolean leaf a boolean, a text leaf a string, any other a number */
static uint8
type_of_leaf_value(const AggScan *s, int leaf)
{
	const SiftColSchema *leaves = sift_f2_store_open(s->host)->schema;
	const SiftColDef *d = &leaves->cols[leaf];

	return d->type == SIFT_COLT_BOOL ? SIFT_COLTAG_BOOLEAN : d->type == SIFT_COLT_TEXT ? SIFT_COLTAG_STRING : SIFT_COLTAG_NUMBER;
}

/* the vector of a column of a leaf: 16 bytes an element for a text, a JSON key or a datum (a uuid key is read as SVEC_UUID), 8 for the others */
static void
col_init(AggScan *s, int leaf, const SiftAggCol *c, bool key, uint8 dcap, bool takes_nan)
{
	AggCol	   *n;

	if (s->ncols >= s->cols_cap)
		elog(ERROR, "sift agg scan column slot overflow: %d >= %d", s->ncols, s->cols_cap);
	n = &s->cols[s->ncols];

	*n = (AggCol) {.leaf = leaf,.attno = c->attno,.scale = c->scale,.json = c->jleaf > 0,.jtype = c->jtype,.jsonb_cast = c->jsonb_cast,.jint = c->jint,.jbase = c->jtype ? type_of_leaf_value(s, leaf) : 0,
		.typid = c->typid,.cls = sift_agg_col_class(c),.nan_ok = takes_nan,.key_only = key,.dict_caps = dcap,.is_table = s->is_table && c->jleaf == 0,.stage = SAGG_STAGE_ARG};
	n->bare = n->is_table && sift_f2_store_open(s->host)->headerless && sift_f2_type_bare_bytes(c->typid);
	/* Allocated lazily on first fill so lane columns and unused columns do not reserve SIFT_VEC_LEN buffers. */
	n->buf = n->vec.data = NULL;
	s->ncols++;
}

/* the leaves after the head of a datum column, which its value is made of */
static void
lane_cols(AggScan *s, int head)
{
	const int	lanes = s->is_table ? 1 : sift_col_def_value_lanes(&s->defs[head]);

	for (int k = 1; k < lanes; k++)
	{
		col_init(s, head + k, &(SiftAggCol) {.attno = s->cols[s->ncols - 1].attno,.typid = INT8OID}, false, AGG_DCAP_BLOCK, false);
		s->cols[s->ncols - 1].lane = true;
	}
}

/* the member the column reads: of a map, the group leaf and the leaf of the keys of the map are decoded with it, as lanes of no vector of their own */
static void
member_cols(AggScan *s, AggCol *n, const SiftAggCol *c)
{
	AggMember   *m = sift_f2_agg_member_new(s, c);

	n->member = m;
	s->members |= m->group >= 0 || (c->typid != FLOAT8OID && s->defs[c->jleaf - 1].store == SIFT_COLS_F8);
	if (m->group < 0 || m->length)
		return;
	col_init(s, m->group, &(SiftAggCol) {.attno = c->attno,.typid = INT8OID}, false, AGG_DCAP_BLOCK, false);
	s->cols[s->ncols - 1].lane = true;
	col_init(s, m->key, &(SiftAggCol) {.attno = c->attno,.typid = TEXTOID}, false, AGG_DCAP_BLOCK, false);
	s->cols[s->ncols - 1].lane = true;
	s->cols[s->ncols - 1].member_key = true;
}

/* a derived column of an expression with no column in it: the scan has nothing to decode for it */
static bool
sourceless(const AggScan *s, const SiftAggCol *c)
{
	return c->derive > 0 && sift_agg_pgexpr_sourceless(s->spec, &s->spec->derive[c->derive - 1]);
}
static AggCol *
col_for(AggScan *s, const int *first, SiftAggCol c, bool key, uint8 dcap, bool takes_nan, int gate)
{
	AggCol	   *n;
	int			leaf;

	if (c.derive > 0)
		c = s->spec->derive[c.derive - 1].src;
	if (sift_agg_vatt_is_json(c.attno))
		c = sift_agg_spec_vatt_col(s->spec, c.attno, c.typid, c.scale);
	leaf = c.attno == SIFT_AGG_SCORE_ATTNO ? -1 : c.jleaf > 0 ? c.jleaf - 1 : first[c.attno];

	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf == leaf && !s->cols[i].lane && s->cols[i].jmember == c.jmember && s->cols[i].jtype == c.jtype && s->cols[i].jsonb_cast == c.jsonb_cast && s->cols[i].jint == c.jint &&
			s->cols[i].cls == sift_agg_col_class(&c))
		{
			s->cols[i].key_only &= key;
			s->cols[i].dict_caps |= dcap;
			s->cols[i].nan_ok &= takes_nan || s->cols[i].cls == SAGG_C_DATUM;
			return col_gate(&s->cols[i], gate);
		}
	col_init(s, leaf, &c, key, dcap, takes_nan);
	n = col_gate(&s->cols[s->ncols - 1], gate);
	n->jmember = c.jmember;
	if (c.jmember > 0)
		member_cols(s, n, &c);
	else if (n->cls == SAGG_C_DATUM)
	{
		n->nan_ok = true;
		n->def = &s->defs[leaf];
		get_typlenbyval(c.typid, &n->typlen, &n->typbyval);
		lane_cols(s, leaf);
	}
	return n;
}

/* a column of the relation the scan reads: not one a dimension of a star join gives, nor the element of an unnested array */
static bool
reads_fact(const SiftAggCol *c)
{
	return c->src != SAGG_SRC_DIM && c->src != SAGG_SRC_ELEM;
}

/* the slot of a column of the pipe: what the scan derived from columns, a payload column of a dimension, or the column of the fact side that col_for finds */
static int
sift_f2_agg_slot_of(AggScan *s, const int *first, const SiftAggCol *c, bool takes_nan)
{
	if (c->derive > 0)
		return s->ncols + c->derive - 1;
	return c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(s->pipe, c->dim, c->slot) : (int) (col_for(s, first, *c, false, AGG_DCAP_BLOCK, takes_nan, 0) - s->cols);
}

/* Dictionary-domain capability of argvec slot v: exact distinct, FILTER columns, and COUNT(col) accept SVEC_DICT32 */
static uint8
vec_dict_cap(const SiftAggSpec *spec, int v)
{
	if (spec->ext != NULL)
		return AGG_DCAP_BLOCK;
	if (v >= sift_agg_spec_fvec(spec))
		return AGG_DCAP_FILTER;
	if (v < spec->naggs)
	{
		if (spec->agg[v].kind == SAGG_COUNT_DISTINCT)
			return AGG_DCAP_DIST;
		if (spec->agg[v].kind == SAGG_COUNT)
			return AGG_DCAP_COUNT;
		return AGG_DCAP_BLOCK;
	}
	if (v < 2 * spec->naggs)
		return AGG_DCAP_BLOCK;
	return AGG_DCAP_DIST;
}

static SiftVec no_vec;

static void
setup_pipe(AggScan *s, const int *first, SiftAggStarRun *star)
{
	const SiftAggSpec *spec = s->spec;
	const SiftAggExt *x = spec->ext;
	const int	nbin = s->ncols + s->nderived;
	const int	nfact = nbin + s->nbins + (s->rows != NULL);
	SiftVecType *type = palloc(nfact * sizeof(SiftVecType));

	for (int i = 0; i < s->ncols; i++)
		type[i] = s->cols[i].vec.type;
	for (int k = 0; k < s->nderived; k++)
		type[s->ncols + k] = sift_agg_derive_vec_type(spec, s->derived[k].d);
	for (int b = 0; b < s->nbins; b++)
		type[nbin + b] = SVEC_I64;
	if (s->rows != NULL)
	{
		type[nfact - 1] = SVEC_I64;
		s->tidvec.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	s->pipe = sift_agg_pipe_new(CurrentMemoryContext, spec, s->group, s->rows, nfact, type);
	sift_agg_pipe_take_emit(s->pipe, &s->emit, &s->emit_arg);
	sift_agg_star_attach(star, s->pipe);
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k))
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

			s->pipe->fslot[d][k] = sift_f2_agg_slot_of(s, first, &key, false);
			}
	for (int i = 0; i < x->nrcol; i++)
		s->pipe->rslot[i] = sift_f2_agg_slot_of(s, first, &x->rcol[i], false);
	for (int i = 0; i < spec->nkeys; i++)
		s->pipe->key_slot[i] = sift_f2_agg_slot_of(s, first, &spec->key[i], sift_agg_key_takes_nan(spec, i));
	for (int b = 0; b < s->nbins; b++)
		s->pipe->key_slot[s->bins[b].key] = nbin + b;
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		s->pipe->arg_slot[v] = sift_agg_vec_col(spec, v) == NULL ? -1 : sift_f2_agg_slot_of(s, first, sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v));
	s->fact = palloc(nfact * sizeof(SiftVec *));
	for (int i = 0; i < s->ncols; i++)
		s->fact[i] = s->cols[i].lane ? &no_vec : &s->cols[i].vec;
	for (int k = 0; k < s->nderived; k++)
		s->fact[s->ncols + k] = &s->derived[k].out.vec;
	for (int b = 0; b < s->nbins; b++)
		s->fact[nbin + b] = &s->bins[b].vec;
	if (s->rows != NULL)
		s->fact[nfact - 1] = &s->tidvec;
}

/* the heap addresses of the n rows of the batch, as the slot of the pipe that the pairs of a join carry to the heap of the best rows */
static void
fill_tids(AggScan *s, const uint64 *tid, int n)
{
	memcpy(s->tidvec.data, tid, n * sizeof(uint64));
	s->tidvec.len = (uint16) n;
	s->tidvec.all_valid = s->tidvec.dense = true;
	s->tidvec.type = SVEC_I64;
}

/* The keys and arguments the spec computes from columns: their sources are read as values, their vectors replace the ones of the columns */
static void
setup_derived(AggScan *s, const int *first)
{
	const SiftAggSpec *spec = s->spec;

	s->derived = palloc0(Max(spec->nderive, 1) * sizeof(SiftAggDerived));
	for (int k = 0; k < spec->nderive; k++)
	{
		SiftAggDerived  *dv = &s->derived[s->nderived++];

		dv->d = &spec->derive[k];
		for (int j = 0; j < k && dv->prefix == NULL; j++)
			if (sift_vn_prefix_of(&spec->derive[j], dv->d))
				dv->prefix = &s->derived[j];
		if (!sift_agg_pgexpr_sourceless(spec, dv->d))
			dv->src = &col_for(s, first, dv->d->src, false,
							   dv->d->kind == SVD_PG_EXPR && spec->ext == NULL ? AGG_DCAP_FILTER : AGG_DCAP_BLOCK,
							   dv->d->kind == SVD_PG_EXPR || sift_vn_carries_nan(dv->d), 0)->vec;
		for (int i = 0; i < dv->d->ncond; i++)
			dv->cond[i] = &col_for(s, first, dv->d->cond[i], false, AGG_DCAP_BLOCK, sift_vn_carries_nan(dv->d), 0)->vec;
		sift_vx_out_init_sized(&dv->out, CurrentMemoryContext, dv->d->kind == SVD_NUM_EXPR ? sizeof(SiftI256) : sizeof(SiftStrView));
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].derive > 0)
			s->keyvec[i] = &s->derived[spec->key[i].derive - 1].out.vec;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.derive > 0)
			s->argvec[j] = &s->derived[spec->agg[j].arg.derive - 1].out.vec;
}

typedef struct BqCols
{
	AggScan	   *s;
	const int  *first;
	uint8		stage;
} BqCols;

static const SiftVec *
input_col(void *arg, const SiftAggInCol *c, uint8 dcap, bool takes_nan)
{
	const BqCols *b = arg;
	AggCol	   *col = col_for(b->s, b->first, (SiftAggCol) {.attno = c->attno,.typid = c->typid,.scale = c->scale}, false, dcap, takes_nan, 0);

	if (b->stage < col->stage)
		col->stage = b->stage;
	return &col->vec;
}
static const SiftVec *
bq_col(void *arg, const SiftAggInCol *c)
{
	const BqCols *b = arg;

	return input_col(arg, c, b->s->spec->ext == NULL ? AGG_DCAP_FILTER : AGG_DCAP_BLOCK, false);
}

/* the inputs of an expression PostgreSQL evaluates: a NaN is the value it is for PostgreSQL (sift_agg_vec_datum) */
static const SiftVec *
pg_col(void *arg, const SiftAggInCol *c)
{
	const BqCols *b = arg;

	return input_col(arg, c, b->s->spec->ext == NULL ? AGG_DCAP_FILTER : AGG_DCAP_BLOCK, true);
}

/* the quals no scan key says: their input is the relation's, their columns are decoded with the others */
static void
setup_bq(AggScan *s, const int *first)
{
	BqCols		cols = {s, first, SAGG_STAGE_WHERE};
	SiftAggInput in;

	if (s->spec->vqual == NIL)
		return;
	if (s->is_table)
		sift_agg_input_init_table(&in, s->host);
	else
		sift_agg_input_init_rel(&in, s->host);
	s->bq = sift_agg_bq_open(CurrentMemoryContext, s->spec->vqual, &in, bq_col, &cols, s->spec->exec, s->spec->vqual_ordered);
	cols.stage = SAGG_STAGE_UNCAST_WHERE;
	s->bq_uncast = sift_agg_bq_open_uncast(CurrentMemoryContext, s->spec->vqual, &in, bq_col, &cols, s->spec->exec, s->spec->vqual_ordered);
}

static void
setup_spec(AggScan *s, const int *first)
{
	const SiftAggSpec *spec = s->spec;
	const SiftAggExt *x = spec->ext;
	const int	nvec = sift_agg_spec_nvec(spec);

	for (int i = 0; i < spec->nkeys; i++)
		if (reads_fact(&spec->key[i]) && !sourceless(s, &spec->key[i]))
		{
			const bool	k_ok = x == NULL && (!spec->rows || sift_agg_rows_code_key(spec, i));

			s->keyvec[i] = &col_for(s, first, spec->key[i], k_ok, k_ok ? AGG_DCAP_GROUP : AGG_DCAP_BLOCK,
									sift_agg_key_takes_nan(spec, i), 0)->vec;
		}
	for (int v = 0; v < nvec; v++)
		if (sift_agg_vec_col(spec, v) != NULL && reads_fact(sift_agg_vec_col(spec, v)) && !sourceless(s, sift_agg_vec_col(spec, v)))
		{
			const int	gate = v >= sift_agg_spec_fvec(spec) ? -1 : sift_agg_vec_fclause(spec, v);

			s->argvec[v] = &col_for(s, first, *sift_agg_vec_col(spec, v), false, vec_dict_cap(spec, v), sift_agg_vec_takes_nan(spec, v), gate)->vec;
		}
	for (int d = 0; x != NULL && d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);
				AggCol	   *c = col_for(s, first, key, false, AGG_DCAP_BLOCK, key.scale == SIFT_AGG_SCALE_DATUM, 0);

				c->stage = Min(c->stage, SAGG_STAGE_JOIN);
			}
	for (int i = 0; x != NULL && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0)
		{
			AggCol	   *c = col_for(s, first, x->rcol[i], false, AGG_DCAP_BLOCK, true, 0);

			c->stage = Min(c->stage, SAGG_STAGE_JOIN);
		}
	setup_derived(s, first);
	for (int i = 0; i < spec->nfcols; i++)
		if (spec->fcol[i].derive > 0)
			s->argvec[sift_agg_spec_fvec(spec) + i] = &s->derived[spec->fcol[i].derive - 1].out.vec;
	setup_bq(s, first);
	for (int k = 0; k < s->nderived; k++)
		if (s->derived[k].d->kind == SVD_PG_EXPR)
			s->derived[k].pg = sift_agg_pgexpr_bind(CurrentMemoryContext, spec, s->derived[k].d, pg_col, &(BqCols) {s, first, SAGG_STAGE_ARG}, s->derived[k].pgin);
	s->bins = palloc0(Max(spec->nbins, 1) * sizeof(AggBin));
	for (int b = 0; b < spec->nbins; b++)
	{
		AggBin	   *bn = &s->bins[s->nbins++];

		bn->key = spec->bin[b].key;
		bn->bin = sift_agg_datebin(&spec->bin[b]);
		bn->src = s->keyvec[bn->key];
		bn->out = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		bn->nulls = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		s->keyvec[bn->key] = &bn->vec;
	}
}

static int
col_slots(const AggScan *s, const int *first, const SiftAggCol *c)
{
	if (!reads_fact(c) || sourceless(s, c))
		return 0;
	if (c->jmember > 0)
		return 3;
	if (s->is_table || c->jleaf > 0)
		return 1;
	if (c->attno > 0 && first[c->attno] >= 0)
		return sift_col_def_value_lanes(&s->defs[first[c->attno]]);
	return 1;
}

static int
planned_col_slots(const AggScan *s, const int *first)
{
	const SiftAggSpec *spec = s->spec;
	const SiftAggExt *x = spec->ext;
	const int	nvec = sift_agg_spec_nvec(spec);
	int			n = 0;

	for (int i = 0; i < spec->nkeys; i++)
		n += col_slots(s, first, &spec->key[i]);
	for (int v = 0; v < nvec; v++)
		if (sift_agg_vec_col(spec, v) != NULL)
			n += col_slots(s, first, sift_agg_vec_col(spec, v));
	if (spec->scope_weights != NULL)
		n += col_slots(s, first, &spec->scope_weights->col);
	for (int k = 0; k < spec->nderive; k++)
	{
		if (!sift_agg_pgexpr_sourceless(spec, &spec->derive[k]))
			n += col_slots(s, first, &spec->derive[k].src);
		for (int i = 0; i < spec->derive[k].ncond; i++)
			n += col_slots(s, first, &spec->derive[k].cond[i]);
	}
	n += sift_agg_spec_pg_inputs(spec) * SIFT_COL_MAX_LANES;
	for (int d = 0; x != NULL && d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

				n += col_slots(s, first, &key);
			}
	for (int i = 0; x != NULL && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0)
			n += col_slots(s, first, &x->rcol[i]);
	if (spec->vqual != NIL)
		n += SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES;
	return Max(n, 1);
}

void
sift_f2_agg_scan_setup(AggScan *s, const SiftColDef *defs, const int *first, SiftAggStarRun *star)
{
	const SiftAggSpec *spec = s->spec;
	const SiftAggExt *x = spec->ext;
	const int	nvec = sift_agg_spec_nvec(spec);
	MemoryContext old;

	s->cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift agg scan");
	old = MemoryContextSwitchTo(s->cx);
	s->defs = defs; s->star = star; s->grans0 = s->stats != NULL ? s->stats->grans : 0;
	s->first = first;
	s->cols_cap = planned_col_slots(s, first);
	s->cols = palloc0(s->cols_cap * sizeof(AggCol));
	s->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	s->argvec = palloc0(Max(nvec, 1) * sizeof(SiftVec *));
	setup_spec(s, first);
	if (spec->scope_weights != NULL)
		s->scope_member = &col_for(s, first, spec->scope_weights->col, false, AGG_DCAP_BLOCK, false, 0)->vec;
	for (int i = 0; i < s->ncols; i++)
		if ((s->cols[i].json || s->cols[i].cls == SAGG_C_DATUM) && s->batch_cx == NULL)
			/* MEM[MEM-AGG-05]: SiftAggScan batch_cx (the json exceptions of a batch, made only when a column reads a JSON key; was made for every scan) */
			s->batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg json exceptions");
	sift_f2_agg_cols_setup(s);
	if (sift_agg_ext_piped(x))
		setup_pipe(s, first, star);
	sift_f2_agg_filter_proof_setup(s);
	MemoryContextSwitchTo(old);
}

void
sift_f2_agg_scan_end(AggScan *s)
{
	sift_f2_agg_member_end(s);
	MemoryContextDelete(s->cx);
}

void
sift_f2_agg_derive_columns(AggScan *s)
{
	SiftAggGroup *g = s->pipe != NULL ? NULL : s->emit == NULL ? s->group : s->into;

	sift_agg_derive_batch(g, s->derived, s->nderived, &s->bs, s->argvec);
	if (s->spec->affine)
		sift_vx_affine_check(s->spec, s->keyvec[0], &s->bs);
}

/* The keys that are date_bin() of a column, for the rows of bs: the error of PostgreSQL for a row that overflows, raised only for a row the scan keeps */
void
sift_f2_agg_bin_keys(AggScan *s, const SiftBatchSel *bs)
{
	for (int i = 0; i < s->nbins; i++)
	{
		AggBin	   *b = &s->bins[i];
		uint32		err_row;

		if (bs->n_active > 0)
			sift_datebin_raise(sift_datebin_batch(&b->bin, bs, b->src, b->out, &err_row));
		b->vec = *b->src;
		b->vec.data = b->out;
		b->vec.valid = bs->n_active > 0 ? b->vec.valid : b->nulls;
		b->vec.all_valid &= bs->n_active > 0;
	}
}

uint16
sift_f2_agg_vet_slice(AggScan *s, const SiftPartDesc *part, const uint64 *live, const uint64 *tid, SiftVetWhy why, int off, int n)
{
	SiftBatchSel *bs = &s->bs;
	const int	words = (n + 63) / 64;

	sift_agg_vis_part(&s->vis, part);

	memset(bs->mask, 0, sizeof(bs->mask));
	memcpy(bs->mask, live + off / 64, words * sizeof(uint64));
	if (n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
	if (s->spec->tid_range && sift_agg_tid_mask(&s->vet, s->spec->tid_lo, s->spec->tid_hi, tid, off, n, bs) == 0)
		return 0;
	return sift_agg_vet_mask(&s->vet, tid, off, why, n, bs);
}

bool
sift_f2_agg_batch_visible(const AggScan *s, const SiftF2Batch *b)
{
	return s->vet.heap == NULL || s->all_visible || (b->part != NULL && b->part == s->visible_part);
}

/* No scope member, scope route, row mask or ctid range of the statement leaves a row of a part out (the scan says the rest, sift_f2_scan_whole_parts): the part shortcuts may answer it */
static bool
part_whole(const AggScan *s)
{
	return s->scope_member == NULL && s->router == NULL && s->spec->cpu_rows == NULL && !s->spec->tid_range;
}

/* The ways past the rows of the scan a statement may take, by what else reads its rows (AggScan.shortcuts) */
enum
{
	SC_STAT = 1 << 0,			/* the totals of the parts read whole answer an ungrouped aggregate (AggColStat) */
	SC_CUBES = 1 << 1,			/* the statement has the shape the cubes of the granules answer: a scan without them counts a miss */
	SC_PREAGG = 1 << 2,			/* ... and every row of the scan is one of the statement's */
	SC_PAR = 1 << 3,			/* the compute threads of the backend fold the granules */
	SC_PIN = 1 << 4,			/* the same for a pinned run of a grouped statement */
	SC_DICT = 1 << 5			/* a COUNT(DISTINCT) of text columns is the strings of the dictionaries of a part read whole */
};

#define SC_DICT_COLS	(SIFT_AGG_MAX_KEYS + 16)

/* No row of the part needs a look at the heap: its inserts settled before the snapshot, or the visibility map has every page of its rows all-visible */
static bool
part_visible(AggScan *s, const SiftPartDesc *d)
{
	return sift_agg_vis_part_visible(&s->vis, &s->vet, d);
}

static bool
part_offer(void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded)
{
	AggScan	   *s = arg;

	*tids_unneeded = false;
	sift_agg_test_wait();
	s->visible_part = part_visible(s, d) ? d : NULL;
	if (s->spec->tid_range || s->spec->cpu_rows != NULL)
		return false;
	countable &= part_whole(s);
	if (countable && sift_agg_preagg_try_part(s->preagg, d, sift_col_rel(s->host)->schema, s->visible_part != NULL))
		return true;
	if (s->visible_part == NULL)
		return false;
	if (countable && s->count_only)
	{
		sift_agg_group_add_rows(s->group, d->nrows);
		s->stats->rows += d->nrows;
		return true;
	}
	if (s->stat != NULL && sift_agg_colstat_offer(s->stat, d, countable))
	{
		s->stats->rows += d->nrows;
		return true;
	}
	*tids_unneeded = s->rows == NULL && !s->members;
	return false;
}

static bool
zone_offer(void *arg, const SiftPartDesc *d, const SiftF2PartZone *zone)
{
	AggScan	   *s = arg;
	SiftBatchSel *bs = &s->bs;

	if (!s->minmax_only || s->visible_part != d || !part_whole(s))
		return false;
	for (int i = 0; i < s->ncols; i++)
	{
		SiftVec    *v = &s->cols[i].vec;

		v->data = sift_f2_agg_col_buf(s, &s->cols[i]);
		((int64 *) v->data)[0] = zone[i].min;
		((int64 *) v->data)[1] = zone[i].max;
		v->type = SVEC_I64;
		v->valid = NULL;
		v->nan = NULL;
		v->all_valid = true;
		v->len = 2;
		v->dense = true;
		v->sel = NULL;
	}
	memset(bs->mask, 0, sizeof(bs->mask));
	bs->mask[0] = 3;
	bs->n_raw = 2;
	bs->n_active = 2;
	bs->all_active = true;
	bs->has_sel = false;
	sift_agg_group_update(s->group, bs, s->keyvec, s->argvec);
	s->stats->rows += d->nrows;
	return true;
}

/* The columns of the n rows from off of a batch that vet_slice kept, folded into the groups, the pipe or the caller's emit */
void
sift_f2_agg_fold_slice(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n)
{
	if (!sift_f2_agg_fold_prepare(s, views, score, tid, part_gen, off, n))
		return;
	sift_f2_agg_refuse_nans(s);
	sift_f2_agg_derive_columns(s);
	sift_f2_agg_bin_keys(s, &s->bs);
	s->stats->rows += s->bs.n_active;
	if (OidIsValid(s->spec->derived_preagg) && part_gen == 0)
		s->stats->coverage.inserts += s->bs.n_active;
	if (s->emit != NULL && s->scope_member != NULL)
		sift_agg_scope_emit(s->spec->scope_weights, s->scope_member, &s->bs, s->keyvec, s->argvec, s->emit, s->emit_arg);
	else if (s->emit != NULL)
		s->emit(s->emit_arg, &s->bs, s->keyvec, s->argvec);
	else if (s->pipe != NULL)
	{
		if (s->rows != NULL)
			fill_tids(s, tid + off, n);
		sift_agg_pipe_run(s->pipe, s->fact, &s->bs);
	}
	else
	{
		AggSliceFill slice = {.s = s,.views = views,.score = score,.tid = tid,.part_gen = part_gen,.off = off,.n = n,.cx = CurrentMemoryContext};

		if (s->rows != NULL)
			sift_agg_rows_update(s->rows, &s->bs, s->keyvec, tid + off);
		if (s->batch_filter_all_true != 0 && s->group != NULL)
			sift_agg_group_set_row_prepare(s->group, sift_f2_agg_fill_elided_slice, &slice);
		if (s->scope_member != NULL)
			sift_agg_scope_fold(s->spec->scope_weights, s->scope_member, s->group, &s->bs, s->keyvec, s->argvec);
		else if (s->group != NULL)
			sift_agg_group_update(s->group, &s->bs, s->keyvec, s->argvec);
		if (s->batch_filter_all_true != 0 && s->group != NULL)
			sift_agg_group_set_row_prepare(s->group, NULL, NULL);
	}
}

void
sift_f2_agg_sink(void *arg, const SiftF2Batch *b)
{
	AggScan	   *s = arg;
	const bool	visible = sift_f2_agg_batch_visible(s, b);
	const uint64 noted = s->stat != NULL && visible ? sift_agg_colstat_note(s->stat, b) : UINT64_MAX;

	if (noted != UINT64_MAX)
	{
		s->stats->batches += (b->n + SIFT_VEC_LEN - 1) / SIFT_VEC_LEN;
		s->stats->rows += noted;
		return;
	}
	sift_f2_agg_batch_begin(s, b);
	if (s->group != NULL && s->pipe == NULL && s->emit == NULL)
		sift_agg_group_set_filter_all_true(s->group, s->batch_filter_all_true);
	for (int off = 0; off < b->n; off += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, b->n - off);

		s->stats->batches++;
		if (sift_f2_agg_vet_slice(s, b->part, b->live, b->tid, sift_agg_vet_why(visible, b->part != NULL), off, n) == 0)
			continue;
		sift_f2_agg_fold_slice(s, b->views, b->scores, b->tid, b->part != NULL ? b->part->part_gen : 0, off, n);
	}
	if (s->group != NULL && s->pipe == NULL && s->emit == NULL)
		sift_agg_group_set_filter_all_true(s->group, 0);
	s->batch_filter_all_true = 0;
	s->cur_batch = NULL;
}

void
sift_f2_agg_flush_grans(AggScan *s)
{
	s->stats->grans += s->grans.scanned; s->stats->grans_pruned_zone += s->grans.pruned_zone;
	s->stats->grans_pruned_bloom += s->grans.pruned_bloom; s->stats->grans_pruned_skip += s->grans.pruned_skip;
	s->stats->grans_pruned_dict += s->grans.pruned_dict; s->stats->grans_pruned_search += s->grans.pruned_search;
	s->stats->grans_pruned_tid += s->grans.pruned_tid; s->stats->grans_pruned_router += s->grans.pruned_router;
	s->stats->l0_slabs_read += s->grans.l0_slabs_read; s->stats->bytes_compressed += s->grans.bytes_compressed;
	s->stats->bytes_decoded += s->grans.bytes_decoded; s->stats->bridge_rows += s->grans.bridge_rows;
	s->stats->point_rows += s->grans.point_rows; s->stats->aio_batches += s->grans.aio_batches;
	s->stats->aio_blocks += s->grans.aio_blocks; s->stats->dirty_rows += s->grans.dirty_rows;
	for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++) { s->stats->cache.hits[i] += s->grans.cache.hits[i]; s->stats->cache.misses[i] += s->grans.cache.misses[i]; }
	s->grans = (SiftF2GranCounts) {0};
}

int *
sift_f2_agg_scan_leaves(const AggScan *s, int *nleaves)
{
	int		   *leaves = palloc(Max(s->ncols, 1) * sizeof(int));
	int			n = 0;

	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf >= 0)
			leaves[n++] = s->cols[i].leaf;
	*nleaves = n;
	return leaves;
}

/* A part of a statement that is nothing but the COUNT(DISTINCT) of columns of text, and that the scan would read whole: the strings of its dictionaries are the strings of its rows, and no row is read */
static bool
part_dict_offer(void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts)
{
	AggScan	   *s = arg;
	SiftDictSrc src[SC_DICT_COLS];

	if (s->visible_part == NULL || !(s->shortcuts & SC_DICT) || s->visible_part->part_gen != d->part_gen)
		return false;
	for (int i = 0; i < s->ncols; i++)
	{
		if (!(col_dict_ok(&s->cols[i]) && (s->cols[i].dict_caps & AGG_DCAP_DIST)) || dicts[i].off == NULL)
			return false;
		src[i] = (SiftDictSrc) {.gen = sift_agg_dict_gen(s->host, d->part_gen),.n = dicts[i].n,.off = dicts[i].off,.bytes = dicts[i].bytes};
		if (!group_dist_dict_fits(&src[i]))
			return false;
	}
	for (int i = 0; i < s->ncols; i++)
		group_dist_dict_part(s->group, s->cols[i].attno, &src[i]);
	s->stats->rows += d->nrows;
	return true;
}

int
sift_f2_agg_rows_bound_leaf(const AggScan *s)
{
	const SiftVec *key;

	if (s->rows == NULL || s->group != NULL || sift_agg_rows_bound(s->rows) == NULL)
		return -1;
	key = s->keyvec[s->spec->topk_item[0].pos];
	for (int i = 0; i < s->ncols; i++)
		if (&s->cols[i].vec == key && s->cols[i].leaf >= 0 && s->defs[s->cols[i].leaf].store == SIFT_COLS_INT)
			return i;
	return -1;
}

/* Whether the rows of a part reach the threads as the scan reaches its own consumer: the part is all-visible, so that no row of it needs a look at the heap */
static bool
par_part_ok(void *arg, const SiftPartDesc *d)
{
	const AggScan *s = arg;

	return s->visible_part != NULL && s->visible_part->part_gen == d->part_gen;
}

/* The statements the threads of agg/par/pinrun.h take, with the columns of the scan's batch as they decode them */
static struct SiftAggPinRun *
pin_begin(AggScan *s, Relation index, Snapshot snap)
{
	SiftAggPinCol *cols = palloc(Max(s->ncols, 1) * sizeof(SiftAggPinCol));

	for (int i = 0; i < s->ncols; i++)
		cols[i] = (SiftAggPinCol) {.leaf = s->cols[i].leaf,.plain_int = (s->cols[i].cls == SAGG_C_I32 || s->cols[i].cls == SAGG_C_I64) && s->cols[i].scale == 0 && !s->cols[i].json &&
			s->cols[i].attno > 0 && s->cols[i].typid != NUMERICOID};
	return sift_agg_pin_begin(s->spec, s->group, s->stats, sift_col_rel(index)->first, index, snap, par_part_ok, s, s->pipe, cols, s->ncols);
}

void
sift_f2_agg_configure_scan(AggScan *s, IndexScanDesc scan, Relation index, const SiftColPrune *zones, int nzones,
						   bool *dict_leaves, bool (*part_sink) (void *, const SiftPartDesc *, bool, bool *))
{
	sift_f2_scan_set_scope_router(scan, s->router);
	if (part_sink != NULL)
		sift_f2_scan_set_part_sink(scan, part_sink);
	else
	{
		sift_f2_scan_set_part_sink(scan, part_offer);
		sift_f2_scan_set_part_dict_sink(scan, part_dict_offer);
		sift_f2_scan_set_zone_sink(scan, zone_offer);
	}
	sift_f2_scan_set_dict_leaves(scan, dict_leaves != NULL ? dict_leaves : sift_f2_agg_dict_leaves(s));
	sift_f2_scan_set_deferred(scan, s->stat == NULL);
	sift_f2_scan_count_granules(scan, &s->grans);
	sift_f2_scan_set_zones(scan, zones, nzones);
	sift_f2_agg_scan_set_ext(scan, s->spec, index);
}

static void
scan_pass(AggScan *s, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip, const SiftTidBridge *bridge,
		  const SiftPlanSnapshot *plan, IndexScanDesc preopened)
{
	IndexScanDesc scan = preopened != NULL ? preopened : sift_index_beginscan(heap, index, snap, nkeys);
	int			nzones,
				nleaves;
	const SiftColPrune *zones = sift_f2_agg_zone_tests(s->spec, index, s->star, &nzones, s->stats);
	const int  *leaves = sift_f2_agg_scan_leaves(s, &nleaves);
	SiftPinWin *window = s->par == NULL && s->pin == NULL && s->group != NULL && s->rows == NULL && s->pipe == NULL &&
		s->emit == NULL && s->gate == NULL && bridge == NULL ? sift_pin_win_json(index, snap, leaves, nleaves, s->defs, par_part_ok, s) : NULL;
	index_rescan(scan, keys, nkeys, NULL, 0);
	if (plan != NULL)
		sift_f2_scan_set_plan(scan, plan);
	else if (OidIsValid(s->spec->derived_preagg) && bridge == NULL && s->star == NULL && part_whole(s))
		sift_f2_scan_set_plan(scan, sift_agg_preagg_index_cover(s->preagg, heap, index, snap, keys, nkeys, &skip, &nskip));
	sift_f2_scan_skip_parts(scan, skip, nskip);
	sift_f2_scan_set_row_mask(scan, s->spec->cpu_rows);
	sift_f2_scan_set_bridge(scan, bridge, NULL, NULL);
	if (s->spec->tid_range)
		sift_f2_scan_set_tid_range(scan, s->spec->tid_lo, s->spec->tid_hi);
	sift_f2_agg_scan_set_rows_bound(s, scan);
	if (s->preagg != NULL)
		sift_f2_scan_set_gran_sink(scan, sift_agg_preagg_try_granule, s->preagg);
	sift_f2_scan_set_pin_win(scan, s->par != NULL ? sift_agg_par_window(s->par) : s->pin != NULL ? sift_agg_pinrun_window(s->pin) : window);
	sift_f2_agg_configure_scan(s, scan, index, zones, nzones, NULL, NULL);
	sift_f2_scan_sink(scan, sift_f2_agg_sink, s, leaves, nleaves);
	if (window != NULL)
		sift_pin_win_drain(window, &s->stats->window_granules, &s->stats->window_parts, &s->stats->window_batches);
	sift_f2_agg_flush_grans(s);
	if (s->par != NULL)
		sift_agg_par_end(s->par);
	if (s->pin != NULL)
		sift_agg_pinrun_end(s->pin);
	s->par = NULL;
	s->pin = NULL;
	index_endscan(scan);
}

static uint32
agg_scan_shortcuts(const AggScan *s, int nkeys, bool chunked)
{
	const bool	direct = s->emit == NULL && s->gate == NULL && s->scope_member == NULL;
	const bool	cube_direct = s->emit == NULL && s->gate == NULL;
	const bool	solo = direct && !chunked && !s->spec->tid_range && s->spec->cpu_rows == NULL;
	const bool	plain = s->emit == NULL && s->pipe == NULL && s->rows == NULL;
	const bool	star_preagg = s->emit == NULL && s->rows == NULL && s->spec->ext != NULL && sift_agg_preagg_star_ok(s->spec);
	uint32		sc = 0;

	sc |= plain && nkeys == 0 && part_whole(s) ? SC_STAT : 0;
	sc |= cube_direct && (plain || star_preagg) && !chunked && s->group != NULL ? SC_CUBES : 0;
	sc |= (sc & SC_CUBES) && !s->spec->tid_range ? SC_PREAGG : 0;
	sc |= solo && s->pipe == NULL && (s->group != NULL) != (s->rows != NULL) ? SC_PAR : 0;
	sc |= solo && s->rows == NULL && s->group != NULL && s->bq == NULL ? SC_PIN : 0;
	sc |= plain && part_whole(s) && s->gate == NULL && s->group != NULL && s->nbins == 0 && s->nderived == 0 && s->ncols <= SC_DICT_COLS && group_dist_dict_only(s->group) ? SC_DICT : 0;
	return sc;
}

static void
scan_run(AggScan *s, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip, SiftAggStarRun *star, SiftAggChunkFn next_chunk,
		 void *chunk_arg)
{
	const SiftTidBridge *bridge = NULL;
	SiftAggSpec unit_spec;
	bool		reads;

	if (s->spec->scope_weights != NULL && sift_f2_agg_unit_weights(s->spec->scope_weights) &&
		sift_f2_agg_has_key(keys, nkeys, s->spec->scope_weights->col.attno))
	{
		unit_spec = *s->spec;
		unit_spec.scope_weights = NULL;
		s->spec = &unit_spec;
	}
	s->count_only = s->spec->scope_weights == NULL && s->rows == NULL && s->spec->ext == NULL && s->spec->vqual == NIL && sift_agg_spec_count_only(s->spec);
	s->host = index;
	sift_f2_agg_scan_setup(s, sift_col_rel(index)->schema->cols, sift_col_rel(index)->first, star);
	s->minmax_only = s->scope_member == NULL && s->rows == NULL && s->pipe == NULL && sift_agg_spec_minmax_only(s->spec);
	s->shortcuts = agg_scan_shortcuts(s, nkeys, next_chunk != NULL);
	reads = s->pipe == NULL || !sift_agg_star_joins_none(star);
	const SiftPlanSnapshot *prefetched_plan = NULL;
	IndexScanDesc preopened = NULL;

	sift_agg_vet_begin(&s->vet, heap, snap, s->stats);
	s->rows_rel = heap; s->rows_snap = snap;
	sift_agg_vis_init(&s->vis, CurrentMemoryContext);
	if (reads && next_chunk == NULL && nkeys == 0 && !OidIsValid(s->spec->derived_preagg))
	{
		if (!RecoveryInProgress() && sift_stage_has_pending(index))
			sift_stage_flush(index);
		sift_meta_plan_cache_begin();
		PG_TRY();
		{
			prefetched_plan = sift_plan_hydrated_get(index, CurrentMemoryContext);
			sift_agg_vis_fence(&s->vis, index, snap, sift_agg_vis_ask_index_ver(&s->vet, index));
			preopened = sift_index_beginscan(heap, index, snap, nkeys);
		}
		PG_FINALLY();
		{
			sift_meta_plan_cache_end();
		}
		PG_END_TRY();
	}
	else
		sift_agg_vis_fence(&s->vis, index, snap, sift_agg_vis_ask_index_ver(&s->vet, index));
	sift_agg_vet_fence(&s->vet, sift_agg_vis_trusted, &s->vis);
	if (s->router != NULL)
		sift_agg_vis_set_sparse(&s->vis, s->router->mask.kept <= 256 || s->router->mask.kept * 8 <= s->router->mask.n);
	if (s->shortcuts & SC_STAT)
		s->stat = sift_agg_colstat_begin(s->spec, s->group, index, sift_col_rel(index)->first, CurrentMemoryContext);
	if (s->shortcuts & SC_PREAGG)
	{
		s->preagg = sift_agg_preagg_begin(s->spec, s->group, sift_col_rel(index)->first, &s->vet, &s->vis, s->stats);
		if (s->preagg != NULL && star != NULL)
			sift_agg_preagg_set_star(s->preagg, star);
	}
	sift_agg_preagg_attach(s->preagg, heap, index);
	if (next_chunk == NULL)
	{
		if ((s->shortcuts & SC_PAR) && !OidIsValid(s->spec->derived_preagg))
			s->par = sift_agg_par_begin(s->spec, s->group, s->rows, s->stats, sift_col_rel(index)->first, index, snap, par_part_ok, s);
		if ((s->shortcuts & SC_PIN) && s->par == NULL)
			s->pin = pin_begin(s, index, snap);
		if (reads)
			scan_pass(s, heap, index, keys, nkeys, snap, skip, nskip, NULL, prefetched_plan, preopened);
		else if (preopened != NULL)
			index_endscan(preopened);
	}
	while (reads && next_chunk != NULL && next_chunk(chunk_arg, &bridge))
	{
		CHECK_FOR_INTERRUPTS();
		s->stats->chunks++;
		s->stats->bridge_tids += bridge->ntids;
		scan_pass(s, heap, index, keys, nkeys, snap, skip, nskip, bridge, NULL, NULL);
	}
	if (s->pipe != NULL)
		sift_agg_star_scan_end(star, s->pipe);
	if (s->stat != NULL)
		sift_agg_colstat_end(s->stat);
	sift_agg_vis_free(&s->vis);
	sift_agg_vet_end(&s->vet);
	sift_agg_preagg_finish(s->preagg, s->spec, index, (s->shortcuts & SC_CUBES) != 0, s->stats->grans - s->grans0);
	sift_f2_agg_scan_end(s);
}

void
sift_agg_scan_run_ext(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip,
					 const SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggStarRun *star, SiftAggChunkFn next_chunk, void *chunk_arg)
{
	AggScan		s = {.spec = spec,.group = g,.stats = stats,.router = router};

	scan_run(&s, heap, index, keys, nkeys, snap, skip, nskip, star, next_chunk, chunk_arg);
}

SiftAggScan *
sift_agg_scan_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats,
				   SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg)
{
	AggScan	   *s = sift_palloc0_aligned(AggScan, 1);
	const SiftColPrune *zones;
	int			nzones;

	s->spec = spec;
	s->stats = stats;
	s->rows = rows;
	s->emit = emit;
	s->emit_arg = emit_arg;
	if (index == NULL)
	{
		sift_f2_agg_scan_table_morsels(s, heap, quals, snap, star);
		return s;
	}
	s->host = index;
	sift_f2_agg_scan_setup(s, sift_col_rel(index)->schema->cols, sift_col_rel(index)->first, star);
	s->leaves = sift_f2_agg_scan_leaves(s, &s->nleaves);
	sift_agg_vet_begin(&s->vet, heap, snap, stats);
	s->rows_rel = heap;
	s->rows_snap = snap;
	sift_agg_vis_init(&s->vis, CurrentMemoryContext);
	sift_agg_vis_fence(&s->vis, index, snap, sift_agg_vis_ask_index_ver(&s->vet, index));
	sift_agg_vet_fence(&s->vet, sift_agg_vis_trusted, &s->vis);
	s->scan = sift_index_beginscan(heap, index, snap, nkeys);
	index_rescan(s->scan, keys, nkeys, NULL, 0);
	sift_f2_scan_set_dict_leaves(s->scan, sift_f2_agg_dict_leaves(s));
	sift_f2_scan_set_deferred(s->scan, true);
	sift_f2_scan_count_granules(s->scan, &s->grans);
	sift_f2_agg_scan_set_rows_bound(s, s->scan);
	zones = sift_f2_agg_zone_tests(spec, index, star, &nzones, stats);
	sift_f2_scan_set_zones(s->scan, zones, nzones); sift_f2_agg_scan_set_ext(s->scan, spec, index);
	s->preagg = s->emit != NULL && !spec->tid_range && !sift_agg_spec_distinct(spec) ? sift_agg_preagg_begin(spec, NULL, sift_col_rel(index)->first, &s->vet, &s->vis, stats) : NULL;
	if (s->preagg != NULL)
		sift_f2_scan_set_gran_sink(s->scan, sift_agg_preagg_try_granule, s->preagg);
	return s;
}

void
sift_agg_scan_morsel(SiftAggScan *s, SiftAggGroup *into, const SiftParPartHdr *hdr, uint32 first, uint32 n)
{
	const SiftParPartRef *ref = (const SiftParPartRef *) hdr;

	s->into = into;
	if (s->preagg != NULL)
		sift_agg_preagg_set_group(s->preagg, into);
	if (s->scan == NULL)
	{
		sift_f2_store_scan_morsel(s->store_scan, ref, first, n, sift_f2_agg_sink, s);
		sift_f2_agg_flush_grans(s);
		return;
	}
	if (!s->plan_fenced)
		sift_agg_vis_fence(&s->vis, s->host, s->rows_snap, ref->manifest_ver);
	s->plan_fenced = true;
	s->all_visible = (ref->hdr.flags & SIFT_PAR_PART_ALL_VISIBLE) != 0 || (!(ref->hdr.flags & SIFT_PAR_PART_L0_SLAB) && part_visible(s, &ref->desc));
	sift_f2_scan_morsel(s->scan, ref, first, n);
	sift_f2_agg_flush_grans(s);
	s->all_visible = false;
}

void sift_agg_scan_unmatched(SiftAggScan *s) { sift_agg_pipe_finish(s->pipe); }

void
sift_agg_scan_end(SiftAggScan *s)
{
	sift_agg_preagg_finish(s->preagg, s->spec, s->scan != NULL ? s->host : NULL, s->emit != NULL && s->rows == NULL && !sift_agg_spec_distinct(s->spec), s->stats->grans - s->grans0);
	if (s->scan == NULL)
		sift_f2_store_scan_close(s->store_scan);
	else { index_endscan(s->scan); sift_agg_vis_free(&s->vis); sift_agg_vet_end(&s->vet); }
	sift_f2_agg_scan_end(s);
	pfree(s->leaves);
	pfree(s);
}

void
sift_agg_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
				  const SiftStoreQuals *quals, Snapshot snap, const SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep)
{
	AggScan		s = {.spec = spec,.rows = rows,.group = totals,.stats = stats,.router = router};

	if (spec->ext != NULL && spec->ext->unnest)
	{ sift_agg_unnest_scan_rows(spec, rows, totals, star, heap, index, keys, nkeys, snap, router, stats); return; }
	if (index == NULL)
		sift_f2_agg_scan_table_run(&s, heap, quals, snap, NULL, 0, star, next_chunk, chunk_arg);
	else
		scan_run(&s, heap, index, keys, nkeys, snap, NULL, 0, star, next_chunk, chunk_arg);
}
