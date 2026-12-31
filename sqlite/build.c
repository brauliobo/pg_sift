/*
 * build.c - writing the pending buffer as a segment (rust/crates/sift-sqlite/src/write.rs) and deleting one
 * document from a stored segment. The merge of segments is in merge.c.
 */
#include "store_int.h"

/* WriteCall of rust/crates/sift-sqlite/src/sys/write.rs */
typedef struct SqWriteCall
{
	SqStore    *st;
	uint64		gen;
	size_t		budget;
	float4		k1,
				b;
	uint32		chunk_bytes;
	uint32		blocks;				/* in: of the table, out: with the new segment */
	bool		positions;
	SiftSegEntry entry;				/* out: the generation stays 0 when nothing is left */
} SqWriteCall;

extern void sq_inv_write_segment(SqInv **inv, SqWriteCall *call, SqFailure *failure);

void
sq_inv_write(SqInv **inv, SqStore *st)
{
	SqWriteCall call = {.st = st, .gen = st->next_gen, .budget = (size_t) maintenance_work_mem * 1024,
		.k1 = (float4) st->opts.base.k1, .b = (float4) st->opts.base.b, .chunk_bytes = st->chunk_bytes, .blocks = st->hw,
		.positions = st->opts.base.positions};
	SqFailure	failure = {0};

	sq_inv_write_segment(inv, &call, &failure);
	sq_failure_check(&failure);
	if (call.entry.gen != 0)
	{
		st->hw = call.blocks;
		st->next_gen++;
		sq_store_publish(st, &call.entry);
	}
}

/* ---------- delete ---------- */

bool
sq_delete_key(SqStore *st, SiftKey key)
{
	const SiftDirSnapshot *dir = sq_store_dir(st);
	uint32		sb = sift_block_sb(sift_key_block(key));

	for (int i = 0; i < dir->nsegs; i++)
	{
		SiftSegEntry e = dir->segs[i];
		SiftSegment *seg;
		bool		deleted;

		if (sb < e.sb_lo || sb > e.sb_hi)
			continue;
		seg = sift_seg_open(sq_store_rel(st), &e, CurrentMemoryContext);
		deleted = sift_seg_delete_key(seg, key);
		sift_seg_close(seg);
		if (deleted)
			return true;
	}
	return false;
}
