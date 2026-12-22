/*
 * core/maint/sched_tail.c - the tail cursors of the maintenance table: where an interrupted tail shrink of a relation resumes.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "core/maint/sched.h"

static SiftMaintTailSlot *
tail_slot(SiftMaintShmem *m, Oid db, Oid rel)
{
	for (int i = 0; i < SIFT_MAINT_TAIL_CURSORS; i++)
		if (m->tail[i].rel == rel && m->tail[i].db == db)
			return &m->tail[i];
	return NULL;
}

SiftTailCursor
sift_maint_tail_cursor(Oid rel)
{
	SiftMaintShmem *m;
	SiftTailCursor cursor = {0};
	SiftMaintTailSlot *slot;

	if ((m = sift_maint_table()) == NULL)
		return cursor;
	sift_maint_begin(m);
	if ((slot = tail_slot(m, MyDatabaseId, rel)) != NULL)
		cursor = slot->cursor;
	sift_maint_end(m);
	return cursor;
}

void
sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor)
{
	SiftMaintShmem *m;
	const bool	running = cursor->key[0] != 0 || cursor->progress || cursor->stalls > 0;
	SiftMaintTailSlot *slot;

	if ((m = sift_maint_table()) == NULL)
		return;
	sift_maint_begin(m);
	if ((slot = tail_slot(m, MyDatabaseId, rel)) == NULL && running && (slot = tail_slot(m, InvalidOid, InvalidOid)) == NULL)
		slot = &m->tail[SIFT_RING_SLOT(m->tail_next, SIFT_MAINT_TAIL_CURSORS)];
	if (slot != NULL)
		*slot = running ? (SiftMaintTailSlot) {.db = MyDatabaseId,.rel = rel,.cursor = *cursor} : (SiftMaintTailSlot) {0};
	sift_maint_end(m);
}

#define SIFT_MAINT_CLEAN_LOCAL_SLOTS 32
static SiftMaintCleanStamp local_clean[SIFT_MAINT_CLEAN_LOCAL_SLOTS];
static uint32 local_clean_next;

static SiftMaintCleanStamp *
clean_slot(SiftMaintCleanStamp *arr, int n, Oid db, Oid spc, Oid relnum)
{
	for (int i = 0; i < n; i++)
		if (arr[i].relnum == relnum && arr[i].db == db && arr[i].spc == spc)
			return &arr[i];
	return NULL;
}

bool
sift_maint_clean_get(Oid db, Oid spc, Oid relnum, SiftMaintCleanStamp *out)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintCleanStamp *slot;
	bool		found = false;

	if (!OidIsValid(relnum))
		return false;
	if (m == NULL)
	{
		if ((slot = clean_slot(local_clean, SIFT_MAINT_CLEAN_LOCAL_SLOTS, db, spc, relnum)) != NULL)
		{
			*out = *slot;
			return true;
		}
		return false;
	}
	sift_maint_begin(m);
	if ((slot = clean_slot(m->clean, SIFT_MAINT_CLEAN_SLOTS, db, spc, relnum)) != NULL)
	{
		*out = *slot;
		found = true;
	}
	sift_maint_end(m);
	return found;
}

void
sift_maint_clean_set(const SiftMaintCleanStamp *stamp)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintCleanStamp *slot;

	if (!OidIsValid(stamp->relnum))
		return;
	if (m == NULL)
	{
		if ((slot = clean_slot(local_clean, SIFT_MAINT_CLEAN_LOCAL_SLOTS, stamp->db, stamp->spc, stamp->relnum)) == NULL &&
			(slot = clean_slot(local_clean, SIFT_MAINT_CLEAN_LOCAL_SLOTS, InvalidOid, InvalidOid, InvalidOid)) == NULL)
			slot = &local_clean[local_clean_next++ % SIFT_MAINT_CLEAN_LOCAL_SLOTS];
		*slot = *stamp;
		return;
	}
	sift_maint_begin(m);
	if ((slot = clean_slot(m->clean, SIFT_MAINT_CLEAN_SLOTS, stamp->db, stamp->spc, stamp->relnum)) == NULL &&
		(slot = clean_slot(m->clean, SIFT_MAINT_CLEAN_SLOTS, InvalidOid, InvalidOid, InvalidOid)) == NULL)
		slot = &m->clean[SIFT_RING_SLOT(m->clean_next, SIFT_MAINT_CLEAN_SLOTS)];
	*slot = *stamp;
	sift_maint_end(m);
}

void
sift_maint_clean_invalidate(Oid db, Oid spc, Oid relnum)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintCleanStamp *slot;

	if (!OidIsValid(relnum))
		return;
	if (m == NULL)
	{
		if ((slot = clean_slot(local_clean, SIFT_MAINT_CLEAN_LOCAL_SLOTS, db, spc, relnum)) != NULL)
			*slot = (SiftMaintCleanStamp) {0};
		return;
	}
	sift_maint_begin(m);
	if ((slot = clean_slot(m->clean, SIFT_MAINT_CLEAN_SLOTS, db, spc, relnum)) != NULL)
		*slot = (SiftMaintCleanStamp) {0};
	sift_maint_end(m);
}
