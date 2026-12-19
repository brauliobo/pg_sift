/*
 * test/unit/core/f2/split_settled.c - the split of a partition (core/f2/manifest/split.c) refuses one that still holds rows outside its parts, as the merge does: its slab, its pending
 * deletes and its column delta chain stay with the low half and the new partition would not see them. One made of parts splits.
 */
#include "postgres.h"

#include "core/f2/manifest/split.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

static RelationData rel = {.rd_rel = &(FormData_pg_class) {.relname = {"idx"}}};
static SiftPartitionEntry ents[4];
static int	nents;
static uint8 split_key[SIFT_BOUND_BYTES];

void
sift_mf_read_leaves(Relation r, Tree *t, int first, int span, Change *ch, int slack)
{
	ch->ents = ents;
	ch->nents = nents;
}

int
sift_mf_find_leaf(const Tree *t, const uint8 *key_lo)
{
	return 0;
}

int
sift_mf_find_entry_idx(const Change *ch, uint64 part_id, const uint8 *key_lo)
{
	for (int i = 0; i < ch->nents; i++)
		if (ch->ents[i].part_id == part_id)
			return i;
	pgshim_unreached("partition not in the change");
}

SiftPartDesc *
sift_mf_read_parts_chain(Relation r, const SiftPartitionEntry *e, int *n, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	*n = 0;
	return palloc0(sizeof(SiftPartDesc));
}

void
sift_mf_entry_no_parts(SiftPartitionEntry *e)
{
}

uint64
sift_manifest_new_part_id(Relation r)
{
	return 2;
}

uint64
sift_mf_run_change(Relation r, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine)
{
	Tree		t = {0};
	Change		ch = {0};

	build(r, &t, &ch, NULL, arg);
	nents = ch.nents;
	return 0;
}

static void
split(void *arg)
{
	(void) sift_manifest_split(&rel, 1, ents[0].key_lo, split_key);
}

static void
fresh(void)
{
	memset(ents, 0, sizeof(ents));
	ents[0] = (SiftPartitionEntry) {.part_id = 1,.l0_slab_blk = InvalidBlockNumber,.pend_del_blk = InvalidBlockNumber,.manifest_blk = InvalidBlockNumber};
	nents = 1;
}

static void
refused(const char *what, void (*unsettle) (SiftPartitionEntry *))
{
	fresh();
	unsettle(&ents[0]);
	SIFT_CHECKF(!pgshim_try(split, NULL) && pgshim_sqlstate == ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, "a partition with %s splits: %s", what, pgshim_errmsg);
	SIFT_CHECKF(nents == 1 && bound_inf(ents[0].key_hi), "the refused split of a partition with %s changed the directory", what);
	pgshim_reset();
}

static void
slab(SiftPartitionEntry *e)
{
	e->l0_slab_blk = 7;
}

static void
pend_del(SiftPartitionEntry *e)
{
	e->pend_del_blk = 9;
}

static void
col_delta(SiftPartitionEntry *e)
{
	e->flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
}

static void
test_settled_splits(void)
{
	fresh();
	SIFT_CHECKF(pgshim_try(split, NULL), "a partition made of parts does not split: %s", pgshim_errmsg);
	SIFT_CHECKF(nents == 2 && ents[1].part_id == 2 && memcmp(ents[0].key_hi, split_key, SIFT_BOUND_BYTES) == 0 && memcmp(ents[1].key_lo, split_key, SIFT_BOUND_BYTES) == 0,
				"the split did not cut the partition at the key: %d partitions", nents);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	split_key[0] = 1;
	split_key[1] = 0x80;
	test_settled_splits();
	refused("a slab", slab);
	refused("pending deletes", pend_del);
	refused("a column delta chain", col_delta);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_mf_blk_add(BlkVec *b, BlockNumber blk) { pgshim_unreached("sift_mf_blk_add"); }
void sift_mf_refresh_hot_active(SiftPartitionEntry *e) { pgshim_unreached("sift_mf_refresh_hot_active"); }
void sift_part_tail_read(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_read"); }
