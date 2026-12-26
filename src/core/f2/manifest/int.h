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

/* Builds the change under the locks of the partitions lock_ids (none: the caller holds them) and publishes it, again from a fresh read of the directory when another commit came first */
extern uint64 sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine);

/* The time bounds of a partition without a part: every range is empty, so that no query that names a time meets it */
extern Page sift_mf_read_image(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, Page copy);
extern Page sift_mf_read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, int *pages);
extern uint64 sift_mf_recheck_version(const SiftStructRead *read);

/* log.c: Format 2.1 log-structured manifest deltas and compact custom-RMGR manifest page WAL */
extern void sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image);

extern bool sift_mf_anchor_get(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor *out);
extern void sift_mf_anchor_put(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor a);
extern bool sift_mf_anchor_evict(void);
extern bool sift_mf_publish(Relation rel, Tree *t, Change *ch, BlkVec *created, volatile uint64 *version,
							volatile SiftManifestPublish *publish);
extern void sift_mf_batch_owners(Change *ch);
extern void sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg);
extern void sift_mf_retire_init(Change *ch);
extern void sift_mf_prepare_retire(Relation rel, Change *ch, BlkVec *created);

extern BlockNumber sift_mf_new_page_blk(Relation rel, BlkVec *created);
/* sift_mf_new_page_blk as the SiftBlkAlloc of a chain (core/f2/chain_io.h), created its BlkVec */
extern BlockNumber sift_mf_chain_blk(Relation rel, void *created);
extern void sift_mf_write_image(Relation rel, BlockNumber blk, const char *image);

#endif							/* SIFT_MANIFEST_INT_H */
