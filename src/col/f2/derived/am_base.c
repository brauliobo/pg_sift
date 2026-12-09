#include "postgres.h"

#include "access/genam.h"
#include "access/reloptions.h"
#include "commands/vacuum.h"
#include "optimizer/cost.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"

#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/am.h"
#include "col/f2/proj/proj.h"
#include "core/catalog.h"
#include "core/f2/fsm/fsm.h"

static const SiftDerivedOptions *
derived_options(Relation index)
{
	static const SiftDerivedOptions defaults = {.refresh = SIFT_DERIVED_ASYNC};

	return index->rd_options != NULL ? (const SiftDerivedOptions *) index->rd_options : &defaults;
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

	add_string_reloption(derived_relopt_kind, "base", "Covering columnar base index", "auto", NULL, ShareUpdateExclusiveLock);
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
derived_validate_spec(Relation heap, Relation index, const SiftDerivedBase *base, bool creating)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);

	if (ops->validate != NULL)
		return ops->validate(index, base, creating);
	return ops->prepare(heap, index, base, creating) != NULL;
}

void
sift_derived_alter(Relation heap, Relation index, bool rebind)
{
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = rebind ? sift_derived_choose_base(heap, index, NIL, true, false) : sift_derived_bind(heap, index);

	if (base.rel != NULL)
	{
		(void) derived_validate_spec(heap, index, &base, true);
		sift_derived_depend(index, old, base.rel);
		sift_derived_base_close(&base, heap);
	}
	sift_derived_request(index);
}

bool
sift_derived_drop_bases(Relation heap, List *drop)
{
	bool        changed = false;

	foreach_oid(oid, RelationGetIndexList(heap))
	{
		Oid         old;
		Relation    index;

		if (!sift_am_oid_is_derived(sift_relid_relam(oid)) || list_member_oid(drop, oid))
			continue;
		old = sift_derived_base_oid(heap, oid);
		if (!list_member_oid(drop, old))
			continue;
		index = index_open(oid, NoLock);
		if (sift_derived_base_name(index) == NULL)
		{
			SiftDerivedBase base = sift_derived_choose_base(heap, index, drop, false, false);

			if (base.rel != NULL && derived_validate_spec(heap, index, &base, false))
			{
				LockRelation(index, AccessShareLock);
				sift_derived_depend(index, old, base.rel);
				sift_derived_request(index);
				UnlockRelation(index, AccessShareLock);
				changed = true;
			}
			sift_derived_base_close(&base, heap);
		}
		index_close(index, NoLock);
	}
	return changed;
}

static bool
aminsert(Relation index, Datum *values, bool *isnull, ItemPointer tid,
		 Relation heap, IndexUniqueCheck check, bool unchanged, IndexInfo *info)
{
	return false;
}

static IndexBulkDeleteResult *
ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *state)
{
	if (info->report_progress)
	{
		const SiftDerivedOps *ops = sift_derived_ops(info->index);

		if (ops->validate_concurrent != NULL)
			ops->validate_concurrent(info->index);
	}
	return stats;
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
		else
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

	if (base.rel == NULL)
		base = sift_derived_choose_base(heap, index, NIL, true, true);
	(void) derived_validate_spec(heap, index, &base, true);
	if (ops->prepare_build != NULL)
		ops->prepare_build(heap, index, info);
	sift_derived_depend(index, old, base.rel);
	sift_col_meta_init(index, ops->kind, SIFT_F21_DERIVED_INDEX, 0, 0);
	(void) sift_derived_refresh(heap, index, &base, sync, info, NULL);
	sift_fsm_meta_pool_drain(index);
	sift_fsm_mark_clean_init(index);
	(void) sift_fsm_tail_shrink(index, false);
	result->heap_tuples = -1;
	if (sync)
		result->index_tuples = sift_col_meta_read(index).total_rows;
	else if (!info->ii_Concurrent)
		sift_derived_request(index);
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
