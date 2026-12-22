/*
 * col/f2/scope/build.c - the build and the refresh of the summaries of a scope (f2_scope.h), for an index and for a sift_table: the part each summary is kept in, the build over the entity parts of the
 * manifest, the refresh of the ones that are not what the parts and the pairs are now, and the blocks of a summary.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/relation.h"
#include "commands/progress.h"
#ifdef SIFT_TESTING
#include "executor/instrument.h"
#endif
#include "miscadmin.h"
#include "pgstat.h"
#include "utils/snapmgr.h"

#include "col/api/predicate.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/scope/scope.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/progress.h"
#include "core/sift.h"
#include "core/tempfile.h"
#include "table/f2/tbl.h"

#include "col/f2/scope/budget.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims_int.h"
#include "col/f2/scope/handoff.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/list_cube.h"
#include "col/f2/scope/map_meas.h"

static void
build_stamps(Relation rel, int ord, const SiftScopeSpec *sp, Snapshot snap, SiftScopeBuildSpec *spec)
{
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};

	StaticAssertStmt(sizeof(SiftConnStamp) <= sizeof(SiftScopeStampImage), "a journal stamp fits the image the summary keeps");
	if (sift_scope_take(rel, ord, snap, stamp) != SIFT_CONN_OK)
		for (int j = 0; j < sift_scope_njournals(sp); j++)
			if (stamp[j].lineage == 0)
				stamp[j] = (SiftConnStamp) {.xmin = snap->xmin};
	for (int j = 0; j < sift_scope_njournals(sp); j++)
		memcpy(&spec->stamps[j], &stamp[j], sizeof(SiftConnStamp));
}

uint64
sift_f2s_build_mem(const SiftF2ScopeCfg *cfg)
{
	return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) >> (cfg->run != NULL && cfg->run->sort_resident);
}

void
sift_f2s_spec_init(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, Snapshot snap, uint64 gen, SiftScopeBuildSpec *spec)
{
	*spec = (SiftScopeBuildSpec) {.map_meas = sc->map_meas,.list_meas = sc->list_meas,.dset_filter_meas = (int16) sc->dset_filter_meas,.scope_ord = sc->ord,.member_leaf = sc->member_leaf,.time_leaf = sc->time_leaf,.ntopk_rings = sc->nrings,
	.schema_hash = store->schema->hash,.mem_budget = sift_f2s_build_mem(sc),.meta_epoch = gen,.topk = sc->topk,.store_l0 = sc->store_l0,.row_filter = sc->predicate != NIL,.legacy_f2 = sift_meta_resolve_minor(rel) < SIFT_F2_FMT_2_3,
	.opt_stream_v2 = (sift_f25_write_allowed() || (sift_f24_ext_write_allowed() && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4))};
	sift_f2s_spec_shape(spec, sc);
	memset(spec->extra_leaf, 0xFF, sizeof(spec->extra_leaf));
	for (int q = 1; q < sc->nrings; q++)
		spec->extra_leaf[q - 1] = (int16) sc->ring_leaf[q - 1];
	for (int d = 0; d < sc->shape.ndims; d++)
		spec->dim_desc[d] = sc->dim_desc[d];
	if (sc->spec != NULL)
		build_stamps(rel, sc->ord, sc->spec, snap, spec);
	if (sc->time_leaf >= 0)
		spec->flags |= SIFT_SMETA_ENTITY_MONTH;
	if (sc->shape.ndsets > 0)
		spec->flags |= SIFT_SMETA_DSETS;
	if (sc->spec != NULL && sift_scope_pairs_multiset(rel, sc->spec))
		spec->flags |= SIFT_SMETA_MULTISET;
}

static bool
is_key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

/* Auto-detect sparse exclusion column (>= 90% NULLs) for Dual Live + Excluded summary */
static int16
detect_dual_excl_leaf(const SiftF2sShapes *shapes, const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	int16		best = -1;
	uint64		best_nonnull = UINT64_MAX;

	for (int i = 0; i < store->ncols; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];
		SiftF2LeafShape sh;
		uint64		nonnull;
		bool		is_ts;

		if (i == cfg->member_leaf || i == cfg->time_leaf || is_key_order_leaf(store, i) ||
			!sift_f2s_kept(store, cfg->spec, i) || !sift_f2s_plain_leaf(d) || d->store != SIFT_COLS_INT)
			continue;
		is_ts = d->type == SIFT_COLT_TIMESTAMPTZ || d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_DATE;
		if (!is_ts && d->type != SIFT_COLT_BOOL)
			continue;
		if (!shapes->direct(shapes->arg, i))
			continue;
		shapes->shape(shapes->arg, i, &sh);
		if (sh.nrows == 0 || sh.nnull == 0)
			continue;
		nonnull = sh.nrows - sh.nnull;
		if (!is_ts && nonnull == 0)
			continue;
		if (nonnull * 100 <= sh.nrows * 10 && (best < 0 || nonnull < best_nonnull))
		{
			best_nonnull = nonnull;
			best = (int16) i;
		}
	}
	return best;
}

/* The order leaves of the rings: the ones of the leaves of the relation that the zones of the parts say are set in enough rows; an integer column only when its zones rise, as a key or a sequence does, not a hash or a measure */
static void
pick_rings(const SiftF2sShapes *shapes, SiftF2ScopeCfg *cfg, const SiftF2Store *store, SiftScopeBuildSpec *spec)
{
	SiftScopeRingCand *cand;
	uint32		n = 0;

	if (cfg->time_leaf < 0 || cfg->explicit_rings)
		return;
	cand = palloc(Max(store->ncols, 1) * sizeof(SiftScopeRingCand));
	for (int i = 0; i < store->ncols; i++)
	{
		const int	kind = sift_f2s_ring_kind(&store->schema->cols[i]);
		SiftScopeRingCand c = {.leaf = (int16) i,.kind = (uint8) kind};
		SiftF2LeafShape sh;

		if (kind == 0 || i == cfg->member_leaf || i == cfg->time_leaf || !sift_f2s_kept(store, cfg->spec, i) || !shapes->direct(shapes->arg, i))
			continue;
		shapes->shape(shapes->arg, i, &sh);
		if (kind == SIFT_RING_KIND_ORDINAL && sh.nrise * 100 < sh.nzones * SIFT_SCOPE_RING_RISING_PCT)
			continue;
		c.nrows = sh.nrows;
		c.nnull = sh.nnull;
		cand[n++] = c;
	}
	cfg->nrings = (int) sift_scope_rings_pick(spec, cand, n);
	for (int q = 1; q < cfg->nrings; q++)
	{
		cfg->ring_leaf[q - 1] = spec->extra_leaf[q - 1];
		cfg->ring_unit[q - 1] = store->schema->cols[cfg->ring_leaf[q - 1]].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
	}
	pfree(cand);
}

int16
sift_f2s_decide(const SiftF2sShapes *shapes, SiftF2ScopeCfg *cfg, const SiftF2Store *store, uint32 cluster, SiftScopeBuildSpec *spec)
{
	int16		excl_leaf;

	pick_rings(shapes, cfg, store, spec);
	spec->flags |= cluster;
	excl_leaf = (spec->store_l0 || spec->row_filter) ? -1 : detect_dual_excl_leaf(shapes, store, cfg);
	if (excl_leaf >= 0)
	{
		spec->flags |= SIFT_SMETA_DUAL_EXCL;
		spec->null_filter_leaf = excl_leaf;
	}
	return excl_leaf;
}

static bool
parts_direct(void *arg, int leaf)
{
	const SiftScopeCursor *scan = arg;

	return !sift_f2s_is_table(scan->store) || !scan->stats[leaf].inexact;
}

static void
parts_shape(void *arg, int leaf, SiftF2LeafShape *sh)
{
	const SiftScopeCursor *scan = arg;

	*sh = scan->stats[leaf].shape;
}

static void
include_zone(SiftScopeLeafStats *st, const SiftZone *z, uint32 rows)
{
	st->shape.nrows += rows;
	st->shape.nnull += z->nnull;
	st->present |= rows > 0 && !(z->flags & SIFT_ZONE_KEY_ALL_ABSENT);
	st->absent |= rows > 0 && !(z->flags & SIFT_ZONE_KEY_ALL_PRESENT);
	if (sift_zone_has_int_range(z))
	{
		if (!st->range || z->min < st->min)
			st->min = z->min;
		if (!st->range || z->max > st->max)
			st->max = z->max;
		st->range = true;
	}
	if (!(z->flags & SIFT_ZONE_NONE))
	{
		st->shape.nzones += st->started;
		st->shape.nrise += st->started && z->min > st->prev;
		st->prev = z->min;
		st->started = true;
	}
}

static void
infer_shapes(SiftScopeCursor *scan, const SiftScopeBuildSpec *spec)
{
	const SiftF2Store *store = scan->store;
	const SiftF2ScopeCfg *cfg = scan->cfg;

	sift_phase_visit(sift_resource_id(scope_build_scan, infer_shapes_visits, count));
	sift_f2s_cursor_begin_pass(scan);
	scan->stats = palloc0_array(SiftScopeLeafStats, store->ncols);
	for (int l = 0; l < store->ncols; l++)
	{
		const SiftColDef *d = &store->schema->cols[l];
		const bool ring = cfg->time_leaf >= 0 && !cfg->explicit_rings && sift_f2s_ring_kind(d) != 0;
		const bool excl = !spec->store_l0 && !spec->row_filter && (d->type == SIFT_COLT_TIMESTAMPTZ ||
			d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_DATE || d->type == SIFT_COLT_BOOL);

		scan->stats[l].dimension = sift_f2s_dim_zones(store, cfg, l);
		scan->stats[l].shape_needed = scan->stats[l].dimension ||
			((ring || excl) && l != cfg->member_leaf && l != cfg->time_leaf && sift_f2s_kept(store, cfg->spec, l));
	}
	for (uint32 i = 0; i < scan->input->nparts; i++)
	{
		SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, i);
		SiftF2ScopeSlot *s = p->s;

		for (int l = 0; l < store->ncols; l++)
			scan->stats[l].inexact |= !sift_f2s_dim_leaf_exact_all(p, l);
		for (uint32 g = 0; g < s->ng; g++)
		{
			const uint32 rows = sift_f2s_slot_gdesc(p, s, g)->nrows;

			for (int l = 0; l < store->ncols; l++)
			{
				SiftScopeLeafStats *st = &scan->stats[l];
				SiftZone	z;

				if (!st->shape_needed)
					continue;
				z = sift_f2s_slot_zone(p, s, l, g);
				include_zone(st, &z, rows);
#ifdef SIFT_TESTING
				scan->dim_zones += st->dimension;
#endif
			}
		}
	}
	sift_f2s_cursor_close(scan);
}

#define CLUSTER_SAMPLE_GRANULES	16

static uint32
distinct_homes(const SiftEntHome *runs, uint32 n)
{
	int64	   *h = palloc(Max(n, 1) * sizeof(int64));
	uint32		u = 0;

	for (uint32 i = 0; i < n; i++)
		h[i] = runs[i].home;
	qsort(h, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		u += i == 0 || h[i] != h[i - 1];
	pfree(h);
	return u;
}

/* STOR[STOR-SCOPE-03]: entity route kept only if granules are clustered (<= max 2 or keys/8 homes) */
static uint32
sift_f2s_clustering(SiftScopeCursor *scan, const SiftScopePairMap *pm)
{
	const uint32 want = sift_spm_cluster_auto(pm);
	const uint32 total = scan->input->granules;
	SiftEntHome *runs;
	uint64		homes = 0;

	sift_phase_visit(sift_resource_id(scope_build_capture, f2s_clustering_visits, count));
	if (want == 0 || total == 0)
		return 0;
	const uint32 step = Max(total / CLUSTER_SAMPLE_GRANULES, 1);
	const uint32 nsample = (total + step - 1) / step;
	const uint64 limit = (uint64) nsample * Max(2, pm->nkeys / 8);

	runs = palloc(sizeof(*runs) << SIFT_GRANULE_ROW_BITS);
	for (uint32 g = 0; g < total; g += step)
	{
		SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, sift_f2s_cursor_find(scan, g));
		const SiftScopeGranSource src = sift_f2s_source(p);

		homes += distinct_homes(runs, src.runs(src.arg, g, runs));
		if (homes > limit)
			break;
	}
	pfree(runs);
	return homes <= limit ? want : 0;
}

void
sift_f2s_prepare_table_build(Relation heap, Relation index)
{
	SiftF2Store *store = sift_f2_store_open(heap);
	const SiftScopeStorage storage = {.base = heap,.summaries = index};
	SiftF2ScopeCfg cfg;

	sift_tbl_f2_flush_all_slabs(heap);
	sift_f2s_storage_cfg(&storage, store, 0, &cfg);
	if (!sift_f2s_table_deltas_clear(heap, store, &cfg))
		sift_tbl_f2_fold_col_deltas(heap, "build a scope index on");
}

bool
sift_f2s_input_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg,
						 const SiftManifestRead *mr, Snapshot snap, SiftScopeInput *input)
{
	SiftScopeCursor scan = {.rel = rel,.store = store,.heap = heap,.cfg = cfg,.snap = snap,.input = input};
	bool		ok = true;

	sift_phase_visit(sift_resource_id(scope_build_scan, f2s_input_buildable_visits, count));
	if (!sift_f2s_is_table(store))
		return true;
	if (cfg->owner == NULL)
	{
		if (input != NULL && input->has_l0)
			return false;
		for (int i = 0; i < mr->n; i++)
			if (sift_part_l0_head(rel, &mr->entries[i]) != InvalidBlockNumber)
				return false;
	}
	scan.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope build check");
	if (input == NULL)
		sift_f2s_capture(&scan, mr, 0);
	for (uint32 i = 0; ok && i < scan.input->nparts; i++)
		ok = sift_f2s_parts_exact(sift_f2s_cursor_part(&scan, i));
	sift_f2s_cursor_close(&scan);
	MemoryContextDelete(scan.cx);
	return ok && (cfg->owner != NULL ? sift_f2s_cfg_deltas_clear(rel, store, cfg, NULL, mr->version)
		: sift_f2s_deltas_clear(rel, store, cfg->ord, mr->version));
}

bool
sift_f2s_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return sift_f2s_input_buildable(heap, rel, store, cfg, mr, snap, NULL);
}

static int
slot_by_part_run(const void *a, const void *b, void *arg)
{
	const SiftF2ScopeSlot *x = &((const SiftF2ScopeSlot *) arg)[*(const int *) a];
	const SiftF2ScopeSlot *y = &((const SiftF2ScopeSlot *) arg)[*(const int *) b];

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	return (x->phys_first > y->phys_first) - (x->phys_first < y->phys_first);
}

/* The rows of one part that its runs (ord, by first granule) cover: the part's own count when they cover it whole, else the rows of each covered granule once */
static uint64
part_runs_rows(SiftF2ScopeParts *p, const int *ord, int n)
{
	const SiftF2ScopeSlot *first = &p->s[ord[0]];
	uint32		ngranules,
				end = 0;
	uint64		rows;
	bool		whole = true;

	sift_phase_visit(sift_resource_id(scope_read_overlay, part_runs_rows_visits, count));
	sift_f2s_part_shape(p->rel, &first->d, (uint32) first->part_id, &ngranules, &rows);
	for (int i = 0; i < n; i++)
	{
		whole &= p->s[ord[i]].phys_first <= end;
		end = Max(end, p->s[ord[i]].phys_first + p->s[ord[i]].ng);
	}
	if (whole && end >= ngranules)
		return rows;
	rows = 0;
	end = 0;
	for (int i = 0; i < n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[ord[i]];

		for (uint32 g = Max(s->phys_first, end); g < s->phys_first + s->ng; g++)
			rows += sift_f2s_slot_gdesc(p, s, g)->nrows;
		end = Max(end, s->phys_first + s->ng);
	}
	return rows;
}

/* The rows the summary covers, each physical granule once: the runs of one part may split it */
uint64
sift_f2s_parts_rows(SiftF2ScopeParts *p)
{
	int		   *ord = palloc(Max(p->n, 1) * sizeof(int));
	uint64		n = p->lazy_extra_rows;

	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_parts_rows_visits, count));
	for (int i = 0; i < p->n; i++)
		ord[i] = i;
	qsort_arg(ord, p->n, sizeof(int), slot_by_part_run, p->s);
	for (int i = 0, j; i < p->n; i = j)
	{
		for (j = i + 1; j < p->n && p->s[ord[j]].part_gen == p->s[ord[i]].part_gen; j++)
			;
		n += part_runs_rows(p, ord + i, j - i);
	}
	pfree(ord);
	return n;
}

static void
scan_progress(uint64 blocks, uint64 rows)
{
	pgstat_progress_update_multi_param(5, (const int[]) {
		PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE,
		PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE
	}, (const int64[]) {PROGRESS_CREATEIDX_PHASE_BUILD, (int64) rows, 0, (int64) blocks, 0});
}

/* Granules share compressed pages. Apportion each part's pages once, independent of worker order. */
void
sift_f2s_granule_done(SiftF2ScopeParts *p, SiftF2ScopeSlot *slot, uint32 g)
{
	const uint32 rows = sift_f2s_slot_gdesc(p, slot, g)->nrows;

	sift_progress_build_rows(rows);
	if (p->sc->report_progress)
	{
		const uint64 pages = SIFT_PAYLOAD_PAGES(slot->d.nbytes);
		const uint64 first = (pages * g + slot->ng - 1) / slot->ng;
		const uint64 blocks = (pages * (g + 1) + slot->ng - 1) / slot->ng - first;

		pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, rows);
		if (blocks > 0)
			pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, blocks);
	}
}

/* The granules of every part summarized by one builder */
static void
build_serial(SiftScopeCursor *scan, int excl_leaf, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan)
{
	MemoryContext cx = CurrentMemoryContext;
	SiftMemTracker *mem = palloc0_object(SiftMemTracker);
	SiftScopeBuild *volatile b = NULL;

	sift_phase_visit(sift_resource_id(scope_build_scan, build_serial_visits, count));
	sift_mem_init_sub(mem, "scope_serial_scan", scan->cx, false, spec->mem_budget);
	PG_TRY();
	{
		b = sift_scope_build_begin(spec, scan->pm);
		sift_f2s_dims_seed(b, dim_plan);
		sift_f2s_scan(scan, b, excl_leaf, dim_plan, 0, scan->input->granules, mem);
#ifdef SIFT_TESTING
		SIFT_SCOPE_NOTE_GRANULE_VISITS(scan->granule_visits);
#endif
		if (sift_maint_step_lock_waiter())
		{
			sift_scope_build_abort(b);
			b = NULL;
		}
		else
		{
			StringInfoData lc_buf = {0};

			sift_f2s_list_cube_attach(scan, b, spec->legacy_f2, excl_leaf, 0, scan->input->granules, 0, 0, &lc_buf);
			if (scan->cfg->report_progress)
				sift_f2_progress_phase(SIFT_F2_PHASE_SCOPE);
			sift_scope_build_end(b, NULL, SIFT_SCOPE_BUILD_STATS);
			if (lc_buf.data != NULL)
				pfree(lc_buf.data);
		}
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scope_build_abort(b);
		sift_mem_end(mem);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	sift_mem_end(mem);
	pfree(mem);
}

static bool
copy_handoff(void *arg, const SiftScopeSection *sec, uint64 off, uint64 len)
{
	ScopeObjectOutput *out = arg;
	SiftHandoffReader *reader = sec->arg;

	return sec->read == sift_handoff_read && sift_scpool_copy_blocks(&out->pool, &reader->lz4, sec->off + off, len);
}

/* The map measures of the whole frontier: a later slice of a staged build adds its keys to the ones the first slice stored */
static void
infer_frontier_maps(const SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	SiftScopeCursor frontier = {.input = unconstify(SiftScopeInput *, scan->input->frontier),.rel = scan->rel,.heap = scan->heap,
		.store = scan->store,.cfg = cfg,.snap = scan->snap,.pm = scan->pm,
		.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope frontier shape")};

	sift_f2s_maps_infer(&frontier, cfg, maps);
	sift_f2s_cursor_close(&frontier);
	MemoryContextDelete(frontier.cx);
}

static SiftManifestScopeRef
build_summary_parts(const SiftScopeStorage *storage, SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftF2ScopePar *par, bool keep_pairs, uint32 flags, SiftPartDesc *summary,
					SiftMemTracker *envelope)
{
	Relation	rel = storage->summaries;
	SiftF2Store *store = scan->store;
	SiftScopePairMap *pm = scan->pm;
	SiftScopeMapMeasures maps = {0};
	SiftScopeListMeasures lists = {0};
	SiftScopeBuildSpec spec;
	SiftScopeDimPlan dim_plan = {0};
	SiftF2sShapes shapes = {scan, parts_direct, parts_shape};
	ScopeObjectOutput out;
	SiftScopeWrite output = {.append = sift_f2s_obj_append, .arg = &out, .borrow = copy_handoff};
	const uint64 started = sift_maint_step_bytes();
	const uint64 gen = 0;
	int16		excl_leaf;
	bool		parallel;
	SiftManifestScopeRef ref;

	if (!sift_f2s_reserve_publication(storage, started))
	{
		sift_f2s_cursor_close(scan);
		return (SiftManifestScopeRef) {0};
	}

	if (scan->input->frontier != NULL)
		infer_frontier_maps(scan, cfg, &maps);
	else if (par == NULL || !sift_f2s_maps_possible(store, cfg) || !sift_f2s_par_maps(par, store, cfg, &maps))
		sift_f2s_maps_infer(scan, cfg, &maps);
	if (sift_maint_step_lock_waiter())
	{
		sift_f2s_cursor_close(scan);
		return (SiftManifestScopeRef) {0};
	}
	sift_f2s_lists_infer(scan, cfg, &lists);
	sift_f2s_spec_init(sift_scope_am_owner(storage), store, cfg, scan->snap, gen, &spec);
	spec.flags |= flags | (cfg->mem != NULL ? SIFT_SMETA_CODED_MEM : 0);
	spec.envelope = envelope;
	infer_shapes(scan, &spec);
#ifdef SIFT_TESTING
	if (cfg->report_progress)
		elog(DEBUG1, "scope summary shapes parts=%u windows=%u max=%u peak=%zu dir=" UINT64_FORMAT " zones=" UINT64_FORMAT " dimensions=" UINT64_FORMAT,
			 scan->opened, scan->windows, scan->max_window, scan->peak, scan->directory_bytes, scan->zone_bytes, scan->dim_zones);
#endif
	excl_leaf = sift_f2s_decide(&shapes, cfg, store, spec.row_filter ? 0 : sift_f2s_clustering(scan, pm), &spec);
	sift_f2s_dims_infer(scan, cfg, &spec, &dim_plan);
#ifdef SIFT_TESTING
	if (cfg->report_progress)
		elog(DEBUG1, "scope summary samples=%u", scan->samples);
#endif
	if (sift_f2s_use_l1_meas_only(rel, &spec.shape))
		spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
	sift_f2s_cursor_close(scan);
	spec.nrows = scan->input->rows;
	spec.source = &scan->source;
#ifdef SIFT_TESTING
	if (cfg->report_progress)
		elog(DEBUG1, "scope inference pid=%d leader=%zu retained=%zu", MyProcPid,
			 MemoryContextMemAllocated(CurrentMemoryContext, true) + GetMemoryChunkSpace(scan->input),
			 GetMemoryChunkSpace(scan->input) + GetMemoryChunkSpace(scan->stats) + MemoryContextMemAllocated(scan->cx, true));
#endif
	sift_progress_build_phase("scan", spec.nrows);
	if (cfg->report_progress)
		scan_progress(scan->input->pages, spec.nrows);
	if (sift_maint_step_lock_waiter())
		return (SiftManifestScopeRef) {0};
	{
		SiftScopeRefreshBudget rbudget;

		sift_f2s_refresh_budget_init(&rbudget, CurrentMemoryContext, spec.mem_budget, &spec);
		sift_f2s_refresh_budget_attach(&rbudget, &out);
		spec.output = &output;
		parallel = par != NULL && sift_f2s_par_build(par, cfg, excl_leaf, &spec, &dim_plan, NULL);
		if (sift_maint_step_lock_waiter())
		{
			sift_f2s_obj_close(&out);
			return (SiftManifestScopeRef) {0};
		}
		if (parallel)
			SIFT_SCOPE_NOTE("parallel", false);
		else
		{
			build_serial(scan, excl_leaf, &spec, &dim_plan);
			SIFT_SCOPE_NOTE("build", true);
		}
		if (sift_maint_step_lock_waiter())
		{
			sift_f2s_obj_close(&out);
			return (SiftManifestScopeRef) {0};
		}
		sift_f2_scope_refreshes.reread_granules += scan->input->granules;
		sift_progress_build_phase("write", 1);
		ref = sift_f2s_write_object(storage, cfg->ord, &out, gen, pm->nkeys, spec.flags, NULL, NULL, keep_pairs, summary, started);
		sift_progress_build_count(1, 1);
	}
	if (parallel && cfg->report_progress && !scan->heap->rd_rel->relispartition)
		pgstat_progress_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
	return ref;
}

/* keep_pairs retains pairs for the validation of a concurrent build to diff. */
static SiftManifestScopeRef
build_storage_summary(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, SiftF2ScopeCfg *cfg,
					  const SiftManifestRead *mr, SiftScopePairMap *pairs, Snapshot snap, bool keep_pairs, uint32 flags, SiftPartDesc *summary)
{
	Relation	owner = sift_scope_am_owner(storage);
	SiftScopeCursor scan = {.rel = storage->base,.heap = heap,.store = store,.cfg = cfg,.snap = snap,
		.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope scan part")};
	SiftF2ScopePar *par;
	SiftManifestScopeRef ref;
	SiftMemTracker envelope;
	bool		load_pairs = pairs == NULL;

	sift_mem_init_sub(&envelope, "scope_summary", CurrentMemoryContext, false, sift_f2s_build_mem(cfg));
	if (!cfg->explicit_rings)
		cfg->nrings = cfg->time_leaf >= 0 ? 1 : 0;
	if (load_pairs)
	{
		cfg->mem = sift_f2s_mem_open(heap, owner, store, cfg, true);
		pairs = sift_f2s_build_pairs(heap, owner, cfg, snap, sift_f2s_key_map(heap, owner, cfg->spec, true));
		pairs->from_btree &= !keep_pairs && summary == NULL;
		cfg->mem = sift_f2s_mem_open(heap, owner, store, cfg, false);
	}
	scan.pm = pairs;
	if (storage->build != NULL && storage->build->am_state != NULL)
		scan.input = storage->build->am_state;
	else
		sift_f2s_capture(&scan, mr, flags);
	sift_f2s_cursor_source(&scan);
	par = sift_f2s_par_begin(storage, heap, cfg, pairs, scan.input, snap,
		sift_f2s_maps_possible(store, cfg) ? sift_f2s_build_mem(cfg) / 8 : 0);
	ref = build_summary_parts(storage, &scan, cfg, par, keep_pairs, flags, summary, &envelope);
	sift_f2s_par_end(par);
	if (load_pairs)
		sift_spm_free(pairs);
	sift_f2s_cursor_close(&scan);
	MemoryContextDelete(scan.cx);
	sift_mem_end(&envelope);
	return ref;
}

static SiftManifestScopeRef
build_summary(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, bool keep_pairs)
{
	const SiftScopeStorage storage = {rel, rel};
	SiftF2ScopeCfg cfg = *base;

	return build_storage_summary(&storage, heap, store, &cfg, mr, NULL, snap, keep_pairs, SIFT_SMETA_L2_ONLY, NULL);
}

SiftManifestScopeRef
sift_scope_storage_build(const SiftScopeStorage *storage, Relation fact, SiftF2Store *store, const SiftF2ScopeCfg *base,
						 const SiftManifestRead *parts, SiftScopePairMap *pairs, Snapshot snap, SiftPartDesc *summary)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftMemTracker mem;
	SiftF2ScopeCfg cfg = *base;
	SiftManifestScopeRef ref;
	const bool	prog = !sift_progress_in_build();
#ifdef SIFT_TESTING
	const BufferUsage start = pgBufferUsage;
	const WalUsage wal = pgWalUsage;
#endif

	sift_mem_init(&mem, "scope_build", cx, false, SIFT_BUDGET_MAINT_MEM, 1, 1);
	if (prog)
		sift_progress_build(storage->summaries, storage->summaries, "scan");
	ref = build_storage_summary(storage, fact, store, &cfg, parts, pairs, snap, false, 0, summary);
	if (prog)
		sift_progress_build_end();
#ifdef SIFT_TESTING
	if (cfg.report_progress)
		elog(DEBUG1, "scope summary pid=%d hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirtied=" INT64_FORMAT " written=" INT64_FORMAT
			 " temp_read=" INT64_FORMAT " temp_written=" INT64_FORMAT " wal=" UINT64_FORMAT,
			 MyProcPid, pgBufferUsage.shared_blks_hit - start.shared_blks_hit, pgBufferUsage.shared_blks_read - start.shared_blks_read,
			 pgBufferUsage.shared_blks_dirtied - start.shared_blks_dirtied, pgBufferUsage.shared_blks_written - start.shared_blks_written,
			 (pgBufferUsage.temp_blks_read - start.temp_blks_read) * BLCKSZ, (pgBufferUsage.temp_blks_written - start.temp_blks_written) * BLCKSZ,
			 pgWalUsage.wal_bytes - wal.wal_bytes);
#endif
	(void) sift_mem_used(&mem);
	sift_mem_end(&mem);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(cx);
	return ref;
}

SiftManifestScopeRef
sift_f2s_build_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	return build_summary(heap, rel, store, base, mr, snap, false);
}

static SiftManifestScopeRef
prebuild_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	return build_summary(heap, rel, store, base, mr, snap, true);
}

/* What one summary takes to build (the parts it opens, the pairs, the object) lives in a context of its own, the reference to the part it wrote is all that stays */
SiftManifestScopeRef
sift_f2s_build_scratch(ScopeBuilder one, Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary"),
				old = MemoryContextSwitchTo(cx);
	SiftManifestScopeRef ref = one(heap, rel, store, base, mr, snap);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	sift_mem_trim_os();
	return ref;
}

/* The live ref (active summary or lineage log) for scope_ord, found without indexing by ord */
static bool
load_live_ref(Relation rel, int ord, SiftManifestScopeRef *out)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);
	bool		found = false;

	for (int i = 0; i < n; i++)
		if (refs[i].scope_ord == ord && (refs[i].flags & SIFT_SCOPEREF_LIVE))
		{
			*out = refs[i];
			found = true;
			break;
		}
	if (refs != NULL)
		pfree(refs);
	return found;
}

static bool
pending(Relation rel, const SiftF2Store *store, int s, uint32 done)
{
	return (done & (1u << s)) == 0 && sift_f2s_supported(rel, store, s);
}

bool
sift_f2_scope_pending(Relation rel, uint32 done)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	for (int s = 0; s < sift_f2s_nscopes(store); s++)
		if (pending(rel, store, s, done))
			return true;
	return false;
}

/* Every supported scope but those of done summarized by one, published under flags in one commit */
static bool
build_all(Relation heap, Relation rel, ScopeBuilder one, uint8 flags, const SiftF2ScopeRun *run, uint32 done)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	SiftManifestRead mr = sift_f2_settled_manifest(rel, &store->spec);
	Snapshot	snap = RegisterSnapshot(GetLatestSnapshot());
	SiftManifestScopeRef *refs = palloc(nscope * sizeof(SiftManifestScopeRef));
	volatile int nrefs = 0;
	volatile bool committed = false;
	bool		replaced = false;
	MemoryContext old_cx = CurrentMemoryContext;

	PG_TRY();
	{
		for (int s = 0; s < nscope; s++)
		{
			SiftF2ScopeCfg sc;

			if (!pending(rel, store, s, done))
				continue;
			sift_f2s_cfg(rel, store, s, &sc);
			sc.run = run;
			refs[nrefs] = sift_f2s_build_scratch(one, heap, rel, store, &sc, &mr, snap);
			refs[nrefs].flags = flags;
			nrefs++;
		}
		replaced = sift_f2s_commit_scopes(rel, refs, nrefs, &committed);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!committed)
		{
			sift_f2s_release_made_quiet(rel, refs, nrefs);
			if (nrefs > 0)
				sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	UnregisterSnapshot(snap);
	return replaced;
}

void
sift_f2_scope_build(Relation heap, Relation rel, uint32 done)
{
	(void) build_all(heap, rel, sift_f2s_build_one, SIFT_SCOPEREF_ACTIVE, &(SiftF2ScopeRun) {.workers = max_parallel_maintenance_workers}, done);
}

void
sift_f2_scope_prebuild(Relation heap, Relation rel, uint32 done)
{
	(void) build_all(heap, rel, prebuild_one, SIFT_SCOPEREF_PREBUILT, &(SiftF2ScopeRun) {.workers = max_parallel_maintenance_workers,.concurrent = true}, done);
}

bool
sift_f2_scope_validate(Relation heap, Relation rel)
{
	return build_all(heap, rel, sift_f2s_validate_one, SIFT_SCOPEREF_ACTIVE, &(SiftF2ScopeRun) {.workers = max_parallel_maintenance_workers,.concurrent = true,.sort_resident = true}, 0);
}

typedef struct ScopeCopy
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	pg_crc32c	crc;
} ScopeCopy;

static void
copy_summary(void *arg, uint64 off, uint64 len, char *out)
{
	ScopeCopy  *copy = arg;

	sift_part_read_section_bytes(copy->rel, copy->part, copy->sec, off, len, out);
	COMP_CRC32C(copy->crc, out, len);
	if (off + len == copy->sec->len)
	{
		FIN_CRC32C(copy->crc);
		if (!(copy->sec->flags & SIFT_SEC_FLAG_NO_CRC) && !EQ_CRC32C(copy->crc, copy->sec->crc32c))
			SIFT_SEG_CORRUPT(copy->rel, copy->part->hdr.part_gen, "Scope section checksum mismatch.");
	}
}

void
sift_f2_scope_move(Relation rel, int ord)
{
	SiftManifestScopeRef expect = {0};
	SiftManifestScopeRef ref = {0};
	volatile bool moved = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (load_live_ref(rel, ord, &expect))
		{
			SiftPart   *part = sift_part_open(rel, expect.header_blk, expect.meta_gen, 0);
			const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
			ScopeCopy	copy;
			SiftSecInput input = {.flags = SIFT_SEC_FLAG_REQUIRED};

			if (sec == NULL)
				sec = sift_part_section(part, SEC_SCOPE_ROOT);
			copy = (ScopeCopy) {.rel = rel,.part = part,.sec = sec};

			if (sec == NULL)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Missing scope section.");
			input.tag = sec->tag;
			if (sec->flags & SIFT_SEC_FLAG_INLINE)
				input.data = sift_part_read_section(rel, part, sec->tag, &input.len);
			else
			{
				INIT_CRC32C(copy.crc);
				input.len = sec->len;
				input.fill = copy_summary;
				input.fill_arg = &copy;
			}
			ref = sift_f2s_write_summary(rel, ord, &input, sift_manifest_new_gen(rel, 1), (uint32) part->hdr.nrows, NULL);
			moved = true;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (moved)
		(void) sift_f2s_commit_scopes_cas(rel, &ref, &expect, 1);
}

bool
sift_f2_scope_move_tail(Relation rel, int ord, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto)
{
	SiftManifestScopeRef cur = {0};
	SiftPartMove mv = {0};
	SiftManifestScopeRef upd;
	volatile bool moved = false;
	bool		applied = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (load_live_ref(rel, ord, &cur) && cur.meta_gen == gen && cur.header_blk == header)
		{
			SiftPart   *part = sift_part_open(rel, cur.header_blk, cur.meta_gen, 0);

			if (!part->is_packed && part->remote == NULL)
			{
				sift_f2s_unnamed_written(rel);
				mv = sift_part_move_tail(rel, part, cut, to, nto);
				moved = true;
			}
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (!moved)
	{
		if (nto > 0)
			sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
		return false;
	}
	upd = cur;
	upd.header_blk = mv.header_blk;
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = &upd,.nupdate_scopes = 1,.expect_scopes = &cur,.scope_applied = &applied,
		.release = mv.freed,.nrelease = mv.nfreed});
	if (!applied)
		sift_fsm_release(rel, mv.made, mv.nmade, InvalidFullTransactionId);
	else if (cur.flags & SIFT_SCOPEREF_LINEAGE)
		sift_transform_root_cache_repoint(rel, &cur, &upd);
	sift_f2s_unnamed_named(rel);
	return applied;
}
