/*
 * col/f2/lookup/raw_cube.h - Format 2.4 lookup-independent intermediate cubes
 * (SEC_LOOKUP_RAW_CUBE, 0x021C).
 *
 * Groups contribution states by (non-derived dims, fk, raw_k0 [, raw_k1] [, bypass])
 * so high-fanout lookup mapping changes remap existing states into new output
 * groups with 0 base granule decodes.
 */
#ifndef SIFT_LOOKUP_RAW_CUBE_H
#define SIFT_LOOKUP_RAW_CUBE_H

#include "utils/hsearch.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rdep.h"

typedef struct SiftLookupDictKey
{
	const char *p;
	uint32		len;
	uint32		hash;
} SiftLookupDictKey;

typedef struct SiftLookupDictEntry
{
	SiftLookupDictKey key;
	uint32		code;
} SiftLookupDictEntry;

extern HTAB *sift_lookup_dict_create(MemoryContext cx, const char *name);
extern bool sift_lookup_dict_intern(HTAB *ht, SiftPartBuf *entries, uint64 *dict_bytes,
									MemoryContext cx, const char *p, uint32 len,
									uint32 hash, uint32 *code_out);
extern uint32 *sift_lookup_dict_write(SiftPartBuf *dict, SiftPartBuf *out);
extern bool sift_lookup_elem_str(const SiftColIn *c, const SiftDictEnc *dict, uint32 e,
								 const char **p, uint32 *len);
extern bool sift_lookup_dict_decode(char *data, uint32 len, int out_idx, bool check_sorted,
									SiftPartDict *dict);

#define SIFT_LOOKUP_RAW_MAGIC	UINT32_C(0x43574152)	/* "RAWC" */
#define SIFT_LOOKUP_RAW_VERSION	1

typedef struct SiftLookupRawHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint16		ncubes;
	uint16		n_raw;
	uint32		dict_off[2];
	uint32		dict_len[2];
	uint32		preagg_off;
	uint32		preagg_len;
} SiftLookupRawHdr;

StaticAssertDecl(sizeof(SiftLookupRawHdr) == 40, "SiftLookupRawHdr must be 40 bytes");

typedef struct SiftLookupRawCubePart
{
	SiftLookupRawHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	const char *pa_sec;
	uint64		pa_len;
} SiftLookupRawCubePart;

typedef struct SiftLookupRawCubeBuild SiftLookupRawCubeBuild;
struct SiftDerivedListCache;

typedef bool (*SiftRawInternFn) (void *arg, int out_idx, const char *p, uint32 len, uint32 hash, uint32 *code_out);
typedef void (*SiftRawNoteRefFn) (void *arg, uint32 slot, int64 fk,
								  const char *p0, uint32 len0,
								  const char *p1, uint32 len1,
								  const char *p2, uint32 len2,
								  const char *o0, uint32 olen0,
								  const char *o1, uint32 olen1);

extern bool sift_lookup_raw_eligible(const SiftPreaggPlan *plan, const SiftDerivedListHdr *h, bool force_f24);
extern SiftLookupRawCubeBuild *sift_lookup_raw_begin(MemoryContext cx, const SiftPreaggPlan *out_plan,
													 const SiftDerivedListHdr *h, uint32 ng, uint64 cap, bool force_f24);
extern bool sift_lookup_raw_add(SiftLookupRawCubeBuild *rc, uint32 g,
								const SiftColIn *cols, const SiftDictEnc *const *dicts,
								int nrows, const bool *selected, uint64 bytes);
extern void sift_lookup_raw_skip_granule(SiftLookupRawCubeBuild *rc, uint32 g);
extern void sift_lookup_raw_abort(SiftLookupRawCubeBuild *rc);
extern uint64 sift_lookup_raw_used(const SiftLookupRawCubeBuild *rc);
extern bool sift_lookup_raw_copy_granule(SiftLookupRawCubeBuild *rc, const SiftDerivedListPart *src,
										 uint32 g, uint32 slot, const SiftGranuleDesc *gd);
extern void *sift_lookup_raw_finish(SiftLookupRawCubeBuild *rc, uint32 ng,
									const SiftDictEnc *const *images, uint64 *len_out);

extern const char *sift_lookup_raw_decode(const void *sec, uint64 len, int ncols,
										  SiftLookupRawHdr *h, SiftPartDict *dict);
extern SiftLookupRawCubePart *sift_lookup_raw_open(Relation rel, const SiftPart *part, MemoryContext cx);

extern bool sift_lookup_raw_remap_granule(SiftPreaggBuild *out_pa,
										  SiftLookupRawCubeBuild *dst_raw,
										  const SiftDerivedListPart *src,
										  uint32 g, uint32 slot,
										  const SiftGranuleDesc *gd,
										  struct SiftDerivedListCache *cache,
										  SiftRawInternFn intern_fn, void *intern_arg,
										  SiftRawNoteRefFn note_ref, void *ref_arg,
										  bool *dependent_out);

#endif							/* SIFT_LOOKUP_RAW_CUBE_H */
