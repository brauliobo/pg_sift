/*
 * merge.c - the merge of segments for the SQLite table: rust/crates/sift-sqlite/src/merge.rs writes the live part of every input as one
 * segment, in bounded memory. The output is published and the inputs retired here, in the same SQLite transaction, by two manifest
 * updates, so a rollback or a crash at any point leaves the old segments in place: there is nothing to resume, a repeated merge starts
 * over from the manifest. Which segments to merge is the shared policy (src/bm25/merge/merge.c).
 */
#include "store_int.h"

#include "bm25/runs.h"

#define TIER_BASE	(1024 * 1024)		/* segments below this size are one tier */

SQLITE_EXTENSION_INIT3

/* ---------- merge ---------- */

/* MergeCall of rust/crates/sift-sqlite/src/sys/merge.rs */
typedef struct SqMergeCall
{
	SqStore    *st;
	const sqlite3_api_routines *routines;
	sqlite3    *db;
	const char *schema;
	const char *table;
	const SiftSegEntry *segs;
	size_t		nsegs;
	uint64		gen;
	size_t		budget;
	float4		k1,
				b;
	uint32		chunk_bytes;
	uint32		blocks;				/* in: of the table, out: with the new segment */
	SiftSegEntry entry;				/* out: the generation stays 0 when no document is left */
} SqMergeCall;

extern void sq_merge_segments(SqMergeCall *call, SqFailure *failure);

void
sq_merge(SqStore *st, const uint64 *gens, int n)
{
	SiftSegEntry segs[SIFT_DIR_POLICY_MAX];
	SqMergeCall call = {.st = st, .routines = sqlite3_api, .db = st->db, .schema = st->schema, .table = st->name, .segs = segs, .nsegs = n,
		.budget = (size_t) maintenance_work_mem * 1024, .k1 = (float4) st->opts.base.k1, .b = (float4) st->opts.base.b, .chunk_bytes = st->chunk_bytes};

	SqFailure	failure = {0};

	/* the merge reads the stored rows, not the pages of the cache that wait to be written */
	sq_store_flush_pages(st);
	for (int g = 0; g < n; g++)
		segs[g] = st->dir->segs[sq_store_seg_index(st, gens[g])];
	call.gen = st->next_gen;
	call.blocks = st->hw;
	sq_merge_segments(&call, &failure);
	sq_failure_check(&failure);
	if (call.entry.gen != 0)
	{
		st->hw = call.blocks;
		st->next_gen++;
		sq_store_publish(st, &call.entry);
	}
	for (int g = 0; g < n; g++)
		sq_store_retire(st, gens[g]);
}

/* ---------- policy: bm25/merge/merge.c, with the tiers starting at 1 MiB ---------- */

/* STOR[STOR-PORT-03]: SQLite 24KiB min seg per autocommit txn + 25% dead-doc merge trigger (vs 50%) */
int
sq_merge_pick(SqStore *st, bool force, int fanin, uint64 *sel)
{
	SiftMergePolicy pol = {TIER_BASE, fanin};
	SiftSegEntry in[SIFT_DIR_POLICY_MAX];
	int			n = sift_merge_pick(sq_store_rel(st), &pol, sq_store_dir(st), force, in);

	for (int i = 0; i < n; i++)
		sel[i] = in[i].gen;
	return n;
}
