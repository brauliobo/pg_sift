/*
 * col/f2/agg/card_shm.c - shared-memory cache for Format 2.0 planner card summaries.
 */
#include "postgres.h"

#include "access/xlog.h"
#include "port/atomics.h"
#include "utils/memutils.h"

#include "col/f2/agg/card_int.h"
#include "core/shm/dsmreg.h"

typedef struct CardShmData
{
	uint64		total_live_rows;
	uint64		total_granules;
	uint64		total_bytes;
	uint64		represented_rows;
	uint32		ncols;
	uint32		nparts;
	uint32		nfiles;
	uint32		n_sample;
	uint32		nchosen;
	uint32		granules;
	uint32		stride;
	int			nsampled;
	bool		all_parts;
	uint8		n_zcols;
	uint8		col_loaded[CARD_SHM_MAX_COLS];
	int8		col_zslot[CARD_SHM_MAX_COLS];
	SiftColCardStats cols[CARD_SHM_MAX_COLS];
	SiftCardPartition parts[CARD_SHM_MAX_PARTS];
	SiftSampleGranule sample[SIFT_CARD_SAMPLE_GRANULES];
	SiftCardZone col_zones[CARD_SHM_MAX_ZCOLS][SIFT_CARD_SAMPLE_GRANULES];
	uint32		n_joints;
	SiftCardJoint joints[SIFT_CARD_JOINT_MAX];
	SiftPlanCardPart sampled[SIFT_AGG_CARD_PARTS];
} CardShmData;

typedef struct CardShmSlot
{
	pg_atomic_uint32 seq;		/* 0: empty, odd: write in progress, even >= 2: stable */
	CardShmKey	key;
	CardShmData data;
} CardShmSlot;

typedef struct CardShm
{
	pg_atomic_uint32 next_victim;
	CardShmSlot slots[CARD_SHM_SLOTS];
} CardShm;

static CardShm *card_shm;
static bool card_shm_failed;

static void
card_shm_init(SIFT_DSM_INIT_ARGS)
{
	CardShm    *s = (CardShm *) ptr;

	memset(s, 0, sizeof(*s));
	pg_atomic_init_u32(&s->next_victim, 0);
	for (int i = 0; i < CARD_SHM_SLOTS; i++)
		pg_atomic_init_u32(&s->slots[i].seq, 0);
}

static CardShm *
card_shm_get(Relation rel)
{
	if (RecoveryInProgress() || RelationUsesLocalBuffers(rel) || card_shm_failed)
		return NULL;
	if (card_shm == NULL)
		card_shm = sift_dsm_attach("pg_sift_f2_card_2", sizeof(CardShm), card_shm_init,
								   &card_shm_failed, "the Format 2.0 planner card summaries",
								   "sift.shared_cache_kb", false);
	return card_shm;
}

bool
sift_f2_card_shm_make_key(Relation rel, const CardRel *cr, bool is_table, const SiftPlanSnapshot *plan, bool has_l0, CardShmKey *out)
{
	uint32		total_parts = 0;
	uint64		first_gen = 0;
	BlockNumber first_blk = InvalidBlockNumber;

	if (plan->slabs_in_memory || cr->ncols <= 0 || cr->ncols > CARD_SHM_MAX_COLS ||
		plan->npartitions < 0 || plan->npartitions > CARD_SHM_MAX_PARTS)
		return false;
	for (int i = 0; i < plan->npartitions; i++)
	{
		if (plan->partlists[i].nparts > 0 && first_blk == InvalidBlockNumber)
		{
			first_gen = plan->partlists[i].parts[0].part_gen;
			first_blk = plan->partlists[i].parts[0].header_blk;
		}
		total_parts += (uint32) plan->partlists[i].nparts;
	}
	memset(out, 0, sizeof(*out));
	out->locator = rel->rd_locator;
	out->manifest_version = plan->manifest_version;
	out->total_rows = plan->total_rows;
	out->total_dead = plan->total_dead;
	out->total_bytes = plan->total_bytes;
	out->first_part_gen = first_gen;
	out->first_header_blk = first_blk;
	out->schema_hash = cr->schema_hash;
	out->npartitions = (uint32) plan->npartitions;
	out->total_parts = total_parts;
	out->is_table = is_table;
	out->timed = cr->timed;
	out->has_l0 = has_l0;
	return true;
}

static bool card_shm_key_eq(const CardShmKey *a, const CardShmKey *b) { return memcmp(a, b, sizeof(*a)) == 0; }

static int
card_shm_find_slot(CardShm *shm, const CardShmKey *key, bool for_store)
{
	int			empty = -1;

	for (int i = 0; i < CARD_SHM_SLOTS; i++)
	{
		uint32		s1 = pg_atomic_read_u32(&shm->slots[i].seq);
		CardShmKey	k;

		if (s1 == 0)
		{
			if (empty < 0)
				empty = i;
			continue;
		}
		if ((s1 & 1) != 0)
			continue;
		pg_read_barrier();
		k = shm->slots[i].key;
		pg_read_barrier();
		if (pg_atomic_read_u32(&shm->slots[i].seq) == s1 && card_shm_key_eq(&k, key))
			return i;
	}
	return for_store ? (empty >= 0 ? empty : (int) (pg_atomic_fetch_add_u32(&shm->next_victim, 1) % CARD_SHM_SLOTS)) : -1;
}

SiftCardStatsView *
sift_f2_card_shm_load(Relation rel, const CardShmKey *key, MemoryContext card_cx, SiftPlanCardPart *sampled, int *nsampled)
{
	CardShm    *shm = card_shm_get(rel);
	int			idx;
	CardShmSlot *sl;
	uint32		s1;
	CardShmKey	k;
	CardShmData *copy;
	F2CardView *fv;
	SiftCardStatsView *v;
	MemoryContext old;
	Size		off;
	char	   *base;

	if (shm == NULL || (idx = card_shm_find_slot(shm, key, false)) < 0)
		return NULL;
	sl = &shm->slots[idx];
	s1 = pg_atomic_read_u32(&sl->seq);
	if (s1 == 0 || (s1 & 1) != 0)
		return NULL;
	copy = palloc(sizeof(CardShmData));
	pg_read_barrier();
	k = sl->key;
	memcpy(copy, &sl->data, sizeof(CardShmData));
	pg_read_barrier();
	if (pg_atomic_read_u32(&sl->seq) != s1 || !card_shm_key_eq(&k, key) ||
		copy->ncols > CARD_SHM_MAX_COLS || copy->nparts > CARD_SHM_MAX_PARTS || copy->n_sample > SIFT_CARD_SAMPLE_GRANULES)
	{
		pfree(copy);
		return NULL;
	}
	old = MemoryContextSwitchTo(card_cx);
	base = palloc0(sift_f2_card_view_size(copy->ncols, copy->nparts, copy->n_sample));
	fv = (F2CardView *) base;
	v = &fv->view;
	off = MAXALIGN(sizeof(F2CardView));
	v->cols = (SiftColCardStats *) (base + off);
	off += MAXALIGN(copy->ncols * sizeof(SiftColCardStats));
	v->parts = (SiftCardPartition *) (base + off);
	off += MAXALIGN(copy->nparts * sizeof(SiftCardPartition));
	v->sample = (SiftSampleGranule *) (base + off);
	off += MAXALIGN(copy->n_sample * sizeof(SiftSampleGranule));
	fv->col_loaded = (uint8 *) (base + off);
	off += MAXALIGN(copy->ncols);
	fv->col_zones = (const SiftCardZone **) (base + off);
	v->col_zones = fv->col_zones;
	v->ensure_col = sift_f2_card_ensure_col;
	fv->cx = card_cx;
	fv->relid = RelationGetRelid(rel);
	fv->is_table = key->is_table;
	fv->all_parts = copy->all_parts;
	fv->needs_chosen = copy->nchosen > 0;
	fv->has_shm_key = true;
	fv->shm_key = *key;
	fv->nchosen = copy->nchosen;
	fv->granules = copy->granules;
	fv->stride = copy->stride;
	fv->live = copy->total_live_rows;
	fv->represented_rows = copy->represented_rows;
	v->total_live_rows = copy->total_live_rows;
	v->total_granules = copy->total_granules;
	v->total_bytes = copy->total_bytes;
	v->ncols = copy->ncols;
	v->nparts = copy->nparts;
	v->nfiles = copy->nfiles;
	v->n_sample = copy->n_sample;
	v->has_l0 = key->has_l0;
	v->n_joints = Min(copy->n_joints, SIFT_CARD_JOINT_MAX);
	if (v->n_joints > 0) { memcpy(fv->joints, copy->joints, v->n_joints * sizeof(SiftCardJoint)); v->joints = fv->joints; }
	memcpy((void *) v->cols, copy->cols, copy->ncols * sizeof(SiftColCardStats));
	if (copy->nparts > 0)
		memcpy((void *) v->parts, copy->parts, copy->nparts * sizeof(SiftCardPartition));
	if (copy->n_sample > 0)
		memcpy((void *) v->sample, copy->sample, copy->n_sample * sizeof(SiftSampleGranule));
	memcpy(fv->col_loaded, copy->col_loaded, copy->ncols);
	for (uint32 c = 0; c < copy->ncols; c++)
		if (copy->col_zslot[c] >= 0 && copy->col_zslot[c] < CARD_SHM_MAX_ZCOLS && copy->n_sample > 0)
		{
			SiftCardZone *cz = palloc(copy->n_sample * sizeof(SiftCardZone));

			memcpy(cz, copy->col_zones[copy->col_zslot[c]], copy->n_sample * sizeof(SiftCardZone));
			fv->col_zones[c] = cz;
		}
	MemoryContextSwitchTo(old);
	*nsampled = Min(copy->nsampled, SIFT_AGG_CARD_PARTS);
	if (*nsampled > 0)
		memcpy(sampled, copy->sampled, *nsampled * sizeof(SiftPlanCardPart));
	pfree(copy);
	return v;
}

void
sift_f2_card_shm_store(Relation rel, const CardShmKey *key, const F2CardView *fv,
			   const SiftPlanCardPart *sampled, int nsampled)
{
	CardShm    *shm = card_shm_get(rel);
	const SiftCardStatsView *v = &fv->view;
	CardShmSlot *sl;
	uint32		s;

	if (shm == NULL || v->ncols > CARD_SHM_MAX_COLS || v->nparts > CARD_SHM_MAX_PARTS ||
		v->n_sample > SIFT_CARD_SAMPLE_GRANULES)
		return;
	sl = &shm->slots[card_shm_find_slot(shm, key, true)];
	s = pg_atomic_read_u32(&sl->seq);
	if ((s & 1) != 0 || !pg_atomic_compare_exchange_u32(&sl->seq, &s, s + 1))
		return;
	pg_write_barrier();
	sl->key = *key;
	sl->data.total_live_rows = v->total_live_rows;
	sl->data.total_granules = v->total_granules;
	sl->data.total_bytes = v->total_bytes;
	sl->data.represented_rows = fv->represented_rows;
	sl->data.ncols = v->ncols;
	sl->data.nparts = v->nparts;
	sl->data.nfiles = v->nfiles;
	sl->data.n_sample = v->n_sample;
	sl->data.nchosen = fv->nchosen;
	sl->data.granules = fv->granules;
	sl->data.stride = fv->stride;
	sl->data.nsampled = Min(nsampled, SIFT_AGG_CARD_PARTS);
	sl->data.all_parts = fv->all_parts;
	sl->data.n_zcols = 0;
	sl->data.n_joints = Min(v->n_joints, SIFT_CARD_JOINT_MAX);
	if (sl->data.n_joints > 0 && v->joints != NULL) memcpy(sl->data.joints, v->joints, sl->data.n_joints * sizeof(SiftCardJoint));
	memset(sl->data.col_loaded, 0, sizeof(sl->data.col_loaded));
	memset(sl->data.col_zslot, -1, sizeof(sl->data.col_zslot));
	memcpy(sl->data.cols, v->cols, v->ncols * sizeof(SiftColCardStats));
	if (v->nparts > 0)
		memcpy(sl->data.parts, v->parts, v->nparts * sizeof(SiftCardPartition));
	if (v->n_sample > 0)
		memcpy(sl->data.sample, v->sample, v->n_sample * sizeof(SiftSampleGranule));
	if (sl->data.nsampled > 0)
		memcpy(sl->data.sampled, sampled, sl->data.nsampled * sizeof(SiftPlanCardPart));
	pg_write_barrier();
	pg_atomic_write_u32(&sl->seq, (s + 2 == 0) ? 2 : s + 2);
}

void
sift_f2_card_shm_update_col(Relation rel, const F2CardView *fv, uint32 col)
{
	CardShm    *shm = card_shm_get(rel);
	int			idx;
	CardShmSlot *sl;
	uint32		s1;

	if (shm == NULL || col >= CARD_SHM_MAX_COLS || fv->view.n_sample > SIFT_CARD_SAMPLE_GRANULES)
		return;
	idx = card_shm_find_slot(shm, &fv->shm_key, false);
	if (idx < 0)
		return;
	sl = &shm->slots[idx];
	s1 = pg_atomic_read_u32(&sl->seq);
	if (s1 == 0 || (s1 & 1) != 0 || !pg_atomic_compare_exchange_u32(&sl->seq, &s1, s1 + 1))
		return;
	pg_write_barrier();
	if (card_shm_key_eq(&sl->key, &fv->shm_key) && col < sl->data.ncols)
	{
		sl->data.cols[col] = fv->view.cols[col];
		sl->data.col_loaded[col] = 1;
		if (fv->col_zones[col] != NULL && sl->data.n_sample > 0 && sl->data.n_sample == fv->view.n_sample)
		{
			int8		zs = sl->data.col_zslot[col];

			if (zs < 0 && sl->data.n_zcols < CARD_SHM_MAX_ZCOLS)
				zs = sl->data.col_zslot[col] = (int8) sl->data.n_zcols++;
			if (zs >= 0)
				memcpy(sl->data.col_zones[zs], fv->col_zones[col], sl->data.n_sample * sizeof(SiftCardZone));
		}
	}
	pg_write_barrier();
	pg_atomic_write_u32(&sl->seq, (s1 + 2 == 0) ? 2 : s1 + 2);
}

