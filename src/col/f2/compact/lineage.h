#ifndef SIFT_COMPACT_LINEAGE_H
#define SIFT_COMPACT_LINEAGE_H

#include "col/f2/compact/compact.h"

struct SiftHybridIn;

typedef struct SiftCompactLineageHdr
{
	uint32		magic;
	uint16		version;
	uint16		reserved;
	uint32		flags;
	uint32		nsources;
	uint32		ngranules;
	uint32		ndicts;
	uint32		ncodes;
	uint32		pad;
	uint64		folded_att_bloom;
	uint64		folded_delta_gen;
	uint64		out_nrows;
} SiftCompactLineageHdr;

StaticAssertDecl(sizeof(SiftCompactLineageHdr) == 56, "SiftCompactLineageHdr must be 56 bytes");

typedef struct SiftCompactLineageSrc
{
	uint64		src_gen;
	uint64		dv_gen;
	uint64		live_rows;
	uint32		ndead;
	uint32		ngranules;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageSrc;

StaticAssertDecl(sizeof(SiftCompactLineageSrc) == 40, "SiftCompactLineageSrc must be 40 bytes");

typedef struct SiftCompactLineageGran
{
	uint32		src_idx;
	uint32		src_granule;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageGran;

StaticAssertDecl(sizeof(SiftCompactLineageGran) == 16, "SiftCompactLineageGran must be 16 bytes");

typedef struct SiftCompactLineageDict
{
	uint16		src_idx;
	uint16		leaf;
	uint32		ncodes;
	uint32		off;
	uint32		flags;
} SiftCompactLineageDict;

StaticAssertDecl(sizeof(SiftCompactLineageDict) == 16, "SiftCompactLineageDict must be 16 bytes");

struct SiftGranuleStateSec;

typedef struct SiftCompactLineageView
{
	SiftCompactLineageHdr hdr;
	const SiftCompactLineageSrc *sources;
	const SiftCompactLineageGran *grans;
	const SiftCompactLineageDict *dicts;
	const uint32 *codes;
	const uint64 *gran_att_bloom;				/* [hdr.ngranules] per-output-granule changed/folded attnum bloom (v2) */
	struct SiftGranuleStateSec *event_folded_gs;	/* per-granule folded col digests synthesized from v2 event (optional) */
	void	   *backing;
	bool		legacy_join;
} SiftCompactLineageView;

struct SiftDerivedLedger;
struct SiftHybridCtx;
struct SiftHybridOutGran;

struct SiftU64Set;

#endif
