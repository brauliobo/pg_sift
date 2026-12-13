#include "postgres.h"

#include "access/genam.h"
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
#include "core/catalog.h"
#include "core/catname.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/progress.h"
#include "core/progress.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/sift.h"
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
		return;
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
	(void) sift_derived_refresh(heap, index, base, sync, info, NULL);
	sift_fsm_meta_pool_drain(index);
	sift_fsm_mark_clean_init(index);
	(void) sift_fsm_tail_shrink(index, false);
}

/* Journal setup must commit before the scan: writers learn about new journals at relcache invalidation. */
static void
concurrent_scan(Relation heap, Relation index, const SiftDerivedOps *ops)
{
	ops->prepare_concurrent_scan(heap, index);
	if (!sift_derived_async_build(index))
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

static IndexBulkDeleteResult *
amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats)
{
	Relation    index = info->index;
	SiftColMetaPageData meta;

	if (info->analyze_only)
		return stats;
	if (sift_derived_refresh_mode(index) != SIFT_DERIVED_MANUAL && sift_derived_needs_refresh(info->heaprel, index))
	{
		if (sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC && sift_maint_here_available())
			sift_derived_request(index);
		else if (!sift_vacuum_defer(info, owed_refresh, NULL))
			(void) sift_derived_step(RelationGetRelid(index));
	}
	if (stats == NULL)
		stats = palloc0(sizeof(*stats));
	meta = sift_col_meta_read(index);
	stats->num_pages = RelationGetNumberOfBlocks(index);
	stats->num_index_tuples = meta.total_rows;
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
	if (!sync || !info->ii_Concurrent || ops->prepare_concurrent_scan == NULL)
	{
		const bool	prog = sync && !sift_progress_in_build();

		if (prog)
			sift_progress_build(index);
		PG_TRY();
		{
			populate_index(heap, index, &base, sync, info);
		}
		PG_FINALLY();
		{
			if (prog)
				sift_progress_build_end();
		}
		PG_END_TRY();
	}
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
