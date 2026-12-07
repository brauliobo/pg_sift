/*
 * col/f2/scope/build_fused_int.h - private shared structures and helpers between
 * build_fused.c (decisions, per-worker builders, finish) and build_fused_par.c
 * (Phase 3 parallel scope merge barrier and part-map construction).
 */
#ifndef SIFT_F2_SCOPE_BUILD_FUSED_INT_H
#define SIFT_F2_SCOPE_BUILD_FUSED_INT_H

#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"

#include "col/f2/cube/merge_par.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/lz4file.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/mem.h"
#include "core/parbuild.h"

#define FUSE_DICT_CAP	SIFT_F2S_DIM_CELL_BUDGET
#define FUSE_DICT_BYTES (SIFT_F2S_DIM_CELL_BUDGET * SIFT_F2S_DIM_STR_MAX)

typedef struct FuseScope
{
	int			ord;
	int			nrings;
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			excl_leaf;
	uint64		gen;
	SiftScopeMapMeasures maps;
	SiftScopeListMeasures lists;
	SiftScopeBuildSpec spec;	/* no pointers: the map measures, output, scratch, em_dropped and end_peak_bytes are the builder's */
	uint32		em_dropped;		/* atomic flag: any participant dropped sparse entity_month */
	uint32		dict_n;
	uint16		dict_off[FUSE_DICT_CAP + 1];
	char		dict_data[FUSE_DICT_BYTES];
	uint32		pm_nkeys;
	uint32		pm_nmembers;
	uint64		pm_npairs;
	bool		pm_from_btree;
	Size		keys_off;
	Size		members_off;
	Size		offsets_off;
	Size		ords_off;
	bool		merge_active;	/* Phase 3 parallel scope merge planned and active for this scope */
	pg_atomic_uint64 merge_peak_bytes;	/* high-water merge context bytes across Phase 3 participants */
	SiftScopeParMergePlan merge_plan;
} FuseScope;

/* The decisions and pairs of every scope, and what each participant wrote: one block, in shared memory for the participants of a parallel build */
typedef struct FuseHdr
{
	int			nscopes;
	int			nranges;
	int			max_participants;
	int			nparticipants;
	uint64		mem_budget;		/* of the builder of one participant */
	Size		lens_off;		/* uint64 [scope * max_participants + who]: bytes of the participant's object (0: none) */
	SiftParBarrier phase3;		/* the phases of the parallel scope merge (Phase 3) */
	bool		phase3_ready;	/* leader planned Phase 3 against RANGE_OUT_OF(sh) */
	uint32		merge_nparts;	/* planned part count stored at merge_parts_dp */
	dsa_pointer merge_parts_dp;	/* SiftScopePartMapEntry[merge_nparts] in build DSA */
	FuseScope	scope[FLEXIBLE_ARRAY_MEMBER];
} FuseHdr;

typedef struct FuseBuilder
{
	SiftScopeBuild *b;
	SiftF2ScopeCfg cfg;
	SiftScopeMapMeasures maps;
	SiftScopeListMeasures lists;
	SiftScopePairMap pm;
	SiftScopeDimPlan dim_plan;
	SiftScopeWrite out;
	SiftTopKOrder ring_order;	/* its parts by range: the order of the merged object */
	char	   *dstr[FUSE_DICT_CAP];
	uint32		dlen[FUSE_DICT_CAP];
} FuseBuilder;

struct SiftF2ScopeFuse
{
	Relation	heap;
	Relation	index;
	FuseHdr    *h;
	Size		size;
	FileSet    *fs;				/* the objects of a parallel build, by name; NULL: in local[] */
	SharedFileSet *sfs;			/* leader's SharedFileSet for Phase 3 shard handoff; NULL: serial */
	dsa_area   *dsa;			/* leader's build DSA for Phase 3 part-table verification; NULL: serial */
	BufFile   **local;
	MemoryContext cx;			/* where local[] and bcx live: the build's */
	MemoryContext bcx;			/* persistent per-participant SiftScopeBuild contexts until flush/end */
	FuseBuilder *wb;			/* [nscopes]: persistent builders of this participant (NULL until first part) */
	Snapshot	snap;
	int			who;			/* participant index: 0 leader, 1..nworkers workers */
	SiftParMember phase3;		/* the leader's place in FuseHdr.phase3 from the share of the header on */
};

/* Opened per-participant fused source handles for one scope merge pass */
typedef struct FuseParSrcs
{
	BufFile   **files;
	SiftLz4Reader *readers;
	SiftScopeMeta *metas;
	SiftScopeMergeSrc *src;
	bool	   *reader_open;
	bool	   *meta_open;
	int			nsrc;
	bool		owns_files;
} FuseParSrcs;

#define FUSE_AT(h, off)	((void *) ((char *) (h) + (off)))

static inline uint64 *
sift_f2s_fuse_lens(const FuseHdr *h)
{
	return FUSE_AT(h, h->lens_off);
}

static inline SiftScopePairMap
sift_f2s_fuse_pm_view(FuseHdr *h, const FuseScope *s)
{
	return (SiftScopePairMap) {
		.nmembers = s->pm_nmembers,
		.npairs = s->pm_npairs,
		.nkeys = s->pm_nkeys,
		.member_ids = FUSE_AT(h, s->members_off),
		.offsets = FUSE_AT(h, s->offsets_off),
		.key_ordinals = FUSE_AT(h, s->ords_off),
		.scope_keys = FUSE_AT(h, s->keys_off),
		.from_btree = s->pm_from_btree
	};
}

static inline void
sift_f2s_fuse_obj_name(char *name, int ord, int who)
{
	snprintf(name, MAXPGPATH, "fscope.%d.%d", ord, who);
}

static inline void
sift_f2s_fuse_shard_prefix(char *prefix, Size len, int ord)
{
	snprintf(prefix, len, "fmshard.%d", ord);
}

extern void sift_f2s_fuse_cfg(Relation index, const SiftF2Store *store, const FuseScope *fs,
							  const SiftScopeMapMeasures *maps, SiftF2ScopeCfg *cfg);
extern bool sift_f2s_fuse_holds(SiftF2ScopeFuse *fz, SiftF2Store *store, int s,
								SiftF2ScopeParts *p, SiftScopePairMap *pm);
extern void sift_f2s_fuse_parts_gen_map(const SiftScopePartMapEntry *parts, uint32 nparts, SiftGenMap *gm);
extern void sift_f2s_fuse_build_part_map(const SiftScopeMeta *m, const SiftScopePartMapEntry *parts,
										 uint32 nparts, const SiftGenMap *gm, SiftScopeMergeSrc *out);
extern void sift_f2s_fuse_srcs_open(const FuseHdr *h, int s, FileSet *fs, BufFile *const *local,
									const SiftScopePartMapEntry *parts, uint32 nparts,
									const SiftGenMap *gm, FuseParSrcs *out);
/* close_file: sift_buffile_close, or sift_buffile_close_unwind in a PG_CATCH after sift_error_take (core/tempfile.h) */
extern void sift_f2s_fuse_srcs_close(FuseParSrcs *srcs, void (*close_file) (BufFile *volatile *));

#endif							/* SIFT_F2_SCOPE_BUILD_FUSED_INT_H */
