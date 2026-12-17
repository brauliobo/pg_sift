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
