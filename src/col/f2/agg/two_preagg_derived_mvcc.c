/*
 * col/f2/agg/two_preagg_derived_mvcc.c - The MVCC verdicts of the derived list parts of one scan: a part whose entity and lookup journals were
 * already found unchanged under the same snapshot from the same or an earlier transaction id is not checked again.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/steps.h"
#include "storage/lmgr.h"
#include "col/f2/agg/two_preagg_derived.h"

#define TWO_MVCC_CACHE_MAX 64

typedef struct TwoMvccCacheEntry
{
	Oid			entity_relid;
	Oid			entity_jrnl_oid;
	RelFileLocator entity_rel_loc;
	RelFileLocator entity_jrnl_loc;
	uint64		entity_lineage;
	TransactionId entity_from;
	AttrNumber	entity_pk_attnum;
	AttrNumber	entity_attr_attnum;
	Oid			lookup_relid;
	Oid			lookup_jrnl_oid;
	RelFileLocator lookup_rel_loc;
	RelFileLocator lookup_jrnl_loc;
	uint64		lookup_lineage;
	TransactionId lookup_from;
	AttrNumber	lk_attr_attnum;
	AttrNumber	lk_key_attnum[2];
	AttrNumber	out_attnum[2];
	uint8		n_out;
	bool		bypass_only;
	char	   *where;
	Snapshot	snap;
	bool		ok;
} TwoMvccCacheEntry;

static inline TransactionId
mvcc_from_xid(Snapshot snap, const SiftConnStamp *stamp)
{
	return TransactionIdPrecedes(snap->xmin, stamp->xmin) ? snap->xmin : stamp->xmin;
}

static bool
mvcc_entry_matches_meta(const TwoMvccCacheEntry *e, const SiftDerivedListPart *dlp, Snapshot snap)
{
	const SiftDerivedListHdr *h = &dlp->hdr;
	const bool	bypass_only = (h->flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;

	if (e->snap != snap || e->bypass_only != bypass_only)
		return false;
	if (e->entity_relid != h->entity_relid || e->entity_jrnl_oid != h->entity_jrnl_oid ||
		!RelFileLocatorEquals(e->entity_rel_loc, h->entity_rel_loc) ||
		!RelFileLocatorEquals(e->entity_jrnl_loc, h->entity_jrnl_loc) ||
		e->entity_pk_attnum != h->entity_pk_attnum || e->entity_attr_attnum != h->entity_attr_attnum)
		return false;
	if (e->lookup_relid != h->lookup_relid || e->lookup_jrnl_oid != h->lookup_jrnl_oid ||
		!RelFileLocatorEquals(e->lookup_rel_loc, h->lookup_rel_loc) ||
		!RelFileLocatorEquals(e->lookup_jrnl_loc, h->lookup_jrnl_loc) ||
		e->lk_attr_attnum != h->lk_attr_attnum || e->n_out != h->n_out ||
		memcmp(e->lk_key_attnum, h->lk_key_attnum, sizeof(e->lk_key_attnum)) != 0 ||
		memcmp(e->out_attnum, h->out_attnum, sizeof(e->out_attnum)) != 0)
		return false;
	if (!bypass_only && (e->entity_lineage != h->entity_stamp.lineage || e->lookup_lineage != h->lookup_stamp.lineage))
		return false;
	if ((e->where == NULL) != (dlp->where == NULL) || (e->where != NULL && strcmp(e->where, dlp->where) != 0))
		return false;
	return true;
}

bool
sift_derived_list_mvcc_cached(List **cache, MemoryContext cache_cx, SiftDerivedListPart *dlp, Snapshot snap)
{
	sift_phase_visit(sift_resource_id(col_journal_lookup_mvcc, mvcc_check_cached_visits, count));
	const SiftDerivedListHdr *h = &dlp->hdr;
	const bool	bypass_only = (h->flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
	const TransactionId entity_from = bypass_only ? InvalidTransactionId : mvcc_from_xid(snap, &h->entity_stamp);
	const TransactionId lookup_from = bypass_only ? InvalidTransactionId : mvcc_from_xid(snap, &h->lookup_stamp);
	TwoMvccCacheEntry *existing_ok = NULL;
	bool		ok;

	SIFT_FIXED_WALK(w, TWO_MVCC_CACHE_MAX);
	foreach_ptr(TwoMvccCacheEntry, e, *cache)
	{
		SIFT_WALK_STEP(w);
		if (!mvcc_entry_matches_meta(e, dlp, snap))
			continue;
		if (e->ok)
		{
			existing_ok = e;
			if (bypass_only ||
				(!TransactionIdPrecedes(entity_from, e->entity_from) && !TransactionIdPrecedes(lookup_from, e->lookup_from)))
			{
				dlp->mvcc_cached = true;
				return true;
			}
		}
		else if (bypass_only || (entity_from == e->entity_from && lookup_from == e->lookup_from))
			return false;
	}
	ok = sift_derived_list_mvcc_ok(dlp, snap);
	if (ok && existing_ok != NULL)
	{
		if (!bypass_only)
		{
			if (TransactionIdPrecedes(entity_from, existing_ok->entity_from))
				existing_ok->entity_from = entity_from;
			if (TransactionIdPrecedes(lookup_from, existing_ok->lookup_from))
				existing_ok->lookup_from = lookup_from;
		}
		/* Existing entry already holds one AccessShareLock on this relation pair. */
		sift_derived_list_unlock(dlp);
		dlp->mvcc_cached = true;
		return true;
	}
	if (list_length(*cache) < TWO_MVCC_CACHE_MAX)
	{
		MemoryContext old = MemoryContextSwitchTo(cache_cx);
		TwoMvccCacheEntry *ent = palloc0(sizeof(*ent));

		*ent = (TwoMvccCacheEntry) {
			.entity_relid = h->entity_relid, .entity_jrnl_oid = h->entity_jrnl_oid,
			.entity_rel_loc = h->entity_rel_loc, .entity_jrnl_loc = h->entity_jrnl_loc,
			.entity_lineage = h->entity_stamp.lineage, .entity_from = entity_from,
			.entity_pk_attnum = h->entity_pk_attnum, .entity_attr_attnum = h->entity_attr_attnum,
			.lookup_relid = h->lookup_relid, .lookup_jrnl_oid = h->lookup_jrnl_oid,
			.lookup_rel_loc = h->lookup_rel_loc, .lookup_jrnl_loc = h->lookup_jrnl_loc,
			.lookup_lineage = h->lookup_stamp.lineage, .lookup_from = lookup_from,
			.lk_attr_attnum = h->lk_attr_attnum, .n_out = h->n_out,
			.bypass_only = bypass_only, .where = dlp->where != NULL ? pstrdup(dlp->where) : NULL,
			.snap = snap, .ok = ok
		};
		memcpy(ent->lk_key_attnum, h->lk_key_attnum, sizeof(ent->lk_key_attnum));
		memcpy(ent->out_attnum, h->out_attnum, sizeof(ent->out_attnum));
		*cache = lappend(*cache, ent);
		MemoryContextSwitchTo(old);
		if (ok)
			dlp->mvcc_cached = true;
	}
	return ok;
}

void
sift_derived_list_close_mvcc_cache(List *mvcc_cache)
{
	SIFT_FIXED_WALK(w, TWO_MVCC_CACHE_MAX);
	foreach_ptr(TwoMvccCacheEntry, e, mvcc_cache)
	{
		SIFT_WALK_STEP(w);
		if (!e->ok)
			continue;
		UnlockRelationOid(e->lookup_jrnl_oid, AccessShareLock);
		UnlockRelationOid(e->lookup_relid, AccessShareLock);
		UnlockRelationOid(e->entity_jrnl_oid, AccessShareLock);
		UnlockRelationOid(e->entity_relid, AccessShareLock);
	}
}
