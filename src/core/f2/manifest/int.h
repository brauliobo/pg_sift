/*
 * core/manifest/manifest_int.h - what the files of the manifest share: the vectors of blocks, the directory as read, a change of it and the page helpers (core/manifest.c).
 */
#ifndef SIFT_MANIFEST_INT_H
#define SIFT_MANIFEST_INT_H

#include "core/host.h"

#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/shm/struct_epoch.h"

typedef struct BlkVec
{
	BlockNumber *v;
	int			n;
	int			max;
	struct SiftSpool *staged;
	BlockNumber pending;
} BlkVec;

/* The directory as it is at one version: backed by Rust PartDirTreeState */
typedef struct Tree
{
	SiftColMetaPageData meta;
	const SiftPartDirKey *leaves;
	int			nleaves;
	int			pages;
	bool		sparse;
	void	   *rs;
	MemoryContextCallback cb;
} Tree;

/* A change of the directory: the leaves [first, first + span) are replaced by the ones that hold ents, and the totals of the metapage move by the deltas */
typedef struct Change
{
	struct SiftManifestBatch *batch;
	bool		conflict;
	int			first;
	int			span;
	const int  *leaves;
	int		   *offsets;
	SiftPartitionEntry *ents;
	int			nents;
	int64		d_rows;
	int64		d_dead;
	int64		d_bytes;
	int			d_partitions;
	int64		d_l0;
	struct SiftRetire *retire;
	struct OwnerChanges *owners;
	SiftOwnerRoot old_owners;
	SiftOwnerRoot new_owners;
	BlkVec		old;			/* the pages of the lists the change replaces */
	BlkVec		struct_release;	/* retired PartTail / CDDIR pages routed to struct_q */
	const SiftExtent *release;
	int			nrelease;
	bool		set_scopes;		/* the scope directory is replaced: the head page, the refs in all and the generation of the new chain */
	BlockNumber scope_dir_blk;
	uint32		nscopes;
	uint64		scope_dir_gen;
	bool		set_tier;		/* the tier directory is replaced: the head page, the refs in all and the generation of the new chain */
	bool		tier_has_v2;	/* at least one v2 ref was added in this commit: set SIFT_F24_REMOTE_OBJECT_V2 */
	BlockNumber tier_dir_blk;
	uint32		ntier_parts;
	uint64		tier_dir_gen;
	bool		set_cd_dir;		/* a partition's column delta anchor names a SIFT_PT_COL_DELTA_DIR: the metapage says so for every reader (SIFT_COMPAT_COL_DELTA_DIR) */
	bool		set_part_tail;	/* a partition entry uses SIFT_PT_PART_TAIL: set SIFT_COMPAT_PART_TAIL on block 0 */
	bool		set_ptal_v2;	/* a partition tail uses PTAL v2 (SiftL0Bounds): set SIFT_F23_PTAL_V2 on block 0 */
	uint64	   *tail_bump_parts;	/* partitions whose PartTail changed in this commit (appends counter bumped after WAL) */
	int			ntail_bump;
	int			tail_bump_cap;
	FullTransactionId new_min_xid;
	uint32		key_sig;		/* the key of the parts the change adds (col/f2/key_sig.h), 0: it adds none of a sift_table */
	bool		key_mixed;		/* it adds parts of two keys */
	uint64		key_cut;		/* the generation from which the parts are in that key, when the change moves the key of the metapage */
	int			key_lists;		/* the lists of partitions it writes again, and the least generation of a part they hold (0: a partition it changes and does not list) */
	uint64		key_least_gen;
	volatile bool *committed;	/* set to true as soon as WAL commit succeeds */
} Change;

#define PLIST(p)	((SiftPartListPageData *) SiftPageGetData(p))
#define PDIR(p)		((SiftPartDirPageData *) SiftPageGetData(p))
#define LEAF(p)		((SiftPartitionEntry *) (SiftPageGetData(p) + sizeof(SiftPartDirPageData)))
#define INTK(p)		((SiftPartDirKey *) (SiftPageGetData(p) + sizeof(SiftPartDirPageData)))

static inline uint32
sift_mf_entry_pack_count(const SiftPartitionEntry *e)
{
	uint32		count = (e->flags & SIFT_PARTENTRY_PACK_MASK) >> SIFT_PARTENTRY_PACK_SHIFT;

	return count != 0 ? count - 1 : Min(e->nparts - e->l0_count, SIFT_PACKED_MIN_BATCH);
}

static const uint8 sift_mf_zero_bound[SIFT_BOUND_BYTES];

static inline bool
bound_inf(const uint8 *hi)
{
	return memcmp(hi, sift_mf_zero_bound, SIFT_BOUND_BYTES) == 0;
}

static inline int
bound_cmp(const uint8 *a, const uint8 *b)
{
	return memcmp(a, b, SIFT_BOUND_BYTES);
}

extern int32_t sift_rs_mf_leaf_search(const SiftPartitionEntry *entries, int32_t n, const uint8_t *key);
extern int32_t sift_rs_mf_int_search(const SiftPartDirKey *keys, int32_t n, const uint8_t *key);

/* The last entry of a page, in key order, whose lower bound is not above key (delegated to sift-f2-manifest). */
static inline int
sift_mf_leaf_search(const SiftPartitionEntry *ents, int n, const uint8 *key)
{
	return (int) sift_rs_mf_leaf_search(ents, n, key);
}

static inline int
sift_mf_int_search(const SiftPartDirKey *keys, int n, const uint8 *key)
{
	return (int) sift_rs_mf_int_search(keys, n, key);
}

/* The oldest of a and xid, where only a normal id counts: a frozen part (min_xid FrozenTransactionId) holds nothing back */
static inline FullTransactionId
sift_mf_older_active(FullTransactionId a, FullTransactionId xid)
{
	return FullTransactionIdIsNormal(xid) && (!FullTransactionIdIsValid(a) || FullTransactionIdPrecedes(xid, a)) ? xid : a;
}

typedef void (*BuildFn) (Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg);

extern void sift_mf_blk_add(BlkVec *b, BlockNumber blk);

static inline void
sift_mf_note_tail_bump(Change *ch, uint64 part_id)
{
	for (int i = 0; i < ch->ntail_bump; i++)
		if (ch->tail_bump_parts[i] == part_id)
			return;
	if (ch->ntail_bump == ch->tail_bump_cap)
	{
		int			new_cap = Max(ch->tail_bump_cap * 2, 4);

		ch->tail_bump_parts = ch->tail_bump_parts == NULL
			? palloc((Size) new_cap * sizeof(uint64))
			: repalloc(ch->tail_bump_parts, (Size) new_cap * sizeof(uint64));
		ch->tail_bump_cap = new_cap;
	}
	ch->tail_bump_parts[ch->ntail_bump++] = part_id;
}

/* Builds the change under the locks of the partitions lock_ids (none: the caller holds them) and publishes it, again from a fresh read of the directory when another commit came first */
extern uint64 sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine);

/* The edit applied to its entry among the leaves the change read */
extern void sift_mf_apply_edit(Relation rel, Tree *t, Change *ch, BlkVec *created, const SiftManifestEdit *e);
extern void sift_mf_apply_tail_edit(Relation rel, Tree *t, Change *ch, BlkVec *created, SiftPartitionEntry *ent, const SiftManifestEdit *e);
extern void sift_mf_collect_range(Relation rel, BlockNumber blk, int level, const uint8 *lo, const uint8 *hi, SiftManifestRead *out, int cap, bool pack);
extern void sift_mf_fold_entry(SiftPartitionEntry *e, const SiftPartDesc *parts, int n);
/* The time bounds of a partition without a part: every range is empty, so that no query that names a time meets it */
extern void sift_mf_entry_no_parts(SiftPartitionEntry *e);
extern void sift_mf_refresh_hot_active(SiftPartitionEntry *e);
extern Page sift_mf_read_image(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, Page copy);
extern BlockNumber sift_mf_stage_block(Relation rel, BlkVec *created, bool preferred);
extern void sift_mf_commit_staged(BlkVec *created);
extern Page sift_mf_read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, int *pages);
extern Page sift_mf_read_dir(Relation rel, BlockNumber blk, uint16 level, int *pages);
extern Tree *sift_mf_read_tree_path(Relation rel, const uint8 *key_lo);
extern Tree *sift_mf_read_tree_paths(Relation rel, const uint8 *keys, int nkeys);
extern int	sift_mf_find_leaf(const Tree *t, const uint8 *key_lo);
extern uint64 sift_mf_recheck_version(const SiftStructRead *read);
extern SiftColMetaPageData sift_mf_read_meta(const SiftStructRead *read, SiftPartitionEntry **inl, int *ninl);
extern int sift_mf_find_key_at(Relation rel, const SiftColMetaPageData *meta, const uint8 *key, SiftPartitionEntry *out);
/* The change of a commit: its leaves read into ch, the entry of a partition in it, its effect on the totals, the record that makes it the manifest (false: another commit moved the version, read again) and the pages of a record that was not made */
extern SiftPartDesc *sift_mf_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor, int *left);
extern SiftPartDesc *sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *e, int *n, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor);
extern BlockNumber sift_mf_write_partlist(Relation rel, uint64 part_id, uint64 gen, const SiftPartDesc *parts, int n, BlkVec *created, const SiftColDeltaAnchor *anchor);

/* log.c: Format 2.1 log-structured manifest deltas and compact custom-RMGR manifest page WAL */
extern SiftColDeltaAnchor sift_mf_partlist_anchor(Relation rel, const SiftPartListPageData *l, const char *page);
extern uint16 sift_mf_peek_head(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor, int *pages);
extern BlockNumber sift_mf_write_delta(Relation rel, uint64 part_id, uint64 gen, BlockNumber prev_blk, uint64 prev_gen, uint16 depth,
									   const uint64 *drop_gens, int ndrop, const SiftPartDesc *add_parts, int nadd,
									   const SiftPartDesc *upd_parts, int nupdate, BlkVec *created, const SiftColDeltaAnchor *anchor);
extern void sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image);

extern bool sift_mf_anchor_get(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor *out);
extern void sift_mf_anchor_put(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor a);
extern bool sift_mf_anchor_evict(void);
extern void sift_mf_read_leaf(Relation rel, Tree *t, int leaf, Change *ch);
extern void sift_mf_read_leaves(Relation rel, Tree *t, int first, int span, Change *ch, int slack);
extern int	sift_mf_find_entry_idx(const Change *ch, uint64 part_id, const uint8 *key_lo);
extern void sift_mf_account(Change *ch, const SiftPartitionEntry *before, const SiftPartitionEntry *after);
extern bool sift_mf_publish(Relation rel, Tree *t, Change *ch, BlkVec *created, volatile uint64 *version,
							volatile SiftManifestPublish *publish);
extern void sift_mf_owner_change(Change *ch, const SiftPartDesc *before, const SiftPartDesc *after);
extern void sift_mf_batch_owners(Change *ch);
extern bool sift_mf_prepare_owners(Relation rel, Tree *t, Change *ch, BlkVec *created);
extern void sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg);
extern void sift_mf_retire_init(Change *ch);
extern void sift_mf_retire(Relation rel, Change *ch, BlkVec *created, SiftExtent extent, bool structural);
extern void sift_mf_prepare_retire(Relation rel, Change *ch, BlkVec *created);
extern void sift_mf_free_created(Relation rel, BlkVec *created);
extern void sift_mf_free_created_quiet(Relation rel, BlkVec *created);

/* combine.c: the commit of an edit of one partition that touches nothing else of the manifest joins the commits of the partitions of the relation that wait for Block 0 (false: it does not, the caller publishes it alone) */
extern bool sift_mf_commit_combined(Relation rel, Change *ch, BlkVec *created, volatile bool *combined_committed, uint64 part_id, const uint8 *key_lo, uint64 *version, int tries);

extern BlockNumber sift_mf_new_page_blk(Relation rel, BlkVec *created);
/* sift_mf_new_page_blk as the SiftBlkAlloc of a chain (core/f2/chain_io.h), created its BlkVec */
extern BlockNumber sift_mf_chain_blk(Relation rel, void *created);
extern void sift_mf_write_image(Relation rel, BlockNumber blk, const char *image);

/* The scope directory (core/manifest/scopedir.c) */
extern void sift_mf_build_scopes(Relation rel, Tree *t, Change *ch, const SiftManifestEdit *e, BlkVec *created);

/* The tier directory (core/manifest/tierdir.c) */
extern void sift_mf_build_tier(Relation rel, Tree *t, Change *ch, const SiftManifestEdit *e, const uint64 *expire_gens, int nexpire, BlkVec *created);
extern void sift_mf_apply_tier(SiftColMetaPageData *m, const Change *ch);
extern void sift_mf_note_key(Relation rel, Change *ch, const SiftManifestEdit *e);
extern void sift_mf_note_key_sig(Change *ch, uint32 sig);
extern void sift_mf_note_list(Change *ch, uint64 least_gen);
extern void sift_mf_key_cut(Relation rel, const SiftColMetaPageData *read, Change *ch);
extern void sift_mf_stamp_change(SiftColMetaPageData *m, const Change *ch);

/* What the blocks a commit releases wait for (release.c) */
extern Buffer sift_mf_lock_release_room(Relation rel, int n, int nstruct);
extern bool sift_manifest_unshared(Relation rel);
extern bool sift_manifest_waits_own_xid(Relation rel, int nrel);

#endif							/* SIFT_MANIFEST_INT_H */
