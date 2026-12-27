/*
 * col/f2/scope/lineage.h - durable compaction lineage log and metadata-only scope handoff.
 */
#ifndef SIFT_F2_SCOPE_LINEAGE_H
#define SIFT_F2_SCOPE_LINEAGE_H

#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/cube/meta.h"
#include "col/f2/scope/build_int.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_LINEAGE_MAGIC			0x534C4E47U	/* "SLNG" */
#define SIFT_LINEAGE_VERSION		1

#define SIFT_LINEAGE_F_PURE			(UINT32_C(1) << 0)	/* granule-preserving, 0 folded deletes/deltas */
#define SIFT_LINEAGE_F_GRANULE_MAP	(UINT32_C(1) << 1)	/* gran_map[] maps every old granule 1-to-1 */
#define SIFT_LINEAGE_F_FOLDED_DEL	(UINT32_C(1) << 2)	/* dead/aborted rows dropped during compaction */
#define SIFT_LINEAGE_F_FOLDED_DELTA	(UINT32_C(1) << 3)	/* column-delta updates folded during compaction */

#define SIFT_LINEAGE_ROW_DEL		(UINT16_C(1) << 0)
#define SIFT_LINEAGE_ROW_DELTA		(UINT16_C(1) << 1)

typedef struct SiftLineageLogHdr
{
	uint32		magic;
	uint16		version;
	uint16		nevents;
	uint64		next_seq;
} SiftLineageLogHdr;

typedef struct SiftLineagePartRef
{
	uint64		part_gen;
	uint32		ngranules;
	uint32		pad;
	uint64		nrows;
	uint64		ndead;
} SiftLineagePartRef;

typedef struct SiftLineageGranMap
{
	uint64		old_gen;
	uint32		old_granule;
	uint32		ngranules;
	uint64		new_gen;
	uint32		new_granule;
	uint32		flags;
} SiftLineageGranMap;

typedef struct SiftLineageFoldedRow
{
	uint64		old_gen;
	uint64		tid;
	uint32		old_granule;
	uint16		old_row;
	uint16		flags;
} SiftLineageFoldedRow;

typedef struct SiftLineageEventHdr
{
	uint64		seq;
	uint64		base_manifest_version;
	uint64		part_id;
	uint32		flags;
	uint16		nold;
	uint16		nnew;
	uint16		nmap;
	uint16		nfolded_del;
	uint16		nfolded_upd;
	uint16		pad;
} SiftLineageEventHdr;

typedef struct SiftLineageEvent
{
	SiftLineageEventHdr hdr;
	SiftLineagePartRef *old_parts;
	uint64	   *old_fold;		/* of each old part: the digest of the cells column deltas folded into its new granules, 0: none; NULL: none */
	uint64		folded_att_bloom;	/* attnum bloom of folded column deltas when has_folded_bloom is true */
	bool		has_folded_bloom;	/* true when folded_att_bloom comes from SIFT_XFORM_STATE_PART_FOLD */
	SiftLineagePartRef *new_parts;
	SiftLineageGranMap *gran_map;
	SiftLineageFoldedRow *folded;
} SiftLineageEvent;

typedef struct SiftLineageLog
{
	SiftLineageLogHdr hdr;
	uint32		nevents;
	SiftLineageEvent *events;
	char	   *raw;
} SiftLineageLog;

typedef struct SiftLineageFoldBuf
{
	MemoryContext cx;
	SiftLineageFoldedRow *rows;
	uint32		n;
	uint32		cap;
	uint32		ndel;
	uint32		nupd;
	bool		overflow;
} SiftLineageFoldBuf;

extern bool sift_f2s_lineage_parse_bytes(char *raw, uint64 len, SiftLineageLog *log);

#endif							/* SIFT_F2_SCOPE_LINEAGE_H */
