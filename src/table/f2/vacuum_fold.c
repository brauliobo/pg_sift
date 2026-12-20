/*
 * table/f2/vacuum_fold.c - folding column deltas for sift_table maintenance.
 */
#include "postgres.h"

#include "access/transam.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/rel.h"

#include "col/f2/f2.h"
#include "core/maint/pace.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"
#include "table/f2/vacuum_fold.h"

/* A partition of sift_tbl_f2_fold_col_deltas, in cx: its parts with column deltas rewritten in the chunks of VACUUM until no chain is left; a part in object storage is not rewritten */
static void
fold_partition(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, FullTransactionId horizon, MemoryContext cx, const char *operation)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	uint64	   *gens = palloc(sizeof(uint64) * Max(np, 1));
	int			ngens = sift_col_delta_fold_gens(rel, e, parts, np, horizon, true, gens, 0);
	bool		remote = false;

	if (ngens > 0)
		sift_vac_compact_chunks(rel, store, e, parts, np, gens, ngens, false, horizon, &(uint64) {UINT64_MAX});
	(void) sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);
	for (int i = 0; i < np; i++)
		remote |= (parts[i].ext_flags & SIFT_PART_EXT_REMOTE) != 0;
	{
		SiftPartitionEntry fresh = sift_col_delta_fresh_entry(rel, e->part_id, e->key_lo);
		SiftPartTailView tv;

		sift_part_tail_read(rel, &fresh, &tv);
		if (tv.has_col_delta)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
							remote ? errmsg("cannot %s \"%s\" while a part in object storage has column updates", operation, RelationGetRelationName(rel)) :
							errmsg("cannot %s \"%s\" while a transaction may still read its column updates", operation, RelationGetRelationName(rel)),
							errhint(remote ? "A part leaves object storage when it expires or when the table is rewritten; sift.tier_status lists them." :
									"Retry once the transactions that updated or read the table have ended.")));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(cx);
}

void
sift_tbl_f2_fold_col_deltas(Relation rel, const char *operation)
{
	FullTransactionId horizon = sift_vac_cutoff_fx(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift table fold partition");
	SiftManifestRead mr;

	sift_tbl_f2_flush_all_slabs(rel);
	mr = sift_manifest_read_range(rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if ((mr.entries[i].flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
		{
			fold_partition(rel, sift_f2_store_open(rel), &mr.entries[i], horizon, cx, operation);
			sift_f2_pace_pay();
		}
	}
	MemoryContextDelete(cx);
	pfree(mr.entries);
}
