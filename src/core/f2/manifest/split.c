/*
 * core/f2/manifest/split.c - the split of a partition at a key and the merge of two neighbours (core/f2/manifest/manifest.h): each one change of the directory under the locks of both partitions.
 */
#include "core/host.h"

#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"

typedef struct SplitArg
{
	uint64		part_id;
	const uint8 *key_lo;
	const uint8 *split_key;
	uint64		new_id;
} SplitArg;

/* A partition still holds rows outside its parts: a slab, pending deletes or a column delta chain. Only partitions made of parts split or merge */
static bool
entry_unsettled(Relation rel, const SiftPartitionEntry *e)
{
	if (sift_partentry_is_tail_backed(e))
	{
		SiftPartTailView v;

		sift_part_tail_read(rel, e, &v);
		return v.l0_head != InvalidBlockNumber || v.pd_head != InvalidBlockNumber || v.has_col_delta;
	}
	return e->l0_slab_blk != InvalidBlockNumber || e->pend_del_blk != InvalidBlockNumber || (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
}

static void
retire_empty_tail(Change *ch, SiftPartitionEntry *e)
{
	BlockNumber tblk = sift_partentry_disk_tail_blk(e);

	if (tblk == InvalidBlockNumber)
		return;
	sift_mf_blk_add(&ch->struct_release, tblk);
	sift_mf_note_tail_bump(ch, e->part_id);
	sift_partentry_encode_tail(e, InvalidBlockNumber);
	e->flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	sift_mf_refresh_hot_active(e);
}

static void
build_split(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	SplitArg   *a = arg;
	SiftPartitionEntry *ent, neu;
	SiftPartDesc *parts;
	int			n;

	sift_mf_read_leaves(rel, t, sift_mf_find_leaf(t, a->key_lo), 1, ch, 2);
	ent = &ch->ents[sift_mf_find_entry_idx(ch, a->part_id, a->key_lo)];
	if (bound_cmp(a->split_key, ent->key_lo) <= 0 || (!bound_inf(ent->key_hi) && bound_cmp(a->split_key, ent->key_hi) >= 0))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": the split key is not inside partition %llu", RelationGetRelationName(rel),
																		 (unsigned long long) a->part_id)));
	if (entry_unsettled(rel, ent))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partition %llu still holds a slab, pending deletes or a column delta chain", RelationGetRelationName(rel),
																				  (unsigned long long) a->part_id),
						errhint("Flush its slab, fold its deletes and its column deltas first: only partitions made of parts split.")));
	parts = sift_mf_read_parts_chain(rel, ent, &n, NULL, &t->pages, NULL);
	for (int i = 0; i < n; i++)
		if (bound_cmp(parts[i].key_hi, a->split_key) >= 0)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": part %llu of partition %llu reaches the split key", RelationGetRelationName(rel),
																					  (unsigned long long) parts[i].part_gen, (unsigned long long) a->part_id),
							errhint("Compact the partition so that no part spans the split key.")));
	retire_empty_tail(ch, ent);
	neu = *ent;
	neu.part_id = a->new_id;
	memcpy(neu.key_lo, a->split_key, SIFT_BOUND_BYTES);
	neu.manifest_blk = neu.l0_slab_blk = neu.pend_del_blk = InvalidBlockNumber;
	neu.flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	if (sift_partentry_is_tail_backed(ent))
		sift_partentry_encode_tail(&neu, InvalidBlockNumber);
	neu.nparts = neu.l0_count = 0;
	neu.manifest_gen = 0;
	neu.total_rows = neu.total_dead = neu.total_bytes = 0;
	neu.min_xid = neu.max_xid = InvalidFullTransactionId;
	sift_mf_entry_no_parts_time(&neu);
	memcpy(ent->key_hi, a->split_key, SIFT_BOUND_BYTES);
	memmove(ent + 2, ent + 1, (ch->ents + ch->nents - (ent + 1)) * sizeof(SiftPartitionEntry));
	ent[1] = neu;
	ch->nents++;
	ch->d_partitions = 1;
}

uint64
sift_manifest_split(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *split_key)
{
	SplitArg	a = {.part_id = part_id,.key_lo = key_lo,.split_key = split_key,.new_id = sift_manifest_new_part_id(rel)};
	uint64		ids[2] = {part_id, a.new_id};

	sift_mf_run_change(rel, ids, 2, build_split, &a, NULL, false);
	return a.new_id;
}

typedef struct EmptySplitArg
{
	const uint8 (*keys)[SIFT_BOUND_BYTES];
	int			n;
	uint64		first_id;
} EmptySplitArg;

static void
build_split_empty(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	const EmptySplitArg *a = arg;
	SiftPartitionEntry initial;

	sift_mf_read_leaves(rel, t, 0, 1, ch, a->n);
	initial = ch->ents[0];
	SIFT_INVARIANT(t->meta.manifest_version == 1 && ch->nents == 1 && initial.part_id == 1,
				   "sift: expected a newly initialized manifest");
	for (int i = 0; i < a->n; i++)
	{
		SiftPartitionEntry *ent = &ch->ents[i];

		SIFT_INVARIANT(bound_cmp(a->keys[i], ent->key_lo) > 0 && bound_inf(ent->key_hi), "sift: invalid initial partition bounds");
		ent[1] = initial;
		ent[1].part_id = a->first_id + i;
		memcpy(ent[1].key_lo, a->keys[i], SIFT_BOUND_BYTES);
		memcpy(ent->key_hi, a->keys[i], SIFT_BOUND_BYTES);
	}
	ch->nents += a->n;
	ch->d_partitions = a->n;
}

uint64
sift_manifest_split_empty(Relation rel, const uint8 (*keys)[SIFT_BOUND_BYTES], int n)
{
	EmptySplitArg a = {.keys = keys,.n = n,.first_id = sift_manifest_new_part_ids(rel, n)};

	sift_mf_run_change(rel, NULL, 0, build_split_empty, &a, NULL, false);
	return a.first_id;
}

typedef struct MergeArg
{
	uint64		keep_id;
	const uint8 *keep_lo;
	uint64		drop_id;
	const uint8 *drop_lo;
} MergeArg;

static void
merge_parts(Relation rel, Tree *t, Change *ch, BlkVec *created, SiftPartitionEntry *keep, const SiftPartitionEntry *drop)
{
	SiftPartitionEntry zero = {0};
	const SiftPartitionEntry *first = keep < drop ? keep : drop,
			   *second = keep < drop ? drop : keep;
	int			nf,
				ns;
	SiftPartDesc *pf = sift_mf_read_parts_chain(rel, first, &nf, &ch->old, &t->pages, NULL),
			   *ps = sift_mf_read_parts_chain(rel, second, &ns, &ch->old, &t->pages, NULL);
	SiftPartDesc *parts = repalloc_extended(pf, Max((Size) nf + ns, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	SiftPartitionEntry before = *keep;

	memcpy(parts + nf, ps, ns * sizeof(SiftPartDesc));
	sift_mf_account(ch, drop, &zero);
	sift_mf_fold_entry(keep, parts, nf + ns);
	keep->manifest_gen = sift_manifest_new_gen(rel, 1);
	keep->manifest_blk = nf + ns > 0 ? sift_mf_write_partlist(rel, keep->part_id, keep->manifest_gen, parts, nf + ns, created, &(SiftColDeltaAnchor) {.delta_head_blkno = InvalidBlockNumber}) : InvalidBlockNumber;
	sift_mf_account(ch, &before, keep);
}

static void
build_merge(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	MergeArg   *a = arg;
	int			lk = sift_mf_find_leaf(t, a->keep_lo),
				ld = sift_mf_find_leaf(t, a->drop_lo);
	SiftPartitionEntry *keep, *drop;

	if (abs(lk - ld) > 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	sift_mf_read_leaves(rel, t, Min(lk, ld), lk == ld ? 1 : 2, ch, 0);
	keep = &ch->ents[sift_mf_find_entry_idx(ch, a->keep_id, a->keep_lo)];
	drop = &ch->ents[sift_mf_find_entry_idx(ch, a->drop_id, a->drop_lo)];
	if (entry_unsettled(rel, keep) || entry_unsettled(rel, drop))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partitions %llu and %llu still hold a slab, pending deletes or a column delta chain", RelationGetRelationName(rel),
																				  (unsigned long long) a->keep_id, (unsigned long long) a->drop_id),
								errhint("Flush their slabs, fold their deletes and their column deltas first: only partitions made of parts merge.")));
	if (drop->nparts != 0 && keep->total_bytes + drop->total_bytes >= SIFT_PARTITION_MERGE_BYTES)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partitions %llu and %llu hold %llu bytes together, past the %llu a merge may join", RelationGetRelationName(rel),
																				  (unsigned long long) a->keep_id, (unsigned long long) a->drop_id,
																				  (unsigned long long) (keep->total_bytes + drop->total_bytes), (unsigned long long) SIFT_PARTITION_MERGE_BYTES),
								errhint("Merge neighbours that together hold less than the limit.")));
	if (drop != keep + 1 && drop + 1 != keep)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	retire_empty_tail(ch, keep);
	retire_empty_tail(ch, drop);
	if (drop->nparts != 0)
		merge_parts(rel, t, ch, created, keep, drop);
	if (drop == keep + 1 && memcmp(keep->key_hi, drop->key_lo, SIFT_BOUND_BYTES) == 0)
		memcpy(keep->key_hi, drop->key_hi, SIFT_BOUND_BYTES);
	else if (drop + 1 == keep && memcmp(drop->key_hi, keep->key_lo, SIFT_BOUND_BYTES) == 0)
		memcpy(keep->key_lo, drop->key_lo, SIFT_BOUND_BYTES);
	else
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	memmove(drop, drop + 1, (ch->ents + ch->nents - (drop + 1)) * sizeof(SiftPartitionEntry));
	ch->nents--;
	ch->d_partitions = -1;
}

void
sift_manifest_merge(Relation rel, uint64 keep_id, const uint8 *keep_lo, uint64 drop_id, const uint8 *drop_lo)
{
	MergeArg	a = {keep_id, keep_lo, drop_id, drop_lo};
	uint64		ids[2] = {Min(keep_id, drop_id), Max(keep_id, drop_id)};

	sift_mf_run_change(rel, ids, 2, build_merge, &a, NULL, false);
}
