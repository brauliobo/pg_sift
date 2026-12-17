/*
 * col/f2/rdep.h - Format 2.4 shared reverse dependency postings directory.
 *
 * Maps (domain, binding_id, canonical_dep_key) -> adaptive postings of
 * partition or logical source-slice IDs (inline singleton, delta-varint,
 * delta-varint runs, or dense bitmap).
 */
#ifndef SIFT_COL_F2_RDEP_H
#define SIFT_COL_F2_RDEP_H

#include "core/host.h"
#include "utils/palloc.h"

#define SIFT_RDEP_MAGIC			UINT32_C(0x50454452)	/* "RDEP" */
#define SIFT_RDEP_VERSION		1

#define SIFT_RDEP_DOMAIN_CANDIDATE_ONLY	UINT8_C(0)
#define SIFT_RDEP_DOMAIN_LOOKUP_ENTITY	UINT8_C(1)
#define SIFT_RDEP_DOMAIN_LOOKUP_MAP		UINT8_C(2)
#define SIFT_RDEP_DOMAIN_SCOPE_MEMBER	UINT8_C(3)

#define SIFT_RDEP_ENC_SINGLETON	UINT8_C(0)
#define SIFT_RDEP_ENC_DELTA		UINT8_C(1)
#define SIFT_RDEP_ENC_RUNS		UINT8_C(2)
#define SIFT_RDEP_ENC_BITMAP	UINT8_C(3)

typedef struct SiftRdepDirHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nentries;
	uint32		max_slice;
	uint32		entries_off;
	uint32		key_data_off;
	uint32		post_data_off;
	uint32		total_bytes;
} SiftRdepDirHdr;

typedef struct SiftRdepEntry
{
	uint64		binding_id;
	uint64		key_hash;
	uint32		key_off;
	uint16		key_len;
	uint8		domain;
	uint8		enc;
	uint32		post_off;
	uint32		post_len;
} SiftRdepEntry;

StaticAssertDecl(sizeof(SiftRdepDirHdr) == 32, "SiftRdepDirHdr must be 32 bytes");
StaticAssertDecl(sizeof(SiftRdepEntry) == 32, "SiftRdepEntry must be 32 bytes");

static inline uint64
sift_rdep_i64_key(int64 v)
{
	return ((uint64) v) ^ (UINT64_C(1) << 63);
}

extern uint32 sift_varint_put(uint8 *dst, uint64 v);
extern bool sift_varint_get(const uint8 **p, const uint8 *end, uint64 *out);

typedef struct SiftRdepRec
{
	uint64		binding_id;
	uint64		key_hash;
	uint32		key_off;
	uint32		slice_id;
	uint16		key_len;
	uint8		domain;
	uint8		pad;
} SiftRdepRec;

typedef struct SiftRdepBuilder
{
	MemoryContext cx;
	SiftRdepRec *recs;
	uint32		nrecs;
	uint32		rcap;
	char	   *keys;
	uint64		keys_len;
	uint64		keys_cap;
	uint64		max_bytes;
	bool		overflow;
} SiftRdepBuilder;

typedef void (*SiftRdepSliceCb) (void *arg, uint32 slice_id);

typedef struct SiftRdepBmCtx
{
	uint8	   *bm;
	uint32		limit;
	uint32		nset;
} SiftRdepBmCtx;

extern void sift_rdep_mark_bm(void *arg, uint32 slice_id);

extern void sift_rdep_builder_init(SiftRdepBuilder *b, MemoryContext cx, uint64 max_bytes);
extern void sift_rdep_builder_free(SiftRdepBuilder *b);
extern void sift_rdep_add_i64(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, int64 key, uint32 slice_id);
extern void sift_rdep_add_hash(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, uint64 key_hash, uint32 slice_id);
extern void sift_rdep_add_composite(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, uint64 key_hash,
									const char *p0, uint32 len0,
									const char *p1, uint32 len1,
									const char *p2, uint32 len2,
									uint32 slice_id);
extern void *sift_rdep_builder_finish(SiftRdepBuilder *b, uint32 max_slice, uint64 *len_out);

extern const char *sift_rdep_validate_header(const void *data, uint64 len);
extern const char *sift_rdep_validate(const void *data, uint64 len);
extern void sift_rdep_for_each(const void *data, uint64 len,
							   void (*cb) (void *arg, uint8 domain, uint64 binding_id,
										   uint64 key_hash, uint32 slice_id),
							   void *arg);
extern void sift_rdep_for_each_key(const void *data, uint64 len,
								   void (*cb) (void *arg, uint8 domain, uint64 binding_id,
											   uint64 key_hash),
								   void *arg);
extern bool sift_rdep_lookup_i64(const void *data, uint64 len, uint8 domain, uint64 binding_id,
								 int64 key, SiftRdepSliceCb cb, void *arg);
extern bool sift_rdep_lookup_hash(const void *data, uint64 len, uint8 domain, uint64 binding_id,
								  uint64 key_hash, const char *canon, uint32 canon_len,
								  SiftRdepSliceCb cb, void *arg);
extern uint32 sift_rdep_encode_composite(const char *p0, uint32 len0,
										 const char *p1, uint32 len1,
										 const char *p2, uint32 len2,
										 char *dst, uint32 dst_cap);

#endif							/* SIFT_COL_F2_RDEP_H */
