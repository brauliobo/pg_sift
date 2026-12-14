/*
 * table/f1/mvcc.c - visibility of a row version of a sift_table under every snapshot type (docs/COL-TAM.md section 3).
 *
 * A version is visible when its insertion is (write buffer record: xmin/cmin; column group: frozen, or the xmin/cmin its unit keeps for the row) and no
 * DELETE or UPDATE tombstone of it counts as a deletion for the snapshot. LOCK tombstones never delete.
 */
#include "postgres.h"
#include "core/retry.h"

#include "storage/predicate.h"
#include "utils/hsearch.h"

#include "core/xid_cache.h"
#include "table/f1/table.h"

/* The chains whose settled prefix a backend keeps: one hop each (16 bytes and the hash entry), past them a walk starts from the chain's start */
#define SIFT_TBL_HOPS_MAX	65536

typedef struct TblHop
{
	uint64		from;			/* key */
	uint64		to;
} TblHop;

bool
sift_tbl_xid_aborted(TransactionId xid)
{
	return sift_xid_dirty_status(xid) == SIFT_XSTAT_ABORTED;
}

bool
sift_tbl_hot_next(const SiftTblRel *st, uint64 key, uint64 *succ)
{
	SiftTblDel	del;

	sift_tbl_del_state(st, key, &del);
	*succ = del.succ;
	return del.hot;
}

bool
sift_tbl_f1_chain_end(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax)
{
	SiftTblRel *st = sift_tbl_rel(rel);
	uint64		key = tid;
	bool		have = false;

	*xmin = InvalidTransactionId;
	*cmin = 0;
	*xmax = InvalidTransactionId;
	*cmax = 0;
	sift_tbl_refresh(rel, st);
	sift_tomb_sync(rel, &st->tomb);
	SIFT_RETRY_LOOP(attempt, SIFT_CHAIN_TRIES)
	{
		ItemPointerData ip;
		SiftTblRowVer rv;
		SiftTblDel	del;

		sift_key_to_tid(key, &ip);
		if (!sift_tbl_fetch_lazy(rel, st, &ip, &rv))
			return have;
		if (!have)
		{
			*xmin = TransactionIdIsValid(rv.xmin) ? rv.xmin : FrozenTransactionId;
			*cmin = rv.cmin;
			have = true;
		}
		sift_tbl_free_row(&rv);
		sift_tbl_del_state(st, key, &del);
		if (del.state == SIFT_TBL_DEL_UPDATED && del.hot)
		{
			*xmax = del.xid;
			*cmax = del.cid;
			key = del.succ;
			continue;
		}
		if (del.state == SIFT_TBL_DEL_NONE || del.state == SIFT_TBL_DEL_INPROGRESS)
		{
			*xmax = InvalidTransactionId;
			*cmax = 0;
		}
		else
		{
			*xmax = del.xid;
			*cmax = del.cid;
		}
		return true;
	}
}

bool
sift_tbl_xid_removable(Relation rel, TransactionId xid)
{
	return !TransactionIdIsNormal(xid) || GlobalVisCheckRemovableXid(rel, xid);
}

/* The insertion of rv is visible to snapshot; *dead: no snapshot will ever see it (aborted insertion, killed record) */
bool
sift_tbl_inserted_visible(Snapshot snapshot, const SiftTblRowVer *rv, bool *dead)
{
	TransactionId xmin = rv->xmin;
	SiftXidStatus status;

	*dead = false;
	if (snapshot->snapshot_type == SNAPSHOT_DIRTY)
	{
		snapshot->xmin = snapshot->xmax = InvalidTransactionId;
		snapshot->speculativeToken = 0;
	}
	if (!TransactionIdIsValid(xmin))
		return true;
	if (rv->flags & SIFT_TBL_REC_DEAD)
	{
		*dead = true;
		return snapshot->snapshot_type == SNAPSHOT_ANY;
	}
	switch (snapshot->snapshot_type)
	{
		case SNAPSHOT_ANY:
			return true;
		case SNAPSHOT_MVCC:
			status = sift_xid_mvcc_status(xmin, snapshot, true);
			*dead = status == SIFT_XSTAT_ABORTED;
			return sift_xid_mvcc_visible(status, rv->cmin, snapshot);
		case SNAPSHOT_SELF:
			if (sift_xid_self_visible(xmin))
				return true;
			*dead = !TransactionIdIsInProgress(xmin);
			return false;
		case SNAPSHOT_DIRTY:
		case SNAPSHOT_NON_VACUUMABLE:
			status = sift_xid_dirty_status(xmin);
			if (status == SIFT_XSTAT_RUNNING && snapshot->snapshot_type == SNAPSHOT_DIRTY)
			{
				snapshot->xmin = xmin;
				if (rv->flags & SIFT_TBL_REC_SPEC)
					snapshot->speculativeToken = rv->token;
			}
			break;
		default:
			SIFT_INVARIANT(false, "sift_table: unsupported snapshot type %d", (int) snapshot->snapshot_type);
			return false;
	}
	*dead = status == SIFT_XSTAT_ABORTED;
	return !*dead;
}

SiftTblVerState
sift_tbl_ver_state(Relation rel, Snapshot snapshot, const SiftColVerSum *sum)
{
	SiftTblRowVer rv = {.xmin = sum->xmin_lo};
	bool		dead;

	if (!sum->any)
		return SIFT_TBL_VER_ALL;
	if (snapshot == NULL || snapshot->snapshot_type != SNAPSHOT_MVCC || sum->frozen_rows || sum->xmin_lo != sum->xmin_hi)
		return SIFT_TBL_VER_ROWS;
	if (TransactionIdIsCurrentTransactionId(sum->xmin_lo))
		return sum->cmin_hi < snapshot->curcid ? SIFT_TBL_VER_ALL : SIFT_TBL_VER_ROWS;
	if (sift_tbl_inserted_visible(snapshot, &rv, &dead))
		return SIFT_TBL_VER_ALL;
	if (!dead)
		CheckForSerializableConflictOut(rel, sum->xmin_lo, snapshot);
	return SIFT_TBL_VER_NONE;
}

/*
 * The newest tombstone that deletes key for the snapshot, NULL when none does; the writers of the entries that do not are a serializable conflict out. The newest: a backend
 * that follows a rewritten log holds the entry of a HOT root it read before and gets the frozen one of the new log after it, which leads past the members the rewrite cleared
 */
static const SiftTomb *
ended_by(Relation rel, const SiftTblRel *st, Snapshot snapshot, uint64 key)
{
	const SiftTomb *e,
			   *end = NULL;
	int			n;

	if ((e = sift_tomb_find(&st->tomb, key, &n)) == NULL)
		return NULL;
	for (int i = 0; i < n; i++)
	{
		if (e[i].kind == SIFT_TOMB_LOCK)
			continue;
		if (sift_tomb_deletes(snapshot, &e[i]))
			end = &e[i];
		else if (snapshot->snapshot_type == SNAPSHOT_MVCC && TransactionIdIsValid(e[i].xid) && !TransactionIdDidAbort(e[i].xid))
			CheckForSerializableConflictOut(rel, e[i].xid, snapshot);
	}
	return end;
}

bool
sift_tbl_visible(Relation rel, const SiftTblRel *st, Snapshot snapshot, const SiftTblRowVer *rv)
{
	bool		dead;

	if (!sift_tbl_inserted_visible(snapshot, rv, &dead))
	{
		if (!dead && snapshot->snapshot_type == SNAPSHOT_MVCC)
			CheckForSerializableConflictOut(rel, rv->xmin, snapshot);
		return false;
	}
	return ended_by(rel, st, snapshot, rv->key) == NULL;
}

/* The hops of the log st reads now: none are kept across a rewrite of the log, which may free the versions they lead to */
static HTAB *
hops_of(SiftTblRel *st)
{
	if (st->hops != NULL && st->hops_gen != st->tomb.gen)
	{
		hash_destroy(st->hops);
		st->hops = NULL;
	}
	if (st->hops == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(uint64),.entrysize = sizeof(TblHop),.hcxt = st->cxt};

		/* MEM[MEM-TBL-18]: f1 table relcache ctx (at most SIFT_TBL_HOPS_MAX entries) */
		st->hops = hash_create("sift_table chain hops", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		st->hops_gen = st->tomb.gen;
	}
	return st->hops;
}

/* Does the snapshot pass every member of a chain ended by a committed update no snapshot can miss: the ones that take a committed deletion as one (not the vacuum's) */
static bool
passes_settled(Snapshot snapshot)
{
	return snapshot->snapshot_type == SNAPSHOT_MVCC || snapshot->snapshot_type == SNAPSHOT_DIRTY || snapshot->snapshot_type == SNAPSHOT_SELF;
}

/*
 * The version of the HOT chain from key on that the snapshot sees, or the last one; *dead: every update it went past is one no snapshot can miss. A snapshot that passes
 * settled members starts from where the walks before it found the chain settled, so the walk of a hot row costs the updates since, not its whole chain: the unique and
 * ON CONFLICT checks of a hot key (SNAPSHOT_DIRTY) as well as its reads
 */
uint64
sift_tbl_chain_skip(Relation rel, SiftTblRel *st, Snapshot snapshot, uint64 key, bool *dead)
{
	HTAB	   *hops = passes_settled(snapshot) ? hops_of(st) : NULL;
	const uint64 from = key;
	const TblHop *hop = hops != NULL ? hash_search(hops, &from, HASH_FIND, NULL) : NULL;
	uint64		settled = hop != NULL ? hop->to : from;
	const SiftTomb *e;

	key = settled;
	SIFT_RETRY_LOOP(attempt, SIFT_CHAIN_TRIES)
	{
		e = ended_by(rel, st, snapshot, key);
		if (e == NULL || e->kind != SIFT_TOMB_UPDATE || !(e->flags & SIFT_TOMB_HOT))
			break;
		const bool	gone = sift_tbl_xid_removable(rel, e->xid);

		if (dead)
			*dead &= gone;
		key = e->succ;
		if (gone && settled == e->key)
			settled = key;
	}
	if (hops != NULL && settled != from && (hop != NULL || hash_get_num_entries(hops) < SIFT_TBL_HOPS_MAX))
		((TblHop *) hash_search(hops, &from, HASH_ENTER, NULL))->to = settled;
	return key;
}

/*
 * Does a statement of this transaction delete the row for the snapshot? Then the row is no version of the snapshot whatever its insertion says
 * (it was inserted before): the repeated fetches of the old versions of a key updated many times in one transaction skip reading them
 */
bool
sift_tbl_deleted_by_self(const SiftTblRel *st, Snapshot snapshot, uint64 key)
{
	const SiftTomb *e;
	int			n;

	if ((e = sift_tomb_find(&st->tomb, key, &n)) == NULL)
		return false;
	for (int i = 0; i < n; i++)
		if (e[i].kind != SIFT_TOMB_LOCK && TransactionIdIsCurrentTransactionId(e[i].xid) && sift_tomb_deletes(snapshot, &e[i]))
			return true;
	return false;
}

void
sift_tbl_del_state(const SiftTblRel *st, uint64 key, SiftTblDel *del)
{
	const SiftTomb *e;
	int			n;

	memset(del, 0, sizeof(SiftTblDel));
	del->state = SIFT_TBL_DEL_NONE;
	if ((e = sift_tomb_find(&st->tomb, key, &n)) == NULL)
		return;
	for (int i = 0; i < n; i++)
	{
		SiftXidStatus status = sift_xid_dirty_status(e[i].xid);

		if (e[i].kind == SIFT_TOMB_LOCK)
		{
			if (status == SIFT_XSTAT_SELF)
				del->self_locked = true;
			else if (status == SIFT_XSTAT_RUNNING)
				del->lockxid = e[i].xid;
			continue;
		}
		if (status == SIFT_XSTAT_ABORTED)
			continue;
		if (status == SIFT_XSTAT_SELF)
			del->state = SIFT_TBL_DEL_SELF;
		else if (status == SIFT_XSTAT_RUNNING)
			del->state = SIFT_TBL_DEL_INPROGRESS;
		else
			del->state = e[i].kind == SIFT_TOMB_UPDATE ? SIFT_TBL_DEL_UPDATED : SIFT_TBL_DEL_DELETED;
		del->xid = e[i].xid;
		del->cid = e[i].cid;
		del->succ = e[i].succ;
		del->hot = e[i].kind == SIFT_TOMB_UPDATE && (e[i].flags & SIFT_TOMB_HOT);
	}
}
