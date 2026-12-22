/*
 * col/f2/agg/card_int.h - shared types and helpers between card.c and card_shm.c.
 */
#ifndef SIFT_F2_AGG_CARD_INT_H
#define SIFT_F2_AGG_CARD_INT_H

#include "col/f2/agg/bridge.h"
#include "col/f2/agg/card_mstats.h"
#include "col/f2/f2.h"
#include "col/f2/store/store.h"

#define SIFT_AGG_CARD_PARTS	16
#define CARD_SHM_SLOTS		16
#define CARD_SHM_MAX_COLS	64
#define CARD_SHM_MAX_ZCOLS	16
#define CARD_SHM_MAX_PARTS	128

typedef struct CardShmKey
{
	RelFileLocator locator;
	uint64		manifest_version;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	uint64		first_part_gen;
	BlockNumber first_header_blk;
	uint32		schema_hash;
	uint32		npartitions;
	uint32		total_parts;
	bool		is_table;
	bool		timed;
	bool		has_l0;
	uint8		pad;
} CardShmKey;

/* What the statistics are folded over: the leaves of the relation, whether its partitions are ranges of a time column, and whether it keeps scope summaries */
typedef struct CardRel
{
	int			ncols;
	bool		timed;
	uint32		schema_hash;
	const SiftF2Store *store;	/* of a sift_table, whose parts may hold fewer or other columns than its leaves; NULL for an index */
} CardRel;

typedef struct F2CardPart
{
	SiftPartDesc d;
	uint64		part_id;
	uint64		rows;
	uint32		ng;
	uint32	   *gnrows;			/* [ng] nrows per granule */
	int16	   *phys;			/* [ncols] physical col in part, NULL when store == NULL */
} F2CardPart;

typedef struct F2CardView
{
	SiftCardStatsView view;		/* first: cast from const SiftCardStatsView * */
	MemoryContext cx;			/* child context of plan->cx holding the view and lazy leaf zones */
	Oid			relid;
	bool		is_table;
	bool		all_parts;
	bool		needs_chosen;
	bool		has_shm_key;
	bool		sample_stale;
	uint32		nchosen;
	uint32		granules;
	uint32		stride;
	uint64		live;
	uint64		represented_rows;
	uint8	   *col_loaded;		/* [ncols] */
	const SiftCardZone **col_zones;	/* [ncols] */
	CardShmKey	shm_key;
	SiftCardJoint joints[SIFT_CARD_JOINT_MAX];
	F2CardPart	chosen[SIFT_AGG_CARD_PARTS];
} F2CardView;

extern Size sift_f2_card_view_size(uint32 ncols, uint32 nparts, uint32 nsample);
extern void sift_f2_card_ensure_col(const SiftCardStatsView *s, uint32 col);
extern F2CardView *sift_f2_card_build_full(Relation rel, bool is_table, const SiftPlanSnapshot *plan,
										   MemoryContext card_cx, uint32 *schema_hash_out);

static inline F2CardView *
sift_f2_card_view_alloc(uint32 ncols, uint32 nparts, uint32 nsample, MemoryContext card_cx, Oid relid)
{
	char	   *base = palloc0(sift_f2_card_view_size(ncols, nparts, nsample));
	F2CardView *fv = (F2CardView *) base;
	SiftCardStatsView *v = &fv->view;
	Size		off = MAXALIGN(sizeof(F2CardView));

	v->cols = (SiftColCardStats *) (base + off);
	off += MAXALIGN(ncols * sizeof(SiftColCardStats));
	v->parts = (SiftCardPartition *) (base + off);
	off += MAXALIGN(nparts * sizeof(SiftCardPartition));
	v->sample = (SiftSampleGranule *) (base + off);
	off += MAXALIGN(nsample * sizeof(SiftSampleGranule));
	fv->col_loaded = (uint8 *) (base + off);
	off += MAXALIGN(ncols);
	fv->col_zones = (const SiftCardZone **) (base + off);
	v->col_zones = fv->col_zones;
	v->ensure_col = sift_f2_card_ensure_col;
	fv->cx = card_cx;
	fv->relid = relid;
	return fv;
}

extern bool sift_f2_card_shm_make_key(Relation rel, const CardRel *cr, bool is_table,
									  const SiftPlanSnapshot *plan, bool has_l0, CardShmKey *out);
extern SiftCardStatsView *sift_f2_card_shm_load(Relation rel, const CardShmKey *key, MemoryContext card_cx,
											   SiftPlanCardPart *sampled, int *nsampled);
extern void sift_f2_card_shm_store(Relation rel, const CardShmKey *key, const F2CardView *fv,
								   const SiftPlanCardPart *sampled, int nsampled);
extern void sift_f2_card_shm_update_col(Relation rel, const F2CardView *fv, uint32 col);

#endif							/* SIFT_F2_AGG_CARD_INT_H */
