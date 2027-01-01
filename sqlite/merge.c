/*
 * merge.c - the merge of segments for the SQLite table: rust/crates/sift-sqlite/src/merge.rs writes the live part of every input as one
 * segment, in bounded memory. The output is published and the inputs retired here, in the same SQLite transaction, by two manifest
 * updates, so a rollback or a crash at any point leaves the old segments in place: there is nothing to resume, a repeated merge starts
 * over from the manifest. Which segments to merge is the shared policy (src/bm25/merge/merge.c).
 */
#include "store_int.h"

SQLITE_EXTENSION_INIT3

/* ---------- merge ---------- */

/* MergeCall of rust/crates/sift-sqlite/src/sys/merge.rs */
typedef struct SqMergeCall
{
	SqSnapshot view;
	const sqlite3_api_routines *routines;
	sqlite3    *db;
	uint64     *selected;
	int         fanin;
	bool        force;
	uint64		gen;
	size_t		budget;
	const SqOptions *opts;
	uint32		chunk_bytes;
	SiftSegEntry entry;				/* out: the generation stays 0 when no document is left */
} SqMergeCall;

extern int sq_merge_segments(SqMergeCall *call, SqFailure *failure);

void
sq_merge(SqStore *st, const uint64 *gens, int n)
{
	SiftSegEntry segs[SIFT_DIR_POLICY_MAX];
	SqMergeCall call = {.view = sq_snapshot(st), .routines = sqlite3_api, .db = st->db,
		.opts = st->opts, .budget = (size_t) maintenance_work_mem * 1024, .chunk_bytes = st->chunk_bytes};

	SqFailure	failure = {0};

	/* the merge reads the stored rows, not the pages of the cache that wait to be written */
	sq_store_flush_pages(st);
	for (int g = 0; g < n; g++)
		segs[g] = st->dir->segs[sq_store_seg_index(st, gens[g])];
	call.gen = st->next_gen;
	call.view.segments = segs;
	call.view.count = n;
	sq_merge_segments(&call, &failure);
	sq_failure_check(&failure);
	if (call.entry.gen != 0)
	{
		st->hw = call.view.blocks;
		st->next_gen++;
		sq_store_publish(st, &call.entry);
	}
	for (int g = 0; g < n; g++)
		sq_store_retire(st, gens[g]);
}

/* ---------- policy: rust/crates/sift-sqlite/src/merge.rs (sift_bm25::merge_policy) ---------- */

/* STOR[STOR-PORT-03]: SQLite 24KiB min seg per autocommit txn + 25% dead-doc merge trigger (vs 50%) */
int
sq_merge_pick(SqStore *st, bool force, int fanin, uint64 *sel)
{
	SqMergeCall call = {.view = sq_snapshot(st), .routines = sqlite3_api, .db = st->db,
		.opts = st->opts, .selected = sel, .force = force, .fanin = fanin};
	SqFailure failure = {0};
	int n = sq_merge_segments(&call, &failure);

	sq_failure_check(&failure);
	return n;
}
