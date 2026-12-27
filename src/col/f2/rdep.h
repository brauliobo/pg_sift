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

#endif							/* SIFT_COL_F2_RDEP_H */
