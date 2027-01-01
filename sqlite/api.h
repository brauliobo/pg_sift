/*
 * api.h - the interface between the SQLite virtual table (vtab.c), the segment builder (build.c), the streaming
 * merge (merge.c) and the page store (store.c), which stands in for core/store/store.c.
 */
#ifndef SQAPI_H
#define SQAPI_H

#include "core/host.h"

#include <sqlite3ext.h>

#include "core/sift.h"
#include "core/f1/page.h"
#include "bm25/query/query.h"
#include "bm25/segment/segment.h"

/* rowid <-> document key: block = rowid >> SQ_ROWID_SHIFT, offset = (rowid & mask) + 1; rowids 0 .. 2^37 - 1 */
/* STOR[STOR-PORT-04]: SQ_ROWID_SHIFT=5 (32 docs/pg -> 8x SBs + 50% zero-padded LIVE2 bitmaps; v7 shift=8) */
#define SQ_ROWID_SHIFT	5
#define SQ_ROWID_MAX	((int64_t) 1 << (32 + SQ_ROWID_SHIFT))

/* Layout version of the shadow tables (stored in <t>_config); a table of another version is refused */
#define SQ_STORE_FORMAT	2
#ifndef SQ_VERSION
#error "SQ_VERSION is set by the Makefile from sqlite/VERSION"
#endif

static inline SiftKey
sq_key(int64_t rowid)
{
	return ((uint64) (rowid >> SQ_ROWID_SHIFT) << 16) | (uint64) ((rowid & ((1 << SQ_ROWID_SHIFT) - 1)) + 1);
}

static inline int64_t
sq_rowid(BlockNumber blk, int off)
{
	return ((int64_t) blk << SQ_ROWID_SHIFT) | (off - 1);
}

static inline int64_t
sq_key_rowid(SiftKey key)
{
	return sq_rowid(sift_key_block(key), key & 0xFFFF);
}

typedef struct SqOptions
{
	double		k1, b;
	int			prefix_index;
	bool		case_folding, accent_folding, keyword, positions;
	char		stemmer[16];
	char		fields[SIFT_FIELDS_BYTES];
} SqOptions;

/* Storage geometry and cache size, fixed at CREATE (chunk) or per connection (cache) */
#define SQ_CHUNK_DEFAULT	16384
#define SQ_CACHE_DEFAULT_KIB	(64 * 1024)

/* An error on its way between C and Rust (Failure of rust/crates/sift-sqlite/src/sys/mod.rs), none while the text is empty */
typedef struct SqFailure
{
	bool		corrupt;
	char		text[1024];
} SqFailure;

/* After SQ_CATCH: keeps the error for Rust */
static inline void
sq_failure_keep(SqFailure *f)
{
	f->corrupt = sq_errcode() == ERRCODE_INDEX_CORRUPTED;
	snprintf(f->text, sizeof(f->text), "%s", sq_errmsg());
}

static inline void
sq_failure_check(const SqFailure *f)
{
	if (f->text[0] != '\0')
		sq_error_set(f->corrupt ? ERRCODE_INDEX_CORRUPTED : ERRCODE_INTERNAL_ERROR, "%s", f->text);
}

typedef struct SqDirectory
{
	uint32		version;
	int			nsegs;
	uint64		ndocs;
	SiftSegEntry segs[SIFT_DIR_POLICY_MAX];
} SqDirectory;

extern SqStore *sq_store_new(sqlite3 *db, const char *schema, const char *name, const SqOptions *opts, int chunk_bytes,
							 int cache_kib);
extern void sq_store_free(SqStore *st);
extern int	sq_store_chunk_bytes(const SqStore *st);
extern void sq_store_create_tables(SqStore *st);
extern void sq_store_drop_tables(SqStore *st);
extern void sq_store_rename(SqStore *st, const char *newname);

/* The cache holds at most kib KiB of chunks (plus the pinned ones); changing it drops what is cached */
extern void sq_store_set_cache(SqStore *st, int cache_kib);

/* Loads (or reloads) the directory; with changed_only, only when the committed version moved. true when it did */
extern bool sq_store_refresh(SqStore *st, bool changed_only);
extern const SqDirectory *sq_store_dir(const SqStore *st);
extern BlockNumber sq_store_hw(const SqStore *st);
/* Names what the pages hold now: every commit, edit, rollback and reload gives another value */
extern void sq_store_content(const SqStore *st, uint64 content[2]);

/* Reads and writes the persistent settings of <t>_config */
extern int64_t sq_store_config_get(SqStore *st, const char *key, int64_t dflt);
extern void sq_store_config_set(SqStore *st, const char *key, int64_t value);

/* Publishes / retires segments (rows of the manifest) and writes the dirty pages back; all inside the caller's transaction */
extern void sq_store_publish(SqStore *st, const SiftSegEntry *entry);
extern void sq_store_retire(SqStore *st, uint64 gen);
extern void sq_store_set_flags(SqStore *st, uint64 gen, uint16 flags);
extern void sq_store_flush_pages(SqStore *st);
extern void sq_store_rollback(SqStore *st, bool final);
extern void sq_store_invalidate(SqStore *st, bool discard_edits);

/* After an ERROR inside the engine: forgets the pins its readers held, closes the blob handles */
extern void sq_store_recover(SqStore *st);
extern void sq_store_commit(SqStore *st);
extern void sq_store_hold(SqStore *st, int delta);

/* Brackets every call into the engine: names the store whose pins ReleaseBuffer drops, and checks none is left held */
extern SqStore *sq_store_enter(SqStore *st);
extern void sq_store_leave(SqStore *old);

/* Parallel scans read a fully cached store from several threads: loads every chunk of the live segments (false when they
 * do not fit the cache) and, while on, makes page access lookup-only */
extern bool sq_store_preload(SqStore *st);
extern void sq_store_set_shared(SqStore *st, bool on);

/* Fault injection for the tests: the n-th chunk write of the store raises an error (1) or exits the process (2) */
extern void sq_store_set_fault(SqStore *st, int mode, int64_t after_chunks);

typedef struct SqStoreStats
{
	uint64		chunks_total;		/* rows of the chunk table */
	uint64		bytes_total;
	uint64		cached_bytes;
	uint64		hits;
	uint64		misses;
	uint64		evictions;
	uint32		pinned;
	uint32		slots;
	uint64		pin_leaks;
} SqStoreStats;

extern void sq_store_stats(SqStore *st, SqStoreStats *out);

/* The chunk rows of a segment: [lo, hi] and how many exist, for the integrity check */
extern void sq_store_seg_rows(const SqStore *st, const SiftSegEntry *e, int64_t *lo, int64_t *hi);
extern bool sq_store_rows_between(SqStore *st, int64_t lo, int64_t hi, int64_t *count, int64_t *bytes);
extern int64_t sq_store_rows_total(SqStore *st);

/* ---------- build.c (rust/crates/sift-sqlite/src/write.rs) ---------- */

typedef struct SqInv SqInv;

typedef struct SqAddCall
{
	const uint8 *text;
	size_t		len;
	const SqOptions *opts;
} SqAddCall;

typedef struct SqInvOp
{
	enum { SQ_INV_FREE, SQ_INV_CLEAR, SQ_INV_EMPTY, SQ_INV_POSTINGS, SQ_INV_BYTES, SQ_INV_REMOVE, SQ_INV_ADD, SQ_INV_WRITE, SQ_INV_PREPARE } tag;
	union
	{
		SiftKey key;
		struct { SiftKey key; const SqAddCall *doc; SqFailure *failure; } add;
		struct { struct SqWriteCall *call; SqFailure *failure; } write;
		struct { uint64 content[2]; size_t bytes; } prepare;
	};
} SqInvOp;

extern uint64 sq_inv_op(SqInv **inv, SqInvOp op);

static inline void sq_inv_free(SqInv **inv) { sq_inv_op(inv, (SqInvOp) {.tag = SQ_INV_FREE}); }
static inline bool sq_inv_empty(SqInv **inv) { return sq_inv_op(inv, (SqInvOp) {.tag = SQ_INV_EMPTY}) != 0; }
static inline uint64 sq_inv_postings(SqInv **inv) { return sq_inv_op(inv, (SqInvOp) {.tag = SQ_INV_POSTINGS}); }
static inline uint64 sq_inv_bytes(SqInv **inv) { return sq_inv_op(inv, (SqInvOp) {.tag = SQ_INV_BYTES}); }
static inline bool sq_inv_remove(SqInv **inv, SiftKey key) { return sq_inv_op(inv, (SqInvOp) {SQ_INV_REMOVE, .key = key}) != 0; }
static inline void sq_inv_clear(SqInv **inv) { sq_inv_op(inv, (SqInvOp) {.tag = SQ_INV_CLEAR}); }

/* Writes the live content of inv as one new segment and publishes it */
extern void sq_inv_write(SqInv **inv, SqStore *st);

/* Clears the liveness bit of key in whichever segment holds it; true when it was live */
extern bool sq_delete_key(SqStore *st, SiftKey key);

/* ---------- merge.c ---------- */

/* Merges the live part of the segments of gens[] into one new segment through sorted runs (bounded memory, src/bm25/runs/runs.c),
 * publishes it and retires them in the caller's transaction. Nothing is published when nothing live is left (they are
 * retired all the same) */
extern void sq_merge(SqStore *st, const uint64 *gens, int n);

/* The segments the policy would merge now (tiers of similar size, else the smallest ones when there are too many, else
 * a segment that is mostly dead): their number, in sel. force: all segments. fanin: segments of a tier that trigger it */
extern int	sq_merge_pick(SqStore *st, bool force, int fanin, uint64 *sel);

#endif							/* SQAPI_H */
