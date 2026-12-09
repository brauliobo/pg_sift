#include "postgres.h"

#include "access/genam.h"
#include "access/reloptions.h"
#include "commands/vacuum.h"
#include "optimizer/cost.h"
#include "storage/bufmgr.h"

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/am.h"
#include "core/f2/fsm/fsm.h"
#include "core/catalog.h"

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

bool
sift_derived_include_all(Relation index)
{
	int         include = derived_options(index)->include;

	return include == 0 ? IndexRelationGetNumberOfAttributes(index) == IndexRelationGetNumberOfKeyAttributes(index) : include == 2;
}

SiftDerivedRefresh
sift_derived_refresh_mode(Relation index)
{
	return derived_options(index)->refresh;
}

static const relopt_parse_elt derived_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS,
	{"include", RELOPT_TYPE_ENUM, offsetof(SiftDerivedOptions, include)}
};

void
sift_derived_reloptions(relopt_kind derived_relopt_kind)
{
	static relopt_enum_elt_def populate[] = {
		{"sync", 0}, {"async", 1}, {NULL, 0}
	};
	static relopt_enum_elt_def refresh[] = {
		{"async", SIFT_DERIVED_ASYNC}, {"vacuum", SIFT_DERIVED_VACUUM}, {"manual", SIFT_DERIVED_MANUAL}, {NULL, 0}
	};
	add_string_reloption(derived_relopt_kind, "base", "Covering columnar base index", "auto", NULL, ShareUpdateExclusiveLock);
	add_enum_reloption(derived_relopt_kind, "populate", "Initial population policy", populate, 0, NULL, ShareUpdateExclusiveLock);
	add_enum_reloption(derived_relopt_kind, "refresh", "Refresh policy", refresh, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock);
}

bytea *
sift_derived_proj_options(Datum opts, bool validate)
{
	static relopt_kind proj_relopt_kind;
	static relopt_enum_elt_def include[] = {
		{"auto", 0}, {"explicit", 1}, {"all", 2}, {NULL, 0}
	};

	if (proj_relopt_kind == 0)
	{
		proj_relopt_kind = add_reloption_kind();
		sift_derived_reloptions(proj_relopt_kind);
		add_enum_reloption(proj_relopt_kind, "include", "Columns to store besides the keys", include, 0, NULL, ShareUpdateExclusiveLock);
	}
	return (bytea *) build_reloptions(opts, validate, proj_relopt_kind, sizeof(SiftDerivedOptions), derived_relopt_tab, lengthof(derived_relopt_tab));
}

const SiftDerivedOps *
sift_derived_ops(Relation index)
{
	switch (sift_derived_kind(index->rd_rel->relam))
	{
		case SIFT_AM_PROJ:
			return &sift_derived_proj_ops;
		case SIFT_AM_PREAGG:
			return &sift_derived_preagg_ops;
		default:
			return NULL;
	}
}

static IndexBuildResult *
derived_build(Relation heap, Relation index, IndexInfo *info)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = OidIsValid(old) && old != RelationGetRelid(heap) ? sift_derived_bind(heap, index) : (SiftDerivedBase) {0};
	IndexBuildResult *result = palloc0(sizeof(*result));
	bool        sync = !sift_derived_async_build(index);

	if (base.rel == NULL)
		base = sift_derived_choose_base(heap, index, NIL, true, true);
	(void) ops->prepare(heap, index, &base, true);
	sift_derived_depend(index, old, base.rel);
	sift_col_meta_init(index, ops->kind, SIFT_F21_DERIVED_INDEX, 0, 0);
	(void) sift_derived_refresh(heap, index, &base, sync, info, NULL);
	sift_fsm_mark_clean_init(index);
	result->heap_tuples = -1;
	if (sync)
		result->index_tuples = sift_col_meta_read(index).total_rows;
	else if (!info->ii_Concurrent)
		sift_derived_request(index);
	sift_derived_base_close(&base, heap);
	return result;
}

static void
derived_build_empty(Relation index)
{
	sift_col_meta_init_fork(index, sift_derived_kind(index->rd_rel->relam), SIFT_F21_DERIVED_INDEX, 0, 0);
}

#ifdef SIFT_TESTING
extern const void *sift_derived_test_reloptions(const relopt_parse_elt **tab, int *n);

const void *
sift_derived_test_reloptions(const relopt_parse_elt **tab, int *n)
{
	*tab = derived_relopt_tab;
	*n = lengthof(derived_relopt_tab);
	return sift_derived_proj_options((Datum) 0, false);
}
#endif

void
sift_derived_alter(Relation heap, Relation index, bool rebind)
{
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = rebind ? sift_derived_choose_base(heap, index, NIL, true, false) : sift_derived_bind(heap, index);
	const SiftDerivedOps *ops = sift_derived_ops(index);

	if (base.rel != NULL)
	{
		(void) ops->prepare(heap, index, &base, true);
		sift_derived_depend(index, old, base.rel);
		sift_derived_base_close(&base, heap);
	}
	sift_derived_request(index);
}

void
sift_derived_drop_bases(Relation heap, List *drop)
{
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

			if (base.rel != NULL)
			{
				sift_derived_depend(index, old, base.rel);
				sift_derived_request(index);
				sift_derived_base_close(&base, heap);
			}
		}
		index_close(index, AccessShareLock);
	}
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
	return stats;
}

static IndexBulkDeleteResult *
amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats)
{
	Relation    index = info->index;
	SiftColMetaPageData meta;

	if (info->analyze_only)
		return stats;
	if (sift_derived_refresh_mode(index) != SIFT_DERIVED_MANUAL)
	{
		if (sift_maint_here_available())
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

IndexAmRoutine *
sift_derived_routine(const SiftDerivedOps *ops)
{
	IndexAmRoutine *am = makeNode(IndexAmRoutine);

	am->amcanorder = true;
	am->amcanmulticol = true;
	am->amcaninclude = true;
	am->amcanbuildparallel = true;
	am->amsummarizing = true;
	am->amusemaintenanceworkmem = true;
	am->ambuild = derived_build;
	am->ambuildempty = derived_build_empty;
	am->aminsert = aminsert;
	am->ambulkdelete = ambulkdelete;
	am->amvacuumcleanup = amvacuumcleanup;
	am->amoptions = ops->options;
	am->amvalidate = derived_validate;
	return am;
}
