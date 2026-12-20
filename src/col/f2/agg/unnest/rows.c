/*
 * col/f2/agg/unnest/rows.c - the rows of a batch of the aggregate scan of an unnest that reach its elements: those in the TID range whose heap row the snapshot sees, then those the quals of the
 * table no scan key says keep, and the batch quals that decide them (col/f2/agg/unnest/int.h).
 */
#include "postgres.h"

#include <math.h>

#include "core/popcount.h"
#include "core/steps.h"
#include "agg/star/star.h"
#include "agg/unnest/array_len.h"
#include "col/am/preds.h"
#include "col/f2/agg/unnest/int.h"

/* the rows of the batch in the TID range of the statement whose row the snapshot sees (a table's live are those already) */
uint16
sift_f2_unnest_vet_rows(UnRun *u, const SiftF2ExtBatch *b)
{
	const SiftAggSpec *s = u->spec;
	bool		visible = b->visible;

	sift_agg_vis_part(&u->vis, b->part);
	if (!visible && b->part != NULL)
	{
		if (!u->vis_part_set || b->part->part_gen != u->vis_part_gen)
		{
			u->vis_part_set = true;
			u->vis_part_gen = b->part->part_gen;
			u->vis_part_ok = sift_agg_vis_part_visible(&u->vis, &u->vet, b->part);
		}
		visible = u->vis_part_ok;
	}
	if (s->tid_range && sift_agg_tid_mask(&u->vet, s->tid_lo, s->tid_hi, b->tid, 0, b->n, &u->bs) == 0)
		return 0;
	return sift_agg_vet_mask(&u->vet, b->tid, 0, sift_agg_vet_why(visible, b->part != NULL), b->n, &u->bs);
}

static int
pre_vet_plain_col(const UnRun *u, int leaf)
{
	SIFT_LINEAR_WALK(col_w, u->ncols);
	for (int i = 0; i < u->ncols; i++)
	{
		SIFT_WALK_STEP(col_w);
		if (u->cols[i].leaf == leaf && !u->cols[i].member && u->cols[i].mask == 0 &&
			!u->cols[i].month && !u->cols[i].json && !u->cols[i].jtype)
			return i;
	}
	return -1;
}

static int
pre_vet_vec_slot(UnRun *u, int ci)
{
	SIFT_FIXED_WALK(pv_w, SIFT_CLAUSE_MAX_PREDS);
	for (int i = 0; i < u->npv_cols; i++)
	{
		SIFT_WALK_STEP(pv_w);
		if (u->pv_col[i] == ci)
			return i;
	}
	if (u->npv_cols >= SIFT_CLAUSE_MAX_PREDS)
		return -1;
	u->pv_col[u->npv_cols] = ci;
	return u->npv_cols++;
}

static void
pre_vet_add_isnull(UnRun *u, const UnLeaves *r, int leaf)
{
	int			ci;
	int			vec;

	if (leaf < 0 || leaf >= r->schema->ncols || u->pre_vet.npred + 1 > SIFT_CLAUSE_MAX_PREDS)
		return;
	ci = pre_vet_plain_col(u, leaf);
	if (ci < 0)
		return;
	vec = pre_vet_vec_slot(u, ci);
	if (vec < 0)
		return;
	u->pre_vet.pred[u->pre_vet.npred++] = (SiftPred) {.op = SPO_IS_NULL,.kind = SPK_INT,.group = 0,.vec = vec};
}

void
sift_f2_unnest_pre_vet_add(UnRun *u, const UnLeaves *r, const ScanKeyData *key, bool allow_null, int *next_group)
{
	ColKeys		ck = {.defs = r->schema->cols,.ndefs = r->schema->ncols,.first = r->first,.idesc = RelationGetDescr(u->host)};
	SiftColPred pred;
	const SiftColDef *d;
	SiftPredKind kind;
	SiftPred	p;
	int			ci;
	int			vec;
	int			grp;

	if (key->sk_flags & SK_SEARCHNULL)
	{
		pre_vet_add_isnull(u, r, r->first[key->sk_attno]);
		return;
	}
	if (!sift_col_key_preds(key, 1, &ck, &pred))
	{
		if (allow_null)
			pre_vet_add_isnull(u, r, r->first[key->sk_attno]);
		return;
	}
	if (pred.col < 0 || ck.recheck || (pred.op != SIFT_COLOP_EQ && pred.op != SIFT_COLOP_IN) || pred.nvals <= 0)
		return;
	ci = pre_vet_plain_col(u, pred.col);
	if (ci < 0)
		return;
	d = &r->schema->cols[pred.col];
	if (d->store == SIFT_COLS_INT && d->type != SIFT_COLT_NUMERIC &&
		(u->cols[ci].cls == SAGG_C_I32 || u->cols[ci].cls == SAGG_C_I64 || u->cols[ci].cls == SAGG_C_BOOL))
		kind = SPK_INT;
	else if ((d->store == SIFT_COLS_F8 || d->store == SIFT_COLS_F4) && u->cols[ci].cls == SAGG_C_F64)
		kind = SPK_F64;
	else if (d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT && u->cols[ci].cls == SAGG_C_TEXT && sift_text_bytes_equal(pred.collid))
		kind = SPK_STR;
	else
		return;
	if (u->pre_vet.npred + (allow_null ? 2 : 1) > SIFT_CLAUSE_MAX_PREDS)
		return;
	vec = pre_vet_vec_slot(u, ci);
	if (vec < 0)
		return;
	grp = allow_null ? ++(*next_group) : 0;
	p = (SiftPred) {.kind = kind,.group = grp,.vec = vec};
	if (pred.op == SIFT_COLOP_EQ || pred.nvals == 1)
	{
		p.op = SPO_EQ;
		if (kind == SPK_INT)
			p.i = pred.vals[0].v.i;
		else if (kind == SPK_F64)
			p.f = pred.vals[0].v.f;
		else
			p.s = (SiftPredStr) {(const uint8 *) pred.vals[0].v.s, pred.vals[0].len};
	}
	else
	{
		p.op = SPO_IN;
		p.set.kind = kind;
		p.set.n = (uint32) pred.nvals;
		/* check-memory: allow pred.nvals is bounded by sift_limit(point_values, SIFT_POINT_MAX_VALUES) */
		p.set.values = palloc(pred.nvals * sizeof(SiftPredValue));
		SIFT_LINEAR_WALK(val_w, pred.nvals);
		for (int j = 0; j < pred.nvals; j++)
		{
			SIFT_WALK_STEP(val_w);
			if (kind == SPK_INT)
				p.set.values[j].i = pred.vals[j].v.i;
			else if (kind == SPK_F64)
			{
				p.set.values[j].f = pred.vals[j].v.f;
				p.set.has_nan |= isnan(pred.vals[j].v.f);
			}
			else
				p.set.values[j].s = (SiftPredStr) {(const uint8 *) pred.vals[j].v.s, pred.vals[j].len};
		}
		sift_in_set_build(&p.set, CurrentMemoryContext);
	}
	u->pre_vet.pred[u->pre_vet.npred++] = p;
	if (allow_null)
		u->pre_vet.pred[u->pre_vet.npred++] = (SiftPred) {.op = SPO_IS_NULL,.kind = kind,.group = grp,.vec = vec};
}

bool
sift_f2_unnest_restrict_pre_vet(UnRun *u, const SiftF2ExtBatch *b)
{
	SiftVec    *vecs[SIFT_CLAUSE_MAX_PREDS];
	uint64		keep[SIFT_VEC_WORDS];
	uint64		any = 0;
	const int	words = (b->n + 63) / 64;

	for (int i = 0; i < u->npv_cols; i++)
		vecs[i] = (SiftVec *) &b->col[u->pv_col[i]];
	sift_clause_eval(&u->pre_vet, vecs, b->n, u->bs.mask, keep);
	for (int w = 0; w < words; w++)
	{
		u->bs.mask[w] &= keep[w];
		any |= u->bs.mask[w];
	}
	return any != 0;
}

static uint32 *
ensure_parent_match(UnRun *u, int d)
{
	if (u->parent_match[d] == NULL)
	{
		u->parent_match[d] = MemoryContextAlloc(u->bcx->parent, SIFT_VEC_LEN * sizeof(uint32));
		u->parent_match_out[d] = MemoryContextAlloc(u->bcx->parent, SIFT_VEC_LEN * sizeof(uint32));
	}
	return u->parent_match[d];
}

static uint16
count_mask_bits(const uint64 *mask, int n)
{
	uint16		active = 0;

	for (int w = 0; w < (n + 63) / 64; w++)
		active += sift_pc64(mask[w]);
	return active;
}

/* the keys of dimension d as the plain columns of the batch the pipe probes it with, when the table of its pass keeps only the fact rows they match (an inner or semi join it holds in full) and no qual of the fact table may raise (SiftAggExt.quals_first) */
static bool
fact_keys(const UnRun *u, int d, const SiftF2ExtBatch *b, bool allow_left, SiftStarProbe *pr)
{
	const SiftAggPipe *p = u->pipe;
	const SiftAggXDim *xd = &u->x->dim[d];
	const SiftAggJoinMode mode = p->dim[d] != NULL ? p->dim[d]->shape.mode : 0;

	if (allow_left)
	{
		if (mode != SAGG_J_LEFT_EQUI || !p->dim[d]->unique_keys || u->x->on[d] != NIL || p->dim[d]->lazy != NULL || p->dim[d]->nrows == 0)
			return false;
	}
	else if (!sift_star_emptied_by_dim(mode))
		return false;
	if (u->x->quals_first || p->found[d] != NULL || p->nparts[d] > 1 || xd->first_row || xd->probed || xd->nkeys == 0)
		return false;
	for (int k = 0; k < xd->nkeys; k++)
	{
		const int	i = p->fslot[d][k];

		if (!sift_agg_xdim_key_is_col(xd, k) || xd->fsrc[k] != SAGG_SRC_ATTR || i < 0 || i >= u->ncols ||
			u->cols[i].mask > 0 || u->cols[i].member || u->cols[i].json || u->cols[i].month)
			return false;
		pr->key[k] = &b->col[i];
	}
	return true;
}

/* the rows of the batch an inner or semi join on columns of the table drops leave it before their arrays or heap rows are read; false when none is left */
bool
sift_f2_unnest_star_filter(UnRun *u, const SiftF2ExtBatch *b)
{
	SiftAggPipe *p = u->pipe;
	uint64		any = 0;
	const int	nd = u->x->elem.semi ? p->ndims : u->x->td_after;

	u->parent_match_mask = 0;
	/* Apply period masks before hash-probing equi dimensions so selective period ranges drop non-matching rows first. */
	for (int pass = 0; pass < 2; pass++)
		for (int d = 0; d < nd; d++)
		{
			SiftStarProbe pr = {.n = (uint16) b->n,.active = u->bs.mask};
			uint16		nact;
			bool		retain;
			uint32	   *dst;

			if (p->dim[d] == NULL || sift_star_period(p->dim[d]->shape.mode) != (pass == 0) || !fact_keys(u, d, b, false, &pr))
				continue;
			nact = count_mask_bits(u->bs.mask, b->n);
			if (nact == 0)
				return false;
			u->stats->dim_probes += nact;
			retain = u->x->on[d] == NIL && (p->dim[d]->unique_keys || sift_star_filters(p->dim[d]->shape.mode));
			dst = retain ? ensure_parent_match(u, d) : p->match;
			sift_star_probe(p->dim[d], &pr, dst);
			sift_star_apply(p->dim[d], dst, NULL, (uint16) b->n, u->bs.mask);
			if (retain)
				u->parent_match_mask |= UINT32_C(1) << d;
		}
	for (int w = 0; w < (b->n + 63) / 64; w++)
		any |= u->bs.mask[w];
	return any != 0;
}

void
sift_f2_unnest_star_parent_left(UnRun *u, const SiftF2ExtBatch *b)
{
	SiftAggPipe *p = u->pipe;
	const int	nd = u->x->elem.semi ? p->ndims : u->x->td_after;

	if (u->bs.n_active == 0)
		return;
	for (int d = 0; d < nd; d++)
	{
		SiftStarProbe pr = {.n = (uint16) b->n,.active = u->bs.mask};
		uint32	   *dst;

		if (((u->parent_match_mask >> d) & 1) || !fact_keys(u, d, b, true, &pr))
			continue;
		u->stats->dim_probes += u->bs.n_active;
		dst = ensure_parent_match(u, d);
		sift_star_probe(p->dim[d], &pr, dst);
		u->parent_match_mask |= UINT32_C(1) << d;
	}
}

static uint16
count_active(SiftBatchSel *bs)
{
	uint16		active = 0;

	for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
		active += sift_pc64(bs->mask[w]);
	bs->n_active = active;
	bs->all_active = active == bs->n_raw;
	bs->has_sel = false;
	return active;
}

/* the rows of the batch the quals no scan key says keep, decided on the columns as the statement reads them; a row read from the heap (UnRun.heap) is tested there */
uint16
sift_f2_unnest_restrict_quals(UnRun *u, const SiftF2ExtBatch *b)
{
	SiftBatchSel *bs = &u->bs;
	uint64		heap[SIFT_VEC_WORDS];
	int64		cardinality[SIFT_VEC_LEN + SIFT_VEC_PAD / sizeof(int64)] pg_attribute_aligned(SIFT_VEC_ALIGN);

	for (int w = 0; w < (b->n + 63) / 64; w++)
	{
		heap[w] = bs->mask[w] & u->heap[w];
		bs->mask[w] &= ~heap[w];
	}
	if (count_active(bs) > 0)
	{
		for (int i = 0; i < u->nbq; i++)
			u->bqv[i] = u->bqcol[i] < 0 ? sift_agg_unnest_cardinality(&b->elem[0].layout, b->elem[0].doc_valid, cardinality) : u->fv[u->bqcol[i]];
		sift_agg_bq_filter(u->bq, bs);
	}
	for (int w = 0; w < (b->n + 63) / 64; w++)
		bs->mask[w] |= heap[w];
	return count_active(bs);
}

bool
sift_f2_unnest_drop_failed(UnRun *u, int n)
{
	for (int w = 0; w < (n + 63) / 64; w++)
	{
		u->held[w] &= ~u->raised[w];
		u->bs.mask[w] &= ~(u->failed[w] & ~u->raised[w]);
		u->heap[w] |= u->bs.mask[w] & ~u->held[w];
	}
	return count_active(&u->bs) > 0;
}

typedef struct BqCols
{
	UnRun	   *u;
	const UnLeaves *r;
} BqCols;

static const SiftVec *
bq_col(void *arg, const SiftAggInCol *c)
{
	BqCols	   *b = arg;
	UnRun	   *u = b->u;
	const SiftAggCol col = sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(u->spec, c->attno, c->typid, c->scale) : (SiftAggCol) {.attno = c->attno,.typid = c->typid,.scale = c->scale};

	u->bqcol[u->nbq] = sift_agg_unnest_cardinality_input(&u->x->elem, c) ? -1 : sift_f2_unnest_col_index(u, b->r, &col, false);
	return &u->bqv[u->nbq++];
}

/* the quals of the table no scan key says, over the columns of the batch the pull decodes */
void
sift_f2_unnest_setup_bq(UnRun *u, const UnLeaves *r)
{
	BqCols		cols = {u, r};
	SiftAggInput in;

	if (u->spec->vqual == NIL)
		return;
	if (u->table)
		sift_agg_input_init_table(&in, u->host);
	else
		sift_agg_input_init_rel(&in, u->host);
	u->bq = sift_agg_bq_open(CurrentMemoryContext, u->spec->vqual, &in, bq_col, &cols, u->spec->exec, u->spec->vqual_ordered);
}

void
sift_agg_unnest_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
						  Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats)
{
	UnRun		run;
	UnRun	   *u = &run;
	const SiftF2ExtBatch *b;

	sift_f2_unnest_open_run(u, spec, totals, rows, heap, index, keys, nkeys, snap, stats, star);
	if (!u->where_empty && (star == NULL || !sift_agg_star_joins_none(star)))
	{
		u->ps.router = router;
		sift_f2_unnest_xtest_open(u);
		u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
		while ((b = sift_f2_pull_next(u->pull)) != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			sift_f2_unnest_batch(u, b);
		}
		sift_f2_unnest_pull_end(u);
	}
	sift_f2_unnest_close(u);
}
