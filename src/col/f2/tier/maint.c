/*
 * col/f2/tier/maint.c - the step of maintenance that keeps the object storage tier and the TTL of a sift_table (sift.set_tier_policy, sift.set_ttl): the parts older than the retention leave the
 * manifest (a settled part that spans the cutoff is cut at it first), the objects of the parts that left are deleted once every standby and replication slot has replayed that, the eligible parts move to object storage, and the objects no commit names are swept.
 *
 * Every change of the parts of a partition holds the compaction lock of the partition (a compaction of it is skipped, never raced) and, from the read of the parts to the end of its commit, the
 * partition lock, so that a delete or a flush cannot land between the read and the write of the descriptors. A store that cannot be reached is a WARNING and the step ends: the tier is an
 * optional cold copy and must not stop the freezing and the compaction of the rest of the table.
 *
 * The parts of the TTL leave for good, as in TRUNCATE and sift.drop_parts_before: a snapshot of REPEATABLE READ or SERIALIZABLE that reads the relation keeps its lock to the end, so the drop
 * of a partition is made only when AccessExclusiveLock is free at that moment, for the time of its commit; it is never waited for, and the parts it did not drop are planned again by the
 * next pass. The visibility map bits of the dropped parts are cleared before the commit, so that no index-only scan answers a row that is gone.
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xlog.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "col/f2/compact/compact.h"
#include "col/f2/drop/parts.h"
#include "col/f2/part/idx.h"
#include "core/bounds.h"
#include "col/f2/tier/host.h"
#include "col/f2/part/format.h"
#include "col/f2/part/pin_scan.h"
#include "core/derived.h"
#include "core/crash_point.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/f2/gate.h"
#include "core/part_lock.h"
#include "core/wal_conflict.h"
#include "table/wal.h"

#define RANGE_BYTES		(UINT32_C(1) << 16)

typedef struct Step
{
	Relation	rel;
	SiftF2Store *store;
	FullTransactionId horizon;
	TimestampTz now;
	bool		keep_dead;
} Step;

typedef struct TierRun
{
	SiftTierPolicy pol;
	SiftTierBackend *be;
	int			slot;
	int64		cutoff;
} TierRun;

static void
warn_store(const char *what, const SiftTierErr *err)
{
	ereport(WARNING, (errmsg("sift: %s: %s", what, err->msg)));
}

/* The partitions as the manifest has them now: each step re-reads its own under the locks */
static SiftManifestRead
partitions(Relation rel)
{
	return sift_manifest_read_range(rel, NULL, NULL);
}

/* fn on each partition of all while it returns true, each in a context of its own that the next one does not inherit */
static bool
each_partition(const SiftManifestRead *all, bool (*fn) (void *arg, const SiftPartitionEntry *e), void *arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift tier partition");
	MemoryContext old = CurrentMemoryContext;
	bool		go = true;

	for (int i = 0; i < all->n && go; i++)
	{
		MemoryContextSwitchTo(cx);
		go = fn(arg, &all->entries[i]);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		CHECK_FOR_INTERRUPTS();
	}
	MemoryContextDelete(cx);
	return go;
}

static SiftPartitionEntry *
entry_locked(Relation rel, const SiftPartitionEntry *e, SiftManifestRead *mr)
{
	*mr = sift_manifest_read_range(rel, e->key_lo, NULL);
	return mr->n > 0 && mr->entries[0].part_id == e->part_id ? &mr->entries[0] : NULL;
}

/* The chain of column deltas of the partition patched the time column of the slot: the time bounds of its parts do not hold */
static bool
time_dirty(Relation rel, const SiftPartitionEntry *e, int slot)
{
	SiftColDeltaAnchor a = (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 ? sift_manifest_read_col_delta(rel, e) : sift_col_delta_anchor_none();

	return sift_drop_time_dirty(&a, slot);
}

/* ---- TTL ---- */

static void
ttl_commit(const Step *s, int slot, int64 cutoff, const SiftPartitionEntry *e)
{
	int			np,
				nupd = 0,
				nrel;
	SiftPartDesc *parts = sift_manifest_read_parts(s->rel, e, &np);
	SiftTtlPlan *plan = sift_ttl_plan(parts, np, slot, time_dirty(s->rel, e, slot) ? PG_INT64_MIN : cutoff, s->horizon);
	SiftPartDesc *upd = palloc(Max(plan->nmark + plan->nunmark, 1) * sizeof(SiftPartDesc));
	SiftExtent *rel_ext;
	SiftManifestEdit edit;
	SiftPartGenIndex by_gen;

	if (plan->ndrop > 0 && !ConditionalLockRelation(s->rel, AccessExclusiveLock))
		plan->ndrop = 0;
	sift_part_gen_idx_init(&by_gen, parts, np);
	for (int i = 0; i < plan->nmark; i++)
	{
		upd[nupd] = *sift_part_gen_idx_find(&by_gen, plan->mark_gens[i]);
		upd[nupd++].ext_flags |= SIFT_PART_EXT_EXPIRED;
	}
	for (int i = 0; i < plan->nunmark; i++)
	{
		upd[nupd] = *sift_part_gen_idx_find(&by_gen, plan->unmark_gens[i]);
		upd[nupd++].ext_flags &= (uint8) ~SIFT_PART_EXT_EXPIRED;
	}
	sift_part_gen_idx_free(&by_gen);
	if (plan->ndrop + nupd > 0)
	{
		nrel = sift_tier_release_extents(s->rel, e->part_id, parts, np, plan->drop_gens, plan->ndrop, true, &rel_ext);
		if (plan->ndrop > 0)
			nrel = sift_drop_wide_extents(s->rel, s->store, (uint32) e->part_id, parts, np, plan->drop_gens, plan->ndrop, &rel_ext, nrel);
		edit = (SiftManifestEdit) {.part_id = e->part_id,.key_lo = e->key_lo,.drop_gens = plan->drop_gens,.ndrop = plan->ndrop,.update_parts = upd,.nupdate = nupd,
		.release = rel_ext,.nrelease = nrel};
		if (plan->ndrop > 0)
		{
			sift_drop_clear_vm(s->rel, parts, np, plan->drop_gens, plan->ndrop);
			(void) sift_wal_snapshot_conflict(s->rel, InvalidBlockNumber, ReadNextFullTransactionId());
		}
		SIFT_CRASH_POINT_IF(plan->ndrop > 0, f2_ttl_drop_pre_p2);
		sift_manifest_commit(s->rel, &edit);
		SIFT_CRASH_POINT_IF(plan->ndrop > 0, f2_ttl_drop_post_p2);
		ereport(DEBUG1, (errmsg("sift: TTL of \"%s\" partition %llu: %d parts dropped, %d marked, %d unmarked", RelationGetRelationName(s->rel),
								(unsigned long long) e->part_id, plan->ndrop, plan->nmark, plan->nunmark)));
	}
	if (plan->ndrop > 0)
		UnlockRelation(s->rel, AccessExclusiveLock);
	sift_ttl_plan_free(plan);
}

/* The settled parts that straddle the cutoff, read under the partition lock and cut at it by one compaction (which takes the locks itself), so that the commit that follows drops their older side */
static void
ttl_cut(const Step *s, int slot, int64 cutoff, const SiftPartitionEntry *listed)
{
	SiftManifestRead mr;
	SiftPartitionEntry *e;
	SiftPartDesc *parts;
	SiftCompactResult res;
	uint64	   *gens = NULL;
	int			np,
				ncut = 0;

	sift_tier_lock_part(s->rel, listed->part_id);
	e = entry_locked(s->rel, listed, &mr);
	if (e != NULL && !time_dirty(s->rel, e, slot))
	{
		parts = sift_manifest_read_parts(s->rel, e, &np);
		gens = palloc(Max(np, 1) * sizeof(uint64));
		ncut = sift_ttl_cut_gens(parts, np, slot, cutoff, s->horizon, gens);
	}
	sift_tier_unlock_part(s->rel, listed->part_id);
	if (ncut > 0)
		(void) sift_partition_compact_opts(s->rel, e->part_id, e->key_lo, gens, ncut, &s->store->spec, (SiftCompactCut) {.slot = slot,.at = cutoff}, s->horizon, SIFT_COMPACT_TRY_JOIN, false, s->keep_dead, false, &res);
}

typedef struct TtlRun
{
	const Step *s;
	int			slot;
	int64		cutoff;
} TtlRun;

static bool
ttl_partition(void *arg, const SiftPartitionEntry *listed)
{
	const TtlRun *r = arg;
	SiftManifestRead mr;
	SiftPartitionEntry *e;

	ttl_cut(r->s, r->slot, r->cutoff, listed);
	if (!sift_tier_lock_compaction(r->s->rel, listed->part_id))
		return true;
	sift_tier_lock_part(r->s->rel, listed->part_id);
	e = entry_locked(r->s->rel, listed, &mr);
	if (e != NULL)
		ttl_commit(r->s, r->slot, r->cutoff, e);
	sift_tier_unlock_part(r->s->rel, listed->part_id);
	sift_tier_unlock_compaction(r->s->rel, listed->part_id);
	return true;
}

static void
ttl_step(const Step *s, int slot, int64 cutoff)
{
	SiftManifestRead all = partitions(s->rel);
	TtlRun		r = {s, slot, cutoff};

	(void) each_partition(&all, ttl_partition, &r);
	pfree(all.entries);
	sift_derived_request_for_base(s->rel);
}

void
sift_f2_ttl_unmark_all(Relation rel)
{
	Step		s = {.rel = rel,.horizon = InvalidFullTransactionId};

	ttl_step(&s, 0, PG_INT64_MIN);
}

/* ---- the move of a part to object storage ---- */

typedef struct LocalPart
{
	Relation	rel;
	const SiftPart *part;
} LocalPart;

static void
read_local(void *arg, uint64 off, uint64 n, void *dst)
{
	const LocalPart *lp = arg;

	sift_part_read_bytes(lp->rel, lp->part, off, n, dst);
}

/* The header page of the part as the object keeps it: the extents are the blocks of this relation and mean nothing off it, so they are not in it */
static char *
object_image(const SiftPart *p, uint32 *len)
{
	char	   *image = palloc(p->inline_len);
	SiftPartHeaderData *h = (SiftPartHeaderData *) image;

	memcpy(image, p->inline_payload, p->inline_len);
	memset(image + h->extents_off, 0, h->ninline_extents * sizeof(SiftExtent));
	h->total_extents = 0;
	h->ninline_extents = 0;
	h->extlist_blk = InvalidBlockNumber;
	h->fmt21_flags &= ~SIFT_PART_F21_WIDE;
	*len = p->inline_len;
	return image;
}

static int
section_off_cmp(const void *a, const void *b)
{
	uint64		x = (*(const SiftSecDirEntry *const *) a)->off,
				y = (*(const SiftSecDirEntry *const *) b)->off;

	return x < y ? -1 : x > y;
}

/* The ranges a reader may ask for alone: the sections that are in the stream, cut into RANGE_BYTES, each with the checksum of its bytes */
static SiftRemoteRange *
object_ranges(const SiftPart *p, uint32 *nranges)
{
	const SiftSecDirEntry **secs = palloc(Max(p->hdr.nsec, 1) * sizeof(*secs));
	int			ns = 0;
	uint32		n = 0;
	SiftRemoteRange *ranges;

	for (int i = 0; i < p->hdr.nsec; i++)
		if (!(p->secdir[i].flags & SIFT_SEC_FLAG_INLINE) && p->secdir[i].len > 0)
			secs[ns++] = &p->secdir[i];
	qsort(secs, ns, sizeof(*secs), section_off_cmp);
	for (int i = 0; i < ns; i++)
		n += (uint32) ((secs[i]->len + RANGE_BYTES - 1) / RANGE_BYTES);
	ranges = palloc(Max(n, 1) * sizeof(SiftRemoteRange));
	n = 0;
	for (int i = 0; i < ns; i++)
		for (uint64 at = 0; at < secs[i]->len; at += RANGE_BYTES)
		{
			uint32		len = (uint32) Min(RANGE_BYTES, secs[i]->len - at);

			ranges[n] = (SiftRemoteRange) {.col = secs[i]->tag,.granule = (uint32) (at / RANGE_BYTES),.off = secs[i]->off + at,.len = len};
			n++;
		}
	pfree(secs);
	*nranges = n;
	return ranges;
}

/*
 * The commit that makes the part remote: its descriptor as it is now (a delete may have reached it since the upload began), the ref, and the blocks it held. A partition that got a column
 * delta chain during the upload keeps its parts, which the fold of the chain rewrites: the object no commit names is the sweep's.
 */
static void
commit_tiered(const Step *s, const SiftPartitionEntry *listed, const SiftPartDesc *const *uploaded, SiftTierPartRef *refs, int n)
{
	SiftPartitionEntry e;

	if (n == 0 || !sift_tier_lock_compaction(s->rel, listed->part_id))
		return;
	sift_tier_lock_part(s->rel, listed->part_id);
	if (sift_manifest_find_entry(s->rel, listed->part_id, listed->key_lo, &e) && !sift_part_has_col_delta(s->rel, &e))
	{
		int			np,
					nup = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(s->rel, &e, &np);
		SiftPartGenIndex by_gen;
		/* check-memory: allow bounded by SIFT_TIER_BATCH_MAX */
		SiftPartDesc *remote = palloc((Size) n * sizeof(*remote));
		/* check-memory: allow bounded by SIFT_TIER_BATCH_MAX */
		uint64	   *gens = palloc((Size) n * sizeof(*gens));
		SiftExtent *rel_ext;

		sift_part_gen_idx_init(&by_gen, parts, np);
		for (int i = 0; i < n; i++)
		{
			const SiftPartDesc *now = sift_part_gen_idx_find(&by_gen, refs[i].part_gen);

			if (now == NULL || now->header_blk != uploaded[i]->header_blk || (now->ext_flags & (SIFT_PART_EXT_REMOTE | SIFT_PART_EXT_EXPIRED)) != 0)
				continue;
			gens[nup] = now->part_gen;
			remote[nup] = *now;
			remote[nup].ext_flags |= SIFT_PART_EXT_REMOTE;
			remote[nup].section_flags &= ~SIFT_PART_DESC_F21_WIDE;
			remote[nup].header_blk = InvalidBlockNumber;
			Assert(nup < n);
			refs[nup++] = refs[i];
		}
		if (nup > 0)
		{
			int			nrel = sift_tier_release_extents(s->rel, e.part_id, parts, np, gens, nup, false, &rel_ext);
			SiftManifestEdit edit = {.part_id = e.part_id,.key_lo = e.key_lo,.update_parts = remote,.nupdate = nup,.set_tier = refs,.nset_tier = nup,.release = rel_ext,.nrelease = nrel};

			sift_manifest_commit(s->rel, &edit);
			SIFT_CRASH_POINT(f2_tier_evict_post_p2);
		}
		sift_part_gen_idx_free(&by_gen);
		pfree(remote);
		pfree(gens);
	}
	sift_tier_unlock_part(s->rel, listed->part_id);
	sift_tier_unlock_compaction(s->rel, listed->part_id);
}

typedef enum TierMove
{
	TIER_SKIPPED,				/* the part stays: its stream is in its header, it is packed, or its wide values are in blocks of the relation that no object holds */
	TIER_UPLOADED,
	TIER_STORE_FAILED			/* a WARNING says how, and the step ends */
} TierMove;

static TierMove
move_part(const Step *s, const TierRun *t, const SiftPartitionEntry *e, const SiftPartDesc *d, SiftTierPartRef *ref)
{
	SiftPart   *part = sift_part_open_desc(s->rel, d, (uint32) e->part_id);
	LocalPart	lp = {s->rel, part};
	uint32		image_len,
				nranges;
	char	   *image;
	SiftRemoteRange *ranges;
	SiftTierPartSrc src;
	SiftTierErr err = {0};
	char		key[160];
	SiftTierStatus st;

	if (part->is_packed || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM))
		return TIER_SKIPPED;
	/*
	 * Format 2.1 allows tiering of wide parts (SIFT_PART_F21_WIDE), dynamic JSONB parts,
	 * and variant parts with inline SEC_VARIANT_EXC; only skip if Format 2.0 or if a
	 * sift_table part references external PG-fork wide-blob extents (SIFT_COLTAG_WIDE_BLOB).
	 */
	if (sift_part_section(part, SEC_VARIANT_EXC) != NULL)
	{
		if (part->hdr.version < SIFT_PARTHDR_VERSION_2_1)
			return TIER_SKIPPED;
		if (s->rel->rd_rel->relkind != RELKIND_INDEX && sift_f2_exc_has_wide_blob(s->rel, part))
			return TIER_SKIPPED;
	}
	bool		use_v2 = sift_format_version >= SIFT_F2_FMT_2_4;

	image = object_image(part, &image_len);
	ranges = object_ranges(part, &nranges);
	src = (SiftTierPartSrc) {.part_gen = d->part_gen,.part_id = (uint32) e->part_id,.image = image,.image_len = image_len,.stream_len = part->hdr.stream_bytes,
	.read_stream = read_local,.arg = &lp,.ranges = ranges,.nranges = nranges};
	sift_tier_object_key_ver(key, sizeof(key), t->pol.scope_id, s->rel->rd_locator.relNumber, (uint32) e->part_id, d->part_gen, use_v2);
	st = sift_tier_upload_opts(t->be, key, &src, t->pol.policy_id, GetCurrentTimestamp(), use_v2, ref, &err);
	if (st != SIFT_TIER_OK)
	{
		warn_store("cannot move a part to object storage", &err);
		return TIER_STORE_FAILED;
	}
	ref->rel_number = s->rel->rd_locator.relNumber;
	SIFT_CRASH_POINT(f2_tier_upload_post_remote_pre_commit);
	SIFT_F2_GATE(SIFT_F2_GATE_TIER);
	return TIER_UPLOADED;
}

/* The part is read and uploaded in a context of its own, which the next part does not inherit */
static TierMove
tier_one(const Step *s, const TierRun *t, const SiftPartitionEntry *e, const SiftPartDesc *d, SiftTierPartRef *ref)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift tier part");
	MemoryContext old = MemoryContextSwitchTo(cx);
	TierMove	move = move_part(s, t, e, d, ref);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return move;
}

/* Moves the eligible parts of the partition while *budget lasts; false when the store failed */
static bool
tier_partition(const Step *s, const TierRun *t, const SiftPartitionEntry *listed, int *budget)
{
	SiftPartitionEntry e;
	bool		failed = false;

	if (sift_manifest_find_entry(s->rel, listed->part_id, listed->key_lo, &e) && !sift_part_has_col_delta(s->rel, &e))
	{
		int			np,
					n = 0,
					cap;
		SiftPartDesc *parts = sift_manifest_read_parts(s->rel, &e, &np);
		const SiftPartDesc **uploaded;
		SiftTierPartRef *refs;

		cap = Min(*budget, np);
		if (cap <= 0)
		{
			pfree(parts);
			return true;
		}
		/* check-memory: allow bounded by SIFT_TIER_BATCH_MAX */
		uploaded = palloc((Size) cap * sizeof(*uploaded));
		/* check-memory: allow bounded by SIFT_TIER_BATCH_MAX */
		refs = palloc((Size) cap * sizeof(*refs));
		for (int i = 0; i < np && !failed && *budget > 0; i++)
			if (sift_tier_part_eligible(&parts[i], t->slot, t->cutoff))
			{
				TierMove	move = tier_one(s, t, &e, &parts[i], &refs[n]);

				if (move == TIER_UPLOADED)
				{
					Assert(n < cap);
					uploaded[n++] = &parts[i];
					(*budget)--;
				}
				failed = move == TIER_STORE_FAILED;
			}
		commit_tiered(s, &e, uploaded, refs, n);
		pfree(uploaded);
		pfree(refs);
		pfree(parts);
	}
	return !failed;
}

/* ---- the objects of the parts that left, and the ones no commit names ---- */

/* The refs whose grace is over leave the directory in one commit; their objects are the sweep's, which deletes them once its grace is over and every replication slot is past the position it marked them at */
static bool
tier_readers_active(Relation rel)
{
	if (ConditionalLockRelation(rel, AccessExclusiveLock))
	{
		UnlockRelation(rel, AccessExclusiveLock);
		return false;
	}
	return true;
}

static void
delete_due(const Step *s)
{
	int			n;
	const SiftTierPartRef *refs = sift_tier_refs(s->rel, &n);
	uint64	   *due = palloc(Max(n, 1) * sizeof(uint64));
	int			nd = n > 0 ? sift_ttl_due_deletes(refs, n, s->now, due) : 0;

	if (nd > 0 && !tier_readers_active(s->rel))
	{
		SiftManifestRead all = partitions(s->rel);

		if (all.n > 0)
		{
			SiftManifestEdit edit = {.part_id = all.entries[0].part_id,.key_lo = all.entries[0].key_lo,.drop_tier_gens = due,.ndrop_tier = nd};

			sift_tier_lock_part(s->rel, edit.part_id);
			sift_manifest_commit(s->rel, &edit);
			sift_tier_unlock_part(s->rel, edit.part_id);
		}
		pfree(all.entries);
	}
	pfree(due);
}

static SiftTierSweepGate
sweep_gate(const Step *s)
{
	return (SiftTierSweepGate) {
		.now_s = s->now / USECS_PER_SEC,
		.grace_s = sift_tier_grace_us() / USECS_PER_SEC,
		.lsn = GetXLogInsertRecPtr(),
		.slots_lsn = XLogGetReplicationSlotMinimumLSN(),
		.replay_lsn = sift_standby_replay_floor(),
		.readers_active = tier_readers_active(s->rel)
	};
}

static SiftTierStatus
sweep_store(const Step *s, const TierRun *t, SiftTierSweepTally *tally, SiftTierErr *err)
{
	SiftTierListing *page = palloc0(sizeof(*page));
	SiftTierListing *probe = palloc0(sizeof(*probe));
	uint64		scope = t->pol.scope_id;
	char		prefix[32];
	SiftTierStatus st;

	sift_phase_visit(sift_resource_id(col_tier_sweep, sweep_store_visits, count));
	*tally = (SiftTierSweepTally) {0};
	snprintf(prefix, sizeof(prefix), "r%016llx/", (unsigned long long) scope);
	do
	{
		int			n;
		const SiftTierPartRef *refs;

		CHECK_FOR_INTERRUPTS();
		SIFT_F2_GATE(SIFT_F2_GATE_TIER);
		st = t->be->ops->list(t->be, prefix, page, err);
		if (st != SIFT_TIER_OK)
			break;
		refs = sift_tier_refs(s->rel, &n);
		for (int i = 0; i < page->n; i++)
		{
			const char *key = page->keys[i];
			SiftTierSweepGate gate;

			CHECK_FOR_INTERRUPTS();
			if (sift_tier_named(scope, key, refs, n))
				continue;
			st = sift_tier_mark_exists(t->be, scope, key, probe, err);
			if (st != SIFT_TIER_OK)
				break;
			if (probe->n)
				continue;
			if (!ConditionalLockPage(s->rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock))
			{
				tally->busy = true;
				break;
			}
			refs = sift_tier_refs(s->rel, &n);
			gate = sweep_gate(s);
			st = sift_tier_sweep_key(t->be, scope, key, refs, n, &gate, tally, err);
			UnlockPage(s->rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock);
			if (st != SIFT_TIER_OK)
				break;
		}
	} while (st == SIFT_TIER_OK && !tally->busy && page->cursor);
	sift_tier_list_close(t->be, page);
	pfree(probe);
	pfree(page);
	return st;
}

static void
sweep(const Step *s, const TierRun *t)
{
	SiftTierSweepTally tally;
	SiftTierErr err = {0};

	if (sweep_store(s, t, &tally, &err) != SIFT_TIER_OK)
		warn_store("cannot sweep the object store", &err);
	else if (tally.deleted > 0 || tally.marked > 0)
		ereport(LOG, (errmsg("sift: \"%s\": %d objects that no commit names were deleted, %d are kept for the standbys", RelationGetRelationName(s->rel), tally.deleted,
							 tally.marked + tally.waiting)));
}

/* A database copied by CREATE DATABASE ... TEMPLATE has the policy and the tier directory of the original, whose objects they are: it reads them and puts, marks or deletes none */
static bool
policy_of_other_db(const SiftTierPolicy *pol)
{
	return pol->db_oid != MyDatabaseId;
}

int
sift_f2_tier_reclaim(Relation rel, const SiftTierPolicy *pol)
{
	Step		s = {.rel = rel,.now = GetCurrentTimestamp()};
	TierRun		t = {.pol = *pol};
	SiftTierSweepTally tally;
	SiftTierErr err = {0};
	SiftTierStatus st;

	if (policy_of_other_db(pol))
		return 0;
	t.be = sift_tier_backend(pol);
	st = sweep_store(&s, &t, &tally, &err);
	if (tally.busy)
		return -1;
	if (st != SIFT_TIER_OK)
		sift_tier_raise(st, &err, "cannot sweep the object store");
	return tally.marked + tally.waiting;
}

static uint64
tier_backlog_estimate(Relation rel, const SiftManifestRead *all, int slot, int64 cutoff)
{
	uint32		has_time = slot == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;
	uint64		cand = 0;

	for (int i = 0; i < all->n; i++)
	{
		const SiftPartitionEntry *e = &all->entries[i];

		if (sift_part_has_col_delta(rel, e))
			continue;
		if ((e->flags & has_time) != 0 && e->time_min[slot] >= cutoff)
			continue;
		if (e->nparts > e->l0_count)
			cand += (uint64) (e->nparts - e->l0_count);
	}
	uint64		ntiered = sift_col_meta_read(rel).ntier_parts;

	return cand > ntiered ? cand - ntiered : 0;
}

typedef struct TierPass
{
	const Step *s;
	const TierRun *t;
	int			budget;
	bool		failed;
} TierPass;

static bool
tier_next(void *arg, const SiftPartitionEntry *e)
{
	TierPass   *p = arg;

	p->failed = !tier_partition(p->s, p->t, e, &p->budget);
	return !p->failed && p->budget > 0;
}

static bool
tier_step(const Step *s, TierRun *t)
{
	const SiftTierPolicy *pol = &t->pol;
	int			slot = t->slot;
	SiftTierErr err = {0};
	SiftManifestRead all;
	TierPass	pass = {s, t};
	SiftF2Store *store = sift_f2_store_open(s->rel);

	if (policy_of_other_db(pol))
	{
		ereport(WARNING, (errmsg("sift: \"%s\" has the tier policy of the database it was copied from: no part moves", RelationGetRelationName(s->rel)),
						  errhint("Once no part is in object storage, sift.clear_tier_policy and set the policy again.")));
		delete_due(s);
		return false;
	}
	t->be = sift_tier_backend_try(pol, &err);
	if (t->be == NULL || sift_tier_cache_try(pol, &err) == NULL)
	{
		warn_store("the object store of the tier policy cannot be opened", &err);
		return false;
	}
	t->cutoff = sift_tier_cutoff(store, slot, s->now, pol->move_after_us);
	delete_due(s);
	all = partitions(s->rel);
	pass.budget = sift_tier_batch_size(tier_backlog_estimate(s->rel, &all, slot, t->cutoff));
	(void) each_partition(&all, tier_next, &pass);
	pfree(all.entries);
	sift_derived_request_for_base(s->rel);
	return !pass.failed;
}

void
sift_f2_tier_maintain(Relation rel, SiftF2Store *store, FullTransactionId horizon, bool keep_dead)
{
	Step		s = {.rel = rel,.store = store,.horizon = horizon,.now = GetCurrentTimestamp(),.keep_dead = keep_dead};
	SiftTierPolicy tier;
	SiftTtlPolicy ttl;
	bool		has_tier = sift_tier_policy_of(rel, &tier),
				has_ttl = sift_ttl_policy_of(rel, &ttl);
	int			ttl_slot = has_ttl ? sift_tier_time_slot(rel, store, ttl.col) : -1;

	if (has_ttl && ttl_slot < 0)
		ereport(WARNING, (errmsg("sift: the TTL column \"%s\" of \"%s\" is not a time column of the table: the TTL does not run", ttl.col, RelationGetRelationName(rel))));
	if (ttl_slot >= 0 && sift_tbl_decoded(rel))
		ereport(WARNING, (errmsg("sift: \"%s\" is in a logical publication: its TTL does not run", RelationGetRelationName(rel))));
	else if (ttl_slot >= 0)
		ttl_step(&s, ttl_slot, sift_tier_cutoff(store, ttl_slot, s.now, ttl.retention_us));
	if (has_tier && store->spec.time_cols[Max(ttl_slot, 0)] > 0 && ConditionalLockPage(rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock))
	{
		TierRun		t = {.pol = tier, .slot = Max(ttl_slot, 0)};
		bool		complete = tier_step(&s, &t);

		UnlockPage(rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock);
		if (complete)
			sweep(&s, &t);
	}
}
