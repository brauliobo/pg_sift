/*
 * col/f2/agg/scan_arms.c - the arms of a cohort of statements over one pass of an index (col/f2/agg/scan.c): each batch is given to every arm that takes its rows, and folded into the groups of the arm.
 */
/* check-memory: allow-allocs every array here follows the arms of one cohort, not the rows of the table */
#include "postgres.h"

#include "access/genam.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/fuse/fuse.h"
#include "agg/qual/bqual.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/vet.h"
#include "col/f2/scan/int.h"
#include "col/f2/scope/route.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/scan.h"
#include "col/f2/store/store.h"
#include "col/f2/agg/scan_int.h"

typedef struct AggArms
{
	AggScan	   *s;				/* [narms], the leader first */
	SiftAggFuseCohort *cohort;
	const SiftF2Batch *b;		/* the slice being given: its rows and the offset of the slice in the granule */
	int			off;
	int			n;
	uint16		n_live;			/* the rows of the slice that are visible and live */
	uint64		live[SIFT_VEC_WORDS];
} AggArms;

static void
arms_select(const AggArms *a, AggScan *s, const uint64 *mask, uint16 n_active)
{
	memcpy(s->bs.mask, mask, SIFT_VEC_WORDS * sizeof(uint64));
	s->bs.n_raw = a->n;
	s->bs.n_active = n_active;
	s->bs.all_active = n_active == a->n;
	s->bs.has_sel = false;
}

static void
arms_fill_gate(const AggArms *a, AggScan *s, const uint64 *mask, uint16 n_active)
{
	const int	fvec = sift_agg_spec_fvec(s->spec);
	const uint64 part_gen = a->b->part != NULL ? a->b->part->part_gen : 0;
	uint64	  **raises = NULL;

	arms_select(a, s, mask, n_active);
	if (s->batch_cx != NULL)
		MemoryContextReset(s->batch_cx);
	for (int p = 0; p < s->gate->npred; p++)
	{
		const int	v = s->gate->pred[p].vec;
		const SiftVec *vec;
		bool		seen = false;

		if (v < 0 || v >= s->spec->nfcols)
			continue;
		for (int q = 0; q < p && !seen; q++)
			seen = s->gate->pred[q].vec == v;
		if (seen)
			continue;
		vec = s->argvec[fvec + v];
		for (int i = 0; i < s->ncols; i++)
			if (!s->cols[i].lane && &s->cols[i].vec == vec)
			{
				sift_f2_agg_ensure_col_leaves(s, i, mask, false);
				sift_f2_agg_fill_one_col(s, i, a->b->views, a->b->tid, NULL, part_gen, a->off, a->n, mask, n_active, &raises);
				break;
			}
	}
}

/*
 * The rows of the pass the arm takes before batch quals: all live rows when the arm has no per-arm gate, else only those its gate allows, materializing only gate columns first so deferred
 * payload leaves are skipped when no row survives.
 */
static uint16
arms_mask(void *ctx, int arm, const uint64 *live, uint64 *out)
{
	AggArms	   *a = ctx;
	AggScan	   *s = &a->s[arm];
	uint64		allowed[SIFT_VEC_WORDS];
	uint16		n = 0;

	if (s->gate == NULL)
	{
		memcpy(out, live, SIFT_VEC_WORDS * sizeof(uint64));
		return a->n_live;
	}
	arms_fill_gate(a, s, live, a->n_live);
	sift_clause_eval(s->gate, s->argvec + sift_agg_spec_fvec(s->spec), a->n, NULL, allowed);
	for (int w = 0; w < SIFT_VEC_WORDS; w++)
		n += pg_popcount64(out[w] = live[w] & allowed[w]);
	return n;
}

static void
arms_consume(void *ctx, int arm, const uint64 *mask, uint16 n_active)
{
	AggArms	   *a = ctx;
	AggScan	   *s = &a->s[arm];
	const uint64 part_gen = a->b->part != NULL ? a->b->part->part_gen : 0;

	arms_select(a, s, mask, n_active);
	if (!sift_f2_agg_fold_prepare(s, a->b->views, NULL, a->b->tid, part_gen, a->off, a->n))
		return;
	sift_f2_agg_refuse_nans(s);
	sift_f2_agg_derive_columns(s);
	sift_f2_agg_bin_keys(s, &s->bs);
	s->stats->rows += s->bs.n_active;
	if (s->pipe != NULL)
		sift_agg_pipe_run(s->pipe, s->fact, &s->bs);
	else
		sift_agg_group_update(s->group, &s->bs, s->keyvec, s->argvec);
}

static void
arms_sink(void *arg, const SiftF2Batch *b)
{
	static const SiftAggFuseOps ops = {.arm_mask = arms_mask,.consume = arms_consume};
	AggArms	   *a = arg;
	AggScan	   *lead = &a->s[0];

	for (int i = 0; i < a->cohort->narms; i++)
	{
		sift_f2_agg_batch_begin(&a->s[i], b);
		if (a->s[i].group != NULL && a->s[i].pipe == NULL && a->s[i].emit == NULL)
			sift_agg_group_set_filter_all_true(a->s[i].group, a->s[i].batch_filter_all_true);
	}
	for (int off = 0; off < b->n; off += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, b->n - off);

		lead->stats->batches++;
		a->b = b;
		a->off = off;
		a->n = n;
		a->n_live = sift_f2_agg_vet_slice(lead, b->part, b->live, b->tid, sift_agg_vet_why(sift_f2_agg_batch_visible(lead, b), b->part != NULL), off, n);
		memcpy(a->live, lead->bs.mask, sizeof(a->live));
		sift_agg_fuse_dispatch(a->cohort, &ops, a, a->live, a->n_live);
	}
	for (int i = 0; i < a->cohort->narms; i++)
	{
		if (a->s[i].group != NULL && a->s[i].pipe == NULL && a->s[i].emit == NULL)
			sift_agg_group_set_filter_all_true(a->s[i].group, 0);
		a->s[i].batch_filter_all_true = 0;
		a->s[i].cur_batch = NULL;
	}
}

static bool
arms_part_offer(void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded)
{
	AggArms	   *a = arg;
	AggScan	   *lead = &a->s[0];

	(void) countable;
	*tids_unneeded = false;
	lead->visible_part = sift_agg_vis_part_visible(&lead->vis, &lead->vet, d) ? d : NULL;
	return false;
}

static bool
gate_pred_to_col_pred(const SiftAggSpec *spec, const int *first, const SiftColSchema *schema,
					  const SiftPred *pred, SiftColPred *out)
{
	int			leaf;

	if (!sift_agg_filter_pred_zone_leaf(spec, first, schema->cols, schema->ncols, pred, &leaf))
		return false;
	*out = (SiftColPred) {.col = leaf};
	switch (pred->op)
	{
		case SPO_EQ:
			out->op = SIFT_COLOP_EQ;
			break;
		case SPO_NE:
			out->op = SIFT_COLOP_NE;
			break;
		case SPO_LT:
			out->op = SIFT_COLOP_LT;
			break;
		case SPO_LE:
			out->op = SIFT_COLOP_LE;
			break;
		case SPO_GT:
			out->op = SIFT_COLOP_GT;
			break;
		case SPO_GE:
			out->op = SIFT_COLOP_GE;
			break;
		case SPO_IS_NULL:
			out->op = SIFT_COLOP_ISNULL;
			return true;
		case SPO_NOT_NULL:
			out->op = SIFT_COLOP_NOTNULL;
			return true;
		case SPO_IN:
			out->op = SIFT_COLOP_IN;
			if (pred->empty_array || pred->set.empty || pred->set.n == 0)
				return true;
			if (pred->set.has_nan)
				return false;
			{
				SiftColValue *vals = palloc0_array(SiftColValue, pred->set.n);

				for (uint32 i = 0; i < pred->set.n; i++)
				{
					if (pred->kind == SPK_INT)
						vals[i].v.i = pred->set.values[i].i;
					else
						vals[i].v.f = pred->set.values[i].f;
				}
				out->vals = vals;
				out->nvals = (int) pred->set.n;
			}
			return true;
		default:
			return false;
	}
	{
		SiftColValue *val = palloc0_object(SiftColValue);

		if (pred->kind == SPK_INT)
			val->v.i = pred->i;
		else
			val->v.f = pred->f;
		out->vals = val;
		out->nvals = 1;
	}
	return true;
}

static void
gate_zone_tests(const SiftAggSpec *spec, const int *first, const SiftColSchema *schema, const SiftClause *gate,
				SiftColPred *preds, int *npreds, SiftColPrune *or_kids, int *nor_kids)
{
	uint32		seen_groups = 0;

	*npreds = 0;
	*nor_kids = 0;
	if (gate == NULL)
		return;
	for (int p = 0; p < gate->npred; p++)
	{
		const int	grp = gate->pred[p].group;

		if (grp == 0)
		{
			if (gate_pred_to_col_pred(spec, first, schema, &gate->pred[p], &preds[*npreds]))
				(*npreds)++;
			continue;
		}
		if (grp < 0 || grp >= 32 || ((seen_groups >> grp) & 1))
			continue;
		seen_groups |= 1u << grp;
		{
			SiftColPred gbuf[SIFT_CLAUSE_MAX_PREDS];
			int			m = 0;
			bool		all_ok = true;

			for (int q = 0; q < gate->npred && all_ok; q++)
				if (gate->pred[q].group == grp)
					all_ok = gate_pred_to_col_pred(spec, first, schema, &gate->pred[q], &gbuf[m++]);
			if (all_ok && m > 0)
			{
				SiftColPred *gp = palloc_array(SiftColPred, m);
				SiftColPrune *kids = palloc0_array(SiftColPrune, m);

				memcpy(gp, gbuf, m * sizeof(SiftColPred));
				for (int k = 0; k < m; k++)
					kids[k] = (SiftColPrune) {.preds = &gp[k],.npreds = 1};
				or_kids[(*nor_kids)++] = (SiftColPrune) {.any = true,.nkids = m,.kids = kids};
			}
		}
	}
}

static const SiftColPrune *
arms_zones(const AggArms *a, const SiftAggScanArm *arms, Relation host, const SiftColSchema *schema, const int *first, int *nzones)
{
	const int	narms = a->cohort->narms;
	SiftColPrune *per_arm;

	if (narms == 1)
		return sift_f2_agg_zone_tests(a->s[0].spec, host, arms[0].star, nzones, a->s[0].stats);
	per_arm = palloc0(narms * sizeof(SiftColPrune));
	for (int i = 0; i < narms; i++)
	{
		int			nz = 0;
		int			np = 0;
		int			nk = 0;
		SiftColPred pbuf[SIFT_CLAUSE_MAX_PREDS];
		SiftColPrune kbuf[SIFT_CLAUSE_MAX_PREDS];
		const SiftColPrune *az = sift_f2_agg_zone_tests(a->s[i].spec, host, arms[i].star, &nz, a->s[i].stats);

		gate_zone_tests(a->s[i].spec, first, schema, arms[i].gate, pbuf, &np, kbuf, &nk);
		if (nz + np + nk == 0)
		{
			*nzones = 0;
			return NULL;
		}
		if (np > 0)
		{
			SiftColPred *ap = palloc_array(SiftColPred, np);

			memcpy(ap, pbuf, np * sizeof(SiftColPred));
			per_arm[i].preds = ap;
			per_arm[i].npreds = np;
		}
		if (nz + nk > 0)
		{
			SiftColPrune *ak = palloc_array(SiftColPrune, nz + nk);

			if (nz > 0)
				memcpy(ak, az, nz * sizeof(SiftColPrune));
			if (nk > 0)
				memcpy(ak + nz, kbuf, nk * sizeof(SiftColPrune));
			per_arm[i].kids = ak;
			per_arm[i].nkids = nz + nk;
		}
	}
	{
		SiftColPrune *uni = palloc0(sizeof(SiftColPrune));

		*uni = (SiftColPrune) {.any = true,.nkids = narms,.kids = per_arm};
		*nzones = 1;
		return uni;
	}
}

void
sift_agg_scan_run_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap)
{
	const bool	is_table = index == NULL;
	AggArms		a = {.cohort = cohort};
	SiftF2Store *store = sift_f2_store_open(is_table ? heap : index);
	const SiftColSchema *schema = store->schema;
	const int  *first = store->att_first;
	IndexScanDesc scan;
	int		   *leaves;
	bool	   *dict_leaves;
	int			nleaves = 0;

	a.s = sift_palloc0_aligned(AggScan, cohort->narms);
	for (int i = 0; i < cohort->narms; i++)
	{
		a.s[i] = (AggScan) {.spec = arms[i].spec,.group = arms[i].group,.stats = arms[i].stats,.gate = arms[i].gate,.shared_batch = cohort->narms > 1,.is_table = is_table,.host = is_table ? heap : index,.rows_rel = heap,.rows_snap = snap};
		sift_f2_agg_scan_setup(&a.s[i], schema->cols, first, arms[i].star);
		nleaves += a.s[i].ncols;
	}
	leaves = palloc(Max(nleaves, 1) * sizeof(int));
	dict_leaves = palloc(Max(nleaves, 1) * sizeof(bool));
	nleaves = 0;
	for (int i = 0; i < cohort->narms; i++)
		for (int c = 0; c < a.s[i].ncols; c++)
			if (a.s[i].cols[c].leaf >= 0)
			{
				leaves[nleaves] = a.s[i].cols[c].leaf;
				dict_leaves[nleaves] = col_dict_ok(&a.s[i].cols[c]) || a.s[i].cols[c].member_key;
				nleaves++;
			}
	if (is_table)
	{
		SiftStoreQuals sq = {0};
		bool	   *nan_leaves = palloc(Max(schema->ncols, 1));
		bool		tids_unneeded = true;

		memset(nan_leaves, 1, Max(schema->ncols, 1));
		for (int i = 0; i < cohort->narms; i++)
			tids_unneeded &= a.s[i].rows == NULL && !a.s[i].members && !a.s[i].spec->tid_range;
		if (nkeys < 0)
			sq.possible = false;
		else
			sift_f2_store_key_preds(heap, store, keys, nkeys, CurrentMemoryContext, &sq);
		SIFT_INVARIANT(!sq.recheck, "sift: a fused aggregate scan of a table with a qual its store does not decide");
		if (sq.possible)
		{
			int			nzones = 0;
			const SiftColPrune *zones = arms_zones(&a, arms, heap, schema, first, &nzones);
			bool		want_dict = false;
			bool	   *tdict = NULL;

			for (int i = 0; i < cohort->narms && !want_dict; i++)
				want_dict = a.s[i].rows != NULL || a.s[i].members;
			if (want_dict)
			{
				tdict = palloc0(Max(store->ncols, 1) * sizeof(bool));
				for (int j = 0; j < nleaves; j++)
					tdict[leaves[j]] |= dict_leaves[j];
			}
			{
				SiftStoreScanOpts o = {.rel = heap,.store = store,.snap = snap,.preds = sq.preds,.npreds = sq.npreds,.leaves = leaves,.nleaves = nleaves,
					.nan_leaves = nan_leaves,.dict_leaves = tdict,.grans = &a.s[0].grans,.tids_unneeded = tids_unneeded,
					.deferred_leaves = true,.zones = zones,.nzones = nzones};

				sift_f2_store_scan_sink(&o, arms_sink, &a);
				sift_f2_agg_flush_grans(&a.s[0]);
			}
		}
	}
	else
	{
		int			nzones = 0;
		const SiftColPrune *zones;

		sift_agg_vet_begin(&a.s[0].vet, heap, snap, a.s[0].stats);
		sift_agg_vis_open(&a.s[0].vis, &a.s[0].vet, index);
		scan = sift_index_beginscan(heap, index, snap, nkeys);
		index_rescan(scan, keys, nkeys, NULL, 0);
		a.s[0].router = sift_agg_scope_router(arms[0].spec);
		if (!cohort->same_keys && cohort->union_keys.n > 0)
			((F2Scan *) scan->opaque)->union_keys = &cohort->union_keys;
		zones = arms_zones(&a, arms, index, schema, first, &nzones);
		sift_f2_agg_configure_scan(&a.s[0], scan, index, zones, nzones, dict_leaves, arms_part_offer);
		sift_f2_scan_sink(scan, arms_sink, &a, leaves, nleaves);
		sift_f2_agg_flush_grans(&a.s[0]);
		index_endscan(scan);
		sift_agg_vis_free(&a.s[0].vis);
		sift_agg_vet_end(&a.s[0].vet);
	}
	for (int i = 0; i < cohort->narms; i++)
		if (a.s[i].pipe != NULL)
			sift_agg_star_scan_end(arms[i].star, a.s[i].pipe);
	for (int i = 0; i < cohort->narms; i++)
		sift_f2_agg_scan_end(&a.s[i]);
}

/* A row Top-N leaves out the granules whose zone of the first sort column holds no row better than the K-th best it has */
void
sift_f2_agg_scan_set_rows_bound(const AggScan *s, IndexScanDesc scan)
{
	const int	col = sift_f2_agg_rows_bound_leaf(s);

	if (col >= 0)
	{
		int			sink_leaf = 0;

		for (int i = 0; i < col; i++)
			sink_leaf += s->cols[i].leaf >= 0;
		sift_f2_scan_set_bound(scan, sink_leaf, sift_agg_rows_bound(s->rows));
	}
}
