#include "postgres.h"

#include <float.h>
#include "core/bounds.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "utils/hsearch.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "core/catmemo.h"
#include "core/dispatch.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/steps.h"
#include "core/compat.h"
#include "access/reloptions.h"
#include "catalog/index.h"
#include "commands/vacuum.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"

#include "col/api/rel.h"
#include "col/f2/build/par.h"
#include "col/f2/derived/derived.h"
#include "utils/builtins.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/am.h"
#include "col/f2/proj/proj.h"
#include "col/f2/vacuum/run.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/progress.h"
#include "core/inspect.h"
#include "core/progress.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"
#include "core/subxact.h"
#include "table/utility/build.h"
#include "table/utility/validate.h"

static const SiftDerivedOptions *
derived_options(Relation index)
{
	static const SiftDerivedOptions defaults = {.refresh = SIFT_DERIVED_ASYNC, .delay = -1, .threshold = -1, .scale = -1};

	return index->rd_options != NULL ? (const SiftDerivedOptions *) index->rd_options : &defaults;
}

SiftRefreshPolicy
sift_derived_policy(Relation index, uint64 live, uint64 dirty)
{
	const SiftDerivedOptions *o = derived_options(index);
	int threshold = o->threshold < 0 ? sift_derived_refresh_threshold : o->threshold;
	double scale = o->scale < 0 ? sift_derived_refresh_scale_factor : o->scale;

	return (SiftRefreshPolicy) {.dirty = dirty, .trigger = threshold + scale * live,
		.delay_ms = o->delay < 0 ? sift_derived_refresh_delay : o->delay};
}

const char *
sift_derived_base_name(Relation index)
{
	const SiftDerivedOptions *opts = derived_options(index);
	const char *base = GET_STRING_RELOPTION(opts, base);

	return base != NULL && strcmp(base, "auto") != 0 ? base : NULL;
}

bool
sift_derived_async_build(Relation index)
{
	return derived_options(index)->populate != 0;
}

SiftDerivedRefresh
sift_derived_refresh_mode(Relation index)
{
	return derived_options(index)->refresh;
}

static void
validate_base(const char *value)
{
	(void) sift_derived_base_names(value);
}

bytea *
sift_derived_parse_options(Datum opts, bool validate, relopt_kind kind, int size, const relopt_parse_elt *tab, int n)
{
	SiftDerivedOptions *o = build_reloptions(opts, validate, kind, size, tab, n);

	if (validate && o && o->scale < 0 && o->scale != -1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("refresh_scale_factor must be -1 or between 0 and 1")));
	return (bytea *) o;
}

relopt_kind
sift_derived_register_options(void)
{
	static relopt_enum_elt_def populate[] = {
		{"sync", 0}, {"async", 1}, {NULL, 0}
	};
	static relopt_enum_elt_def refresh[] = {
		{"async", SIFT_DERIVED_ASYNC}, {"vacuum", SIFT_DERIVED_VACUUM}, {"manual", SIFT_DERIVED_MANUAL}, {NULL, 0}
	};
	relopt_kind derived_relopt_kind = add_reloption_kind();

	sift_maint_register_options(derived_relopt_kind);
	add_int_reloption(derived_relopt_kind, "refresh_delay", "Refresh delay in ms", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
	add_int_reloption(derived_relopt_kind, "refresh_threshold", "Minimum dirty rows", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
	add_real_reloption(derived_relopt_kind, "refresh_scale_factor", "Live row fraction", -1, -1, 1, ShareUpdateExclusiveLock);

	add_string_reloption(derived_relopt_kind, "base", "Covering columnar base index", "auto", validate_base, ShareUpdateExclusiveLock);
	add_enum_reloption(derived_relopt_kind, "populate", "Initial population policy", populate, 0, NULL, ShareUpdateExclusiveLock);
	add_enum_reloption(derived_relopt_kind, "refresh", "Refresh policy", refresh, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock);
	return derived_relopt_kind;
}

const SiftDerivedOps *
sift_derived_ops(Relation index)
{
	switch (sift_derived_kind(index->rd_rel->relam))
	{
		case SIFT_AM_PROJ:
			return &sift_proj_derived_ops;
		case SIFT_AM_PREAGG:
			return &sift_preagg_derived_ops;
		case SIFT_AM_SCOPE:
			return &sift_scope_derived_ops;
		default:
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("unsupported derived index access method %u", index->rd_rel->relam),
							errhint("Use an implemented derived index access method.")));
			return NULL;
	}
}

uint32
sift_derived_part_id(Relation index)
{
	return sift_derived_kind(index->rd_rel->relam) == SIFT_AM_SCOPE ? 0 : SIFT_PROJ_PART_ID;
}

static bool
derived_validate_spec(Relation heap, Relation index, const SiftDerivedBase *base, bool creating, bool async_build)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const void *spec;

	if (ops->validate != NULL)
		return ops->validate(index, base, creating);
	spec = ops->prepare(heap, index, base, creating);
	if (spec != NULL && async_build && ops->kind == SIFT_AM_PREAGG)
	{
		const SiftPreaggIndexSpec *preagg = spec;

		if (preagg->lookup.decl != NULL)
		{
			SiftDerivedListBuildView view = sift_derived_list_prepare_on(&preagg->lookup, false);

			sift_derived_list_view_end(&view);
		}
	}
	return spec != NULL;
}

bool
sift_maintenance_option(const char *name)
{
	return strcmp(name, "maintenance_enabled") == 0 || strcmp(name, "maintenance_cost_delay") == 0 ||
		strcmp(name, "maintenance_wal_rate") == 0 || strcmp(name, "refresh_delay") == 0 ||
		strcmp(name, "refresh_threshold") == 0 || strcmp(name, "refresh_scale_factor") == 0;
}

void
sift_derived_alter_options(Relation heap, Relation index, bool rebind, bool tuning)
{
	if (tuning)
	{
		if (sift_derived_allows_async_refresh(index))
			sift_derived_request_delayed(index);
		return;
	}
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = rebind ? sift_derived_choose_base(heap, index, NIL, true, false) : sift_derived_bind(heap, index);

	if (base.rel != NULL)
	{
		(void) derived_validate_spec(heap, index, &base, true, false);
		sift_derived_depend(index, old, base.rel);
		sift_derived_base_close(&base, heap);
	}
	sift_derived_request(index);
}

List *
sift_derived_drop_bases(Relation heap, List *drop, bool concurrent)
{
	List *changed = NIL;

	foreach_oid(oid, RelationGetIndexList(heap))
	{
		Oid         old;
		Relation    index;

		if (!sift_am_oid_is_derived(sift_relid_relam(oid)) || list_member_oid(drop, oid))
			continue;
		old = sift_derived_base_oid(heap, oid);
		if (!list_member_oid(drop, old))
			continue;
		index = index_open(oid, AccessShareLock);
		if (sift_derived_base_name(index) == NULL)
		{
			SiftDerivedBase base = sift_derived_choose_base(heap, index, drop, false, false);

			if (base.rel != NULL && derived_validate_spec(heap, index, &base, false, false))
			{
				sift_derived_depend(index, old, base.rel);
				if (concurrent)
					changed = lappend(changed, list_make2_oid(oid, RelationGetRelid(base.rel)));
				else
					sift_derived_request(index);
			}
			sift_derived_base_close(&base, heap);
		}
		index_close(index, AccessShareLock);
	}
	return changed;
}

void
sift_derived_restore_bases(Relation heap, Relation base, List *changed)
{
	foreach_ptr(List, binding, changed)
	{
		Oid oid = linitial_oid(binding);
		Oid replacement = lsecond_oid(binding);

		if (sift_derived_base_oid(heap, oid) == replacement)
		{
			Relation index = index_open(oid, AccessShareLock);

			sift_derived_depend(index, replacement, base);
			index_close(index, AccessShareLock);
		}
	}
}

void
sift_derived_renamed_base(Relation heap, Oid base)
{
	const char *name = sift_rel_name(base);

	foreach_oid(oid, RelationGetIndexList(heap))
	{
		Relation index;
		const char *option;

		if (!sift_am_oid_is_derived(sift_relid_relam(oid)) || sift_derived_base_oid(heap, oid) != base)
			continue;
		index = index_open(oid, ShareUpdateExclusiveLock);
		option = sift_derived_base_name(index);
		if (option != NULL)
		{
			const bool qualified = list_length(sift_derived_base_names(option)) == 2 || strcmp(name, "auto") == 0;
			const char *schema = qualified ? sift_namespace_name(get_rel_namespace(base)) : NULL;

			sift_col_set_option(index, "base", quote_qualified_identifier(schema, name));
		}
		index_close(index, NoLock);
	}
}

static bool
aminsert(Relation index, Datum *values, bool *isnull, ItemPointer tid,
		 Relation heap, IndexUniqueCheck check, bool unchanged, IndexInfo *info)
{
	return false;
}

static void
populate_index(Relation heap, Relation index, const SiftDerivedBase *base, bool sync, const IndexInfo *info)
{
	if (sync)
		sift_progress_build(info->ii_Concurrent ? index : heap, index, "scan");
	(void) sift_derived_refresh(heap, index, base, sync, info, NULL);
	sift_fsm_meta_pool_drain(index);
	sift_fsm_mark_clean_init(index);
	(void) sift_fsm_tail_shrink(index, false);
	if (sync)
		sift_progress_build_end();
}

void
sift_derived_refresh_now(Relation heap, Relation index)
{
	SiftDerivedBase base = sift_derived_bind(heap, index);

	(void) sift_derived_refresh(heap, index, &base, !sift_derived_async_build(index), NULL, NULL);
	sift_derived_base_close(&base, heap);
}

/* Journal setup must commit before the scan: writers learn about new journals at relcache invalidation. */
static void
concurrent_scan(Relation heap, Relation index, const SiftDerivedOps *ops)
{
	ops->prepare_concurrent_scan(heap, index);
	if (!sift_derived_async_build(index) && !sift_tbl_defer_derived_build(RelationGetRelid(index)))
	{
		SiftDerivedBase base = sift_derived_bind(heap, index);
		IndexInfo  *info = BuildIndexInfo(index);

		info->ii_Concurrent = true;
		info->ii_ParallelWorkers = plan_create_index_workers(RelationGetRelid(heap), RelationGetRelid(index));
		populate_index(heap, index, &base, true, info);
		sift_derived_base_close(&base, heap);
	}
}

static IndexBulkDeleteResult *
ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *state)
{
	if (info->report_progress)
	{
		const SiftDerivedOps *ops = sift_derived_ops(info->index);
		bool		custom = sift_concurrent_validation_start(info->heaprel, info->index);

		if (ops->prepare_concurrent_scan != NULL)
			concurrent_scan(info->heaprel, info->index, ops);
		if (custom)
			sift_concurrent_validation_arm(info->heaprel);
	}
	return stats;
}

static void
owed_refresh(Relation index, const void *arg pg_attribute_unused(), int message_level pg_attribute_unused())
{
	(void) sift_derived_step(RelationGetRelid(index));
}

typedef struct DerivedVacuumCheckCtx
{
	Relation	heap;
	Relation	index;
	bool		needed;
} DerivedVacuumCheckCtx;

static void
derived_vacuum_check_cb(void *arg)
{
	DerivedVacuumCheckCtx *ctx = arg;

	ctx->needed = sift_derived_needs_refresh(ctx->heap, ctx->index);
}

typedef struct DerivedVacuumStepCtx
{
	Oid			indexoid;
} DerivedVacuumStepCtx;

static void
derived_vacuum_step_cb(void *arg)
{
	(void) sift_derived_step(((const DerivedVacuumStepCtx *) arg)->indexoid);
}

typedef struct DerivedMetaRowsCtx
{
	Relation	index;
	uint64		total_rows;
} DerivedMetaRowsCtx;

static void
derived_meta_rows_cb(void *arg)
{
	DerivedMetaRowsCtx *ctx = arg;

	ctx->total_rows = sift_col_meta_read(ctx->index).total_rows;
}

static IndexBulkDeleteResult *
amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats)
{
	Relation    index = info->index;
	bool		skipped;
	DerivedMetaRowsCtx mctx = {.index = index, .total_rows = 0};

	if (info->analyze_only)
		return stats;
	skipped = sift_quarantine_skips(index, SIFT_SKIP_VACUUM);
	if (!skipped && sift_derived_refresh_mode(index) != SIFT_DERIVED_MANUAL)
	{
		DerivedVacuumCheckCtx ctx = {.heap = info->heaprel, .index = index, .needed = false};
		ErrorData  *e = sift_run_in_subxact(derived_vacuum_check_cb, &ctx, NULL, NULL, 0);

		if (e != NULL)
		{
			sift_subxact_warn_free(e, "derived index \"%s\" could not be checked during vacuum cleanup",
								   RelationGetRelationName(index));
			if (!sift_index_quarantined(index) && sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC && sift_maint_here_available())
				sift_derived_request_delayed(index);
		}
		else if (ctx.needed)
		{
			if (sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC && sift_maint_here_available())
				sift_derived_request_delayed(index);
			else if (!sift_vacuum_defer(info, owed_refresh, NULL))
			{
				DerivedVacuumStepCtx sctx = {.indexoid = RelationGetRelid(index)};
				ErrorData  *se = sift_run_in_subxact(derived_vacuum_step_cb, &sctx, NULL, NULL, 0);

				if (se != NULL)
					sift_subxact_warn_free(se, "derived index \"%s\" could not be refreshed during vacuum cleanup",
										   RelationGetRelationName(index));
			}
		}
	}
	if (stats == NULL)
		stats = palloc0(sizeof(*stats));
	if (!skipped && !sift_index_quarantined(index))
	{
		ErrorData  *me = sift_run_in_subxact(derived_meta_rows_cb, &mctx, NULL, NULL, 0);

		if (me != NULL)
			sift_subxact_warn_free(me, "derived index \"%s\" metadata could not be read during vacuum cleanup",
								   RelationGetRelationName(index));
	}
	stats->num_pages = RelationGetNumberOfBlocks(index);
	stats->num_index_tuples = mctx.total_rows;
	stats->estimated_count = true;
	return stats;
}

static bool
derived_validate(Oid opclassoid)
{
	return true;
}

static IndexBuildResult *
ambuild(Relation heap, Relation index, IndexInfo *info)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = OidIsValid(old) && old != RelationGetRelid(heap) ? sift_derived_bind(heap, index) : (SiftDerivedBase) {0};
	IndexBuildResult *result = palloc0(sizeof(*result));
	bool        sync = !sift_derived_async_build(index);

	if (info->ii_Concurrent)
		sift_concurrent_validation_remember(heap, index, NULL);

#ifdef SIFT_TESTING
	sift_f2_build_stats_reset();
#endif
	sift_f2_progress_parts(index, 0, 0);
	sift_f2_progress_heap(heap);
	if (base.rel == NULL)
		base = sift_derived_choose_base(heap, index, NIL, true, true);
	(void) derived_validate_spec(heap, index, &base, true, !sync);
	if (ops->prepare_build != NULL)
		ops->prepare_build(heap, index, info);
	sift_derived_depend(index, old, base.rel);
	sift_col_meta_init(index, ops->kind, SIFT_F21_DERIVED_INDEX, 0, 0);
	if (!sift_tbl_defer_derived_build(RelationGetRelid(index)) &&
		(!sync || !info->ii_Concurrent || ops->prepare_concurrent_scan == NULL))
		populate_index(heap, index, &base, sync, info);
	result->heap_tuples = -1;
	if (!sync && sift_async_maintenance && sift_maint_workers_disabled())
		ereport(WARNING,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("asynchronous population of derived index \"%s\" has no maintenance workers",
						RelationGetRelationName(index)),
				 errhint("Set sift.max_maint_workers above zero or run sift.maintain().")));
	if (sync)
		result->index_tuples = sift_col_meta_read(index).total_rows;
	else if (!info->ii_Concurrent)
		sift_derived_request(index);
	sift_maint_clear_job_err(sift_maint_table(), MyDatabaseId, RelationGetRelid(index), SIFT_MK_DERIVED_REFRESH);
	sift_tbl_track_reindex_build(RelationGetRelid(index), info->ii_Concurrent);
	sift_derived_base_close(&base, heap);
	return result;
}

static void
ambuildempty(Relation index)
{
	sift_col_meta_init_fork(index, sift_derived_kind(index->rd_rel->relam), SIFT_F21_DERIVED_INDEX, 0, 0);
}

static void
derived_costestimate(PlannerInfo *root, IndexPath *path, double loop_count, Cost *indexStartupCost,
					 Cost *indexTotalCost, Selectivity *indexSelectivity, double *indexCorrelation, double *indexPages)
{
	*indexStartupCost = *indexTotalCost = 1.0e10;
	*indexSelectivity = 1.0;
	*indexCorrelation = 0.0;
	*indexPages = 1.0;
}

static IndexScanDesc
derived_ambeginscan(Relation index, int nkeys, int norderbys)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
					errmsg("derived indexes are scanned by Sift custom plan nodes"),
					errhint("Query the base table directly so the Sift planner can select this index.")));
	pg_unreachable();
}

static void
derived_amrescan(IndexScanDesc scan, ScanKey keys, int nkeys, ScanKey orderbys, int norderbys)
{
}

static void
derived_amendscan(IndexScanDesc scan)
{
}

IndexAmRoutine *
sift_derived_routine(const SiftDerivedOps *ops)
{
	IndexAmRoutine *am = makeNode(IndexAmRoutine);

	am->amcanorder = ops->ordered;
	am->amcanmulticol = true;
	am->amcaninclude = ops->include;
	am->amsummarizing = !ops->include;
	am->amcanbuildparallel = ops->parallel;
	am->amusemaintenanceworkmem = true;
	am->ambuild = ambuild;
	am->ambuildempty = ambuildempty;
	am->ambuildphasename = sift_f2_ambuildphasename;
	am->aminsert = aminsert;
	am->ambulkdelete = ambulkdelete;
	am->amvacuumcleanup = amvacuumcleanup;
	am->amcostestimate = derived_costestimate;
	am->amoptions = ops->options;
	am->amvalidate = derived_validate;
	am->ambeginscan = derived_ambeginscan;
	am->amrescan = derived_amrescan;
	am->amendscan = derived_amendscan;
	return am;
}

void
sift_derived_request(Relation index)
{
	if (!sift_derived_allows_async_refresh(index))
	{
		SiftMaintShmem *m = sift_maint_table();

		if (m != NULL)
			sift_maint_rel_purge(m, MyDatabaseId, RelationGetRelid(index));
		return;
	}
	(void) sift_f2_maint_wake(index, SIFT_MK_DERIVED_REFRESH, 0, NULL);
}

/* The rows a subtransaction changed: an abort takes them back, a commit reparents them to its parent */
typedef struct DerivedRows
{
	SubTransactionId sub;
	int			changes;
	uint64		n;
} DerivedRows;

/* What a transaction changed in one base: zero-row physical changes stay, row changes follow their subtransaction */
typedef struct DerivedRequest
{
	Oid			base;
	int			changes;
	bool		journal;
	List	   *rows;
} DerivedRequest;

static HTAB *base_requests;

#define DERIVED_DEPS_MEMO_N	16
#define DERIVED_DEPS_MAX	16

typedef struct DerivedDepsMemo
{
	Oid			base;
	uint64		gen;
	int			n;
	Oid			deps[DERIVED_DEPS_MAX];
} DerivedDepsMemo;

static DerivedDepsMemo derived_deps_memo[DERIVED_DEPS_MEMO_N];
static SiftCatMemo derived_deps_ring = SIFT_CATMEMO_SYSCACHES(RELOID, INDEXRELID);

#ifdef SIFT_TESTING
static uint64 derived_deps_scans;
static uint64 derived_deps_hits;

PG_FUNCTION_INFO_V1(sift_test_derived_deps_stats);

Datum
sift_test_derived_deps_stats(PG_FUNCTION_ARGS)
{
	char	   *res = psprintf(UINT64_FORMAT "|" UINT64_FORMAT, derived_deps_scans, derived_deps_hits);

	if (PG_GETARG_BOOL(0))
		derived_deps_scans = derived_deps_hits = 0;
	PG_RETURN_TEXT_P(cstring_to_text(res));
}
#endif

static void
reset_base_requests(void *arg pg_attribute_unused())
{
	base_requests = NULL;
}

static void
drop_aborted_rows(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(col_derived_demand, aborted_rows_visits, count));
	HASH_SEQ_STATUS scan;
	DerivedRequest *req;

	if (base_requests == NULL || (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB))
		return;
	hash_seq_init(&scan, base_requests);
	while ((req = hash_seq_search(&scan)) != NULL)
		foreach_ptr(DerivedRows, r, req->rows)
		{
			if (event == SUBXACT_EVENT_ABORT_SUB && r->sub >= mySubid)
				req->rows = foreach_delete_current(req->rows, r);
			else if (event == SUBXACT_EVENT_COMMIT_SUB && r->sub == mySubid)
				r->sub = parentSubid;
		}
}

static bool
derived_uses_lookup(Relation index)
{
	SiftAmKind kind = sift_derived_kind(index->rd_rel->relam);
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;

	return kind == SIFT_AM_PREAGG && opt != NULL && opt->list_lookup != 0;
}

typedef struct DerivedBuildingCtx
{
	Relation	index;
	bool		building;
} DerivedBuildingCtx;

static void
derived_is_building_cb(void *arg)
{
	DerivedBuildingCtx *ctx = arg;
	SiftDerivedLinkHeader header;
	SiftColMetaPageData meta;
	bool		guarded = sift_horizon_read_guard(ctx->index);

	meta = sift_col_meta_read(ctx->index);
	sift_derived_ledger_first(ctx->index, &meta, &header, NULL);
	sift_horizon_read_unguard(ctx->index, guarded);
	ctx->building = header.derived_state == 0 || header.derived_state == SIFT_DERIVED_BUILDING;
}

static bool
derived_is_building(Relation index)
{
	DerivedBuildingCtx ctx = {.index = index, .building = false};
	ErrorData  *e = sift_run_in_subxact(derived_is_building_cb, &ctx, NULL, NULL, 0);

	if (e != NULL)
	{
		sift_subxact_warn_free(e, "derived index \"%s\" could not be inspected while queueing refresh",
							   RelationGetRelationName(index));
		return false;
	}
	return ctx.building;
}

bool
sift_derived_allows_async_refresh(Relation index)
{
	return sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC ||
		(sift_derived_async_build(index) && derived_is_building(index));
}

void
sift_derived_request_delayed(Relation index)
{
	if (sift_derived_async_build(index) && derived_is_building(index))
		sift_derived_request(index);
	else if (sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC)
	{
		SiftRefreshPolicy policy = sift_derived_policy(index, 0, 0);

		policy.trigger = DBL_MAX;
		sift_f2_queue_refresh(index, InvalidOid, policy);
	}
}

static void
request_derived_index(Relation base, Oid oid, int changes, uint64 dirty, uint64 *live, bool *have_live)
{
	const bool	compressed = (changes & SIFT_BASE_COMPRESSED) != 0;
	const bool	wake = compressed || dirty > 0 || (changes & SIFT_BASE_L0_PUBLISHED) != 0;
	Relation	index = sift_try_index_open_nowait(oid, AccessShareLock, NULL);

	if (index == NULL)
		return;
	if (index->rd_index->indisvalid && index->rd_index->indisready &&
		(compressed || !derived_uses_lookup(index)))
	{
		if (wake && sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC)
		{
			if (compressed && !*have_live)
			{
				SiftColMetaPageData meta = sift_col_meta_read(base);

				*live = meta.total_rows - meta.total_dead;
				*have_live = true;
			}
			SiftRefreshPolicy policy = sift_derived_policy(index, *live, dirty);

			if (!compressed)
				policy.trigger = DBL_MAX;
			sift_maint_rel_obs_note_trigger(MyDatabaseId, oid, compressed ? SIFT_DTRIG_BASE_DV : SIFT_DTRIG_BASE_L0);
			sift_f2_queue_refresh(index, RelationGetRelid(base), policy);
		}
		else if (sift_derived_async_build(index) && derived_is_building(index))
		{
			sift_maint_rel_obs_note_trigger(MyDatabaseId, oid, compressed ? SIFT_DTRIG_BASE_DV : SIFT_DTRIG_BASE_L0);
			sift_derived_request(index);
		}
	}
	relation_close(index, AccessShareLock);
}

void
sift_derived_queue_change(Relation base, SiftBaseChange change, SubTransactionId sub, uint64 rows, bool journal)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, derived_queue_change_visits, count));
	Oid key = RelationGetRelid(base);
	DerivedRequest *req;
	DerivedRows *last;
	bool found;

	if (base->rd_rel->relpersistence == RELPERSISTENCE_TEMP || IsParallelWorker() || !sift_maint_here_available())
		return;
	if (base_requests == NULL)
	{
		static MemoryContextCallback cleanup = {.func = reset_base_requests};
		static bool registered;
		HASHCTL ctl = {.keysize = sizeof(key),.entrysize = sizeof(DerivedRequest),.hcxt = TopTransactionContext};

		base_requests = hash_create("sift derived base requests", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		MemoryContextRegisterResetCallback(TopTransactionContext, &cleanup);
		if (!registered)
			sift_subxact_callback(drop_aborted_rows, NULL);
		registered = true;
	}
	req = hash_search(base_requests, &key, HASH_ENTER, &found);
	if (!found)
		*req = (DerivedRequest) {.base = key};
#ifdef SIFT_TESTING
	sift_derived_request_keys += !found;
#endif
	if (journal)
		req->journal = true;
	else if (rows == 0)
		req->changes |= change;
	if (rows == 0)
		return;
	sift_xact_touch();
	last = req->rows != NIL ? llast(req->rows) : NULL;
	if (last != NULL && last->sub == sub)
	{
		last->changes |= change;
		last->n += rows;
	}
	else
	{
		MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);

		last = palloc(sizeof(DerivedRows));
		*last = (DerivedRows) {sub, journal ? 0 : change, rows};
		req->rows = lappend(req->rows, last);
		MemoryContextSwitchTo(old);
	}
}

void
sift_derived_request_for_base_part(Relation base, SiftBaseChange change, uint64 dirty)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_request_for_base_part_visits, count));
	sift_derived_queue_change(base, change, GetCurrentSubTransactionId(), dirty, false);
}

void
sift_derived_request_for_base(Relation base)
{
	sift_derived_request_for_base_part(base, SIFT_BASE_COMPRESSED, 0);
}

typedef struct DerivedFlushCtx
{
	int			changes;
	uint64		dirty;
	uint64		live;
	bool		have_live;
} DerivedFlushCtx;

static void
request_derived_cb(Relation base, Oid oid, void *arg)
{
	DerivedFlushCtx *ctx = arg;

	request_derived_index(base, oid, ctx->changes, ctx->dirty, &ctx->live, &ctx->have_live);
}

static bool
visit_derived_deps(Relation base, void (*cb)(Relation base, Oid oid, void *arg), void *arg)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, visit_derived_deps_visits, count));
	const bool	is_index = base->rd_rel->relkind == RELKIND_INDEX;
	const Oid	baseoid = RelationGetRelid(base);
	const uint64 gen = sift_catmemo_begin(&derived_deps_ring);
	Oid			deps[DERIVED_DEPS_MAX];
	int			ndeps = 0;
	int			hit = -1;

	if (is_index && (!base->rd_index->indisvalid || !base->rd_index->indisready))
		return false;
	for (int i = 0; i < DERIVED_DEPS_MEMO_N; i++)
		if (derived_deps_memo[i].base == baseoid && derived_deps_memo[i].gen == gen)
		{
			hit = i;
			break;
		}
	if (hit >= 0)
	{
#ifdef SIFT_TESTING
		derived_deps_hits++;
#endif
		ndeps = derived_deps_memo[hit].n;
		if (ndeps > 0 && cb != NULL)
			memcpy(deps, derived_deps_memo[hit].deps, (size_t) ndeps * sizeof(*deps));
		if (cb != NULL)
			for (int i = 0; i < ndeps; i++)
				cb(base, deps[i], arg);
		return ndeps > 0;
	}
#ifdef SIFT_TESTING
	derived_deps_scans++;
#endif
	{
		DerivedDepsMemo m = {.base = baseoid, .gen = gen, .n = 0};
		Relation	heap = is_index ? table_open(sift_rel_must_exist(base->rd_index->indrelid), AccessShareLock) : base;
		List	   *indexes = RelationGetIndexList(heap);
		bool		overflow = false;
		SIFT_LINEAR_WALK(walk, list_length(indexes));

		foreach_oid(oid, indexes)
		{
			SIFT_WALK_STEP(walk);
			if (sift_am_oid_is_derived(sift_relid_relam(oid)) && sift_derived_base_oid(heap, oid) == baseoid)
			{
				if (m.n < DERIVED_DEPS_MAX)
					m.deps[m.n++] = oid;
				else
					overflow = true;
				if (cb != NULL)
					cb(base, oid, arg);
			}
		}
		list_free(indexes);
		if (is_index)
			table_close(heap, AccessShareLock);
		if (!overflow && sift_catmemo_valid(&derived_deps_ring, gen))
			derived_deps_memo[SIFT_CATMEMO_SLOT(derived_deps_ring, DERIVED_DEPS_MEMO_N)] = m;
		return m.n > 0;
	}
}

bool
sift_derived_base_has_derived(Relation base)
{
	return visit_derived_deps(base, NULL, NULL);
}

typedef struct BaseAlterCheckCtx
{
	Relation	heap;
} BaseAlterCheckCtx;

static void
check_base_alter_cb(Relation base, Oid oid, void *arg)
{
	BaseAlterCheckCtx *ctx = arg;
	Relation	derived = index_open(oid, AccessShareLock);
	const SiftDerivedOps *ops = sift_derived_ops(derived);
	SiftDerivedBase candidate = sift_derived_bound(ctx->heap, derived, base);
	const char *why = NULL;

	if (candidate.rel == NULL)
		why = "the new base definition no longer covers the derived index";
	else if (ops->base_error != NULL)
		why = ops->base_error(ctx->heap, derived, &candidate);
	else if (ops->prepare != NULL)
	{
		if (ops->prepare(ctx->heap, derived, &candidate, false) == NULL)
			why = "the new base definition does not satisfy the derived index requirements";
	}
	else if (ops->validate != NULL)
	{
		if (!ops->validate(derived, &candidate, false))
			why = "the new base definition does not satisfy the derived index requirements";
	}
	if (candidate.leaf != NULL)
	{
		pfree(candidate.leaf);
		candidate.leaf = NULL;
	}
	bms_free(candidate.required);
	if (why != NULL)
	{
		char	   *dname = pstrdup(RelationGetRelationName(derived));

		index_close(derived, AccessShareLock);
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
				 errmsg("cannot alter index \"%s\": dependent index \"%s\" is incompatible with the new definition",
						RelationGetRelationName(base), dname),
				 errdetail("%s", why)));
	}
	index_close(derived, AccessShareLock);
}

void
sift_derived_check_base_alter(Relation heap, Relation base)
{
	BaseAlterCheckCtx ctx = {.heap = heap};

	(void) visit_derived_deps(base, check_base_alter_cb, &ctx);
}

/* By pre-commit the stages have drained and the writers have released their part locks. */
void
sift_derived_flush_requests(void)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_flush_requests_visits, count));
	HASH_SEQ_STATUS scan;
	DerivedRequest *req;

	if (base_requests == NULL)
		return;
	PushActiveSnapshot(GetTransactionSnapshot());
	hash_seq_init(&scan, base_requests);
	while ((req = hash_seq_search(&scan)) != NULL)
	{
		Relation base = try_relation_open(req->base, AccessShareLock);

		if (base == NULL)
			continue;
		if (req->journal)
			sift_preagg_request_lookup(base);
		int			changes = req->changes;
		uint64		dirty = 0;

		foreach_ptr(DerivedRows, r, req->rows)
		{
			changes |= r->changes;
			dirty += r->n;
		}
		if (changes)
		{
			DerivedFlushCtx ctx = {.changes = changes, .dirty = dirty};

			(void) visit_derived_deps(base, request_derived_cb, &ctx);
		}
		relation_close(base, AccessShareLock);
	}
	PopActiveSnapshot();
}

bool
sift_derived_quarantine_guard(Relation index, SiftSubxactFn fn, void *arg,
							  MemoryContext run_cx, const char *what)
{
	ErrorData  *e;

	if (sift_index_quarantined(index))
	{
		sift_quarantine_planned(index);
		return false;
	}
	if (sift_on_corruption != SIFT_ON_CORRUPTION_QUARANTINE || IsInParallelMode())
	{
		MemoryContext old = run_cx != NULL ? MemoryContextSwitchTo(run_cx) : NULL;

		fn(arg);
		if (old != NULL)
			MemoryContextSwitchTo(old);
		return true;
	}
	e = sift_run_in_subxact(fn, arg, run_cx, CurrentMemoryContext, 0);
	if (e != NULL)
	{
		SiftAmKind	am = sift_derived_kind(index->rd_rel->relam);
		const char *kind = am == SIFT_AM_PROJ ? "sift_proj index" :
			am == SIFT_AM_SCOPE ? "sift_scope index" : "sift_preagg index";

		if (!sift_damage_caught(e) || !sift_index_known_out(index))
			sift_subxact_rethrow(e);
		sift_subxact_warn_free(e, "%s \"%s\" %s; skipping candidate", kind, RelationGetRelationName(index), what);
		return false;
	}
	return true;
}
