#ifndef SIFT_COMPACT_LINEAGE_H
#define SIFT_COMPACT_LINEAGE_H

#include "col/f2/compact/compact.h"

struct SiftHybridIn;

#define SIFT_COMPACT_LINEAGE_MAGIC		UINT32_C(0x474E4C43)
#define SIFT_COMPACT_LINEAGE_VERSION	1
#define SIFT_COMPACT_LINEAGE_DICT_CAP	(UINT64_C(2) << 20)

/* Header flags */
#define SIFT_CLNG_WHOLE_PARTS			(UINT32_C(1) << 0)
#define SIFT_CLNG_GRANULE_MAP			(UINT32_C(1) << 1)
#define SIFT_CLNG_GRANULE_CONCAT		(UINT32_C(1) << 2)
#define SIFT_CLNG_DICT_IDENTITY			(UINT32_C(1) << 3)
#define SIFT_CLNG_DICT_REMAPPED			(UINT32_C(1) << 4)
#define SIFT_CLNG_DELTA_FOLDED			(UINT32_C(1) << 5)
#define SIFT_CLNG_DV_EXCISED			(UINT32_C(1) << 6)

/* Per-source flags */
#define SIFT_CLNG_SRC_FOLDED			(UINT32_C(1) << 0)
#define SIFT_CLNG_SRC_DICT_IDENTITY		(UINT32_C(1) << 1)

/* Per-granule flags */
#define SIFT_CLNG_GRAN_EXACT			(UINT32_C(1) << 0)
#define SIFT_CLNG_GRAN_DV_EXCISED		(UINT32_C(1) << 1)
#define SIFT_CLNG_GRAN_FOLDED			(UINT32_C(1) << 2)
#define SIFT_CLNG_GRAN_COL_LINEAGE		(UINT32_C(1) << 3)	/* rewritten granule matched 1:1 via SEC_TRANSFORM_EVENT v2 per-column digests */

/* Per-dict remap flags */
#define SIFT_CLNG_DICT_UNMAPPED			(UINT32_C(1) << 0)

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

extern bool sift_compact_lineage_read_for_ledger(Relation rel, const SiftPart *part,
												 const struct SiftDerivedLedger *previous, SiftCompactLineageView *out);
extern bool sift_compact_lineage_read_desc(Relation rel, const SiftPartDesc *desc, uint32 part_id,
										   const struct SiftDerivedLedger *previous, SiftCompactLineageView *out);
struct SiftU64Set;
extern void sift_compact_lineage_source_gens(Relation rel, const SiftPart *part, struct SiftU64Set *gens);
extern const uint32 *sift_compact_lineage_dict_map(const SiftCompactLineageView *v, uint32 src_idx, uint16 leaf,
												   bool *unmapped, uint32 *ncodes);
extern void *sift_compact_lineage_build_hybrid(const struct SiftHybridCtx *hx, const struct SiftHybridOutGran *grans,
											   uint32 ng, uint64 nrows, bool concat, const SiftCompactResult *res,
											   uint64 *len_out);
extern void *sift_compact_lineage_build_full(Relation rel, const SiftPartSpec *spec,
											 const SiftPartDesc *const *at, const uint32 *src_ngranules, int ngens,
											 const SiftDictMerge *dm, void *fold, bool whole_parts, bool concat,
											 uint64 out_nrows, uint64 *len_out);
extern void *sift_compact_granule_state_build(Relation rel, const SiftPartDesc *const *at,
											  const uint32 *src_ngranules, const struct SiftHybridIn *in, int ngens,
											  void *fold, uint64 *len_out);
extern void *sift_compact_granule_state_build_hybrid(const struct SiftHybridCtx *hx, uint64 *len_out);

#endif
