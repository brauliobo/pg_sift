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
	const SqOptions *opts;
	uint32		chunk_bytes;
	uint32		blocks;				/* in: of the table, out: with the new segment */
	SiftSegEntry entry;				/* out: the generation stays 0 when nothing is left */
} SqWriteCall;

void
sq_inv_write(SqInv **inv, SqStore *st)
{
	SqWriteCall call = {.st = st, .gen = st->next_gen, .opts = st->opts, .budget = (size_t) maintenance_work_mem * 1024,
		.chunk_bytes = st->chunk_bytes, .blocks = st->hw};
	SqFailure	failure = {0};

	sq_inv_op(inv, (SqInvOp) {SQ_INV_WRITE, .write = {&call, &failure}});
	sq_failure_check(&failure);
	if (call.entry.gen != 0)
	{
		st->hw = call.blocks;
		st->next_gen++;
		sq_store_publish(st, &call.entry);
	}
}

/* ---------- delete ---------- */

typedef struct SqEdit
{
	uint32 block;
	uint16 offset, len;
	uint8 bytes[4];
} SqEdit;

extern uint64 sq_inv_delete(const SqSnapshot *view, SiftKey key, SqEdit edits[3], SqFailure *failure);

bool
sq_delete_key(SqStore *st, SiftKey key)
{
	SqSnapshot view = sq_snapshot(st);
	SqFailure failure = {0};
	SqEdit edits[3] = {0};
	uint64 gen = sq_inv_delete(&view, key, edits, &failure);
	const SiftSegEntry *entry;

	sq_failure_check(&failure);
	if (!gen)
		return false;
	entry = &st->dir->segs[sq_store_seg_index(st, gen)];
	if (!(entry->flags & SIFT_SEG_DIRTY))
		sq_store_set_flags(st, gen, entry->flags | SIFT_SEG_DIRTY);
	for (int i = 0; i < 3; i++)
		sq_store_edit(st, edits[i].block, edits[i].offset, edits[i].bytes, edits[i].len);
	return true;
}
