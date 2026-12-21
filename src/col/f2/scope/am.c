#include "postgres.h"

#include "access/relation.h"
#include "access/sysattr.h"
#include "catalog/pg_proc_d.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/varlena.h"

#include "col/f2/cache.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/mem.h"
#include "col/f2/tail_int.h"
#include "core/catalog.h"
#include "core/f2/inspect.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/restrict.h"
#include "core/visibility/visibility.h"
#include "core/progress.h"
#include "core/u64set.h"

PG_FUNCTION_INFO_V1(sift_scope_handler);

typedef struct ScopeReloptions
{
	SiftDerivedOptions common;
	int         pairs;
	int         dims;
	int         measures;
	int         topk;
	int         ring_cols;
} ScopeReloptions;

static const relopt_parse_elt scope_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(ScopeReloptions, common),
	{"pairs",     RELOPT_TYPE_STRING, offsetof(ScopeReloptions, pairs)},
	{"dims",      RELOPT_TYPE_STRING, offsetof(ScopeReloptions, dims)},
	{"measures",  RELOPT_TYPE_STRING, offsetof(ScopeReloptions, measures)},
	{"topk",      RELOPT_TYPE_INT,    offsetof(ScopeReloptions, topk)},
	{"ring_cols", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, ring_cols)}
};

static void
validate_pairs(const char *value)
{
	const char *error = NULL;
	const SiftScopeSpecs *specs = value != NULL ? sift_scope_parse(psprintf("_scope: member -> %s", value), &error) : NULL;

	if (value != NULL && (specs == NULL || specs->n != 1 || specs->s[0]->cols != NIL || specs->s[0]->max_multiplicity != 0))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope pairs: \"%s\"", value),
						errdetail("%s", error != NULL ? error : "Specify one pairs declaration.")));
}

static bytea *
scope_options(Datum opts, bool validate)
{
	static relopt_kind scope_relopt_kind;

	if (scope_relopt_kind == 0)
	{
		scope_relopt_kind = sift_derived_register_options();
		add_string_reloption(scope_relopt_kind, "pairs", "Relations that define the scope", NULL, validate_pairs, ShareUpdateExclusiveLock);
		add_string_reloption(scope_relopt_kind, "dims", "Scope dimensions", "auto", sift_scope_validate_dims, ShareUpdateExclusiveLock);
		add_string_reloption(scope_relopt_kind, "measures", "Scope measures", "auto", sift_scope_validate_measures, ShareUpdateExclusiveLock);
		add_int_reloption(scope_relopt_kind, "topk", "Rows to keep in each scope ring", SIFT_SCOPE_TOPK_CAP, 1, SIFT_SCOPE_TOPK_CAP, ShareUpdateExclusiveLock);
		add_string_reloption(scope_relopt_kind, "ring_cols", "Scope ring columns", "auto", sift_scope_validate_ring_cols, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, scope_relopt_kind, sizeof(ScopeReloptions), scope_relopt_tab, lengthof(scope_relopt_tab));
}

#ifdef SIFT_TESTING
extern const void *sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n);

const void *
sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n)
{
	*tab = scope_relopt_tab;
	*n = lengthof(scope_relopt_tab);
	return scope_options((Datum) 0, false);
}
#endif

Relation
sift_scope_am_owner(const SiftScopeStorage *storage)
{
	return storage->summaries->rd_rel->relam == sift_catalog()->scope_am ? storage->summaries : storage->base;
}

const char *
sift_scope_am_pairs(Relation index)
{
	const ScopeReloptions *opts = (const ScopeReloptions *) index->rd_options;

	return opts != NULL ? GET_STRING_RELOPTION(opts, pairs) : NULL;
}

void
sift_scope_am_options(Relation index, SiftScopeOptions *options)
{
	static const ScopeReloptions defaults = {.topk = SIFT_SCOPE_TOPK_CAP};
	const ScopeReloptions *opts = index->rd_options != NULL ? (const ScopeReloptions *) index->rd_options : &defaults;
	const SiftScopeSpecs *specs = sift_scope_specs(index);

	*options = (SiftScopeOptions) {
		.member = index->rd_index->indkey.values[0],
		.time = IndexRelationGetNumberOfKeyAttributes(index) == 2 ? index->rd_index->indkey.values[1] : 0,
		.dims = GET_STRING_RELOPTION(opts, dims),
		.measures = GET_STRING_RELOPTION(opts, measures),
		.topk = opts->topk,
		.ring_cols = GET_STRING_RELOPTION(opts, ring_cols),
		.predicate = RelationGetIndexPredicate(index),
		.spec = specs != NULL ? specs->s[0] : NULL
	};
}

static void
hash_options(Relation index, StringInfo spec)
{
	SiftScopeOptions options;

	sift_scope_am_options(index, &options);
	appendStringInfo(spec, " %s %s %s %d %s", sift_scope_am_pairs(index), options.dims, options.measures, options.topk, options.ring_cols);
}

static bool
scope_covers(Relation index, const SiftDerivedBase *base)
{
	SiftScopeOptions options;
	SiftF2ScopeCfg cfg;

	sift_scope_am_options(index, &options);
	return sift_f2s_cfg_options(base->rel, base->store, 0, &options, &cfg, true);
}

static bool
scope_validate(Relation index, const SiftDerivedBase *base, bool creating)
{
	const char *reason = NULL;
	const SiftScopeSpecs *specs = sift_scope_specs(index);
	SiftScopeOptions options;
	SiftF2ScopeCfg cfg;

	if (RelationGetIndexExpressions(index) != NIL || IndexRelationGetNumberOfKeyAttributes(index) > 2)
		reason = "Specify a member column and optionally a time column.";
	else if (sift_scope_am_pairs(index) == NULL || specs == NULL || specs->n != 1 ||
		specs->s[0]->cols != NIL || specs->s[0]->max_multiplicity != 0)
		reason = "Specify one pairs declaration.";
	else if (!sift_derived_predicate_ok(RelationGetIndexPredicate(index), false))
		reason = "The predicate must use immutable built-in functions.";
	if (reason != NULL)
	{
		if (creating)
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("unsupported sift_scope index definition"), errdetail("%s", reason)));
		return false;
	}
	sift_scope_am_options(index, &options);
	(void) sift_f2s_cfg_options(base->rel, base->store, 0, &options, &cfg, false);
	foreach_ptr(Var, var, pull_var_clause((Node *) options.predicate, 0))
		(void) sift_f2s_predicate_col(base->rel, base->store, var->varattno);
	return true;
}

static void
scope_prepare(Relation heap, Relation index, const IndexInfo *info)
{
	sift_scope_resolve(heap, index, false, info->ii_Concurrent ? SIFT_JOURNAL_EMPTY : SIFT_JOURNAL_PLAIN);
	sift_scope_start(heap, index, true);
	if (!info->ii_Concurrent && heap->rd_rel->relam == sift_catalog()->tbl_am)
		sift_f2s_prepare_table_build(heap, index);
}

static void
scope_prepare_concurrent_scan(Relation heap, Relation index)
{
	sift_scope_journals_validate();
	if (heap->rd_rel->relam == sift_catalog()->tbl_am)
		sift_f2s_prepare_table_build(heap, index);
}

static SiftManifestScopeRef
summary_ref(const SiftDerivedRecord *record)
{
	return (SiftManifestScopeRef) {.flags = SIFT_SCOPEREF_ACTIVE,.header_blk = record->part.header_blk,.meta_gen = record->part.part_gen};
}

#define SCOPE_ROOT_CACHE_SIZE	32

typedef struct ScopeRootCacheEntry
{
	RelFileLocator locator;
	BlockNumber link_blk;
	uint32		nlinks;
	uint64		link_gen;
	SiftDerivedLinkHeader header;
	SiftDerivedRecord root;
	bool		found;
	bool		valid;
} ScopeRootCacheEntry;

static bool
cached_scope_root(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *header, SiftDerivedRecord *root)
{
	static ScopeRootCacheEntry ring[SCOPE_ROOT_CACHE_SIZE];
	static int	next_slot;
	bool		found;

	SiftDerivedRecord zero_root;

	memset(&zero_root, 0, sizeof(zero_root));
	for (int i = 0; i < SCOPE_ROOT_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].link_blk == meta->derived_link_blk &&
			ring[i].nlinks == meta->nderived_links && ring[i].link_gen == meta->derived_link_gen &&
			RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			*header = ring[i].header;
			if (ring[i].found)
				*root = ring[i].root;
			return ring[i].found;
		}
	found = sift_derived_scope_root(index, meta, header, root);
	for (int i = 0; i < SCOPE_ROOT_CACHE_SIZE; i++)
		if (ring[i].valid && RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			ring[i].link_blk = meta->derived_link_blk;
			ring[i].nlinks = meta->nderived_links;
			ring[i].link_gen = meta->derived_link_gen;
			ring[i].header = *header;
			ring[i].root = found ? *root : zero_root;
			ring[i].found = found;
			return found;
		}
	ring[next_slot] = (ScopeRootCacheEntry) {
		.locator = index->rd_locator,.link_blk = meta->derived_link_blk,.nlinks = meta->nderived_links,
		.link_gen = meta->derived_link_gen,.header = *header,.root = found ? *root : zero_root,
		.found = found,.valid = true
	};
	next_slot = (next_slot + 1) % SCOPE_ROOT_CACHE_SIZE;
	return found;
}

bool
sift_scope_am_ref(const SiftScopeStorage *storage, SiftManifestScopeRef *ref)
{
	SiftDerivedBase base = {.rel = storage->base,.store = sift_f2_store_open(storage->base)};
	SiftDerivedLinkHeader identity = sift_derived_identity(&base, storage->summaries);
	SiftColMetaPageData meta;
	SiftDerivedLinkHeader header;
	SiftDerivedRecord root;
	bool		ok = false;

	sift_horizon_vacuum_read_begin(storage->summaries);
	PG_TRY();
	{
		meta = sift_col_meta_read(storage->summaries);
		if (cached_scope_root(storage->summaries, &meta, &header, &root) &&
			header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&header, &identity))
		{
			*ref = summary_ref(&root);
			ok = true;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(storage->summaries);
	}
	PG_END_TRY();
	if (!ok)
		sift_derived_note_unusable(storage->summaries, &base, &header, "sift_scope");
	return ok;
}

bool
sift_scope_am_delta_only(Relation base, Relation index, const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan)
{
	SiftScopeMeta meta;
	SiftManifestScopeRef ref;
	bool current;

	if (ledger->n == 0 || ledger->header.derived_state != SIFT_DERIVED_READY ||
		sift_derived_record(ledger, SIFT_SCOPE_STAGING_SRC_GEN) != NULL)
		return false;
	ref = summary_ref(&ledger->records[0]);
	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	current = sift_f2s_delta_only(base, index, &meta, plan);
	sift_scope_meta_close(&meta);
	return current;
}

bool
sift_scope_am_current(Relation base, Relation summary, const SiftScopeMeta *meta)
{
	const SiftPlanSnapshot *plan = sift_plan_cache_get(base, CurrentMemoryContext);
	SiftColMetaPageData cm = sift_col_meta_read(summary);
	SiftDerivedLedger ledger;
	Snapshot	snap = sift_f2s_fresh_snapshot();
	bool		current;

	sift_derived_ledger_read(summary, &cm, &ledger, true);
	current = snap != NULL && ledger.header.derived_state == SIFT_DERIVED_READY &&
		(base->rd_rel->relkind == RELKIND_INDEX || !sift_plan_has_l0(base, &plan, CurrentMemoryContext)) &&
		(ledger.header.synced_base_manifest_version == plan->manifest_version ||
		 sift_f2s_delta_only(base, summary, meta, plan)) &&
		sift_f2s_pairs_unchanged(summary, 0, meta, snap);
	if (snap != NULL)
		UnregisterSnapshot(snap);
	return current;
}

/* Does the ledger of the scope link the base rows its summary covers (else the keys of the summary, as a library before the flag wrote it) */
bool
sift_scope_am_links_base_rows(Relation index)
{
	return (sift_col_meta_read(index).common.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
}

/* The share of the base rows a read folds from the summary: the rows it covers, unless the rest is more than a read overlays and it reads them all raw */
double
sift_scope_am_stored_share(Relation base, Relation summary)
{
	const SiftColMetaPageData meta = sift_col_meta_read(summary);
	const SiftColMetaPageData bmeta = sift_col_meta_read(base);
	const uint64 covered = Min(meta.total_rows, bmeta.total_rows);
	SiftDerivedLinkHeader header;
	SiftDerivedRecord root;

	if (bmeta.total_rows == 0 || !cached_scope_root(summary, &meta, &header, &root) ||
		header.derived_state != SIFT_DERIVED_READY || bmeta.total_rows - covered > sift_f2s_overlay_rows(covered))
		return 0.0;
	return (double) covered / (double) bmeta.total_rows;
}

static bool
checkpoint_pairs_changed(Relation index, const SiftScopeMeta *old, Snapshot snap, bool for_refresh)
{
	const Oid	heap_oid = index->rd_index->indrelid;
	const SiftScopeSpecs *specs = sift_scope_specs(index);
	SiftF2ScopeCfg cfg = {0};
	bool		locked_heap = false;
	Relation	heap;
	bool		differ;

	if (specs == NULL || specs->n == 0)
		return true;
	if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true))
	{
		if (!ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return true;
		locked_heap = true;
	}
	heap = try_relation_open(heap_oid, NoLock);
	if (heap == NULL)
	{
		if (locked_heap)
			UnlockRelationOid(heap_oid, AccessShareLock);
		return true;
	}
	cfg.spec = specs->s[0];
	if ((old->hdr.flags & SIFT_SMETA_CODED_MEM) != 0)
		cfg.mem = sift_f2s_mem_open(heap, index, NULL, &cfg, false);
	differ = sift_f2s_checkpoint_changed(index, heap, &cfg, old, snap, for_refresh);
	relation_close(heap, NoLock);
	if (locked_heap)
		UnlockRelationOid(heap_oid, AccessShareLock);
	return differ;
}

/* The summary absorbs settled column deltas of the base it has not read */
static bool
deltas_unread(Relation base, Relation index, const SiftDerivedLedger *previous)
{
	SiftScopeMeta meta;
	SiftManifestScopeRef ref;
	bool		unread;

	if (previous->n == 0 || previous->header.derived_state != SIFT_DERIVED_READY)
		return false;
	ref = summary_ref(&previous->records[0]);
	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	unread = sift_f2s_plan_deltas_unread(base, index, &meta, sift_plan_cache_get(base, CurrentMemoryContext));
	sift_scope_meta_close(&meta);
	return unread;
}

/* for_refresh: the check of a maintenance step, whose refresh takes what it found */
static bool
scope_pairs_refresh_needed(Relation index, const SiftDerivedLedger *previous, bool for_refresh)
{
	SiftScopeMeta meta;
	SiftManifestScopeRef ref;
	Snapshot	snap;
	bool		changed;

	if (previous->n == 0 || sift_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) != NULL)
		return true;
	ref = summary_ref(&previous->records[0]);
	snap = sift_f2s_fresh_snapshot();
	if (snap == NULL)
		return true;
	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	changed = !sift_f2s_pair_journals_current(index, 0, &meta, snap, for_refresh);
	if (changed)
	{
		SiftConnStamp tmp[SIFT_SCOPE_JOURNALS] = {0};

		if (sift_scope_take(index, 0, snap, tmp) != SIFT_CONN_OK)
			changed = checkpoint_pairs_changed(index, &meta, snap, for_refresh);
	}
	sift_scope_meta_close(&meta);
	UnregisterSnapshot(snap);
	return changed;
}

static bool
scope_refresh_needed(Relation base, Relation index, const SiftDerivedLedger *previous)
{
	if (scope_pairs_refresh_needed(index, previous, sift_maint_step_active()) || !sift_scope_am_links_base_rows(index) || deltas_unread(base, index, previous))
		return true;
	return previous->n > 0 && sift_scope_cow_needs_repack(index, &previous->records[0].part);
}

bool
sift_scope_am_pairs_changed_nowait(Relation index, const SiftDerivedLedger *ledger)
{
	List *locks = NIL;
	bool changed = sift_f2s_scope_tables_lock_nowait(index, 0, &locks) && scope_pairs_refresh_needed(index, ledger, false);

	sift_f2s_scope_tables_unlock(locks);
	return changed;
}

static void
note_scope_full_build(const char *kind, uint64 rebuilt_parts, bool count_full)
{
	SIFT_SCOPE_NOTE_FULL_BUILD(kind);
#ifdef SIFT_TESTING
	SIFT_SCOPE_NOTE_REBUILT_PARTITIONS(rebuilt_parts > 0 ? rebuilt_parts : sift_f2_scope_decoded_partition_count());
#else
	(void) rebuilt_parts;
#endif
	if (count_full)
		sift_f2_scope_refreshes.full++;
}

static void
track_scope_record(Relation index, SiftDerivedBuild *build, SiftDerivedRecord *rec)
{
	if (rec->part.part_gen != rec->link.derived_gen)
	{
		build->publication_admitted = true;
		rec->link.derived_gen = rec->part.part_gen;
		sift_uncommitted_guard_track_part(&build->guard, &rec->part, 0);
		sift_f2s_unnamed_named(index);
	}
}

/* A staged build keeps in its record the newest base part generation of the input it started from: the parts added later wait for the summary it publishes */
static uint64
staged_frontier(const SiftDerivedRecord *record)
{
	return record->link.src_dv_gen;
}

/* The ledger of a scope links the base rows its summary covers, those of the parts of the base it names */
static void
link_covered_rows(Relation index, Relation base, const SiftDerivedRecord *root, SiftDerivedBuild *build)
{
	const SiftManifestScopeRef ref = summary_ref(root);
	SiftScopeMeta meta;

	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	build->ledger.header.total_linked_rows = sift_f2s_named_rows(sift_plan_cache_get(base, CurrentMemoryContext), &meta);
	build->ledger.links_base_rows = true;
	build->ledger.scope_absorbed = meta.absorbed.len > 0;
	sift_scope_meta_close(&meta);
}

static SiftMaintStep
scope_build(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedLedger *previous,
			const SiftPlanSnapshot *plan, SiftDerivedBuild *build, const IndexInfo *info, uint64 cap)
{
	const SiftScopeStorage storage = {.base = base->rel,.summaries = index,.build = build,.publication_cost = build->publication_cost};
	const SiftManifestRead parts = {.entries = plan != NULL ? plan->partitions : NULL,.n = plan != NULL ? plan->npartitions : 0,
		.version = build->ledger.header.synced_base_manifest_version};
	const SiftF2ScopeRun run = info != NULL ?
		(SiftF2ScopeRun) {.workers = info->ii_ParallelWorkers,.concurrent = info->ii_Concurrent} :
		(SiftF2ScopeRun) {.workers = sift_f2s_par_bg_workers(&storage, heap),
						  .concurrent = true,.maintenance = true};
	SiftF2ScopeCfg cfg;
	const SiftDerivedRecord *old = previous != NULL ? sift_derived_record(previous, 1) : NULL;
	const SiftDerivedRecord *prev_staging = previous != NULL ? sift_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) : NULL;
	const bool keep_ready = old != NULL && previous->header.derived_state == SIFT_DERIVED_READY;
	SiftDerivedRecord record = old != NULL ? *old : (SiftDerivedRecord) {.link = {.src_gen = 1}};
	SiftDerivedRecord staging = prev_staging != NULL ? *prev_staging : (SiftDerivedRecord) {.link = {.src_gen = SIFT_SCOPE_STAGING_SRC_GEN}};
	bool		has_staging = false;
	Snapshot snap;
	SiftScopeRefreshResult result = SIFT_SCOPE_REFRESH_REBUILD;

	if (build->trigger == SIFT_DTRIG_NONE && (old == NULL || prev_staging != NULL))
		build->trigger = SIFT_DTRIG_SCOPE_PAIRS;
	if (info == NULL && old && base->rel == heap && previous->header.derived_state == SIFT_DERIVED_READY &&
		sift_plan_has_l0(heap, &plan, CurrentMemoryContext))
		return SIFT_MSTEP_DEFERRED;
	snap = sift_f2s_fresh_snapshot();
	if (snap == NULL)
		return SIFT_MSTEP_MORE;
	sift_f2s_storage_cfg(&storage, base->store, 0, &cfg);
	if (!sift_f2s_input_buildable(heap, base->rel, base->store, &cfg, &parts, snap, build->am_state))
	{
		UnregisterSnapshot(snap);
		build->ledger.header.derived_state = SIFT_DERIVED_STALE;
		return SIFT_MSTEP_DONE;
	}
	const bool	building = previous != NULL && previous->header.derived_state == SIFT_DERIVED_BUILDING;
	const uint64 step_cap = info == NULL ? cap : 0;
	const uint64 entry_bytes = sift_maint_step_bytes();

	if (prev_staging != NULL)
	{
		result = sift_scope_storage_refresh(&storage, heap, base->store, &cfg, &parts, snap, &staging.part,
											step_cap, true, staged_frontier(&staging));
		if (result == SIFT_SCOPE_REFRESH_MORE)
			has_staging = true;
		else if (result == SIFT_SCOPE_REFRESH_READY || result == SIFT_SCOPE_REFRESH_FRONTIER)
		{
			record.part = staging.part;
			if (staging.part.part_gen == prev_staging->part.part_gen)
				record.link.derived_gen = staging.part.part_gen;
			note_scope_full_build("fallback", (uint64) parts.n, true);
		}
	}
	else if (old != NULL)
	{
		const uint64 started = sift_maint_step_bytes();

		result = sift_scope_storage_refresh(&storage, heap, base->store, &cfg, &parts, snap, &record.part,
											step_cap, building, staged_frontier(&record));
		if (result != SIFT_SCOPE_REFRESH_MORE)
			record.link.src_dv_gen = 0;
		if (result == SIFT_SCOPE_REFRESH_READY && record.part.part_gen == old->part.part_gen &&
			!building && sift_scope_cow_needs_repack(index, &record.part))
		{
			if (!sift_scope_cow_repack(index, build, &record.part, storage.publication_cost, started))
				result = SIFT_SCOPE_REFRESH_DEFERRED;
		}
	}
	if (result == SIFT_SCOPE_REFRESH_REBUILD)
	{
		SiftManifestScopeRef ref;
		void	   *saved_state = build->am_state;
		MemoryContext slice_cx = NULL;
		bool		partial_build = false;
		uint32		slice_nparts = 0;
		uint32		total_parts = 0;
		SiftDerivedRecord *target;
		uint64		frontier = 0;

		if (step_cap > 0 && (old == NULL || keep_ready))
		{
			const uint64 avail = step_cap > storage.publication_cost ? step_cap - storage.publication_cost : 1;
			MemoryContext prev_cx;
			SiftScopeInput *sliced;

			slice_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope quantum slice");
			prev_cx = MemoryContextSwitchTo(slice_cx);
			sliced = sift_f2s_input_slice_budget(base->rel, saved_state, &parts, avail, &partial_build, &total_parts);
			MemoryContextSwitchTo(prev_cx);
			if (sliced != NULL)
			{
				slice_nparts = sliced->nparts;
				frontier = sliced->frontier->max_gen;
				build->am_state = sliced;
			}
			else
			{
				MemoryContextDelete(slice_cx);
				slice_cx = NULL;
			}
		}
		target = (partial_build && keep_ready) ? &staging : &record;
		target->link.src_dv_gen = frontier;
		cfg.run = run.workers > 0 ? &run : NULL;
		cfg.report_progress = info != NULL;
		ref = sift_scope_storage_build(&storage, heap, base->store, &cfg, &parts, NULL, snap, &target->part);
		build->am_state = saved_state;
		if (slice_cx != NULL)
			MemoryContextDelete(slice_cx);
		if (ref.flags & SIFT_SCOPEREF_ACTIVE)
		{
			const uint64 total_in = total_parts > 0 ? total_parts
				: (saved_state != NULL ? ((const SiftScopeInput *) saved_state)->nparts
				   : (uint64) sift_f2s_parts_in_manifest(&parts));

			sift_progress_build_inputs(partial_build ? (uint64) slice_nparts : total_in,
									   partial_build && total_in > slice_nparts ? total_in - slice_nparts : 0);
			result = partial_build ? SIFT_SCOPE_REFRESH_MORE : SIFT_SCOPE_REFRESH_READY;
			if (partial_build)
			{
				if (!keep_ready)
					build->ledger.header.derived_state = SIFT_DERIVED_BUILDING;
				has_staging = keep_ready;
			}
			else
				note_scope_full_build(old == NULL ? "initial" : "fallback", (uint64) parts.n, old != NULL);
		}
		else
			result = SIFT_SCOPE_REFRESH_DEFERRED;
	}
	UnregisterSnapshot(snap);
	if (result == SIFT_SCOPE_REFRESH_DEFERRED)
	{
		if (sift_maint_step_lock_waiter())
			return SIFT_MSTEP_BUSY;
		if (sift_maint_step_active() && entry_bytes == 0 && sift_maint_step_bytes() == 0)
			ereport(ERROR,
					(errcode(ERRCODE_INSUFFICIENT_RESOURCES),
					 errmsg("scope refresh step budget is too small to publish"),
					 errdetail("step budget " UINT64_FORMAT " bytes cannot cover publication cost " UINT64_FORMAT " bytes",
							   sift_f2_step_budget(), storage.publication_cost)));
		return SIFT_MSTEP_MORE;
	}
	if (has_staging)
	{
		track_scope_record(index, build, &staging);
		sift_derived_append(build, &record);
		sift_scope_cow_link(index, &record.part, &staging.part, build);
		sift_derived_append(build, &staging);
		link_covered_rows(index, base->rel, &record, build);
		return SIFT_MSTEP_MORE;
	}
	track_scope_record(index, build, &record);
	sift_derived_append(build, &record);
	sift_scope_cow_link(index, &record.part, NULL, build);
	link_covered_rows(index, base->rel, &record, build);
	return result == SIFT_SCOPE_REFRESH_MORE || result == SIFT_SCOPE_REFRESH_FRONTIER ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
}

bool
sift_scope_am_replay_lineage(Relation heap, Relation index, const SiftDerivedBase *base,
							 SiftDerivedBuild *build, SiftPartDesc *superseded)
{
	SiftColMetaPageData bmeta;
	SiftDerivedRecord root;
	const SiftPlanSnapshot *plan;
	SiftManifestRead parts;
	SiftScopeStorage storage;
	SiftF2ScopeCfg cfg;
	Snapshot	snap;
	SiftPartDesc before;
	SiftScopeRefreshResult res;

	if (base->rel == NULL || build->ledger.n == 0 || build->ledger.records == NULL)
		return false;
	bmeta = sift_col_meta_read(base->rel);
	if (bmeta.manifest_version <= build->ledger.header.synced_base_manifest_version)
		return false;
	root = build->ledger.records[0];
	before = root.part;
	plan = sift_plan_cache_get(base->rel, CurrentMemoryContext);
	sift_plan_ensure_hydrated(base->rel, &plan, CurrentMemoryContext);
	parts = (SiftManifestRead) {.entries = plan->partitions, .n = plan->npartitions, .version = plan->manifest_version};
	storage = (SiftScopeStorage) {.base = base->rel, .summaries = index, .build = build, .publication_cost = build->publication_cost};
	snap = sift_f2s_fresh_snapshot();
	if (snap == NULL)
		return false;
	sift_f2s_storage_cfg(&storage, base->store, 0, &cfg);
	res = sift_scope_storage_refresh(&storage, heap, base->store, &cfg, &parts, snap, &root.part, 0, false, 0);
	if (res == SIFT_SCOPE_REFRESH_REBUILD)
	{
		const SiftF2ScopeRun run = {.workers = sift_f2s_par_bg_workers(&storage, heap),
									.concurrent = true,.maintenance = true};
		void	   *saved_state = build->am_state;
		SiftManifestScopeRef ref;

		cfg.run = run.workers > 0 ? &run : NULL;
		build->am_state = NULL;
		ref = sift_scope_storage_build(&storage, heap, base->store, &cfg, &parts, NULL, snap, &root.part);
		build->am_state = saved_state;
		if (ref.flags & SIFT_SCOPEREF_ACTIVE)
		{
			note_scope_full_build("fallback", (uint64) parts.n, true);
			res = SIFT_SCOPE_REFRESH_READY;
		}
		else
			res = SIFT_SCOPE_REFRESH_DEFERRED;
	}
	UnregisterSnapshot(snap);
	if (res != SIFT_SCOPE_REFRESH_READY)
		return false;
	build->ledger.header.synced_base_manifest_version = plan->manifest_version;
	if (root.part.part_gen == before.part_gen)
		return false;
	*superseded = before;
	root.link.derived_gen = root.part.part_gen;
	sift_uncommitted_guard_track_part(&build->guard, &root.part, 0);
	sift_f2s_unnamed_named(index);
	build->ledger.n = 0;
	build->ledger.header.total_derived_bytes = 0;
	build->ledger.total_slack_bytes = 0;
	sift_derived_append(build, &root);
	sift_scope_cow_link(index, &root.part, NULL, build);
	link_covered_rows(index, base->rel, &root, build);
	return true;
}

static void
append_part_blocks(Relation index, BlockNumber hdr, uint64 gen, SiftExtVec *vec)
{
	int			cb = 0;
	SiftPart   *cp = sift_part_open(index, hdr, gen, 0);
	SiftExtent *cext = sift_part_blocks(cp, &cb);

	for (int k = 0; k < cb; k++)
		sift_ext_vec_add(vec, &cext[k]);
}

void
sift_scope_am_release_superseded(Relation index, const SiftPartDesc *old_root, const SiftPartDesc *new_root)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope release superseded");
	MemoryContext old_cx = MemoryContextSwitchTo(cx);
	SiftPart   *old_p = sift_part_open(index, old_root->header_blk, old_root->part_gen, 0);
	SiftPart   *new_p = sift_part_open(index, new_root->header_blk, new_root->part_gen, 0);
	int			nb = 0;
	SiftExtent *base = sift_part_blocks(old_p, &nb);
	SiftExtVec	vec = {.ext = base, .n = nb, .cap = nb};
	const SiftSecDirEntry *old_sec = sift_part_section(old_p, SEC_SCOPE_COW_DIR);
	const SiftSecDirEntry *new_sec = sift_part_section(new_p, SEC_SCOPE_COW_DIR);

	if (old_sec != NULL)
	{
		const ScopeCowDir *old_dir = sift_scope_cow_open(index, old_p, sift_part_section(old_p, SEC_SCOPE_HDR));
		const ScopeCowDir *new_dir = new_sec != NULL ? sift_scope_cow_open(index, new_p, sift_part_section(new_p, SEC_SCOPE_HDR)) : NULL;
		SiftU64Set	keep;
		SiftU64Set	seen;

		sift_u64set_init(&keep, new_dir != NULL ? Max(new_dir->n, 8U) : 8U);
		sift_u64set_init(&seen, Max(old_dir->n, 8U));
		if (new_dir != NULL)
			for (uint32 i = 0; i < new_dir->n; i++)
				if (BlockNumberIsValid(new_dir->spans[i].header_blk))
					(void) sift_u64set_add(&keep, (uint64) new_dir->spans[i].header_blk);
		for (uint32 i = 0; i < old_dir->n; i++)
		{
			const ScopeCowSpan *sp = &old_dir->spans[i];

			if (!BlockNumberIsValid(sp->header_blk) ||
				sift_u64set_has(&keep, (uint64) sp->header_blk) ||
				!sift_u64set_add(&seen, (uint64) sp->header_blk))
				continue;
			append_part_blocks(index, sp->header_blk, sp->part_gen, &vec);
		}
	}
	if (vec.n > 0)
		sift_fsm_release(index, vec.ext, vec.n, InvalidFullTransactionId);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(cx);
}

static BlockNumber
scope_part_hi_block(const SiftPart *p)
{
	SiftTailPart tail = {.stream = p->extents,.nstream = p->hdr.total_extents};
	uint64		hi = Max((uint64) p->header_blk + 1, (uint64) sift_tail_stream_hi(&tail));

	for (int k = 0; k < p->nextlist_pages; k++)
		hi = Max(hi, (uint64) p->extlist_pages[k] + 1);
	return (BlockNumber) Min(hi, (uint64) MaxBlockNumber);
}

static bool
scope_part_touches_tail(const SiftPart *p, BlockNumber cut, uint64 *pwant)
{
	uint64		want = sift_tail_blocks_from(p->extents, p->hdr.total_extents, cut);
	bool		touch = p->header_blk >= cut || want > 0;

	for (int k = 0; !touch && k < p->nextlist_pages; k++)
		touch = p->extlist_pages[k] >= cut;
	if (pwant != NULL)
		*pwant = want;
	return touch;
}

static bool
scope_relocate_cow_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard)
{
	const SiftF2Free space = sift_f2_inspect_free(index);
	const uint64 available = space.reusable_blocks + space.quarantine_blocks;
	uint64		reusable = space.reusable_blocks;
	const BlockNumber hw = sift_col_meta_read(index).high_water;
	const uint32 dir_meta = (uint32) Max(previous->nblocks, 1);
	BlockNumber cut;
	SiftDerivedLedger next = *previous;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope tail relocate");
	MemoryContext old_cx = MemoryContextSwitchTo(cx);
	bool volatile moved = false;

	if (previous->nblocks > SIFT_TAIL_LIST_PAGES || available < SIFT_TAIL_SHRINK_MIN_BLOCKS ||
		available * 100 < (uint64) hw * SIFT_TAIL_PIECES_PCT || hw > RelationGetNumberOfBlocks(index) ||
		sift_maint_standby_blocks_tail() || sift_xid_unassignable())
	{
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		return false;
	}
	if (space.quarantine_blocks)
	{
		if (!sift_maint_standby_streams() && !sift_fsm_scanned_here(index) &&
			ConditionalLockRelation(index, AccessExclusiveLock))
		{
			if (!sift_horizon_vacuum_reading(index) && !sift_maint_standby_streams())
				(void) sift_fsm_reclaim_exclusive(index, true);
			UnlockRelation(index, AccessExclusiveLock);
		}
		else
			sift_fsm_reclaim_maintenance(index);
		reusable = sift_fsm_reusable_blocks(index);
	}
	if (reusable < SIFT_TAIL_SHRINK_MIN_BLOCKS || reusable * 100 < (uint64) hw * SIFT_TAIL_PIECES_PCT)
	{
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		return false;
	}
	{
		uint64		span = Min(reusable, SIFT_TAIL_MOVE_BLOCKS);

		if (span < SIFT_TAIL_SHRINK_MIN_BLOCKS)
		{
			MemoryContextSwitchTo(old_cx);
			MemoryContextDelete(cx);
			return false;
		}
		cut = hw - (BlockNumber) span;
	}

	next.records = previous->n > 0 ? palloc_array(SiftDerivedRecord, previous->n) : NULL;
	next.input = NULL;
	for (int i = 0; i < next.n; i++)
		(void) sift_derived_get(previous, i, &next.records[i]);

	typedef struct ScopeChildMove
	{
		uint64		part_gen;
		BlockNumber old_hdr;
		BlockNumber new_hdr;
		const SiftPart *part;
		SiftPartMove mv;
	} ScopeChildMove;

	ScopeChildMove *children = NULL;
	int			nchildren = 0,
				ccap = 0;
	SiftU64Set	seen_child;

	sift_u64set_init(&seen_child, 32);
	for (int i = 0; i < next.n; i++)
	{
		const SiftDerivedRecord *r = &next.records[i];
		const SiftPart *root;
		const SiftSecDirEntry *cow_sec;

		if (r->link.derived_gen == 0)
			continue;
		root = sift_part_open_desc(index, &r->part, 0);
		cow_sec = sift_part_section(root, SEC_SCOPE_COW_DIR);
		if (cow_sec == NULL)
			continue;
		{
			const ScopeCowDir *dir = sift_scope_cow_open(index, root, sift_part_section(root, SEC_SCOPE_HDR));

			for (uint32 s = 0; s < dir->n; s++)
			{
				const ScopeCowSpan *sp = &dir->spans[s];
				const SiftPart *cp;

				if (!BlockNumberIsValid(sp->header_blk) || !sift_u64set_add(&seen_child, sp->part_gen))
					continue;
				cp = sift_part_open(index, sp->header_blk, sp->part_gen, 0);
				if (cp->is_packed || cp->remote != NULL)
				{
					BlockNumber chi = scope_part_hi_block(cp);

					if (chi > cut)
					{
						if (chi >= hw)
						{
							MemoryContextSwitchTo(old_cx);
							MemoryContextDelete(cx);
							return false;
						}
						cut = chi;
					}
					continue;
				}
				if (!scope_part_touches_tail(cp, cut, NULL))
					continue;
				if (nchildren == ccap)
				{
					ccap = ccap == 0 ? 16 : ccap * 2;
					children = children == NULL ?
						palloc_array(ScopeChildMove, ccap) :
						repalloc_array(children, ScopeChildMove, ccap);
				}
				children[nchildren++] = (ScopeChildMove) {
					.part_gen = sp->part_gen,
					.old_hdr = sp->header_blk,
					.new_hdr = sp->header_blk,
					.part = cp
				};
			}
		}
	}

	Relation	prev_meta = sift_fsm_meta_move_set(index);

	PG_TRY();
	{
		uint64		want_data = 0;
		uint32		want_meta = dir_meta + (uint32) nchildren;
		SiftExtent *to = NULL;
		int			nto = 0;

		for (int i = 0; i < nchildren; i++)
		{
			uint64		pwant = 0;

			if (scope_part_touches_tail(children[i].part, cut, &pwant))
			{
				want_data += pwant;
				want_meta += 1 + (uint32) children[i].part->nextlist_pages;
			}
		}
		if (want_meta <= SIFT_FSM_META_SLAB)
		{
			if (want_data > 0)
			{
				const int	max = (int) Min(want_data, (uint64) SIFT_TAIL_MAX_PIECES);

				to = palloc_array(SiftExtent, max);
				nto = sift_fsm_alloc_below(index, want_data, cut, false, to, max);
				if (nto > 0)
					sift_uncommitted_guard_track_extents(guard, to, nto);
			}
			if ((want_data == 0 || nto > 0) && sift_fsm_move_meta_below(index, cut, want_meta))
			{
				int			to_at = 0;
				uint32		to_used = 0;

				for (int i = 0; i < nchildren; i++)
				{
					const SiftPart *cp = children[i].part;
					const uint64 pwant = sift_tail_blocks_from(cp->extents, cp->hdr.total_extents, cut);
					SiftExtent *pto = NULL;
					int			pnto = 0;

					if (pwant > 0)
					{
						uint64		rem = pwant;

						pto = palloc_array(SiftExtent, nto + 1);
						while (rem > 0)
						{
							uint32		take = (uint32) Min(rem, (uint64) to[to_at].nblocks - to_used);

							pto[pnto++] = (SiftExtent) {to[to_at].start + to_used, take};
							rem -= take;
							to_used += take;
							if (to_used == to[to_at].nblocks)
							{
								to_at++;
								to_used = 0;
							}
						}
					}
					children[i].mv = sift_part_move_tail_guarded(index, cp, cut, pto, pnto, guard);
					children[i].new_hdr = children[i].mv.header_blk;
				}

				for (int i = 0; i < next.n; i++)
				{
					SiftDerivedRecord *r = &next.records[i];
					const SiftPart *root;
					const SiftSecDirEntry *hdr_sec;
					const SiftSecDirEntry *cow_sec;

					if (r->link.derived_gen == 0)
						continue;
					for (int c = 0; c < nchildren; c++)
					{
						if (r->part.part_gen == children[c].part_gen &&
							r->part.header_blk != children[c].new_hdr)
						{
							r->part.header_blk = children[c].new_hdr;
							break;
						}
					}
					root = sift_part_open_desc(index, &r->part, 0);
					cow_sec = sift_part_section(root, SEC_SCOPE_COW_DIR);
					if (cow_sec == NULL)
						continue;
					hdr_sec = sift_part_section(root, SEC_SCOPE_HDR);
					{
						const ScopeCowDir *old_dir = sift_scope_cow_open(index, root, hdr_sec);
						const uint64 dir_size = sift_scope_cow_size(old_dir->n);
						ScopeCowDir *new_dir = palloc(dir_size);
						bool		changed = false;

						memcpy(new_dir, old_dir, dir_size);
						for (uint32 s = 0; s < new_dir->n; s++)
						{
							for (int c = 0; c < nchildren; c++)
							{
								if (new_dir->spans[s].part_gen == children[c].part_gen &&
									new_dir->spans[s].header_blk != children[c].new_hdr)
								{
									new_dir->spans[s].header_blk = children[c].new_hdr;
									changed = true;
									break;
								}
							}
						}
						if (changed || scope_part_touches_tail(root, cut, NULL))
						{
							SiftSecInput sections[2] = {
								{.tag = SEC_SCOPE_HDR, .flags = SIFT_SEC_FLAG_REQUIRED},
								{.tag = SEC_SCOPE_COW_DIR, .flags = SIFT_SEC_FLAG_REQUIRED}
							};
							uint64		hdr_len = 0;
							SiftPartDesc new_desc = {0};

							sections[0].data = sift_part_read_section(index, root, SEC_SCOPE_HDR, &hdr_len);
							sections[0].len = hdr_len;
							sections[1].data = sift_scope_cow_encode(new_dir, &sections[1].len);
							sift_fsm_meta_move_set(prev_meta);
							{
								const uint64 new_gen = sift_manifest_new_gen(index, 1);

								(void) sift_f2s_write_sections(index, 0, sections, lengthof(sections),
															   new_gen, (uint32) root->hdr.nrows, &new_desc);
								r->link.derived_gen = new_gen;
							}
							sift_fsm_meta_move_set(index);
							r->part = new_desc;
						}
					}
				}
				sift_derived_ledger_write_below(index, &next, previous, guard, cut);
				{
					FullTransactionId horizon = ReadNextFullTransactionId();

					for (int i = 0; i < nchildren; i++)
						sift_fsm_release(index, children[i].mv.freed, children[i].mv.nfreed, horizon);
				}
				moved = true;
			}
		}
	}
	PG_CATCH();
	{
		sift_fsm_meta_move_set(prev_meta);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_fsm_meta_move_set(prev_meta);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(cx);
	return moved;
}

static bool
scope_relocate_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard)
{
	for (int i = 0; i < previous->n; i++)
	{
		SiftDerivedRecord r;

		(void) sift_derived_get(previous, i, &r);
		if (r.link.derived_gen == 0)
			continue;
		if (sift_part_section(sift_part_open_desc(index, &r.part, 0), SEC_SCOPE_COW_DIR) != NULL)
			return scope_relocate_cow_tail(index, previous, guard);
	}
	return sift_derived_move_idle_tail(index, previous, guard);
}

const SiftDerivedOps sift_scope_derived_ops = {
	.kind = SIFT_AM_SCOPE,
	.options = scope_options,
	.parallel = true,
	.prepare_build = scope_prepare,
	.prepare_concurrent_scan = scope_prepare_concurrent_scan,
	.covers = scope_covers,
	.validate = scope_validate,
	.hash_options = hash_options,
	.refresh_needed = scope_refresh_needed,
	.build = scope_build,
	.relocate_tail = scope_relocate_tail
};

Datum
sift_scope_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(&sift_scope_derived_ops));
}
