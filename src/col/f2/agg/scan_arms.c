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
#include "agg/star/run.h"
#include "agg/vet.h"
#include "col/f2/scan/int.h"
#include "col/f2/sink/sink.h"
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

static uint64 **
arms_fill(const AggArms *a, AggScan *s, const uint64 *mask, uint16 n_active)
{
	arms_select(a, s, mask, n_active);
	return sift_f2_agg_fill_cols(s, a->b->views, a->b->tid, NULL, a->b->part != NULL ? a->b->part->part_gen : 0, a->off, a->n);
}

/* the arm takes every live row of the pass: no gate of its own quals and no quals that no scan key says (its batch quals) */
static bool
takes_all(const AggScan *s)
{
	return s->gate == NULL && s->bq == NULL;
}

/*
 * the rows of the pass the arm takes: all of them when the arms have the keys of the leader and the arm has no batch quals, else those its gate and then its batch quals allow (the casts
 * of the arm raise for the rows its gate allows, as in a scan of its own)
 */
static uint16
arms_mask(void *ctx, int arm, const uint64 *live, uint64 *out)
{
	AggArms	   *a = ctx;
	AggScan	   *s = &a->s[arm];
	uint64		allowed[SIFT_VEC_WORDS];
	uint64	  **raises;
	uint16		n = 0;

	if (takes_all(s))
	{
		memcpy(out, live, SIFT_VEC_WORDS * sizeof(uint64));
		return a->n_live;
	}
	raises = arms_fill(a, s, live, a->n_live);
	if (s->gate != NULL)
		sift_clause_eval(s->gate, s->argvec + sift_agg_spec_fvec(s->spec), a->n, NULL, allowed);
	for (int w = 0; w < SIFT_VEC_WORDS; w++)
		n += pg_popcount64(out[w] = s->gate != NULL ? live[w] & allowed[w] : live[w]);
	arms_select(a, s, out, n);
	sift_f2_agg_raise_kept(s, a->b->views, a->b->tid, raises, a->off, a->n);
	if (s->bq == NULL)
		return n;
	sift_agg_bq_filter(s->bq, &s->bs);
	memcpy(out, s->bs.mask, SIFT_VEC_WORDS * sizeof(uint64));
	return s->bs.n_active;
}

static void
arms_consume(void *ctx, int arm, const uint64 *mask, uint16 n_active)
{
	AggArms	   *a = ctx;
	AggScan	   *s = &a->s[arm];

	if (takes_all(s))
		sift_f2_agg_raise_kept(s, a->b->views, a->b->tid, arms_fill(a, s, mask, n_active), a->off, a->n);
	else
		arms_select(a, s, mask, n_active);
	sift_f2_agg_refuse_nans(s);
	sift_f2_agg_derive_columns(s);
	sift_f2_agg_bin_keys(s);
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

	for (int off = 0; off < b->n; off += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, b->n - off);

		lead->stats->batches++;
		a->b = b;
		a->off = off;
		a->n = n;
		a->n_live = sift_f2_agg_vet_slice(lead, b->part, b->live, b->tid, sift_f2_agg_batch_visible(lead, b), off, n);
		memcpy(a->live, lead->bs.mask, sizeof(a->live));
		sift_agg_fuse_dispatch(a->cohort, &ops, a, a->live, a->n_live);
	}
}

void
sift_agg_scan_run_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap)
{
	AggArms		a = {.cohort = cohort};
	IndexScanDesc scan;
	int		   *leaves;
	int			nleaves = 0;

	a.s = sift_palloc0_aligned(AggScan, cohort->narms);
	for (int i = 0; i < cohort->narms; i++)
	{
		a.s[i] = (AggScan) {.spec = arms[i].spec,.group = arms[i].group,.stats = arms[i].stats,.gate = arms[i].gate,.host = index,.rows_rel = heap,.rows_snap = snap};
		sift_f2_agg_scan_setup(&a.s[i], sift_col_rel(index)->schema->cols, sift_col_rel(index)->first, arms[i].star);
		nleaves += a.s[i].ncols;
	}
	leaves = palloc(Max(nleaves, 1) * sizeof(int));
	nleaves = 0;
	for (int i = 0; i < cohort->narms; i++)
		for (int c = 0; c < a.s[i].ncols; c++)
			leaves[nleaves++] = a.s[i].cols[c].leaf;
	sift_agg_vet_begin(&a.s[0].vet, heap, snap, a.s[0].stats);
	sift_agg_vis_init(&a.s[0].vis, CurrentMemoryContext);
	sift_agg_vis_fence(&a.s[0].vis, index, snap, sift_vis_f2_manifest_now(index));
	sift_agg_vet_fence(&a.s[0].vet, sift_agg_vis_trusted, &a.s[0].vis);
	scan = sift_index_beginscan(heap, index, snap, nkeys);
	index_rescan(scan, keys, nkeys, NULL, 0);
	if (!cohort->same_keys && cohort->union_keys.n > 0)
		((F2Scan *) scan->opaque)->union_keys = &cohort->union_keys;
	sift_f2_scan_count_granules(scan, &a.s[0].grans);
	sift_f2_scan_sink(scan, arms_sink, &a, leaves, nleaves);
	sift_f2_agg_flush_grans(&a.s[0]);
	index_endscan(scan);
	sift_agg_vis_free(&a.s[0].vis);
	sift_agg_vet_end(&a.s[0].vet);
	for (int i = 0; i < cohort->narms; i++)
		if (a.s[i].pipe != NULL)
			sift_agg_star_scan_end(arms[i].star, a.s[i].pipe);
	for (int i = 0; i < cohort->narms; i++)
		sift_f2_agg_scan_end(&a.s[i]);
}
