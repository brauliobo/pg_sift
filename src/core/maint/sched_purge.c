/*
 * core/maint/sched_purge.c - drops the queued and refused maintenance requests of a database, a relation or the parts a vacuum settled.
 */
#include "core/maint/sched_pick.h"

#include "core/u64set.h"

static void purge_slot(SiftMaintShmem *m, int i) { sift_maint_dequeue(m, &m->slot[i]); sift_maint_slot_free(m, i); }

static bool
vacuum_covers(SiftMaintKind kind, uint64 part, uint64 req_seq, TransactionId prepared_xid, uint64 settled_seq, const SiftU64Set *parts)
{
	bool found;

	if (settled_seq == UINT64_MAX)
		return true;
	if (req_seq > settled_seq || prepared_xid != InvalidTransactionId || kind == SIFT_MK_QUARANTINE_MARK)
		return false;
	if (parts == NULL)
		return true;
	if (kind != SIFT_MK_COMPACT_PART)
		return false;
	(void) sift_u64set_probe(parts, part, &found);
	return found;
}

static void
purge(SiftMaintShmem *m, Oid db, Oid rel, uint64 settled_seq, const SiftU64Set *parts)
{
	uint32		kept = 0;

	sift_maint_begin(m);
	if (OidIsValid(rel))
	{
		for (int i = m->rel_head[sift_maint_rel_bucket(db, rel)], next; i >= 0; i = next)
		{
			next = m->slot[i].rel_next;
			if (m->slot[i].db == db && m->slot[i].rel == rel &&
				vacuum_covers(m->slot[i].kind, m->slot[i].part_id, m->slot_seq[i], m->prepared_xid[i], settled_seq, parts))
				purge_slot(m, i);
		}
	}
	else if (m->db_dir_overflow == 0)
	{
		int			d = sift_maint_db_dir_find(m, db);

		for (int i = d >= 0 ? m->db_dir[d].head : -1, next; i >= 0; i = next)
		{
			next = m->slot[i].db_next;
			purge_slot(m, i);
		}
	}
	else
		for (int at = (int) m->nqueued - 1; at >= 0; at--)
			if (m->slot[m->queued[at]].db == db)
				purge_slot(m, m->queued[at]);
	for (uint32 k = 0; k < m->nrefused; k++)
	{
		SiftMaintRefused *f = &m->refused[k];

		if (f->db != db || (OidIsValid(rel) && (f->rel != rel || !vacuum_covers(f->kind, f->part_id, f->req_seq, f->prepared_xid, settled_seq, parts))))
			m->refused[kept++] = *f;
	}
	m->nrefused = kept;
	if (!OidIsValid(rel))
		sift_maint_db_clear_rescan(m, db);
	sift_maint_requeue_refused(m);
	sift_maint_end(m);
}

void sift_maint_db_purge(SiftMaintShmem *m, Oid db) { purge(m, db, InvalidOid, UINT64_MAX, NULL); }
void sift_maint_rel_purge(SiftMaintShmem *m, Oid db, Oid rel) { purge(m, db, rel, UINT64_MAX, NULL); }
void sift_maint_rel_purge_vacuum(SiftMaintShmem *m, Oid db, Oid rel, uint64 settled_seq) { purge(m, db, rel, settled_seq, NULL); }

void sift_maint_part_purge_vacuum(SiftMaintShmem *m, Oid db, Oid rel, const SiftU64Set *parts, uint64 settled_seq) { if (settled_seq != 0) purge(m, db, rel, settled_seq, parts); }
