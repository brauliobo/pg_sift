#include "postgres.h"

#include "access/table.h"
#include "access/xact.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "port/pg_crc32c.h"
#include "utils/hsearch.h"
#include "utils/inval.h"

#include "col/f2/derived/derived.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/f2/bulk_run.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/tempfile.h"

const SiftManifestScopeRef *
sift_scope_storage_ref(const SiftScopeStorage *storage, const SiftPlanSnapshot *base, int ord)
{
	const SiftPlanSnapshot *plan;

	if (sift_scope_am_owner(storage) != storage->base)
	{
		SiftManifestScopeRef *ref = palloc(sizeof(*ref));

		return sift_scope_am_ref(storage, ref) && (storage->summary_gen == 0 || ref->meta_gen == storage->summary_gen) ? ref : NULL;
	}
	plan = storage->base == storage->summaries && base != NULL ? base : sift_plan_cache_get(storage->summaries, CurrentMemoryContext);
	return sift_f2_scope_ref(plan, ord);
}

bool
sift_scope_storage_open(const SiftScopeStorage *storage, int ord, SiftScopeMeta *meta, uint32 flags)
{
	const SiftManifestScopeRef *ref = sift_scope_storage_ref(storage, NULL, ord);

	if (ref == NULL)
		return false;
	sift_f2_scope_open_ref(storage->summaries, ref, meta, flags);
	return true;
}

bool
sift_scope_storage_publish(const SiftScopeStorage *storage, SiftManifestScopeRef *ref, const SiftManifestScopeRef *expected)
{
	return sift_f2s_commit_scopes_cas(storage->summaries, ref, expected, 1);
}

/* The part a summary is kept in: one section, the object (written through BAS_BULKWRITE ring to avoid shared_buffers pollution) */
SiftManifestScopeRef
sift_f2s_write_sections(Relation rel, int ord, const SiftSecInput *sec, int nsec, uint64 gen, uint32 nkeys, SiftPartDesc *part)
{
	SiftPartIn	in = {.part_id = 0,.part_gen = gen,.level = 0,.ncols = 0,.flags = SIFT_PART_FLAG_SCOPE,.nrows = nkeys,.ngranules = 0,.granule_rows = SIFT_GRANULE_ROWS,
	.min_xid = sift_xid_to_fxid(FrozenTransactionId),.max_xid = sift_xid_to_fxid(FrozenTransactionId),.sections = sec,.nsections = nsec,.inline_extent_cap = -1,.bulk_tail = sift_bulk_run_eligible(rel) || (sec->tag != SEC_SCOPE_ROOT && sec->tag != SEC_SCOPE_CHUNK)};
	BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE);
	BufferAccessStrategy prev_ring = sift_maint_ring;
	SiftPartDesc d = {0};

	sift_f2s_unnamed_written(rel);
	sift_maint_ring = ring;
	PG_TRY();
	{
		d = sift_part_write(rel, &in);
	}
	PG_CATCH();
	{
		sift_maint_ring = prev_ring;
		FreeAccessStrategy(ring);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_maint_ring = prev_ring;
	FreeAccessStrategy(ring);
	if (part != NULL)
		*part = d;
	sift_maint_objects(d.nbytes);
	return (SiftManifestScopeRef) {.scope_ord = ord,.flags = SIFT_SCOPEREF_ACTIVE,.header_blk = d.header_blk,.meta_gen = gen};
}

SiftManifestScopeRef
sift_f2s_write_summary(Relation rel, int ord, const SiftSecInput *sec, uint64 gen, uint32 nkeys, SiftPartDesc *part)
{
	return sift_f2s_write_sections(rel, ord, sec, 1, gen, nkeys, part);
}

static void
append_extents(SiftExtent **release, int *nrel, int *cap, const SiftExtent *ext, int nb)
{
	if (nb == 0)
		return;
	if (*nrel + nb > *cap)
	{
		const Size	need = (Size) (*nrel + nb);
		const Size	limit = MaxAllocSize / sizeof(SiftExtent);
		const Size	grown = Min(Max((Size) *cap * 2, Max((Size) 8, need)), limit);

		*cap = (int) Max(grown, need);
		*release = *release ? repalloc(*release, (Size) *cap * sizeof(SiftExtent)) : palloc((Size) *cap * sizeof(SiftExtent));
	}
	memcpy(*release + *nrel, ext, (Size) nb * sizeof(SiftExtent));
	*nrel += nb;
}

/* The extents of the summaries the directory names now and the replaced ones hold: released by the commit that names their successors */
static SiftExtent *
replaced_extents(Relation rel, const SiftManifestScopeRef *refs, int nrefs, int *nrel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nold;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &nold);
	SiftExtent *release = NULL;
	int			cap = 0;

	*nrel = 0;
	for (int i = 0, j = 0; i < nold && j < nrefs; i++)
	{
		const SiftManifestScopeRef *prev = &old[i];
		int			nb;
		SiftExtent *ext;
		SiftPart   *next;

		while (j < nrefs && refs[j].scope_ord < prev->scope_ord)
			j++;
		if (j == nrefs || refs[j].scope_ord != prev->scope_ord || !(prev->flags & SIFT_SCOPEREF_HELD) ||
			prev->header_blk == refs[j].header_blk)
			continue;
		next = sift_part_open(rel, refs[j].header_blk, refs[j].meta_gen, 0);
		ext = sift_scope_part_blocks(rel, sift_part_open(rel, prev->header_blk, prev->meta_gen, 0), next, false, &nb);
		append_extents(&release, nrel, &cap, ext, nb);
	}
	return release;
}

SiftManifestScopeRef *
sift_f2s_expect_refs(Relation rel, int nscope)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &n);
	SiftManifestScopeRef *cur = palloc0(Max(nscope, 1) * sizeof(SiftManifestScopeRef));

	for (int s = 0; s < nscope; s++)
		cur[s].scope_ord = (uint16) s;
	for (int i = 0; i < n; i++)
		if (old[i].scope_ord < nscope)
			cur[old[i].scope_ord] = old[i];
	return cur;
}

static SiftExtent *
refs_extents(Relation rel, const SiftManifestScopeRef *refs, const SiftManifestScopeRef *keep, int nrefs, int *nrel)
{
	SiftExtent *release = NULL;
	int			cap = 0;

	*nrel = 0;
	for (int i = 0; i < nrefs; i++)
	{
		int			nb;
		SiftExtent *ext;

		if (!(refs[i].flags & SIFT_SCOPEREF_HELD))
			continue;
		ext = sift_scope_part_blocks(rel, sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0),
									keep == NULL ? NULL : sift_part_open(rel, keep[i].header_blk, keep[i].meta_gen, 0),
									keep == NULL, &nb);
		append_extents(&release, nrel, &cap, ext, nb);
	}
	return release;
}

/* Publish the new summaries in scope order and release the blocks of the summaries (active or prebuilt) they replace in the same commit; returns true if any old extents were released */
bool
sift_f2s_commit_scopes(Relation rel, SiftManifestScopeRef *refs, int nrefs, volatile bool *committed)
{
	int			nrel;
	SiftExtent *release;

	if (nrefs == 0)
		return false;
	release = replaced_extents(rel, refs, nrefs, &nrel);
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.committed = committed,.release = release,.nrelease = nrel});
	sift_f2s_unnamed_named(rel);
	return nrel > 0;
}

static bool
scopes_match_expect(Relation rel, const SiftManifestScopeRef *expect, int nrefs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *cur = sift_manifest_read_scopes(rel, &meta, &n);
	SiftGenMap	cur_map;
	bool		ok = true;

	sift_f2s_gen_map_init(&cur_map, (uint32) Max(n, 1));
	for (int j = 0; j < n; j++)
		sift_f2s_gen_map_put(&cur_map, (uint64) cur[j].scope_ord + 1, (uint32) j);
	for (int i = 0; i < nrefs && ok; i++)
	{
		uint32		j;

		if (sift_f2s_gen_map_find(&cur_map, (uint64) expect[i].scope_ord + 1, &j))
			ok = expect[i].flags != 0 &&
				cur[j].flags == expect[i].flags &&
				cur[j].header_blk == expect[i].header_blk &&
				cur[j].meta_gen == expect[i].meta_gen;
		else
			ok = (expect[i].flags == 0);
	}
	if (cur != NULL)
		pfree(cur);
	return ok;
}

/* The blocks of summaries that no commit named go back to the free space map */
static void
release_made(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	int			nmade = 0;
	SiftExtent *made = refs_extents(rel, refs, NULL, nrefs, &nmade);

	for (int i = 0; i < nrefs; i++)
		refs[i].flags = 0;
	if (nmade > 0)
		sift_fsm_release(rel, made, nmade, InvalidFullTransactionId);
	if (made != NULL)
		pfree(made);
}

void
sift_f2s_release_made_quiet(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	if (refs == NULL || nrefs <= 0)
		return;
	SIFT_PG_TRY_QUIET();
	{
		release_made(rel, refs, nrefs);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
}

/* Compare-and-swap variant for concurrent scope refreshes: rejects stale summaries if another refresh committed first */
static bool
match_and_collect_expect(Relation rel, const SiftManifestScopeRef *expect, const SiftManifestScopeRef *refs, int nrefs, SiftExtent **release_out, int *nrel_out)
{
	volatile bool matched = false;
	SiftExtent *volatile release = NULL;
	int volatile nrel = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		matched = scopes_match_expect(rel, expect, nrefs);
		if (matched)
			release = refs_extents(rel, expect, refs, nrefs, (int *) &nrel);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	*release_out = release;
	*nrel_out = nrel;
	return matched;
}

bool
sift_f2s_commit_scopes_cas(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int nrefs)
{
	int			nrel = 0;
	SiftExtent *volatile release = NULL;
	bool		matched = false;
	volatile bool applied = false;
	volatile bool committed = false;
	MemoryContext old_cx = CurrentMemoryContext;

	if (nrefs == 0)
		return true;
	PG_TRY();
	{
		matched = match_and_collect_expect(rel, expect, refs, nrefs, (SiftExtent **) &release, &nrel);
		if (matched)
		{
			applied = true;
			SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
			(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.expect_scopes = expect,.scope_applied = &applied,
				.committed = &committed,.release = release,.nrelease = nrel});
		}
		if (!applied)
			release_made(rel, refs, nrefs);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!(committed && applied))
		{
			sift_f2s_release_made_quiet(rel, refs, nrefs);
			sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (release != NULL)
		pfree(release);
	sift_f2s_unnamed_named(rel);
	return applied;
}

typedef struct ScopeReadinessKey
{
	Oid			relid;
	Snapshot	snap;
} ScopeReadinessKey;

typedef struct ScopeReadinessMemo
{
	ScopeReadinessKey key;
	uint64		inval;
	CommandId	cid;
	CommandId	snap_cid;
	SiftScopeReadiness status;
} ScopeReadinessMemo;

static HTAB *
readiness_memo_table(MemoryContext cx, uint64 plan)
{
	static HTAB *entries;
	static uint64 epoch;

	return sift_col_plan_memo_htab(&entries, &epoch, cx, plan, "sift planning scope readiness",
								   sizeof(ScopeReadinessKey), sizeof(ScopeReadinessMemo));
}

static SiftScopeReadiness
readiness_uncached(Relation rel, Snapshot snap)
{
	Relation	heap;
	SiftScopeReadiness status;
	int			nstaged;

	if (rel->rd_index == NULL)
		return sift_stage_has_pending(rel) ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
	if (sift_col_rel(rel)->stale)
		return SIFT_SCOPE_STALE;
	heap = table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock);
	status = sift_f2_track_readiness(rel, heap, snap);
	table_close(heap, AccessShareLock);
	if (status != SIFT_SCOPE_READY)
		return status;
	if (sift_stage_rows(rel) > 0)
		return SIFT_SCOPE_STAGED;
	(void) sift_stage_dead(rel, snap, &nstaged);
	return nstaged != 0 ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
}

SiftScopeReadiness
sift_f2s_readiness_memo(Relation rel, Snapshot snap)
{
	uint64		plan;
	MemoryContext cx;
	HTAB	   *ht;
	ScopeReadinessKey key = {0};
	ScopeReadinessMemo *entry;
	uint64		inval;
	CommandId	cid;
	SiftScopeReadiness status;

	if (IsolationIsSerializable())
		return SIFT_SCOPE_SERIALIZABLE;
	if (snap == NULL || snap->snapshot_type != SNAPSHOT_MVCC)
		return SIFT_SCOPE_SNAPSHOT;
	cx = sift_col_plan_memo(&plan);
	if (cx == NULL)
		return readiness_uncached(rel, snap);
	ht = readiness_memo_table(cx, plan);
	key.relid = RelationGetRelid(rel);
	key.snap = snap;
	inval = SharedInvalidMessageCounter;
	cid = GetCurrentCommandId(false);
	entry = hash_search(ht, &key, HASH_FIND, NULL);
	if (entry != NULL && entry->inval == inval && entry->cid == cid && entry->snap_cid == snap->curcid)
		return entry->status;
	status = readiness_uncached(rel, snap);
	entry = hash_search(ht, &key, HASH_ENTER, NULL);
	*entry = (ScopeReadinessMemo) {
		.key = key,
		.inval = inval,
		.cid = cid,
		.snap_cid = snap->curcid,
		.status = status
	};
	return status;
}

typedef struct DerivedReadinessKey
{
	Oid			base_oid;
	Oid			summary_oid;
	Snapshot	snap;
} DerivedReadinessKey;

typedef struct DerivedReadinessMemo
{
	DerivedReadinessKey key;
	uint64		inval;
	CommandId	cid;
	CommandId	snap_cid;
	SiftScopeReadiness status;
} DerivedReadinessMemo;

static HTAB *
derived_readiness_memo_table(MemoryContext cx, uint64 plan)
{
	static HTAB *entries;
	static uint64 epoch;

	return sift_col_plan_memo_htab(&entries, &epoch, cx, plan, "sift planning derived scope readiness",
								   sizeof(DerivedReadinessKey), sizeof(DerivedReadinessMemo));
}

static bool
derived_summary_parts_bridged(Relation base, Relation summary, const SiftPlanSnapshot *plan, const SiftManifestScopeRef *ref)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift scope bridge check");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	bool		ok = true;

	sift_horizon_vacuum_read_begin(summary);
	PG_TRY();
	{
		SiftScopeMeta m;

		sift_f2_scope_open_ref(summary, ref, &m, SIFT_SMETA_OPEN_LAZY_TOPK);
		if (m.hdr.nparts > 0)
		{
			SiftGenMap	live;
			uint32		nplan = 0;
			uint64	   *retired = palloc(m.hdr.nparts * sizeof(uint64));
			uint32		nretired = 0;

			for (int k = 0; k < plan->npartitions; k++)
				nplan += plan->partlists[k].nparts;
			sift_f2s_gen_map_init(&live, Max(nplan, 1U));
			for (int k = 0; k < plan->npartitions; k++)
				for (int j = 0; j < plan->partlists[k].nparts; j++)
					sift_f2s_gen_map_put(&live, plan->partlists[k].parts[j].part_gen, 0);
			for (uint32 i = 0; i < m.hdr.nparts; i++)
			{
				const SiftScopePartMapEntry *e = sift_scope_part_at(&m, i, &(SiftScopePartMapEntry) {0});
				uint32		at;

				if (e->part_gen != 0 && !sift_f2s_gen_map_find(&live, e->part_gen, &at))
					retired[nretired++] = e->part_gen;
			}
			if (nretired > 0)
			{
				SiftGenMap	named, covered;
				uint64		unnamed_rows = 0;

				sift_f2s_meta_map(&m, &named);
				sift_f2s_gen_map_init(&covered, Max(nplan, 1U));
				ok = sift_f2s_bridge_coverage(base, retired, nretired, &live, &named, &covered, &unnamed_rows);
			}
		}
		sift_scope_meta_close(&m);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(summary);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scratch);
	}
	PG_END_TRY();
	return ok;
}

static SiftScopeReadiness
derived_readiness_uncached(Relation base, Relation summary)
{
	SiftScopeStorage storage = {.base = base, .summaries = summary};
	SiftManifestScopeRef ref = {0};
	SiftDerivedLinkHeader header = {0};
	const SiftPlanSnapshot *plan;
	bool		found = false;

	if (!sift_index_ready(summary) || sift_index_quarantined(summary))
		return SIFT_SCOPE_STALE;
	if (!sift_scope_am_ref_header(&storage, &ref, &header, &found))
		return (found && header.derived_state == SIFT_DERIVED_STALE) ? SIFT_SCOPE_STALE : SIFT_SCOPE_READY;
	plan = sift_plan_cache_get_plan(base);
	if (plan == NULL || header.synced_base_manifest_version == plan->manifest_version)
		return SIFT_SCOPE_READY;
	return derived_summary_parts_bridged(base, summary, plan, &ref) ? SIFT_SCOPE_READY : SIFT_SCOPE_STALE;
}

SiftScopeReadiness
sift_f2s_derived_readiness(Relation base, Relation summary, Snapshot snap)
{
	SiftScopeReadiness status = sift_f2s_readiness(base, snap);
	uint64		plan;
	MemoryContext cx;
	HTAB	   *ht;
	DerivedReadinessKey key = {0};
	DerivedReadinessMemo *entry;
	uint64		inval;
	CommandId	cid;

	if (status != SIFT_SCOPE_READY)
		return status;
	cx = sift_col_plan_memo(&plan);
	if (cx == NULL)
		return derived_readiness_uncached(base, summary);
	ht = derived_readiness_memo_table(cx, plan);
	key.base_oid = RelationGetRelid(base);
	key.summary_oid = RelationGetRelid(summary);
	key.snap = snap;
	inval = SharedInvalidMessageCounter;
	cid = GetCurrentCommandId(false);
	entry = hash_search(ht, &key, HASH_FIND, NULL);
	if (entry != NULL && entry->inval == inval && entry->cid == cid && entry->snap_cid == snap->curcid)
		return entry->status;
	status = derived_readiness_uncached(base, summary);
	entry = hash_search(ht, &key, HASH_ENTER, NULL);
	*entry = (DerivedReadinessMemo) {
		.key = key,
		.inval = inval,
		.cid = cid,
		.snap_cid = snap->curcid,
		.status = status
	};
	return status;
}
