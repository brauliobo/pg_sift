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
#define SIFT_LINEAGE_MAX_EVENTS		64
#define SIFT_LINEAGE_MAX_OLD		32
#define SIFT_LINEAGE_MAX_FOLDED		4096

#define SIFT_LINEAGE_F_PURE			(UINT32_C(1) << 0)	/* granule-preserving, 0 folded deletes/deltas */
#define SIFT_LINEAGE_F_GRANULE_MAP	(UINT32_C(1) << 1)	/* gran_map[] maps every old granule 1-to-1 */
#define SIFT_LINEAGE_F_FOLDED_DEL	(UINT32_C(1) << 2)	/* dead/aborted rows dropped during compaction */
#define SIFT_LINEAGE_F_FOLDED_DELTA	(UINT32_C(1) << 3)	/* column-delta updates folded during compaction */
#define SIFT_LINEAGE_F_OVERFLOW		(UINT32_C(1) << 4)	/* folded row list exceeded SIFT_LINEAGE_MAX_FOLDED */
#define SIFT_LINEAGE_F_PARTIAL_MAP	(UINT32_C(1) << 5)	/* gran_map[] holds exact pure pass-through runs (subset) */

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

#define SIFT_LINEAGE_GMAP_EXCISED	(UINT32_C(1) << 0)	/* the new granules lack the dead rows of the old ones */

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

typedef struct SiftLineagePrepared
{
	bool		active;
	SiftTransformPrepared xform;
} SiftLineagePrepared;

extern void sift_f2s_lineage_fold_add(SiftLineageFoldBuf *buf, uint64 old_gen, uint64 tid,
									  uint32 old_granule, uint16 old_row, uint16 flags);

/*
 * Prepare a new durable compaction lineage log part incorporating this compaction event.
 * Caller holds SIFT_F2_LINEAGE_LOCK_BLKNO (ExclusiveLock).
 */
extern SiftLineagePrepared sift_f2s_lineage_prepare(Relation rel, uint64 part_id,
													const char *inputs, Size stride, int nold,
													const SiftPartDesc *outputs, int nnew,
													bool pure_granule_order,
													uint64 dead_dropped, uint64 aborted_dropped,
													bool folded_deltas,
													const SiftLineageFoldBuf *fold_buf);

extern void sift_f2s_lineage_attach_run(Relation rel, uint64 part_id, SiftTransformDraft *draft,
										const char *inputs, Size stride, int nold,
										const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
										uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas,
										const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep,
										SiftManifestEdit *edit, SiftExtent **rel_ext, int *nrel);
extern void sift_f2s_lineage_attach(Relation rel, uint64 part_id, const char *inputs, Size stride, int nold,
									const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
									uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas,
									const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep,
									SiftManifestEdit *edit, SiftExtent **rel_ext, int *nrel);
extern void sift_f2s_lineage_abort(Relation rel, SiftLineagePrepared *prep);
extern bool sift_f2s_lineage_parse_bytes(char *raw, uint64 len, SiftLineageLog *log);
extern bool sift_f2s_lineage_read(Relation rel, SiftLineageLog *log);
extern void sift_f2s_lineage_free(SiftLineageLog *log);
extern void sift_f2s_lineage_prune(Relation rel);
extern void sift_f2s_commit_lineage_cas(Relation rel, SiftManifestScopeRef *new_ref, const SiftManifestScopeRef *old_ref, SiftExtent *rel_ext, int nrel);
extern bool sift_f2s_lineage_has_folded(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows);
extern bool sift_f2s_lineage_retired_lossless(Relation rel, const SiftF2PartDiff *diff, const struct SiftF2ScopeParts *parts);
extern List *sift_f2s_scope_dependents(Relation rel);

typedef struct SiftScopeGenSwap
{
	uint64		old_gen;
	uint64		new_gen;
} SiftScopeGenSwap;

typedef struct SiftScopeHandoffPlan
{
	bool		is_v3;
	bool		any_remapped;
	uint32		new_nparts;
	uint64		new_total_g;
	uint64		new_max_gen;
	uint32		nproduced_added;
	uint32		nextra_added;
	uint32		min_extra_added;
	SiftScopeNewPart *extra_added;
	uint64	   *extra_added_bytes;
	uint64	   *rem_retired;
	uint32		nrem_retired;
	StringInfoData v3_part_dir;
	SiftScopePartMapEntry *new_parts;
	uint64	   *owners;
	uint32	   *remap;
	SiftScopeGenSwap *gen_swaps;
	uint32		ngen_swaps;
	SiftScopePool mpost_pool;
	bool		has_mpost_pool;
	SiftScopePool ent_route_pool;
	bool		has_ent_route_pool;
	SiftScopePool remap_pool;
	bool		has_remap_pool;
	bool		has_remapped_meta;
	SiftScopePoolBudget *pool_budget;
} SiftScopeHandoffPlan;

typedef struct SiftHandoffExtra
{
	SiftScopeNewPart *parts;
	uint64	   *bytes;
	uint32		n;
	uint32		min_added;
	uint32		nprod;
} SiftHandoffExtra;

typedef struct SiftHandoffAffPart
{
	uint64		part_id;
	uint64		pidx;
	ScopePartitionV3 pdir;
	uint32		r0;
	uint32		rcnt;
	uint32		local_off;
	uint32		out_off;
	uint32		out_cnt;
} SiftHandoffAffPart;

typedef struct SiftHandoffRemap
{
	SiftHandoffExtra ex;
	SiftScopeGenSwap *gen_swaps;
	uint32		ngen_swaps;
	uint64		max_gen;
	uint64	   *rem_retired;
	uint32		nrem_retired;
	ScopeGenerationRunV3 *runs;
	uint32	   *run_counts;
} SiftHandoffRemap;

/*
 * Remap the generation runs of the affected partitions through the exact granule maps of the lineage events: unchanged granules move to
 * the compacted generation, stale intermediate hops revert to their retired one and the uncovered spans of the added parts become
 * mandatory added work. False when no granule could be remapped.
 */
extern bool sift_f2s_lineage_map_holds(const SiftLineageEvent *ev, const SiftLineageGranMap *gm,
									   const struct SiftScopeAbsorbed *absorbed, uint64 read_bloom);
extern bool sift_f2s_lineage_plan_remap(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
										SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs, ScopeGenerationRunV3 *runs,
										const SiftGenMap *part_to_aff, const struct SiftU64Set *retired_set,
										const struct SiftU64Set *added_set, uint64 read_bloom, SiftHandoffRemap *out);

extern void sift_f2s_handoff_rewrite_ent_route(SiftScopeWrite *out, const SiftScopeSection *old_sec,
											   const SiftScopeHandoffPlan *plan);
extern void sift_f2s_handoff_rewrite_mpost(SiftScopeWrite *out, const SiftScopeMeta *old,
										   const SiftScopeHandoffPlan *plan);
extern void sift_f2s_handoff_build_object(const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan,
										  const SiftPartDesc *summary, SiftScopeWrite *sw,
										  SiftScopeMetaHeader *new_hdr_out, bool *need_rewrite_out);

/*
 * Plan a pure compaction lineage handoff for retired parts in diff.
 * When allow_extra_added is true, newly flushed parts in diff->added that are not produced
 * by the lineage chain are returned in plan->extra_added so callers can compose zero-decode
 * compaction handoff with incremental flush and/or concurrent pair edits.
 */
extern bool sift_f2s_lineage_plan_handoff(Relation rel, const SiftScopeMeta *old,
										  const SiftF2PartDiff *diff, uint64 read_bloom,
										  bool allow_extra_added, SiftScopeHandoffPlan *plan);
extern void sift_f2s_lineage_plan_free(SiftScopeHandoffPlan *plan);
extern bool sift_f2s_lineage_apply_meta(const SiftScopeMeta *old, SiftScopeHandoffPlan *plan,
										SiftScopeMeta *out);
extern bool sift_f2s_lineage_compose_handoff(Relation rel, const SiftScopeMeta *old, SiftF2PartDiff *diff,
											 uint64 read_bloom, SiftScopeHandoffPlan *plan, SiftScopeMeta *handed_off);

/*
 * Metadata-only compaction handoff ([P1, P2] -> Pnew swap or granule relocation) with zero fact decodes.
 * Returns true if all retired/added parts in diff were satisfied purely by durable lineage events.
 */
extern bool sift_f2s_lineage_try_handoff(const SiftScopeStorage *storage, Relation rel,
										 const SiftScopeMeta *old, const SiftF2PartDiff *diff,
										 uint64 read_bloom, SiftManifestScopeRef *ref, SiftPartDesc *summary);

#endif							/* SIFT_F2_SCOPE_LINEAGE_H */
