#ifndef SIFT_CORE_F2_MANIFEST_FFI_H
#define SIFT_CORE_F2_MANIFEST_FFI_H

#include "core/host.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/ffi.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/f2/meta.h"
#include "core/shm/ffi.h"

typedef struct SiftOwnerStats
{
	uint64		probes;
	uint64		checks;
	uint64		reads;
	uint64		writes;
	uint64		staged;
	uint64		retired;
	uint64		conflicts;
	uint64		publications;
	uint64		list_pages;
	uint64		descriptors;
	uint64		locked_pages;
	uint64		spill_read;
	uint64		spill_written;
	uint64		alloc_pages;
	uint64		alloc_wal;
	uint64		queue_pages;
	uint64		queue_wal;
	uint64		node_wal;
	uint64		peak;
} SiftOwnerStats;

extern SiftOwnerStats sift_owner_stats;
extern bool sift_manifest_rehome_owners(Relation rel, BlockNumber cut, uint64 *cursor, int *moved);
extern void sift_manifest_require_owners(Relation rel);

typedef struct SiftManifestBatch SiftManifestBatch;

extern SiftManifestBatch *sift_manifest_batch_begin(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig);
extern void sift_manifest_batch_put(SiftManifestBatch *batch, const SiftPartDesc *part);
extern void sift_manifest_batch_expect(SiftManifestBatch *batch, const SiftPartDesc *input, uint32 dv_len);
extern void sift_manifest_batch_retire(SiftManifestBatch *batch, const SiftExtent *ext, int n);
extern bool sift_manifest_batch_publish(SiftManifestBatch *batch, volatile bool *committed);
extern void sift_manifest_batch_end(SiftManifestBatch *batch);

/* One directory root and its inline entries. Hold the structural read until the walk and its callbacks finish. */
typedef struct SiftManifestWalk
{
	Relation	rel;
	SiftPartitionEntry *inl;
	int			ninl;
	BlockNumber root;
	int			level;
	uint64		version;
	uint32		npartitions;
} SiftManifestWalk;

typedef bool (*SiftManifestPartVisit)(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg);

extern SiftManifestWalk sift_manifest_walk_open(const SiftStructRead *read);
extern bool sift_manifest_walk_partitions(const SiftManifestWalk *walk, SiftManifestPartVisit visit, void *arg);
extern void sift_manifest_walk_close(SiftManifestWalk *walk);

typedef struct SiftSourceDelta
{
	uint64		gen;
	uint64		low;
	uint64		high;
	BlockNumber block;
	uint16		drops;
	uint16		updates;
	uint16		adds;
} SiftSourceDelta;

typedef struct SiftSourceCursor
{
	BlockNumber next;
	uint64		gen;
	uint32		ordinal;
	SiftWalk	chain;
	uint64		reads;
	Size		peak;
	bool		checkpoint;
	Page		image;
	uint16		offset;
	int			depth;
	int			add;
	SiftSourceDelta deltas[SIFT_PARTLIST_DELTA_MAX_DEPTH + 4];
} SiftSourceCursor;

#define SIFT_SOURCE_PAGE_PARTS 16

typedef struct SiftSourcePage
{
	uint32		first;
	uint32		n;
	SiftPartDesc parts[SIFT_SOURCE_PAGE_PARTS];
} SiftSourcePage;

/* Keep the captured entry under its structural read. A partial window owns an unpinned page until close or exhaustion. */
extern void sift_source_begin(SiftSourceCursor *cursor, const SiftPartitionEntry *entry);
extern bool sift_source_next(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *cursor, SiftSourcePage *page);
extern void sift_source_close(SiftSourceCursor *cursor);

#ifdef SIFT_TESTING
extern uint64 sift_test_manifest_partlist_reads;
#endif

static const uint8 sift_mf_zero_bound[SIFT_BOUND_BYTES];

extern uint64 sift_mf_recheck_version(const SiftStructRead *read);

/* log.c: Format 2.1 log-structured manifest deltas and compact custom-RMGR manifest page WAL */
extern void sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image);

extern void sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg);

extern void sift_mf_write_image(Relation rel, BlockNumber blk, const char *image);

#endif	/* SIFT_CORE_F2_MANIFEST_FFI_H */
