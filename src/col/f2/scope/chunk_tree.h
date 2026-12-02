/*
 * col/f2/scope/chunk_tree.h - Chunked/Page-Tree scope_meta with Hot/Cold Stream Split:
 *   - Scope Manifest Directory Page pointing to up to 128 independent key-range chunks: one hot page, one 64 KiB cold block at most
 *   - Hot Stream: ZSTD + byte-plane transposition, no chunk straddling a page it fits (HDR, KEYDIR, L2_ALL, L2_YEAR, L2_MONTH, DAYBLOCKS, EXCL, ENTITY_MONTH)
 *   - Cold Stream: ZSTD + byte-plane transposition (L1, L0, MONTHMAP, TOPK)
 *   - Cross-query Hot LRU Cache integration (hot_cache.h)
 */
#ifndef SIFT_F2_SCOPE_CHUNK_TREE_H
#define SIFT_F2_SCOPE_CHUNK_TREE_H

#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/scope.h"

#define SIFT_SCOPE_CTREE_MAGIC		0x53435432U /* "SCT2" */
#define SIFT_SCOPE_CTREE_VER		4
#define SIFT_SCOPE_CTREE_MAX_CHUNKS	128
#define SIFT_SCOPE_CHUNK_BYTES		(64U * 1024)
#define SIFT_SCOPE_DICT_FULL_CAP	(1U << 20)
#define SIFT_SCOPE_DICT_CACHE_SLOTS	4
/* STOR[STOR-SCOPE-05]: scope object zstd level 19 (level 22 measured equal at 160k rows), for the streams that may pack into one page; the larger ones take the bulk level */
#define SIFT_SCOPE_PACK_LEVEL		19
#define SIFT_SCOPE_BULK_LEVEL		3

#define SIFT_SCOPE_SUB_PLANES		(UINT32_C(1) << 31)

/* The index entry of one SIFT_SCOPE_CHUNK_BYTES sub-chunk of a packed range: where its bytes are in the blob, their length, the checksum of the raw bytes */
typedef struct ScopeSubChunk
{
	uint64		off;
	uint32		len;			/* high bit SIFT_SCOPE_SUB_PLANES if transposed */
	uint32		crc;
} ScopeSubChunk;

typedef struct ScopeKeyRangeChunk
{
	int64		key_lo;
	int64		key_hi;
	uint64		hot_off;		/* offsets in SEC_SCOPE_HDR, each within one page when it fits one */
	uint64		cold_off;
	uint32		key_first;
	uint32		key_count;
	uint32		l1_first;
	uint32		l1_count;
	uint32		l0_first;
	uint32		l0_count;
	uint32		hot_len;		/* ZSTD + chunk_planes bytes */
	uint32		hot_raw_len;
	uint32		hot_crc;
	uint32		cold_len;		/* ZSTD + chunk_planes bytes */
	uint32		cold_raw_len;
	uint32		cold_crc;
} ScopeKeyRangeChunk;

StaticAssertDecl(sizeof(ScopeKeyRangeChunk) == 80, "ScopeKeyRangeChunk size");

typedef struct ScopeChunkTreeHdr
{
	uint32		magic;
	uint16		version;
	uint16		nchunks;
	uint32		hot_hdr_off;
	uint32		hot_hdr_len;
	uint32		hot_hdr_raw_len;
	uint32		hot_hdr_crc;
	uint64		cold_stream_off;
	uint64		raw_total_len;
	uint64		chunks_off;
	uint64		reserved[2];
} ScopeChunkTreeHdr;

StaticAssertDecl(sizeof(ScopeChunkTreeHdr) == 64, "ScopeChunkTreeHdr size");

typedef struct ScopeChunkReader ScopeChunkReader;

/* Pack flat v2 object bytes/BufFile into chunked Hot/Cold SEC_SCOPE_HDR stream */
extern void sift_scope_ctree_pack(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
								  ScopeChunkReader *old_ctree, const bool *chunk_dirty);

/* Open chunked Hot/Cold SEC_SCOPE_HDR part into SiftScopeMeta (with hot_cache LRU) */
extern bool sift_scope_ctree_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);

/* Chunk-aware lookup helpers when m->chunk_reader != NULL */
extern int	sift_ctree_chunk_for_key(const SiftScopeMeta *m, int64 scope_key);
extern int	sift_ctree_chunk_for_ord(const SiftScopeMeta *m, uint32 key_ord);
extern const SiftScopeMeta *sift_ctree_hot(const SiftScopeMeta *m, int chunk_idx, uint32 *local_ord);
extern const SiftScopeMeta *sift_ctree_cold(const SiftScopeMeta *m, int chunk_idx);
extern const SiftScopeMeta *sift_ctree_cold_for_node(const SiftScopeMeta *m, uint32 node_id, uint32 *local_node);
extern const SiftScopeMeta *sift_ctree_cold_for_slice(const SiftScopeMeta *m, uint32 slice_id, uint32 *local_slice);
extern void sift_ctree_close(void *reader);
extern void sift_ctree_set_rel(void *reader, void *rel);

/* Plane transposition helper shared with pack.c */
typedef struct ScopePlaneSpan
{
	uint32		off;
	uint32		nrec;
	uint32		width;
} ScopePlaneSpan;

typedef struct ScopeSubIndexPatch
{
	uint64		idx_off;
	uint32		nsub;
	ScopeSubChunk *index;
} ScopeSubIndexPatch;

struct ScopeChunkReader
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	MemoryContext cx;
	MemoryContextCallback cleanup_cb;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk *chunks;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nspans;
	uint64		cold_end;
	uint64		hot_hdr_start;
	uint64		dict_start;
	uint64		dict_off;
	uint64		dict_len;
	uint64		em_start;
	uint64		em_off;
	uint64		em_len;
	uint64		route_start;
	uint64		tail_start;
	uint64		rawlen;
	ScopeHotEntry *hot_pin;
	/* In-session decompressed buffers */
	char	   *hot_hdr_raw;
	char	   *tail_raw;
	char	  **hot_buf;
	char	  **cold_buf;
	char	   *dict_buf;
	ScopeSubChunk *dict_subs;
	uint32		dict_nsub;
	uint32		dict_cache_idx[SIFT_SCOPE_DICT_CACHE_SLOTS];
	char	   *dict_cache_buf[SIFT_SCOPE_DICT_CACHE_SLOTS];
	uint32		dict_cache_next;
	char	   *em_buf;
	char	   *route_buf;
};

extern int	sift_scope_plane_spans(const SiftScopeSection *obj, ScopePlaneSpan *spans);
/*
 * [start, start + raw_len) of the raw object as a blob of ZSTD sub-chunks of SIFT_SCOPE_CHUNK_BYTES (each transposed by spans when they cover it): the count, the index, the bytes. The
 * sub-chunks are compressed at the zstd level on the compute threads of the backend (pack_par.c), a window of them at a time within the maintenance memory; *raw_crc_out: the checksum of the whole range
 */
extern void sift_scope_pack_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out);
extern uint64 sift_scope_pack_subs_to(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, uint32 *raw_crc_out, ScopeSubIndexPatch *patch);
extern bool sift_scope_chunk_planes(char *to, const char *from, uint64 off, uint32 len,
									const ScopePlaneSpan *spans, uint32 nspans, bool put);

#endif							/* SIFT_F2_SCOPE_CHUNK_TREE_H */
