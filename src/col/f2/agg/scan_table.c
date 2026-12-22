/*
 * col/f2/agg/scan_table.c - the scan of a sift_table for the aggregate (col/f2/agg/scan.c): the whole table in one pass and the begin of a parallel run.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "port/pg_bitutils.h"

#include "agg/cube.h"
#include "agg/engine.h"
#include "agg/par/run.h"
#include "agg/ext.h"
#include "agg/pipe.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/topn/rows.h"
#include "col/f2/f2.h"
#include "col/f2/store/scan.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/scan_int.h"

static bool *
sift_f2_agg_scan_nan_leaves(const AggScan *s, int nleaves)
{
	bool	   *nan_ok = palloc0(Max(nleaves, 1) * sizeof(bool));

	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf >= 0)
			nan_ok[s->cols[i].leaf] = s->cols[i].nan_ok;
	return nan_ok;
}

/* Per leaf of the store: the text leaves the sink takes as dictionary codes */
static const bool *
table_dict_leaves(const AggScan *s, int nleaves)
{
	const bool *by_col = sift_f2_agg_dict_leaves(s);
	bool	   *dict = palloc0(Max(nleaves, 1) * sizeof(bool));
	bool	   *blocked = palloc0(Max(nleaves, 1) * sizeof(bool));

	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf >= 0)
		{
			if (by_col[i])
				dict[s->cols[i].leaf] = true;
			else
				blocked[s->cols[i].leaf] = true;
		}
	for (int leaf = 0; leaf < nleaves; leaf++)
		if (blocked[leaf])
			dict[leaf] = false;
	pfree(blocked);
	return dict;
}

static void
table_merge_ext(const SiftAggSpec *spec, Relation rel, const SiftF2Store *store, SiftStoreScanOpts *o)
{
	SiftColPred *ext;
	int			next;

	sift_f2_agg_ext_preds(spec, rel, store->schema, store->att_first, &ext, &next);
	if (next > 0)
	{
		SiftColPred *all = palloc((o->npreds + next) * sizeof(SiftColPred));

		if (o->npreds > 0)
			memcpy(all, o->preds, o->npreds * sizeof(SiftColPred));
		memcpy(all + o->npreds, ext, next * sizeof(SiftColPred));
		o->preds = all;
		o->npreds += next;
		o->ext_recheck = true;
	}
}

/* A row Top-N leaves out the granules whose zone of the first sort column holds no row better than the K-th best it has */
static void
table_set_bound(const AggScan *s, SiftStoreScanOpts *o)
{
	const int	leaf = sift_f2_agg_rows_bound_leaf(s);

	if (leaf >= 0)
	{
		o->bound = sift_agg_rows_bound(s->rows);
		o->bound_leaf = s->cols[leaf].leaf;
	}
}

void
sift_f2_agg_scan_table_morsels(AggScan *s, Relation rel, const SiftStoreQuals *quals, Snapshot snap, SiftAggStarRun *star)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftStoreScanOpts *o = palloc(sizeof(SiftStoreScanOpts));

	int			nleaves;

	SIFT_INVARIANT(!quals->recheck, "sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)");
	s->host = rel;
	s->is_table = true;
	s->rows_rel = rel;
	s->rows_snap = snap;
	sift_f2_agg_scan_setup(s, store->schema->cols, store->att_first, star);
	s->leaves = sift_f2_agg_scan_leaves(s, &nleaves);
	*o = (SiftStoreScanOpts) {.rel = rel,.store = store,.snap = snap,.preds = quals->preds,.npreds = quals->npreds,.leaves = s->leaves,.nleaves = nleaves,
		.nan_leaves = sift_f2_agg_scan_nan_leaves(s, store->ncols),.dict_leaves = table_dict_leaves(s, store->ncols),
		.router = s->router,.grans = &s->grans,.tids_unneeded = s->rows == NULL && !s->members && !s->spec->tid_range,.deferred_leaves = true};
	table_merge_ext(s->spec, rel, store, o);
	table_set_bound(s, o);
	o->zones = sift_f2_agg_zone_tests(s->spec, rel, star, &o->nzones, s->stats);
	o->dyn_preds = sift_f2_agg_dyn_preds(s->spec, rel, &o->ndyn_preds);
	s->preagg = s->emit != NULL && !s->spec->tid_range && !sift_agg_spec_distinct(s->spec) ? sift_agg_preagg_begin(s->spec, NULL, store->att_first, NULL, NULL, s->stats) : NULL;
	o->gran_sink = s->preagg != NULL ? sift_agg_preagg_try_granule : NULL;
	o->gran_arg = s->preagg;
	s->store_scan = sift_f2_store_scan_open(o);
	s->unsatisfiable = !quals->possible;
}

static void
table_par_done(void *arg)
{
	AggScan	   *s = arg;

	sift_agg_par_end(s->par);
	s->par = NULL;
}

bool
sift_f2_agg_unit_weights(const SiftScopeWeights *w)
{
	if (w == NULL || w->entries == NULL)
		return false;
	for (uint32 i = 0; i <= w->mask; i++)
		if (w->entries[i].count > 1)
			return false;
	return true;
}

bool
sift_f2_agg_has_key(const ScanKeyData *keys, int nkeys, AttrNumber attno)
{
	for (int i = 0; i < nkeys; i++)
		if (keys[i].sk_attno == attno && !(keys[i].sk_flags & SK_ROW_HEADER))
			return true;
	return false;
}

static int64
scope_member_i64(Oid typid, Datum d)
{
	return typid == INT2OID ? DatumGetInt16(d) : typid == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
}

static bool
scope_table_unit_quals(AggScan *s, const SiftF2Store *store, const SiftStoreQuals *quals, SiftAggSpec *spec_out, SiftStoreQuals *quals_out)
{
	const SiftScopeWeights *w = s->spec->scope_weights;
	int			leaf;
	uint32		n = 0;
	SiftColValue *vals;
	SiftColPred *preds;

	if (!sift_f2_agg_unit_weights(w) || !w->byval || w->col.jleaf != 0 || w->col.scale != 0 || w->col.attno <= 0)
		return false;
	if (w->col.typid != INT2OID && w->col.typid != INT4OID && w->col.typid != INT8OID)
		return false;
	leaf = store->att_first[w->col.attno];
	if (leaf < 0)
		return false;
	for (uint32 i = 0; i <= w->mask; i++)
		n += w->entries[i].count != 0;
	*spec_out = *s->spec;
	spec_out->scope_weights = NULL;
	s->spec = spec_out;
	*quals_out = *quals;
	if (n == 0)
	{
		quals_out->possible = false;
		return true;
	}
	/* check-memory: allow bounded by the members of one scope key */
	vals = palloc(n * sizeof(SiftColValue));
	n = 0;
	for (uint32 i = 0; i <= w->mask; i++)
		if (w->entries[i].count != 0)
			vals[n++] = (SiftColValue) {.v = {.i = scope_member_i64(w->col.typid, w->entries[i].member)}};
	preds = palloc((quals->npreds + 1) * sizeof(SiftColPred));
	if (quals->npreds > 0)
		memcpy(preds, quals->preds, quals->npreds * sizeof(SiftColPred));
	preds[quals->npreds] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = (int) n,.vals = vals};
	quals_out->preds = preds;
	quals_out->npreds = quals->npreds + 1;
	return true;
}

void
sift_f2_agg_scan_table_run(AggScan *s, Relation rel, const SiftStoreQuals *quals, Snapshot snap, const uint64 *skip, int nskip, SiftAggStarRun *star, SiftAggChunkFn next_chunk,
						  void *chunk_arg)
{
	const SiftTidBridge *bridge = NULL;
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftAggSpec spec_copy;
	SiftStoreQuals quals_copy;
	const SiftStoreQuals *use_quals = scope_table_unit_quals(s, store, quals, &spec_copy, &quals_copy) ? &quals_copy : quals;
	SiftStoreScanOpts o = {.rel = rel,.store = store,.snap = snap,.preds = use_quals->preds,.npreds = use_quals->npreds,.skip_gens = skip,.nskip_gens = nskip,.row_mask = s->spec->cpu_rows,.router = s->router,.grans = &s->grans,
	.tid_range = s->spec->tid_range,.tid_lo = s->spec->tid_lo,.tid_hi = s->spec->tid_hi};
	bool		reads;

	SIFT_INVARIANT(!quals->recheck, "sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)");
	s->host = rel;
	s->is_table = true;
	s->rows_rel = rel;
	s->rows_snap = snap;
	sift_f2_agg_scan_setup(s, store->schema->cols, store->att_first, star);
	reads = use_quals->possible && (s->pipe == NULL || !sift_agg_star_joins_none(star));
	o.leaves = sift_f2_agg_scan_leaves(s, &o.nleaves);
	o.zones = sift_f2_agg_zone_tests(s->spec, rel, star, &o.nzones, s->stats);
	o.dyn_preds = sift_f2_agg_dyn_preds(s->spec, rel, &o.ndyn_preds);
	table_merge_ext(s->spec, rel, store, &o);
	o.nan_leaves = sift_f2_agg_scan_nan_leaves(s, store->ncols);
	o.dict_leaves = table_dict_leaves(s, store->ncols);
	if (next_chunk == NULL && sift_f2_agg_can_part_dict(s))
		o.part_dict_sink = sift_f2_agg_part_dict_offer;
	o.tids_unneeded = s->rows == NULL && !s->members && !s->spec->tid_range;
	o.deferred_leaves = true;
	s->preagg = s->scope_member == NULL && use_quals->possible && !s->spec->tid_range && s->rows == NULL && s->group != NULL ? sift_agg_preagg_begin(s->spec, s->group, store->att_first, NULL, NULL, s->stats) : NULL;
	if (s->preagg != NULL && star != NULL)
		sift_agg_preagg_set_star(s->preagg, star);
	sift_agg_preagg_attach(s->preagg, rel, rel);
	if (reads && next_chunk == NULL && (star == NULL || sift_agg_preagg_star_ok(s->spec)) && o.ndyn_preds == 0 && o.row_mask == NULL)
		o.plan = sift_agg_preagg_cover(s->preagg, rel, rel, snap, s->router, o.preds, o.npreds, &o.skip_gens, &o.nskip_gens);
	table_set_bound(s, &o);
	o.gran_sink = s->preagg != NULL ? sift_agg_preagg_try_granule : NULL;
	o.gran_arg = s->preagg;
	if (!OidIsValid(s->spec->derived_preagg) && s->spec->cpu_rows == NULL && s->scope_member == NULL && use_quals->possible && !s->spec->tid_range && next_chunk == NULL && s->pipe == NULL && (s->group != NULL) != (s->rows != NULL))
		s->par = sift_agg_par_begin(s->spec, s->group, s->rows, s->stats, store->att_first, rel, snap, NULL, NULL);
	if (s->par != NULL)
	{
		o.pinwin = sift_agg_par_window(s->par);
		o.pinwin_done = table_par_done;
	}
	if (reads && next_chunk == NULL)
		sift_f2_store_scan_sink(&o, sift_f2_agg_sink, s);
	while (reads && next_chunk != NULL && next_chunk(chunk_arg, &bridge))
	{
		s->stats->chunks++;
		s->stats->bridge_tids += bridge->ntids;
		o.bridge = bridge;
		sift_f2_store_scan_sink(&o, sift_f2_agg_sink, s);
	}
	sift_f2_agg_flush_grans(s);
	if (s->pipe != NULL)
		sift_agg_star_scan_end(star, s->pipe);
	if (s->preagg != NULL)
		sift_agg_preagg_end(s->preagg);
	sift_f2_agg_scan_end(s);
}

void
sift_agg_scan_table(const SiftAggSpec *spec, SiftAggGroup *g, Relation rel, const SiftStoreQuals *quals, Snapshot snap, const uint64 *skip, int nskip,
				   SiftAggScanStats *stats, SiftAggStarRun *star, SiftAggChunkFn next_chunk, void *chunk_arg)
{
	AggScan		s = {.spec = spec,.group = g,.stats = stats,.router = sift_agg_scope_router(spec)};

	sift_f2_agg_scan_table_run(&s, rel, quals, snap, skip, nskip, star, next_chunk, chunk_arg);
}

/* The rows the stored values could not decide are the heap's to decide: they join the batch when the recheck keeps them */
static uint16
vet_maybe(AggScan *s, const uint64 *maybe, const uint64 *tid, int off, int n)
{
	SiftBatchSel *bs = &s->bs;

	for (int w = 0; w < (n + 63) / 64; w++)
		for (uint64 bits = maybe[off / 64 + w] & (n - w * 64 >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n - w * 64)) - 1); bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + pg_rightmost_one_pos64(bits);

			if (s->recheck(s->recheck_arg, tid[off + r]))
			{
				bs->mask[w] |= UINT64CONST(1) << (r & 63);
				bs->n_active++;
			}
		}
	bs->all_active = bs->n_active == n;
	return bs->n_active;
}

SiftAggFold *
sift_agg_fold_begin(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, Snapshot snap, SiftAggScanStats *stats, SiftAggRecheck recheck, void *recheck_arg)
{
	AggScan	   *s = sift_palloc0_aligned(AggScan, 1);

	s->spec = spec;
	s->group = g;
	s->stats = stats;
	s->recheck = recheck;
	s->recheck_arg = recheck_arg;
	s->host = index != NULL ? index : heap;
	s->is_table = index == NULL;
	sift_f2_agg_scan_setup(s, index != NULL ? sift_col_rel(index)->schema->cols : sift_f2_store_open(heap)->schema->cols,
						   index != NULL ? sift_col_rel(index)->first : sift_f2_store_open(heap)->att_first, NULL);
	sift_agg_vet_begin(&s->vet, heap, snap, stats);
	s->rows_rel = heap;
	s->rows_snap = snap;
	s->pub = palloc(Max(s->ncols, 1) * sizeof(SiftAggFoldCol));
	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].attno != SIFT_AGG_SCORE_ATTNO)
			s->pub[s->nstore++] = (SiftAggFoldCol) {s->cols[i].attno, s->cols[i].leaf, s->cols[i].cls, s->cols[i].scale};
	return s;
}

const SiftAggFoldCol *
sift_agg_fold_cols(const SiftAggFold *s, int *n)
{
	*n = s->nstore;
	return s->pub;
}

void
sift_agg_fold_batch_scored(SiftAggFold *s, const uint64 *tid, const uint64 *live, const uint64 *maybe, const void *views, const float4 *score, int total,
						   bool (*vm_trusted) (void *arg), void *vm_arg)
{
	sift_agg_vet_fence(&s->vet, vm_trusted, vm_arg);
	sift_f2_agg_batch_begin(s, NULL);
	for (int off = 0; off < total; off += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, total - off);

		s->stats->batches++;
		sift_f2_agg_vet_slice(s, NULL, live, tid, SIFT_VET_VM, off, n);
		if (maybe != NULL)
			vet_maybe(s, maybe, tid, off, n);
		if (s->bs.n_active > 0)
			sift_f2_agg_fold_slice(s, views, score, tid, 0, off, n);
	}
}

void
sift_agg_fold_end(SiftAggFold *s)
{
	sift_agg_vet_end(&s->vet);
	sift_f2_agg_scan_end(s);
}
